use std::path::{Path, PathBuf};

use agent_toolkit::accounts::Provider;
use chrono::{DateTime, TimeDelta, Utc};
use gpui::{Entity, SharedString, TestAppContext, UpdateGlobal as _};

use crate::{
    MAX_STATUS_LINE_BYTES, Outcome, SignIn, SourceState, UsageWindow, WindowKind,
    claude_status_line,
    live_claude::parse_status_line,
    usage_cache::RESTORED_REASON,
    usage_cache_tests::{Machine, sign_in_claude_in},
    usage_parts::Part,
    usage_store::{AgentUsageStore, ClaudePolling},
};

fn at(now: DateTime<Utc>, hours: i64) -> DateTime<Utc> {
    DateTime::from_timestamp((now + TimeDelta::hours(hours)).timestamp(), 0).unwrap()
}

/// What Claude Code writes to a status line, with made-up values.
fn payload(five_hour: (f64, i64), seven_day: (f64, i64)) -> Vec<u8> {
    serde_json::json!({
        "session_id": "made-up-session",
        "cwd": "/home/alexandra/project",
        "transcript_path": "/home/alexandra/.claude/projects/made-up.jsonl",
        "model": { "id": "made-up-model", "display_name": "Made Up" },
        "cost": { "total_cost_usd": 1.5 },
        "rate_limits": {
            "five_hour": { "used_percentage": five_hour.0, "resets_at": five_hour.1 },
            "seven_day": { "used_percentage": seven_day.0, "resets_at": seven_day.1 },
        },
    })
    .to_string()
    .into_bytes()
}

fn window(kind: WindowKind, percent: u8, resets_at: DateTime<Utc>) -> UsageWindow {
    UsageWindow {
        percent,
        resets_at: Some(resets_at),
        label: None,
        kind,
    }
}

