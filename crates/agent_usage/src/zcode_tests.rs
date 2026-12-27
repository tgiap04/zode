use std::time::Duration;

use chrono::{DateTime, Utc};
use gpui::TestAppContext;
use serde_json::{Value, json};
use settings::GlmPlanSite;

use super::*;
use crate::{
    FailureKind, Reading, SourceState, UsageWindow, WindowKind,
    usage_machine::{Machine, Saved},
    usage_test_server::{Answer, Sent, Server, answer, handed},
    zcode_credentials::tests::{KEY, cli_home, write},
    zcode_team::TeamMemory,
};

const SAVED: &str = "made-up.saved-glm-key";
const MCP: WindowKind = WindowKind::Named {
    tag: "MCP",
    name: "MCP",
};

fn saved() -> Handed {
    handed(
        Machine::test("no-home-under-test", &[]),
        &[(API_KEY, SAVED)],
    )
}

fn from_files(home: &tempfile::TempDir) -> Handed {
    handed(Machine::test(home.path(), &[]), &[])
}

fn quota(limits: Value) -> Value {
    json!({"success": true, "code": 200, "data": {"level": "pro", "limits": limits}})
}

fn one_session() -> Value {
    quota(json!([{"type": "TOKENS_LIMIT", "unit": 3, "number": 5, "percentage": 12}]))
}

fn missing_plan() -> Value {
    json!({"success": false, "code": 500, "msg": "当前用户不存在coding plan"})
}

async fn read(server: &Server, handed: Handed, cx: &TestAppContext) -> Outcome {
    fetch(server.reach(cx), handed).await
}

fn reading(outcome: Outcome) -> Reading {
    match outcome {
        Outcome::Windows(reading) => reading,
        other => panic!("no reading: {other:?}"),
    }
}

/// The kind and words of a failure after which earlier numbers are kept.
fn kept(outcome: Outcome) -> (FailureKind, String) {
    match outcome {
        Outcome::Keep(failure) => (failure.kind, failure.message.to_string()),
        other => panic!("not kept: {other:?}"),
    }
}

fn window(kind: WindowKind, percent: u8, resets_at: Option<DateTime<Utc>>) -> UsageWindow {
    UsageWindow {
        percent,
        resets_at,
        label: None,
        kind,
        short_of_full: false,
    }
}

#[gpui::test]
async fn the_saved_key_is_sent_raw_to_the_chosen_plan_site_and_wins_over_zcode_s(
    cx: &mut TestAppContext,
) {
    let home = cli_home(KEY, "https://dev.bigmodel.cn/api");
    for (site, origin) in [
        (GlmPlanSite::ZAi, "https://api.z.ai"),
        (GlmPlanSite::Bigmodel, "https://open.bigmodel.cn"),
    ] {
        let server = Server::always(200, one_session());
        let mut given = handed(Machine::test(home.path(), &[]), &[(API_KEY, SAVED)]);
        given.options.glm_plan_site = site;

        read(&server, given, cx).await;

        let sent = server.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0].url,
            format!("{origin}/api/monitor/usage/quota/limit")
        );
        assert_eq!(sent[0].header("authorization"), Some(SAVED));
        assert!(sent[0].is_marked_secret("authorization"));
        assert_eq!(sent[0].header("accept-language"), Some("en-US,en"));
        assert_eq!(sent[0].header("content-type"), Some("application/json"));
        assert_eq!(sent[0].header("bigmodel-organization"), None);
    }
}

#[gpui::test]
async fn zcode_s_own_key_goes_to_the_host_its_config_names(cx: &mut TestAppContext) {
    let home = cli_home(KEY, "https://dev.bigmodel.cn/api/coding");
    let server = Server::always(200, one_session());

    let outcome = read(&server, from_files(&home), cx).await;

    let sent = server.sent();
    assert_eq!(
        sent[0].url,
        "https://dev.bigmodel.cn/api/monitor/usage/quota/limit"
    );
    assert_eq!(sent[0].header("authorization"), Some(KEY));
    assert_eq!(reading(outcome).plan, Some("pro".into()));
}

