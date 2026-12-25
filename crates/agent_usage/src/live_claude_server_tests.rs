//! A read of the server beside what a running session brought, and the user's
//! switch for asking the server at all.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU16, AtomicUsize, Ordering},
};
use std::time::Duration;

use futures::{StreamExt as _, channel::oneshot};
use gpui::AppContext as _;
use http_client::{FakeHttpClient, Response};

use super::*;
use crate::{Failure, FailureKind};

/// A read with no model window, so that one report confirms all that is shown.
fn read_with_clock(cx: &mut TestAppContext) -> Read {
    let read = Read::of(false, cx);
    read.store
        .update(cx, |store, cx| store.follow_test_clock(cx));
    read
}

fn pass(minutes: u64, cx: &mut TestAppContext) {
    cx.executor()
        .advance_clock(Duration::from_secs(minutes * 60));
}

fn failed(kind: FailureKind) -> Outcome {
    Outcome::Keep(Failure::new(kind, "blink"))
}

fn server(session: (u8, DateTime<Utc>), week: (u8, DateTime<Utc>)) -> Outcome {
    Outcome::Windows(
        vec![
            window(WindowKind::Session, session.0, session.1),
            window(WindowKind::Weekly, week.0, week.1),
        ]
        .into(),
    )
}

#[gpui::test]
fn a_failed_read_takes_nothing_from_fresh_live_numbers(cx: &mut TestAppContext) {
    let read = read_with_clock(cx);
    read.report((55.0, read.session), (12.0, read.week), None, cx);

    pass(4, cx);
    read.poll(failed(FailureKind::Network), cx);
    assert_eq!(percents(&read.claude(cx)), [55, 12]);
    assert_eq!(reason(&read.claude(cx)), None);

    pass(2, cx);
    read.poll(failed(FailureKind::Network), cx);
    assert_eq!(reason(&read.claude(cx)), Some("blink"), "the report is old");
}

#[gpui::test]
fn a_sign_in_without_the_scope_keeps_live_numbers_of_any_age(cx: &mut TestAppContext) {
    let read = read_with_clock(cx);
    read.report((55.0, read.session), (12.0, read.week), None, cx);

    pass(120, cx);
    read.poll(failed(FailureKind::MissingScope), cx);

    assert_eq!(percents(&read.claude(cx)), [55, 12]);
    assert_eq!(reason(&read.claude(cx)), None);
}

#[gpui::test]
fn a_server_behind_the_session_does_not_roll_it_back(cx: &mut TestAppContext) {
    let read = read_with_clock(cx);
    read.report((55.0, read.session), (12.0, read.week), None, cx);

    pass(1, cx);
    read.poll(server((50, read.session), (20, read.week)), cx);
    assert_eq!(percents(&read.claude(cx)), [55, 20]);

    pass(5, cx);
    read.poll(server((50, read.session), (20, read.week)), cx);
    assert_eq!(percents(&read.claude(cx)), [50, 20], "the report is old");
}

/// This machine with only Claude shown, the work account chosen, and a server
/// that counts what it is asked.
struct Asked {
    read: Read,
    requests: Arc<AtomicUsize>,
    status: Arc<AtomicU16>,
    /// One signal for each request sent.
    sent: futures::channel::mpsc::UnboundedReceiver<()>,
    /// What the next request is answered after, when it is held back.
    held: Arc<Mutex<Option<oneshot::Receiver<()>>>>,
}

