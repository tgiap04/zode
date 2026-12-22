//! The panel behind the status bar's usage figures.
//!
//! ```text
//! ┌─ Usage ────────── all agents  ⟳ ─┐
//! │ ┌─Detailed─┐ ┌ Compact ┐        │
//! ├──────────────────────────────────┤
//! │ ✳ Claude   Resets in 2h 58m   ⌄ │
//! │   Session (5h)              11% │
//! │   ▬▬▭▭▭▭▭▭▭▭▭▭▭▭▭▭▭▭▭▭▭▭▭▭▭▭▭▭▭▭ │
//! │   resets 21/08 12:00            │
//! │ ◎ Codex                       ⌄ │
//! │   not installed · No windows…   │
//! └──────────────────────────────────┘
//! ```
//!
//! Detailed draws a meter per window in each card; Compact draws one line of text.
//! The same `status_bar.agent_usage_display` setting drives the status bar.
//!
//! The panel and the status bar draw the same state, and the panel holds no copy
//! of it: it reads through a weak handle on the indicator. Two copies would
//! disagree the first time a poll landed between one render and the other, and
//! that disagreement would look like a bug in the numbers rather than in the
//! plumbing.
//!
//! What the panel says that the bar cannot: **why an agent is silent.** The bar
//! hides a source with nothing to report, which is right for a bar — but it means
//! the one question a user opens this panel to ask ("where did Codex go?") is
//! exactly the question the bar refuses to answer.

use std::collections::HashSet;

use chrono::{DateTime, FixedOffset, Local, Utc};
use gpui::{
    DismissEvent, EventEmitter, FocusHandle, Focusable, FontWeight, Subscription, WeakEntity,
    prelude::FluentBuilder as _,
};
use project::AgentId;
use settings::AgentUsageDisplay;
use ui::{
    Disclosure, ToggleButtonGroup, ToggleButtonGroupStyle, ToggleButtonSimple, Tooltip, prelude::*,
};
use workspace::{StatusBarSettings, item::Settings as _};

use crate::{
    AgentUsageIndicator, REFRESH_ICON, SourceState, UsageWindow, agent_display_name, agent_icon,
    agent_short_name, format_countdown, most_constrained, usage_is_shown,
};

/// The design's panel metrics: card radius, card and panel padding, bar height.
const CARD_RADIUS: f32 = 10.;
const CARD_PADDING_X: f32 = 12.;
const CARD_PADDING_Y: f32 = 10.;
const CARD_GAP: f32 = 8.;
const SILENT_CARD_GAP: f32 = 4.;
const METER_GAP: f32 = 4.;
const PANEL_PADDING: f32 = 10.;
const PANEL_GAP: f32 = 10.;
const METER_HEIGHT: f32 = 5.;
const METER_RADIUS: f32 = 3.;
const COMPACT_GAP: f32 = 14.;
const COMPACT_TAG_GAP: f32 = 6.;
const REFRESH_BUTTON_EDGE: f32 = 24.;
const REFRESH_BUTTON_RADIUS: f32 = 6.;

/// The panel's own width, so the rows line up with each other rather than with
/// whatever the longest agent name happens to be.
const PANEL_WIDTH_PX: f32 = 330.;

pub struct UsagePanel {
    indicator: WeakEntity<AgentUsageIndicator>,
    focus_handle: FocusHandle,
    /// Which agents have their card folded to just the header.
    ///
    /// Panel state and deliberately not a setting: the panel is dismissed on the
    /// next click anywhere, so a fold that persisted would be remembering a
    /// gesture nobody made twice. Folded rather than unfolded is the tracked
    /// state because a card opens with its body showing.
    collapsed: HashSet<AgentId>,
    /// Closes the panel when focus leaves it.
    ///
    /// Without this the panel stays open over the editor until it is clicked again,
    /// which is what shipped first. `PopoverMenu` does not do it: its only mouse
    /// handler covers the *trigger*, so that clicking the button while the panel is
    /// open closes rather than re-opens it -- outside clicks are left to the
    /// content. `ContextMenu` handles them with exactly this subscription, set up in
    /// its own constructor, which is why menus dismiss and this panel did not.
    _blur: Subscription,
}

impl UsagePanel {
    pub fn new(
        indicator: WeakEntity<AgentUsageIndicator>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let _blur = cx.on_blur(&focus_handle, window, |_, _, cx| {
            cx.emit(DismissEvent);
        });

        Self {
            indicator,
            focus_handle,
            collapsed: HashSet::default(),
            _blur,
        }
    }

    /// A reset instant as a wall-clock time the reader can check against their own.
    ///
    /// Takes the offset rather than reading the system zone, so this is assertable:
    /// a function that consulted the machine's timezone would pass here and fail on
    /// a CI box in another one.
    pub(crate) fn format_reset_at(at: DateTime<Utc>, offset: &FixedOffset) -> String {
        at.with_timezone(offset).format("%d/%m %H:%M").to_string()
    }

