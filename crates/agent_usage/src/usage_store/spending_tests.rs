//! Today's spend on the source of an agent that bills an API key.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use agent_toolkit::{
    accounts::Provider,
    token_stats::{Spent, Tokens},
};
use chrono::{DateTime, Local, TimeDelta, Utc};
use futures::{FutureExt as _, channel::oneshot};
use gpui::{AppContext as _, Entity, TestAppContext};

use super::tests::{claude_part, codex_part, init_settings, windows};
use super::*;
use crate::{Balance, Money, Reading, api_spend::ApiSpend, api_spend::day_of};

/// The reads asked for, each answered when the test says so.
#[derive(Clone, Default)]
struct Reads(Arc<Mutex<Vec<(Provider, Option<oneshot::Sender<Spent>>)>>>);

impl Reads {
    fn asked(&self) -> Vec<Provider> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|(provider, _)| *provider)
            .collect()
    }

    fn answer(&self, index: usize, tokens: u64, cx: &mut TestAppContext) {
        let sender = self.0.lock().unwrap()[index]
            .1
            .take()
            .expect("not answered yet");
        sender
            .send(spent(tokens))
            .unwrap_or_else(|_| panic!("the read was dropped"));
        cx.run_until_parked();
    }
}

fn spent(tokens: u64) -> Spent {
    Spent {
        requests: 1,
        tokens: Tokens {
            output: tokens,
            ..Tokens::default()
        },
        cost: 1.0,
        unpriced: 0,
    }
}

fn stand_in(store: &Entity<AgentUsageStore>, cx: &mut TestAppContext) -> Reads {
    let reads = Reads::default();
    let asked = reads.clone();
    store.update(cx, |store, _| {
        store.spend_reads.reader = Arc::new(move |provider, since| {
            assert!(since <= Utc::now(), "today began already");
            let (sender, answered) = oneshot::channel();
            asked.0.lock().unwrap().push((provider, Some(sender)));
            async move { answered.await.unwrap_or_default() }.boxed()
        });
    });
    reads
}

fn local_store(cx: &mut TestAppContext) -> (Entity<AgentUsageStore>, Reads) {
    init_settings(cx);
    let store = cx.new(|_| AgentUsageStore::test_new());
    let reads = stand_in(&store, cx);
    (store, reads)
}

fn billed() -> Outcome {
    Outcome::Clear(
        Failure::new(FailureKind::UsageUnavailable, "API key billing").billed_by_api_key(),
    )
}

fn take(store: &Entity<AgentUsageStore>, part: Part, cx: &mut TestAppContext) {
    store.update(cx, |store, cx| {
        store.apply_parts(futures::stream::iter([part]), cx)
    });
    cx.run_until_parked();
}

fn tokens_of(
    store: &Entity<AgentUsageStore>,
    index: usize,
    cx: &mut TestAppContext,
) -> Option<u64> {
    store.read_with(cx, |store, _| {
        store
            .source_at(index)
            .api_spend
            .as_ref()
            .map(|spend| spend.tokens)
    })
}

#[gpui::test]
fn a_sign_in_that_bills_a_key_gets_today_s_spend(cx: &mut TestAppContext) {
    let (store, reads) = local_store(cx);

    take(&store, codex_part(billed(), None), cx);
    assert_eq!(reads.asked(), [Provider::Codex]);
    assert_eq!(tokens_of(&store, 1, cx), None);
    reads.answer(0, 10, cx);
    assert_eq!(tokens_of(&store, 1, cx), Some(10));
    assert_eq!(tokens_of(&store, 0, cx), None, "Claude was not asked about");

    take(&store, claude_part(billed(), None), cx);
    reads.answer(1, 20, cx);
    assert_eq!(reads.asked(), [Provider::Codex, Provider::Claude]);
    assert_eq!(tokens_of(&store, 0, cx), Some(20));
}

#[gpui::test]
fn the_same_day_s_spend_stays_while_the_next_is_read(cx: &mut TestAppContext) {
    let (store, reads) = local_store(cx);
    take(&store, claude_part(billed(), None), cx);
    reads.answer(0, 10, cx);

    take(&store, claude_part(billed(), None), cx);
    assert_eq!(tokens_of(&store, 0, cx), Some(10));
    reads.answer(1, 30, cx);
    assert_eq!(tokens_of(&store, 0, cx), Some(30));
}

#[gpui::test]
fn numbers_of_a_plan_end_the_spend_and_no_other_failure_asks(cx: &mut TestAppContext) {
    let (store, reads) = local_store(cx);
    take(&store, claude_part(billed(), None), cx);
    reads.answer(0, 10, cx);

    take(&store, claude_part(windows(7), None), cx);
    assert_eq!(tokens_of(&store, 0, cx), None);

    let signed_out = Outcome::Clear(Failure::new(FailureKind::MissingCredentials, "x"));
    take(&store, claude_part(signed_out, None), cx);
    assert_eq!(reads.asked(), [Provider::Claude]);
}

