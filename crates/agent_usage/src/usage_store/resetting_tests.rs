//! From the press to the reads after it, with made-up accounts in temp homes
//! and a server that counts what it is sent.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering},
};

use chrono::{DateTime, TimeDelta};
use futures::AsyncReadExt as _;
use gpui::{Empty, TestAppContext, VisualTestContext};
use http_client::{AsyncBody, FakeHttpClient, Response};

use super::*;
use crate::usage_store::SWITCH_INTERVAL;
use crate::{
    Outcome, Reading, SourceState,
    claude_resets::tests::{raw_grant, resets, session_resets, two_kinds},
    claude_version::tests::installed,
    codex,
    codex_auth::tests::{ACCOUNT, signed_in, token},
    codex_reset_client::Consumed,
    codex_windows::Answer,
    usage_cache::UsageCache,
    usage_resets::ResetCredits,
    usage_store::tests::{init_settings, switch_local_usage_off},
};

struct Fixture {
    _directory: tempfile::TempDir,
    cache: UsageCache,
    store: Entity<AgentUsageStore>,
    /// The bodies of the requests that use a reset.
    used: Arc<Mutex<Vec<String>>>,
    /// The addresses of the others.
    read: Arc<Mutex<Vec<String>>>,
    /// The status those that use one are answered with; 0 for never.
    status: Arc<AtomicU16>,
    /// The other requests are answered with the limit still reached.
    full: Arc<AtomicBool>,
    /// The session window Claude's server answers with in place of its own.
    claude_session: Arc<Mutex<Option<String>>>,
    /// The next reset is answered once this is.
    held_back: Arc<Mutex<Option<futures::channel::oneshot::Receiver<()>>>>,
    /// The next of the other requests is answered once this is.
    read_held_back: Arc<Mutex<Option<futures::channel::oneshot::Receiver<()>>>>,
    /// The other requests are answered with an error.
    reads_fail: Arc<AtomicBool>,
}

fn full(kind: WindowKind) -> UsageWindow {
    UsageWindow {
        percent: 100,
        resets_at: Some(Utc::now() + TimeDelta::hours(2)),
        label: None,
        kind,
        short_of_full: false,
    }
}

fn fixture(cx: &mut TestAppContext) -> Fixture {
    cx.executor().allow_parking();
    init_settings(cx);
    switch_local_usage_off(cx);
    let directory = tempfile::tempdir().expect("a temp dir");
    let cache = UsageCache::under(directory.path());
    let used = Arc::new(Mutex::new(Vec::new()));
    let read = Arc::new(Mutex::new(Vec::new()));
    let status = Arc::new(AtomicU16::new(200));
    let full_numbers = Arc::new(AtomicBool::new(false));
    let claude_session: Arc<Mutex<Option<String>>> = Arc::default();
    let held_back: Arc<Mutex<Option<futures::channel::oneshot::Receiver<()>>>> = Arc::default();
    let read_held_back: Arc<Mutex<Option<futures::channel::oneshot::Receiver<()>>>> =
        Arc::default();
    let reads_fail = Arc::new(AtomicBool::new(false));
    let client = FakeHttpClient::create({
        let claude_session = claude_session.clone();
        let held_back = held_back.clone();
        let (read_held_back, reads_fail) = (read_held_back.clone(), reads_fail.clone());
        let (used, read, status) = (used.clone(), read.clone(), status.clone());
        let full_numbers = full_numbers.clone();
        move |mut request| {
            let (used, read, status) = (used.clone(), read.clone(), status.clone());
            let full_numbers = full_numbers.clone();
            let claude_session = claude_session.lock().unwrap().clone();
            let held_back = held_back.clone();
            let read_held_back = read_held_back.clone();
            let reads_fail = reads_fail.load(Ordering::SeqCst);
            async move {
                let url = request.uri().to_string();
                if request.method().as_str() == "POST" {
                    let mut body = String::new();
                    request.body_mut().read_to_string(&mut body).await?;
                    used.lock().unwrap().push(body);
                    let held_back = held_back.lock().unwrap().take();
                    if let Some(held_back) = held_back {
                        held_back.await?;
                    }
                    let status = status.load(Ordering::SeqCst);
                    if status == 0 {
                        futures::future::pending::<()>().await;
                    }
                    let body = if url.contains("chatgpt.com") {
                        r#"{"code":"reset"}"#
                    } else {
                        r#"{"result":"reset"}"#
                    };
                    return Ok(Response::builder()
                        .status(status)
                        .body(AsyncBody::from(body))?);
                }
                let full = full_numbers.load(Ordering::SeqCst);
                let body = if url.contains("chatgpt.com") {
                    let reply = crate::codex_backend::tests::REPLY;
                    if full {
                        reply.replace(":12,", ":100,").replace(":34,", ":100,")
                    } else {
                        reply.to_string()
                    }
                } else if let Some(session) = claude_session {
                    format!(r#"{{"five_hour":{session}}}"#)
                } else {
                    let used = if full { 100 } else { 3 };
                    format!(
                        r#"{{"five_hour":{{"utilization":{used},"resets_at":"2099-01-01T00:00:00Z"}}}}"#
                    )
                };
                read.lock().unwrap().push(url);
                let held_back = read_held_back.lock().unwrap().take();
                if let Some(held_back) = held_back {
                    held_back.await?;
                }
                if reads_fail {
                    return Ok(Response::builder().status(500).body("".into())?);
                }
                Ok(Response::new(AsyncBody::from(body)))
            }
        }
    });
    cx.update(|cx| cx.set_http_client(client));
    let store = cx.new(|cx| {
        let mut store = AgentUsageStore::test_with_cache(cache.clone());
        store.follow_test_clock(cx);
        store.resetting.version = installed();
        store.resetting.codex = CodexProgram {
            stand_in: Some(Arc::new(|_| Consumed::NoSuchMethod)),
        };
        store
    });
    let fixture = Fixture {
        _directory: directory,
        cache,
        store,
        used,
        read,
        status,
        full: full_numbers,
        claude_session,
        held_back,
        read_held_back,
        reads_fail,
    };
    fixture.sign_in("a");
    fixture
}

impl Fixture {
    fn sign_in(&self, name: &str) {
        for home in [&self.cache.claude_home, &self.cache.codex_home] {
            std::fs::create_dir_all(home).expect("a temp dir");
        }
        let claude = &self.cache.claude_home;
        std::fs::write(
            claude.join(".credentials.json"),
            format!(
                r#"{{"claudeAiOauth":{{"accessToken":"made-up-{name}","subscriptionType":"max"}}}}"#
            ),
        )
        .expect("a temp file");
        std::fs::write(
            claude.join(".claude.json"),
            format!(
                r#"{{"oauthAccount":{{"emailAddress":"{name}@made-up.example",
                    "organizationUuid":"org-{name}"}}}}"#
            ),
        )
        .expect("a temp file");
        let login = signed_in(&token(name, None)).replace(ACCOUNT, &format!("account-{name}"));
        std::fs::write(self.cache.codex_home.join("auth.json"), login).expect("a temp file");
    }

    /// Has the account in use at its limit, holding `resets`.
    fn spent(&self, provider: Provider, resets: Resets, cx: &mut TestAppContext) {
        let sign_in = self.cache.sign_in(provider, None);
        assert!(sign_in.names_who());
        self.store.update(cx, |store, cx| {
            let index = provider_index(provider);
            let now = store.now(cx);
            store.signed_in[index] = Some(sign_in);
            store.sources[index].apply(
                Outcome::Windows(Reading {
                    resets: Some(resets),
                    ..vec![full(WindowKind::Session)].into()
                }),
                now,
            );
        });
    }

    /// A read of the account in use, taken up as the store takes one up.
    fn read(
        &self,
        provider: Provider,
        percent: u8,
        resets: Option<Resets>,
        cx: &mut TestAppContext,
    ) {
        let sign_in = Some(self.cache.sign_in(provider, None));
        let window = UsageWindow {
            percent,
            ..full(WindowKind::Session)
        };
        let outcome = Outcome::Windows(Reading {
            resets,
            ..vec![window].into()
        });
        let part = match provider {
            Provider::Claude => Part::Claude {
                outcome,
                answer: None,
                home: Some(None),
                sign_in,
            },
            Provider::Codex => Part::Codex {
                outcome,
                home: Some(None),
                sign_in,
            },
        };
        self.store.update(cx, |store, cx| {
            store.apply_parts(futures::stream::iter([part]), cx)
        });
        cx.run_until_parked();
    }

    /// The accounts automatic switching would leave at `now`, with the numbers
    /// showing `provider` at its limit.
    fn switched_from(
        &self,
        provider: Provider,
        now: DateTime<Utc>,
        cx: &mut TestAppContext,
    ) -> usize {
        let resets = resets_of(provider);
        self.spent(provider, resets, cx);
        self.store.update(cx, |store, _| {
            let outcome = Outcome::Windows(vec![full(WindowKind::Session)].into());
            let index = provider_index(provider);
            store.paces[index].note(agent_of(provider), &outcome, now);
            store
                .spent_accounts(now)
                .iter()
                .filter(|spent| spent.0 == provider)
                .count()
        })
    }

    fn button(&self, provider: Provider, cx: &mut TestAppContext) -> Option<ResetButton> {
        self.store
            .read_with(cx, |store, cx| store.reset_button(provider, store.now(cx)))
    }

    fn used(&self) -> Vec<String> {
        self.used.lock().unwrap().clone()
    }

    fn press(&self, provider: Provider, cx: &mut VisualTestContext) {
        cx.update(|window, cx| use_reset_of(&self.store, provider, window, cx));
    }

    /// Presses the button and says yes, and waits for that to have an end.
    fn confirm(&self, provider: Provider, answer: &str, cx: &mut VisualTestContext) {
        self.press(provider, cx);
        assert!(cx.has_pending_prompt(), "nothing was asked");
        cx.simulate_prompt_answer(answer);
        self.finish(provider, cx);
    }

    /// Runs until the reset has ended and the read after it has answered. A
    /// sign-in is read on a real thread.
    fn finish(&self, provider: Provider, cx: &mut VisualTestContext) {
        loop {
            cx.run_until_parked();
            let busy = self.store.read_with(cx, |store, _| {
                store.is_using_reset(provider) || store.is_fetching()
            });
            if !busy {
                return;
            }
            let answered = self.store.next_notification(Duration::ZERO, cx);
            cx.foreground_executor().block_test(answered);
        }
    }
}

