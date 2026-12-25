use std::{
    path::PathBuf,
    sync::{Mutex, PoisonError},
};

use chrono::{DateTime, TimeDelta};
use futures::AsyncReadExt as _;
use gpui::TestAppContext;
use http_client::{AsyncBody, FakeHttpClient, Response};
use serde_json::{Value, json};

use super::*;
use crate::{
    claude_resets::{
        Kind, Offer,
        tests::{raw_grant, resets},
    },
    claude_version::tests::installed,
    codex_auth::tests::{ACCOUNT, signed_in, token},
    usage_reset_prompt::{Kinds, said_yes},
};

/// What reached a provider: where, with what, and the ledger as it then was.
#[derive(Clone, Debug)]
pub(crate) struct Sent {
    pub(crate) url: String,
    pub(crate) body: Value,
    pub(crate) ledger: String,
}

impl Sent {
    pub(crate) fn key(&self) -> &str {
        ["request_id", "redeem_request_id"]
            .iter()
            .find_map(|name| self.body[*name].as_str())
            .expect("a key")
    }
}

/// `None` where no reply comes.
type Reply = Option<(u16, &'static str)>;

/// Temp homes, each signed in as someone made up, and a server that keeps what
/// it is sent.
pub(crate) struct Fixture {
    _directory: tempfile::TempDir,
    pub(crate) job: ResetJob,
    pub(crate) sent: Arc<Mutex<Vec<Sent>>>,
    reply: Arc<Mutex<Reply>>,
}

pub(crate) fn fixture(cx: &TestAppContext) -> Fixture {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().expect("a temp dir");
    let cache = UsageCache::under(directory.path());
    let sent = Arc::new(Mutex::new(Vec::new()));
    let reply: Arc<Mutex<Reply>> = Arc::new(Mutex::new(None));
    let ledger = Ledger::beside(&cache.file).file().to_path_buf();
    let http_client = FakeHttpClient::create({
        let (sent, reply) = (sent.clone(), reply.clone());
        move |mut request| {
            let (sent, ledger) = (sent.clone(), ledger.clone());
            let reply = *reply.lock().unwrap();
            async move {
                let mut body = String::new();
                request.body_mut().read_to_string(&mut body).await?;
                sent.lock().unwrap().push(Sent {
                    url: request.uri().to_string(),
                    body: serde_json::from_str(&body)?,
                    ledger: std::fs::read_to_string(&ledger).unwrap_or_default(),
                });
                let (status, body) = reply.ok_or_else(|| anyhow::anyhow!("made-up: lost"))?;
                Ok(Response::builder()
                    .status(status)
                    .body(AsyncBody::from(body))?)
            }
        }
    });
    let fixture = Fixture {
        job: ResetJob {
            cache,
            http_client,
            executor: cx.executor(),
            holds: ClaudeHolds::default(),
            prompts: KeychainPrompts::default(),
            version: installed(),
            codex: CodexProgram {
                stand_in: Some(Arc::new(|_| Consumed::NoSuchMethod)),
            },
        },
        _directory: directory,
        sent,
        reply,
    };
    fixture.sign_in("a");
    fixture
}

impl Fixture {
    /// Has `name` signed in to both CLIs' own homes.
    pub(crate) fn sign_in(&self, name: &str) {
        let (claude, codex) = (&self.job.cache.claude_home, &self.job.cache.codex_home);
        for home in [claude, codex] {
            std::fs::create_dir_all(home).expect("a temp dir");
        }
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
        std::fs::write(codex.join("auth.json"), login).expect("a temp file");
    }

    pub(crate) fn answers(&self, status: u16, body: &'static str) {
        *self.reply.lock().unwrap_or_else(PoisonError::into_inner) = Some((status, body));
    }

    fn loses_replies(&self) {
        *self.reply.lock().unwrap() = None;
    }

    fn offer(&self, provider: Provider, read_at: DateTime<Utc>) -> ResetOffer {
        ResetOffer {
            provider,
            sign_in: self.job.cache.sign_in(provider, None),
            home: None,
            read_at,
            kinds: match provider {
                Provider::Codex => Kinds::Codex(2),
                Provider::Claude => Kinds::Claude(vec![Offer {
                    kind: Kind::Session,
                    grant: "grant-1".into(),
                    left: 2,
                    ends_at: None,
                    shown_full: true,
                }]),
            },
            standing: resets(
                &[
                    raw_grant("grant-1", &["five_hour"], json!({})),
                    raw_grant("grant-2", &["seven_day"], json!({})),
                ],
                json!({}),
            )
            .standing_for(&[], read_at),
        }
    }

    async fn confirmed(&self, provider: Provider) -> Ended {
        let yes = said_yes(self.offer(provider, Utc::now()), 0);
        self.job.clone().run(yes).await
    }

    pub(crate) fn sent(&self) -> Vec<Sent> {
        self.sent.lock().unwrap().clone()
    }

    fn ledger(&self) -> PathBuf {
        Ledger::beside(&self.job.cache.file).file().to_path_buf()
    }
}

/// The good answer of each provider to a reset.
fn done(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => r#"{"result":"reset"}"#,
        Provider::Codex => r#"{"code":"reset"}"#,
    }
}

