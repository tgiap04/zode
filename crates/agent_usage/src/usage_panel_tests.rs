use agent_toolkit::accounts::{Accounts, Provider};
use chrono::{TimeDelta, Utc};
use gpui::{Entity, Focusable as _, Modifiers, Pixels, TestAppContext, VisualTestContext};
use project::AgentId;
use settings::{AgentUsageDisplay, AgentUsagePercent};
use ui::{design_metrics::overlay, prelude::*};
use zode_actions::agent::{ManageAgents, ReviewAgentUsage};

use super::{UsagePanel, changes_of};
use crate::{
    AgentUsageIndicator, AgentUsageStore, ApiSpend, Outcome, SourceState, UsageWindow, WindowKind,
    tests::{change, init_detailed, set_status_bar},
    usage_cache::UsageCache,
    usage_chips::next_midnight,
    usage_schedule::Agent,
    usage_store::{LocalAgent, tests::switch_local_usage_off},
};

const CODEX: &str = project::CODEX_AGENT_ID;

/// The panel over an indicator, and what reaches the window from it.
struct Host {
    panel: Entity<UsagePanel>,
    _indicator: Entity<AgentUsageIndicator>,
    accounts: usize,
    usage: usize,
    dismissed: usize,
    _dismiss: gpui::Subscription,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .on_action(cx.listener(|this, _: &ManageAgents, _, _| this.accounts += 1))
            .on_action(cx.listener(|this, _: &ReviewAgentUsage, _, _| this.usage += 1))
            .child(self.panel.clone())
    }
}

fn window_at(percent: u8, kind: WindowKind, minutes_ahead: i64) -> UsageWindow {
    UsageWindow {
        percent,
        resets_at: Some(Utc::now() + TimeDelta::minutes(minutes_ahead)),
        label: None,
        kind,
        short_of_full: false,
    }
}

/// Claude with two windows, the shorter one spent, and Codex with one.
fn answered(store: &mut AgentUsageStore) {
    let claude = vec![
        window_at(100, WindowKind::Session, 90),
        window_at(20, WindowKind::Weekly, 4000),
    ];
    store.apply(
        Outcome::Windows(claude.into()),
        Outcome::Windows(vec![window_at(40, WindowKind::Session, 200)].into()),
        Utc::now(),
    );
}

struct Shown<'a> {
    store: Entity<AgentUsageStore>,
    host: Entity<Host>,
    cx: &'a mut VisualTestContext,
}

fn shown(cx: &mut TestAppContext) -> Shown<'_> {
    init_detailed(cx);
    shown_over(cx, AgentUsageStore::test_for_host("Ubuntu-22.04"))
}

/// The panel over `store`, once the settings are in place.
fn shown_over(cx: &mut TestAppContext, store: AgentUsageStore) -> Shown<'_> {
    let store = cx.new(|_| store);
    let indicator_store = store.clone();
    let (host, cx) = cx.add_window_view(|window, cx| {
        let indicator = cx.new(|cx| AgentUsageIndicator::with_store(indicator_store, window, cx));
        let panel = cx.new(|cx| UsagePanel::new(indicator.downgrade(), window, cx));
        let _dismiss = cx.subscribe(&panel, |this: &mut Host, _, _: &gpui::DismissEvent, _| {
            this.dismissed += 1;
        });
        // Focus is only told of in the active window.
        window.activate_window();
        window.focus(&panel.focus_handle(cx), cx);
        Host {
            panel,
            _indicator: indicator,
            accounts: 0,
            usage: 0,
            dismissed: 0,
            _dismiss,
        }
    });
    cx.run_until_parked();
    change(&store, cx, answered);
    Shown { store, host, cx }
}

fn asked_of(store: &Entity<AgentUsageStore>, cx: &VisualTestContext) -> Vec<Vec<Agent>> {
    store.read_with(cx, |store, _| store.reads_asked())
}