fn credits(count: u32) -> Resets {
    Resets::Codex(ResetCredits {
        count,
        next_expires_at: None,
    })
}

fn grants() -> Resets {
    Resets::Claude(session_resets("grant-a"))
}

const BOTH: [Provider; 2] = [Provider::Claude, Provider::Codex];

fn resets_of(provider: Provider) -> Resets {
    match provider {
        Provider::Claude => grants(),
        Provider::Codex => credits(2),
    }
}

fn in_window(cx: &mut TestAppContext) -> &mut VisualTestContext {
    cx.add_window_view(|_, _| Empty).1
}

#[gpui::test]
fn the_reset_button_is_there_only_for_a_limit_a_reset_lifts(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    for provider in BOTH {
        assert_eq!(fixture.button(provider, cx), None, "nothing read");
        fixture.spent(provider, resets_of(provider), cx);
        let button = fixture.button(provider, cx).expect("a button");
        assert_eq!(button.label.as_ref(), "Use reset");
        assert!(!button.busy);
        fixture.store.update(cx, |store, _| {
            store.sources[provider_index(provider)].windows[0].percent = 99;
        });
        assert_eq!(
            fixture.button(provider, cx),
            None,
            "{provider:?}: not spent"
        );
    }
    fixture.spent(Provider::Codex, credits(2), cx);
    assert_eq!(
        fixture
            .button(Provider::Codex, cx)
            .and_then(|button| button.tooltip),
        Some("Uses 1 of 2 resets".into())
    );
    fixture.spent(Provider::Codex, credits(0), cx);
    assert_eq!(fixture.button(Provider::Codex, cx), None);
}

#[gpui::test]
fn nobody_known_or_signed_out_has_no_reset_button(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.spent(Provider::Codex, credits(2), cx);
    assert!(fixture.button(Provider::Codex, cx).is_some());
    let changed = |change: fn(&mut AgentUsageStore), cx: &mut TestAppContext| {
        fixture.spent(Provider::Codex, credits(2), cx);
        fixture.store.update(cx, |store, _| change(store));
        fixture.button(Provider::Codex, cx)
    };
    assert_eq!(changed(|store| store.signed_in[1] = None, cx), None);
    assert_eq!(changed(|store| store.cache = None, cx), None);
    let signed_out = |store: &mut AgentUsageStore| {
        store.sources[1].failure = Some(crate::Failure::new(FailureKind::StaleToken, "x"))
    };
    assert_eq!(changed(signed_out, cx), None);
}

#[gpui::test]
fn with_the_switch_off_claude_offers_no_reset(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.spent(Provider::Claude, grants(), cx);
    assert!(fixture.button(Provider::Claude, cx).is_some());
    fixture
        .store
        .update(cx, |store, _| store.claude_switch = false);
    assert_eq!(fixture.button(Provider::Claude, cx), None);
}

/// The resets another machine's account holds are not this one's to spend.
#[gpui::test]
fn the_panel_of_another_machine_offers_no_reset(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.spent(Provider::Codex, credits(2), cx);
    let (sources, signed_in, cache) = fixture.store.read_with(cx, |store, _| {
        (
            store.sources.clone(),
            store.signed_in.clone(),
            store.cache.clone(),
        )
    });
    let mut host = AgentUsageStore::test_for_host("made-up-host");
    host.sources = sources;
    host.signed_in = signed_in;
    host.cache = cache;
    assert_eq!(host.reset_button(Provider::Codex, Utc::now()), None);
}

#[gpui::test]
fn a_reset_that_is_declined_sends_nothing(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    for provider in BOTH {
        fixture.spent(provider, resets_of(provider), cx);
        let cx = in_window(cx);
        fixture.confirm(provider, "Cancel", cx);
        assert_eq!(fixture.used().len(), 0, "{provider:?}");
        assert_eq!(fixture.read.lock().unwrap().len(), 0);
        assert!(!cx.has_pending_prompt());
        let button = fixture.button(provider, cx).expect("still offered");
        assert_eq!(button.label.as_ref(), "Use reset");
    }
}

#[gpui::test]
fn a_reset_that_is_confirmed_sends_one_request(cx: &mut TestAppContext) {
    for provider in BOTH {
        let fixture = fixture(cx);
        fixture.spent(provider, resets_of(provider), cx);
        let cx = in_window(cx);
        fixture.press(provider, cx);
        cx.run_until_parked();
        assert_eq!(
            fixture.used().len(),
            0,
            "{provider:?}: not before the answer"
        );
        cx.simulate_prompt_answer("Use reset");
        fixture.finish(provider, cx);
        assert_eq!(fixture.used().len(), 1, "{provider:?}");
    }
}

#[gpui::test]
fn a_second_press_in_any_window_uses_no_second_reset(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.status.store(0, Ordering::SeqCst);
    fixture.spent(Provider::Codex, credits(2), cx);
    let second = cx.add_window(|_, _| Empty);
    let cx = in_window(cx);
    let press_again = |cx: &mut VisualTestContext| {
        fixture.press(Provider::Codex, cx);
        second
            .update(cx, |_, window, cx| {
                use_reset_of(&fixture.store, Provider::Codex, window, cx)
            })
            .expect("the window is open");
    };
    fixture.press(Provider::Codex, cx);
    press_again(cx);
    cx.simulate_prompt_answer("Use reset");
    assert!(!cx.has_pending_prompt(), "one question");
    cx.run_until_parked();
    let using = fixture.button(Provider::Codex, cx).expect("a button");
    assert_eq!((using.label.as_ref(), using.busy), ("Using reset…", true));
    press_again(cx);
    assert!(!cx.has_pending_prompt());
    cx.run_until_parked();
    assert_eq!(fixture.used().len(), 1);
}

#[gpui::test]
fn an_account_changed_under_the_question_is_not_spent_on(cx: &mut TestAppContext) {
    for provider in BOTH {
        let fixture = fixture(cx);
        fixture.spent(provider, resets_of(provider), cx);
        let cx = in_window(cx);
        fixture.press(provider, cx);
        fixture.sign_in("b");
        cx.simulate_prompt_answer("Use reset");
        fixture.finish(provider, cx);
        assert_eq!(fixture.used().len(), 0, "{provider:?}");
    }
}

