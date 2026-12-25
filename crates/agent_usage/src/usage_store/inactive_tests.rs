//! The sweep of the other accounts, over temp account homes with made-up
//! tokens and a fake server that counts what it is sent.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use agent_toolkit::accounts::{self, Accounts, Provider};
use gpui::{AppContext as _, Entity, TestAppContext, UpdateGlobal as _};
use http_client::{AsyncBody, FakeHttpClient, Response};

use super::tests::{init_settings, switch_local_usage_off};
use super::*;
use crate::{
    claude_holds::ClaudeHolds,
    codex_auth::tests::{signed_in, token},
    codex_backend::tests::REPLY,
    inactive_accounts::AccountsWatch,
    usage_cache::UsageCache,
};

/// What reached the server: where it went and under which token.
#[derive(Clone, Debug)]
pub(super) struct Sent {
    host: String,
    token: String,
}

pub(super) struct Fixture {
    directory: tempfile::TempDir,
    pub(super) cache: UsageCache,
    pub(super) store: Entity<AgentUsageStore>,
    sent: Arc<Mutex<Vec<Sent>>>,
    /// What the server answers under a token; 200 where it names none.
    refusals: Arc<Mutex<Vec<(String, u16)>>>,
}

pub(super) fn claude_token(name: &str) -> String {
    format!("made-up-claude-{name}")
}

/// The session use the server states under `token`: 41 for `a`, 77 for others.
fn used_under(token: &str) -> u8 {
    if token.ends_with("-a") { 41 } else { 77 }
}

pub(super) fn fixture(cx: &mut TestAppContext) -> Fixture {
    // The sign-in files are read on real threads.
    cx.executor().allow_parking();
    init_settings(cx);
    switch_local_usage_off(cx);
    let directory = tempfile::tempdir().expect("a temp dir");
    let cache = UsageCache::under(directory.path());
    let sent = Arc::new(Mutex::new(Vec::new()));
    let refusals = Arc::new(Mutex::new(Vec::<(String, u16)>::new()));
    let client = FakeHttpClient::create({
        let sent = sent.clone();
        let refusals = refusals.clone();
        move |request| {
            let host = request.uri().host().unwrap_or_default().to_string();
            let token = request
                .headers()
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .trim_start_matches("Bearer ")
                .to_string();
            let status = refusals
                .lock()
                .expect("no poisoned lock")
                .iter()
                .find(|(refused, _)| *refused == token)
                .map_or(200, |(_, status)| *status);
            let body = if host == "chatgpt.com" {
                REPLY.to_string()
            } else {
                format!(
                    r#"{{"five_hour":{{"utilization":{},"resets_at":"2099-01-01T00:00:00Z"}}}}"#,
                    used_under(&token)
                )
            };
            sent.lock()
                .expect("no poisoned lock")
                .push(Sent { host, token });
            async move {
                let mut response = Response::builder().status(status);
                if status == 429 {
                    response = response.header("retry-after", "600");
                }
                Ok(response.body(AsyncBody::from(body))?)
            }
        }
    });
    cx.update(|cx| cx.set_http_client(client));
    let store = cx.new(|cx| {
        let mut store = AgentUsageStore::test_with_cache(cache.clone());
        store.follow_test_clock(cx);
        store
    });
    Fixture {
        directory,
        cache,
        store,
        sent,
        refusals,
    }
}