impl Shown<'_> {
    fn click(&mut self, selector: &'static str) {
        let bounds = self
            .cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is not drawn"));
        self.cx
            .simulate_click(bounds.center(), Modifiers::default());
        self.cx.run_until_parked();
    }

    fn drawn(&mut self, selector: &'static str) -> bool {
        self.cx.debug_bounds(selector).is_some()
    }

    fn press(&mut self, action: impl gpui::Action) {
        self.cx.dispatch_action(action);
        self.cx.run_until_parked();
    }

    /// Presses the options menu's own padding, which gives it the focus as
    /// the frames after its opening do; a test draws none of those.
    fn focus_options_menu(&mut self) {
        let bounds = self
            .cx
            .debug_bounds("usage-options-menu")
            .expect("the menu is drawn");
        self.cx.simulate_click(
            bounds.origin + gpui::point(px(3.), px(3.)),
            Modifiers::default(),
        );
        self.cx.run_until_parked();
    }

    /// Accounts opened, usage pages opened and times the panel closed itself.
    fn reached(&mut self) -> (usize, usize, usize) {
        self.host.read_with(self.cx, |host, _| {
            (host.accounts, host.usage, host.dismissed)
        })
    }
}

#[gpui::test]
fn the_panel_lists_a_row_for_each_agent_on_the_bar(cx: &mut TestAppContext) {
    let mut panel = shown(cx);

    for selector in [
        "usage-row-claude-acp",
        "usage-row-codex-acp",
        "usage-meter-claude-acp-0",
        "usage-meter-claude-acp-1",
        "usage-meter-codex-acp-0",
        "usage-panel-refresh",
        "usage-panel-options",
        "usage-panel-details",
        "usage-panel-accounts",
    ] {
        assert!(panel.drawn(selector), "{selector}");
    }

    set_status_bar(panel.cx, |status_bar| {
        status_bar.codex_usage_button = Some(false)
    });
    panel.cx.run_until_parked();
    assert!(!panel.drawn("usage-row-codex-acp"), "switched off");
}

#[gpui::test]
fn the_panel_is_as_wide_as_the_design_unless_the_window_is_narrower(cx: &mut TestAppContext) {
    let panel = shown(cx);
    let width = |cx: &mut VisualTestContext| -> Pixels {
        cx.debug_bounds("usage-panel")
            .expect("the panel is drawn")
            .size
            .width
    };
    assert_eq!(width(panel.cx), px(440.));

    panel.cx.simulate_resize(gpui::size(px(400.), px(600.)));
    panel.cx.run_until_parked();
    assert_eq!(width(panel.cx), px(384.));
}

#[gpui::test]
fn the_footer_opens_the_manager_s_pages_and_closes_the_panel(cx: &mut TestAppContext) {
    let mut panel = shown(cx);

    panel.click("usage-panel-details");
    assert_eq!(panel.reached(), (0, 1, 1));

    panel.click("usage-panel-accounts");
    assert_eq!(panel.reached(), (1, 1, 2));
}

#[gpui::test]
fn the_options_menu_writes_the_two_settings_and_stays_open(cx: &mut TestAppContext) {
    let fs = fs::FakeFs::new(cx.executor());
    cx.update(|cx| <dyn fs::Fs>::set_global(fs.clone(), cx));
    let mut panel = shown(cx);
    let written = |fs: &std::sync::Arc<fs::FakeFs>, cx: &mut VisualTestContext| {
        let fs: std::sync::Arc<dyn fs::Fs> = fs.clone();
        cx.foreground_executor()
            .block_test(fs.load(paths::settings_file()))
            .unwrap_or_default()
    };

    panel.click("usage-panel-options");
    assert!(panel.drawn("usage-options-menu"));

    panel.click("usage-option-compact");
    panel.click("usage-option-left");

    let file = written(&fs, panel.cx);
    assert!(
        file.contains("\"agent_usage_display\": \"compact\""),
        "{file}"
    );
    assert!(
        file.contains("\"agent_usage_percent\": \"remaining\""),
        "{file}"
    );
    assert!(panel.drawn("usage-options-menu"), "it stays open");
    assert_eq!(panel.reached(), (0, 0, 0), "and so does the panel");

    panel.focus_options_menu();
    assert_eq!(
        panel.reached(),
        (0, 0, 0),
        "the focus moved within the panel"
    );
    panel.press(menu::Cancel);
    assert!(!panel.drawn("usage-options-menu"));
    assert_eq!(
        panel.reached(),
        (0, 0, 0),
        "one Escape closes the menu alone"
    );
}

