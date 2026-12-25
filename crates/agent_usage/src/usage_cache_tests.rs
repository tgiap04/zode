use std::path::{Path, PathBuf};

use agent_toolkit::accounts::{self, Accounts, Provider};
use base64::Engine as _;
use chrono::{DateTime, Utc};
use futures::FutureExt as _;
use gpui::{AppContext as _, Entity, TestAppContext};

use crate::{
    Outcome, SourceState, UsageWindow, WindowKind, claude,
    usage_cache::{Entry, UsageCache, restore},
    usage_parts::{Part, signed_in_through},
    usage_status_copy::FROM_LAST_SESSION,
    usage_store::AgentUsageStore,
};

const OWN_EMAIL: &str = "alexandra@example.com";
const OTHER_EMAIL: &str = "robin@example.com";
const WORK_EMAIL: &str = "alexandra@work.example.com";
const CODEX_EMAIL: &str = "alexandra@codex.example.com";
const USER_NAME: &str = "alexandra";
const TOKEN: &str = "made-up-access-token";
const ACCOUNT_UUID: &str = "0f0f0f0f-made-up-account-uuid";

/// A user's files, all under a temp dir: the CLIs' own sign-ins, one more
/// Claude account kept by Zode, and the place the numbers are saved.
pub(crate) struct Machine {
    pub(crate) directory: tempfile::TempDir,
    pub(crate) cache: UsageCache,
    pub(crate) work_home: PathBuf,
    work_id: String,
}

