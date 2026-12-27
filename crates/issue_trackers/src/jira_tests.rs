use std::time::Duration;

use base64::Engine as _;
use gpui::TestAppContext;
use serde_json::{Value, json};

use crate::connection::TrackerKind;
use crate::error::{Service, TrackerError};
use crate::model::{IssueList, IssueQuery, NewIssue, StatusCategory};
use crate::test_http::{Reply, SECRET, Server, tracker};

const CLOUD: TrackerKind = TrackerKind::JiraCloud;
const SERVER: TrackerKind = TrackerKind::JiraServer;

fn issue(key: &str, title: &str) -> Value {
    json!({ "key": key, "fields": {
        "summary": title,
        "status": { "name": "In Progress", "statusCategory": { "key": "indeterminate" } },
        "priority": { "name": "High" },
        "assignee": { "accountId": "a1", "displayName": "Dana" },
        "updated": "2026-01-02T03:04:05.000+0700",
    } })
}

fn query(list: IssueList) -> IssueQuery {
    IssueQuery {
        list,
        container: None,
    }
}

#[gpui::test]
async fn cloud_lists_page_by_token_with_basic_authentication(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(
            200,
            json!({ "issues": [issue("ABC-1", "First")], "nextPageToken": "t2", "isLast": false }),
        )
        .answer(
            200,
            json!({ "issues": [issue("ABC-2", "Second")], "isLast": true }),
        );
    let tracker = tracker(CLOUD, &server, cx);

    let first = tracker
        .issues(query(IssueList::AssignedToMe), None)
        .await
        .expect("first page");
    assert_eq!(first.next.as_deref(), Some("t2"));
    let summary = &first.items[0];
    assert_eq!(
        (
            summary.id.as_str(),
            summary.key.as_str(),
            summary.title.as_str()
        ),
        ("ABC-1", "ABC-1", "First")
    );
    assert_eq!(summary.status.name, "In Progress");
    assert_eq!(summary.status.category, StatusCategory::InProgress);
    assert_eq!(summary.priority.as_deref(), Some("High"));
    assert_eq!(
        summary.assignee.as_ref().map(|who| who.name.as_str()),
        Some("Dana")
    );
    assert_eq!(summary.updated_at, "2026-01-02T03:04:05+07:00");

    let second = tracker
        .issues(query(IssueList::AssignedToMe), first.next)
        .await
        .expect("second page");
    assert_eq!(second.next, None);

    let sent = server.sent();
    assert_eq!(sent[0].method, "POST");
    assert_eq!(
        sent[0].url,
        "https://acme.atlassian.net/rest/api/3/search/jql"
    );
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("me@acme.test:{SECRET}"));
    assert_eq!(sent[0].authorization, format!("Basic {basic}"));
    assert_eq!(
        sent[0].body["jql"],
        "assignee = currentUser() ORDER BY updated DESC"
    );
    assert_eq!(sent[0].body.get("nextPageToken"), None);
    assert_eq!(sent[1].body["nextPageToken"], "t2");
}

#[gpui::test]
async fn server_lists_page_by_offset_with_a_bearer_token(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(
            200,
            json!({ "startAt": 0, "total": 2, "issues": [issue("ABC-1", "First")] }),
        )
        .answer(
            200,
            json!({ "startAt": 1, "total": 2, "issues": [issue("ABC-2", "Second")] }),
        );
    let tracker = tracker(SERVER, &server, cx);
    let first = tracker
        .issues(query(IssueList::ReportedByMe), None)
        .await
        .expect("first page");
    assert_eq!(first.next.as_deref(), Some("1"));
    let second = tracker
        .issues(query(IssueList::ReportedByMe), first.next)
        .await
        .expect("second page");
    assert_eq!(second.next, None);
    let sent = server.sent();
    assert_eq!(sent[0].url, "https://jira.acme.test/jira/rest/api/2/search");
    assert_eq!(sent[0].authorization, format!("Bearer {SECRET}"));
    assert_eq!(sent[0].body["startAt"], 0);
    assert_eq!(sent[1].body["startAt"], 1);
}

#[gpui::test]
async fn searches_are_quoted_and_typed_jql_goes_as_typed(cx: &mut TestAppContext) {
    let server = Server::default();
    for _ in 0..3 {
        server.answer(200, json!({ "issues": [], "isLast": true }));
    }
    let tracker = tracker(CLOUD, &server, cx);
    let in_project = |list| IssueQuery {
        list,
        container: Some("ABC".to_string()),
    };
    for query in [
        in_project(IssueList::Search("a \"quoted\" \\ word".to_string())),
        in_project(IssueList::RecentlyUpdated),
        in_project(IssueList::Jql("status = Done ORDER BY rank".to_string())),
    ] {
        tracker.issues(query, None).await.expect("searched");
    }
    let jql = server
        .sent()
        .iter()
        .map(|sent| sent.body["jql"].as_str().unwrap_or_default().to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        jql,
        [
            "project = \"ABC\" AND text ~ \"a \\\"quoted\\\" \\\\ word\" ORDER BY updated DESC",
            "project = \"ABC\" AND updated >= -30d ORDER BY updated DESC",
            "status = Done ORDER BY rank",
        ]
    );
}