#[gpui::test]
fn the_options_menu_is_chosen_from_by_keyboard(cx: &mut TestAppContext) {
    let fs = fs::FakeFs::new(cx.executor());
    cx.update(|cx| <dyn fs::Fs>::set_global(fs.clone(), cx));
    let mut panel = shown(cx);

    // Refresh, then Options.
    panel.press(menu::SelectNext);
    panel.press(menu::SelectNext);
    panel.press(menu::Confirm);
    assert!(panel.drawn("usage-options-menu"));
    panel.focus_options_menu();

    panel.press(menu::SelectNext);
    panel.press(menu::SelectNext);
    panel.press(menu::Confirm);

    let fs: std::sync::Arc<dyn fs::Fs> = fs;
    let file = panel
        .cx
        .foreground_executor()
        .block_test(fs.load(paths::settings_file()))
        .unwrap_or_default();
    assert!(
        file.contains("\"agent_usage_display\": \"compact\""),
        "{file}"
    );
}

#[gpui::test]
fn the_header_refresh_reads_everything_and_the_panel_stays(cx: &mut TestAppContext) {
    let mut panel = shown(cx);
    let before = asked_of(&panel.store, panel.cx).len();

    panel.click("usage-panel-refresh");

    let reads = asked_of(&panel.store, panel.cx);
    assert_eq!(reads.len(), before + 1);
    assert_eq!(reads.last().map(Vec::len), Some(2));
    assert_eq!(panel.reached(), (0, 0, 0));
}

/// Claude's session window is spent, so its row offers a refresh; Codex's has
/// room, so it offers none.
#[gpui::test]
fn a_row_s_refresh_reads_its_agent_alone(cx: &mut TestAppContext) {
    let mut panel = shown(cx);
    assert!(panel.drawn("usage-row-refresh-claude-acp"));
    assert!(!panel.drawn("usage-row-refresh-codex-acp"));
    let before = asked_of(&panel.store, panel.cx).len();

    panel.click("usage-row-refresh-claude-acp");

    let reads = asked_of(&panel.store, panel.cx);
    assert_eq!(reads.len(), before + 1);
    assert_eq!(reads.last().map(Vec::len), Some(1));
    assert_eq!(panel.reached(), (0, 0, 0), "the row was not pressed");
}

#[gpui::test]
fn a_row_being_read_for_a_person_pulses(cx: &mut TestAppContext) {
    let mut panel = shown(cx);
    assert!(!panel.drawn("usage-row-pulsing-claude-acp"));

    change(&panel.store, panel.cx, |store| {
        store.begin_test_read(vec![Agent::Claude])
    });

    assert!(panel.drawn("usage-row-pulsing-claude-acp"));
    assert!(!panel.drawn("usage-row-pulsing-codex-acp"));
}

#[gpui::test]
fn a_signed_out_row_opens_the_accounts_page(cx: &mut TestAppContext) {
    let mut panel = shown(cx);
    change(&panel.store, panel.cx, |store| {
        store.apply(
            Outcome::Windows(vec![window_at(4, WindowKind::Session, 90)].into()),
            Outcome::Clear(crate::Failure::new(
                crate::FailureKind::MissingCredentials,
                "no sign-in",
            )),
            Utc::now(),
        )
    });
    // With nothing saved and nothing to say why, a signed-out agent has no chip.
    let indicator = panel
        .host
        .read_with(panel.cx, |host, _| host._indicator.clone());
    indicator.update(panel.cx, |indicator, cx| {
        indicator.saved_accounts = vec![AgentId::new(CODEX.to_string())];
        cx.notify();
    });
    panel.cx.run_until_parked();

    assert!(panel.drawn("usage-row-sign-in-codex-acp"));
    panel.click("usage-row-claude-acp");
    assert_eq!(panel.reached(), (0, 0, 0), "nothing opens from a row yet");

    panel.click("usage-row-codex-acp");
    assert_eq!(panel.reached(), (1, 0, 1));
}

