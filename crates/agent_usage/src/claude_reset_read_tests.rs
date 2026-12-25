use std::{sync::Mutex, time::Duration};

use chrono::TimeDelta;
use gpui::TestAppContext;
use http_client::{AsyncBody, FakeHttpClient, Response};

use super::*;
use crate::{
    UsageWindow, WindowKind, claude_version::tests::installed, usage_keychain::KeychainPrompts,
};

const GRANTS: &str = r#"{"cedar_ember":{"eligible":true,"grants":[
    {"id":"g","resets_left":1,"usable_now":true,"clears":["five_hour"]}]}}"#;

fn session(percent: u8) -> Reading {
    vec![UsageWindow {
        percent,
        resets_at: Some(Utc::now() + TimeDelta::hours(2)),
        label: None,
        kind: WindowKind::Session,
        short_of_full: false,
    }]
    .into()
}

struct Asked {
    ask: AskGrants,
    holds: ClaudeHolds,
    client: Arc<dyn HttpClient>,
    urls: Arc<Mutex<Vec<String>>>,
}

fn asked(status: u16, explicit: bool, cx: &TestAppContext) -> Asked {
    let urls = Arc::new(Mutex::new(Vec::new()));
    let kept = urls.clone();
    let client = FakeHttpClient::create(move |request| {
        kept.lock().unwrap().push(request.uri().to_string());
        async move {
            Ok(Response::builder()
                .status(status)
                .body(AsyncBody::from(GRANTS))?)
        }
    });
    Asked {
        ask: AskGrants {
            explicit,
            version: installed(),
            executor: cx.executor(),
            until: cx.executor().now() + Duration::from_secs(30),
        },
        holds: ClaudeHolds::default(),
        client,
        urls,
    }
}

impl Asked {
    async fn read(&self, percent: u8) -> Reading {
        self.ask
            .beside(session(percent), &self.client, "t", &self.holds, "home")
            .await
    }

    fn requests(&self) -> usize {
        self.urls.lock().unwrap().len()
    }
}

#[gpui::test]
async fn the_grants_are_asked_for_only_near_the_limit(cx: &mut TestAppContext) {
    let asked = asked(200, false, cx);
    assert_eq!(asked.read(89).await.resets, None);
    assert_eq!(asked.requests(), 0);
    let near = asked.read(90).await;
    assert_eq!(asked.requests(), 1);
    assert_eq!(near.windows[0].percent, 90);
    assert_eq!(
        near.resets
            .and_then(|resets| resets.left())
            .map(|left| left.count),
        Some(1)
    );
}

#[gpui::test]
async fn a_person_s_refresh_asks_for_the_grants_whatever_is_used(cx: &mut TestAppContext) {
    let asked = asked(200, true, cx);
    assert!(asked.read(0).await.resets.is_some());
}

#[gpui::test]
async fn with_no_claude_installed_no_grants_are_asked_for(cx: &mut TestAppContext) {
    let mut asked = asked(200, true, cx);
    asked.ask.version = ClaudeVersion::default();
    assert_eq!(asked.read(100).await.resets, None);
    assert_eq!(asked.requests(), 0);
}

#[gpui::test]
async fn refused_grants_cost_neither_the_usage_nor_a_second_request(cx: &mut TestAppContext) {
    let asked = asked(403, false, cx);
    for _ in 0..2 {
        let reading = asked.read(100).await;
        assert_eq!(reading.windows[0].percent, 100);
        assert_eq!(reading.resets, None);
    }
    assert_eq!(asked.requests(), 1);
}

#[gpui::test]
async fn a_rate_limit_on_the_grants_holds_the_next_read(cx: &mut TestAppContext) {
    let asked = asked(429, false, cx);
    assert_eq!(asked.read(100).await.windows[0].percent, 100);
    let held = asked
        .holds
        .held("home", TokenFingerprint::of("t"), Utc::now());
    assert!(matches!(
        held,
        Some(Err(crate::claude::Unavailable::RateLimited { .. }))
    ));
}

#[gpui::test]
async fn grants_that_never_come_leave_the_usage_in_time(cx: &mut TestAppContext) {
    let mut asked = asked(200, false, cx);
    asked.client = FakeHttpClient::create(|_| futures::future::pending());
    let until = cx.executor().now() + Duration::from_secs(5);
    asked.ask.until = until;
    let reading = asked.read(100).await;
    assert_eq!(reading.windows[0].percent, 100);
    assert!(cx.executor().now() < until);
}

/// Through the whole read: the grants are asked for only where the caller says
/// that the account is the one in use, and never with the switch off. Which
/// callers say so is not shown here.
#[gpui::test]
async fn only_the_account_in_use_is_asked_about_its_grants(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let home = tempfile::tempdir().expect("a temp dir");
    std::fs::write(
        home.path().join(".credentials.json"),
        r#"{"claudeAiOauth":{"accessToken":"made-up","subscriptionType":"max"}}"#,
    )
    .expect("a temp file");
    let read = async |in_use: bool, switched_off: bool| {
        let urls = Arc::new(Mutex::new(Vec::new()));
        let kept = urls.clone();
        let client: Arc<dyn HttpClient> = FakeHttpClient::create(move |request| {
            let url = request.uri().to_string();
            let body = if url.contains("cedar_ember") {
                GRANTS
            } else {
                r#"{"five_hour":{"utilization":100,"resets_at":"2099-01-01T00:00:00Z"}}"#
            };
            kept.lock().unwrap().push(url);
            async move { Ok(Response::new(AsyncBody::from(body))) }
        });
        let holds = ClaudeHolds::default();
        holds.set_polling(!switched_off);
        let reading = crate::claude::fetch(
            client,
            cx.executor(),
            Some(home.path()),
            home.path(),
            Some(&holds),
            &KeychainPrompts::default(),
            in_use.then(|| crate::claude::AskResets {
                explicit: false,
                version: installed(),
            }),
        )
        .await;
        let resets = reading.is_ok_and(|reading| reading.resets.is_some());
        (resets, urls.lock().unwrap().len())
    };
    assert_eq!(read(true, false).await, (true, 2));
    assert_eq!(read(false, false).await, (false, 1), "another account");
    assert_eq!(read(true, true).await, (false, 0), "switched off");
}

/// Automatic switching reads the account in use without its grants, seconds
/// before the poll that wants them.
#[gpui::test]
async fn an_answer_read_without_grants_is_not_given_to_a_read_that_asks_for_them(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let home = tempfile::tempdir().expect("a temp dir");
    std::fs::write(
        home.path().join(".credentials.json"),
        r#"{"claudeAiOauth":{"accessToken":"made-up","subscriptionType":"max"}}"#,
    )
    .expect("a temp file");
    let holds = ClaudeHolds::default();
    let client: Arc<dyn HttpClient> = FakeHttpClient::create(|request| {
        let body = if request.uri().to_string().contains("cedar_ember") {
            GRANTS
        } else {
            r#"{"five_hour":{"utilization":100,"resets_at":"2099-01-01T00:00:00Z"}}"#
        };
        async move { Ok(Response::new(AsyncBody::from(body))) }
    });
    let mut grants = Vec::new();
    for asks in [false, true] {
        let reading = crate::claude::fetch(
            client.clone(),
            cx.executor(),
            Some(home.path()),
            home.path(),
            Some(&holds),
            &KeychainPrompts::default(),
            asks.then(|| crate::claude::AskResets {
                explicit: false,
                version: installed(),
            }),
        )
        .await;
        grants.push(reading.is_ok_and(|reading| reading.resets.is_some()));
    }
    assert_eq!(grants, [false, true]);
}
