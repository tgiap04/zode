use std::{path::Path, sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use gpui::TestAppContext;
use serde_json::{Value, json};

use super::*;
use crate::{
    FailureKind, Reading, UsageWindow, WindowKind,
    mistral_vibe_credentials::dotenv_key,
    usage_machine::{Machine, ReaderMemory},
    usage_test_cli::FakeKeyring,
    usage_test_server::{Answer, Server, answer, handed},
    zcode_credentials::tests::write,
};

const URL: &str = "https://api.mistral.ai/v1/billing/budget";
const FROM_ENV: &str = "made-up-key-from-the-environment";
const FROM_FILE: &str = "made-up-key-from-the-dotenv-file";
const FROM_KEYRING: &str = "made-up-key-from-the-keyring-1234";
const ID_TOKEN: &str = "made-up.id.token";

/// A home whose `.vibe` holds a config, as a set-up Vibe does.
fn vibe_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    write(&home.path().join(".vibe/config.toml"), "a = 1\n");
    home
}

fn oidc(expires_in: i64, tenant: Value) -> String {
    json!({
        "id_token": ID_TOKEN,
        "id_token_expires_at": Utc::now().timestamp() + expires_in,
        "tenant": tenant
    })
    .to_string()
}

fn tenant() -> Value {
    json!({"selection": "", "organization_id": "made-up-org", "workspace_id": "made-up-space"})
}

fn given(home: &Path, variables: &[(&str, &str)], keyring: &Arc<FakeKeyring>) -> Handed {
    handed(
        Machine::test(home, variables).with_keyring(keyring.keyring()),
        &[],
    )
}

async fn read(server: &Server, handed: Handed, cx: &TestAppContext) -> Outcome {
    fetch(server.reach(cx), handed).await
}

fn budget() -> Value {
    json!({"vibe_budget": {"usage_percentage": 12.4, "initial_budget": 20,
                           "reset_at": "2099-01-01T00:00:00Z"}})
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

fn bearer(server: &Server) -> String {
    let sent = server.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, URL);
    assert!(sent[0].is_marked_secret("authorization"));
    sent[0].header("authorization").unwrap().to_string()
}

#[gpui::test]
async fn the_first_source_that_has_a_sign_in_wins(cx: &mut TestAppContext) {
    let home = vibe_home();
    let keyring = Arc::new(FakeKeyring::holding(&[("vibe", FROM_KEYRING)]));
    let dotenv = home.path().join(".vibe/.env");
    write(&dotenv, format!("MISTRAL_API_KEY={FROM_FILE}\n"));

    let server = Server::always(200, budget());
    let variables = [("MISTRAL_API_KEY", FROM_ENV)];
    reading(read(&server, given(home.path(), &variables, &keyring), cx).await);
    assert_eq!(bearer(&server), format!("Bearer {FROM_ENV}"));

    let server = Server::always(200, budget());
    let blank = [("MISTRAL_API_KEY", "  ")];
    reading(read(&server, given(home.path(), &blank, &keyring), cx).await);
    assert_eq!(bearer(&server), format!("Bearer {FROM_FILE}"));
    assert_eq!(keyring.asked(), Vec::<&str>::new());

    std::fs::remove_file(&dotenv).unwrap();
    let server = Server::always(200, budget());
    reading(read(&server, given(home.path(), &[], &keyring), cx).await);
    assert_eq!(bearer(&server), format!("Bearer {FROM_KEYRING}"));
    assert_eq!(keyring.asked(), ["ai.mistral.vibe", "vibe"]);

    // Text that is no key is passed over for the sign-in.
    let keyring = Arc::new(FakeKeyring::holding(&[
        ("ai.mistral.vibe", "not a key at all, being words"),
        ("ai.mistral.vibe.oidc", &oidc(3600, tenant())),
    ]));
    let server = Server::always(200, budget());
    reading(read(&server, given(home.path(), &[], &keyring), cx).await);
    assert_eq!(bearer(&server), format!("Bearer {ID_TOKEN}"));
    assert_eq!(
        server.sent()[0].header("x-external-organization-id"),
        Some("made-up-org")
    );
    assert_eq!(
        server.sent()[0].header("x-external-workspace-id"),
        Some("made-up-space")
    );
    assert_eq!(
        keyring.asked(),
        ["ai.mistral.vibe", "vibe", "ai.mistral.vibe.oidc"]
    );
}