impl Asked {
    fn new(status: u16, cx: &mut TestAppContext) -> Self {
        let requests = Arc::new(AtomicUsize::new(0));
        let status = Arc::new(AtomicU16::new(status));
        let (counted, answered) = (requests.clone(), status.clone());
        let (arrived, sent) = futures::channel::mpsc::unbounded();
        let held = Arc::new(Mutex::new(None::<oneshot::Receiver<()>>));
        let holding = held.clone();
        let client = FakeHttpClient::create(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            let status = answered.load(Ordering::SeqCst);
            let release = holding.lock().expect("not poisoned").take();
            arrived.unbounded_send(()).ok();
            async move {
                if let Some(release) = release {
                    release.await.ok();
                }
                Ok(Response::builder()
                    .status(status)
                    .body(r#"{"limits": []}"#.to_string().into())?)
            }
        });
        // The sign-in is read from a file, off the test's executor.
        cx.executor().allow_parking();
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            cx.set_http_client(client);
        });
        only_claude(cx);
        let read = Read::of(false, cx);
        read.machine.select_work();
        read.store.update(cx, |store, cx| store.follow_settings(cx));
        Self {
            read,
            requests,
            status,
            sent,
            held,
        }
    }

    /// The requests made by the time no read is under way.
    async fn settled(&self, cx: &mut TestAppContext) -> usize {
        let mut changes = cx.notifications(&self.read.store);
        cx.run_until_parked();
        while self
            .read
            .store
            .read_with(cx, |store, _| store.is_fetching())
        {
            changes.next().await;
        }
        self.requests()
    }

    async fn refresh(&self, cx: &mut TestAppContext) -> usize {
        self.read
            .store
            .update(cx, |store, cx| store.refresh_now(cx));
        self.settled(cx).await
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }

    async fn come_back(&self, cx: &mut TestAppContext) -> usize {
        self.read
            .store
            .update(cx, |store, cx| store.window_activated(cx));
        self.settled(cx).await
    }

    /// Holds the answer to the next request until the sender is used.
    fn hold_next(&self) -> oneshot::Sender<()> {
        let (release, released) = oneshot::channel();
        *self.held.lock().expect("not poisoned") = Some(released);
        release
    }

    /// Signs the chosen account in anew, with another token.
    fn sign_in_again(&self) {
        self.sign_in_with("another-made-up-token");
    }

    fn sign_in_with(&self, token: &str) {
        std::fs::write(
            self.read.machine.work_home.join(".credentials.json"),
            format!(r#"{{"claudeAiOauth":{{"accessToken":"{token}","subscriptionType":"max"}}}}"#),
        )
        .unwrap();
    }
}

fn only_claude(cx: &mut TestAppContext) {
    cx.update(|cx| {
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                let status_bar = content.status_bar.get_or_insert_default();
                for item in crate::status_bar_items::TOGGLEABLE_ITEMS {
                    (item.write)(status_bar, false);
                }
                status_bar.claude_usage_button = Some(true);
            });
        });
    });
}

fn switch_polling(on: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content
                    .status_bar
                    .get_or_insert_default()
                    .claude_usage_polling = Some(on);
            });
        });
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn the_switch_off_sends_nothing_and_shows_what_a_session_reports(cx: &mut TestAppContext) {
    let asked = Asked::new(200, cx);
    assert_eq!(asked.refresh(cx).await, 1, "the control");
    let read = &asked.read;
    let home = Some(read.machine.work_home.clone());
    read.report((55.0, read.session), (12.0, read.week), home, cx);

    switch_polling(false, cx);
    assert_eq!(percents(&read.claude(cx)), [55, 12]);
    assert_eq!(asked.refresh(cx).await, 1);
    assert_eq!(percents(&read.claude(cx)), [55, 12]);

    // A success of the last ten seconds would be reused for the same token.
    asked.sign_in_again();
    switch_polling(true, cx);
    assert_eq!(
        asked.settled(cx).await,
        2,
        "switched on, it is read at once"
    );
}

#[gpui::test]
async fn the_switch_off_with_nothing_reported_says_how_numbers_come(cx: &mut TestAppContext) {
    let asked = Asked::new(200, cx);

    switch_polling(false, cx);

    let claude = asked.read.claude(cx);
    assert_eq!(percents(&claude), [0u8; 0]);
    assert_eq!(
        reason(&claude),
        Some("Usage appears when a Claude session runs.")
    );
    assert_eq!(asked.refresh(cx).await, 0);
}