#[gpui::test]
async fn refusals_say_what_happened(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(401, json!({}))
        .answer(403, json!({ "errorMessages": ["No permission."] }))
        .answer(404, json!({}))
        .answer(
            400,
            json!({ "errorMessages": [], "errors": { "jql": "Bad JQL." } }),
        )
        .answer_text(429, vec![("Retry-After", "30".to_string())], "slow down")
        .answer_text(200, Vec::new(), "<html>sign in</html>");
    let tracker = tracker(CLOUD, &server, cx);
    let mut errors = Vec::new();
    for _ in 0..6 {
        errors.push(tracker.viewer().await.expect_err("refused"));
    }
    let service = Service::Jira;
    assert_eq!(errors[0], TrackerError::SecretRejected { service });
    assert_eq!(
        errors[1],
        TrackerError::Forbidden {
            service,
            message: "No permission.".to_string()
        }
    );
    assert_eq!(errors[2], TrackerError::NotFound { service });
    assert_eq!(
        errors[3],
        TrackerError::Rejected {
            service,
            message: "jql: Bad JQL.".to_string()
        }
    );
    assert_eq!(
        errors[4],
        TrackerError::RateLimited {
            service,
            retry_after: Some(Duration::from_secs(30))
        }
    );
    assert!(errors[4].to_string().contains("Try again in 30 seconds."));
    assert!(matches!(errors[5], TrackerError::UnexpectedResponse { .. }));
}

#[gpui::test]
async fn a_redirect_is_refused_and_not_followed(cx: &mut TestAppContext) {
    let server = Server::default();
    server.answer_text(
        302,
        vec![("Location", "https://evil.test/steal?x=1".to_string())],
        "",
    );
    let tracker = tracker(SERVER, &server, cx);
    let error = tracker.viewer().await.expect_err("redirected");
    assert_eq!(
        error,
        TrackerError::Redirected {
            location: "https://evil.test".to_string()
        }
    );
    server.only();
}

#[gpui::test]
async fn a_lost_answer_to_a_write_may_have_been_applied(cx: &mut TestAppContext) {
    for (reply, may_have_applied) in [
        (Reply::Lost("connection reset"), true),
        (Reply::Refused, false),
        (
            Reply::Answer {
                status: 502,
                headers: Vec::new(),
                body: "bad gateway".to_string(),
            },
            true,
        ),
        (
            Reply::Answer {
                status: 201,
                headers: Vec::new(),
                body: "cut off {".to_string(),
            },
            true,
        ),
        (
            Reply::Answer {
                status: 400,
                headers: Vec::new(),
                body: "{}".to_string(),
            },
            false,
        ),
    ] {
        let server = Server::default();
        server.reply(reply);
        let tracker = tracker(CLOUD, &server, cx);
        let error = tracker
            .add_comment("ABC-1".to_string(), "hello".to_string())
            .await
            .expect_err("failed");
        assert_eq!(error.may_have_been_applied(), may_have_applied, "{error:?}");
        // Never sent again by itself.
        server.only();
    }
    // A read that got no answer can simply be asked again.
    let server = Server::default();
    server.reply(Reply::Lost("connection reset"));
    let error = tracker(CLOUD, &server, cx)
        .viewer()
        .await
        .expect_err("failed");
    assert!(matches!(error, TrackerError::Network { .. }), "{error:?}");
}

#[gpui::test]
async fn no_error_repeats_the_secret(cx: &mut TestAppContext) {
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("me@acme.test:{SECRET}"));
    let echo = format!("got {SECRET} and Basic {basic}");
    let server = Server::default();
    server
        .answer(400, json!({ "errorMessages": [echo] }))
        .answer(403, json!({ "message": echo }))
        .reply(Reply::Lost("bad header: s3cr3t-t0ken-value"));
    let tracker = tracker(CLOUD, &server, cx);
    for _ in 0..3 {
        let error = tracker.viewer().await.expect_err("refused");
        let shown = format!("{error} {error:?}");
        assert!(
            !shown.contains(SECRET) && !shown.contains(&basic),
            "{shown}"
        );
    }
}

