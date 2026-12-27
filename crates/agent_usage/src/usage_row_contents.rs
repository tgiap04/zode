//! What the bar item's row is drawn from, and the row built in one form.

use std::cell::OnceCell;

use chrono::{DateTime, Utc};
use gpui::{Anchor, AnyElement, WeakEntity, point};
use i18n::t;
use project::AgentId;
use settings::AgentUsagePercent;
use ui::{
    ButtonLike, CommonAnimationExt as _, ContextMenu, PopoverMenu, PopoverMenuHandle, Tooltip,
    design_metrics::overlay, prelude::*, right_click_menu,
};
use util::ResultExt as _;
use workspace::{StatusBarSettings, item::Settings as _};

use crate::{
    AgentUsageIndicator, SourceState, refresh_glyph,
    usage_bar_marks::{render_chip, render_unit_word},
    usage_chips::{Chip, ChipOptions, ChipWidth, chips},
    usage_fit::{Fit, LEVELS},
    usage_overflow_chip::overflow_pill,
    usage_panel::UsagePanel,
};

/// What the chips of any form are built from.
pub(crate) struct Forms {
    pub(crate) sources: Vec<SourceState>,
    pub(crate) saved: Vec<AgentId>,
    pub(crate) says_why: bool,
    pub(crate) fetching: bool,
    pub(crate) now: DateTime<Utc>,
}

impl Forms {
    fn chips(&self, width: ChipWidth, cx: &App) -> Vec<Chip> {
        let settings = StatusBarSettings::get_global(cx);
        let options = ChipOptions {
            display: settings.agent_usage_display,
            percent: settings.agent_usage_percent,
            template: &settings.agent_usage_format,
            says_why: self.says_why,
            fetching: self.fetching,
            saved: &self.saved,
        };
        chips(&self.sources, settings, &options, self.now, width)
    }
}

/// What the row is drawn from.
pub(crate) struct RowContents {
    /// The chips at full width.
    pub(crate) full: Vec<Chip>,
    /// The other forms of [`LEVELS`], the same agents in the same order, built
    /// only where the full row does not fit.
    pub(crate) narrower: OnceCell<[Vec<Chip>; 2]>,
    pub(crate) forms: Forms,
    /// What each full chip's mini bar shows now.
    pub(crate) bars: Vec<Option<f32>>,
    pub(crate) compact: bool,
    pub(crate) percent: AgentUsagePercent,
    pub(crate) spinning: bool,
    pub(crate) by_hand: bool,
    pub(crate) indicator: WeakEntity<AgentUsageIndicator>,
    pub(crate) panel_handle: PopoverMenuHandle<UsagePanel>,
}

impl RowContents {
    pub(crate) fn gap(&self) -> f32 {
        if self.compact {
            overlay::USAGE_CHIP_GAP_COMPACT
        } else {
            overlay::USAGE_CHIP_GAP_DETAILED
        }
    }