#[gpui::test]
async fn the_budget_is_one_monthly_window(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    write(
        &other.path().join(".env"),
        format!("MISTRAL_API_KEY={FROM_FILE}"),
    );
    let server = Server::always(
        200,
        json!({"vibe_budget": {"usage_percentage": 140, "initial_budget": 20,
                               "reset_at": "2099-01-01T00:00:00Z"}}),
    );
    let moved = [("VIBE_HOME", other.path().to_str().unwrap())];
    let keyring = Arc::default();

    let reading = reading(read(&server, given(home.path(), &moved, &keyring), cx).await);

    assert_eq!(
        reading.windows,
        [UsageWindow {
            percent: 100,
            resets_at: Some(
                DateTime::parse_from_rfc3339("2099-01-01T00:00:00Z")
                    .unwrap()
                    .with_timezone(&Utc)
            ),
            label: None,
            kind: WindowKind::Span(Duration::from_secs(30 * 24 * 60 * 60)),
            short_of_full: false,
        }]
    );
    assert!(reading.account.is_some());
}

#[gpui::test]
async fn the_keyring_is_left_alone_where_vibe_was_never_set_up(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let keyring = Arc::new(FakeKeyring::holding(&[("vibe", FROM_KEYRING)]));
    let server = Server::always(200, budget());
    let outcome = read(&server, given(home.path(), &[], &keyring), cx).await;
    assert_eq!(outcome, Outcome::Absent);
    assert_eq!(keyring.asked(), Vec::<&str>::new());

    // A person pressing refresh has it looked in all the same.
    let memory = ReaderMemory::default();
    memory.vibe.ask_again();
    let mut handed = given(home.path(), &[], &keyring);
    handed.memory = memory;
    reading(read(&server, handed, cx).await);
    assert_eq!(keyring.asked(), ["ai.mistral.vibe", "vibe"]);
}

#[gpui::test]
async fn an_empty_keyring_is_asked_again_after_ten_minutes(cx: &mut TestAppContext) {
    let home = vibe_home();
    let keyring = Arc::new(FakeKeyring::default());
    let server = Server::always(200, budget());
    let memory = ReaderMemory::default();
    let ask = async |cx: &mut TestAppContext| {
        let mut handed = given(home.path(), &[], &keyring);
        handed.memory = memory.clone();
        let outcome = read(&server, handed, cx).await;
        assert_eq!(outcome, Outcome::Absent);
        keyring.asked().len()
    };

    assert_eq!(ask(cx).await, 3);
    cx.executor()
        .advance_clock(Duration::from_secs(10 * 60 - 1));
    assert_eq!(ask(cx).await, 3);
    cx.executor().advance_clock(Duration::from_secs(1));
    assert_eq!(ask(cx).await, 6);

    // A change to Vibe's config is a sign-in that may have happened.
    write(&home.path().join(".vibe/config.toml"), "a = 1234\n");
    assert_eq!(ask(cx).await, 9);

    memory.vibe.ask_again();
    assert_eq!(ask(cx).await, 12);
    assert_eq!(ask(cx).await, 12, "one press, one look");
}

#[gpui::test]
async fn a_keyring_that_cannot_be_read_says_so_and_is_not_remembered(cx: &mut TestAppContext) {
    let home = vibe_home();
    let keyring = Arc::new(FakeKeyring::locked("ai.mistral.vibe"));
    let server = Server::always(200, budget());
    let memory = ReaderMemory::default();
    for asked in [1, 2] {
        let mut handed = given(home.path(), &[], &keyring);
        handed.memory = memory.clone();
        assert_eq!(
            kept(read(&server, handed, cx).await),
            (
                FailureKind::KeychainUnavailable,
                "Unable to read the Mistral Vibe keyring".to_string()
            )
        );
        assert_eq!(keyring.asked().len(), asked);
    }
    assert_eq!(server.sent().len(), 0);
}