fn with_rate_limits(rate_limits: &str) -> Vec<u8> {
    format!(r#"{{"rate_limits":{rate_limits}}}"#).into_bytes()
}

#[test]
fn rate_limits_give_session_and_weekly() {
    let now = Utc::now();
    let (session, week) = (at(now, 3), at(now, 90));
    let windows = parse_status_line(
        &payload((23.5, session.timestamp()), (41.0, week.timestamp())),
        now,
    );
    assert_eq!(
        windows,
        [
            window(WindowKind::Session, 23, session),
            window(WindowKind::Weekly, 41, week),
        ]
    );
}

#[test]
fn a_report_without_rate_limits_gives_nothing() {
    let now = Utc::now();
    let soon = at(now, 2).timestamp();
    let whole = payload((10.0, soon), (20.0, soon));
    assert_eq!(parse_status_line(&whole, now).len(), 2, "the control");
    for report in [
        &br#"{"session_id":"made-up","cwd":"/made/up"}"#[..],
        br#"{"rate_limits":null}"#,
        br#"{"rate_limits":{}}"#,
    ] {
        assert_eq!(parse_status_line(report, now), []);
    }
}

#[test]
fn only_believable_numbers_are_taken() {
    let now = Utc::now();
    let soon = at(now, 2).timestamp();
    let percents = |report: Vec<u8>| -> Vec<u8> {
        parse_status_line(&report, now)
            .iter()
            .map(|window| window.percent)
            .collect()
    };
    let one = |percent: &str, resets_at: &str| {
        percents(with_rate_limits(&format!(
            r#"{{"five_hour":{{"used_percentage":{percent},"resets_at":{resets_at}}}}}"#
        )))
    };
    let soon = soon.to_string();
    assert_eq!(one("0", &soon), [0]);
    assert_eq!(one("100", &soon), [100]);
    assert_eq!(one("250", &soon), [100], "clamped");
    assert_eq!(one("1e30", &soon), [100], "clamped");
    assert!(one("-1", &soon).is_empty(), "negative");
    assert!(one("1e999", &soon).is_empty(), "not finite");
    assert!(one("\"50\"", &soon).is_empty(), "not a number");
    assert!(one("null", &soon).is_empty());
    assert!(one("50", "-5").is_empty(), "negative reset");
    assert!(one("50", "1e300").is_empty(), "absurd reset");
    assert!(one("50", "null").is_empty());
    let past = at(now, -1).timestamp().to_string();
    assert!(one("50", &past).is_empty(), "already reset");
    let far = at(now, 24 * 3).timestamp().to_string();
    assert!(one("50", &far).is_empty(), "no session lasts three days");
    let week = |resets_at: i64| {
        percents(with_rate_limits(&format!(
            r#"{{"seven_day":{{"used_percentage":50,"resets_at":{resets_at}}}}}"#
        )))
    };
    assert_eq!(week(at(now, 24 * 7).timestamp()), [50]);
    assert!(week(at(now, 24 * 30).timestamp()).is_empty());
    // One window that cannot be read costs only itself.
    assert_eq!(
        percents(with_rate_limits(&format!(
            r#"{{"five_hour":"soon","seven_day":{{"used_percentage":7,"resets_at":{soon}}}}}"#
        ))),
        [7]
    );
}

#[test]
fn a_report_too_large_or_malformed_is_ignored() {
    let now = Utc::now();
    let soon = at(now, 2).timestamp();
    let whole = payload((10.0, soon), (20.0, soon));
    let padded = |length: usize| {
        let mut report = whole.clone();
        report.resize(length, b' ');
        report
    };
    assert_eq!(
        parse_status_line(&padded(MAX_STATUS_LINE_BYTES), now).len(),
        2
    );
    assert_eq!(
        parse_status_line(&padded(MAX_STATUS_LINE_BYTES + 1), now),
        []
    );
    assert_eq!(parse_status_line(&whole[..whole.len() - 1], now), []);
    assert_eq!(parse_status_line(b"", now), []);
    assert_eq!(parse_status_line(b"\"text\"", now), []);
    assert_eq!(parse_status_line(&[0xff, 0xfe], now), []);
}

/// A store that has read Claude's three windows from the own sign-in and then
/// failed to read them again.
struct Read {
    machine: Machine,
    store: Entity<AgentUsageStore>,
    session: DateTime<Utc>,
    week: DateTime<Utc>,
}

impl Read {
    fn new(cx: &mut TestAppContext) -> Self {
        Self::of(true, cx)
    }

    fn of(with_model_window: bool, cx: &mut TestAppContext) -> Self {
        let machine = Machine::new();
        let now = Utc::now();
        let (session, week) = (at(now, 3), at(now, 90));
        let store = machine.started(cx);
        let mut model = window(WindowKind::Weekly, 5, week);
        model.label = Some("Fable".into());
        let mut windows = vec![
            window(WindowKind::Session, 40, session),
            window(WindowKind::Weekly, 10, week),
        ];
        if with_model_window {
            windows.push(model);
        }
        let part = |outcome| Part::Claude {
            outcome,
            answer: None,
            home: Some(None),
            sign_in: Some(
                machine
                    .cache
                    .sign_in(agent_toolkit::accounts::Provider::Claude, None),
            ),
        };
        let parts = vec![
            part(Outcome::Windows(windows)),
            part(Outcome::Keep("asked too often".into())),
        ];
        store.update(cx, |store, cx| {
            store.apply_parts(futures::stream::iter(parts), cx)
        });
        cx.run_until_parked();
        Self {
            machine,
            store,
            session,
            week,
        }
    }

    /// A report of a tab started now under `home`.
    fn report(
        &self,
        five_hour: (f64, DateTime<Utc>),
        seven_day: (f64, DateTime<Utc>),
        home: Option<PathBuf>,
        cx: &mut TestAppContext,
    ) {
        let launched = launched(&self.machine, home.as_deref());
        self.report_as(Some(launched), five_hour, seven_day, home, cx);
    }

    /// A report of a tab started when `launched` was who was signed in.
    fn report_as(
        &self,
        launched: Option<SignIn>,
        five_hour: (f64, DateTime<Utc>),
        seven_day: (f64, DateTime<Utc>),
        home: Option<PathBuf>,
        cx: &mut TestAppContext,
    ) {
        report_to(
            &self.store,
            &payload(
                (five_hour.0, five_hour.1.timestamp()),
                (seven_day.0, seven_day.1.timestamp()),
            ),
            home,
            launched,
            cx,
        );
    }

    /// A poll of the CLI's own sign-in as it is now.
    fn poll(&self, outcome: Outcome, cx: &mut TestAppContext) {
        let part = Part::Claude {
            outcome,
            answer: None,
            home: Some(None),
            sign_in: Some(launched(&self.machine, None)),
        };
        self.store.update(cx, |store, cx| {
            store.apply_parts(futures::stream::iter([part]), cx)
        });
        cx.run_until_parked();
    }

    fn claude(&self, cx: &mut TestAppContext) -> SourceState {
        source(&self.store, cx)
    }

    /// Asserts that nothing on screen or on disk moved.
    #[track_caller]
    fn assert_unchanged(&self, before: &(Vec<u8>, String), cx: &mut TestAppContext) {
        let claude = self.claude(cx);
        assert_eq!(percents(&claude), before.0);
        assert_eq!(reason(&claude), Some("asked too often"));
        assert_eq!(self.machine.contents(), before.1);
    }

    fn snapshot(&self, cx: &mut TestAppContext) -> (Vec<u8>, String) {
        (percents(&self.claude(cx)), self.machine.contents())
    }
}

/// Who a tab started now under `home` would hand back with its reports.
fn launched(machine: &Machine, home: Option<&Path>) -> SignIn {
    machine.cache.sign_in(Provider::Claude, home)
}

fn report_to(
    store: &Entity<AgentUsageStore>,
    report: &[u8],
    home: Option<PathBuf>,
    launched: Option<SignIn>,
    cx: &mut TestAppContext,
) {
    let windows = parse_status_line(report, Utc::now());
    store.update(cx, |store, cx| {
        store.take_live_claude(windows, home, launched, cx)
    });
    cx.run_until_parked();
}

/// Switches every indicator off, so that choosing an account reads nothing of
/// this machine's, and then chooses the work account as the settings page does.
fn choose_work(read: &Read, cx: &mut TestAppContext) {
    nothing_shown(cx);
    read.machine.select_work();
    read.store
        .update(cx, |store, cx| store.read_new_account(cx));
    cx.run_until_parked();
}

fn nothing_shown(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let settings_store = settings::SettingsStore::test(cx);
        cx.set_global(settings_store);
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                for item in crate::status_bar_items::TOGGLEABLE_ITEMS {
                    (item.write)(content.status_bar.get_or_insert_default(), false);
                }
            });
        });
    });
}