/// The numbers on screen have moved to another account, before the click.
#[gpui::test]
fn numbers_of_another_account_under_the_question_stop_it(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.spent(Provider::Codex, credits(2), cx);
    let cx = in_window(cx);
    fixture.press(Provider::Codex, cx);
    fixture.store.update(cx, |store, _| {
        store.sources[1].resets = Some(credits(0));
    });
    cx.simulate_prompt_answer("Use reset");
    fixture.finish(Provider::Codex, cx);
    assert_eq!(fixture.used().len(), 0);
}

#[gpui::test]
fn a_reset_not_confirmed_is_retried_after_another_question_with_its_key(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.status.store(502, Ordering::SeqCst);
    fixture.spent(Provider::Codex, credits(2), cx);
    let cx = in_window(cx);
    fixture.confirm(Provider::Codex, "Use reset", cx);
    fixture.spent(Provider::Codex, credits(2), cx);
    let button = fixture.button(Provider::Codex, cx).expect("a button");
    assert_eq!(button.label.as_ref(), "Retry");
    assert_eq!(
        button.tooltip,
        Some("Reset didn't finish. Retry won't use a second reset".into())
    );
    fixture.status.store(200, Ordering::SeqCst);
    fixture.confirm(Provider::Codex, "Use reset", cx);
    let used = fixture.used();
    assert_eq!(used.len(), 2);
    assert_eq!(used[0], used[1]);
    fixture.spent(Provider::Codex, credits(1), cx);
    let button = fixture.button(Provider::Codex, cx).expect("a button");
    assert_eq!(button.label.as_ref(), "Use reset");
}

/// Another start of Zode: nothing is left but the files.
#[gpui::test]
fn a_restart_does_not_make_a_second_reset_of_one(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.status.store(0, Ordering::SeqCst);
    fixture.spent(Provider::Codex, credits(2), cx);
    let window = in_window(cx);
    fixture.press(Provider::Codex, window);
    window.simulate_prompt_answer("Use reset");
    window.run_until_parked();
    assert_eq!(fixture.used().len(), 1);
    fixture.store.update(window, |store, cx| {
        let codex = store.resetting.codex.clone();
        store.resetting = Resetting {
            codex,
            ..Resetting::default()
        };
        cx.notify();
    });
    window.run_until_parked();
    fixture.status.store(200, Ordering::SeqCst);
    fixture.confirm(Provider::Codex, "Use reset", window);
    let used = fixture.used();
    assert_eq!(used.len(), 2);
    assert_eq!(used[0], used[1], "the same request");
}

#[gpui::test]
fn the_kind_of_claude_reset_chosen_is_the_one_used(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let resets = Resets::Claude(two_kinds("grant-session", "grant-full"));
    fixture.spent(Provider::Claude, resets, cx);
    let cx = in_window(cx);
    fixture.confirm(Provider::Claude, "Full reset · 1 left", cx);
    let used = fixture.used();
    assert_eq!(used.len(), 1);
    assert!(used[0].contains("grant-full"), "{}", used[0]);
}

#[gpui::test]
fn claude_is_read_again_with_its_grants_after_a_reset(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.spent(Provider::Claude, grants(), cx);
    let cx = in_window(cx);
    fixture.confirm(Provider::Claude, "Use reset", cx);
    let read = fixture.read.lock().unwrap().clone();
    assert_eq!(read.len(), 2, "{read:?}");
    assert!(read[1].contains("cedar_ember=1"), "{read:?}");
    let source: SourceState = fixture
        .store
        .read_with(cx, |store, _| store.sources[0].clone());
    assert_eq!(source.windows[0].percent, 3);
}

/// Every read of Codex is answered by a made-up app-server.
#[gpui::test]
fn codex_is_read_until_its_use_drops_and_four_times_at_most(cx: &mut TestAppContext) {
    for (drops_at, reads) in [(Some(1), 1), (Some(3), 3), (None, 4)] {
        let fixture = fixture(cx);
        fixture.spent(Provider::Codex, credits(2), cx);
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = asked.clone();
        codex::stand_in_for_app_server(Some(Box::new(move || {
            let read = counted.fetch_add(1, Ordering::SeqCst) + 1;
            let mut session = full(WindowKind::Session);
            if drops_at.is_some_and(|at| read >= at) {
                session.percent = 4;
            }
            Answer {
                session: Some(session),
                resets: Some(ResetCredits {
                    count: 0,
                    next_expires_at: None,
                }),
                ..Answer::default()
            }
        })));
        let cx = in_window(cx);
        fixture.confirm(Provider::Codex, "Use reset", cx);
        assert_eq!(asked.load(Ordering::SeqCst), 1, "at once");
        for _ in 0..8 {
            cx.executor().advance_clock(REREAD_DELAY);
            cx.run_until_parked();
        }
        codex::stand_in_for_app_server(None);
        assert_eq!(asked.load(Ordering::SeqCst), reads, "drops at {drops_at:?}");
        assert_eq!(fixture.used().len(), 1);
    }
}

#[gpui::test]
fn an_account_whose_reset_is_out_is_not_switched_from(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.status.store(0, Ordering::SeqCst);
    fixture.spent(Provider::Codex, credits(2), cx);
    fixture.store.update(cx, |store, _| {
        let now = Utc::now();
        let outcome = Outcome::Windows(vec![full(WindowKind::Session)].into());
        store.paces[1].note(Agent::Codex, &outcome, now);
    });
    let spent = |cx: &mut TestAppContext| {
        fixture
            .store
            .read_with(cx, |store, _| store.spent_accounts(Utc::now()).len())
    };
    assert_eq!(spent(cx), 1, "it would be switched from");
    let window = in_window(cx);
    fixture.press(Provider::Codex, window);
    window.simulate_prompt_answer("Use reset");
    window.run_until_parked();
    assert_eq!(spent(window), 0);
}

/// The first try is not heard of. What the reads after it show decides whether
/// the next press is that one again or a new one.
fn not_heard_of(provider: Provider, cx: &mut TestAppContext) -> Fixture {
    let fixture = fixture(cx);
    fixture.full.store(true, Ordering::SeqCst);
    fixture.status.store(500, Ordering::SeqCst);
    fixture.spent(provider, resets_of(provider), cx);
    let window = in_window(cx);
    fixture.confirm(provider, "Use reset", window);
    fixture.status.store(200, Ordering::SeqCst);
    assert_eq!(fixture.used().len(), 1);
    fixture
}

fn label(fixture: &Fixture, provider: Provider, cx: &mut TestAppContext) -> SharedString {
    let button = fixture.button(provider, cx).expect("a button");
    button.label
}

/// The request's id, which the provider takes for one reset.
fn key_of(body: &str) -> String {
    let body: serde_json::Value = serde_json::from_str(body).expect("a body");
    ["request_id", "redeem_request_id"]
        .iter()
        .find_map(|name| body[*name].as_str())
        .expect("a key")
        .to_string()
}

#[gpui::test]
fn an_attempt_the_lifted_limit_shows_to_be_over_is_not_sent_again(cx: &mut TestAppContext) {
    let fixture = not_heard_of(Provider::Codex, cx);
    cx.executor().advance_clock(Duration::from_secs(120));
    fixture.full.store(false, Ordering::SeqCst);
    fixture.read(Provider::Codex, 3, Some(credits(1)), cx);

    fixture.spent(Provider::Codex, credits(1), cx);
    assert_eq!(label(&fixture, Provider::Codex, cx), "Use reset");
    let window = in_window(cx);
    fixture.confirm(Provider::Codex, "Use reset", window);

    let used = fixture.used();
    assert_eq!(used.len(), 2);
    assert_ne!(key_of(&used[1]), key_of(&used[0]));
}

#[gpui::test]
fn an_attempt_stays_while_the_limit_still_stands(cx: &mut TestAppContext) {
    let fixture = not_heard_of(Provider::Codex, cx);
    cx.executor().advance_clock(Duration::from_secs(90 * 60));
    fixture.read(Provider::Codex, 100, Some(credits(1)), cx);

    fixture.spent(Provider::Codex, credits(1), cx);
    assert_eq!(label(&fixture, Provider::Codex, cx), "Retry");
    let window = in_window(cx);
    fixture.confirm(Provider::Codex, "Use reset", window);

    let used = fixture.used();
    assert_eq!(used.len(), 2);
    assert_eq!(key_of(&used[1]), key_of(&used[0]));
}