const BOTH: [Provider; 2] = [Provider::Claude, Provider::Codex];

#[gpui::test]
async fn the_reset_key_is_on_disk_before_the_request_leaves(cx: &mut TestAppContext) {
    for provider in BOTH {
        let fixture = fixture(cx);
        fixture.answers(200, done(provider));
        let ended = fixture.confirmed(provider).await;
        assert_eq!(ended.outcome, ResetOutcome::Reset, "{provider:?}");
        let sent = fixture.sent();
        assert_eq!(sent.len(), 1, "{provider:?}");
        assert!(
            sent[0].ledger.contains(sent[0].key()),
            "{provider:?}: {}",
            sent[0].ledger
        );
    }
}

#[gpui::test]
async fn a_claude_reset_goes_to_the_organization_signed_in(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.answers(200, r#"{"result":"reset"}"#);
    fixture.confirmed(Provider::Claude).await;
    let sent = fixture.sent();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0]
            .url
            .ends_with("/organizations/org-a/reset_rate_limits")
    );
    assert_eq!(sent[0].body["grant_id"], "grant-1");
}

/// A timeout, a broken server, a reply nobody can read: each may have used the
/// reset.
#[gpui::test]
async fn a_retry_after_no_clear_answer_carries_the_same_key(cx: &mut TestAppContext) {
    for provider in BOTH {
        let mut fixture = fixture(cx);
        fixture.loses_replies();
        let lost = fixture.confirmed(provider).await;
        assert_eq!(lost.outcome, ResetOutcome::Unconfirmed);
        for (status, body) in [(500, ""), (200, "<html>"), (429, ""), (400, ""), (401, "")] {
            // Any wait a refusal asked for has passed.
            fixture.job.holds = ClaudeHolds::default();
            fixture.answers(status, body);
            assert!(fixture.confirmed(provider).await.resumed, "{status}");
        }
        fixture.job.holds = ClaudeHolds::default();
        fixture.answers(200, done(provider));
        assert_eq!(
            fixture.confirmed(provider).await.outcome,
            ResetOutcome::Reset
        );

        let sent = fixture.sent();
        assert_eq!(sent.len(), 7, "{provider:?}");
        assert!(
            sent.iter().all(|other| other.key() == sent[0].key()),
            "{provider:?}: one key throughout"
        );
    }
}