#[gpui::test]
async fn a_refused_token_is_not_sent_again_even_when_asked(cx: &mut TestAppContext) {
    let asked = Asked::new(401, cx);
    assert_eq!(asked.refresh(cx).await, 1);
    assert_eq!(asked.refresh(cx).await, 1);

    asked.sign_in_again();
    asked.status.store(200, Ordering::SeqCst);
    assert_eq!(asked.refresh(cx).await, 2);
}

#[gpui::test]
async fn a_new_sign_in_is_read_when_the_window_comes_back(cx: &mut TestAppContext) {
    let asked = Asked::new(401, cx);
    assert_eq!(asked.refresh(cx).await, 1);
    assert_eq!(asked.come_back(cx).await, 1, "the same sign-in");

    asked.sign_in_again();
    asked.status.store(200, Ordering::SeqCst);
    assert_eq!(asked.come_back(cx).await, 2);
}

/// Before any window or read, so that numbers saved by an earlier run are not
/// put up first and taken down after.
#[gpui::test]
fn a_switch_already_off_holds_from_the_start(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let settings = settings::SettingsStore::test(cx);
        cx.set_global(settings);
    });
    switch_polling(false, cx);
    let store = cx.new(|_| AgentUsageStore::test_new());

    store.update(cx, |store, cx| store.follow_settings(cx));

    assert_eq!(
        reason(&source(&store, cx)),
        Some("Usage appears when a Claude session runs.")
    );
}

/// The login lands just after the read under way took the token before it.
#[gpui::test]
async fn a_sign_in_written_during_a_read_is_read_after_it(cx: &mut TestAppContext) {
    let mut asked = Asked::new(401, cx);
    assert_eq!(asked.refresh(cx).await, 1);
    asked.sign_in_again();
    let release = asked.hold_next();
    asked
        .read
        .store
        .update(cx, |store, cx| store.refresh_now(cx));
    for _ in 0..2 {
        asked.sent.next().await;
    }

    // Of another length than the one before: a file is told changed by its size
    // and time, and both can be written within one tick of the clock.
    asked.sign_in_with("a-third-and-longer-made-up-token");
    asked.status.store(200, Ordering::SeqCst);
    asked
        .read
        .store
        .update(cx, |store, cx| store.window_activated(cx));
    cx.run_until_parked();
    release.send(()).ok();

    assert_eq!(asked.settled(cx).await, 3);
    assert_eq!(reason(&asked.read.claude(cx)), None);
}

/// With the server not to be asked, or no read under way for long, reports go
/// on arriving for as long as a session runs.
#[gpui::test]
fn the_windows_reported_meanwhile_are_kept_once_each(cx: &mut TestAppContext) {
    let read = read_with_clock(cx);
    for percent in 41..61 {
        let percent = f64::from(percent);
        read.report((percent, read.session), (percent, read.week), None, cx);
    }
    assert_eq!(
        read.store
            .read_with(cx, |store, _| store.reported_in_flight()),
        2
    );
}

#[gpui::test]
async fn another_account_with_the_switch_off_sends_nothing(cx: &mut TestAppContext) {
    let asked = Asked::new(200, cx);
    assert_eq!(asked.refresh(cx).await, 1, "the control");
    switch_polling(false, cx);
    let home = Some(asked.read.machine.work_home.clone());
    let read = &asked.read;
    read.report((55.0, read.session), (12.0, read.week), home, cx);
    assert_eq!(percents(&read.claude(cx)), [55, 12]);

    asked
        .read
        .store
        .update(cx, |store, cx| store.read_new_account(Provider::Claude, cx));

    assert_eq!(asked.settled(cx).await, 1);
    assert_eq!(
        percents(&asked.read.claude(cx)),
        [0u8; 0],
        "the numbers were the account before's"
    );
    assert_eq!(
        reason(&asked.read.claude(cx)),
        Some("Usage appears when a Claude session runs.")
    );
}

#[gpui::test]
async fn a_rate_limited_account_is_not_asked_again_by_refresh(cx: &mut TestAppContext) {
    let asked = Asked::new(429, cx);
    assert_eq!(asked.refresh(cx).await, 1);
    assert_eq!(asked.refresh(cx).await, 1);
}