/// Numbers read within a minute of the try may be those from before it.
#[gpui::test]
fn a_read_too_soon_after_the_try_closes_nothing(cx: &mut TestAppContext) {
    let fixture = not_heard_of(Provider::Codex, cx);
    fixture.read(Provider::Codex, 3, Some(credits(1)), cx);

    fixture.spent(Provider::Codex, credits(1), cx);
    assert_eq!(label(&fixture, Provider::Codex, cx), "Retry");
    let window = in_window(cx);
    fixture.confirm(Provider::Codex, "Use reset", window);

    let used = fixture.used();
    assert_eq!(key_of(&used[1]), key_of(&used[0]));
}

#[gpui::test]
fn a_claude_attempt_keeps_its_key_though_its_grant_has_one_fewer(cx: &mut TestAppContext) {
    for left in [1, 2] {
        let fixture = not_heard_of(Provider::Claude, cx);
        cx.executor().advance_clock(Duration::from_secs(120));
        let resets = |left| {
            let mut resets = session_resets("grant-a");
            resets.set_left("grant-a", left);
            Resets::Claude(resets)
        };
        fixture.read(Provider::Claude, 100, Some(resets(left)), cx);

        fixture.spent(Provider::Claude, resets(left), cx);
        assert_eq!(label(&fixture, Provider::Claude, cx), "Retry", "{left}");
        let window = in_window(cx);
        fixture.confirm(Provider::Claude, "Use reset", window);

        let used = fixture.used();
        assert_eq!(used.len(), 2, "{left}");
        assert_eq!(key_of(&used[1]), key_of(&used[0]), "{left}");
    }
}

#[gpui::test]
fn the_hold_stays_after_a_reset_that_was_not_confirmed(cx: &mut TestAppContext) {
    let fixture = not_heard_of(Provider::Codex, cx);
    let now = Utc::now();
    assert_eq!(fixture.switched_from(Provider::Codex, now, cx), 0);
    let later = now + SWITCH_INTERVAL + TimeDelta::minutes(1);
    assert_eq!(
        fixture.switched_from(Provider::Codex, later, cx),
        1,
        "every hold ends by itself"
    );
}

#[gpui::test]
fn a_provider_with_a_reset_out_is_not_switched_whatever_else_changes(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.status.store(0, Ordering::SeqCst);
    fixture.spent(Provider::Codex, credits(2), cx);
    let since = fixture
        .store
        .read_with(cx, |store, _| store.resetting.out.since());
    let window = in_window(cx);
    fixture.press(Provider::Codex, window);
    assert!(since.is_clear(Provider::Codex), "only asked so far");
    window.simulate_prompt_answer("Use reset");
    window.run_until_parked();

    assert!(!since.is_clear(Provider::Codex));
    fixture.store.update(cx, |store, _| {
        store.last_switch_attempts = Default::default();
    });
    assert_eq!(fixture.switched_from(Provider::Codex, Utc::now(), cx), 0);
}

#[gpui::test]
fn another_account_chosen_for_one_provider_leaves_the_other_s_hold(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.store.update(cx, |store, cx| {
        store.last_switch_attempts = [Some(Utc::now()); 2];
        store.read_switched_account(Provider::Claude, cx);
    });
    fixture.store.read_with(cx, |store, _| {
        assert_eq!(store.last_switch_attempts[0], None);
        assert!(store.last_switch_attempts[1].is_some());
    });
}

/// A clock set back leaves the time of a hold ahead of it.
#[gpui::test]
fn a_hold_from_ahead_of_the_clock_holds_nothing(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let now = Utc::now();
    fixture.store.update(cx, |store, _| {
        store.last_switch_attempts[1] = Some(now + TimeDelta::days(1));
    });
    assert_eq!(fixture.switched_from(Provider::Codex, now, cx), 1);
}

/// "1 of 2" is not to use the last one.
#[gpui::test]
fn a_codex_count_that_fell_while_asked_is_asked_about_again(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.spent(Provider::Codex, credits(2), cx);
    let window = in_window(cx);
    fixture.press(Provider::Codex, window);
    fixture.spent(Provider::Codex, credits(1), window);
    window.simulate_prompt_answer("Use reset");
    fixture.finish(Provider::Codex, window);
    assert_eq!(fixture.used(), Vec::<String>::new());
}

/// "One of 2" is not to use the last one, whichever kind it is.
#[gpui::test]
fn a_claude_count_that_fell_while_asked_is_asked_about_again(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let left = |left| {
        let mut resets = session_resets("grant-a");
        resets.set_left("grant-a", left);
        Resets::Claude(resets)
    };
    fixture.spent(Provider::Claude, left(2), cx);
    let window = in_window(cx);
    fixture.press(Provider::Claude, window);
    fixture.spent(Provider::Claude, left(1), window);
    window.simulate_prompt_answer("Use reset");
    fixture.finish(Provider::Claude, window);
    assert_eq!(fixture.used(), Vec::<String>::new());
}

/// Whose request a body is: the grant it names.
fn grant_of(body: &str) -> String {
    let body: serde_json::Value = serde_json::from_str(body).expect("a body");
    let named = ["grant-1", "grant-2"]
        .into_iter()
        .find(|grant| body.to_string().contains(grant));
    named.expect("a grant").to_string()
}

/// A reset of Claude's that was asked for with `asked` read at 60 % and not
/// heard of, after two minutes in which nothing was read.
fn claude_not_heard_of(asked: &Resets, cx: &mut TestAppContext) -> Fixture {
    let fixture = fixture(cx);
    fixture.status.store(500, Ordering::SeqCst);
    fixture.read(Provider::Claude, 60, Some(asked.clone()), cx);
    let window = in_window(cx);
    fixture.confirm(Provider::Claude, "Use reset", window);
    fixture.status.store(200, Ordering::SeqCst);
    assert_eq!(fixture.used().len(), 1);
    cx.executor().advance_clock(Duration::from_secs(120));
    fixture
}

/// The server can name a limit that no window shows as full.
#[gpui::test]
fn a_claude_attempt_stays_while_the_server_says_its_limit_is_spent(cx: &mut TestAppContext) {
    for says in [
        serde_json::json!({"exhausted": ["seven_day_cowork"]}),
        serde_json::json!({"exhausted": ["seven_day"]}),
        serde_json::json!({"at_limit": true}),
    ] {
        let grant = raw_grant(
            "grant-1",
            &["seven_day", "seven_day_cowork"],
            serde_json::json!({"resets_left": 2}),
        );
        let read = |says| Resets::Claude(resets(std::slice::from_ref(&grant), says));
        let spent = read(says.clone());
        let fixture = claude_not_heard_of(&spent, cx);
        fixture.read(Provider::Claude, 60, Some(spent.clone()), cx);
        assert_eq!(label(&fixture, Provider::Claude, cx), "Retry", "{says}");
        // One without the grants says nothing of such a limit.
        fixture.read(Provider::Claude, 60, None, cx);
        fixture.read(Provider::Claude, 60, Some(spent.clone()), cx);
        assert_eq!(label(&fixture, Provider::Claude, cx), "Retry", "{says}");

        let window = in_window(cx);
        fixture.confirm(Provider::Claude, "Use reset", window);
        let used = fixture.used();
        assert_eq!(key_of(&used[1]), key_of(&used[0]), "{says}");
    }
}

/// Guards the way out: an attempt that outlives its limit would keep the next
/// reset from being one of its own.
#[gpui::test]
fn a_claude_attempt_is_over_once_neither_a_window_nor_the_server_says_so(cx: &mut TestAppContext) {
    let grant = raw_grant(
        "grant-1",
        &["seven_day_cowork"],
        serde_json::json!({"resets_left": 2}),
    );
    let read = |says| Resets::Claude(resets(std::slice::from_ref(&grant), says));
    let spent = read(serde_json::json!({"exhausted": ["seven_day_cowork"]}));
    let fixture = claude_not_heard_of(&spent, cx);
    fixture.read(Provider::Claude, 60, Some(read(serde_json::json!({}))), cx);
    fixture.read(Provider::Claude, 60, Some(spent), cx);
    assert_eq!(label(&fixture, Provider::Claude, cx), "Use reset");
    let window = in_window(cx);
    fixture.confirm(Provider::Claude, "Use reset", window);
    let used = fixture.used();
    assert_ne!(key_of(&used[1]), key_of(&used[0]));
}