#[gpui::test]
async fn an_issue_is_read_with_its_family(cx: &mut TestAppContext) {
    let description = json!({ "type": "doc", "version": 1, "content": [
        { "type": "paragraph", "content": [{ "type": "text", "text": "Body" }] },
    ] });
    let server = Server::default();
    server
        .answer(
            200,
            json!({ "key": "ABC-2", "fields": {
                "summary": "Title",
                "status": { "name": "To Do", "statusCategory": { "key": "new" } },
                "labels": ["bug", "ui"],
                "description": description,
                "parent": { "key": "ABC-1", "fields": {
                    "summary": "Epic", "status": { "name": "Done" } } },
            } }),
        )
        .answer(
            200,
            json!({ "issues": [issue("ABC-3", "Child")], "isLast": true }),
        );
    let detail = tracker(CLOUD, &server, cx)
        .issue("ABC-2".to_string())
        .await
        .expect("read");
    assert_eq!(detail.description, "Body");
    assert_eq!(detail.editable_description.as_deref(), Some("Body"));
    assert_eq!(detail.labels, ["bug", "ui"]);
    assert_eq!(detail.url, "https://acme.atlassian.net/browse/ABC-2");
    let parent = detail.parent.expect("a parent");
    assert_eq!(
        (parent.key.as_str(), parent.title.as_str()),
        ("ABC-1", "Epic")
    );
    assert_eq!(detail.children.expect("children")[0].key, "ABC-3");
    let sent = server.sent();
    assert!(
        sent[0]
            .url
            .starts_with("https://acme.atlassian.net/rest/api/3/issue/ABC-2?fields=")
    );
    assert_eq!(
        sent[1].body["jql"],
        "parent = \"ABC-2\" ORDER BY created ASC"
    );
}

#[gpui::test]
async fn server_text_is_shown_as_typed_and_sent_back_unchanged(cx: &mut TestAppContext) {
    let server = Server::default();
    server.answer(
        200,
        json!({ "key": "ABC-2", "fields": {
            "summary": "Title",
            "description": "h1. Heading\n*bold* [link|https://acme.test]",
            "subtasks": [{ "key": "ABC-3", "fields": { "summary": "Sub" } }],
        } }),
    );
    let detail = tracker(SERVER, &server, cx)
        .issue("ABC-2".to_string())
        .await
        .expect("read");
    assert_eq!(
        detail.editable_description.as_deref(),
        Some("h1. Heading\n*bold* [link|https://acme.test]")
    );
    assert_eq!(
        detail.description,
        "h1. Heading\\\n\\*bold\\* \\[link|https://acme.test\\]"
    );
    assert_eq!(detail.children.expect("children")[0].title, "Sub");
    server.only();
}

#[gpui::test]
async fn comments_page_and_are_sent_in_the_sites_format(cx: &mut TestAppContext) {
    let comment = |id: &str| {
        json!({ "id": id, "author": { "displayName": "Dana" },
                "created": "2026-01-02T03:04:05.000+0000",
                "body": { "type": "doc", "version": 1, "content": [
                    { "type": "paragraph", "content": [{ "type": "text", "text": "Hi" }] } ] } })
    };
    let server = Server::default();
    server
        .answer(
            200,
            json!({ "startAt": 0, "total": 2, "comments": [comment("1")] }),
        )
        .answer(201, comment("9"));
    let tracker = tracker(CLOUD, &server, cx);
    let page = tracker
        .comments("ABC-1".to_string(), None)
        .await
        .expect("read");
    assert_eq!(page.next.as_deref(), Some("1"));
    assert_eq!(
        (page.items[0].author.as_str(), page.items[0].body.as_str()),
        ("Dana", "Hi")
    );
    let added = tracker
        .add_comment("ABC-1".to_string(), "**yes**".to_string())
        .await
        .expect("sent");
    assert_eq!(added.id, "9");
    let sent = server.sent();
    assert_eq!(
        sent[1].url,
        "https://acme.atlassian.net/rest/api/3/issue/ABC-1/comment"
    );
    assert_eq!(
        sent[1].body["body"]["content"][0]["content"][0]["marks"][0]["type"],
        "strong"
    );
}

#[gpui::test]
async fn transitions_name_the_fields_they_need(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(
            200,
            json!({ "transitions": [
                { "id": "11", "name": "Start",
                  "to": { "name": "In Progress", "statusCategory": { "key": "indeterminate" } },
                  "fields": { "resolution": { "required": false, "name": "Resolution" } } },
                { "id": "31", "name": "Resolve", "to": { "name": "Done" },
                  "fields": {
                    "resolution": { "required": true, "name": "Resolution" },
                    "priority": { "required": true, "hasDefaultValue": true, "name": "Priority" } } },
            ] }),
        )
        .answer_text(204, Vec::new(), "");
    let tracker = tracker(CLOUD, &server, cx);
    let transitions = tracker
        .transitions("ABC-1".to_string())
        .await
        .expect("read");
    assert!(transitions[0].required_fields.is_empty());
    assert_eq!(transitions[1].required_fields, ["Resolution"]);
    tracker
        .transition("ABC-1".to_string(), "11".to_string())
        .await
        .expect("changed");
    let sent = server.sent();
    assert!(
        sent[0]
            .url
            .ends_with("/issue/ABC-1/transitions?expand=transitions.fields")
    );
    assert_eq!(sent[1].body, json!({ "transition": { "id": "11" } }));
}