#[gpui::test]
fn the_arrows_walk_the_panel_and_enter_presses(cx: &mut TestAppContext) {
    let mut panel = shown(cx);
    // Refresh, Options, the first row, the second.
    for _ in 0..3 {
        panel.press(menu::SelectNext);
    }
    assert!(panel.drawn("usage-row-selected-claude-acp"));
    panel.press(menu::SelectNext);
    assert!(panel.drawn("usage-row-selected-codex-acp"));
    assert!(!panel.drawn("usage-row-selected-claude-acp"));

    // Past the last one stays on it.
    for _ in 0..5 {
        panel.press(menu::SelectNext);
    }
    panel.press(menu::Confirm);
    assert_eq!(panel.reached(), (1, 0, 1), "Manage Accounts");

    panel.press(menu::SelectPrevious);
    panel.press(menu::Confirm);
    assert_eq!(panel.reached(), (1, 1, 2), "Usage details");

    panel.press(menu::Cancel);
    assert_eq!(panel.reached(), (1, 1, 3));
}

#[gpui::test]
fn focus_leaving_the_panel_closes_it(cx: &mut TestAppContext) {
    let mut panel = shown(cx);
    panel.cx.update(|window, cx| {
        let elsewhere = cx.focus_handle();
        window.focus(&elsewhere, cx);
    });
    panel.cx.run_until_parked();

    assert_eq!(panel.reached(), (0, 0, 1));
}

#[gpui::test]
fn the_rows_follow_both_settings(cx: &mut TestAppContext) {
    let mut panel = shown(cx);
    set_status_bar(panel.cx, |status_bar| {
        status_bar.agent_usage_display = Some(AgentUsageDisplay::Compact);
        status_bar.agent_usage_percent = Some(AgentUsagePercent::Remaining);
    });
    panel.cx.run_until_parked();

    assert!(!panel.drawn("usage-meter-claude-acp-0"));
    assert!(panel.drawn("usage-row-reset-claude-acp"));
}

/// Orca's row control spins whenever its agent is being read.
#[gpui::test]
fn a_row_spins_for_a_read_nobody_asked_for(cx: &mut TestAppContext) {
    let panel = shown(cx);
    let mut panel = panel;
    assert!(!panel.drawn("usage-row-spinning-claude-acp"));

    change(&panel.store, panel.cx, |store| {
        store.begin_test_background_read(vec![Agent::Claude])
    });
    panel.cx.run_until_parked();

    assert!(panel.drawn("usage-row-spinning-claude-acp"));
    assert!(
        !panel.drawn("usage-row-pulsing-claude-acp"),
        "nothing pulses"
    );
}

#[gpui::test]
fn the_arrows_bring_the_selected_row_into_view(cx: &mut TestAppContext) {
    let mut panel = shown(cx);
    change(&panel.store, panel.cx, |store| {
        for agent in LocalAgent::ALL {
            let windows = vec![window_at(10, WindowKind::Session, 90)];
            store.apply_local(agent, Outcome::Windows(windows.into()), Utc::now());
        }
    });
    panel.cx.simulate_resize(gpui::size(px(600.), px(300.)));
    panel.cx.run_until_parked();

    // Refresh, the options menu, then the rows.
    for _ in 0..8 {
        panel.press(menu::SelectNext);
    }

    let rows = panel
        .cx
        .debug_bounds("usage-panel-rows")
        .expect("the rows are drawn");
    let selected = panel.host.read_with(panel.cx, |host, cx| {
        host.panel.read(cx).selected_row_selector()
    });
    let selected = panel
        .cx
        .debug_bounds(selected.expect("a row is selected"))
        .expect("the selected row is drawn");
    assert!(
        selected.top() >= rows.top() - px(1.) && selected.bottom() <= rows.bottom() + px(1.),
        "{selected:?} within {rows:?}"
    );
}