/// The windows alone show it where the windows alone said it was spent. Guards
/// the way out, as the one above.
#[gpui::test]
fn a_claude_attempt_for_a_full_window_is_over_once_that_is_not_full(cx: &mut TestAppContext) {
    let fixture = not_heard_of(Provider::Claude, cx);
    cx.executor().advance_clock(Duration::from_secs(120));
    fixture.read(Provider::Claude, 3, None, cx);
    fixture.spent(Provider::Claude, grants(), cx);
    assert_eq!(label(&fixture, Provider::Claude, cx), "Use reset");
}

/// Otherwise nothing would say that it is over.
#[gpui::test]
fn the_grants_are_asked_for_while_an_attempt_is_not_heard_of(cx: &mut TestAppContext) {
    let spent = Resets::Claude(resets(
        &[raw_grant(
            "grant-1",
            &["seven_day_cowork"],
            serde_json::json!({}),
        )],
        serde_json::json!({"exhausted": ["seven_day_cowork"]}),
    ));
    let fixture = claude_not_heard_of(&spent, cx);
    fixture.read.lock().unwrap().clear();
    let plan = Plan {
        agents: vec![Agent::Claude],
        full: false,
    };
    let window = in_window(cx);
    fixture.store.update(window, |store, cx| {
        let home = store.cache.as_ref().unwrap().claude_home.clone();
        store.holds.forget_answer(&home.to_string_lossy());
        store.read(plan, true, false, cx)
    });
    fixture.finish(Provider::Claude, window);
    let read = fixture.read.lock().unwrap().clone();
    assert!(
        read.iter().any(|url| url.contains("cedar_ember=1")),
        "{read:?}"
    );
}

/// The account's two weekly resets with the server wanting `next` used, and
/// `more` laid over the first.
fn two_weekly(next: &str, more: serde_json::Value) -> Resets {
    Resets::Claude(resets(
        &[
            raw_grant("grant-1", &["seven_day"], more),
            raw_grant("grant-2", &["seven_day"], serde_json::json!({})),
        ],
        serde_json::json!({"exhausted": ["seven_day"], "next_grant_id": next}),
    ))
}

#[gpui::test]
fn another_grant_wanted_next_does_not_take_an_open_one_s_place(cx: &mut TestAppContext) {
    let asked = two_weekly("grant-1", serde_json::json!({}));
    for (case, now) in [
        ("next", two_weekly("grant-2", serde_json::json!({}))),
        (
            "not usable",
            two_weekly("grant-2", serde_json::json!({"usable_now": false})),
        ),
        (
            "paused",
            two_weekly("grant-2", serde_json::json!({"paused": true})),
        ),
    ] {
        for restarted in [false, true] {
            let fixture = claude_not_heard_of(&asked, cx);
            if restarted {
                fixture.store.update(cx, |store, _| {
                    let version = store.resetting.version.clone();
                    store.resetting = Resetting {
                        version,
                        ..Resetting::default()
                    };
                });
            }
            fixture.read(Provider::Claude, 60, Some(now.clone()), cx);
            let said = if restarted { "Use reset" } else { "Retry" };
            assert_eq!(label(&fixture, Provider::Claude, cx), said, "{case}");
            let window = in_window(cx);
            fixture.confirm(Provider::Claude, "Use reset", window);
            let used = fixture.used();
            assert_eq!(used.len(), 2, "{case} {restarted}");
            assert_eq!(grant_of(&used[1]), "grant-1", "{case} {restarted}");
            assert_eq!(key_of(&used[1]), key_of(&used[0]), "{case} {restarted}");
        }
    }
}

fn restart(fixture: &Fixture, cx: &mut TestAppContext) {
    fixture.store.update(cx, |store, _| {
        let version = store.resetting.version.clone();
        store.resetting = Resetting {
            version,
            ..Resetting::default()
        };
    });
}

/// The account's weekly resets with the first of them no longer listed.
fn first_weekly_gone() -> Resets {
    two_weekly("grant-2", serde_json::json!({"resets_left": 0}))
}

/// The limit stands, so the first use may still be on its way: only the
/// server's word on the open one makes room for the next.
#[gpui::test]
fn an_open_grant_that_is_gone_is_asked_for_until_the_server_settles_it(cx: &mut TestAppContext) {
    for restarted in [false, true] {
        let fixture = claude_not_heard_of(&two_weekly("grant-1", serde_json::json!({})), cx);
        if restarted {
            restart(&fixture, cx);
        }
        fixture.read(Provider::Claude, 60, Some(first_weekly_gone()), cx);
        let said = if restarted { "Use reset" } else { "Retry" };
        assert_eq!(label(&fixture, Provider::Claude, cx), said);
        let window = in_window(cx);
        fixture.confirm(Provider::Claude, "Use reset", window);
        let used = fixture.used();
        assert_eq!(used.len(), 2);
        assert_eq!(grant_of(&used[1]), "grant-1", "{restarted}");
        assert_eq!(key_of(&used[1]), key_of(&used[0]), "{restarted}");

        // The server answered, so what comes next is a reset of its own.
        window.executor().advance_clock(Duration::from_secs(120));
        fixture.read(Provider::Claude, 60, Some(first_weekly_gone()), window);
        assert_eq!(label(&fixture, Provider::Claude, window), "Use reset");
        fixture.confirm(Provider::Claude, "Use reset", window);
        let used = fixture.used();
        assert_eq!(grant_of(&used[2]), "grant-2");
        assert_ne!(key_of(&used[2]), key_of(&used[0]));
    }
}

/// What a retry that is answered with `status` leaves for the press after it,
/// and whether that one is a new reset.
#[gpui::test]
fn a_refused_retry_ends_an_attempt_whose_grant_is_gone(cx: &mut TestAppContext) {
    let listed = || two_weekly("grant-2", serde_json::json!({}));
    for (status, now, is_new) in [
        (404, first_weekly_gone(), true),
        // These speak of the sign-in and not of the reset.
        (401, first_weekly_gone(), false),
        (403, first_weekly_gone(), false),
        (404, listed(), false),
        (408, first_weekly_gone(), false),
        (409, first_weekly_gone(), false),
        (425, first_weekly_gone(), false),
        (429, first_weekly_gone(), false),
        (500, first_weekly_gone(), false),
    ] {
        let case = format!("{status} {is_new}");
        let fixture = claude_not_heard_of(&two_weekly("grant-1", serde_json::json!({})), cx);
        fixture.read(Provider::Claude, 60, Some(now.clone()), cx);
        fixture.status.store(status, Ordering::SeqCst);
        let window = in_window(cx);
        fixture.confirm(Provider::Claude, "Use reset", window);
        let used = fixture.used();
        assert_eq!(key_of(&used[1]), key_of(&used[0]), "{case}");

        window.executor().advance_clock(Duration::from_secs(120));
        fixture.status.store(200, Ordering::SeqCst);
        fixture.store.update(window, |store, _| {
            store.holds = Default::default();
        });
        fixture.read(Provider::Claude, 60, Some(now), window);
        let said = if is_new { "Use reset" } else { "Retry" };
        assert_eq!(label(&fixture, Provider::Claude, window), said, "{case}");
        fixture.confirm(Provider::Claude, "Use reset", window);
        let used = fixture.used();
        assert_eq!(used.len(), 3, "{case}");
        assert_eq!(key_of(&used[2]) != key_of(&used[0]), is_new, "{case}");
        let grant = if is_new { "grant-2" } else { "grant-1" };
        assert_eq!(grant_of(&used[2]), grant, "{case}");
    }
}