/// The process ends between the note and the reply.
#[gpui::test]
async fn a_restart_in_the_middle_goes_on_with_the_same_key(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let mut dying = fixture.job.clone();
    dying.http_client = FakeHttpClient::create(|_| futures::future::pending());
    let yes = said_yes(fixture.offer(Provider::Claude, Utc::now()), 0);
    let task = cx.executor().spawn(dying.run(yes));
    let ledger = fixture.ledger();
    for _ in 0..1000 {
        cx.run_until_parked();
        if ledger.exists() {
            break;
        }
        smol::future::yield_now().await;
    }
    drop(task);
    // What it held goes with it once the drop has been run.
    cx.run_until_parked();
    let noted = std::fs::read_to_string(&ledger).expect("the attempt is noted");

    fixture.answers(200, r#"{"result":"already_used"}"#);
    let ended = fixture.confirmed(Provider::Claude).await;
    assert_eq!(ended.outcome, ResetOutcome::AlreadyUsed);
    let sent = fixture.sent();
    assert_eq!(sent.len(), 1);
    assert!(noted.contains(sent[0].key()));
}

#[gpui::test]
async fn a_clean_refusal_leaves_the_next_try_a_new_key(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.answers(429, "");
    let refused = fixture.confirmed(Provider::Codex).await;
    assert_eq!(refused.outcome, ResetOutcome::RateLimited);
    fixture.answers(200, r#"{"code":"reset"}"#);
    let next = fixture.confirmed(Provider::Codex).await;
    assert!(!next.resumed);
    let sent = fixture.sent();
    assert_ne!(sent[0].key(), sent[1].key());
}

#[gpui::test]
async fn another_account_in_use_since_the_question_is_sent_nothing(cx: &mut TestAppContext) {
    for provider in BOTH {
        let fixture = fixture(cx);
        fixture.answers(200, done(provider));
        let yes = said_yes(fixture.offer(provider, Utc::now()), 0);
        fixture.sign_in("b");
        let ended = fixture.job.clone().run(yes).await;
        assert_eq!(ended.outcome, ResetOutcome::AccountChanged, "{provider:?}");
        assert_eq!(fixture.sent().len(), 0);
        assert!(!fixture.ledger().exists());
    }
}

/// The second look, after the key is written.
#[gpui::test]
async fn an_account_that_changes_as_codex_is_asked_is_not_sent_to_the_endpoint(
    cx: &mut TestAppContext,
) {
    let mut fixture = fixture(cx);
    fixture.answers(200, r#"{"code":"reset"}"#);
    let yes = said_yes(fixture.offer(Provider::Codex, Utc::now()), 0);
    let codex_home = fixture.job.cache.codex_home.clone();
    let other = signed_in(&token("b", None)).replace(ACCOUNT, "account-b");
    fixture.job.codex.stand_in = Some(Arc::new(move |_| {
        std::fs::write(codex_home.join("auth.json"), &other).expect("a temp file");
        Consumed::NoSuchMethod
    }));
    let ended = fixture.job.clone().run(yes).await;
    assert_eq!(ended.outcome, ResetOutcome::AccountChanged);
    assert_eq!(fixture.sent().len(), 0);
}

#[gpui::test]
async fn codex_itself_uses_the_credit_where_it_can(cx: &mut TestAppContext) {
    let mut fixture = fixture(cx);
    let keys = Arc::new(Mutex::new(Vec::new()));
    let kept = keys.clone();
    let ledger = fixture.ledger();
    fixture.job.codex.stand_in = Some(Arc::new(move |key: &str| {
        let noted = std::fs::read_to_string(&ledger).unwrap_or_default();
        kept.lock()
            .unwrap()
            .push((key.to_string(), noted.contains(key)));
        Consumed::Ended(ResetOutcome::Unconfirmed)
    }));
    for _ in 0..2 {
        fixture.confirmed(Provider::Codex).await;
    }
    let keys = keys.lock().unwrap().clone();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0], keys[1], "the retry has the first one's key");
    assert!(keys[0].1, "written down first");
    assert_eq!(
        fixture.sent().len(),
        0,
        "the endpoint was not asked as well"
    );
}

#[gpui::test]
async fn an_offer_from_before_the_last_reset_uses_none(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.answers(200, r#"{"result":"reset"}"#);
    let old = fixture.offer(Provider::Claude, Utc::now());
    fixture.confirmed(Provider::Claude).await;
    // Another window's Zode, whose numbers were read before.
    let ended = fixture.job.clone().run(said_yes(old, 0)).await;
    assert_eq!(ended.outcome, ResetOutcome::TooSoon);
    assert_eq!(fixture.sent().len(), 1);

    let later = fixture.offer(Provider::Claude, Utc::now() + TimeDelta::minutes(2));
    let ended = fixture.job.clone().run(said_yes(later, 0)).await;
    assert_eq!(ended.outcome, ResetOutcome::Reset);
}

#[gpui::test]
async fn no_reset_is_used_where_it_cannot_be_noted_or_another_is_at_it(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.answers(200, r#"{"result":"reset"}"#);
    let other = Ledger::beside(&fixture.job.cache.file).hold().unwrap();
    let ended = fixture.confirmed(Provider::Claude).await;
    assert_eq!(ended.outcome, ResetOutcome::Busy);
    drop(other);
    std::fs::write(fixture.ledger(), "not json").expect("a temp file");
    let ended = fixture.confirmed(Provider::Claude).await;
    assert_eq!(ended.outcome, ResetOutcome::NotRecorded);
    assert_eq!(fixture.sent().len(), 0);
}

#[gpui::test]
async fn no_claude_reset_is_used_with_the_switch_off_or_no_claude_there(cx: &mut TestAppContext) {
    let mut fixture = fixture(cx);
    fixture.answers(200, r#"{"result":"reset"}"#);
    fixture.job.holds.set_polling(false);
    let ended = fixture.confirmed(Provider::Claude).await;
    assert_eq!(ended.outcome, ResetOutcome::SwitchedOff);
    fixture.job.holds.set_polling(true);
    fixture.job.version = ClaudeVersion::default();
    let ended = fixture.confirmed(Provider::Claude).await;
    assert_eq!(ended.outcome, ResetOutcome::Failed);
    assert_eq!(fixture.sent().len(), 0);
}

#[gpui::test]
fn an_earlier_try_that_may_have_used_one_is_owned_up_to(_: &mut TestAppContext) {
    let ended = |outcome, resumed| {
        Ended {
            outcome,
            resumed,
            grant: None,
            given_up: false,
        }
        .message()
    };
    assert_eq!(
        ended(ResetOutcome::NotLimited, false),
        ResetOutcome::NotLimited.message()
    );
    let resumed = ended(ResetOutcome::NotLimited, true).expect("something is said");
    assert!(!resumed.starts_with("Nothing was used"), "{resumed}");
    assert_eq!(ended(ResetOutcome::Reset, true), None);
    assert_eq!(
        ended(ResetOutcome::Unconfirmed, true),
        ResetOutcome::Unconfirmed.message()
    );
}

/// What the person confirmed last is what is sent, or nothing.
#[gpui::test]
async fn a_reset_left_open_is_not_sent_in_place_of_the_one_confirmed(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    let mut offer = fixture.offer(Provider::Claude, Utc::now());
    let Kinds::Claude(offers) = &mut offer.kinds else {
        panic!("Claude's");
    };
    offers.push(Offer {
        kind: Kind::Weekly,
        grant: "grant-2".into(),
        left: 1,
        ends_at: None,
        shown_full: true,
    });
    let run = |choice| fixture.job.clone().run(said_yes(offer.clone(), choice));

    assert_eq!(run(0).await.outcome, ResetOutcome::Unconfirmed);
    fixture.answers(200, r#"{"result":"reset"}"#);
    assert_eq!(run(1).await.outcome, ResetOutcome::AnotherIsOpen);
    assert_eq!(fixture.sent().len(), 1, "neither was sent");

    let again = run(0).await;
    assert_eq!((again.outcome, again.resumed), (ResetOutcome::Reset, true));
    let sent = fixture.sent();
    assert_eq!(sent[1].key(), sent[0].key());
}

#[gpui::test]
async fn another_account_signed_in_while_codex_starts_is_not_charged(cx: &mut TestAppContext) {
    let mut fixture = fixture(cx);
    let login = signed_in(&token("b", None)).replace(ACCOUNT, "account-b");
    let auth = fixture.job.cache.codex_home.join("auth.json");
    fixture.job.codex = CodexProgram {
        stand_in: Some(Arc::new(move |_| {
            std::fs::write(&auth, &login).expect("a temp file");
            Consumed::Ended(ResetOutcome::Reset)
        })),
    };
    let ended = fixture.confirmed(Provider::Codex).await;
    assert_eq!(ended.outcome, ResetOutcome::AccountChanged);
}

#[gpui::test]
async fn a_second_reset_within_the_minute_is_told_to_wait(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.answers(200, done(Provider::Codex));
    let offer = fixture.offer(Provider::Codex, Utc::now());
    let run = || fixture.job.clone().run(said_yes(offer.clone(), 0));
    assert_eq!(run().await.outcome, ResetOutcome::Reset);

    let second = run().await;
    let message = second.message().expect("something is said");
    assert!(message.contains("a minute"), "{message}");
    assert_eq!(fixture.sent().len(), 1);
}

#[gpui::test]
async fn a_note_that_cannot_be_read_is_named_in_what_is_said(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.answers(200, done(Provider::Codex));
    std::fs::create_dir_all(fixture.ledger().parent().expect("a folder")).expect("a temp dir");
    std::fs::write(fixture.ledger(), "not json").expect("a temp file");
    let ended = fixture.confirmed(Provider::Codex).await;
    let message = ended.message().expect("something is said");
    assert!(message.contains("agent_usage_resets.json"), "{message}");
    assert_eq!(fixture.sent().len(), 0);
}

/// Without its key the same account goes by another hash, and the attempt left
/// open would not be found.
#[gpui::test]
async fn a_lost_hash_key_sends_nothing_while_an_attempt_is_open(cx: &mut TestAppContext) {
    for provider in BOTH {
        let fixture = fixture(cx);
        assert_eq!(
            fixture.confirmed(provider).await.outcome,
            ResetOutcome::Unconfirmed
        );
        std::fs::remove_file(fixture.job.cache.file.with_extension("key")).expect("a key");
        fixture.answers(200, done(provider));
        let ended = fixture.confirmed(provider).await;
        assert_eq!(ended.outcome, ResetOutcome::NotRecorded, "{provider:?}");
        assert_eq!(fixture.sent().len(), 1, "{provider:?}");
    }
}

#[gpui::test]
async fn a_changed_hash_key_is_taken_up_when_no_attempt_is_open(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.answers(200, r#"{"result":"not_limited"}"#);
    fixture.confirmed(Provider::Claude).await;
    std::fs::remove_file(fixture.job.cache.file.with_extension("key")).expect("a key");
    fixture.answers(200, done(Provider::Claude));
    let ended = fixture.confirmed(Provider::Claude).await;
    assert_eq!(ended.outcome, ResetOutcome::Reset);
}

#[gpui::test]
async fn a_claude_reset_is_not_sent_while_a_rate_limit_is_waited_out(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.answers(200, done(Provider::Claude));
    let home = fixture.job.cache.claude_home.to_string_lossy().into_owned();
    fixture.job.holds.rate_limited(&home, None, 0.0, Utc::now());
    let ended = fixture.confirmed(Provider::Claude).await;
    assert_eq!(ended.outcome, ResetOutcome::RateLimited);
    assert_eq!(fixture.sent().len(), 0);
}

#[gpui::test]
async fn a_claude_reset_refused_for_too_many_requests_holds_the_home(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.answers(429, "{}");
    assert_eq!(
        fixture.confirmed(Provider::Claude).await.outcome,
        ResetOutcome::RateLimited
    );
    fixture.confirmed(Provider::Claude).await;
    assert_eq!(fixture.sent().len(), 1, "the second is not sent");
}

#[gpui::test]
async fn a_token_the_redeem_refused_is_offered_no_grants(cx: &mut TestAppContext) {
    let fixture = fixture(cx);
    fixture.answers(403, "{}");
    fixture.confirmed(Provider::Claude).await;
    let home = fixture.job.cache.claude_home.to_string_lossy().into_owned();
    let token = claude::TokenFingerprint::of("made-up-a");
    assert!(fixture.job.holds.are_grants_refused(&home, token));
}