impl Machine {
    pub(crate) fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let user = directory.path().join("home").join(USER_NAME);
        let accounts_root = user.join("agent_accounts");
        let accounts_file = accounts_root.join("accounts.json");
        let mut known = Accounts::default();
        let work = known.add(Provider::Claude, "work");
        agent_toolkit::store::save(&accounts_file, &known).unwrap();
        let work_home = accounts::home(&accounts_root, &work).unwrap();
        let cache = UsageCache {
            file: directory.path().join("state").join("agent_usage.json"),
            accounts_file,
            accounts_root,
            claude_home: user.join("claude-home"),
            codex_home: user.join(".codex"),
        };
        sign_in_claude(&cache.claude_home, OWN_EMAIL);
        sign_in_claude(&work_home, WORK_EMAIL);
        write(
            &work_home.join(".credentials.json"),
            &format!(r#"{{"claudeAiOauth":{{"accessToken":"{TOKEN}","subscriptionType":"max"}}}}"#),
        );
        let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(format!(r#"{{"email":"{CODEX_EMAIL}"}}"#));
        write(
            &cache.codex_home.join("auth.json"),
            &format!(
                r#"{{"tokens":{{"id_token":"x.{claims}.y","access_token":"{TOKEN}","account_id":"{ACCOUNT_UUID}"}}}}"#
            ),
        );
        Self {
            directory,
            cache,
            work_home,
            work_id: work.id,
        }
    }

    pub(crate) fn select_work(&self) {
        agent_toolkit::store::update(&self.cache.accounts_file, |known: &mut Accounts| {
            known.select(Provider::Claude, Some(&self.work_id))
        })
        .unwrap();
    }

    /// An entry for `percent`, read at `at` from `home`.
    fn entry(&self, home: Option<&Path>, percent: u8, at: DateTime<Utc>) -> Entry {
        let sign_in = self.cache.sign_in(Provider::Claude, home);
        Entry::new(sign_in, &[window(percent, None)], at).expect("an entry to save")
    }

    /// Saves Claude's numbers as a run before this one would have.
    fn saved(&self, home: Option<&Path>, percent: u8, at: DateTime<Utc>) {
        let entry = self.entry(home, percent, at);
        self.cache.record(Provider::Claude, Some(entry)).unwrap();
    }

    /// A store of this machine that has just loaded the file.
    pub(crate) fn started(&self, cx: &mut TestAppContext) -> Entity<AgentUsageStore> {
        let store = cx.new(|_| AgentUsageStore::test_new());
        self.attach(&store, cx);
        store
    }

    fn attach(&self, store: &Entity<AgentUsageStore>, cx: &mut TestAppContext) {
        let cache = self.cache.clone();
        store.update(cx, |store, cx| store.attach_cache(cache, cx));
        cx.run_until_parked();
    }

    pub(crate) fn contents(&self) -> String {
        std::fs::read_to_string(&self.cache.file).unwrap_or_default()
    }

    fn holds(&self, provider: &str) -> bool {
        serde_json::from_str::<serde_json::Value>(&self.contents())
            .is_ok_and(|saved| saved.get(provider).is_some())
    }
}

fn write(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

/// `sign_in_claude` under `organization`, empty for none.
pub(crate) fn sign_in_claude_in(home: &Path, email: &str, organization: &str) {
    write(
        &home.join(".claude.json"),
        &format!(
            r#"{{"oauthAccount":{{"emailAddress":"{email}","organizationUuid":"{organization}"}}}}"#
        ),
    );
}

fn sign_in_claude(home: &Path, email: &str) {
    write(
        &home.join(".claude.json"),
        &format!(
            r#"{{"oauthAccount":{{"emailAddress":"{email}","accountUuid":"{ACCOUNT_UUID}"}}}}"#
        ),
    );
}

fn window(percent: u8, resets_at: Option<DateTime<Utc>>) -> UsageWindow {
    UsageWindow {
        percent,
        resets_at,
        label: None,
        kind: WindowKind::Session,
        short_of_full: false,
    }
}

fn claude_part(outcome: Outcome, home: Option<PathBuf>, cache: &UsageCache) -> Part {
    Part::Claude {
        outcome,
        answer: None,
        sign_in: Some(cache.sign_in(Provider::Claude, home.as_deref())),
        home: Some(home),
    }
}

fn codex_part(outcome: Outcome, cache: &UsageCache) -> Part {
    Part::Codex {
        outcome,
        sign_in: Some(cache.sign_in(Provider::Codex, None)),
        home: Some(None),
    }
}

fn windows(percent: u8) -> Outcome {
    Outcome::Windows(vec![window(percent, None)].into())
}

fn read(store: &Entity<AgentUsageStore>, parts: Vec<Part>, cx: &mut TestAppContext) {
    store.update(cx, |store, cx| {
        store.apply_parts(futures::stream::iter(parts), cx)
    });
    cx.run_until_parked();
}

fn claude_source(store: &Entity<AgentUsageStore>, cx: &mut TestAppContext) -> SourceState {
    store.read_with(cx, |store, _| store.source_at(0).clone())
}

fn reason(source: &SourceState) -> Option<&str> {
    source
        .failure
        .as_ref()
        .map(|failure| failure.message.as_str())
}

fn percents(source: &SourceState) -> Vec<u8> {
    source.windows.iter().map(|window| window.percent).collect()
}

#[test]
fn an_entry_is_restored_only_under_the_home_it_was_read_from() {
    let machine = Machine::new();
    let now = Utc::now();
    let own = machine.cache.sign_in(Provider::Claude, None);
    let work = machine
        .cache
        .sign_in(Provider::Claude, Some(&machine.work_home));
    let entry = machine.entry(Some(&machine.work_home), 40, now);
    assert!(restore(entry.clone(), &work, now).is_some());
    assert!(
        restore(entry, &own, now).is_none(),
        "another account's numbers"
    );
    let entry = machine.entry(None, 40, now);
    assert!(restore(entry.clone(), &own, now).is_some());
    assert!(restore(entry, &work, now).is_none());

    // The same person signed in twice is still two homes.
    let other_home = machine.directory.path().join("elsewhere");
    sign_in_claude(&other_home, WORK_EMAIL);
    let other = machine.cache.sign_in(Provider::Claude, Some(&other_home));
    let entry = machine.entry(Some(&machine.work_home), 40, now);
    assert!(restore(entry, &other, now).is_none());
}

#[test]
fn the_cli_s_own_sign_in_is_restored_only_while_the_same_account_is_signed_in() {
    let machine = Machine::new();
    let now = Utc::now();
    let entry = machine.entry(None, 40, now);

    sign_in_claude(&machine.cache.claude_home, OTHER_EMAIL);
    let other = machine.cache.sign_in(Provider::Claude, None);
    assert!(restore(entry.clone(), &other, now).is_none());

    std::fs::remove_file(machine.cache.claude_home.join(".claude.json")).unwrap();
    let unknown = machine.cache.sign_in(Provider::Claude, None);
    assert!(restore(entry, &unknown, now).is_none());
    assert!(
        Entry::new(unknown, &[window(40, None)], now).is_none(),
        "numbers nobody can be told apart by are not kept"
    );
}

#[test]
fn an_entry_a_day_old_restores_nothing() {
    let machine = Machine::new();
    let now = Utc::now();
    let own = machine.cache.sign_in(Provider::Claude, None);
    let at = |age: chrono::TimeDelta| restore(machine.entry(None, 40, now - age), &own, now);
    let day = chrono::TimeDelta::hours(24);
    assert!(at(day - chrono::TimeDelta::seconds(1)).is_some());
    assert!(at(day).is_none());
    assert!(
        at(chrono::TimeDelta::seconds(-60)).is_none(),
        "read in the future: the clock moved, so the age is unknown"
    );
}

#[test]
fn windows_past_their_reset_are_dropped() {
    let machine = Machine::new();
    let now = Utc::now();
    let own = machine.cache.sign_in(Provider::Claude, None);
    let hour = chrono::TimeDelta::hours(1);
    let entry = |windows: &[UsageWindow]| {
        Entry::new(own.clone(), windows, now - hour).expect("an entry to save")
    };

    let scoped = UsageWindow {
        percent: 3,
        resets_at: None,
        label: Some("Fable".into()),
        kind: WindowKind::Span(std::time::Duration::from_secs(18_000)),
        short_of_full: false,
    };
    let kept = [window(20, Some(now + hour)), scoped.clone()];
    let entry_of_three = entry(&[window(90, Some(now)), kept[0].clone(), scoped]);
    assert_eq!(
        restore(entry_of_three, &own, now).map(|(windows, _)| windows),
        Some(kept.to_vec())
    );
    assert!(restore(entry(&[window(90, Some(now - hour))]), &own, now).is_none());
}

/// The whole way from the files a CLI keeps to the file on disk.
#[cfg(not(target_os = "macos"))]
#[gpui::test]
async fn the_saved_file_names_nobody(cx: &mut TestAppContext) {
    use crate::{
        usage_parts::{Ask, Wanted, read_parts},
        usage_store::FetchTarget,
    };
    use futures::StreamExt as _;

    cx.executor().allow_parking();
    let machine = Machine::new();
    machine.select_work();
    let client = http_client::FakeHttpClient::create(|_| async {
        Ok(http_client::Response::builder()
            .status(200)
            .body(r#"{"limits":[{"kind":"session","percent":41}]}"#.to_string().into())?)
    });
    let wanted = Wanted {
        claude: Ask::Read,
        codex: Ask::Off,
        local_shown: Vec::new(),
        local_due: Vec::new(),
        handed: Vec::new(),
        cursor_keychain: false,
        cache: Some(machine.cache.clone()),
        prompts: Default::default(),
        holds: Default::default(),
        resets: Default::default(),
        watch: Default::default(),
        codex_guard: Default::default(),
    };
    // Codex is switched off in that read, which would delete its entry.
    let mut parts = read_parts(FetchTarget::ThisMachine, wanted, client, cx.executor())
        .filter(|part| futures::future::ready(matches!(part, Part::Claude { .. })))
        .collect::<Vec<_>>()
        .await;
    parts.push(codex_part(windows(12), &machine.cache));

    let store = machine.started(cx);
    read(&store, parts, cx);

    assert_eq!(percents(&claude_source(&store, cx)), vec![41]);
    assert!(machine.holds("claude") && machine.holds("codex"));
    let contents = machine.contents();
    let directory = machine.directory.path().to_string_lossy().into_owned();
    for secret in [
        TOKEN,
        "@",
        USER_NAME,
        ACCOUNT_UUID,
        machine.work_id.as_str(),
        "example.com",
        directory.as_str(),
    ] {
        assert!(!contents.contains(secret), "{secret} is in {contents}");
    }
}

/// The plan is saved with the windows; a figure of money from an earlier run
/// would be taken for today's, so none is.
#[gpui::test]
fn the_plan_is_saved_with_the_numbers_and_money_is_not(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let answer = Outcome::Windows(crate::Reading {
        windows: vec![window(40, None)],
        plan: Some("max_20x".into()),
        balance: Some(crate::Balance::Money(crate::Money {
            minor: 987_654,
            exponent: 2,
            currency: "XTS".into(),
        })),
        ..Default::default()
    });
    let store = machine.started(cx);
    read(&store, vec![claude_part(answer, None, &machine.cache)], cx);
    assert!(claude_source(&store, cx).balance.is_some());

    let saved = machine.contents();
    assert!(saved.contains("max_20x"), "{saved}");
    for money in ["987654", "XTS", "balance", "spend"] {
        assert!(!saved.contains(money), "{money} in {saved}");
    }

    let restored = claude_source(&machine.started(cx), cx);
    assert_eq!(percents(&restored), vec![40]);
    assert_eq!(restored.plan, Some("max_20x".into()));
    assert_eq!(restored.balance, None);
}

#[gpui::test]
fn numbers_saved_without_a_plan_are_restored_without_one(cx: &mut TestAppContext) {
    let machine = Machine::new();
    machine.saved(None, 40, Utc::now());
    assert!(!machine.contents().contains("plan"));

    let source = claude_source(&machine.started(cx), cx);

    assert_eq!(percents(&source), vec![40]);
    assert_eq!(source.plan, None);
}

#[gpui::test]
fn saved_numbers_show_as_stale_until_a_live_answer_replaces_them(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let read_at = Utc::now() - chrono::TimeDelta::hours(1);
    machine.saved(None, 40, read_at);

    let store = machine.started(cx);

    let source = claude_source(&store, cx);
    assert_eq!(percents(&source), vec![40]);
    assert_eq!(reason(&source), Some(FROM_LAST_SESSION));
    assert_eq!(source.fetched_at, Some(read_at));

    read(
        &store,
        vec![claude_part(windows(55), None, &machine.cache)],
        cx,
    );
    let source = claude_source(&store, cx);
    assert_eq!(percents(&source), vec![55]);
    assert_eq!(reason(&source), None);
}

#[gpui::test]
fn saved_numbers_never_replace_what_a_read_has_said(cx: &mut TestAppContext) {
    let machine = Machine::new();
    machine.saved(None, 40, Utc::now());

    let answered = cx.new(|_| AgentUsageStore::test_new());
    answered.update(cx, |store, _| {
        store.apply_part(claude_part(windows(55), None, &machine.cache), Utc::now())
    });
    machine.attach(&answered, cx);
    let source = claude_source(&answered, cx);
    assert_eq!(percents(&source), vec![55]);
    assert_eq!(reason(&source), None);

    let cleared = cx.new(|_| AgentUsageStore::test_new());
    cleared.update(cx, |store, _| {
        store.apply_part(
            claude_part(
                Outcome::Clear(crate::Failure::from("signed out")),
                None,
                &machine.cache,
            ),
            Utc::now(),
        )
    });
    machine.attach(&cleared, cx);
    let source = claude_source(&cleared, cx);
    assert!(source.windows.is_empty());
    assert_eq!(reason(&source), Some("signed out"));
}

#[gpui::test]
fn a_read_that_failed_first_still_shows_the_saved_numbers_of_that_account(cx: &mut TestAppContext) {
    let machine = Machine::new();
    machine.saved(None, 40, Utc::now());
    let failed = |home| {
        claude_part(
            Outcome::Keep(crate::Failure::from("blink")),
            home,
            &machine.cache,
        )
    };

    let store = cx.new(|_| AgentUsageStore::test_new());
    store.update(cx, |store, _| store.apply_part(failed(None), Utc::now()));
    machine.attach(&store, cx);
    let source = claude_source(&store, cx);
    assert_eq!(percents(&source), vec![40]);
    assert_eq!(reason(&source), Some("blink"), "the newer thing to say");

    let other = cx.new(|_| AgentUsageStore::test_new());
    other.update(cx, |store, _| {
        store.apply_part(failed(Some(machine.work_home.clone())), Utc::now())
    });
    machine.attach(&other, cx);
    assert!(claude_source(&other, cx).windows.is_empty());
}

/// How long numbers outlive a failure does not turn on whether the saved file
/// or the failed read came first.
#[gpui::test]
fn old_saved_numbers_do_not_come_back_beside_a_failure(cx: &mut TestAppContext) {
    let machine = Machine::new();
    machine.saved(None, 40, Utc::now() - chrono::Duration::hours(5));
    let failed = || {
        claude_part(
            Outcome::Keep(crate::Failure::from("blink")),
            None,
            &machine.cache,
        )
    };

    let failed_first = cx.new(|_| AgentUsageStore::test_new());
    failed_first.update(cx, |store, _| store.apply_part(failed(), Utc::now()));
    machine.attach(&failed_first, cx);

    let restored_first = machine.started(cx);
    assert_eq!(percents(&claude_source(&restored_first, cx)), vec![40]);
    read(&restored_first, vec![failed()], cx);

    for store in [failed_first, restored_first] {
        let source = claude_source(&store, cx);
        assert_eq!(percents(&source), Vec::<u8>::new());
        assert_eq!(reason(&source), Some("blink"));
    }
}

/// The first failed read of the restored account must not look like a change
/// of account, which would drop the numbers.
#[gpui::test]
fn restored_numbers_of_an_account_survive_its_failed_read(cx: &mut TestAppContext) {
    let machine = Machine::new();
    machine.select_work();
    machine.saved(Some(&machine.work_home), 40, Utc::now());
    let store = machine.started(cx);

    let failed = |home| {
        claude_part(
            Outcome::Keep(crate::Failure::from("blink")),
            home,
            &machine.cache,
        )
    };
    read(&store, vec![failed(Some(machine.work_home.clone()))], cx);
    assert_eq!(percents(&claude_source(&store, cx)), vec![40]);

    read(&store, vec![failed(None)], cx);
    assert!(claude_source(&store, cx).windows.is_empty());
}

#[gpui::test]
fn numbers_saved_for_another_account_are_not_shown(cx: &mut TestAppContext) {
    let machine = Machine::new();
    machine.saved(Some(&machine.work_home), 40, Utc::now());

    let store = machine.started(cx);

    let source = claude_source(&store, cx);
    assert!(source.windows.is_empty() && source.failure.is_none());
}

#[gpui::test]
fn a_cleared_answer_deletes_that_provider_s_entry(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let store = machine.started(cx);
    let cache = &machine.cache;
    read(
        &store,
        vec![
            claude_part(windows(40), None, cache),
            codex_part(windows(12), cache),
        ],
        cx,
    );
    assert!(machine.holds("claude") && machine.holds("codex"));

    let failed = claude_part(Outcome::Keep(crate::Failure::from("blink")), None, cache);
    read(&store, vec![failed], cx);
    assert!(machine.holds("claude"), "a failed read says nothing");

    let overridden = Outcome::from_claude(Err(claude::Unavailable::RuntimeOverride), None);
    read(&store, vec![claude_part(overridden, None, cache)], cx);
    assert!(!machine.holds("claude"), "{}", machine.contents());
    assert!(machine.holds("codex"));
}

#[gpui::test]
fn a_store_of_another_machine_neither_restores_nor_saves(cx: &mut TestAppContext) {
    let machine = Machine::new();
    machine.saved(None, 40, Utc::now());
    let before = machine.contents();
    let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));

    machine.attach(&store, cx);
    assert!(claude_source(&store, cx).windows.is_empty());

    read(
        &store,
        vec![claude_part(windows(77), None, &machine.cache)],
        cx,
    );
    assert_eq!(machine.contents(), before);
}

#[gpui::test]
fn a_damaged_file_restores_nothing_and_is_replaced(cx: &mut TestAppContext) {
    let machine = Machine::new();
    for damaged in ["{\"claude\": {\"home\"", "[1, 2]", ""] {
        write(&machine.cache.file, damaged);
        let store = machine.started(cx);
        let source = claude_source(&store, cx);
        assert!(source.windows.is_empty() && source.failure.is_none());

        read(
            &store,
            vec![claude_part(windows(40), None, &machine.cache)],
            cx,
        );
        assert!(machine.holds("claude"), "{damaged:?} was not replaced");
    }
}

#[gpui::test]
fn a_file_that_cannot_be_read_or_written_is_passed_over(cx: &mut TestAppContext) {
    let machine = Machine::new();
    std::fs::create_dir_all(&machine.cache.file).unwrap();

    let store = machine.started(cx);
    read(
        &store,
        vec![claude_part(windows(40), None, &machine.cache)],
        cx,
    );

    assert_eq!(percents(&claude_source(&store, cx)), vec![40]);
}

#[cfg(unix)]
#[test]
fn the_file_is_readable_by_its_owner_only() {
    use std::os::unix::fs::PermissionsExt as _;

    let machine = Machine::new();
    machine.saved(None, 40, Utc::now());

    let mode = std::fs::metadata(&machine.cache.file)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[gpui::test]
fn another_account_stops_a_restore_under_way(cx: &mut TestAppContext) {
    use gpui::UpdateGlobal as _;
    cx.update(|cx| {
        let settings_store = settings::SettingsStore::test(cx);
        cx.set_global(settings_store);
        // With nothing shown, choosing an account reads nothing of this
        // machine's.
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                for item in crate::status_bar_items::TOGGLEABLE_ITEMS {
                    (item.write)(content.status_bar.get_or_insert_default(), false);
                }
            });
        });
    });
    let machine = Machine::new();
    machine.saved(None, 40, Utc::now());
    let store = cx.new(|_| AgentUsageStore::test_new());