/// The last one was asked for: the way to hear of it stays open.
#[gpui::test]
fn an_open_reset_can_be_asked_for_again_with_no_other_left(cx: &mut TestAppContext) {
    let fixture = not_heard_of(Provider::Claude, cx);
    cx.executor().advance_clock(Duration::from_secs(120));
    let at = (Utc::now() + TimeDelta::hours(2)).to_rfc3339();
    *fixture.claude_session.lock().unwrap() = Some(none_held(100, &at));
    let window = in_window(cx);
    read_claude(&fixture, window);
    let button = fixture.button(Provider::Claude, window);
    assert_eq!(button.map(|button| button.label), Some("Retry".into()));
    fixture.confirm(Provider::Claude, "Use reset", window);
    let used = fixture.used();
    assert_eq!(key_of(&used[1]), key_of(&used[0]));
}

/// The server's session window, with a list of grants that has none in it.
fn none_held(used: u8, resets_at: &str) -> String {
    format!(
        r#"{{"utilization":{used},"resets_at":"{resets_at}"}},
            "cedar_ember":{{"eligible":true,"grants":[]}}"#
    )
}

/// Has the store ask the server about Claude, as its poll does.
fn read_claude(fixture: &Fixture, cx: &mut VisualTestContext) {
    ask_claude(fixture, cx);
    fixture.finish(Provider::Claude, cx);
}

fn ask_claude(fixture: &Fixture, cx: &mut VisualTestContext) {
    fixture.read.lock().unwrap().clear();
    let plan = Plan {
        agents: vec![Agent::Claude],
        full: false,
    };
    fixture.store.update(cx, |store, cx| {
        let home = store.cache.as_ref().unwrap().claude_home.clone();
        store.holds.forget_answer(&home.to_string_lossy());
        store.read(plan, true, false, cx)
    });
}

fn asked_for_grants(fixture: &Fixture) -> bool {
    let read = fixture.read.lock().unwrap();
    assert!(!read.is_empty(), "nothing was read");
    read.iter().any(|url| url.contains("cedar_ember=1"))
}

