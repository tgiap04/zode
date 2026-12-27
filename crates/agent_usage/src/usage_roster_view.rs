//! Draws one row of the usage popover from its model. Layout from Orca's
//! `UsageRosterPanel.tsx`, `UsageRosterRowSummary.tsx`,
//! `usage-roster-metrics.tsx` and `UsageRefreshButton.tsx` (MIT).

use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, ClickEvent, FontWeight, MouseButton,
    pulsating_between,
};
use i18n::{t, tr};
use ui::{ButtonLike, CommonAnimationExt as _, Tooltip, design_metrics::overlay, prelude::*};

use crate::{
    REFRESH_ICON, agent_icon,
    usage_reset_button::reset_control,
    usage_roster::{RosterRow, RowBody, Status},
    usage_roster_metrics::{detail_meter, hinted, muted, summary, text},
};

const PULSE: Duration = Duration::from_secs(2);

/// What a row is drawn from. The panel holds the selection and the handlers,
/// so that a row can be opened into more than it shows.
pub(crate) struct RowView<'a> {
    pub(crate) row: &'a RosterRow,
    pub(crate) compact: bool,
    pub(crate) selected: bool,
    /// A person's read of this agent is under way.
    pub(crate) refreshing: bool,
    /// Any read of this agent is, so that asking again would do nothing.
    pub(crate) reading: bool,
    /// The panel's width at the design's scale.
    pub(crate) panel_width: f32,
}

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// `element`, pulsing while a read a person asked for is out.
fn pulsing(agent: &str, part: &str, refreshing: bool, element: Div) -> AnyElement {
    if !refreshing {
        return element.into_any_element();
    }
    let selector = format!("usage-row-pulsing-{agent}");
    animated(
        format!("usage-row-pulse-{part}-{agent}"),
        element.debug_selector(move || selector),
    )
}

/// `element`, pulsing while `on`, and found in a test as `selector`.
pub(crate) fn pulsing_as(selector: String, on: bool, element: Div) -> AnyElement {
    if !on {
        return element.into_any_element();
    }
    let id = selector.clone();
    animated(id, element.debug_selector(move || selector))
}

fn animated(id: String, element: Div) -> AnyElement {
    element
        .with_animation(
            SharedString::from(id),
            Animation::new(PULSE)
                .repeat()
                .with_easing(pulsating_between(0.5, 1.)),
            |element, opacity| element.opacity(opacity),
        )
        .into_any_element()
}

fn icon_box(row: &RosterRow, cx: &App) -> Div {
    let colors = cx.theme().colors();
    let selector = format!("usage-row-icon-{}", row.agent);
    h_flex()
        .debug_selector(move || selector)
        .flex_none()
        .justify_center()
        .size(rems_from_px(overlay::USAGE_PANEL_ICON_BOX))
        .rounded(px(overlay::USAGE_PANEL_ICON_RADIUS))
        .border_1()
        .border_color(colors.border)
        .bg(colors.element_background)
        .child(Icon::new(agent_icon(&row.agent)).size(IconSize::XSmall))
}

fn refresh_control(view: &RowView, on_refresh: ClickHandler) -> Div {
    let agent = view.row.agent.as_ref();
    // Any read of the agent spins it, one nobody asked for included.
    let spins = view.refreshing || view.reading;
    let tooltip = if spins {
        t("Refreshing…").to_string()
    } else {
        tr!("Refresh {name} usage", name = view.row.name)
    };
    let icon = Icon::new(REFRESH_ICON)
        .size(IconSize::XSmall)
        .color(Color::Muted);
    let icon = if spins {
        let spinning = format!("usage-row-spinning-{agent}");
        div()
            .debug_selector(move || spinning)
            .child(icon.with_keyed_rotate_animation(
                SharedString::from(format!("usage-row-spinner-{agent}")),
                1,
            ))
            .into_any_element()
    } else {
        icon.into_any_element()
    };
    let selector = format!("usage-row-refresh-{agent}");
    h_flex()
        .debug_selector(move || selector)
        .flex_none()
        .justify_center()
        .size(rems_from_px(overlay::USAGE_PANEL_ICON_BOX))
        // A press here is not a press of the row, disabled or not.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            ButtonLike::new(SharedString::from(format!("usage-row-refresh-{agent}")))
                .style(ButtonStyle::Subtle)
                .size(ButtonSize::None)
                .disabled(view.reading)
                .tooltip(Tooltip::text(tooltip))
                .on_click(move |event, window, cx| {
                    cx.stop_propagation();
                    on_refresh(event, window, cx);
                })
                .child(icon),
        )
}

fn name_and_plan(view: &RowView) -> Div {
    let selector = format!("usage-row-name-{}", view.row.agent);
    h_flex()
        .debug_selector(move || selector)
        .min_w_0()
        .gap(px(2.))
        .child(
            h_flex()
                .min_w_0()
                .child(
                    text(view.row.name.clone(), overlay::USAGE_PANEL_NAME_SIZE)
                        .weight(FontWeight::MEDIUM),
                )
                .children(view.row.plan.as_ref().map(|plan| {
                    muted(format!("\u{a0}· {plan}"), overlay::USAGE_PANEL_NAME_SIZE).truncate()
                })),
        )
}

fn sign_in_pill(agent: &str, cx: &App) -> Div {
    let colors = cx.theme().colors();
    let selector = format!("usage-row-sign-in-{agent}");
    div()
        .debug_selector(move || selector)
        .flex_none()
        .px(px(10.))
        .py(px(1.))
        .rounded(px(overlay::USAGE_PANEL_ICON_RADIUS))
        .border_1()
        .border_color(colors.border)
        .bg(colors.element_background)
        .child(Label::new(t("Sign in")).size(LabelSize::XSmall))
}