fn source(store: &Entity<AgentUsageStore>, cx: &mut TestAppContext) -> SourceState {
    store.read_with(cx, |store, _| store.source_at(0).clone())
}

fn percents(source: &SourceState) -> Vec<u8> {
    source.windows.iter().map(|window| window.percent).collect()
}

fn reason(source: &SourceState) -> Option<&str> {
    source.reason.as_ref().map(SharedString::as_str)
}

#[gpui::test]
fn a_report_updates_session_and_weekly_and_keeps_the_model_window(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    read.report((55.0, read.session), (12.0, read.week), None, cx);

    let claude = read.claude(cx);
    assert_eq!(percents(&claude), [55, 12, 5]);
    let model = claude.windows[2].label.as_ref().map(SharedString::as_str);
    assert_eq!(model, Some("Fable"));
    assert_eq!(
        reason(&claude),
        Some("asked too often"),
        "the model's window has not been confirmed"
    );
}

#[gpui::test]
fn a_report_with_an_older_reset_changes_nothing(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    let before = read.snapshot(cx);
    read.report(
        (90.0, read.session - TimeDelta::hours(1)),
        (80.0, read.week - TimeDelta::hours(24)),
        None,
        cx,
    );
    read.assert_unchanged(&before, cx);
}

#[gpui::test]
fn a_lower_value_for_the_same_reset_changes_nothing(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    let before = read.snapshot(cx);
    // The endpoint gives fractions of a second and the report whole ones.
    let nearly = TimeDelta::seconds(1);
    read.report(
        (39.0, read.session + nearly),
        (9.0, read.week - nearly),
        None,
        cx,
    );
    read.assert_unchanged(&before, cx);
}