#[test]
fn an_open_panel_is_drawn_again_at_midnight_where_today_s_spend_is_shown() {
    let now = Utc::now();
    let agent = AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string());
    let mut source = SourceState::new(agent);
    assert!(changes_of(std::slice::from_ref(&source), now).is_empty());

    source.api_spend = Some(ApiSpend::of(
        &Default::default(),
        crate::api_spend::day_of(now, &chrono::Local),
    ));
    assert_eq!(changes_of(&[source], now), [next_midnight(now)]);
}

#[gpui::test]
fn a_row_opens_its_detail_beside_the_list(cx: &mut TestAppContext) {
    let mut panel = shown(cx);
    assert!(!panel.drawn("usage-detail"));

    panel.click("usage-row-codex-acp");

    assert!(panel.drawn("usage-detail"));
    // Accounts are of this machine, and this panel is a host's.
    assert!(!panel.drawn("usage-account-list"));
    assert_eq!(panel.reached(), (0, 0, 0), "the panel stays open");
}

#[gpui::test]
fn clicking_an_account_puts_it_in_use(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().expect("a temp dir");
    let cache = UsageCache::under(directory.path());
    let added = agent_toolkit::store::update(&cache.accounts_file, |known: &mut Accounts| {
        known.add(Provider::Claude, "work");
        Ok(())
    })
    .expect("the list is saved");
    let id = added.accounts[0].id.clone();
    let home =
        agent_toolkit::accounts::home(&cache.accounts_root, &added.accounts[0]).expect("a home");
    std::fs::create_dir_all(&home).expect("a temp dir");
    std::fs::write(
        home.join(".claude.json"),
        r#"{"oauthAccount":{"emailAddress":"work@made-up.example"}}"#,
    )
    .expect("a temp file");
    // Signed in, under a made-up token.
    std::fs::write(
        home.join(".credentials.json"),
        r#"{"claudeAiOauth":{"accessToken":"made-up-token","subscriptionType":"max"}}"#,
    )
    .expect("a temp file");
    cx.update(|cx| cx.set_http_client(http_client::FakeHttpClient::with_404_response()));

    let accounts_file = cache.accounts_file.clone();
    // The sign-in files are read on real threads.
    cx.executor().allow_parking();
    init_detailed(cx);
    // Before the window is activated, which reads what is shown.
    switch_local_usage_off(cx);
    let mut panel = shown_over(cx, AgentUsageStore::test_with_cache(cache));
    panel.click("usage-row-claude-acp");
    assert!(panel.drawn("usage-account-list"));

    panel.click("usage-account-work");

    let known: Accounts = agent_toolkit::store::load(&accounts_file).expect("the saved list");
    assert_eq!(known.selected.get(&Provider::Claude), Some(&id));
    assert!(panel.drawn("usage-detail"), "the detail stays open");
}

#[path = "usage_panel_keys_tests.rs"]
mod keys;

/// The panel over a Codex account at its limit with two resets.
fn with_a_reset(cx: &mut TestAppContext) -> (tempfile::TempDir, Shown<'_>) {
    init_detailed(cx);
    switch_local_usage_off(cx);
    let directory = tempfile::tempdir().expect("a temp dir");
    let mut store = AgentUsageStore::test_with_cache(UsageCache::under(directory.path()));
    cx.update(|cx| store.follow_test_clock(cx));
    let panel = shown_over(cx, store);
    change(&panel.store, panel.cx, |store| {
        store.plant_reset(directory.path()).expect("a temp file")
    });
    panel.cx.run_until_parked();
    (directory, panel)
}