#[gpui::test]
async fn limits_become_the_session_weekly_and_monthly_windows(cx: &mut TestAppContext) {
    let soon = Utc::now() + Duration::from_secs(3_600);
    let week = Utc::now() + Duration::from_secs(6 * 86_400);
    let soon = DateTime::from_timestamp_millis(soon.timestamp_millis()).unwrap();
    let week = DateTime::from_timestamp_millis(week.timestamp_millis()).unwrap();
    let server = Server::always(
        200,
        quota(json!([
            {"type": "CREDIT_LIMIT", "unit": 6, "number": 1, "usage": 200, "remaining": 150,
             "percentage": 99, "nextResetTime": week.timestamp_millis()},
            {"type": "TOKENS_LIMIT", "unit": 3, "number": 5, "usage": 1000, "currentValue": 1500,
             "nextResetTime": soon.timestamp_millis()},
            // A length that is neither of the two shown.
            {"type": "TOKENS_LIMIT", "unit": 1, "number": 2, "percentage": 70},
            {"type": "TIME_LIMIT", "unit": 5, "number": 1, "percentage": 41.6, "nextResetTime": 0},
        ])),
    );

    let read_now = reading(read(&server, saved(), cx).await);

    assert_eq!(
        read_now.windows,
        [
            window(WindowKind::Session, 100, Some(soon)),
            window(WindowKind::Weekly, 25, Some(week)),
            window(MCP, 42, None),
        ]
    );
    assert_eq!(read_now.balance, None);
}

/// A five-hour window cannot end more than five hours from now.
#[gpui::test]
async fn a_session_reset_too_far_off_is_not_believed(cx: &mut TestAppContext) {
    let far = (Utc::now() + Duration::from_secs(6 * 3_600)).timestamp_millis();
    let server = Server::always(
        200,
        quota(
            json!([{"type": "TOKENS_LIMIT", "unit": 5, "number": 300, "percentage": 3,
                      "nextResetTime": far}]),
        ),
    );

    let read_now = reading(read(&server, saved(), cx).await);

    assert_eq!(read_now.windows, [window(WindowKind::Session, 3, None)]);
}

#[gpui::test]
async fn with_no_key_anywhere_nothing_is_asked_and_the_agent_stays_away(cx: &mut TestAppContext) {
    let server = Server::always(200, one_session());
    let empty = tempfile::tempdir().unwrap();
    let elsewhere = cli_home(KEY, "https://elsewhere.example/api");

    for home in [&empty, &elsewhere] {
        assert_eq!(read(&server, from_files(home), cx).await, Outcome::Absent);
    }
    assert_eq!(server.sent().len(), 0);
}

#[gpui::test]
async fn zcode_files_that_cannot_be_used_say_what_to_do(cx: &mut TestAppContext) {
    let server = Server::always(200, one_session());
    let sealed = tempfile::tempdir().unwrap();
    let v2 = sealed.path().join(".zcode/v2");
    write(
        &v2.join("provider_config.json"),
        json!({"schemaVersion": 1, "config": {
            "providerConfigRules": {"providerRules": []},
            "modelConfigRules": {"providerModelRules": [], "manualProviderModelRules": []},
            "defaultModelSelection": {
                "providerId": "account:zai-individual-coding-plan", "modelId": "m"},
        }})
        .to_string(),
    );
    write(
        &v2.join("credentials.json"),
        json!({"account-provider:account:zai-individual-coding-plan:identity":
               "enc:v2:os:0123456789abcdef01234567:a.b.c"})
        .to_string(),
    );
    let broken = tempfile::tempdir().unwrap();
    write(&broken.path().join(".zcode/v2/provider_config.json"), "{");

    assert_eq!(
        kept(read(&server, from_files(&sealed), cx).await),
        (
            FailureKind::Parse,
            "ZCode CLI credentials use OS keychain encryption and cannot be read automatically. \
             Save a GLM Coding Plan API key in Settings."
                .to_string()
        )
    );
    assert_eq!(
        kept(read(&server, from_files(&broken), cx).await),
        (
            FailureKind::Parse,
            "Could not read the selected ZCode CLI Coding Plan credential".to_string()
        )
    );
    assert_eq!(server.sent().len(), 0);
}