/// M-B: the row stays with its numbers, and is hidden only while Vibe was never
/// read.
#[gpui::test]
async fn a_silent_keyring_keeps_the_numbers_and_hides_only_a_vibe_never_read(
    cx: &mut TestAppContext,
) {
    let home = vibe_home();
    let locked = Arc::new(FakeKeyring::locked("ai.mistral.vibe"));
    let server = Server::always(200, budget());
    let silent = read(&server, given(home.path(), &[], &locked), cx).await;
    let answered = Arc::new(FakeKeyring::holding(&[("vibe", FROM_KEYRING)]));
    let answered = read(&server, given(home.path(), &[], &answered), cx).await;

    let now = Utc::now();
    let mut vibe = crate::SourceState::new_absent("mistral-vibe".into());
    vibe.apply(silent.clone(), now);
    assert!(vibe.absent);

    vibe.apply(answered, now);
    vibe.apply(silent.clone(), now + chrono::TimeDelta::minutes(5));
    assert!(!vibe.absent);
    assert_eq!(vibe.windows.len(), 1);
    assert_eq!(
        vibe.failure.as_ref().map(|failure| failure.kind),
        Some(FailureKind::KeychainUnavailable)
    );

    // Too old to show, with the reason still given.
    vibe.apply(silent, now + chrono::TimeDelta::minutes(31));
    assert!(!vibe.absent && vibe.windows.is_empty() && vibe.failure.is_some());
}

#[gpui::test]
async fn a_browser_sign_in_is_left_for_vibe_to_renew(cx: &mut TestAppContext) {
    let home = vibe_home();
    let server = Server::always(200, budget());
    for tokens in [oidc(30, tenant()), oidc(3600, Value::Null)] {
        let keyring = Arc::new(FakeKeyring::holding(&[("ai.mistral.vibe.oidc", &tokens)]));
        let outcome = read(&server, given(home.path(), &[], &keyring), cx).await;
        assert_eq!(
            kept(outcome),
            (
                FailureKind::DelegatedRefresh,
                "Mistral Vibe session expired — run vibe, then retry usage.".to_string()
            )
        );
    }
    assert_eq!(server.sent().len(), 0);

    // Nothing to sign in with is no sign-in.
    let keyring = Arc::new(FakeKeyring::holding(&[(
        "ai.mistral.vibe.oidc",
        "{\"id_token\": \"\"}",
    )]));
    let outcome = read(&server, given(home.path(), &[], &keyring), cx).await;
    assert_eq!(outcome, Outcome::Absent);
}

#[gpui::test]
async fn macos_is_not_asked_to_hand_over_a_browser_sign_in(cx: &mut TestAppContext) {
    let home = vibe_home();
    let server = Server::always(200, budget());
    let mut keyring = FakeKeyring::holding(&[("ai.mistral.vibe.oidc", "attributes")]);
    keyring.macos = true;
    let keyring = Arc::new(keyring);
    let outcome = read(&server, given(home.path(), &[], &keyring), cx).await;
    assert_eq!(
        kept(outcome),
        (
            FailureKind::KeychainUnavailable,
            "Signed in to Mistral Vibe with a browser login, which Zode cannot read on macOS \
             without a Keychain prompt. Set MISTRAL_API_KEY or sign in to Vibe with an API key."
                .to_string()
        )
    );
    assert_eq!(server.sent().len(), 0);
}