#[gpui::test]
fn an_answer_for_a_sign_in_that_no_longer_bills_a_key_is_dropped(cx: &mut TestAppContext) {
    let (store, reads) = local_store(cx);
    take(&store, claude_part(billed(), None), cx);
    take(&store, claude_part(windows(7), None), cx);

    reads.answer(0, 10, cx);

    assert_eq!(tokens_of(&store, 0, cx), None);
}

#[gpui::test]
fn one_read_is_out_at_a_time_and_a_slow_one_is_still_taken(cx: &mut TestAppContext) {
    let (store, reads) = local_store(cx);
    take(&store, claude_part(billed(), None), cx);
    take(&store, claude_part(billed(), None), cx);
    assert_eq!(reads.asked(), [Provider::Claude], "one at a time");

    cx.executor().advance_clock(Duration::from_secs(61));
    cx.run_until_parked();
    take(&store, claude_part(billed(), None), cx);
    assert_eq!(reads.asked().len(), 1, "given up on, and still running");
    reads.answer(0, 10, cx);
    assert_eq!(
        tokens_of(&store, 0, cx),
        Some(10),
        "late, and still today's"
    );

    take(&store, claude_part(billed(), None), cx);
    assert_eq!(reads.asked().len(), 2, "and asked again once it has ended");
    reads.answer(1, 20, cx);
    assert_eq!(tokens_of(&store, 0, cx), Some(20));
}

#[gpui::test]
fn another_machine_s_sign_in_has_no_spend_read_here(cx: &mut TestAppContext) {
    init_settings(cx);
    let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
    let reads = stand_in(&store, cx);

    take(&store, claude_part(billed(), None), cx);

    assert_eq!(reads.asked(), []);
}

fn at(text: &str) -> DateTime<Utc> {
    text.parse().expect("a fixed instant")
}

fn source() -> SourceState {
    SourceState::new(AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()))
}

fn spend_of(now: DateTime<Utc>) -> ApiSpend {
    ApiSpend::of(&spent(1), day_of(now, &Local))
}

#[test]
fn a_source_drops_another_day_s_spend() {
    let now = at("2026-12-25T12:00:00Z");
    let mut source = source();
    source.api_spend = Some(spend_of(now));
    source.apply(billed(), now);
    assert_eq!(source.api_spend, Some(spend_of(now)));

    source.apply(billed(), now + TimeDelta::days(2));
    assert_eq!(source.api_spend, None);
}

fn with_balance() -> Outcome {
    Outcome::Windows(Reading {
        windows: vec![UsageWindow {
            percent: 5,
            resets_at: None,
            label: None,
            kind: WindowKind::Session,
            short_of_full: false,
        }],
        plan: Some("max_5x".into()),
        balance: Some(Balance::Money(Money {
            minor: 420,
            exponent: 2,
            currency: "USD".into(),
        })),
        ..Default::default()
    })
}

#[test]
fn a_balance_is_held_no_longer_than_the_numbers_beside_it() {
    let now = at("2026-12-25T12:00:00Z");
    let network = || Outcome::Keep(Failure::new(FailureKind::Network, "x"));
    let mut source = source();
    source.apply(with_balance(), now);
    assert!(source.balance.is_some());

    source.apply(network(), now + TimeDelta::minutes(30));
    assert!(source.balance.is_some());
    source.apply(network(), now + TimeDelta::minutes(31));
    assert_eq!(source.balance, None, "money that old is not shown");

    source.apply(with_balance(), now);
    source.apply(
        Outcome::Clear(Failure::new(FailureKind::MissingCredentials, "x")),
        now,
    );
    assert_eq!((source.balance.clone(), source.plan.clone()), (None, None));

    source.apply(with_balance(), now);
    source.apply(Outcome::Windows(Vec::new().into()), now);
    assert_eq!(source.balance, None, "the next read states none");
}

#[test]
fn a_seat_with_no_allowance_says_so_where_there_are_no_windows() {
    let now = at("2026-12-25T12:00:00Z");
    let mut source = source();
    source.apply(
        Outcome::Windows(Reading {
            windows: Vec::new(),
            plan: Some("enterprise".into()),
            balance: Some(Balance::Unlimited),
            ..Default::default()
        }),
        now,
    );
    assert_eq!(source.status_label(), Some("Unlimited".into()));
    assert_eq!(source.plan, Some("enterprise".into()));
}