#[gpui::test]
fn a_newer_reset_is_taken_even_when_lower(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    read.report(
        (1.0, read.session + TimeDelta::hours(1)),
        (10.0, read.week),
        None,
        cx,
    );
    let claude = read.claude(cx);
    assert_eq!(percents(&claude), [1, 10, 5]);
    assert_eq!(
        claude.windows[0].resets_at,
        Some(read.session + TimeDelta::hours(1))
    );
}

#[gpui::test]
fn a_report_from_another_account_home_changes_nothing(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    let before = read.snapshot(cx);
    let work = Some(read.machine.work_home.clone());
    read.report((99.0, read.session), (99.0, read.week), work, cx);
    read.assert_unchanged(&before, cx);

    // Another account is chosen and not read yet: the one before is the other
    // one now.
    read.machine.select_work();
    read.report((99.0, read.session), (99.0, read.week), None, cx);
    read.assert_unchanged(&before, cx);
}

#[gpui::test]
fn a_report_of_the_account_just_chosen_drops_the_numbers_of_the_one_before(
    cx: &mut TestAppContext,
) {
    let read = Read::new(cx);
    choose_work(&read, cx);
    let work = Some(read.machine.work_home.clone());
    read.report((3.0, read.session), (4.0, read.week), work, cx);

    let claude = read.claude(cx);
    assert_eq!(
        percents(&claude),
        [3, 4],
        "the model window was the other account's"
    );
    assert_eq!(reason(&claude), None);
}

#[gpui::test]
fn a_report_that_cannot_be_checked_changes_nothing(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    let before = read.snapshot(cx);
    std::fs::write(&read.machine.cache.accounts_file, "not json").unwrap();
    read.report((99.0, read.session), (99.0, read.week), None, cx);
    read.assert_unchanged(&before, cx);
}

#[gpui::test]
fn a_report_fills_in_numbers_no_read_has_given(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let store = machine.started(cx);
    let now = Utc::now();
    let soon = at(now, 2).timestamp();
    let launched = launched(&machine, None);
    report_to(
        &store,
        &payload((8.0, soon), (9.0, soon)),
        None,
        Some(launched),
        cx,
    );

    let claude = source(&store, cx);
    assert_eq!(percents(&claude), [8, 9]);
    assert_eq!(claude.windows[0].kind, WindowKind::Session);
    assert!(claude.fetched_at.is_some());
    assert!(!claude.absent);
}

#[gpui::test]
fn a_live_update_is_saved_and_names_nobody(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    read.report((55.0, read.session), (12.0, read.week), None, cx);

    let saved = read.machine.contents();
    assert!(saved.contains("55"), "{saved}");
    for private in ["@", "alexandra", "made-up", "session_id", "cwd", "jsonl"] {
        assert!(!saved.contains(private), "{private} is in {saved}");
    }
    let next = read.machine.started(cx);
    assert_eq!(percents(&source(&next, cx)), [55, 12, 5]);
}

#[gpui::test]
fn a_report_leaves_the_polling_schedule_alone(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    let until = Utc::now() + TimeDelta::minutes(20);
    let polled = Utc::now() - TimeDelta::seconds(50);
    let backing_off = ClaudePolling::BackingOff { refusals: 3, until };
    read.store.update(cx, |store, _| {
        store.set_claude_polling(backing_off.clone());
        store.set_last_polled_at(Some(polled));
    });
    read.report((55.0, read.session), (12.0, read.week), None, cx);

    assert_eq!(percents(&read.claude(cx)), [55, 12, 5], "the control");
    read.store.read_with(cx, |store, _| {
        assert_eq!(store.claude_polling(), &backing_off);
        assert_eq!(store.last_polled_at(), Some(polled));
        assert!(!store.is_fetching());
        assert!(!store.is_polling());
    });
}