#[gpui::test]
async fn each_refusal_says_what_it_is(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let variables = [("MISTRAL_API_KEY", FROM_ENV)];
    let no_keyring = Arc::default();
    for (status, kind, message) in [
        (
            401,
            FailureKind::StaleToken,
            "Mistral API key was rejected (HTTP 401)",
        ),
        (
            403,
            FailureKind::MissingScope,
            "Mistral Vibe usage needs permission to view organization usage",
        ),
        (
            429,
            FailureKind::RateLimited,
            "Mistral Vibe usage request was rate limited",
        ),
        (
            500,
            FailureKind::Server,
            "Mistral Vibe usage request failed (HTTP 500)",
        ),
        (
            418,
            FailureKind::Unknown,
            "Mistral Vibe usage request failed (HTTP 418)",
        ),
        (
            302,
            FailureKind::Unknown,
            "Mistral Vibe usage request failed (HTTP 302)",
        ),
    ] {
        let server = Server::new(move |_| Answer {
            retry_after: Some("120"),
            ..answer(status, FROM_ENV)
        });
        let outcome = read(&server, given(home.path(), &variables, &no_keyring), cx).await;
        assert!(!format!("{outcome:?}").contains(FROM_ENV));
        let Outcome::Keep(failure) = outcome else {
            panic!("{status}");
        };
        assert_eq!((failure.kind, failure.message.as_str()), (kind, message));
        assert_eq!(failure.retry_at.is_some(), status == 429);
        assert!(failure.account.is_some(), "{status}");
    }

    // The same refusal of a browser sign-in is Vibe's to mend.
    let home = vibe_home();
    let keyring = Arc::new(FakeKeyring::holding(&[(
        "ai.mistral.vibe.oidc",
        &oidc(3600, tenant()),
    )]));
    let server = Server::always(401, "{}");
    let outcome = read(&server, given(home.path(), &[], &keyring), cx).await;
    assert_eq!(kept(outcome).0, FailureKind::DelegatedRefresh);
}

#[gpui::test]
async fn an_account_with_no_budget_has_no_row(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let variables = [("MISTRAL_API_KEY", FROM_ENV)];
    let keyring = Arc::default();
    for (status, body) in [
        (404, "{}".to_string()),
        (200, "{}".to_string()),
        (200, json!({"vibe_budget": null}).to_string()),
        (
            200,
            json!({"vibe_budget": {"usage_percentage": 5, "initial_budget": 0}}).to_string(),
        ),
    ] {
        let server = Server::always(status, &body);
        let outcome = read(&server, given(home.path(), &variables, &keyring), cx).await;
        assert_eq!(outcome, Outcome::Absent, "{status} {body}");
    }
    let server = Server::always(200, "nonsense");
    let outcome = read(&server, given(home.path(), &variables, &keyring), cx).await;
    assert_eq!(
        kept(outcome),
        (
            FailureKind::Parse,
            "Mistral Vibe usage request failed".to_string()
        )
    );
    for body in [
        "[]".to_string(),
        json!({"vibe_budget": 3}).to_string(),
        json!({"vibe_budget": {"usage_percentage": "5", "initial_budget": 1}}).to_string(),
    ] {
        let server = Server::always(200, &body);
        let outcome = read(&server, given(home.path(), &variables, &keyring), cx).await;
        assert_eq!(
            kept(outcome),
            (
                FailureKind::Parse,
                "Mistral Vibe usage response was invalid".to_string()
            ),
            "{body}"
        );
    }
}

#[test]
fn a_dotenv_file_is_read_as_vibe_reads_it() {
    let key = |content: &str| dotenv_key(content).map(|key| key.to_string());
    assert_eq!(
        key("OTHER=1\nMISTRAL_API_KEY=abc123 # note\n").as_deref(),
        Some("abc123")
    );
    assert_eq!(
        key("export MISTRAL_API_KEY=\"a b#c\"\r\n").as_deref(),
        Some("a b#c")
    );
    assert_eq!(
        key("MISTRAL_API_KEY='first'\nMISTRAL_API_KEY=second").as_deref(),
        Some("second")
    );
    assert_eq!(key("MY_MISTRAL_API_KEY=nope\nMISTRAL_API_KEY="), None);
    assert_eq!(
        key("OTHER=\"spans\nMISTRAL_API_KEY=inside\nit\"\n# MISTRAL_API_KEY=commented\n"),
        None
    );
}

/// A relative one would be looked for in whatever project Zode was started in.
#[gpui::test]
async fn a_home_variable_that_is_not_absolute_is_not_followed(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    write(
        &home.path().join(".vibe/.env"),
        format!("MISTRAL_API_KEY={FROM_FILE}"),
    );
    let project = tempfile::tempdir_in(".").unwrap();
    write(
        &project.path().join(".env"),
        "MISTRAL_API_KEY=made-up-planted-key",
    );
    let relative = project.path().file_name().unwrap().to_str().unwrap();
    let server = Server::always(200, budget());

    let moved = [("VIBE_HOME", relative)];
    reading(read(&server, given(home.path(), &moved, &Arc::default()), cx).await);

    assert_eq!(bearer(&server), format!("Bearer {FROM_FILE}"));
}
