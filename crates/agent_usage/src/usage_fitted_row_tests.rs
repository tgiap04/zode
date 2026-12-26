use chrono::Utc;
use gpui::{Entity, Modifiers, MouseButton, Pixels, TestAppContext, VisualTestContext, size};
use ui::prelude::*;

use crate::{
    AgentUsageIndicator, Outcome, UsageWindow, WindowKind,
    tests::{change, init_detailed, set_status_bar},
    usage_store::AgentUsageStore,
};

/// The status bar's own arrangement, from `workspace::StatusBar`: a left group
/// that may shrink, the free space and a right group that does not.
struct Bar {
    indicator: Entity<AgentUsageIndicator>,
}

impl Render for Bar {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .w_full()
            .h(px(28.))
            .gap(px(8.))
            .child(
                h_flex()
                    .gap(px(8.))
                    .min_w_0()
                    .overflow_x_hidden()
                    // A neighbour that could shrink, so that who gives way shows.
                    .child(
                        div()
                            .debug_selector(|| "neighbour".to_string())
                            .w(px(80.))
                            .min_w_0()
                            .h(px(10.)),
                    )
                    .child(self.indicator.clone()),
            )
            .child(div().flex_1().min_w(px(24.)))
            .child(
                h_flex().flex_shrink_0().child(
                    div()
                        .debug_selector(|| "right-items".to_string())
                        .w(px(100.))
                        .h(px(10.)),
                ),
            )
    }
}

fn in_a_bar(
    store: &Entity<AgentUsageStore>,
    cx: &mut TestAppContext,
) -> (Entity<AgentUsageIndicator>, VisualTestContext) {
    let store = store.clone();
    let (bar, cx) = cx.add_window_view(move |window, cx| Bar {
        indicator: cx.new(|cx| AgentUsageIndicator::with_store(store, window, cx)),
    });
    cx.run_until_parked();
    let indicator = bar.read_with(cx, |bar, _| bar.indicator.clone());
    (indicator, cx.clone())
}

fn resize(cx: &mut VisualTestContext, width: f32) {
    cx.simulate_resize(size(px(width), px(200.)));
    cx.run_until_parked();
}

fn window_of(percent: u8, kind: WindowKind, label: Option<&'static str>) -> UsageWindow {
    UsageWindow {
        percent,
        resets_at: None,
        label: label.map(Into::into),
        kind,
        short_of_full: false,
    }
}

/// Codex is listed first, at 50 %; Claude is the urgent one, by its scoped week
/// alone.
fn two_agents(cx: &mut TestAppContext) -> Entity<AgentUsageStore> {
    let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
    store.update(cx, |store, _| {
        store.apply(
            Outcome::Windows(
                vec![
                    window_of(10, WindowKind::Session, None),
                    window_of(20, WindowKind::Weekly, None),
                    window_of(95, WindowKind::Weekly, Some("Fable")),
                ]
                .into(),
            ),
            Outcome::Windows(
                vec![
                    window_of(50, WindowKind::Session, None),
                    window_of(40, WindowKind::Weekly, None),
                ]
                .into(),
            ),
            Utc::now(),
        )
    });
    store
}

/// What of the row is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Row {
    bar: bool,
    claude: Option<Pixels>,
    codex: Option<Pixels>,
    folded: Option<usize>,
}

fn row(cx: &mut VisualTestContext) -> Row {
    let mut width = |selector| cx.debug_bounds(selector).map(|bounds| bounds.size.width);
    let claude = width("agent-usage-chip-claude-acp");
    let codex = width("agent-usage-chip-codex-acp");
    let bar = width("agent-usage-bar-claude-acp").is_some();
    let folded = [(1, "agent-usage-more-1"), (2, "agent-usage-more-2")]
        .into_iter()
        .find_map(|(count, selector)| width(selector).map(|_| count));
    Row {
        bar,
        claude,
        codex,
        folded,
    }
}

/// Every row drawn as the window narrows, each once, widest first.
fn forms(cx: &mut VisualTestContext) -> Vec<Row> {
    let mut forms: Vec<Row> = Vec::new();
    for step in 0..=330 {
        resize(cx, 900. - 2. * step as f32);
        let drawn = row(cx);
        if forms.last() != Some(&drawn) {
            forms.push(drawn);
        }
    }
    forms
}