    store.update(cx, |store, cx| {
        store.attach_cache(machine.cache, cx);
        store.read_new_account(Provider::Claude, cx);
    });
    cx.run_until_parked();

    assert!(claude_source(&store, cx).windows.is_empty());
}

#[test]
fn digests_are_keyed_by_a_value_of_this_install() {
    let (first, second) = (Machine::new(), Machine::new());
    let own = |machine: &Machine| machine.cache.sign_in(Provider::Claude, None);
    assert_ne!(
        own(&first),
        own(&second),
        "one person hashes alike everywhere, so an address can be guessed and confirmed"
    );
    assert_eq!(own(&first), own(&first), "one install tells its own apart");
}

#[cfg(unix)]
#[test]
fn the_key_is_readable_by_its_owner_only() {
    use std::os::unix::fs::PermissionsExt as _;

    let machine = Machine::new();
    machine.saved(None, 40, Utc::now());

    let mode = std::fs::metadata(machine.cache.file.with_extension("key"))
        .expect("a key kept beside the numbers, not in them")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[gpui::test]
fn without_the_key_nothing_is_kept_or_restored(cx: &mut TestAppContext) {
    let machine = Machine::new();
    machine.saved(None, 40, Utc::now());
    let key = machine.cache.file.with_extension("key");
    if key.exists() {
        std::fs::remove_file(&key).unwrap();
    }
    std::fs::create_dir_all(&key).unwrap();

    let store = machine.started(cx);
    assert!(claude_source(&store, cx).windows.is_empty());

    std::fs::remove_file(&machine.cache.file).unwrap();
    read(
        &store,
        vec![claude_part(windows(55), None, &machine.cache)],
        cx,
    );
    assert_eq!(percents(&claude_source(&store, cx)), vec![55]);
    assert_eq!(machine.contents(), "");
}

#[test]
fn a_broken_key_is_made_again() {
    for broken in ["", "\"0123456789abcdef", "not a key", "\"short\""] {
        let machine = Machine::new();
        let key = machine.cache.file.with_extension("key");
        write(&key, broken);

        let sign_in = machine.cache.sign_in(Provider::Claude, None);

        assert!(sign_in.names_who(), "{broken:?}");
        let made: String =
            serde_json::from_slice(&std::fs::read(&key).unwrap()).unwrap_or_default();
        assert_eq!(made.len(), 64, "{broken:?}");
        assert_eq!(machine.cache.sign_in(Provider::Claude, None), sign_in);
    }
}

/// A `/login` can finish while the read that began before it is under way.
#[gpui::test]
async fn a_sign_in_that_changes_during_a_read_is_given_to_neither(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let executor = cx.background_executor.clone();
    let watch = crate::credential_fingerprint::CredentialWatch::default();
    let through = |read| {
        signed_in_through(
            &watch,
            Some(&machine.cache),
            Provider::Claude,
            None,
            &machine.cache.claude_home,
            &executor,
            read,
        )
    };
    let ((), steady) = through(futures::future::ready(()).boxed_local())
        .await
        .expect("a home that answers");
    assert!(steady.is_some(), "the control");

    let home = machine.cache.claude_home.clone();
    let login = async move { sign_in_claude(&home, OTHER_EMAIL) }.boxed_local();
    let ((), changed) = through(login).await.expect("a home that answers");

    assert_eq!(changed, None);
}

#[gpui::test]
async fn the_poll_leaves_a_refused_keychain_alone_while_the_file_serves(cx: &mut TestAppContext) {
    use crate::{
        usage_keychain::KeychainPrompts,
        usage_parts::{Ask, Wanted, read_parts},
        usage_store::FetchTarget,
    };
    use futures::StreamExt as _;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    cx.executor().allow_parking();
    let machine = Machine::new();
    machine.select_work();
    // As when the person says no to the prompt.
    let (prompts, asked) = KeychainPrompts::stand_in(Some(128));
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    let client = http_client::FakeHttpClient::create(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        async {
            Ok(http_client::Response::builder().status(200).body(
                r#"{"limits":[{"kind":"session","percent":42,"resets_at":null}]}"#
                    .to_string()
                    .into(),
            )?)
        }
    });
    let poll = |cx: &mut TestAppContext| {
        let wanted = Wanted {
            claude: Ask::Read,
            codex: Ask::Off,
            local_shown: Vec::new(),
            local_due: Vec::new(),
            handed: Vec::new(),
            cursor_keychain: false,
            cache: Some(machine.cache.clone()),
            prompts: prompts.clone(),
            holds: Default::default(),
            resets: Default::default(),
            watch: Default::default(),
            codex_guard: Default::default(),
        };
        read_parts(
            FetchTarget::ThisMachine,
            wanted,
            client.clone(),
            cx.executor(),
        )
        .filter_map(|part| {
            futures::future::ready(match part {
                Part::Claude { outcome, .. } => Some(outcome),
                _ => None,
            })
        })
        .collect::<Vec<_>>()
    };
    let from_the_file = |outcomes: Vec<Outcome>| {
        matches!(
            outcomes.as_slice(),
            [Outcome::Windows(reading)] if reading.windows.len() == 1 && reading.windows[0].percent == 42
        )
    };

    assert!(from_the_file(poll(cx).await));
    assert!(from_the_file(poll(cx).await));
    assert_eq!(
        asked.lock().unwrap().len(),
        1,
        "the prompt was raised again"
    );

    prompts.clear();
    assert!(from_the_file(poll(cx).await));
    assert_eq!(asked.lock().unwrap().len(), 2, "a person asked");

    std::fs::remove_file(machine.work_home.join(".credentials.json")).unwrap();
    assert_eq!(
        poll(cx).await,
        [Outcome::Keep(crate::Failure::new(
            crate::FailureKind::KeychainUnavailable,
            "sign-in not read; refresh to retry"
        ))]
    );
    assert_eq!(asked.lock().unwrap().len(), 2);
    assert_eq!(requests.load(Ordering::SeqCst), 3);
}

/// Two Zode processes share the file, and each rewrites all of it.
#[test]
fn a_write_waits_for_another_process_s() {
    use std::{sync::mpsc, time::Duration};

    let machine = Machine::new();
    let entry = machine.entry(None, 40, Utc::now());
    let held = agent_toolkit::store::lock(&machine.cache.file.with_extension("lock")).unwrap();
    let (done, finished) = mpsc::channel();
    let cache = machine.cache.clone();
    let writer =
        std::thread::spawn(move || done.send(cache.record(Provider::Claude, Some(entry)).is_ok()));

    assert!(
        finished.recv_timeout(Duration::from_millis(500)).is_err(),
        "written while another process held the file"
    );
    drop(held);
    assert_eq!(finished.recv_timeout(Duration::from_secs(30)), Ok(true));
    writer.join().unwrap().unwrap();
    assert!(machine.holds("claude"));
}

/// Tests build the store for this machine, and must not read the user's files.
#[gpui::test]
fn a_test_build_saves_nothing(cx: &mut TestAppContext) {
    let store = cx.update(AgentUsageStore::global);
    assert!(store.read_with(cx, |store, _| !store.saves_numbers()));
}