/// The label, `--` and `Sign in` of a row without numbers, right of its name.
fn status_parts(view: &RowView, status: &Status, cx: &App) -> Vec<AnyElement> {
    let agent = view.row.agent.as_ref();
    let label = muted(status.text.clone(), overlay::USAGE_PANEL_STATUS_SIZE);
    let label = if view.compact {
        div().min_w_0().child(label.truncate())
    } else {
        div()
            .min_w_0()
            .when(status.dashes || status.sign_in, |label| label.flex_1())
            .child(label)
    };
    let selector = format!("usage-row-status-{agent}");
    let label = label.debug_selector(move || selector);
    // A compact label may be cut off, so it says itself on hover.
    let hint = status
        .hint
        .clone()
        .or_else(|| view.compact.then(|| status.text.clone()));
    let mut parts = vec![hinted(format!("usage-row-hint-{agent}"), hint, label)];
    if status.dashes {
        parts.push(
            h_flex()
                .flex_none()
                .w(rems_from_px(overlay::USAGE_PANEL_VALUE_WIDTH))
                .justify_end()
                .child(muted("--", overlay::USAGE_PANEL_VALUE_SIZE).weight(FontWeight::MEDIUM))
                .into_any_element(),
        );
    }
    if status.sign_in {
        parts.push(sign_in_pill(agent, cx).into_any_element());
    }
    parts
}

/// A line under the name, lined up with it.
fn indented() -> Div {
    div().pl(rems_from_px(overlay::USAGE_PANEL_INDENT))
}

pub(crate) fn render_row(
    view: RowView,
    on_click: ClickHandler,
    on_refresh: ClickHandler,
    on_reset: ClickHandler,
    cx: &App,
) -> AnyElement {
    let agent = view.row.agent.as_ref();
    let mut reset = view
        .row
        .reset
        .as_ref()
        .map(|button| reset_control(format!("usage-row-use-reset-{agent}"), button, on_reset));
    let reset_button_follows = reset.is_some();
    let refreshing = view.refreshing;
    // The name takes what is left where the right side stands at the end of the
    // row. An auto margin would do it too, but drops the gaps of the whole row.
    let name_fills = match &view.row.body {
        RowBody::Compact(_) => true,
        RowBody::Balance(_) => view.compact || reset.is_some(),
        RowBody::Status(_) | RowBody::Detailed { .. } => false,
    };
    let mut first = h_flex()
        .w_full()
        .gap(rems_from_px(overlay::USAGE_PANEL_ROW_GAP))
        .child(icon_box(view.row, cx))
        .child(
            name_and_plan(&view)
                .when(name_fills, |name| name.flex_1())
                .children(
                    view.row
                        .offers_refresh
                        .then(|| refresh_control(&view, on_refresh)),
                ),
        );
    let mut below = Vec::new();
    match &view.row.body {
        RowBody::Status(status) => {
            let parts = status_parts(&view, status, cx);
            let right = h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(8.))
                .when(view.compact, |right| right.justify_end())
                .children(parts);
            first = first.child(pulsing(agent, "status", refreshing, right));
            below.extend(status.second.as_ref().map(|second| {
                indented()
                    .child(muted(second.clone(), overlay::USAGE_PANEL_STATUS_SIZE))
                    .into_any_element()
            }));
        }
        RowBody::Balance(balance) if view.compact => {
            let right = div().child(
                text(balance.clone(), overlay::USAGE_PANEL_VALUE_SIZE).weight(FontWeight::MEDIUM),
            );
            first = first.child(
                div()
                    .flex_none()
                    .child(pulsing(agent, "balance", refreshing, right)),
            );
        }
        RowBody::Balance(balance) => below.push(pulsing(
            agent,
            "balance",
            refreshing,
            indented().child(muted(balance.clone(), overlay::USAGE_PANEL_STATUS_SIZE)),
        )),
        RowBody::Compact(usage) => {
            let right = summary(&view, usage, cx);
            // Before the numbers here, at the right of the row elsewhere.
            first = first.children(reset.take()).child(
                div()
                    .flex_none()
                    .child(pulsing(agent, "summary", refreshing, right)),
            );
        }
        RowBody::Detailed { reset, meters } => {
            first = first.children(reset.as_ref().map(|reset| {
                let line = div().child(muted(reset.clone(), overlay::USAGE_PANEL_STATUS_SIZE));
                pulsing(agent, "reset", refreshing, line)
            }));
            if reset_button_follows {
                first = first.child(div().flex_1());
            }
            let meters = indented()
                .flex()
                .flex_wrap()
                .gap_x(px(10.))
                .gap_y(px(4.))
                .children(
                    meters
                        .iter()
                        .enumerate()
                        .map(|(index, meter)| detail_meter(agent, index, meter, cx)),
                );
            below.push(pulsing(agent, "meters", refreshing, meters));
        }
    }
    let first = first.children(reset);
    let colors = cx.theme().colors();
    let selector = format!("usage-row-{agent}");
    let selected_selector = format!("usage-row-selected-{agent}");
    v_flex()
        .id(SharedString::from(format!("usage-row-{agent}")))
        .debug_selector(move || selector)
        .w_full()
        .relative()
        .px(rems_from_px(overlay::USAGE_PANEL_ROW_PADDING_X))
        .py(rems_from_px(overlay::USAGE_PANEL_ROW_PADDING_Y))
        .gap(px(4.))
        .cursor_pointer()
        .hover(|row| row.bg(colors.element_hover))
        .when(view.selected, |row| {
            row.bg(colors.element_selected).child(
                div()
                    .debug_selector(move || selected_selector)
                    .absolute()
                    .size_0(),
            )
        })
        .on_click(on_click)
        .child(first)
        .children(below)
        .into_any_element()
}