#[gpui::test]
async fn a_saved_key_that_cannot_be_read_stops_the_read(cx: &mut TestAppContext) {
    let server = Server::always(200, one_session());
    let home = cli_home(KEY, "https://api.z.ai");
    let mut locked = from_files(&home);
    locked.saved = Saved(vec![(API_KEY, Err(()))]);

    let outcome = read(&server, locked, cx).await;

    // What was read before may be of another key, so none of it stays.
    let Outcome::Clear(failure) = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(failure.kind, FailureKind::KeychainUnavailable);
    assert_eq!(server.sent().len(), 0);
}

/// Numbers of the account before are not shown as the account now chosen's.
#[gpui::test]
async fn an_account_changed_while_it_was_asked_about_shows_nothing(cx: &mut TestAppContext) {
    let home = cli_home(KEY, "https://api.z.ai");
    let changed = home.path().to_path_buf();
    let server = Server::new(move |_| {
        let other = cli_home("another-made-up-key", "https://api.z.ai");
        std::fs::copy(
            other.path().join(".zcode/cli/config.json"),
            changed.join(".zcode/cli/config.json"),
        )
        .unwrap();
        answer(200, one_session())
    });

    let outcome = read(&server, from_files(&home), cx).await;

    let Outcome::Clear(failure) = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(
        *failure.message,
        "ZCode Coding Plan account changed during refresh"
    );
}

#[gpui::test]
async fn each_refusal_says_what_it_is(cx: &mut TestAppContext) {
    use FailureKind::*;
    let waiting = |status| Answer {
        retry_after: Some("120"),
        ..answer(status, "")
    };
    let said = |body: Value| answer(200, body);
    let long = format!("{}{}", one_session(), " ".repeat(300_000));
    let cases = [
        (
            answer(401, ""),
            Server,
            "ZCode quota request failed (401)",
            false,
        ),
        (
            waiting(429),
            RateLimited,
            "ZCode quota request failed (429)",
            true,
        ),
        (
            waiting(503),
            Server,
            "ZCode quota request failed (503)",
            true,
        ),
        (
            waiting(403),
            Server,
            "ZCode quota request failed (403)",
            false,
        ),
        (
            answer(302, ""),
            Network,
            "ZCode quota request failed",
            false,
        ),
        (
            answer(200, "<html>"),
            Parse,
            "Could not parse ZCode quota response",
            false,
        ),
        (
            answer(200, &long),
            Parse,
            "Could not parse ZCode quota response",
            false,
        ),
        (
            said(json!([])),
            Parse,
            "Invalid ZCode quota response",
            false,
        ),
        (
            said(json!({"success": true, "data": {}})),
            Parse,
            "Invalid ZCode quota response",
            false,
        ),
        (
            said(json!({"success": true, "code": 1001, "msg": "no", "data": {"limits": []}})),
            Parse,
            "no",
            false,
        ),
        (
            said(json!({"success": false, "msg": format!("bad key {SAVED}")})),
            Parse,
            "bad key [redacted]",
            false,
        ),
        (
            said(json!({
                "success": false,
                "msg": format!("bad key {}\n{}", &SAVED[..6], &SAVED[6..]),
            })),
            Parse,
            "bad key [redacted]",
            false,
        ),
        (
            said(quota(json!([]))),
            Parse,
            "ZCode quota response contained no usable limits",
            false,
        ),
    ];
    for (reply, kind, message, waits) in cases {
        let server = self::Server::new(move |_| reply.clone());

        let outcome = read(&server, saved(), cx).await;

        let Outcome::Keep(failure) = outcome else {
            panic!("{message}: {outcome:?}");
        };
        assert_eq!((failure.kind, failure.message.as_str()), (kind, message));
        assert_eq!(failure.retry_at.is_some(), waits, "{message}");
        assert_eq!(server.sent().len(), 1, "{message}");
    }
}