#[gpui::test]
fn a_spent_row_with_a_reset_offers_it_and_asks_before_it_is_used(cx: &mut TestAppContext) {
    let (_directory, mut panel) = with_a_reset(cx);
    assert!(panel.drawn("usage-row-use-reset-codex-acp"));
    assert!(
        !panel.drawn("usage-row-use-reset-claude-acp"),
        "it has none"
    );

    panel.click("usage-row-use-reset-codex-acp");
    assert!(panel.cx.has_pending_prompt());
    assert!(!panel.drawn("usage-detail"), "the row was not pressed");
    panel.cx.simulate_prompt_answer("Cancel");
    panel.cx.run_until_parked();
    assert!(!panel.cx.has_pending_prompt());
    assert!(
        panel.drawn("usage-row-use-reset-codex-acp"),
        "to be asked again"
    );
}

#[gpui::test]
fn a_compact_row_has_its_reset_too(cx: &mut TestAppContext) {
    let (_directory, mut panel) = with_a_reset(cx);
    set_status_bar(panel.cx, |status_bar| {
        status_bar.agent_usage_display = Some(AgentUsageDisplay::Compact)
    });
    panel.cx.run_until_parked();
    assert!(panel.drawn("usage-row-use-reset-codex-acp"));
}

#[gpui::test]
fn the_open_card_says_how_many_resets_are_left_and_offers_one(cx: &mut TestAppContext) {
    let (_directory, mut panel) = with_a_reset(cx);
    panel.click("usage-row-codex-acp");
    assert!(panel.drawn("usage-detail-resets"));
    assert!(panel.drawn("usage-detail-use-reset"));

    // Reachable by the keys: into the card, then down to it.
    // Refresh, options, Claude, Codex.
    for _ in 0..4 {
        panel.press(menu::SelectNext);
    }
    panel.press(menu::SelectChild);
    for _ in 0..4 {
        if panel.drawn("usage-detail-at-use-reset") {
            break;
        }
        panel.press(menu::SelectNext);
    }
    assert!(panel.drawn("usage-detail-at-use-reset"));
    panel.press(menu::Confirm);
    assert!(panel.cx.has_pending_prompt());
    panel.cx.simulate_prompt_answer("Cancel");
}

#[test]
fn the_rows_change_when_a_reset_lapses() {
    let now = Utc::now();
    let mut source = SourceState::new(AgentId::new(CODEX));
    let at = now + TimeDelta::days(2);
    source.resets = Some(crate::Resets::Codex(crate::ResetCredits {
        count: 1,
        next_expires_at: Some(at),
    }));
    assert_eq!(changes_of(&[source], now), [at]);
}

/// A flex row drops its gaps where a child takes the room left with an auto
/// margin, which draws the name against the icon and the numbers short of the edge.
#[gpui::test]
fn a_row_keeps_its_gaps_and_ends_at_its_edge(cx: &mut TestAppContext) {
    let (_directory, panel) = with_a_reset(cx);
    for display in [AgentUsageDisplay::Compact, AgentUsageDisplay::Detailed] {
        set_status_bar(panel.cx, |status_bar| {
            status_bar.agent_usage_display = Some(display)
        });
        panel.cx.run_until_parked();
        let rem = panel.cx.update(|window, _| window.rem_size());
        let gap = rems_from_px(overlay::USAGE_PANEL_ROW_GAP).to_pixels(rem);
        let padding = rems_from_px(overlay::USAGE_PANEL_ROW_PADDING_X).to_pixels(rem);
        let mut at = |selector: &'static str| {
            panel
                .cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} is not drawn, {display:?}"))
        };
        let near = |one: gpui::Pixels, other: gpui::Pixels| (one - other).abs() <= px(1.);

        let row = at("usage-row-codex-acp");
        let icon = at("usage-row-icon-codex-acp");
        let name = at("usage-row-name-codex-acp");
        let reset = at("usage-row-use-reset-codex-acp");
        assert!(near(icon.right() + gap, name.left()), "{display:?}");
        let end = if display == AgentUsageDisplay::Compact {
            let numbers = at("usage-row-numbers-codex-acp");
            assert!(near(reset.right() + gap, numbers.left()));
            numbers
        } else {
            reset
        };
        assert!(near(end.right() + padding, row.right()), "{display:?}");
    }
}