/// Nothing but the server's list shows this limit, and once the last grant is
/// used that has nothing in it.
#[gpui::test]
fn a_list_read_with_no_grant_in_it_ends_an_attempt_and_no_answer_does_not(cx: &mut TestAppContext) {
    let spent = Resets::Claude(resets(
        &[raw_grant(
            "grant-1",
            &["seven_day_cowork"],
            serde_json::json!({}),
        )],
        serde_json::json!({"exhausted": ["seven_day_cowork"]}),
    ));
    let at = (Utc::now() + TimeDelta::hours(2)).to_rfc3339();
    let window = format!(r#"{{"utilization":60,"resets_at":"{at}"}}"#);
    for (answer, ends) in [
        (none_held(60, &at), true),
        // Without a word of the grants.
        (window.clone(), false),
        (format!(r#"{window},"cedar_ember":null"#), false),
        (
            format!(r#"{window},"cedar_ember":{{"eligible":true,"grants":[{{"id":7}}]}}"#),
            false,
        ),
        // Not to be used now is not to hold none.
        (format!("{window},{NOT_ELIGIBLE}"), false),
    ] {
        let fixture = claude_not_heard_of(&spent, cx);
        *fixture.claude_session.lock().unwrap() = Some(answer.clone());
        let cx = in_window(cx);
        read_claude(&fixture, cx);
        assert!(asked_for_grants(&fixture), "{answer}");
        cx.run_until_parked();
        read_claude(&fixture, cx);
        assert_eq!(!asked_for_grants(&fixture), ends, "{answer}");
    }
}

/// As the server says it while a reset cannot be used, which may well follow
/// one that was.
const NOT_ELIGIBLE: &str =
    r#""cedar_ember":{"eligible":false,"ineligible_reason":"cooldown","grants":[]}"#;

#[gpui::test]
fn an_account_that_is_not_eligible_now_keeps_its_open_reset(cx: &mut TestAppContext) {
    let spent = Resets::Claude(resets(
        &[raw_grant("grant-1", &["seven_day"], serde_json::json!({}))],
        serde_json::json!({"at_limit": true}),
    ));
    let at = (Utc::now() + TimeDelta::hours(2)).to_rfc3339();
    let fixture = claude_not_heard_of(&spent, cx);
    *fixture.claude_session.lock().unwrap() = Some(format!(
        r#"{{"utilization":60,"resets_at":"{at}"}},{NOT_ELIGIBLE}"#
    ));
    let window = in_window(cx);
    read_claude(&fixture, window);
    assert!(asked_for_grants(&fixture));

    fixture.read(Provider::Claude, 60, Some(spent), window);
    assert_eq!(label(&fixture, Provider::Claude, window), "Retry");
    fixture.confirm(Provider::Claude, "Use reset", window);
    let used = fixture.used();
    assert_eq!(used.len(), 2);
    assert_eq!(key_of(&used[1]), key_of(&used[0]));
}

/// The open one is of the account it was asked for: another in use meanwhile
/// has nothing to ask about it, and it is there again with that account.
#[gpui::test]
fn another_account_does_not_ask_after_the_open_reset_of_the_one_before(cx: &mut TestAppContext) {
    let spent = Resets::Claude(resets(
        &[raw_grant("grant-1", &["seven_day"], serde_json::json!({}))],
        serde_json::json!({"at_limit": true}),
    ));
    let at = (Utc::now() + TimeDelta::hours(2)).to_rfc3339();
    let fixture = claude_not_heard_of(&spent, cx);
    *fixture.claude_session.lock().unwrap() =
        Some(format!(r#"{{"utilization":60,"resets_at":"{at}"}}"#));
    fixture.sign_in("b");
    fixture.read(Provider::Claude, 60, Some(spent.clone()), cx);
    // What is refused and not offered again leaves nothing of its own.
    fixture.status.store(401, Ordering::SeqCst);
    let window = in_window(cx);
    fixture.confirm(Provider::Claude, "Use reset", window);
    assert_eq!(fixture.used().len(), 2);
    fixture.store.update(window, |store, _| {
        store.holds = Default::default();
    });

    // The read after a press asks in any case.
    read_claude(&fixture, window);
    read_claude(&fixture, window);
    assert!(!asked_for_grants(&fixture));

    fixture.sign_in("a");
    fixture.status.store(200, Ordering::SeqCst);
    fixture.read(Provider::Claude, 60, Some(spent), window);
    fixture.confirm(Provider::Claude, "Use reset", window);
    let used = fixture.used();
    assert_eq!(used.len(), 3);
    assert_eq!(key_of(&used[2]), key_of(&used[0]));
}

/// Nor does it where nothing was pressed for the other account.
#[gpui::test]
fn an_account_only_switched_to_does_not_ask_after_the_open_reset(cx: &mut TestAppContext) {
    let spent = Resets::Claude(resets(
        &[raw_grant("grant-1", &["seven_day"], serde_json::json!({}))],
        serde_json::json!({"at_limit": true}),
    ));
    let at = (Utc::now() + TimeDelta::hours(2)).to_rfc3339();
    let fixture = claude_not_heard_of(&spent, cx);
    *fixture.claude_session.lock().unwrap() =
        Some(format!(r#"{{"utilization":60,"resets_at":"{at}"}}"#));
    let window = in_window(cx);
    // The read after the press asks in any case.
    read_claude(&fixture, window);
    read_claude(&fixture, window);
    assert!(asked_for_grants(&fixture), "its own account still asks");

    fixture.sign_in("b");
    fixture.read(Provider::Claude, 60, Some(spent), window);
    read_claude(&fixture, window);
    read_claude(&fixture, window);
    assert!(!asked_for_grants(&fixture));
}

/// What a wait holds back is not sent for the sake of an open reset.
#[gpui::test]
fn an_open_reset_asks_nothing_while_claude_is_held(cx: &mut TestAppContext) {
    let fixture = not_heard_of(Provider::Claude, cx);
    let cx = in_window(cx);
    fixture.store.update(cx, |store, _| {
        let home = store.cache.as_ref().unwrap().claude_home.clone();
        store.holds.met_rate_limit(&home.to_string_lossy(), None);
    });
    read_claude(&fixture, cx);
    assert_eq!(fixture.read.lock().unwrap().clone(), Vec::<String>::new());
}

/// "Retry" says that no second reset is used, which is true of this limit only:
/// a refused try leaves nothing open, and the next press is a new reset.
#[gpui::test]
fn a_refused_try_is_not_offered_again_at_a_later_limit(cx: &mut TestAppContext) {
    for provider in BOTH {
        let fixture = fixture(cx);
        fixture.full.store(true, Ordering::SeqCst);
        fixture.status.store(404, Ordering::SeqCst);
        fixture.spent(provider, resets_of(provider), cx);
        let window = in_window(cx);
        fixture.confirm(provider, "Use reset", window);
        fixture.spent(provider, resets_of(provider), window);
        assert_eq!(label(&fixture, provider, window), "Retry", "{provider:?}");

        fixture.read(provider, 3, Some(resets_of(provider)), window);
        fixture.spent(provider, resets_of(provider), window);
        assert_eq!(
            label(&fixture, provider, window),
            "Use reset",
            "{provider:?}"
        );
    }
}

/// Without a way back to the open one, nobody could use any.
#[gpui::test]
fn an_open_reset_of_another_kind_is_offered_after_it_stood_in_the_way(cx: &mut TestAppContext) {
    let both = |more| {
        Resets::Claude(resets(
            &[
                raw_grant("grant-1", &["seven_day"], more),
                raw_grant(
                    "grant-2",
                    &["five_hour", "seven_day"],
                    serde_json::json!({}),
                ),
            ],
            serde_json::json!({"exhausted": ["seven_day"]}),
        ))
    };
    let only_first = Resets::Claude(resets(
        &[raw_grant("grant-1", &["seven_day"], serde_json::json!({}))],
        serde_json::json!({"exhausted": ["seven_day"]}),
    ));
    let fixture = claude_not_heard_of(&only_first, cx);
    fixture.store.update(cx, |store, _| {
        let version = store.resetting.version.clone();
        store.resetting = Resetting {
            version,
            ..Resetting::default()
        };
    });
    let paused = both(serde_json::json!({"paused": true}));
    fixture.read(Provider::Claude, 60, Some(paused.clone()), cx);
    let window = in_window(cx);
    fixture.confirm(Provider::Claude, "Use reset", window);
    assert_eq!(fixture.used().len(), 1, "the full one is not sent");

    fixture.read(Provider::Claude, 60, Some(paused), window);
    assert_eq!(label(&fixture, Provider::Claude, window), "Retry");
    fixture.press(Provider::Claude, window);
    let (_, detail) = window.pending_prompt().expect("a question");
    assert!(detail.contains("Weekly reset"), "{detail}");
    window.simulate_prompt_answer("Weekly reset · 1 left · use by Dec 30");
    fixture.finish(Provider::Claude, window);
    let used = fixture.used();
    assert_eq!(key_of(&used[1]), key_of(&used[0]));
}

/// A tab open since before the reset, telling again what it last heard.
fn report(fixture: &Fixture, window: UsageWindow, cx: &mut TestAppContext) {
    report_of("a-tab", fixture, window, cx);
}

fn report_of(tab: &str, fixture: &Fixture, window: UsageWindow, cx: &mut TestAppContext) {
    report_all_of(tab, fixture, vec![window], cx);
}

fn report_all_of(tab: &str, fixture: &Fixture, windows: Vec<UsageWindow>, cx: &mut TestAppContext) {
    let sign_in = fixture.cache.sign_in(Provider::Claude, None);
    fixture.store.update(cx, |store, cx| {
        store.take_live_claude(std::path::Path::new(tab), windows, None, Some(sign_in), cx)
    });
    cx.run_until_parked();
}

fn session_percent(fixture: &Fixture, cx: &mut TestAppContext) -> u8 {
    fixture
        .store
        .read_with(cx, |store, _| store.sources[0].windows[0].percent)
}

#[gpui::test]
fn an_idle_session_does_not_bring_back_the_limit_a_reset_lifted(cx: &mut TestAppContext) {
    let at = (Utc::now() + TimeDelta::hours(2)).to_rfc3339();
    for (status, answer) in [
        (200, r#"{"utilization":0,"resets_at":null}"#.to_string()),
        // The same window, less used than the session last heard.
        (200, format!(r#"{{"utilization":4,"resets_at":"{at}"}}"#)),
        // It may have been used.
        (500, r#"{"utilization":0,"resets_at":null}"#.to_string()),
    ] {
        let fixture = fixture(cx);
        fixture.status.store(status, Ordering::SeqCst);
        *fixture.claude_session.lock().unwrap() = Some(answer.clone());
        fixture.spent(Provider::Claude, grants(), cx);
        let before = full(WindowKind::Session);
        fixture.store.update(cx, |store, cx| {
            store.sources[0].windows = vec![before.clone()];
            store.sources[0].reported_at = Some(store.now(cx));
        });
        let window = in_window(cx);
        fixture.confirm(Provider::Claude, "Use reset", window);
        let lifted = session_percent(&fixture, window);
        assert!(lifted < 100, "{answer}: the server's answer stands");

        report(&fixture, before.clone(), window);
        assert_eq!(session_percent(&fixture, window), lifted, "{answer}");

        // The next window is news.
        let next = UsageWindow {
            percent: 7,
            resets_at: before.resets_at.map(|at| at + TimeDelta::hours(4)),
            ..before
        };
        report(&fixture, next, window);
        assert_eq!(session_percent(&fixture, window), 7, "{answer}");
    }
}

/// Guards the way out: what is refused after a reset is not everything.
#[gpui::test]
fn a_report_of_a_limit_the_reset_did_not_lift_is_heard(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.spent(Provider::Claude, grants(), cx);
    let window = in_window(cx);
    fixture.confirm(Provider::Claude, "Use reset", window);
    let weekly = UsageWindow {
        percent: 41,
        ..full(WindowKind::Weekly)
    };
    report(&fixture, weekly, window);
    let shown = fixture.store.read_with(window, |store, _| {
        store.sources[0]
            .windows
            .iter()
            .map(|window| window.percent)
            .collect::<Vec<_>>()
    });
    assert_eq!(shown, [3, 41]);
}

/// A weekly or full reset leaves the week its reset time, so a report cannot be
/// told by that alone. What a tab says anew is heard, and what it repeats is
/// not, whichever number that was.
#[gpui::test]
fn a_tab_is_heard_again_once_it_says_something_new(cx: &mut TestAppContext) {
    for status in [200, 500] {
        let fixture = fixture(cx);
        fixture.status.store(status, Ordering::SeqCst);
        fixture.spent(Provider::Claude, grants(), cx);
        let before = full(WindowKind::Session);
        let at = before.resets_at.unwrap().to_rfc3339();
        *fixture.claude_session.lock().unwrap() =
            Some(format!(r#"{{"utilization":4,"resets_at":"{at}"}}"#));
        let says = |percent| UsageWindow {
            percent,
            ..before.clone()
        };
        fixture.store.update(cx, |store, _| {
            store.sources[0].windows = vec![before.clone()];
        });
        report_of("idle", &fixture, says(97), cx);
        report_of("busy", &fixture, before.clone(), cx);
        let window = in_window(cx);
        fixture.confirm(Provider::Claude, "Use reset", window);
        assert_eq!(session_percent(&fixture, window), 4, "{status}");

        for (tab, percent, shown) in [
            ("idle", 97, 4),
            ("busy", 100, 4),
            ("busy", 9, 9),
            ("idle", 97, 9),
            ("idle", 12, 12),
            // It was heard since, so this is not the old number.
            ("idle", 97, 97),
            ("busy", 100, 100),
        ] {
            report_of(tab, &fixture, says(percent), window);
            assert_eq!(
                session_percent(&fixture, window),
                shown,
                "{status}: {tab} says {percent}"
            );
        }
    }
}

/// What a tab says between the request and its answer may be from before the
/// reset, so its repeating that is no news either.
#[gpui::test]
fn a_report_that_comes_while_the_reset_is_sent_is_not_news_after_it(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.spent(Provider::Claude, grants(), cx);
    let before = full(WindowKind::Session);
    let at = before.resets_at.unwrap().to_rfc3339();
    *fixture.claude_session.lock().unwrap() =
        Some(format!(r#"{{"utilization":4,"resets_at":"{at}"}}"#));
    let says = |percent| UsageWindow {
        percent,
        ..before.clone()
    };
    fixture.store.update(cx, |store, _| {
        store.sources[0].windows = vec![before.clone()];
    });
    report_of("a-tab", &fixture, says(97), cx);

    let (answer, held_back) = futures::channel::oneshot::channel();
    *fixture.held_back.lock().unwrap() = Some(held_back);
    let window = in_window(cx);
    fixture.press(Provider::Claude, window);
    window.simulate_prompt_answer("Use reset");
    // The sign-in is read on a real thread first.
    let given_up = std::time::Instant::now() + Duration::from_secs(30);
    while fixture.used().is_empty() {
        assert!(std::time::Instant::now() < given_up, "it was not sent");
        window.run_until_parked();
        std::thread::yield_now();
    }
    report_of("a-tab", &fixture, says(98), window);
    assert!(
        fixture
            .store
            .read_with(window, |store, _| store.is_using_reset(Provider::Claude)),
        "it is still out"
    );
    answer.send(()).expect("the request waits");
    fixture.finish(Provider::Claude, window);
    assert_eq!(session_percent(&fixture, window), 4);

    report_of("a-tab", &fixture, says(98), window);
    assert_eq!(session_percent(&fixture, window), 4, "what it said before");
    report_of("a-tab", &fixture, says(9), window);
    assert_eq!(session_percent(&fixture, window), 9);
}

/// The session and the week, which a weekly reset leaves its reset time.
#[derive(Clone)]
struct SpentWeek {
    resets_at: DateTime<Utc>,
}

impl SpentWeek {
    fn windows(&self, session: u8, week: u8) -> Vec<UsageWindow> {
        [(WindowKind::Session, session), (WindowKind::Weekly, week)]
            .into_iter()
            .map(|(kind, percent)| UsageWindow {
                percent,
                resets_at: Some(self.resets_at),
                ..full(kind)
            })
            .collect()
    }

    fn reply(&self, session: u8, week: u8) -> String {
        let at = self.resets_at.to_rfc3339();
        let grant = raw_grant("grant-1", &["seven_day"], serde_json::json!({}));
        format!(
            r#"{{"utilization":{session},"resets_at":"{at}"}},
                "seven_day":{{"utilization":{week},"resets_at":"{at}"}},
                "cedar_ember":{{"eligible":true,"grants":[{grant}]}}"#
        )
    }

    /// The week used up, as a tab has said too, and a weekly reset to use.
    fn shown(cx: &mut TestAppContext) -> (Self, Fixture) {
        let week = Self {
            resets_at: Utc::now() + TimeDelta::hours(2),
        };
        let fixture = fixture(cx);
        let grant = raw_grant("grant-1", &["seven_day"], serde_json::json!({}));
        let held = Resets::Claude(resets(&[grant], serde_json::json!({})));
        fixture.spent(Provider::Claude, held, cx);
        fixture.store.update(cx, |store, _| {
            store.sources[0].windows = week.windows(30, 100);
        });
        report_all_of("a-tab", &fixture, week.windows(30, 100), cx);
        (week, fixture)
    }
}

fn percents(fixture: &Fixture, cx: &mut TestAppContext) -> Vec<u8> {
    fixture.store.read_with(cx, |store, _| {
        let windows = store.sources[0].windows.iter();
        windows.map(|window| window.percent).collect()
    })
}

/// Waits for the next request that is not a reset to be on its way.
fn until_asked(fixture: &Fixture, cx: &mut VisualTestContext) {
    let given_up = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        cx.run_until_parked();
        if !fixture.read.lock().unwrap().is_empty() {
            return;
        }
        assert!(std::time::Instant::now() < given_up, "nothing was asked");
        std::thread::yield_now();
    }
}

/// A session that stands by the rest of its numbers does not stand by the week
/// it had from before the reset, so the server is not behind it.
#[gpui::test]
fn a_report_before_the_first_read_does_not_keep_the_week_a_reset_lifted(cx: &mut TestAppContext) {
    let (week, fixture) = SpentWeek::shown(cx);
    *fixture.claude_session.lock().unwrap() = Some(week.reply(31, 4));
    let (answer, held_back) = futures::channel::oneshot::channel();
    *fixture.read_held_back.lock().unwrap() = Some(held_back);
    let window = in_window(cx);
    fixture.press(Provider::Claude, window);
    window.simulate_prompt_answer("Use reset");
    until_asked(&fixture, window);
    assert_eq!(fixture.used().len(), 1);

    report_all_of("a-tab", &fixture, week.windows(31, 100), window);
    assert_eq!(percents(&fixture, window), [31, 100]);
    answer.send(()).expect("the request waits");
    fixture.finish(Provider::Claude, window);
    assert_eq!(percents(&fixture, window), [31, 4]);

    // A week used up anew is heard, and the server can be behind that.
    report_all_of("a-tab", &fixture, week.windows(31, 9), window);
    report_all_of("a-tab", &fixture, week.windows(31, 100), window);
    assert_eq!(percents(&fixture, window), [31, 100]);
    read_claude(&fixture, window);
    assert_eq!(percents(&fixture, window), [31, 100]);
}

#[gpui::test]
fn a_first_read_that_fails_does_not_keep_the_week_a_reset_lifted(cx: &mut TestAppContext) {
    // What the tab says then, what is shown for it, and after a good read.
    for (said, shown, read) in [(5, 5, 5), (100, 100, 4)] {
        let (week, fixture) = SpentWeek::shown(cx);
        *fixture.claude_session.lock().unwrap() = Some(week.reply(31, 4));
        fixture.reads_fail.store(true, Ordering::SeqCst);
        let window = in_window(cx);
        fixture.confirm(Provider::Claude, "Use reset", window);
        assert_eq!(percents(&fixture, window), [30, 100], "{said}");

        report_all_of("a-tab", &fixture, week.windows(31, said), window);
        assert_eq!(percents(&fixture, window), [31, shown], "{said}");
        fixture.reads_fail.store(false, Ordering::SeqCst);
        read_claude(&fixture, window);
        assert_eq!(percents(&fixture, window), [31, read], "{said}");
    }
}

/// The server can take a while to show a reset, and until it does its answers
/// are no better than what was shown.
#[gpui::test]
fn a_first_read_from_before_the_reset_does_not_keep_the_week_either(cx: &mut TestAppContext) {
    let (week, fixture) = SpentWeek::shown(cx);
    *fixture.claude_session.lock().unwrap() = Some(week.reply(30, 100));
    let window = in_window(cx);
    fixture.confirm(Provider::Claude, "Use reset", window);
    report_all_of("a-tab", &fixture, week.windows(31, 100), window);
    assert_eq!(percents(&fixture, window), [31, 100]);

    *fixture.claude_session.lock().unwrap() = Some(week.reply(31, 4));
    read_claude(&fixture, window);
    assert_eq!(percents(&fixture, window), [31, 4]);
}

/// A tab's number is rounded down, so 99 % beside the server's 100 % is no word
/// of a lifted limit: closing the attempt on it would make a second reset of one.
#[gpui::test]
fn a_tab_just_short_of_the_server_does_not_end_an_open_reset(cx: &mut TestAppContext) {
    let (week, fixture) = SpentWeek::shown(cx);
    *fixture.claude_session.lock().unwrap() = Some(week.reply(31, 100));
    fixture.status.store(500, Ordering::SeqCst);
    fixture.reads_fail.store(true, Ordering::SeqCst);
    let window = in_window(cx);
    fixture.confirm(Provider::Claude, "Use reset", window);
    fixture.status.store(200, Ordering::SeqCst);
    fixture.reads_fail.store(false, Ordering::SeqCst);
    window.executor().advance_clock(Duration::from_secs(120));

    let (answer, held_back) = futures::channel::oneshot::channel();
    *fixture.read_held_back.lock().unwrap() = Some(held_back);
    ask_claude(&fixture, window);
    until_asked(&fixture, window);
    report_all_of("a-tab", &fixture, week.windows(31, 99), window);
    answer.send(()).expect("the request waits");
    fixture.finish(Provider::Claude, window);
    assert_eq!(percents(&fixture, window), [31, 100]);

    assert_eq!(label(&fixture, Provider::Claude, window), "Retry");
    fixture.confirm(Provider::Claude, "Use reset", window);
    let used = fixture.used();
    assert_eq!(used.len(), 2);
    assert_eq!(key_of(&used[1]), key_of(&used[0]));
}