/// The way in from the tab that read the report.
#[gpui::test]
fn the_shown_store_takes_a_report_while_claude_is_switched_on(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let settings = settings::SettingsStore::test(cx);
        cx.set_global(settings);
    });
    let store = cx.update(AgentUsageStore::global);
    let machine = Machine::new();
    let cache = machine.cache.clone();
    store.update(cx, |store, cx| store.attach_cache(cache, cx));
    cx.run_until_parked();
    let launched = launched(&machine, None);
    let soon = at(Utc::now(), 2).timestamp();
    let report = payload((8.0, soon), (9.0, soon));
    let switch = |on: bool, cx: &mut TestAppContext| {
        cx.update(|cx| {
            settings::SettingsStore::update_global(cx, |settings, cx| {
                settings.update_user_settings(cx, |content| {
                    content
                        .status_bar
                        .get_or_insert_default()
                        .claude_usage_button = Some(on);
                });
            });
        });
    };

    switch(false, cx);
    cx.update(|cx| claude_status_line(&report, None, Some(&launched), cx));
    cx.run_until_parked();
    assert!(source(&store, cx).windows.is_empty());

    switch(true, cx);
    cx.update(|cx| claude_status_line(&report, None, Some(&launched), cx));
    cx.run_until_parked();
    assert_eq!(percents(&source(&store, cx)), [8, 9]);
}

/// The CLI's own sign-in, or one organization of it, changed by a `/login`.
const SIGN_IN_CHANGES: [(&str, &str); 2] = [
    ("robin@example.com", ""),
    ("alexandra@example.com", "made-up-team-organization"),
];

#[gpui::test]
fn a_report_from_a_tab_started_under_another_sign_in_is_dropped(cx: &mut TestAppContext) {
    for (email, organization) in SIGN_IN_CHANGES {
        let read = Read::new(cx);
        let old_tab = launched(&read.machine, None);
        sign_in_claude_in(&read.machine.cache.claude_home, email, organization);

        read.report_as(
            Some(old_tab),
            (99.0, read.session),
            (99.0, read.week),
            None,
            cx,
        );

        assert_eq!(
            percents(&read.claude(cx)),
            [0u8; 0],
            "the numbers held are of the sign-in before: {email} {organization}"
        );
        let saved = read.machine.contents();
        assert!(!saved.contains("\"percent\": 99"), "{saved}");

        read.report((3.0, read.session), (4.0, read.week), None, cx);
        assert_eq!(percents(&read.claude(cx)), [3, 4], "a tab started since");
    }
}

#[gpui::test]
fn a_read_that_fails_after_another_sign_in_keeps_none_of_the_numbers(cx: &mut TestAppContext) {
    for (email, organization) in SIGN_IN_CHANGES {
        let read = Read::new(cx);
        sign_in_claude_in(&read.machine.cache.claude_home, email, organization);

        read.poll(Outcome::Keep("asked too often".into()), cx);

        assert_eq!(
            percents(&read.claude(cx)),
            [0u8; 0],
            "{email} {organization}"
        );
    }
}

#[gpui::test]
fn a_report_of_a_sign_in_that_cannot_be_told_changes_nothing(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    let before = read.snapshot(cx);
    read.report_as(None, (99.0, read.session), (99.0, read.week), None, cx);
    read.assert_unchanged(&before, cx);

    std::fs::remove_file(read.machine.cache.claude_home.join(".claude.json")).unwrap();
    read.report((99.0, read.session), (99.0, read.week), None, cx);
    read.assert_unchanged(&before, cx);
}