impl Fixture {
    /// Saves an account called `name`, signed in under a token of that name,
    /// and gives its id.
    pub(super) fn add(&self, provider: Provider, name: &str) -> String {
        let known =
            agent_toolkit::store::update(&self.cache.accounts_file, |known: &mut Accounts| {
                known.add(provider, name);
                Ok(())
            })
            .expect("the list is saved");
        let account = known
            .accounts
            .iter()
            .find(|account| account.label == name && account.provider == provider)
            .expect("just added")
            .clone();
        let home = accounts::home(&self.cache.accounts_root, &account).expect("a home");
        std::fs::create_dir_all(&home).expect("a temp dir");
        match provider {
            Provider::Claude => {
                std::fs::write(
                    home.join(".credentials.json"),
                    format!(
                        r#"{{"claudeAiOauth":{{"accessToken":"{}","subscriptionType":"max"}}}}"#,
                        claude_token(name)
                    ),
                )
                .expect("a temp file");
                std::fs::write(
                    home.join(".claude.json"),
                    format!(r#"{{"oauthAccount":{{"emailAddress":"{name}@made-up.example"}}}}"#),
                )
                .expect("a temp file");
            }
            Provider::Codex => {
                std::fs::write(home.join("auth.json"), signed_in(&token(name, None)))
                    .expect("a temp file");
            }
        }
        account.id
    }

    /// Forgets what Claude's holds would answer again without a request. They go
    /// by the real clock, which a test cannot pass.
    pub(super) fn age_the_holds(&self, cx: &mut TestAppContext) {
        self.store
            .update(cx, |store, _| store.holds = ClaudeHolds::of_the_app());
    }

    pub(super) fn home(&self, id: &str) -> PathBuf {
        self.cache.accounts_root.join(id).join("home")
    }

    pub(super) fn refuse(&self, token: String, status: u16) {
        self.refusals
            .lock()
            .expect("no poisoned lock")
            .push((token, status));
    }

    pub(super) fn open(&self, provider: Provider, cx: &mut TestAppContext) -> AccountsWatch {
        let watch = self
            .store
            .update(cx, |store, cx| store.read_inactive_accounts(provider, cx));
        self.settle(cx);
        watch
    }

    /// Runs until no account is being read and no read of the account in use is
    /// out.
    pub(super) fn settle(&self, cx: &mut TestAppContext) {
        loop {
            cx.run_until_parked();
            let busy = self.store.read_with(cx, |store, _| {
                store.is_fetching()
                    || store
                        .others
                        .iter()
                        .any(|others| others.held.values().any(|held| held.reading))
            });
            if !busy {
                return;
            }
            let answered = self.store.next_notification(Duration::ZERO, cx);
            cx.foreground_executor().block_test(answered);
        }
    }

    pub(super) fn pass(&self, seconds: u64, cx: &mut TestAppContext) {
        for _ in 0..seconds {
            cx.executor().advance_clock(Duration::from_secs(1));
            self.settle(cx);
        }
    }

    pub(super) fn sent(&self) -> Vec<Sent> {
        self.sent.lock().expect("no poisoned lock").clone()
    }

    pub(super) fn tokens(&self) -> Vec<String> {
        self.sent().into_iter().map(|sent| sent.token).collect()
    }

    pub(super) fn percent(
        &self,
        provider: Provider,
        id: Option<&str>,
        cx: &mut TestAppContext,
    ) -> Vec<u8> {
        self.store.read_with(cx, |store, _| {
            store
                .account_usage(provider, id)
                .source
                .windows
                .iter()
                .map(|window| window.percent)
                .collect()
        })
    }
}

#[gpui::test]
fn opening_the_list_asks_each_other_account_once_two_seconds_apart(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let a = fixture.add(Provider::Claude, "a");
    let b = fixture.add(Provider::Claude, "b");
    fixture.add(Provider::Claude, "c");
    assert!(
        fixture.sent().is_empty(),
        "nothing while the list is closed"
    );

    let _watch = fixture.open(Provider::Claude, cx);
    assert_eq!(fixture.tokens(), [claude_token("a")]);
    fixture.pass(1, cx);
    assert_eq!(fixture.tokens().len(), 1);
    fixture.pass(1, cx);
    assert_eq!(fixture.tokens(), [claude_token("a"), claude_token("b")]);
    fixture.pass(10, cx);
    assert_eq!(
        fixture.tokens(),
        [claude_token("a"), claude_token("b"), claude_token("c")]
    );
    assert!(
        fixture
            .sent()
            .iter()
            .all(|sent| sent.host == "api.anthropic.com"),
        "{:?}",
        fixture.sent()
    );

    // Each under its own name, and none of it written down.
    assert_eq!(fixture.percent(Provider::Claude, Some(&a), cx), [41]);
    assert_eq!(fixture.percent(Provider::Claude, Some(&b), cx), [77]);
    assert_eq!(
        fixture.percent(Provider::Claude, None, cx),
        Vec::<u8>::new()
    );
    assert!(!fixture.cache.file.exists(), "nothing is saved");
}

#[gpui::test]
fn a_second_opening_neither_restarts_nor_repeats_within_a_minute(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.add(Provider::Claude, "a");
    fixture.add(Provider::Claude, "b");

    let first = fixture.open(Provider::Claude, cx);
    let second = fixture.open(Provider::Claude, cx);
    assert_eq!(
        fixture.tokens().len(),
        1,
        "one sweep, still two seconds apart"
    );
    fixture.pass(3, cx);
    assert_eq!(fixture.tokens().len(), 2);

    drop((first, second));
    fixture.pass(30, cx);
    let third = fixture.open(Provider::Claude, cx);
    fixture.pass(5, cx);
    assert_eq!(fixture.tokens().len(), 2, "asked under a minute ago");

    drop(third);
    fixture.pass(30, cx);
    fixture.age_the_holds(cx);
    let _fourth = fixture.open(Provider::Claude, cx);
    fixture.pass(5, cx);
    assert_eq!(fixture.tokens().len(), 4);
}

#[gpui::test]
fn closing_the_list_stops_the_sweep(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.add(Provider::Claude, "a");
    fixture.add(Provider::Claude, "b");

    let watch = fixture.open(Provider::Claude, cx);
    drop(watch);
    fixture.pass(10, cx);

    assert_eq!(fixture.tokens(), [claude_token("a")]);
}

#[gpui::test]
fn a_claude_sweep_stops_on_any_refusal(cx: &mut TestAppContext) {
    for status in [429, 401, 403] {
        let fixture = fixture(cx);
        fixture.add(Provider::Claude, "a");
        fixture.add(Provider::Claude, "b");
        fixture.refuse(claude_token("a"), status);

        let watch = fixture.open(Provider::Claude, cx);
        fixture.pass(10, cx);
        assert_eq!(fixture.tokens(), [claude_token("a")], "{status}");

        drop(watch);
        let _again = fixture.open(Provider::Claude, cx);
        fixture.pass(10, cx);
        assert_eq!(fixture.tokens().len(), 1, "{status}: stopped for a minute");
    }
}

#[gpui::test]
fn a_rate_limit_holds_every_account_for_the_wait_it_named(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.add(Provider::Claude, "a");
    fixture.add(Provider::Claude, "b");
    fixture.refuse(claude_token("a"), 429);

    let watch = fixture.open(Provider::Claude, cx);
    drop(watch);
    fixture.pass(61, cx);
    let again = fixture.open(Provider::Claude, cx);
    fixture.pass(10, cx);
    assert_eq!(
        fixture.tokens(),
        [claude_token("a")],
        "the server named ten minutes"
    );

    drop(again);
    fixture.pass(700, cx);
    fixture.refusals.lock().expect("no poisoned lock").clear();
    fixture.age_the_holds(cx);
    let _later = fixture.open(Provider::Claude, cx);
    fixture.pass(5, cx);
    assert!(
        fixture.tokens().contains(&claude_token("b")),
        "{:?}",
        fixture.tokens()
    );
}

#[gpui::test]
fn with_the_switch_off_no_claude_account_is_asked(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.add(Provider::Claude, "a");
    cx.update(|cx| {
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content
                    .status_bar
                    .get_or_insert_default()
                    .claude_usage_polling = Some(false);
            });
        });
    });

    let _watch = fixture.open(Provider::Claude, cx);
    fixture.pass(10, cx);

    assert!(fixture.sent().is_empty());
}