    /// The chips in the form of `LEVELS[level]`.
    pub(crate) fn level(&self, level: usize, cx: &App) -> &[Chip] {
        let Some(narrower) = level.checked_sub(1) else {
            return &self.full;
        };
        let forms = self
            .narrower
            .get_or_init(|| [LEVELS[1], LEVELS[2]].map(|width| self.forms.chips(width, cx)));
        forms.get(narrower).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn chip(&self, level: usize, index: usize, cx: &App) -> Option<AnyElement> {
        let chip = self.level(level, cx).get(index)?;
        // Only the full form has bars.
        let bar = chip
            .bar
            .and_then(|_| self.bars.get(index).copied().flatten());
        Some(render_chip(chip, self.compact, bar, cx).into_any_element())
    }

    /// The whole row in the form chosen.
    pub(crate) fn row(&self, chosen: &Fit, pill_width: f32, cx: &mut App) -> AnyElement {
        let level = LEVELS
            .iter()
            .position(|level| *level == chosen.level)
            .unwrap_or_default();
        let chips = self.level(level, cx);
        let mut parts = Vec::new();
        let mut shown = chosen.shown.iter().filter_map(|index| chips.get(*index));
        if shown.any(|chip| chip.percentage) {
            parts.push(render_unit_word(self.percent).into_any_element());
        }
        parts.extend(
            chosen
                .shown
                .iter()
                .filter_map(|index| self.chip(level, *index, cx)),
        );
        if !chosen.folded.is_empty() {
            let folded: Vec<&Chip> = chosen
                .folded
                .iter()
                .filter_map(|index| chips.get(*index))
                .collect();
            parts.push(overflow_pill(&folded, px(pill_width), cx).into_any_element());
        }

        let indicator = self.indicator.clone();
        let menu_indicator = indicator.clone();
        let panel_handle = self.panel_handle.clone();
        let gap = self.gap();
        let (spinning, by_hand) = (self.spinning, self.by_hand);
        // The toggle menu wraps the popover rather than the other way round:
        // the popover owns the left click, and `right_click_menu` only claims
        // the secondary button, so the two do not compete for one gesture.
        right_click_menu::<ContextMenu>("agent-usage-toggles")
            .menu(|window, cx| AgentUsageIndicator::build_toggle_menu(window, cx))
            // Stated rather than left to the overflow clamp. Without this the
            // menu opens downward off the bottom of the window and is pushed
            // back up, which stops working the moment it grows taller.
            .anchor(Anchor::BottomLeft)
            .attach(Anchor::TopLeft)
            .trigger(move |_open, _window, _cx| {
                let popover = PopoverMenu::new("agent-usage")
                    .menu(move |window, cx| {
                        let indicator = menu_indicator.clone();
                        Some(cx.new(|cx| UsagePanel::new(indicator, window, cx)))
                    })
                    // Above and left-aligned: the item lives on a bar at the
                    // bottom of the window.
                    .anchor(Anchor::BottomLeft)
                    .offset(point(px(0.), px(-overlay::USAGE_PANEL_OFFSET)))
                    .with_handle(panel_handle)
                    // `trigger`, not `trigger_with_tooltip`: each chip says
                    // what it needs to in a tooltip of its own.
                    .trigger(trigger(parts, gap));
                h_flex()
                    .gap(rems_from_px(overlay::STATUS_BAR_ITEM_GAP))
                    .child(popover)
                    .child(refresh_button(indicator, spinning, by_hand))
            })
            .into_any_element()
    }
}

/// The popover's trigger around the row's parts.
pub(crate) fn trigger(parts: Vec<AnyElement>, gap: f32) -> ButtonLike {
    // A `ButtonLike` and not the bare row, because a popover trigger has to be
    // able to show itself pressed while the panel is open -- and it is the only
    // button in this repo that takes arbitrary children.
    ButtonLike::new("agent-usage-trigger")
        .style(ButtonStyle::Subtle)
        .size(ButtonSize::None)
        .child(
            h_flex()
                .debug_selector(|| "agent-usage-trigger".to_string())
                .px(px(4.))
                .py(px(2.))
                .gap(px(gap))
                .children(parts),
        )
}

/// Reads everything again. It turns while any read is under way, and cannot be
/// pressed only while one that was asked for is.
pub(crate) fn refresh_button(
    indicator: WeakEntity<AgentUsageIndicator>,
    spinning: bool,
    by_hand: bool,
) -> AnyElement {
    let icon = Icon::new(refresh_glyph(spinning))
        .size(IconSize::XSmall)
        .color(if by_hand {
            Color::Disabled
        } else {
            Color::Muted
        });
    let icon = if spinning {
        // Keyed by the entity rather than by this call site's location. A
        // window keeps its own element state, so two windows would not collide
        // -- but this fork retains a workspace per project inside one window,
        // and a caller-located id is one animation state for every indicator
        // that ever draws under that roof.
        div()
            .debug_selector(|| "agent-usage-spinning".to_string())
            .child(icon.with_keyed_rotate_animation(
                ("agent-usage-status-spinner", indicator.entity_id()),
                2,
            ))
            .into_any_element()
    } else {
        icon.into_any_element()
    };
    div()
        .debug_selector(|| "agent-usage-refresh".to_string())
        .flex_none()
        .child(
            ButtonLike::new("agent-usage-refresh")
                .style(ButtonStyle::Subtle)
                .size(ButtonSize::None)
                .disabled(by_hand)
                .tooltip(Tooltip::text(t("Refresh usage data")))
                .on_click(move |_, _, cx| {
                    indicator
                        .update(cx, |indicator, cx| indicator.refresh_now(cx))
                        .log_err();
                })
                .child(icon),
        )
        .into_any_element()
}