#[gpui::test]
fn the_mark_stays_until_every_window_shown_is_confirmed(cx: &mut TestAppContext) {
    let read = Read::of(false, cx);
    read.report((55.0, read.session), (10.0, read.week), None, cx);
    assert_eq!(percents(&read.claude(cx)), [55, 10]);
    assert_eq!(
        reason(&read.claude(cx)),
        Some("asked too often"),
        "the week was only repeated"
    );

    read.report((55.0, read.session), (11.0, read.week), None, cx);
    assert_eq!(reason(&read.claude(cx)), None);

    // A read that fails puts both in doubt again.
    read.poll(Outcome::Keep("asked too often".into()), cx);
    read.report((55.0, read.session), (12.0, read.week), None, cx);
    assert_eq!(reason(&read.claude(cx)), Some("asked too often"));
}

#[gpui::test]
fn a_repeat_of_what_is_shown_is_not_news(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    let before = read.snapshot(cx);
    let notified = std::rc::Rc::new(std::cell::Cell::new(0));
    let _subscription = cx.update(|cx| {
        let notified = notified.clone();
        cx.observe(&read.store, move |_, _| notified.set(notified.get() + 1))
    });

    read.report((40.0, read.session), (10.0, read.week), None, cx);

    read.assert_unchanged(&before, cx);
    assert_eq!(notified.get(), 0);
}

/// What a report does not carry gets no new read time, on screen or on disk.
#[gpui::test]
fn a_report_leaves_the_age_of_the_windows_it_does_not_carry(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    let an_hour_ago = Utc::now() - TimeDelta::hours(1);
    let mut model = window(WindowKind::Weekly, 5, read.week);
    model.label = Some("Fable".into());
    let part = Part::Claude {
        outcome: Outcome::Windows(vec![model]),
        answer: None,
        home: Some(None),
        sign_in: Some(launched(&read.machine, None)),
    };
    read.store
        .update(cx, |store, _| store.apply_part(part, an_hour_ago));

    read.report((55.0, read.session), (12.0, read.week), None, cx);

    let later = Utc::now() + TimeDelta::hours(23) + TimeDelta::minutes(30);
    let restorable: Vec<u8> = read
        .machine
        .cache
        .restorable(later)
        .iter()
        .flat_map(|restored| restored.windows.iter().map(|window| window.percent))
        .collect();
    assert_eq!(restorable, [12], "the model's window is a day old by then");
}

#[gpui::test]
fn a_save_drops_the_windows_that_are_past_the_age_limit(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    let yesterday = Utc::now() - TimeDelta::hours(25);
    let mut model = window(WindowKind::Weekly, 5, read.week);
    model.label = Some("Fable".into());
    let part = Part::Claude {
        outcome: Outcome::Windows(vec![model]),
        answer: None,
        home: Some(None),
        sign_in: Some(launched(&read.machine, None)),
    };
    read.store
        .update(cx, |store, _| store.apply_part(part, yesterday));

    read.report((55.0, read.session), (12.0, read.week), None, cx);

    let saved = read.machine.contents();
    assert!(saved.contains("55") && !saved.contains("Fable"), "{saved}");
}

#[gpui::test]
fn restored_numbers_stay_marked_while_a_report_leaves_one_out(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    let store = read.machine.started(cx);
    assert_eq!(reason(&source(&store, cx)), Some(RESTORED_REASON));

    let report = payload(
        (55.0, read.session.timestamp()),
        (12.0, read.week.timestamp()),
    );
    let launched = launched(&read.machine, None);
    report_to(&store, &report, None, Some(launched), cx);

    assert_eq!(percents(&source(&store, cx)), [55, 12, 5]);
    assert_eq!(reason(&source(&store, cx)), Some(RESTORED_REASON));
}