    /// A window's full name, for the label of its meter.
    pub(crate) fn window_name(window: &UsageWindow) -> String {
        match &window.label {
            Some(label) => format!("{} · {label}", window.kind.long_name()),
            None => window.kind.long_name(),
        }
    }

    /// The line under a meter: an absolute reset instant the reader can check
    /// against a clock, since a countdown cannot be checked against anything.
    pub(crate) fn reset_line(window: &UsageWindow, offset: &FixedOffset) -> String {
        match window.resets_at {
            Some(at) => format!("resets {}", Self::format_reset_at(at, offset)),
            // Said out loud rather than left blank: a model-scoped window genuinely
            // has no reset instant, and an empty line reads as missing data.
            None => "no reset window".to_string(),
        }
    }

    /// The compact card line as `(tag, value)` pairs, in the order the windows came.
    pub(crate) fn compact_entries(windows: &[UsageWindow]) -> Vec<(String, String)> {
        windows
            .iter()
            .map(|window| (Self::window_tag(window), format!("{}%", window.percent)))
            .collect()
    }

    /// The second line of a card with nothing to show.
    ///
    /// The reason leads because "where did Codex go?" is the question this panel
    /// exists to answer, and the fixed tail keeps the card from reading as a
    /// control that failed to expand.
    pub(crate) fn silent_line(source: &SourceState) -> String {
        let reason = source
            .reason
            .as_ref()
            .map(|reason| reason.to_string())
            // No reason either means the first read has not landed.
            .unwrap_or_else(|| "Reading…".into());
        format!("{reason} · No windows reported.")
    }

    /// The body of a card with windows, in whichever shape the display setting names.
    ///
    /// Detailed is a meter per window; Compact is one line of text. One setting
    /// drives this and the status bar, so the two cannot disagree about which the
    /// user asked for.
    fn render_card_body(
        windows: &[UsageWindow],
        display: AgentUsageDisplay,
        offset: &FixedOffset,
        cx: &App,
    ) -> AnyElement {
        match display {
            AgentUsageDisplay::Detailed => v_flex()
                .w_full()
                .gap(px(CARD_GAP))
                .children(
                    windows
                        .iter()
                        .map(|window| Self::render_meter(window, offset, cx)),
                )
                .into_any_element(),
            AgentUsageDisplay::Compact => h_flex()
                .debug_selector(|| "usage-panel-compact-line".into())
                .w_full()
                .flex_wrap()
                .gap_x(px(COMPACT_GAP))
                .children(
                    Self::compact_entries(windows)
                        .into_iter()
                        .map(|(tag, value)| {
                            h_flex()
                                .gap(px(COMPACT_TAG_GAP))
                                .when(!tag.is_empty(), |entry| {
                                    entry.child(
                                        Label::new(tag)
                                            .size(LabelSize::Small)
                                            .color(Color::Muted)
                                            .buffer_font(cx),
                                    )
                                })
                                .child(Label::new(value).size(LabelSize::Small).buffer_font(cx))
                        }),
                )
                .into_any_element(),
        }
    }

    /// One window as a labelled bar with its reset line.
    fn render_meter(window: &UsageWindow, offset: &FixedOffset, cx: &App) -> AnyElement {
        v_flex()
            .w_full()
            .gap(px(METER_GAP))
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .child(
                        Label::new(Self::window_name(window))
                            .size(LabelSize::Small)
                            .color(Color::Custom(ui::brand_text_secondary(cx))),
                    )
                    .child(
                        Label::new(format!("{}%", window.percent))
                            .size(LabelSize::Small)
                            .buffer_font(cx),
                    ),
            )
            .child(
                // Two nested divs, because the filled part is a fraction of the
                // track's width and there is nothing here for a flex rule to
                // divide up. Not `ui::ProgressBar`: it never draws less than a 2%
                // fill, so 0% would not read as empty.
                div()
                    .debug_selector(|| "usage-panel-meter".into())
                    .w_full()
                    .h(px(METER_HEIGHT))
                    .rounded(px(METER_RADIUS))
                    .overflow_hidden()
                    .bg(cx.theme().colors().element_background)
                    .child(
                        div()
                            .h_full()
                            .w(relative(Self::meter_fraction(window.percent)))
                            .rounded(px(METER_RADIUS))
                            .bg(
                                crate::usage_bar_colors(crate::usage_level(window.percent), cx)
                                    .fill,
                            ),
                    ),
            )
            .child(
                Label::new(Self::reset_line(window, offset))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .into_any_element()
    }

    /// How the header describes what is being shown.
    ///
    /// "all agents" is a claim, so it is only made when it is true. With one agent
    /// switched off the panel still shows that agent's row — the panel is where you
    /// go to see what the bar is hiding — but the header must not call that "all".
    ///
    /// Counts only the agents with a row: an agent that is not set up here is
    /// neither on the bar nor missing from it.
    pub(crate) fn scope_label(
        settings: &StatusBarSettings,
        sources: &[SourceState],
    ) -> SharedString {
        let listed = Self::listed_sources(sources).count();
        let shown: Vec<&SourceState> = Self::listed_sources(sources)
            .filter(|source| usage_is_shown(source.agent.as_ref(), settings))
            .collect();
        match shown.as_slice() {
            [] => "none on the bar".into(),
            _ if shown.len() == listed => "all agents".into(),
            [only] => format!("{} only", agent_short_name(&only.agent)).into(),
            _ => "some agents".into(),
        }
    }

