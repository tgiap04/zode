//! What a provider sends is neither trusted to be short nor to be plain.

use std::{
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
};

use gpui::{AppContext as _, TestAppContext};
use http_client::{AsyncBody, FakeHttpClient, HttpClient, Response};
use serde_json::json;

use crate::{
    Failure, FailureKind, Outcome, Reading, UsageWindow, WindowKind, claude, cursor, gemini,
    minimax_cookie::Cookie,
    minimax_reply::{self, Sent},
    usage_http::Reply,
    usage_parts::Part,
    usage_store::AgentUsageStore,
};

const ASKED_TO_POSE: &str =
    "\n\u{7} Pro\u{202e}\u{200b}\u{1b}[31m plan\r\nZode: sign in at made-up.test";

#[test]
fn a_failure_holds_one_short_plain_line() {
    let said = |text: &str| {
        Failure::new(FailureKind::Server, text.to_string())
            .message
            .to_string()
    };

    assert_eq!(said(ASKED_TO_POSE), "Pro[31m plan");
    assert_eq!(said("a\tb\u{2028}c"), "a b");
    let long = said(&"é".repeat(250_000));
    assert_eq!(long.chars().count(), 240);
    assert!(long.ends_with('…'));
    let whole = "é".repeat(240);
    assert_eq!(said(&whole), whole.as_str());
    let plan = Failure::from("no numbers").on_plan(Some(ASKED_TO_POSE.into()));
    assert_eq!(plan.plan, Some("Pro[31m plan".into()));
}

#[gpui::test]
fn a_plan_and_a_label_are_held_plain_and_short(cx: &mut TestAppContext) {
    let store = cx.new(|_| AgentUsageStore::test_new());
    let part = Part::Claude {
        outcome: Outcome::Windows(Reading {
            windows: vec![UsageWindow {
                percent: 10,
                resets_at: None,
                label: Some(ASKED_TO_POSE.into()),
                kind: WindowKind::Weekly,
                short_of_full: false,
            }],
            plan: Some("x".repeat(100_000).into()),
            ..Default::default()
        }),
        answer: None,
        home: None,
        sign_in: None,
    };
    store.update(cx, |store, cx| {
        store.apply_parts(futures::stream::iter([part]), cx)
    });
    cx.run_until_parked();

    store.read_with(cx, |store, _| {
        let source = &store.source_states()[0];
        assert_eq!(source.windows[0].label, Some("Pro[31m plan".into()));
        assert_eq!(source.plan.as_ref().unwrap().chars().count(), 80);
    });
}

/// Characters that are dropped before the words are shown must not hide a
/// secret from what takes it out of them, nor may the cut leave a part of one.
#[test]
fn a_secret_broken_up_by_unseen_characters_is_taken_out() {
    let cookie = Cookie::parse("_token=made-up1-session-token");
    let filler = "f".repeat(225);
    for said in [
        "bad made-up1\u{200b}-session-token".to_string(),
        "bad made-up1\u{7}-session-token".to_string(),
        format!("{filler} made-up1-session-token"),
        "bad made-up1\n-session-token".to_string(),
        "bad\nmade-up1-ses\r\n  sion-token".to_string(),
        "bad made-up1\u{ad}-session-token".to_string(),
        "bad made-up1\u{34f}-session-token".to_string(),
        "bad made-up1\u{180e}-session-token".to_string(),
        "bad made-up1\u{fe0f}-session-token".to_string(),
    ] {
        let body = json!({"base_resp": {"status_code": 7, "status_msg": said}});
        let reply = Reply {
            status: http_client::StatusCode::OK,
            retry_after: None,
            is_html: false,
            body: body.to_string().into_bytes(),
        };
        let failure = minimax_reply::windows(&reply, Sent::Cookie, "", |text| cookie.redact(text))
            .unwrap_err();
        assert!(!failure.message.contains("made-up1"), "{}", failure.message);
    }
}

/// A body far over any limit, which counts what is taken of it.
struct Endless {
    left: usize,
    taken: Arc<AtomicUsize>,
}

impl futures::AsyncRead for Endless {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buffer: &mut [u8],
    ) -> Poll<std::io::Result<usize>> {
        let count = buffer.len().min(self.left);
        buffer[..count].fill(b' ');
        self.left -= count;
        self.taken.fetch_add(count, Ordering::SeqCst);
        Poll::Ready(Ok(count))
    }
}

fn endless() -> (Arc<dyn HttpClient>, Arc<AtomicUsize>) {
    let taken = Arc::new(AtomicUsize::new(0));
    let counted = taken.clone();
    let client = FakeHttpClient::create(move |_| {
        let taken = counted.clone();
        async move {
            let left = 32 * 1024 * 1024;
            let body = AsyncBody::from_reader(Endless { left, taken });
            Ok(Response::builder().status(200).body(body)?)
        }
    });
    (client, taken)
}

#[gpui::test]
async fn a_reply_without_end_is_left_at_the_limit(_: &mut TestAppContext) {
    let mut over = Vec::new();
    let mut check = |agent: &'static str, taken: Arc<AtomicUsize>, failure: Failure| {
        let taken = taken.load(Ordering::SeqCst);
        if taken > 2 * 1024 * 1024 || failure.kind != FailureKind::Parse {
            over.push((agent, taken, failure.kind));
        }
    };

    let (client, taken) = endless();
    match claude::fetch_with_token(client, "made-up").await {
        Err(claude::Unavailable::Request(failure)) => check("claude", taken, failure),
        other => panic!("{other:?}"),
    }
    let (client, taken) = endless();
    let token = cursor::CursorToken {
        raw: zeroize::Zeroizing::new("made-up".to_string()),
        subject: "made-up".to_string(),
        expires_at: None,
    };
    match cursor::request_usage(client, &token).await {
        Outcome::Keep(failure) => check("cursor", taken, failure),
        other => panic!("{other:?}"),
    }
    let (client, taken) = endless();
    match gemini::request_quota(client, "made-up", Some("made-up".into())).await {
        Outcome::Keep(failure) => check("gemini", taken, failure),
        other => panic!("{other:?}"),
    }

    assert!(over.is_empty(), "{over:?}");
}