#[gpui::test]
fn a_narrowing_bar_loses_the_mini_bars_then_the_words_and_then_folds_calm_agents(
    cx: &mut TestAppContext,
) {
    init_detailed(cx);
    let store = two_agents(cx);
    let (_indicator, mut cx) = in_a_bar(&store, cx);
    let forms = forms(&mut cx);
    let [full, no_bar, headline, one_folded, all_folded] = forms[..] else {
        panic!("five forms, got {forms:#?}");
    };
    assert!(full.bar && full.claude.is_some() && full.codex.is_some());
    assert_eq!(full.folded, None);
    assert!(!no_bar.bar && no_bar.folded.is_none());
    assert!(no_bar.claude < full.claude && no_bar.codex < full.codex);
    assert!(headline.claude < no_bar.claude && headline.codex < no_bar.codex);
    assert_eq!(headline.folded, None);
    // Codex is listed first and is calm, so it goes before the urgent Claude.
    assert_eq!(
        one_folded,
        Row {
            codex: None,
            folded: Some(1),
            ..headline
        }
    );
    assert_eq!(
        all_folded,
        Row {
            claude: None,
            codex: None,
            folded: Some(2),
            bar: false,
        }
    );
}

#[gpui::test]
fn one_width_gives_one_row_however_it_was_reached(cx: &mut TestAppContext) {
    init_detailed(cx);
    let store = two_agents(cx);
    let (_indicator, mut cx) = in_a_bar(&store, cx);
    let widths: Vec<f32> = (0..=64).map(|step| 900. - 10. * step as f32).collect();
    let mut narrowing = Vec::new();
    for width in &widths {
        resize(&mut cx, *width);
        narrowing.push((row(&mut cx), cx.debug_bounds("agent-usage-trigger")));
    }
    for (width, expected) in widths.iter().zip(&narrowing).rev() {
        resize(&mut cx, *width);
        let widened = (row(&mut cx), cx.debug_bounds("agent-usage-trigger"));
        assert_eq!(&widened, expected, "at {width}");
        change(&store, &mut cx, |_| {});
        let again = (row(&mut cx), cx.debug_bounds("agent-usage-trigger"));
        assert_eq!(&again, expected, "drawn again at {width}");
    }
}

#[gpui::test]
fn the_usage_item_gives_way_first_and_never_covers_the_right_hand_items(cx: &mut TestAppContext) {
    init_detailed(cx);
    let store = two_agents(cx);
    let (_indicator, mut cx) = in_a_bar(&store, cx);
    // The right items, the free space's least, the gaps, the neighbour and the
    // usage item at its floor.
    let floor_reached = 100. + 24. + 8. + 8. + 8. + 80. + 64.;
    for step in 0..=((900. - floor_reached) as u32 / 4) {
        let width = 900. - 4. * step as f32;
        resize(&mut cx, width);
        let mut bounds = |selector| cx.debug_bounds(selector).expect(selector);
        let right = bounds("right-items");
        let refresh = bounds("agent-usage-refresh");
        let neighbour = bounds("neighbour");
        assert!(
            refresh.right() <= right.left(),
            "at {width}: {refresh:?} {right:?}"
        );
        assert!(
            neighbour.size.width >= px(79.),
            "at {width} the neighbour gave way: {neighbour:?}"
        );
    }
}

/// Once it is down to 64 px the item shrinks no more, and its neighbours do.
#[gpui::test]
fn the_usage_item_never_goes_under_its_floor(cx: &mut TestAppContext) {
    init_detailed(cx);
    let store = two_agents(cx);
    let (_indicator, mut cx) = in_a_bar(&store, cx);
    resize(&mut cx, 270.);
    let neighbour = cx.debug_bounds("neighbour").expect("the neighbour");
    // 270 less the right items, the free space and three gaps, one more gap
    // and the item's 64.
    let left_over = 270. - 100. - 24. - 8. - 8. - 8. - 64.;
    assert!(
        (f32::from(neighbour.size.width) - left_over).abs() <= 1.,
        "{neighbour:?}, expected {left_over}"
    );
}

