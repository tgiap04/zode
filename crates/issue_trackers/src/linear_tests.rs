use std::time::Duration;

use gpui::TestAppContext;
use serde_json::{Value, json};

use crate::connection::TrackerKind;
use crate::error::{Service, TrackerError};
use crate::model::{IssueList, IssueQuery, NewIssue, StatusCategory};
use crate::test_http::{Reply, SECRET, Server, tracker};

const LINEAR: TrackerKind = TrackerKind::Linear;
const SERVICE: Service = Service::Linear;

fn node(identifier: &str) -> Value {
    json!({ "id": format!("uuid-{identifier}"), "identifier": identifier, "title": "Title",
            "updatedAt": "2026-01-02T03:04:05.000Z", "priorityLabel": "No priority",
            "state": { "name": "Doing", "type": "started" },
            "assignee": { "id": "u1", "displayName": "Dana" } })
}

fn page(field: &str, nodes: Value, next: Option<&str>) -> Value {
    let mut data = serde_json::Map::new();
    data.insert(
        field.to_string(),
        json!({ "nodes": nodes,
                "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next } }),
    );
    json!({ "data": data })
}

#[gpui::test]
async fn lists_filter_and_page_by_cursor(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(200, page("issues", json!([node("ENG-1")]), Some("c1")))
        .answer(200, page("issues", json!([]), None))
        .answer(200, page("searchIssues", json!([node("ENG-2")]), None));
    let tracker = tracker(LINEAR, &server, cx);
    let query = |list| IssueQuery {
        list,
        container: Some("team-1".to_string()),
    };
    let first = tracker
        .issues(query(IssueList::AssignedToMe), None)
        .await
        .expect("first");
    assert_eq!(first.next.as_deref(), Some("c1"));
    let summary = &first.items[0];
    assert_eq!(
        (summary.id.as_str(), summary.key.as_str()),
        ("uuid-ENG-1", "ENG-1")
    );
    assert_eq!(summary.status.category, StatusCategory::InProgress);
    assert_eq!(summary.priority, None);
    tracker
        .issues(query(IssueList::ReportedByMe), first.next)
        .await
        .expect("second");
    let found = tracker
        .issues(query(IssueList::Search("crash".to_string())), None)
        .await
        .expect("found");
    assert_eq!(found.items[0].key, "ENG-2");

    let sent = server.sent();
    assert_eq!(sent[0].url, "https://api.linear.app/graphql");
    assert_eq!(sent[0].authorization, SECRET);
    let team = json!({ "id": { "eq": "team-1" } });
    assert_eq!(
        sent[0].body["variables"]["filter"],
        json!({ "assignee": { "isMe": { "eq": true } }, "team": team })
    );
    assert_eq!(
        sent[1].body["variables"]["filter"],
        json!({ "creator": { "isMe": { "eq": true } }, "team": team })
    );
    assert_eq!(sent[1].body["variables"]["after"], "c1");
    assert_eq!(sent[2].body["variables"]["term"], "crash");
}

#[gpui::test]
async fn jql_is_refused(cx: &mut TestAppContext) {
    let server = Server::default();
    let error = tracker(LINEAR, &server, cx)
        .issues(
            IssueQuery {
                list: IssueList::Jql("x".to_string()),
                container: None,
            },
            None,
        )
        .await
        .expect_err("refused");
    assert!(
        matches!(error, TrackerError::InvalidInput { .. }),
        "{error:?}"
    );
    assert!(server.sent().is_empty());
}

#[gpui::test]
async fn refusals_and_budgets_say_when_to_try_again(cx: &mut TestAppContext) {
    let now = chrono::Utc::now().timestamp_millis();
    let limited = json!({ "errors": [{ "message": "Rate limit exceeded",
                                       "extensions": { "code": "RATELIMITED" } }] });
    let server = Server::default();
    server
        .answer(
            401,
            json!({ "errors": [{ "message": "Not authenticated",
                                 "extensions": { "code": "AUTHENTICATION_ERROR" } }] }),
        )
        // The complexity budget is spent and the request budget is not.
        .answer_text(
            400,
            vec![
                ("X-RateLimit-Requests-Remaining", "900".to_string()),
                ("X-RateLimit-Requests-Reset", (now + 3_600_000).to_string()),
                ("X-Complexity", "500".to_string()),
                ("X-RateLimit-Complexity-Remaining", "10".to_string()),
                ("X-RateLimit-Complexity-Reset", (now + 600_000).to_string()),
            ],
            limited.to_string(),
        )
        .answer_text(
            429,
            vec![("Retry-After", "7".to_string())],
            limited.to_string(),
        )
        .answer(
            200,
            json!({ "errors": [{ "message": "Entity not found: Issue" }] }),
        )
        .answer(
            400,
            json!({ "errors": [{ "message": "Query too complex" }] }),
        );
    let tracker = tracker(LINEAR, &server, cx);
    let mut errors = Vec::new();
    for _ in 0..5 {
        errors.push(tracker.viewer().await.expect_err("refused"));
    }
    assert_eq!(errors[0], TrackerError::SecretRejected { service: SERVICE });
    let TrackerError::RateLimited {
        retry_after: Some(wait),
        ..
    } = errors[1]
    else {
        panic!("{:?}", errors[1]);
    };
    assert!(
        wait > Duration::from_secs(590) && wait <= Duration::from_secs(600),
        "the complexity reset, not the request one: {wait:?}"
    );
    assert!(errors[1].to_string().contains("Try again in 10 minutes."));
    assert_eq!(
        errors[2],
        TrackerError::RateLimited {
            service: SERVICE,
            retry_after: Some(Duration::from_secs(7))
        }
    );
    assert_eq!(errors[3], TrackerError::NotFound { service: SERVICE });
    assert_eq!(
        errors[4],
        TrackerError::Rejected {
            service: SERVICE,
            message: "Query too complex".to_string()
        }
    );
}

#[gpui::test]
async fn writes_that_fail_say_whether_they_may_have_landed(cx: &mut TestAppContext) {
    let answer = |status: u16, body: Value| Reply::Answer {
        status,
        headers: Vec::new(),
        body: body.to_string(),
    };
    for (reply, may_have_applied) in [
        (Reply::Lost("connection reset"), true),
        (Reply::Refused, false),
        (answer(500, json!({})), true),
        (
            answer(
                200,
                json!({ "errors": [{ "message": "no", "path": ["issueUpdate"] }] }),
            ),
            false,
        ),
        // The change was made and reading its result back failed.
        (
            answer(
                200,
                json!({ "data": null, "errors": [
                    { "message": "boom", "path": ["issueUpdate", "issue", "title"] } ] }),
            ),
            true,
        ),
        (
            answer(
                200,
                json!({ "data": { "issueUpdate": { "success": false } } }),
            ),
            false,
        ),
        (answer(200, json!({ "data": {} })), true),
    ] {
        let server = Server::default();
        server.reply(reply);
        let error = tracker(LINEAR, &server, cx)
            .set_title("uuid-1".to_string(), "New".to_string())
            .await
            .expect_err("failed");
        assert_eq!(error.may_have_been_applied(), may_have_applied, "{error:?}");
        server.only();
    }
}

#[gpui::test]
async fn a_redirect_is_refused_and_no_error_repeats_the_key(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer_text(
            307,
            vec![("Location", "https://evil.test/".to_string())],
            "",
        )
        .answer(
            400,
            json!({ "errors": [{ "message": format!("bad key {SECRET}"),
                                 "extensions": { "userPresentableMessage": format!("{SECRET}") } }] }),
        );
    let tracker = tracker(LINEAR, &server, cx);
    assert_eq!(
        tracker.viewer().await,
        Err(TrackerError::Redirected {
            location: "https://evil.test".to_string()
        })
    );
    let error = tracker.viewer().await.expect_err("refused");
    assert!(!format!("{error} {error:?}").contains(SECRET));
    assert_eq!(server.sent().len(), 2);
}

#[gpui::test]
async fn an_issue_its_comments_and_its_states(cx: &mut TestAppContext) {
    let mut issue = node("ENG-1");
    issue["description"] = json!("Body *text*");
    issue["url"] = json!("https://linear.app/acme/issue/ENG-1/title");
    issue["labels"] = json!({ "nodes": [{ "name": "bug" }] });
    issue["parent"] = json!({ "id": "p", "identifier": "ENG-0", "title": "Parent" });
    issue["children"] = json!({ "nodes": [
        { "id": "c", "identifier": "ENG-2", "title": "Child", "state": { "name": "Todo" } } ],
        "pageInfo": { "hasNextPage": true } });
    let server = Server::default();
    server
        .answer(200, json!({ "data": { "issue": issue } }))
        .answer(
            200,
            json!({ "data": { "issue": { "comments": { "nodes": [
                { "id": "2", "body": "later", "createdAt": "2026-01-03T00:00:00Z",
                  "user": null, "botActor": { "name": "Bot" } },
                { "id": "1", "body": "first", "createdAt": "2026-01-02T00:00:00Z",
                  "user": { "displayName": "Dana" } } ],
                "pageInfo": { "hasNextPage": false, "endCursor": "x" } } } } }),
        )
        .answer(
            200,
            json!({ "data": { "issue": { "state": { "id": "s2" }, "team": { "states": { "nodes": [
                { "id": "s3", "name": "Done", "type": "completed", "position": 3 },
                { "id": "s2", "name": "Doing", "type": "started", "position": 2 },
                { "id": "s1", "name": "Todo", "type": "unstarted", "position": 1 } ] } } } } }),
        );
    let tracker = tracker(LINEAR, &server, cx);
    let detail = tracker.issue("uuid-ENG-1".to_string()).await.expect("read");
    assert_eq!(detail.editable_description.as_deref(), Some("Body *text*"));
    assert_eq!(detail.labels, ["bug"]);
    assert_eq!(detail.parent.expect("parent").key, "ENG-0");
    assert_eq!(detail.children.expect("children")[0].key, "ENG-2");
    assert!(detail.has_more_children);
    let comments = tracker
        .comments("uuid-ENG-1".to_string(), None)
        .await
        .expect("read");
    assert_eq!(
        comments
            .items
            .iter()
            .map(|comment| comment.author.as_str())
            .collect::<Vec<_>>(),
        ["Dana", "Bot"]
    );
    assert_eq!(comments.next, None);
    let states = tracker
        .transitions("uuid-ENG-1".to_string())
        .await
        .expect("read");
    assert_eq!(
        states
            .iter()
            .map(|state| state.name.as_str())
            .collect::<Vec<_>>(),
        ["Todo", "Done"],
        "in the team's order, without the current one"
    );
}

#[gpui::test]
async fn writes_send_their_input(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(
            200,
            json!({ "data": { "commentCreate": { "success": true, "comment": {
                "id": "9", "body": "hi", "createdAt": "2026-01-02T00:00:00Z",
                "user": { "displayName": "Dana" } } } } }),
        )
        .answer(
            200,
            json!({ "data": { "issueUpdate": { "success": true } } }),
        )
        .answer(
            200,
            json!({ "data": { "issueUpdate": { "success": true } } }),
        )
        .answer(
            200,
            json!({ "data": { "issueCreate": { "success": true, "issue": {
                "id": "uuid-9", "identifier": "ENG-9", "url": "https://linear.app/x/ENG-9" } } } }),
        );
    let tracker = tracker(LINEAR, &server, cx);
    tracker
        .add_comment("uuid-1".to_string(), "hi".to_string())
        .await
        .expect("sent");
    for write in [
        tracker.assign("uuid-1".to_string(), None),
        tracker.transition("uuid-1".to_string(), "s3".to_string()),
    ] {
        let write = cx.foreground_executor().spawn(write);
        cx.executor().advance_clock(Duration::from_secs(2));
        write.await.expect("sent");
    }
    let create = cx
        .foreground_executor()
        .spawn(tracker.create_issue(NewIssue {
            container: "team-1".to_string(),
            issue_type: None,
            title: "Made".to_string(),
            description: "text".to_string(),
        }));
    cx.executor().advance_clock(Duration::from_secs(2));
    assert_eq!(create.await.expect("created").key, "ENG-9");
    let sent = server.sent();
    let inputs = sent
        .iter()
        .map(|sent| sent.body["variables"]["input"].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        inputs,
        [
            json!({ "issueId": "uuid-1", "body": "hi" }),
            json!({ "assigneeId": null }),
            json!({ "stateId": "s3" }),
            json!({ "teamId": "team-1", "title": "Made", "description": "text" }),
        ]
    );
}
