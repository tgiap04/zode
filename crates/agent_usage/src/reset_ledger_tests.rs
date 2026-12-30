use super::*;
use crate::{
    claude_resets::tests::{raw_grant, resets},
    usage_cache::UsageCache,
};

struct Fixture {
    _directory: tempfile::TempDir,
    cache: UsageCache,
    ledger: Ledger,
}

fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let cache = UsageCache::under(directory.path());
    let ledger = Ledger::beside(&cache.file);
    Fixture {
        _directory: directory,
        cache,
        ledger,
    }
}

/// A yes to a weekly reset with `grant`.
fn wanted(grant: &str) -> Wanted<'_> {
    Wanted {
        grant: Some(grant),
        kind: Some(Kind::Weekly),
        ..Wanted::default()
    }
}

impl Fixture {
    /// The sign-in of a made-up person in the CLI's own Claude home.
    fn person(&self, name: &str) -> SignIn {
        std::fs::create_dir_all(&self.cache.claude_home).unwrap();
        std::fs::write(
            self.cache
                .claude_home
                .with_file_name("claude")
                .join(".claude.json"),
            format!(r#"{{"oauthAccount":{{"emailAddress":"{name}@made-up.example"}}}}"#),
        )
        .unwrap();
        self.cache.sign_in(Provider::Claude, None)
    }

    fn held(&self) -> Held {
        self.ledger.hold().unwrap().expect("nobody else has it")
    }

    fn ask(&self, who: &SignIn, offered_at: DateTime<Utc>) -> Attempt {
        match self
            .held()
            .begin(Provider::Claude, who, wanted("grant"), offered_at)
        {
            Ok(Begun::Ask(attempt)) => attempt,
            Ok(_) => panic!("it may be asked for"),
            Err(error) => panic!("{error:#}"),
        }
    }
}

/// The process is killed between the note and the reply: nothing closes the
/// attempt, and the next run finds it.
#[test]
fn a_reset_not_heard_of_is_asked_for_again_with_its_own_key() {
    let fixture = fixture();
    let who = fixture.person("a");
    let first = fixture.ask(&who, Utc::now());
    assert!(!first.resumed);

    let again = fixture.ask(&who, Utc::now());
    assert!(again.resumed);
    assert_eq!((&again.key, &again.grant), (&first.key, &first.grant));

    let other = fixture.ask(&fixture.person("b"), Utc::now());
    assert_ne!(other.key, first.key, "another person's is another reset");
    assert!(!other.resumed);
}

#[test]
fn a_new_reset_waits_for_numbers_read_after_the_last_one() {
    let fixture = fixture();
    let who = fixture.person("a");
    let now = Utc::now();
    let first = fixture.ask(&who, now);
    fixture.held().close(&first, Some(now)).unwrap();

    let held = fixture.held();
    let begin = |offered_at| {
        held.begin(Provider::Claude, &who, wanted("grant"), offered_at)
            .unwrap()
    };
    assert!(matches!(
        begin(now - TimeDelta::minutes(5)),
        Begun::OfferIsOld
    ));
    assert!(matches!(
        begin(now + TimeDelta::seconds(59)),
        Begun::OfferIsOld
    ));
    assert!(matches!(
        begin(now + TimeDelta::seconds(60)),
        Begun::Ask(attempt) if !attempt.resumed && attempt.key != first.key
    ));
}

#[test]
fn an_attempt_that_spent_nothing_leaves_no_trace() {
    let fixture = fixture();
    let who = fixture.person("a");
    let first = fixture.ask(&who, Utc::now());
    fixture.held().close(&first, None).unwrap();
    let next = fixture.ask(&who, Utc::now());
    assert!(!next.resumed);
    assert_ne!(next.key, first.key);
}

#[test]
fn a_ledger_that_cannot_be_read_lets_no_reset_through_and_is_left_as_it_is() {
    let fixture = fixture();
    let who = fixture.person("a");
    std::fs::create_dir_all(fixture.ledger.file().parent().unwrap()).unwrap();
    for broken in ["not json", "{}", r#"{"version":2,"attempts":[],"used":[]}"#] {
        std::fs::write(fixture.ledger.file(), broken).unwrap();
        let begun = fixture
            .held()
            .begin(Provider::Claude, &who, wanted("grant"), Utc::now());
        assert!(begun.is_err(), "{broken}");
        assert_eq!(
            std::fs::read_to_string(fixture.ledger.file()).unwrap(),
            broken
        );
    }
}

#[test]
fn nobody_known_is_nobody_to_ask_for() {
    let fixture = fixture();
    let nobody = fixture.cache.sign_in(Provider::Claude, None);
    let begun = fixture
        .held()
        .begin(Provider::Claude, &nobody, Wanted::default(), Utc::now());
    assert!(begun.is_err());
}

#[test]
fn one_at_a_time_has_the_ledger_and_it_holds_no_name() {
    let fixture = fixture();
    let who = fixture.person("a");
    let held = fixture.held();
    assert!(fixture.ledger.hold().unwrap().is_none());
    drop(held);
    fixture.ask(&who, Utc::now());
    let written = std::fs::read_to_string(fixture.ledger.file()).unwrap_or_default();
    assert!(written.contains("grant"), "{written}");
    assert!(!written.contains("made-up"), "{written}");
}

/// Two kinds were offered, and the one asked for was not heard of: choosing the
/// other sends neither.
#[test]
fn choosing_another_grant_sends_neither_while_the_first_may_be_used_yet() {
    let fixture = fixture();
    let who = fixture.person("a");
    let first = fixture.ask(&who, Utc::now());
    let held = fixture.held();
    let begin = |spent: &str, offered_at| {
        let full = Wanted {
            kind: Some(Kind::Full),
            standing: resets(
                &[raw_grant("another", &[], serde_json::json!({}))],
                serde_json::json!({"exhausted": [spent]}),
            )
            .standing_for(&[], Utc::now()),
            ..wanted("another")
        };
        held.begin(Provider::Claude, &who, full, offered_at)
            .unwrap()
    };
    let later = Utc::now() + TimeDelta::minutes(2);

    assert!(matches!(
        begin("seven_day", later),
        Begun::AnotherIsOpen(open)
            if open.id == "grant" && open.kind == Some(Kind::Weekly)
    ));
    // Its limit is gone by numbers that may be from before it was asked for.
    assert!(matches!(begin("five_hour", Utc::now()), Begun::OfferIsOld));
    assert!(matches!(
        begin("five_hour", later),
        Begun::Ask(attempt)
            if !attempt.resumed
                && attempt.key != first.key
                && attempt.grant.as_deref() == Some("another")
    ));
}

/// A clock set back leaves the last reset ahead of it: it is no wait.
#[test]
fn a_reset_noted_ahead_of_the_clock_blocks_nothing() {
    let fixture = fixture();
    let who = fixture.person("a");
    let first = fixture.ask(&who, Utc::now());
    let ahead = Utc::now() + TimeDelta::days(1);
    fixture.held().close(&first, Some(ahead)).unwrap();
    let next = fixture.ask(&who, Utc::now());
    assert!(!next.resumed);
}

#[test]
fn a_note_that_cannot_be_read_is_named_without_the_folders_above_it() {
    let fixture = fixture();
    let who = fixture.person("a");
    std::fs::create_dir_all(fixture.ledger.file().parent().unwrap()).unwrap();
    std::fs::write(fixture.ledger.file(), "not json").unwrap();
    let error = fixture
        .held()
        .begin(Provider::Claude, &who, Wanted::default(), Utc::now())
        .err()
        .expect("an error");
    let said = format!("{error:#}");
    assert!(said.contains("agent_usage_resets.json"), "{said}");
    let folder = fixture.ledger.file().parent().unwrap().to_string_lossy();
    assert!(!said.contains(folder.as_ref()), "{said}");
}

/// An attempt written by a Zode that did not note how its limit was shown.
#[test]
fn an_attempt_that_does_not_say_how_its_limit_showed_is_read() {
    let old =
        r#"{"provider":"claude","who":"x","key":"k","grant":"g","at":"2026-12-25T00:00:00Z"}"#;
    let attempt: Attempt = serde_json::from_str(old).unwrap();
    assert!(!attempt.shown_full);
}

impl Fixture {
    /// As if the attempt with `key` was last asked for `age` ago.
    fn age(&self, key: &str, age: TimeDelta) {
        let mut contents = load(self.ledger.file()).unwrap();
        for attempt in &mut contents.attempts {
            if attempt.key == key {
                attempt.at = Utc::now() - age;
            }
        }
        store::save(self.ledger.file(), &contents).unwrap();
    }