#[gpui::test]
fn codex_accounts_are_read_over_http_alone(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let a = fixture.add(Provider::Codex, "sweep-a");
    fixture.add(Provider::Codex, "sweep-b");
    let started = crate::codex::app_servers_started();

    let _watch = fixture.open(Provider::Codex, cx);
    fixture.pass(5, cx);

    assert_eq!(
        fixture.tokens(),
        [token("sweep-a", None), token("sweep-b", None)]
    );
    assert!(fixture.sent().iter().all(|sent| sent.host == "chatgpt.com"));
    assert_eq!(crate::codex::app_servers_started(), started);
    assert_eq!(fixture.percent(Provider::Codex, Some(&a), cx), [12, 34]);
}

/// A refusal of one Codex account says nothing of the next.
#[gpui::test]
fn a_codex_sweep_goes_on_past_a_refusal(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.add(Provider::Codex, "refused-a");
    fixture.add(Provider::Codex, "refused-b");
    fixture.refuse(token("refused-a", None), 401);

    let _watch = fixture.open(Provider::Codex, cx);
    fixture.pass(5, cx);

    assert_eq!(fixture.tokens().len(), 2);
}

#[gpui::test]
fn an_account_sharing_the_selected_home_takes_its_reading(cx: &mut TestAppContext) {
    let mut fixture = fixture(cx);
    let shared = fixture.add(Provider::Claude, "a");
    fixture.add(Provider::Claude, "b");
    // The CLI's own home is that account's, as under `CLAUDE_CONFIG_DIR`.
    fixture.cache.claude_home = fixture.home(&shared);
    let cache = fixture.cache.clone();
    fixture.store.update(cx, |store, _| {
        store.cache = Some(cache);
        store.apply(
            Outcome::Windows(vec![window(9)].into()),
            Outcome::Absent,
            chrono::Utc::now(),
        );
    });

    let _watch = fixture.open(Provider::Claude, cx);
    fixture.pass(10, cx);

    assert_eq!(fixture.tokens(), [claude_token("b")]);
    assert_eq!(fixture.percent(Provider::Claude, Some(&shared), cx), [9]);
    assert_eq!(fixture.percent(Provider::Claude, None, cx), [9]);
}

