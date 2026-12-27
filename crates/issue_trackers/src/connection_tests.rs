use gpui::TestAppContext;

use crate::connection::{Secret, TrackerKind, origin_of, parse_site};
use crate::error::TrackerError;
use crate::test_http::{Keychain, SECRET, connection};

#[test]
fn a_site_is_https_or_this_machine_and_carries_nothing_else() {
    let cloud = TrackerKind::JiraCloud;
    let server = TrackerKind::JiraServer;
    for (kind, typed, expected) in [
        (cloud, "acme.atlassian.net", "https://acme.atlassian.net"),
        (
            cloud,
            " https://acme.atlassian.net/ ",
            "https://acme.atlassian.net",
        ),
        (server, "https://acme.test/jira/", "https://acme.test/jira"),
        (server, "http://localhost:8080", "http://localhost:8080"),
        (
            server,
            "http://127.0.0.1:8080/jira",
            "http://127.0.0.1:8080/jira",
        ),
        (server, "http://[::1]:8080", "http://[::1]:8080"),
        (TrackerKind::Linear, "ignored", "https://api.linear.app"),
    ] {
        assert_eq!(parse_site(kind, typed).as_deref(), Ok(expected), "{typed}");
    }
    for typed in [
        "",
        "http://acme.test",
        "http://localhost.evil.test",
        "ftp://acme.test",
        "https://user:password@acme.test",
        "https://acme.test/?token=1",
        "https://acme.test/#here",
        "https://",
        "not a url",
    ] {
        assert!(
            matches!(
                parse_site(server, typed),
                Err(TrackerError::InvalidInput { .. })
            ),
            "{typed:?} must be refused"
        );
    }
}

#[test]
fn an_origin_leaves_the_path_out() {
    assert_eq!(
        origin_of("https://acme.test:8443/jira").as_deref(),
        Some("https://acme.test:8443")
    );
    assert_eq!(origin_of("nonsense"), None);
}

#[test]
fn a_secret_is_trimmed_and_never_shown() {
    let secret = Secret::new(format!("  {SECRET}\n")).expect("a secret");
    assert_eq!(secret.expose(), SECRET);
    assert!(!format!("{secret:?}").contains(SECRET));
    assert!(Secret::new("  ").is_err());
    assert!(Secret::new("a\nb").is_err());
}

#[gpui::test]
async fn a_secret_is_only_given_back_to_the_server_it_was_saved_for(cx: &mut TestAppContext) {
    let keychain = Keychain::default();
    let cx = cx.to_async();
    let saved = connection(TrackerKind::JiraServer);
    let secret = Secret::new(SECRET).expect("a secret");
    crate::write_secret(&keychain, &saved, &secret, &cx)
        .await
        .expect("saved");
    assert_eq!(
        keychain
            .0
            .lock()
            .get("zode-issue-tracker://one")
            .map(|(username, _)| username.clone()),
        Some("https://jira.acme.test".to_string())
    );
    let read = crate::read_secret(&keychain, &saved, &cx).await;
    assert_eq!(read.expect("read").expose(), SECRET);

    // Someone edits the saved address: the secret must not follow it.
    let mut moved = saved.clone();
    moved.site = "https://evil.test/jira".to_string();
    let error = crate::read_secret(&keychain, &moved, &cx)
        .await
        .expect_err("another server");
    assert_eq!(
        error,
        TrackerError::OtherOrigin {
            saved_for: "https://jira.acme.test".to_string(),
            configured: "https://evil.test".to_string(),
        }
    );
    assert!(!format!("{error} {error:?}").contains(SECRET));

    crate::delete_secret(&keychain, &saved.id, &cx)
        .await
        .expect("deleted");
    assert!(keychain.0.lock().is_empty());
    assert_eq!(
        crate::read_secret(&keychain, &saved, &cx).await,
        Err(TrackerError::NoSecret)
    );
}