#[gpui::test]
fn a_press_on_the_plus_n_opens_the_panel(cx: &mut TestAppContext) {
    init_detailed(cx);
    let store = two_agents(cx);
    let (indicator, mut cx) = in_a_bar(&store, cx);
    resize(&mut cx, 260.);
    let pill = cx.debug_bounds("agent-usage-more-2").expect("both folded");
    assert_eq!(pill.size.height, px(16.));
    let panel = indicator.read_with(&cx, |indicator, _| indicator.panel_handle());
    assert!(!panel.is_deployed());
    cx.simulate_click(pill.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(panel.is_deployed());
}

#[gpui::test]
fn a_right_press_on_a_chip_opens_the_toggles(cx: &mut TestAppContext) {
    init_detailed(cx);
    let store = two_agents(cx);
    let (indicator, mut cx) = in_a_bar(&store, cx);
    resize(&mut cx, 900.);
    let chip = cx
        .debug_bounds("agent-usage-chip-codex-acp")
        .expect("a chip");
    cx.simulate_mouse_down(chip.center(), MouseButton::Right, Modifiers::default());
    cx.simulate_mouse_up(chip.center(), MouseButton::Right, Modifiers::default());
    cx.run_until_parked();
    let label = crate::status_bar_items::TOGGLEABLE_ITEMS[0].label;
    let selector = format!("MENU_ITEM-{label}").leak();
    assert!(cx.debug_bounds(selector).is_some());
    let panel = indicator.read_with(&cx, |indicator, _| indicator.panel_handle());
    assert!(!panel.is_deployed(), "the left press's panel stays shut");
}

/// Several agents are shown or hidden in one go: the menu stays through each
/// choice, the one that empties the bar included, until a press outside it.
#[gpui::test]
async fn the_toggles_stay_open_until_a_press_outside(cx: &mut TestAppContext) {
    init_detailed(cx);
    let fs = fs::FakeFs::new(cx.executor());
    cx.update(|cx| <dyn fs::Fs>::set_global(fs, cx));
    let store = two_agents(cx);
    let (_indicator, mut cx) = in_a_bar(&store, cx);
    cx.simulate_resize(size(px(900.), px(800.)));
    cx.run_until_parked();
    let chip = cx
        .debug_bounds("agent-usage-chip-codex-acp")
        .expect("a chip");
    cx.simulate_mouse_down(chip.center(), MouseButton::Right, Modifiers::default());
    cx.simulate_mouse_up(chip.center(), MouseButton::Right, Modifiers::default());
    cx.run_until_parked();

    let [claude, codex] = [0, 1].map(|index| -> &'static str {
        let label = crate::status_bar_items::TOGGLEABLE_ITEMS[index].label;
        format!("MENU_ITEM-{label}").leak()
    });
    let press = |selector: &'static str, cx: &mut VisualTestContext| {
        let item = cx.debug_bounds(selector).expect("the toggles are open");
        cx.simulate_click(item.center(), Modifiers::default());
        cx.run_until_parked();
    };
    let on_the_bar = |cx: &mut VisualTestContext| {
        ["agent-usage-chip-claude-acp", "agent-usage-chip-codex-acp"]
            .map(|selector| cx.debug_bounds(selector).is_some())
    };

    press(claude, &mut cx);
    assert_eq!(on_the_bar(&mut cx), [false, true]);
    press(codex, &mut cx);
    assert_eq!(on_the_bar(&mut cx), [false, false]);
    press(claude, &mut cx);
    assert_eq!(on_the_bar(&mut cx), [true, false]);

    let open = cx.debug_bounds(claude).expect("the toggles are open");
    let outside = gpui::point(px(890.), px(790.));
    assert!(!open.contains(&outside));
    cx.simulate_click(outside, Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds(claude).is_none(), "the toggles are shut");
}