pub(super) fn window(percent: u8) -> crate::UsageWindow {
    crate::UsageWindow {
        percent,
        resets_at: None,
        label: None,
        kind: crate::WindowKind::Session,
        short_of_full: false,
    }
}

/// The numbers on screen are of the account before until the new one answers.
#[gpui::test]
fn the_account_switched_from_keeps_its_numbers_without_being_asked(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let before = fixture.add(Provider::Claude, "a");
    let after = fixture.add(Provider::Claude, "b");
    agent_toolkit::store::update(&fixture.cache.accounts_file, |known: &mut Accounts| {
        known.select(Provider::Claude, Some(&after))
    })
    .expect("the account is selected");
    let home = fixture.home(&before);
    fixture.store.update(cx, |store, cx| {
        // Read by the store's own clock, which the pacing goes by.
        let now = store.now(cx);
        store.apply(
            Outcome::Windows(vec![window(9)].into()),
            Outcome::Absent,
            now,
        );
        store.read_homes[0] = Some(home);
    });

    let _watch = fixture.open(Provider::Claude, cx);
    fixture.pass(10, cx);

    assert!(fixture.tokens().is_empty(), "{:?}", fixture.tokens());
    assert_eq!(fixture.percent(Provider::Claude, Some(&before), cx), [9]);
    assert_eq!(
        fixture.percent(Provider::Claude, Some(&after), cx),
        Vec::<u8>::new(),
        "nothing is shown under another's name"
    );
}

/// A press lifts Claude's minute no more than it does a wait the server named.
#[gpui::test]
fn a_person_s_refresh_keeps_claude_s_minute_and_a_named_wait(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let a = fixture.add(Provider::Claude, "a");
    let _watch = fixture.open(Provider::Claude, cx);
    let refresh = |cx: &mut TestAppContext| {
        fixture.store.update(cx, |store, cx| {
            store.refresh_account(Provider::Claude, Some(&a), cx)
        });
        fixture.settle(cx);
    };

    fixture.pass(15, cx);
    fixture.age_the_holds(cx);
    refresh(cx);
    assert_eq!(fixture.tokens().len(), 1, "asked under a minute ago");

    fixture.pass(46, cx);
    fixture.age_the_holds(cx);
    fixture.refuse(claude_token("a"), 429);
    refresh(cx);
    assert_eq!(fixture.tokens().len(), 2);

    fixture.pass(120, cx);
    refresh(cx);
    assert_eq!(fixture.tokens().len(), 2, "the server named ten minutes");
}

#[gpui::test]
fn choosing_an_account_saves_it_for_new_sessions(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let a = fixture.add(Provider::Claude, "a");

    fixture.store.update(cx, |store, cx| {
        store.select_account(Provider::Claude, Some(a.clone()), cx)
    });
    fixture.settle(cx);

    let known: Accounts =
        agent_toolkit::store::load(&fixture.cache.accounts_file).expect("the saved list");
    assert_eq!(known.selected.get(&Provider::Claude), Some(&a));
    assert!(fixture.directory.path().exists());
}

#[gpui::test]
fn what_is_read_of_an_account_not_in_use_is_recorded_too(cx: &mut TestAppContext) {
    use crate::usage_readings_store::{ReadingLog, ReadingsFile, Unwritten};

    let fixture = fixture(cx);
    fixture.add(Provider::Claude, "a");
    let file = ReadingsFile::beside(&fixture.cache.file);
    let log = cx.new(|cx| ReadingLog::new(file.clone(), cx));
    fixture
        .store
        .update(cx, |store, _| store.history = Some(log));

    let _watch = fixture.open(Provider::Claude, cx);
    cx.executor().advance_clock(Duration::from_secs(300));
    fixture.settle(cx);

    let kept = file.read(&Unwritten::default(), chrono::Utc::now().timestamp());
    let percents: Vec<u8> = kept
        .values()
        .flat_map(|series| series.points.iter().map(|point| point.1))
        .collect();
    assert_eq!(percents, [41]);
}