    /// The sources that get a row: every one but the agents not set up here.
    pub(crate) fn listed_sources(sources: &[SourceState]) -> impl Iterator<Item = &SourceState> {
        sources.iter().filter(|source| !source.absent)
    }

    /// A source's one-line status, beside its name.
    ///
    /// The countdown of whichever window is closest to running out, because that
    /// is the number that matters at a glance -- or the reason there is no number,
    /// which is the whole point of the panel.
    pub(crate) fn source_status(source: &SourceState, now: DateTime<Utc>) -> String {
        if source.windows.is_empty() {
            return source
                .reason
                .as_ref()
                .map(|reason| reason.to_string())
                // No windows and no reason means the first read has not landed.
                .unwrap_or_else(|| "Reading…".into());
        }

        let countdown = most_constrained(&source.windows, now)
            .and_then(|window| window.resets_at)
            .and_then(|at| (at - now).to_std().ok())
            .and_then(format_countdown);

        match (countdown, &source.reason) {
            // Numbers *and* a complaint: the numbers are real but stale, and
            // saying only one of the two would be a half-truth either way.
            (Some(countdown), Some(reason)) => format!("Resets in {countdown} · {reason}"),
            (Some(countdown), None) => format!("Resets in {countdown}"),
            (None, Some(reason)) => reason.to_string(),
            (None, None) => String::new(),
        }
    }

    /// The short tag that names one window on the collapsed row.
    ///
    /// **The same precedence as the status bar, deliberately:** a window with a
    /// reset instant is named by its kind, and only a window *without* one is
    /// named by its label. `crate::render_window` decides the bar's text the same
    /// way, and the two must agree — the panel exists to explain the bar, so a
    /// panel that names a window differently is worse than no panel.
    ///
    /// Shipped wrong once in each direction. First the kind won unconditionally,
    /// so a model-scoped weekly window read `wk` and lost `Fable` — two adjacent
    /// rows both tagged `wk`. Fixing that by letting the label win
    /// *unconditionally* was also wrong, and reachable: `codex::parse_windows`
    /// clones one account-level `limitName` onto **both** of its windows, so two
    /// Codex rows that each have their own countdown would both have taken the
    /// same label. Checking `resets_at` first is what makes it agree with the bar
    /// in every shape, not just in the one the recorded fixture happens to have.
    pub(crate) fn window_tag(window: &UsageWindow) -> String {
        match (&window.resets_at, &window.label) {
            (None, Some(label)) => label.to_string(),
            _ => window.kind.short_tag(),
        }
    }

    /// How much of the track a reading fills.
    ///
    /// Clamped because `percent` is a byte the agent filled in: a reading over
    /// 100 would otherwise draw past the end of its own track.
    pub(crate) fn meter_fraction(percent: u8) -> f32 {
        (f32::from(percent) / 100.).min(1.)
    }

