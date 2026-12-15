//! Pieces the devtools panels share, so their toolbars, search boxes and
//! empty states line up the same in every panel.

use editor::Editor;
use gpui::{App, Div, Entity, Pixels};
use ui::prelude::*;

use crate::devtools::devtools_protocol::RequestKind;

pub(crate) const ROW_HEIGHT: Pixels = px(24.);

/// The strip of controls across the top of a panel.
pub(crate) fn toolbar(cx: &App) -> Div {
    h_flex()
        .flex_none()
        .flex_wrap()
        .items_center()
        .min_h(px(30.))
        .px_2()
        .py_1()
        .gap_1()
        .border_b_1()
        .border_color(cx.theme().colors().border_variant)
}

/// A single-line editor framed as a search field, a magnifier before it.
pub(crate) fn search_box(editor: Entity<Editor>, width: Pixels, cx: &App) -> Div {
    let colors = cx.theme().colors();
    h_flex()
        .w(width)
        .min_w(px(80.))
        .h(px(22.))
        .px_1p5()
        .gap_1()
        .rounded_sm()
        .border_1()
        .border_color(colors.border_variant)
        .bg(colors.editor_background)
        .child(
            Icon::new(IconName::MagnifyingGlass)
                .size(IconSize::XSmall)
                .color(Color::Muted),
        )
        .child(div().flex_1().min_w_0().child(editor))
}

/// A thin upright line between groups of toolbar controls.
pub(crate) fn toolbar_divider(cx: &App) -> Div {
    div()
        .flex_none()
        .w_px()
        .h(px(14.))
        .mx_0p5()
        .bg(cx.theme().colors().border_variant)
}

/// What a panel shows with nothing in it: an icon, a line, and a hint.
pub(crate) fn empty_state(icon: IconName, title: &'static str, hint: Option<&'static str>) -> Div {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_1p5()
        .p_4()
        .child(Icon::new(icon).size(IconSize::Medium).color(Color::Muted))
        .child(Label::new(title).size(LabelSize::Small).color(Color::Muted))
        .when_some(hint, |this, hint| {
            this.child(
                Label::new(hint)
                    .size(LabelSize::XSmall)
                    .color(Color::Placeholder),
            )
        })
}

/// A small muted heading over a group, with an icon before it.
pub(crate) fn section_title(icon: IconName, title: impl Into<SharedString>) -> impl IntoElement {
    h_flex()
        .gap_1()
        .child(Icon::new(icon).size(IconSize::XSmall).color(Color::Muted))
        .child(
            Label::new(title)
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        )
}

pub(crate) fn request_icon(kind: RequestKind) -> IconName {
    match kind {
        RequestKind::Fetch | RequestKind::Xhr => IconName::ArrowRightLeft,
        RequestKind::Document => IconName::FileDoc,
        RequestKind::Script => IconName::FileCode,
        RequestKind::Stylesheet => IconName::Palette,
        RequestKind::Image => IconName::Image,
        RequestKind::Font => IconName::Font,
        RequestKind::WebSocket => IconName::Link,
        _ => IconName::File,
    }
}

/// A status as a colour: green for success, muted for a redirect or a wait,
/// red for a failure.
pub(crate) fn status_color(status: Option<u16>, failed: bool) -> Color {
    match status {
        _ if failed => Color::Error,
        Some(200..=299) => Color::Success,
        _ => Color::Muted,
    }
}