/// A Team plan's key, with `projects` team projects of which `working` answers.
fn team_server(projects: usize, working: Option<usize>) -> Server {
    Server::new(move |sent: &Sent| {
        if sent.url.ends_with("/api/biz/customer/getCustomerInfo") {
            let listed: Vec<_> = (0..projects)
                .map(|index| json!({"projectType": 2, "projectId": format!("project-{index}")}))
                .collect();
            return answer(
                200,
                json!({"code": 200, "data": {"organizations": [{
                    "organizationId": " org-1 ",
                    "projects": listed.into_iter()
                        .chain([json!({"projectType": 1, "projectId": "personal"}),
                                json!({"projectType": "2", "projectId": "bad\nvalue"})])
                        .collect::<Vec<_>>(),
                }]}}),
            );
        }
        match sent.header("bigmodel-project") {
            None => answer(200, missing_plan()),
            Some(project)
                if Some(project) == working.map(|at| format!("project-{at}")).as_deref() =>
            {
                answer(200, one_session())
            }
            Some(_) => answer(200, json!({"success": false, "msg": "not this one"})),
        }
    })
}

fn with_memory(memory: &TeamMemory) -> Handed {
    let mut given = saved();
    given.team = memory.clone();
    given
}

fn asked(server: &Server) -> Vec<String> {
    server
        .sent()
        .iter()
        .map(|sent| match sent.header("bigmodel-project") {
            _ if sent.url.ends_with("getCustomerInfo") => "teams".to_string(),
            Some(project) => project.to_string(),
            None => "personal".to_string(),
        })
        .collect()
}

#[gpui::test]
async fn a_team_key_finds_its_project_and_asks_it_first_for_half_an_hour(cx: &mut TestAppContext) {
    let server = team_server(2, Some(1));
    let memory = TeamMemory::default();

    reading(read(&server, with_memory(&memory), cx).await);
    assert_eq!(
        asked(&server),
        ["personal", "teams", "project-0", "project-1"]
    );

    let found = server.sent().pop().unwrap();
    assert_eq!(
        found.url,
        "https://api.z.ai/api/monitor/usage/quota/limit?type=2"
    );
    assert_eq!(found.header("bigmodel-organization"), Some("org-1"));
    assert_eq!(found.header("authorization"), Some(SAVED));

    cx.executor().advance_clock(Duration::from_secs(29 * 60));
    reading(read(&server, with_memory(&memory), cx).await);
    assert_eq!(asked(&server)[4..], ["project-1"]);

    // Each good read renews it.
    cx.executor().advance_clock(Duration::from_secs(31 * 60));
    reading(read(&server, with_memory(&memory), cx).await);
    assert_eq!(
        asked(&server)[5..],
        ["personal", "teams", "project-0", "project-1"]
    );
}

#[gpui::test]
async fn at_most_three_projects_are_tried_in_a_read_and_the_next_goes_on(cx: &mut TestAppContext) {
    let server = team_server(5, Some(4));
    let memory = TeamMemory::default();

    let first = kept(read(&server, with_memory(&memory), cx).await);
    let second = reading(read(&server, with_memory(&memory), cx).await);

    assert_eq!(first, (FailureKind::Parse, "not this one".to_string()));
    assert_eq!(second.windows.len(), 1);
    assert_eq!(
        asked(&server),
        [
            "personal",
            "teams",
            "project-0",
            "project-1",
            "project-2",
            "personal",
            "teams",
            "project-3",
            "project-4"
        ]
    );
}

#[gpui::test]
async fn a_key_with_no_team_project_is_not_looked_up_again_for_a_quarter_hour(
    cx: &mut TestAppContext,
) {
    let server = team_server(0, None);
    let memory = TeamMemory::default();
    let hint = "No personal GLM Coding Plan found for this key. If this is a Team Coding Plan \
                key, automatic team lookup did not return a Team project.";

    for _ in 0..2 {
        let outcome = read(&server, with_memory(&memory), cx).await;
        assert_eq!(kept(outcome), (FailureKind::Parse, hint.to_string()));
    }
    assert_eq!(asked(&server), ["personal", "teams", "personal"]);

    cx.executor().advance_clock(Duration::from_secs(16 * 60));
    read(&server, with_memory(&memory), cx).await;
    assert_eq!(asked(&server)[3..], ["personal", "teams"]);
}