#[gpui::test]
async fn people_assignment_title_and_new_issues(cx: &mut TestAppContext) {
    for (kind, user_field, people_parameter) in
        [(CLOUD, "accountId", "query"), (SERVER, "name", "username")]
    {
        let user = if kind == CLOUD {
            json!({ "accountId": "a1", "displayName": "Dana" })
        } else {
            json!({ "name": "dana", "displayName": "Dana" })
        };
        let server = Server::default();
        server
            .answer(200, json!([user]))
            .answer_text(204, Vec::new(), "")
            .answer_text(204, Vec::new(), "")
            .answer_text(204, Vec::new(), "")
            .answer(201, json!({ "id": "1000", "key": "ABC-9" }));
        let tracker = tracker(kind, &server, cx);
        let people = tracker
            .find_people("ABC-1".to_string(), "da na".to_string())
            .await
            .expect("found");
        assert_eq!(people[0].name, "Dana");
        tracker
            .assign("ABC-1".to_string(), Some(people[0].id.clone()))
            .await
            .expect("assigned");
        // The queue spaces writes a second apart.
        let unassign = cx
            .foreground_executor()
            .spawn(tracker.assign("ABC-1".to_string(), None));
        cx.executor().advance_clock(Duration::from_secs(2));
        unassign.await.expect("unassigned");
        let title = cx
            .foreground_executor()
            .spawn(tracker.set_title("ABC-1".to_string(), "New".to_string()));
        cx.executor().advance_clock(Duration::from_secs(2));
        title.await.expect("retitled");
        let created = cx
            .foreground_executor()
            .spawn(tracker.create_issue(NewIssue {
                container: "ABC".to_string(),
                issue_type: Some("10001".to_string()),
                title: "Made".to_string(),
                description: "".to_string(),
            }));
        cx.executor().advance_clock(Duration::from_secs(2));
        let created = created.await.expect("created");
        assert_eq!(created.key, "ABC-9");
        assert!(created.url.ends_with("/browse/ABC-9"));

        let sent = server.sent();
        assert!(
            sent[0]
                .url
                .contains(&format!("issueKey=ABC-1&{people_parameter}=da+na")),
            "{}",
            sent[0].url
        );
        assert_eq!(sent[1].body[user_field], json!(people[0].id));
        assert_eq!(sent[2].body[user_field], Value::Null);
        assert_eq!(sent[3].body, json!({ "fields": { "summary": "New" } }));
        assert_eq!(
            sent[4].body["fields"],
            json!({ "project": { "key": "ABC" }, "issuetype": { "id": "10001" },
                    "summary": "Made" })
        );
    }
}

#[gpui::test]
async fn projects_and_types_are_read_to_the_end(cx: &mut TestAppContext) {
    let server = Server::default();
    server
        .answer(
            200,
            json!({ "startAt": 0, "isLast": false,
                    "values": [{ "id": "1", "key": "ABC", "name": "Alpha" }] }),
        )
        .answer(
            200,
            json!({ "startAt": 1, "isLast": true,
                    "values": [{ "id": "2", "key": "DEF", "name": "Delta" }] }),
        )
        .answer(
            200,
            json!({ "total": 2, "issueTypes": [
                { "id": "1", "name": "Task" },
                { "id": "2", "name": "Sub-task", "subtask": true } ] }),
        );
    let tracker = tracker(CLOUD, &server, cx);
    let containers = tracker.containers().await.expect("read");
    assert_eq!(
        containers
            .iter()
            .map(|one| one.id.as_str())
            .collect::<Vec<_>>(),
        ["ABC", "DEF"]
    );
    let types = tracker.issue_types("ABC".to_string()).await.expect("read");
    assert_eq!(types.len(), 1, "a sub-task needs a parent: {types:?}");
    let sent = server.sent();
    assert!(sent[1].url.contains("startAt=1"));
    assert!(sent[2].url.contains("/issue/createmeta/ABC/issuetypes"));
}

#[gpui::test]
async fn a_key_that_would_leave_its_path_is_refused_before_sending(cx: &mut TestAppContext) {
    let server = Server::default();
    let error = tracker(CLOUD, &server, cx)
        .issue("..".to_string())
        .await
        .expect_err("refused");
    assert!(
        matches!(error, TrackerError::InvalidInput { .. }),
        "{error:?}"
    );
    assert!(server.sent().is_empty());
}