/// The account, or who is signed in to it, can change while the account in use
/// is being looked up.
#[gpui::test]
async fn a_lookup_begun_before_a_change_of_account_is_discarded(cx: &mut TestAppContext) {
    for change_of_sign_in in [false, true] {
        nothing_shown(cx);
        let read = Read::new(cx);
        let launched = launched(&read.machine, None);
        let reported = parse_status_line(
            &payload(
                (55.0, read.session.timestamp()),
                (12.0, read.week.timestamp()),
            ),
            Utc::now(),
        );
        let lookup = read
            .store
            .update(cx, |store, cx| {
                store.live_lookup(&reported, &None, Some(launched.clone()), cx)
            })
            .expect("a report that changes something is looked up");
        let found = lookup.await;

        if change_of_sign_in {
            sign_in_claude_in(&read.machine.cache.claude_home, "robin@example.com", "");
            let mut model = window(WindowKind::Weekly, 7, read.week);
            model.label = Some("Fable".into());
            read.poll(Outcome::Windows(vec![model]), cx);
        } else {
            read.machine.select_work();
            read.store
                .update(cx, |store, cx| store.read_new_account(cx));
        }
        let before = read.snapshot(cx);
        read.store.update(cx, |store, cx| {
            store.apply_live_claude(reported, Some(launched), found, cx)
        });
        cx.run_until_parked();

        assert_eq!(
            read.snapshot(cx),
            before,
            "sign-in changed: {change_of_sign_in}"
        );
    }
}

#[gpui::test]
fn a_tab_of_an_account_that_is_not_selected_costs_no_lookup(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    let work = Some(read.machine.work_home.clone());
    for percent in [96.0, 97.0, 98.0] {
        read.report(
            (percent, read.session),
            (percent, read.week),
            work.clone(),
            cx,
        );
    }
    assert_eq!(read.store.read_with(cx, |store, _| store.live_lookups()), 0);
}

/// A poll of the own sign-in that answers when `answer` is sent.
fn poll_under_way(
    read: &Read,
    outcome: Outcome,
    cx: &mut TestAppContext,
) -> futures::channel::oneshot::Sender<()> {
    let part = Part::Claude {
        outcome,
        answer: None,
        home: Some(None),
        sign_in: Some(launched(&read.machine, None)),
    };
    let (answer, answered) = futures::channel::oneshot::channel::<()>();
    let parts = futures::stream::once(async move {
        answered.await.ok();
        part
    });
    read.store
        .update(cx, |store, cx| store.apply_parts(parts, cx));
    cx.run_until_parked();
    answer
}

#[gpui::test]
fn a_poll_begun_before_a_login_does_not_undo_a_report(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    let old = vec![window(WindowKind::Session, 40, read.session)];
    let answer = poll_under_way(&read, Outcome::Windows(old), cx);

    sign_in_claude_in(&read.machine.cache.claude_home, "robin@example.com", "");
    read.report((3.0, read.session), (4.0, read.week), None, cx);
    assert_eq!(percents(&read.claude(cx)), [3, 4], "the control");
    let before = read.machine.contents();

    answer.send(()).ok();
    cx.run_until_parked();

    assert_eq!(percents(&read.claude(cx)), [3, 4]);
    assert_eq!(read.machine.contents(), before);
}

/// A report that changes nothing about who is signed in leaves a poll under
/// way good.
#[gpui::test]
fn a_poll_of_the_same_sign_in_lands_after_a_report(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    let next = vec![window(WindowKind::Session, 60, read.session)];
    let answer = poll_under_way(&read, Outcome::Windows(next), cx);

    read.report((55.0, read.session), (12.0, read.week), None, cx);
    answer.send(()).ok();
    cx.run_until_parked();

    assert_eq!(percents(&read.claude(cx)), [60]);
}

/// As at a start: the first report is in before the first poll, under an
/// account of Zode's.
#[gpui::test]
fn a_first_poll_lands_after_the_first_report(cx: &mut TestAppContext) {
    let machine = Machine::new();
    machine.select_work();
    let work = Some(machine.work_home.clone());
    let store = machine.started(cx);
    let session = at(Utc::now(), 3);
    let part = Part::Claude {
        outcome: Outcome::Windows(vec![window(WindowKind::Session, 60, session)]),
        answer: None,
        home: Some(work.clone()),
        sign_in: Some(launched(&machine, work.as_deref())),
    };
    let (answer, answered) = futures::channel::oneshot::channel::<()>();
    let parts = futures::stream::once(async move {
        answered.await.ok();
        part
    });
    store.update(cx, |store, cx| store.apply_parts(parts, cx));

    let report = payload(
        (55.0, session.timestamp()),
        (12.0, at(Utc::now(), 90).timestamp()),
    );
    let launched = launched(&machine, work.as_deref());
    report_to(&store, &report, work, Some(launched), cx);
    answer.send(()).ok();
    cx.run_until_parked();

    assert_eq!(percents(&source(&store, cx)), [60]);
}