    fn render_source(
        &self,
        source: &SourceState,
        now: DateTime<Utc>,
        display: AgentUsageDisplay,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = !self.collapsed.contains(&source.agent);
        let agent = source.agent.clone();
        let card_selector = format!("usage-card-{}", agent.as_ref());
        let offset = *Local::now().offset();
        let silent = source.windows.is_empty();

        let name_color = if silent {
            Color::Custom(ui::brand_text_secondary(cx))
        } else {
            Color::Default
        };

        v_flex()
            .debug_selector(move || card_selector)
            .w_full()
            .px(px(CARD_PADDING_X))
            .py(px(CARD_PADDING_Y))
            .gap(px(if silent { SILENT_CARD_GAP } else { CARD_GAP }))
            .rounded(px(CARD_RADIUS))
            .border_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().editor_background)
            .child(
                // Built by hand rather than as a `ListItem`, which brings padding
                // and a hover of its own that the card has no use for. The mark,
                // the name and the disclosure keep their size; the status is the
                // one thing allowed to give way.
                h_flex()
                    .id(SharedString::from(format!("usage-row-{}", agent.as_ref())))
                    .w_full()
                    .gap_2()
                    .cursor_pointer()
                    .child(Icon::new(agent_icon(&source.agent)).size(IconSize::Small))
                    .child(
                        div().flex_none().child(
                            Label::new(agent_display_name(&source.agent))
                                .weight(FontWeight::SEMIBOLD)
                                .color(name_color),
                        ),
                    )
                    .when(!silent, |row| {
                        // `flex_1` to take what is left and `min_w_0` to be allowed
                        // to fall below its own text width — `truncate` alone is
                        // only `overflow_hidden`/`text_ellipsis`, and a flex item
                        // defaults to refusing to shrink past its content, so
                        // without `min_w_0` a long status pushes the row straight
                        // out past PANEL_WIDTH instead of ellipsising inside it.
                        // Same pairing as `ui::Chip`.
                        row.child(
                            div().flex_1().min_w_0().child(
                                Label::new(Self::source_status(source, now))
                                    .size(LabelSize::Caption)
                                    .color(Color::Muted)
                                    .truncate(),
                            ),
                        )
                    })
                    .when(silent, |row| row.child(div().flex_1()))
                    // Drawn only, with no handler of its own: a click on it
                    // reaches the row's, so the whole row is one target and
                    // there is one place that toggles.
                    .child(Disclosure::new(
                        SharedString::from(format!("usage-disclosure-{}", agent.as_ref())),
                        open,
                    ))
                    // Folding a card is hiding what is already in hand, so it
                    // fires no request -- it must never be a reason to touch the
                    // network or spawn a process.
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.collapsed.remove(&agent) {
                            this.collapsed.insert(agent.clone());
                        }
                        cx.notify();
                    })),
            )
            .when(open && silent, |card| {
                card.child(
                    Label::new(Self::silent_line(source))
                        .size(LabelSize::Caption)
                        .color(Color::Muted),
                )
            })
            .when(open && !silent, |card| {
                card.child(Self::render_card_body(
                    &source.windows,
                    display,
                    &offset,
                    cx,
                ))
            })
            .into_any_element()
    }

    fn render_display_switch(&self, cx: &mut Context<Self>) -> AnyElement {
        let selected = match StatusBarSettings::get_global(cx).agent_usage_display {
            AgentUsageDisplay::Detailed => 0,
            AgentUsageDisplay::Compact => 1,
        };

        ToggleButtonGroup::single_row(
            "agent-usage-display",
            [
                ToggleButtonSimple::new(
                    "Detailed",
                    cx.listener(|_, _, _, cx| {
                        Self::set_display(Self::display_for_click(false), cx);
                    }),
                ),
                ToggleButtonSimple::new(
                    "Compact",
                    cx.listener(|_, _, _, cx| {
                        Self::set_display(Self::display_for_click(true), cx);
                    }),
                ),
            ],
        )
        .label_size(LabelSize::Small)
        .style(ToggleButtonGroupStyle::Outlined)
        .full_width()
        .selected_index(selected)
        .into_any_element()
    }

    /// The value the toggle writes for a given click.
    ///
    /// Split out from the write so the decision is testable: the write needs a
    /// settings store and a filesystem, and neither is what is interesting here.
    pub(crate) fn display_for_click(compact_clicked: bool) -> AgentUsageDisplay {
        if compact_clicked {
            AgentUsageDisplay::Compact
        } else {
            AgentUsageDisplay::Detailed
        }
    }

    /// Writes the choice to the user's settings file.
    ///
    /// A setting rather than panel state, because the thing it changes is the
    /// status bar -- which outlives the panel by definition, and would be a
    /// pointless toggle if it reverted on the next launch.
    fn set_display(display: AgentUsageDisplay, cx: &mut App) {
        settings::update_settings_file(<dyn fs::Fs>::global(cx), cx, move |content, _| {
            content
                .status_bar
                .get_or_insert_default()
                .agent_usage_display = Some(display);
        });
    }
}

impl Focusable for UsagePanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<DismissEvent> for UsagePanel {}