#[gpui::test]
async fn a_team_lookup_that_fails_says_so(cx: &mut TestAppContext) {
    use FailureKind::*;
    for (status, kind, message) in [
        (429, RateLimited, "ZCode team lookup rate limited (429)"),
        (500, Network, "ZCode team lookup failed"),
    ] {
        let server = self::Server::new(move |sent: &Sent| {
            if sent.url.ends_with("getCustomerInfo") {
                answer(status, "")
            } else {
                answer(200, missing_plan())
            }
        });

        let outcome = read(&server, saved(), cx).await;

        assert_eq!(kept(outcome), (kind, message.to_string()));
    }
}

/// Only the one answer that means a Team key starts a lookup.
#[gpui::test]
async fn another_error_looks_no_team_up(cx: &mut TestAppContext) {
    for body in [
        json!({"success": false, "code": 401, "msg": "no coding plan"}),
        json!({"success": false, "code": 500, "msg": "server busy"}),
    ] {
        let server = Server::always(200, body);

        read(&server, saved(), cx).await;

        assert_eq!(server.sent().len(), 1);
    }
}

#[gpui::test]
async fn the_key_is_in_no_failure_and_no_log_line(cx: &mut TestAppContext) {
    crate::test_support::install_log_capture();
    let echo = json!({"success": false, "msg": format!("{SAVED} {KEY}")});
    for (status, body) in [(401, SAVED.to_string()), (200, echo.to_string())] {
        let server = Server::always(status, body);

        let outcome = read(&server, saved(), cx).await;

        assert!(!format!("{outcome:?}").contains(SAVED), "{status}");
    }
    assert!(
        !crate::test_support::captured_log()
            .iter()
            .any(|line| line.contains(SAVED))
    );
}

/// The card of this agent after `outcomes`, applied a minute apart.
fn shown_after(outcomes: impl IntoIterator<Item = Outcome>) -> SourceState {
    let mut source = SourceState::new(project::AgentId::new("zcode-test".to_string()));
    let start = Utc::now();
    for (index, outcome) in outcomes.into_iter().enumerate() {
        source.apply(outcome, start + chrono::TimeDelta::minutes(index as i64));
    }
    source
}

#[gpui::test]
async fn a_failure_of_another_account_shows_none_of_the_last_one_s_numbers(
    cx: &mut TestAppContext,
) {
    let first = cli_home(KEY, "https://api.z.ai");
    let second = cli_home("made-up.second-glm-key", "https://api.z.ai");
    for status in [500, 429] {
        let good = Server::always(200, one_session());
        let bad = Server::always(status, json!({}));

        let source = shown_after([
            read(&good, from_files(&first), cx).await,
            read(&bad, from_files(&second), cx).await,
        ]);

        assert!(source.windows.is_empty(), "{status}");
        assert_eq!(source.plan, None, "{status}");
        assert!(source.failure.is_some(), "{status}");
    }
}

#[gpui::test]
async fn a_failure_of_the_same_account_keeps_its_numbers(cx: &mut TestAppContext) {
    let home = cli_home(KEY, "https://api.z.ai");
    for status in [500, 429] {
        let good = Server::always(200, one_session());
        let bad = Server::always(status, json!({}));

        let source = shown_after([
            read(&good, from_files(&home), cx).await,
            read(&bad, from_files(&home), cx).await,
            read(&bad, from_files(&home), cx).await,
        ]);

        assert_eq!(source.windows.len(), 1, "{status}");
        assert!(source.failure.is_some(), "{status}");
    }
}

/// A file that names nobody says nothing for the numbers read before it.
#[gpui::test]
async fn an_unreadable_credential_takes_the_last_account_s_numbers_with_it(
    cx: &mut TestAppContext,
) {
    let good = Server::always(200, one_session());
    let home = cli_home(KEY, "https://api.z.ai");
    let broken = tempfile::tempdir().unwrap();
    write(&broken.path().join(".zcode/v2/provider_config.json"), "{");

    let source = shown_after([
        read(&good, from_files(&home), cx).await,
        read(&good, from_files(&broken), cx).await,
    ]);

    assert!(source.windows.is_empty());
    assert_eq!(source.plan, None);
    assert_eq!(
        source.failure.map(|failure| failure.kind),
        Some(FailureKind::Parse)
    );
}