    /// The key that tells accounts apart is gone, and is made anew when next
    /// wanted.
    fn lose_the_key(&self) {
        std::fs::remove_file(self.cache.file.with_extension("key")).unwrap();
    }
}

/// A day of slack over the weekly limit, the longest a reset lifts.
const LAST_HELD_TO: TimeDelta = TimeDelta::days(8);

/// Under a new key the person goes by another name, so nothing will ever close
/// the old attempt.
#[test]
fn an_attempt_older_than_any_limit_stops_blocking_under_a_new_key() {
    let fixture = fixture();
    let first = fixture.ask(&fixture.person("a"), Utc::now());
    let second = fixture.ask(&fixture.person("b"), Utc::now());
    fixture.lose_the_key();
    let who = fixture.person("a");
    let refused = || {
        let begun = fixture
            .held()
            .begin(Provider::Claude, &who, wanted("grant"), Utc::now());
        let said = begun.err().expect("it may have been used").to_string();
        assert!(said.contains("agent_usage_resets.json"), "{said}");
    };

    fixture.age(&first.key, LAST_HELD_TO - TimeDelta::minutes(1));
    fixture.age(&second.key, LAST_HELD_TO - TimeDelta::minutes(1));
    refused();
    fixture.age(&first.key, LAST_HELD_TO + TimeDelta::minutes(1));
    refused();
    // A clock set back leaves one ahead of it, which may be of any age.
    fixture.age(&second.key, -TimeDelta::days(30));
    refused();

    fixture.age(&second.key, LAST_HELD_TO + TimeDelta::minutes(1));
    let next = fixture.ask(&who, Utc::now());
    assert!(!next.resumed);
    assert_ne!(next.key, first.key);
    let written = std::fs::read_to_string(fixture.ledger.file()).unwrap_or_default();
    assert!(!written.contains(&first.key) && !written.contains(&second.key));
    let again = fixture.ask(&who, Utc::now());
    assert_eq!((again.resumed, &again.key), (true, &next.key));
}

/// Under the same key: a younger attempt is held to as before.
#[test]
fn an_attempt_is_held_to_for_as_long_as_its_limit_could_stand() {
    let fixture = fixture();
    let who = fixture.person("a");
    let first = fixture.ask(&who, Utc::now());
    let begin_another = || {
        let another = Wanted {
            kind: Some(Kind::Full),
            standing: resets(
                &[raw_grant("another", &[], serde_json::json!({}))],
                serde_json::json!({"exhausted": ["seven_day"]}),
            )
            .standing_for(&[], Utc::now()),
            ..wanted("another")
        };
        fixture
            .held()
            .begin(Provider::Claude, &who, another, Utc::now())
            .unwrap()
    };

    fixture.age(&first.key, LAST_HELD_TO - TimeDelta::minutes(1));
    assert!(matches!(begin_another(), Begun::AnotherIsOpen(open) if open.id == "grant"));
    let again = fixture.ask(&who, Utc::now());
    assert_eq!((again.resumed, &again.key), (true, &first.key));

    fixture.age(&first.key, LAST_HELD_TO + TimeDelta::minutes(1));
    assert!(matches!(
        begin_another(),
        Begun::Ask(attempt)
            if !attempt.resumed
                && attempt.key != first.key
                && attempt.grant.as_deref() == Some("another")
    ));
}