#[gpui::test]
fn windows_read_under_no_name_are_not_saved_under_a_report_s(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    let mut model = window(WindowKind::Weekly, 7, read.week);
    model.label = Some("Fable".into());
    let part = Part::Claude {
        outcome: Outcome::Windows(vec![
            window(WindowKind::Session, 40, read.session),
            window(WindowKind::Weekly, 10, read.week),
            model,
        ]),
        answer: None,
        home: Some(None),
        sign_in: None,
    };
    read.store.update(cx, |store, cx| {
        store.apply_parts(futures::stream::iter([part]), cx)
    });
    cx.run_until_parked();

    read.report((55.0, read.session), (10.0, read.week), None, cx);

    assert_eq!(percents(&read.claude(cx)), [55, 10, 7], "still shown");
    let saved: serde_json::Value = serde_json::from_str(&read.machine.contents()).unwrap();
    let saved: Vec<_> = saved["claude"]["windows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|window| window["percent"].as_u64().unwrap())
        .collect();
    assert_eq!(saved, [55]);
}

#[gpui::test]
fn a_tab_refused_for_its_sign_in_costs_one_lookup(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    let before_login = launched(&read.machine, None);
    sign_in_claude_in(&read.machine.cache.claude_home, "robin@example.com", "");
    let report = |percent, cx: &mut TestAppContext| {
        read.report_as(
            Some(before_login.clone()),
            (percent, read.session),
            (percent, read.week),
            None,
            cx,
        );
        read.store.read_with(cx, |store, _| store.live_lookups())
    };

    for percent in [96.0, 97.0, 98.0] {
        assert_eq!(report(percent, cx), 1, "{percent}");
    }

    // A poll settles who is signed in, so the tab is looked at again.
    read.poll(Outcome::Keep("asked too often".into()), cx);
    assert_eq!(report(99.0, cx), 2);
}

/// While the poll is backed off, nothing else says who is signed in.
#[gpui::test]
fn a_tab_refused_for_its_sign_in_is_heard_again_after_a_while(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    let state = read.machine.cache.claude_home.join(".claude.json");
    let before_login = launched(&read.machine, None);
    let signed_in_first = std::fs::read(&state).unwrap();
    let report = |percent, cx: &mut TestAppContext| {
        read.report_as(
            Some(before_login.clone()),
            (percent, read.session),
            (percent, read.week),
            None,
            cx,
        );
        percents(&read.claude(cx))
    };

    sign_in_claude_in(&read.machine.cache.claude_home, "robin@example.com", "");
    assert_eq!(report(96.0, cx), Vec::<u8>::new(), "another is signed in");
    std::fs::write(&state, signed_in_first).unwrap();
    assert_eq!(report(97.0, cx), Vec::<u8>::new(), "just looked");

    cx.executor()
        .advance_clock(std::time::Duration::from_secs(60));

    assert_eq!(report(98.0, cx), [98, 98]);
}

#[gpui::test]
fn a_selection_made_by_another_process_is_noticed_after_a_while(cx: &mut TestAppContext) {
    let read = Read::new(cx);
    let work = Some(read.machine.work_home.clone());
    read.machine.select_work();
    let report = |percent, cx: &mut TestAppContext| {
        read.report(
            (percent, read.session),
            (percent, read.week),
            work.clone(),
            cx,
        );
        percents(&read.claude(cx))
    };
    assert_eq!(report(96.0, cx), [40, 10, 5], "just looked");

    cx.executor()
        .advance_clock(std::time::Duration::from_secs(60));

    assert_eq!(report(97.0, cx), [97, 97]);
}
