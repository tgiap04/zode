use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

/// The CLI's own OpenCode store and those of two accounts.
struct Homes {
    _directory: tempfile::TempDir,
    own: PathBuf,
    work: AccountStore,
    home: AccountStore,
    /// Whether the user has removed the second.
    removed: Arc<AtomicBool>,
    provider: WithAccounts,
}

fn store_with(directory: &Path, sessions: &[(&str, &str, i64)]) {
    std::fs::create_dir_all(directory).unwrap();
    let connection = rusqlite::Connection::open(directory.join("opencode.db")).unwrap();
    connection
        .execute_batch(
            "create table session (id text primary key, parent_id text, directory text,
                title text, model text, time_updated integer, time_archived integer);
             create table message (id text primary key, session_id text,
                time_created integer, data text);
             create table part (id text primary key, message_id text, session_id text,
                time_created integer, data text);",
        )
        .unwrap();
    for (id, said, updated) in sessions {
        connection
            .execute(
                "insert into session values (?1, null, '/repo', ?1, null, ?2, null)",
                rusqlite::params![id, updated],
            )
            .unwrap();
        connection
            .execute(
                "insert into message values (?1, ?1, 1, '{\"role\":\"user\"}')",
                [id],
            )
            .unwrap();
        connection
            .execute(
                "insert into part values (?1, ?1, ?1, 1, ?2)",
                rusqlite::params![id, format!(r#"{{"type":"text","text":"{said}"}}"#)],
            )
            .unwrap();
    }
}

fn homes() -> Homes {
    let directory = tempfile::tempdir().unwrap();
    let account = |label: &str| {
        let home = directory.path().join(label);
        AccountStore {
            agent: AgentKind::OpenCode,
            label: label.to_string(),
            store: home.join("data").join("opencode"),
            home,
        }
    };
    let own = directory.path().join("own");
    let (work, home) = (account("Work"), account("Home"));
    store_with(&own, &[("ses_own", "kept by me", 2)]);
    store_with(&work.store, &[("ses_work", "about the invoice", 3)]);
    store_with(&home.store, &[("ses_home", "about the garden", 1)]);

    let removed = Arc::new(AtomicBool::new(false));
    let accounts = Arc::new(AccountStores::default());
    let source: Source = Box::new({
        let (work, home, removed) = (work.clone(), home.clone(), removed.clone());
        move || {
            let mut accounts = vec![work.clone()];
            if !removed.load(Ordering::Relaxed) {
                accounts.push(home.clone());
            }
            Ok(accounts)
        }
    });
    assert!(accounts.source.set(source).is_ok());
    let provider = WithAccounts {
        own: Arc::new(OpenCodeProvider::new(own.clone())),
        own_store: own.clone(),
        accounts,
    };
    Homes {
        _directory: directory,
        own,
        work,
        home,
        removed,
        provider,
    }
}

fn ids(provider: &WithAccounts) -> Vec<String> {
    let listed = provider.list().unwrap();
    listed
        .iter()
        .map(|session| session.id.to_string())
        .collect()
}

#[test]
fn every_account_s_sessions_are_one_history() {
    let homes = homes();
    assert_eq!(ids(&homes.provider), ["ses_work", "ses_own", "ses_home"]);

    let holder = |id| homes.provider.accounts.holder(AgentKind::OpenCode, id);
    assert_eq!(holder("ses_own"), Some(SessionHolder::Own));
    assert_eq!(
        holder("ses_work"),
        Some(SessionHolder::Account(homes.work.clone()))
    );
    assert_eq!(
        holder("ses_home"),
        Some(SessionHolder::Account(homes.home.clone()))
    );
    assert_eq!(holder("ses_nobody"), None);
}

/// Each from a provider that listed nothing first, as a tab's is.
#[test]
fn a_session_is_read_from_the_account_that_holds_it() {
    let homes = homes();
    let session = homes.provider.find("ses_home").unwrap().expect("listed");
    assert_eq!(session.preview, "about the garden");
    assert_eq!(homes.provider.find("ses_nobody").unwrap(), None);

    let homes = self::homes();
    let said = homes.provider.recent(&session).unwrap();
    assert_eq!(said.len(), 1);
    assert_eq!(said[0].text, "about the garden");
    assert_eq!(homes.provider.counts(&session).unwrap().messages, Some(1));
    let finds = |query| {
        let search = TranscriptSearch::new(query).unwrap();
        homes
            .provider
            .search_transcript(&session, &search)
            .unwrap()
            .is_some()
    };
    assert!(finds("garden"));
    assert!(!finds("invoice"));
}

#[test]
fn a_damaged_home_hides_no_other_and_is_named() {
    let homes = homes();
    std::fs::write(homes.work.store.join("opencode.db"), "not a database").unwrap();
    assert_eq!(ids(&homes.provider), ["ses_own", "ses_home"]);
    assert!(homes.provider.find("ses_home").unwrap().is_some());
    let Availability::Unavailable(reason) = homes.provider.availability() else {
        panic!("a store that cannot be read is not mentioned");
    };
    assert!(reason.contains("Work"), "{reason}");

    std::fs::write(homes.own.join("opencode.db"), "not a database").unwrap();
    assert_eq!(ids(&homes.provider), ["ses_home"]);
    std::fs::remove_dir_all(&homes.work.store).unwrap();
    assert!(
        !homes.provider.availability().is_ready(),
        "the CLI's own store is damaged too"
    );
}

/// What a store says of itself before it is read is not all that can be wrong.
#[test]
fn sessions_that_could_not_be_listed_are_told_of() {
    let homes = homes();
    let set = |store: &Path, updated: &str| {
        rusqlite::Connection::open(store.join("opencode.db"))
            .unwrap()
            .execute("update session set time_updated = ?1", [updated])
            .unwrap();
    };
    for (store, name) in [(&homes.work.store, "Work"), (&homes.own, "ses_own")] {
        assert_eq!(homes.provider.availability(), Availability::Ready, "{name}");
        set(store, "soon");
        assert_eq!(ids(&homes.provider).len(), 2, "the others are listed");
        assert!(!homes.provider.availability().is_ready(), "{name}");
        // Whoever shows the list need not be who read it.
        let asked = OpenCodeProvider::new(store.clone()).availability();
        assert!(!asked.is_ready(), "{name}");
        set(store, "3");
        assert_eq!(ids(&homes.provider).len(), 3);
    }
    assert_eq!(homes.provider.availability(), Availability::Ready);
}

#[test]
fn an_account_that_was_never_used_is_no_damage() {
    let homes = homes();
    std::fs::remove_dir_all(&homes.work.store).unwrap();
    assert_eq!(ids(&homes.provider), ["ses_own", "ses_home"]);
    assert_eq!(homes.provider.availability(), Availability::Ready);

    std::fs::remove_dir_all(&homes.own).unwrap();
    assert_eq!(
        homes.provider.availability(),
        Availability::Ready,
        "the CLI's own store was never used, and an account's was"
    );
}

#[test]
fn a_removed_account_s_sessions_are_in_no_store() {
    let homes = homes();
    assert_eq!(ids(&homes.provider).len(), 3);
    homes.removed.store(true, Ordering::Relaxed);
    assert_eq!(homes.provider.find("ses_home").unwrap(), None);
    assert_eq!(
        homes
            .provider
            .accounts
            .holder(AgentKind::OpenCode, "ses_home"),
        None
    );
    assert_eq!(ids(&homes.provider), ["ses_work", "ses_own"]);
}

/// A list of accounts that cannot be read is not a list of none: a resume
/// would be told the session is gone.
#[test]
fn accounts_that_cannot_be_read_again_are_kept() {
    let homes = homes();
    let fails = Arc::new(AtomicBool::new(false));
    let accounts = Arc::new(AccountStores::default());
    let source: Source = Box::new({
        let (work, fails) = (homes.work.clone(), fails.clone());
        move || {
            anyhow::ensure!(!fails.load(Ordering::Relaxed), "unreadable");
            Ok(vec![work.clone()])
        }
    });
    assert!(accounts.source.set(source).is_ok());
    let provider = WithAccounts {
        own: Arc::new(OpenCodeProvider::new(homes.own.clone())),
        own_store: homes.own,
        accounts,
    };
    assert_eq!(ids(&provider), ["ses_work", "ses_own"]);
    fails.store(true, Ordering::Relaxed);
    assert_eq!(ids(&provider), ["ses_work", "ses_own"]);
}

#[test]
fn a_delete_in_an_account_asks_no_server_but_its_own() {
    let homes = homes();
    let v2 = rusqlite::Connection::open(homes.work.store.join("opencode.db")).unwrap();
    v2.execute_batch(
        "create table session_v2 (id text primary key, title text, directory text,
            model text, time_updated integer, time_archived integer, parent_id text);
         create table session_message (id text primary key, session_id text, type text,
            seq integer, data text);
         create table session_part (message_id text, ordinal integer, type text, data text);
         insert into session_v2 values ('ses_two', 'Two', '/repo', null, 5, null, null);",
    )
    .unwrap();
    let arguments = |id: &str| {
        let session = homes.provider.find(id).unwrap().expect("held");
        match homes.provider.deletion(&session) {
            Deletion::Command(command) => command.args,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(
        arguments("ses_two"),
        ["session", "delete", "ses_two", "--standalone"]
    );
    // An older CLI knows no such flag, and the user's own store is not ours to
    // treat otherwise than before.
    assert_eq!(arguments("ses_home"), ["session", "delete", "ses_home"]);
    assert_eq!(arguments("ses_own"), ["session", "delete", "ses_own"]);
}

/// One CLI runs them all, so a store of the newer shape says that it no longer
/// takes `--fork`, whichever account the session is of.
#[test]
fn one_newer_store_ends_forking_in_every_account() {
    let homes = homes();
    let session = homes.provider.find("ses_home").unwrap().unwrap();
    assert!(homes.provider.resume_command(&session, Fork::New).is_some());

    let homes = self::homes();
    rusqlite::Connection::open(homes.work.store.join("opencode.db"))
        .unwrap()
        .execute_batch("create table session_v2 (id text primary key)")
        .unwrap();
    homes.provider.find("ses_home").unwrap();
    assert!(homes.provider.resume_command(&session, Fork::New).is_none());
    assert!(
        homes
            .provider
            .resume_command(&session, Fork::Continue)
            .is_some()
    );
}

#[test]
fn without_accounts_nothing_is_told_apart() {
    let homes = homes();
    let provider = WithAccounts {
        own: Arc::new(OpenCodeProvider::new(homes.own.clone())),
        own_store: homes.own,
        accounts: Arc::default(),
    };
    assert_eq!(ids(&provider), ["ses_own"]);
    assert!(provider.find("ses_own").unwrap().is_some());
    assert_eq!(
        provider.accounts.holder(AgentKind::OpenCode, "ses_own"),
        Some(SessionHolder::Own)
    );
    assert!(provider.accounts.of(AgentKind::OpenCode).is_empty());
}
