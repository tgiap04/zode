use std::{path::Path, sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use gpui::TestAppContext;
use serde_json::{Value, json};

use super::*;
use crate::{
    FailureKind, Reading, UsageWindow, WindowKind,
    usage_machine::Machine,
    usage_test_cli::FakePrograms,
    usage_test_server::{Answer, Server, answer, handed},
    zcode_credentials::tests::write,
};

const TOKEN: &str = "made-up-kimi-token";
const URL: &str = "https://api.kimi.com/coding/v1/usages";

fn cli(name: &'static str) -> Arc<FakePrograms> {
    Arc::new(FakePrograms::new(
        vec![(name, "made-up/kimi".into())],
        |_| panic!("kimi is never run"),
    ))
}

fn in_an_hour() -> i64 {
    Utc::now().timestamp() + 3600
}

fn token_file(token: &str, expires_at: i64) -> String {
    json!({"access_token": token, "expires_at": expires_at}).to_string()
}

fn signed_in(token: &str) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    write(
        &home.path().join(".kimi-code/credentials/kimi-code.json"),
        token_file(token, in_an_hour()),
    );
    home
}

fn given(home: &Path, variables: &[(&str, &str)]) -> Handed {
    handed(
        Machine::test(home, variables).with_programs(cli("kimi").programs()),
        &[],
    )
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

fn kept(outcome: Outcome) -> (FailureKind, String) {
    match outcome {
        Outcome::Keep(failure) => (failure.kind, failure.message.to_string()),
        other => panic!("not kept: {other:?}"),
    }
}

fn weekly() -> Value {
    json!({"usage": {"limit": "100", "used": "20"}})
}

fn window(kind: WindowKind, percent: u8, resets_at: Option<&str>) -> UsageWindow {
    UsageWindow {
        percent,
        resets_at: resets_at.map(|at| {
            DateTime::parse_from_rfc3339(at)
                .unwrap()
                .with_timezone(&Utc)
        }),
        label: None,
        kind,
        short_of_full: false,
    }
}

#[gpui::test]
async fn nothing_is_shown_without_the_cli_or_a_token_file(cx: &mut TestAppContext) {
    let server = Server::always(200, weekly());
    let home = signed_in(TOKEN);
    let none = Arc::new(FakePrograms::default());
    let machine = Machine::test(home.path(), &[]).with_programs(none.programs());
    assert_eq!(
        read(&server, handed(machine, &[]), cx).await,
        Outcome::Absent
    );
    assert_eq!(none.looked_for(), ["kimi", "kimi-code"]);

    let empty = tempfile::tempdir().unwrap();
    assert_eq!(
        read(&server, given(empty.path(), &[]), cx).await,
        Outcome::Absent
    );
    assert_eq!(server.sent().len(), 0);

    // The launcher's other name will do.
    let machine = Machine::test(home.path(), &[]).with_programs(cli("kimi-code").programs());
    reading(read(&server, handed(machine, &[]), cx).await);
}

#[gpui::test]
async fn the_usage_is_asked_with_the_token_and_mapped(cx: &mut TestAppContext) {
    let home = signed_in(TOKEN);
    let server = Server::always(
        200,
        json!({
            "usage": {"limit": "200", "remaining": "50", "resetTime": "2099-01-08T00:00:00Z"},
            "limits": [
                {"window": {"duration": 1, "timeUnit": "TIME_UNIT_DAY"},
                 "detail": {"limit": 100, "used": 90}},
                {"window": {"duration": 5, "timeUnit": "TIME_UNIT_HOUR"},
                 "detail": {"limit": "100", "used": "12", "resetAt": "2099-01-01T05:00:00Z"}}
            ],
            "usages": {"limit_month_total": {"used_ratio": "0.5", "reset_time": "2099-02-01T00:00:00Z"}}
        }),
    );

    let reading = reading(read(&server, given(home.path(), &[]), cx).await);

    assert_eq!(
        reading.windows,
        [
            window(WindowKind::Session, 12, Some("2099-01-01T05:00:00Z")),
            window(WindowKind::Weekly, 75, Some("2099-01-08T00:00:00Z")),
            window(
                WindowKind::Span(Duration::from_secs(30 * 24 * 60 * 60)),
                50,
                Some("2099-02-01T00:00:00Z")
            ),
        ]
    );
    let sent = server.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, URL);
    assert_eq!(
        sent[0].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
    assert!(sent[0].is_marked_secret("authorization"));
    assert_eq!(sent[0].header("accept"), Some("application/json"));
}

#[gpui::test]
async fn a_blank_number_is_not_nought(cx: &mut TestAppContext) {
    let home = signed_in(TOKEN);
    let server = Server::always(
        200,
        json!({
            "usage": {"limit": "100", "used": " ", "remaining": "20"},
            "limits": [{"window": {"duration": 300, "timeUnit": "MINUTE"},
                        "detail": {"limit": "100", "remaining": ""}}],
            "usages": {"limit_month_total": {"used_ratio": ""}}
        }),
    );
    let reading = reading(read(&server, given(home.path(), &[]), cx).await);
    assert_eq!(reading.windows, [window(WindowKind::Weekly, 80, None)]);
}

#[gpui::test]
async fn a_window_far_from_five_hours_goes_by_its_length(cx: &mut TestAppContext) {
    let home = signed_in(TOKEN);
    let server = Server::always(
        200,
        json!({"limits": [{"window": {"duration": 3600, "timeUnit": "SECOND"},
                           "detail": {"limit": 10, "used": 1}}]}),
    );
    let reading = reading(read(&server, given(home.path(), &[]), cx).await);
    assert_eq!(
        reading.windows,
        [window(
            WindowKind::Span(Duration::from_secs(3600)),
            10,
            None
        )]
    );
}

#[test]
fn a_token_within_five_seconds_of_its_end_is_not_used() {
    let now = 1_000_000;
    assert!(is_fresh(Some(now as f64 + 6.0), now));
    assert!(!is_fresh(Some(now as f64 + 5.0), now));
    assert!(!is_fresh(Some(now as f64 - 1.0), now));
    assert!(!is_fresh(None, now));
}

#[gpui::test]
async fn a_lapsed_token_is_left_for_kimi_to_renew(cx: &mut TestAppContext) {
    let home = signed_in(TOKEN);
    write(
        &home.path().join(".kimi-code/credentials/kimi-code.json"),
        token_file(TOKEN, Utc::now().timestamp() + 3),
    );
    let server = Server::always(200, weekly());
    let (kind, message) = kept(read(&server, given(home.path(), &[]), cx).await);
    assert_eq!(kind, FailureKind::DelegatedRefresh);
    assert_eq!(
        message,
        "Kimi session expired — run kimi on the computer running Zode, then retry usage."
    );
    assert_eq!(server.sent().len(), 0);
}

// `printf '%s' '{"oauthHost":"https://auth.kimi.com","baseUrl":"https://kimi.example.test/v1"}' | sha256sum`
const EXAMPLE_TOKEN_NAME: &str = "kimi-code-env-c38d324278ff8b02";

#[gpui::test]
async fn another_base_url_has_a_token_file_of_its_own(cx: &mut TestAppContext) {
    let home = signed_in("made-up-token-of-the-default-address");
    let data = home.path().join(".kimi-code");
    write(
        &data.join("config.toml"),
        "[providers.\"managed:kimi-code\"]\nbase_url = \"https://kimi.example.test/v1\"\n",
    );
    write(
        &data.join(format!("credentials/{EXAMPLE_TOKEN_NAME}.json")),
        token_file(TOKEN, in_an_hour()),
    );
    let server = Server::always(200, weekly());

    reading(read(&server, given(home.path(), &[]), cx).await);

    assert_eq!(server.sent()[0].url, "https://kimi.example.test/v1/usages");
    assert_eq!(
        server.sent()[0].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );

    // The same address from the variable names the same file, and wins over
    // the config's sign-in host.
    write(
        &data.join("config.toml"),
        "[providers.\"managed:kimi-code\"]\nbase_url = \"https://other.example.test\"\n\
         [providers.\"managed:kimi-code\".oauth]\noauth_host = \"https://sign.example.test\"\n",
    );
    let server = Server::always(200, weekly());
    let moved = [("KIMI_CODE_BASE_URL", "https://kimi.example.test/v1//")];
    reading(read(&server, given(home.path(), &moved), cx).await);
    assert_eq!(server.sent()[0].url, "https://kimi.example.test/v1/usages");
}

#[gpui::test]
async fn the_home_variable_moves_the_sign_in(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    write(
        &other.path().join("credentials/kimi-code.json"),
        token_file(TOKEN, in_an_hour()),
    );
    let server = Server::always(200, weekly());
    let moved = [("KIMI_CODE_HOME", other.path().to_str().unwrap())];
    reading(read(&server, given(home.path(), &moved), cx).await);
    assert_eq!(server.sent()[0].url, URL);
}

#[gpui::test]
async fn an_address_in_the_clear_is_refused(cx: &mut TestAppContext) {
    let home = signed_in(TOKEN);
    let server = Server::always(200, weekly());
    for variables in [
        [("KIMI_CODE_BASE_URL", "http://kimi.example.test/v1")],
        [("KIMI_CODE_BASE_URL", "kimi.example.test/v1")],
    ] {
        let data = home.path().join(".kimi-code");
        let name = crate::kimi_config::resolve("", |name| {
            variables
                .iter()
                .find(|(known, _)| *known == name)
                .map(|(_, value)| value.to_string())
        })
        .token_name;
        write(
            &data.join(format!("credentials/{name}.json")),
            token_file(TOKEN, in_an_hour()),
        );
        let outcome = read(&server, given(home.path(), &variables), cx).await;
        assert_eq!(
            kept(outcome),
            (
                FailureKind::Unknown,
                "Kimi base URL must use HTTPS".to_string()
            )
        );
    }
    assert_eq!(server.sent().len(), 0);
}

#[gpui::test]
async fn each_failure_keeps_the_numbers_and_says_why(cx: &mut TestAppContext) {
    let home = signed_in(TOKEN);
    for (status, body, kind, message) in [
        (
            401,
            "{}",
            FailureKind::Unknown,
            "Kimi usage request unauthorized (HTTP 401)",
        ),
        (
            403,
            "{}",
            FailureKind::Unknown,
            "Kimi usage request unauthorized (HTTP 403)",
        ),
        (
            429,
            "{}",
            FailureKind::RateLimited,
            "Kimi usage request failed (HTTP 429)",
        ),
        (
            503,
            TOKEN,
            FailureKind::Unknown,
            "Kimi usage request failed (HTTP 503)",
        ),
        (
            200,
            "nonsense",
            FailureKind::Parse,
            "Kimi usage response could not be parsed",
        ),
        (
            200,
            "{}",
            FailureKind::Unknown,
            "Kimi usage response did not include quota windows",
        ),
    ] {
        let server = Server::always(status, body);
        let outcome = read(&server, given(home.path(), &[]), cx).await;
        assert!(!format!("{outcome:?}").contains(TOKEN));
        assert_eq!(kept(outcome), (kind, message.to_string()), "{status}");
    }
}

#[gpui::test]
async fn a_rate_limit_waits_as_long_as_kimi_says(cx: &mut TestAppContext) {
    let home = signed_in(TOKEN);
    for (status, retry_after, wait) in [
        (429, Some("90"), Some(90)),
        (429, None, None),
        (429, Some("soon"), None),
        (503, Some("90"), None),
    ] {
        let server = Server::new(move |_| Answer {
            retry_after,
            ..answer(status, "{}")
        });
        let before = Utc::now();
        let outcome = read(&server, given(home.path(), &[]), cx).await;
        let Outcome::Keep(failure) = outcome else {
            panic!("{status}: {outcome:?}");
        };
        let waited = failure.retry_at.map(|at| (at - before).num_seconds());
        match wait {
            Some(wait) => assert!(
                waited.is_some_and(|waited| (wait..=wait + 1).contains(&waited)),
                "{status} {retry_after:?}: {waited:?}"
            ),
            None => assert_eq!(waited, None, "{status} {retry_after:?}"),
        }
    }
}

#[gpui::test]
async fn a_token_file_that_is_not_one_is_said(cx: &mut TestAppContext) {
    crate::test_support::install_log_capture();
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join(".kimi-code/credentials/kimi-code.json");
    let server = Server::always(200, weekly());
    let secretly_broken = format!("{{\"access_token\": \"{TOKEN}\"");
    for (content, kind, message) in [
        (
            secretly_broken.as_str(),
            FailureKind::Parse,
            "Kimi credentials file is invalid",
        ),
        ("7", FailureKind::Parse, "Kimi credentials file is invalid"),
        (
            "{\"expires_at\": 9}",
            FailureKind::Unknown,
            "Kimi credentials file is missing an access token",
        ),
    ] {
        write(&file, content);
        let outcome = read(&server, given(home.path(), &[]), cx).await;
        assert!(!format!("{outcome:?}").contains(TOKEN));
        assert_eq!(kept(outcome), (kind, message.to_string()));
    }
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let outcome = read(&server, given(home.path(), &[]), cx).await;
    assert_eq!(
        kept(outcome),
        (
            FailureKind::Unknown,
            "Unable to read Kimi credentials".to_string()
        )
    );
    assert!(
        !crate::test_support::captured_log()
            .iter()
            .any(|line| line.contains(TOKEN))
    );
}

/// A relative one would be looked for in whatever project Zode was started in.
#[gpui::test]
async fn a_home_variable_that_is_not_absolute_is_not_followed(cx: &mut TestAppContext) {
    let home = signed_in(TOKEN);
    let project = tempfile::tempdir_in(".").unwrap();
    write(
        &project.path().join("credentials/kimi-code.json"),
        token_file("made-up-planted", in_an_hour()),
    );
    let relative = project.path().file_name().unwrap().to_str().unwrap();
    let server = Server::always(200, weekly());

    let moved = [("KIMI_CODE_HOME", relative)];
    reading(read(&server, given(home.path(), &moved), cx).await);

    let own = format!("Bearer {TOKEN}");
    assert_eq!(server.sent()[0].header("authorization"), Some(own.as_str()));
}