impl Render for UsagePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Utc::now();
        let settings = StatusBarSettings::get_global(cx);
        let display = settings.agent_usage_display;
        let indicator = self.indicator.clone();
        let fetching = self
            .indicator
            .read_with(cx, |indicator, cx| indicator.is_fetching(cx))
            .unwrap_or(false);

        // Read once and clone, rather than holding the borrow across the render:
        // reaching back into another entity mid-render is what this crate's
        // neighbours have repeatedly paid for.
        let sources = self
            .indicator
            .read_with(cx, |indicator, cx| indicator.source_snapshot(cx))
            .unwrap_or_default();
        let scope = Self::scope_label(settings, &sources);

        v_flex()
            // Focus has to land somewhere for `on_blur` to ever fire, and
            // `PopoverMenu` focuses this view's handle on the frame after it opens.
            .track_focus(&self.focus_handle)
            // A `ManagedView` is drawn straight into a deferred layer with nothing
            // behind it, so without this the panel is transparent and the editor,
            // the git log and the sidebar all read through it -- which looks like
            // washed-out text rather than like a missing background. `elevation_2`
            // is what `ContextMenu` uses for the same job.
            .elevation_2(cx)
            .w(rems_from_px(PANEL_WIDTH_PX))
            .p(rems_from_px(PANEL_PADDING))
            .gap(px(PANEL_GAP))
            .child(
                h_flex()
                    .w_full()
                    .px_1()
                    .py(px(2.))
                    .justify_between()
                    .child(Label::new("Usage").weight(FontWeight::SEMIBOLD))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(Label::new(scope).size(LabelSize::Small).color(Color::Muted))
                            .child(
                                IconButton::new("agent-usage-refresh", REFRESH_ICON)
                                    .icon_size(IconSize::Small)
                                    .fixed_size(px(REFRESH_BUTTON_EDGE), px(REFRESH_BUTTON_RADIUS))
                                    // Swaps the glyph for `LoadCircle` and spins
                                    // it. Colour alone said "working" only to
                                    // someone who already knew what the two
                                    // colours meant.
                                    .loading(fetching)
                                    .icon_color(if fetching {
                                        Color::Accent
                                    } else {
                                        Color::Muted
                                    })
                                    .tooltip(Tooltip::text("Read the quota again"))
                                    .on_click(move |_, _window, cx| {
                                        indicator
                                            .update(cx, |indicator, cx| {
                                                indicator.refresh_now(cx);
                                            })
                                            .ok();
                                    }),
                            ),
                    ),
            )
            .child(self.render_display_switch(cx))
            .children(
                Self::listed_sources(&sources)
                    .map(|source| self.render_source(source, now, display, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Outcome, WindowKind};
    use gpui::UpdateGlobal as _;
    use project::AgentId;
    use settings::SettingsStore;

    fn settings() -> StatusBarSettings {
        StatusBarSettings {
            show: true,
            show_active_file: false,
            active_language_button: true,
            cursor_position_button: true,
            line_endings_button: false,
            active_encoding_button: settings::EncodingDisplayOptions::NonUtf8,
            claude_usage_button: true,
            codex_usage_button: true,
            copilot_usage_button: true,
            antigravity_usage_button: true,
            opencode_go_usage_button: true,
            gemini_usage_button: true,
            cursor_usage_button: true,
            cursor_usage_from_keychain: false,
            agent_usage_display: AgentUsageDisplay::Detailed,
            activity_indicator: true,
            active_toolchain_button: true,
            vim_mode_button: true,
            image_info_button: true,
            app_version_button: true,
        }
    }

    fn source_with(windows: Vec<UsageWindow>, reason: Option<&str>) -> SourceState {
        let mut source = SourceState::new(AgentId::new(project::CODEX_AGENT_ID.to_string()));
        let outcome = match (windows.is_empty(), reason) {
            (true, reason) => Outcome::Clear(reason.unwrap_or("nothing").to_string().into()),
            (false, _) => Outcome::Windows(windows),
        };
        source.apply(outcome, Utc::now());
        source
    }

    /// "all agents" is a claim, and the header only makes it when it holds.
    ///
    /// With one agent switched off, the panel still shows both rows -- it is where
    /// you go to see what the bar is hiding -- so a header that still said "all"
    /// would be describing the panel correctly and the bar wrongly.
    #[test]
    fn the_header_only_claims_all_agents_when_both_are_on() {
        let mut only_claude = settings();
        only_claude.codex_usage_button = false;
        let mut only_codex = settings();
        only_codex.claude_usage_button = false;
        let mut neither = settings();
        neither.claude_usage_button = false;
        neither.codex_usage_button = false;

        let sources = [
            SourceState::new(AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string())),
            SourceState::new(AgentId::new(project::CODEX_AGENT_ID.to_string())),
            SourceState::new_absent(AgentId::new(project::COPILOT_AGENT_ID.to_string())),
        ];
        let label = |settings: &StatusBarSettings| UsagePanel::scope_label(settings, &sources);

        assert_eq!(label(&settings()), "all agents");
        assert_eq!(label(&only_claude), "Claude only");
        assert_eq!(label(&only_codex), "Codex only");
        assert_eq!(label(&neither), "none on the bar");
    }

    /// An agent that is not set up here has no row, and does not stop the
    /// header from saying "all agents" about the ones that are.
    #[test]
    fn an_agent_that_is_not_set_up_here_gets_no_row() {
        let mut copilot = SourceState::new(AgentId::new(project::COPILOT_AGENT_ID.to_string()));
        copilot.apply(Outcome::Absent, Utc::now());
        let mut opencode =
            SourceState::new_absent(AgentId::new(project::OPENCODE_AGENT_ID.to_string()));
        opencode.apply(
            Outcome::Windows(vec![window(5, WindowKind::Weekly, None, true)]),
            Utc::now(),
        );
        let sources = [
            SourceState::new(AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string())),
            copilot,
            opencode,
        ];

        let listed: Vec<&str> = UsagePanel::listed_sources(&sources)
            .map(|source| source.agent.as_ref())
            .collect();
        assert_eq!(
            listed,
            vec![project::CLAUDE_CODE_AGENT_ID, project::OPENCODE_AGENT_ID]
        );

        let mut opencode_only = settings();
        opencode_only.claude_usage_button = false;
        assert_eq!(
            UsagePanel::scope_label(&opencode_only, &sources),
            "OpenCode Go only"
        );
        let mut copilot_off = settings();
        copilot_off.copilot_usage_button = false;
        assert_eq!(
            UsagePanel::scope_label(&copilot_off, &sources),
            "all agents",
            "an agent with no row is not part of the claim"
        );
    }

    /// The meter's fill is a share of its track, and a share is what a test can
    /// assert: 0% has to be no fill at all rather than a sliver, and a reading the
    /// agent reports over 100 must not draw past the end of the track.
    #[test]
    fn the_meter_fills_exactly_the_share_it_reads_and_never_past_the_track() {
        assert_eq!(UsagePanel::meter_fraction(0), 0.);
        assert_eq!(UsagePanel::meter_fraction(50), 0.5);
        assert_eq!(UsagePanel::meter_fraction(100), 1.);
        assert_eq!(UsagePanel::meter_fraction(180), 1.);
    }

    /// A silent agent's row carries the reason, which is the one thing the status
    /// bar cannot say.
    ///
    /// The bar hides a source with nothing to report. That makes "where did Codex
    /// go?" precisely the question it refuses to answer -- so the panel must.
    #[test]
    fn a_silent_agent_still_gets_a_row_and_it_says_why() {
        let source = source_with(Vec::new(), Some("the codex CLI is not installed"));

        assert_eq!(
            UsagePanel::source_status(&source, Utc::now()),
            "the codex CLI is not installed"
        );
    }

    /// Before the first read lands there is neither a number nor a complaint, and
    /// the row says so rather than showing an empty gap.
    #[test]
    fn an_agent_that_has_not_answered_yet_says_it_is_reading() {
        let source = SourceState::new(AgentId::new(project::CODEX_AGENT_ID.to_string()));
        assert_eq!(UsagePanel::source_status(&source, Utc::now()), "Reading…");
    }

    /// The status counts down the window closest to running out, not the first one.
    #[test]
    fn the_status_counts_down_the_window_that_will_stop_you() {
        let now: DateTime<Utc> = "2026-08-21T11:00:00+00:00".parse().unwrap();
        let source = source_with(
            vec![
                UsageWindow {
                    percent: 4,
                    resets_at: Some("2026-08-21T12:00:00+00:00".parse().unwrap()),
                    label: None,
                    kind: WindowKind::Session,
                },
                UsageWindow {
                    percent: 91,
                    resets_at: Some("2026-08-21T13:58:00+00:00".parse().unwrap()),
                    label: None,
                    kind: WindowKind::Weekly,
                },
            ],
            None,
        );

        assert_eq!(
            UsagePanel::source_status(&source, now),
            "Resets in 2h 58m",
            "the 91% window, not the 4% one listed first"
        );
    }

    /// Stale numbers and a reason are both reported, not one or the other.
    ///
    /// `Keep` means the figures are real but the last read failed. Showing only the
    /// countdown hides the failure; showing only the failure throws away good
    /// numbers. Both is the only honest answer.
    #[test]
    fn numbers_that_are_stale_report_the_countdown_and_the_complaint() {
        let now: DateTime<Utc> = "2026-08-21T11:00:00+00:00".parse().unwrap();
        let mut source = source_with(
            vec![UsageWindow {
                percent: 40,
                resets_at: Some("2026-08-21T12:00:00+00:00".parse().unwrap()),
                label: None,
                kind: WindowKind::Session,
            }],
            None,
        );
        source.apply(Outcome::Keep("the request timed out".into()), now);

        let status = UsagePanel::source_status(&source, now);
        assert!(status.contains("Resets in 1h 0m"), "{status}");
        assert!(status.contains("the request timed out"), "{status}");
    }

    /// A window with no reset instant says so, rather than leaving the column
    /// blank.
    ///
    /// Blank reads as data that went missing. "no reset window" is the true answer
    /// for a model-scoped window, and it is a different statement.
    #[test]
    fn a_window_with_no_reset_says_so_out_loud() {
        let utc = FixedOffset::east_opt(0).unwrap();
        let scoped = UsageWindow {
            percent: 0,
            resets_at: None,
            label: Some("Fable".into()),
            kind: WindowKind::Weekly,
        };

        assert_eq!(UsagePanel::window_name(&scoped), "Weekly · Fable");
        assert_eq!(UsagePanel::reset_line(&scoped, &utc), "no reset window");
    }

    /// The meter names the window in full and dates it absolutely.
    ///
    /// The compact line shows `wk`; the meter shows `Weekly` and an instant, because
    /// a countdown cannot be checked against a clock and this is the view for
    /// checking.
    #[test]
    fn the_meter_names_the_window_and_dates_it() {
        let utc = FixedOffset::east_opt(0).unwrap();
        let weekly = UsageWindow {
            percent: 11,
            resets_at: Some("2026-08-27T09:00:00+00:00".parse().unwrap()),
            label: None,
            kind: WindowKind::Weekly,
        };

        assert_eq!(UsagePanel::window_name(&weekly), "Weekly");
        assert_eq!(UsagePanel::reset_line(&weekly, &utc), "resets 27/08 09:00");
    }

    /// The instant is rendered in the offset it is given, not in UTC and not in
    /// whatever zone the test machine happens to sit in.
    #[test]
    fn the_reset_instant_follows_the_offset_it_is_given() {
        let at: DateTime<Utc> = "2026-08-21T23:30:00+00:00".parse().unwrap();

        assert_eq!(
            UsagePanel::format_reset_at(at, &FixedOffset::east_opt(0).unwrap()),
            "21/08 23:30"
        );
        assert_eq!(
            UsagePanel::format_reset_at(at, &FixedOffset::east_opt(7 * 3600).unwrap()),
            "22/08 06:30",
            "seven hours east crosses into the next day, and the date must follow"
        );
    }

    /// An unrecognised kind still gets a readable name on its meter.
    ///
    /// `short_tag` is empty for `Unknown` because there is no honest two-letter
    /// answer — but a meter with a blank name would look broken, so `long_name`
    /// falls back to a word.
    #[test]
    fn an_unknown_kind_still_reads_as_something() {
        let odd = UsageWindow {
            percent: 61,
            resets_at: None,
            label: None,
            kind: WindowKind::Unknown,
        };

        assert_eq!(UsagePanel::window_name(&odd), "Window");
    }

    fn window(
        percent: u8,
        kind: WindowKind,
        label: Option<&'static str>,
        reset: bool,
    ) -> UsageWindow {
        UsageWindow {
            percent,
            resets_at: reset.then(|| "2026-08-27T09:00:00+00:00".parse().unwrap()),
            label: label.map(SharedString::from),
            kind,
        }
    }

    /// The compact card line reads `5h 3%  wk 41%  Fable 0%`: the same tags the bar
    /// uses, in the order the windows arrived.
    #[test]
    fn the_compact_line_pairs_each_window_tag_with_its_percentage() {
        let windows = [
            window(3, WindowKind::Session, None, true),
            window(41, WindowKind::Weekly, None, true),
            window(0, WindowKind::Weekly, Some("Fable"), false),
        ];

        assert_eq!(
            UsagePanel::compact_entries(&windows),
            vec![
                ("5h".to_string(), "3%".to_string()),
                ("wk".to_string(), "41%".to_string()),
                ("Fable".to_string(), "0%".to_string()),
            ]
        );
        assert!(UsagePanel::compact_entries(&[]).is_empty());
    }

    /// A silent agent's second line says why and then that nothing was reported, so
    /// the card never reads as a broken control with no body.
    #[test]
    fn a_silent_agent_card_ends_with_the_reason_and_no_windows_reported() {
        let source = source_with(Vec::new(), Some("the codex CLI is not installed"));
        assert_eq!(
            UsagePanel::silent_line(&source),
            "the codex CLI is not installed · No windows reported."
        );

        let unread = SourceState::new(AgentId::new(project::CODEX_AGENT_ID.to_string()));
        assert_eq!(
            UsagePanel::silent_line(&unread),
            "Reading… · No windows reported."
        );
    }

    /// A model-scoped window is tagged with the model, not with `wk`.
    ///
    /// Shipped wrong once: the tag preferred the kind, so the weekly allowance and
    /// the Fable slice of it both rendered as `wk` — two identical tags on adjacent
    /// rows, and the model name gone.
    #[test]
    fn a_model_scoped_window_is_tagged_with_the_model() {
        let scoped = UsageWindow {
            percent: 0,
            resets_at: None,
            label: Some("Fable".into()),
            kind: WindowKind::Weekly,
        };

        assert_eq!(UsagePanel::window_tag(&scoped), "Fable");
        assert_ne!(
            UsagePanel::window_tag(&scoped),
            "wk",
            "the kind must not win over a name the source actually gave"
        );
    }

    /// A window with no name falls back to its kind.
    #[test]
    fn an_unnamed_window_is_tagged_with_its_kind() {
        let weekly = UsageWindow {
            percent: 12,
            resets_at: Some("2026-08-27T09:00:00+00:00".parse().unwrap()),
            label: None,
            kind: WindowKind::Weekly,
        };
        assert_eq!(UsagePanel::window_tag(&weekly), "wk");
    }

    /// A window with both a countdown and a name is tagged by its kind.
    ///
    /// The shape no fixture had, and the one that made "label always wins" wrong:
    /// `codex::parse_windows` clones a single account-level `limitName` onto both
    /// of its windows, so two rows that each have their own `resetsAt` would both
    /// have been tagged with the same string — the exact collision the previous
    /// fix was for, moved to the other agent.
    #[test]
    fn a_window_with_both_a_countdown_and_a_name_is_tagged_by_its_kind() {
        let both = UsageWindow {
            percent: 42,
            resets_at: Some("2026-08-27T09:00:00+00:00".parse().unwrap()),
            label: Some("Codex Cloud".into()),
            kind: WindowKind::Span(std::time::Duration::from_secs(43_200 * 60)),
        };

        assert_eq!(UsagePanel::window_tag(&both), "30d");
        assert_ne!(
            UsagePanel::window_tag(&both),
            "Codex Cloud",
            "a shared account-level name must not become two identical row tags"
        );
    }

    /// Two Codex windows sharing one `limitName` still read as two distinct rows.
    ///
    /// This is the collision itself, asserted end to end rather than as a rule.
    #[test]
    fn two_windows_sharing_one_name_do_not_collide() {
        let shared: SharedString = "Codex Cloud".into();
        let primary = UsageWindow {
            percent: 10,
            resets_at: Some("2026-08-22T09:00:00+00:00".parse().unwrap()),
            label: Some(shared.clone()),
            kind: WindowKind::Span(std::time::Duration::from_secs(300 * 60)),
        };
        let secondary = UsageWindow {
            percent: 40,
            resets_at: Some("2026-09-20T09:00:00+00:00".parse().unwrap()),
            label: Some(shared),
            kind: WindowKind::Span(std::time::Duration::from_secs(43_200 * 60)),
        };

        assert_ne!(
            UsagePanel::window_tag(&primary),
            UsagePanel::window_tag(&secondary),
            "two rows must not read the same"
        );
    }

    /// The panel and the status bar must not disagree about one window.
    ///
    /// They render the same data through different code, so they can drift. The bar
    /// showed `0% used Fable` while the panel showed `wk 0%` — same window, two
    /// answers, and the panel's was the less informative one.
    /// Covers **every** combination of `resets_at` and `label`, not just the one
    /// the recorded fixture happens to have. Testing only the no-countdown case is
    /// what let "label always wins" look correct.
    #[test]
    fn the_panel_and_the_status_bar_name_a_window_the_same_way() {
        let now: DateTime<Utc> = "2026-08-21T11:00:00+00:00".parse().unwrap();
        let reset: DateTime<Utc> = "2026-08-21T12:00:00+00:00".parse().unwrap();

        let cases = [
            // The Fable row: a name and no countdown. The bar prints the name, so
            // the panel must tag it with the name.
            ("named, no countdown", None, Some("Fable")),
            // A countdown and a name at once -- Codex's shared `limitName`. The bar
            // prints the countdown and never the name, so the panel must not tag it
            // with the name either.
            ("named, with countdown", Some(reset), Some("Codex Cloud")),
            ("unnamed, with countdown", Some(reset), None),
        ];

        for (what, resets_at, label) in cases {
            let window = UsageWindow {
                percent: 12,
                resets_at,
                label: label.map(SharedString::from),
                kind: WindowKind::Weekly,
            };

            let bar = crate::render_window(&window, now);
            let tag = UsagePanel::window_tag(&window);

            if let Some(label) = label {
                // The decisive assertion: whichever of the two the panel shows, the
                // bar must be showing the same one.
                assert_eq!(
                    tag == label,
                    bar.contains(label),
                    "{what}: bar says {bar:?}, panel tags it {tag:?} -- they disagree \
                     about whether this window is called {label:?}"
                );
            }
            assert!(
                !tag.is_empty(),
                "{what}: every window gets some tag on the collapsed row"
            );
        }
    }

    /// The toggle writes the setting the click names, and nothing else.
    #[test]
    fn each_half_of_the_toggle_writes_its_own_value() {
        assert_eq!(
            UsagePanel::display_for_click(false),
            AgentUsageDisplay::Detailed
        );
        assert_eq!(
            UsagePanel::display_for_click(true),
            AgentUsageDisplay::Compact
        );
    }

    struct CardBodyView(AgentUsageDisplay);

    impl Render for CardBodyView {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let windows = [
                window(53, WindowKind::Session, None, true),
                window(41, WindowKind::Weekly, None, true),
            ];
            let utc = FixedOffset::east_opt(0).unwrap();
            div()
                .w(px(200.))
                .child(UsagePanel::render_card_body(&windows, self.0, &utc, cx))
        }
    }

    fn init_theme(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.theme.ui_font_size = Some(settings::FontSize(16.));
                });
            });
        });
    }

    #[gpui::test]
    fn the_detailed_body_draws_a_five_high_meter_across_the_whole_card(
        cx: &mut gpui::TestAppContext,
    ) {
        init_theme(cx);
        let (_view, cx) = cx.add_window_view(|_, _| CardBodyView(AgentUsageDisplay::Detailed));
        cx.run_until_parked();
        let meter = cx
            .debug_bounds("usage-panel-meter")
            .expect("the meter is drawn");
        assert_eq!(meter.size.height, px(5.));
        assert_eq!(meter.size.width, px(200.), "as wide as the card body");
        assert!(cx.debug_bounds("usage-panel-compact-line").is_none());
    }

    #[gpui::test]
    fn the_compact_body_is_one_text_line_with_no_meter(cx: &mut gpui::TestAppContext) {
        init_theme(cx);
        let (_view, cx) = cx.add_window_view(|_, _| CardBodyView(AgentUsageDisplay::Compact));
        cx.run_until_parked();
        assert!(cx.debug_bounds("usage-panel-compact-line").is_some());
        assert!(cx.debug_bounds("usage-panel-meter").is_none());
    }
}