/// The setting is written after the press, so a tick read at the press is old.
#[gpui::test]
fn the_ticks_of_open_toggles_follow_the_settings(cx: &mut TestAppContext) {
    init_detailed(cx);
    let store = two_agents(cx);
    let (_indicator, mut cx) = in_a_bar(&store, cx);
    let menu = cx.update(|window, cx| AgentUsageIndicator::build_toggle_menu(window, cx));
    cx.run_until_parked();
    let label = crate::status_bar_items::TOGGLEABLE_ITEMS[0].label;
    let ticked =
        |cx: &mut VisualTestContext| menu.read_with(cx, |menu, _| menu.entry_toggled(label));

    assert_eq!(ticked(&mut cx), Some(true));
    for shown in [false, true] {
        set_status_bar(&mut cx, |status_bar| {
            status_bar.claude_usage_button = Some(shown);
        });
        cx.run_until_parked();
        assert_eq!(ticked(&mut cx), Some(shown));
    }
}

/// A template may be any length and hold line breaks.
#[gpui::test]
fn the_row_stays_one_line_and_in_its_place_whatever_a_chip_says(cx: &mut TestAppContext) {
    init_detailed(cx);
    let store = two_agents(cx);
    let (_indicator, mut cx) = in_a_bar(&store, cx);
    resize(&mut cx, 900.);
    let plain = cx
        .debug_bounds("agent-usage-chip-codex-acp")
        .expect("a chip");
    for template in [
        "{provider}\nsecond line".to_string(),
        "{provider} a very long template ".repeat(40),
    ] {
        set_status_bar(&mut cx, |status_bar| {
            status_bar.agent_usage_format = Some(template.clone());
        });
        change(&store, &mut cx, |_| {});
        let right = cx.debug_bounds("right-items").expect("the right items");
        let refresh = cx.debug_bounds("agent-usage-refresh").expect("refresh");
        assert!(refresh.right() <= right.left(), "{refresh:?} {right:?}");
        if let Some(chip) = cx.debug_bounds("agent-usage-chip-codex-acp") {
            assert_eq!(chip.size.height, plain.size.height);
        } else {
            assert!(row(&mut cx).folded.is_some(), "too long to show is folded");
        }
    }
}

/// A sign-in that bills an API key and has no spend figure is on the bar only
/// where another account is saved for its agent.
#[gpui::test]
fn a_saved_account_keeps_a_key_billed_agent_on_the_bar(cx: &mut TestAppContext) {
    init_detailed(cx);
    let store = cx.new(|_| AgentUsageStore::test_for_host("Ubuntu-22.04"));
    let (indicator, mut cx) = in_a_bar(&store, cx);
    change(&store, &mut cx, |store| {
        store.apply(
            Outcome::from_claude(Err(crate::claude::Unavailable::RuntimeOverride), None),
            Outcome::Windows(vec![window_of(50, WindowKind::Session, None)].into()),
            Utc::now(),
        )
    });
    assert!(cx.debug_bounds("agent-usage-dash-claude-acp").is_none());

    indicator.update(&mut cx, |indicator, cx| {
        indicator.saved_accounts = vec![project::AgentId::new(
            project::CLAUDE_CODE_AGENT_ID.to_string(),
        )];
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("agent-usage-dash-claude-acp").is_some());
}

/// A window at a scale other than two may give up to one device pixel less
/// than was asked for.
#[test]
fn the_width_asked_for_survives_the_loss_of_a_device_pixel() {
    let (around, row) = (20., 100.);
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let granted = super::wanted_width(around, row) - 1. / scale;
        assert!(
            super::room_in(granted, around) >= row,
            "the row does not fit at scale {scale}"
        );
    }
}

#[gpui::test]
fn a_draw_of_a_wide_bar_builds_the_chips_once(cx: &mut TestAppContext) {
    init_detailed(cx);
    let store = two_agents(cx);
    let (indicator, mut cx) = in_a_bar(&store, cx);
    resize(&mut cx, 1200.);
    let counts = |cx: &mut VisualTestContext| {
        (
            indicator.read_with(cx, |indicator, _| indicator.draws),
            crate::usage_chips::LISTS_BUILT.with(|built| built.get()),
        )
    };
    let (draws, built) = counts(&mut cx);
    change(&store, &mut cx, |_| {});
    let (draws_after, built_after) = counts(&mut cx);
    assert!(draws_after > draws);
    assert_eq!(built_after - built, draws_after - draws);
}
