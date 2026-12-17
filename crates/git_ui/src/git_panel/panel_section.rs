use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui::{AnyElement, AnyView, ClickEvent, ElementId, FontWeight, SharedString};
use ui::{Disclosure, SplitGrip, prelude::*};

/// The seam between two stacked sections: a draggable strip with the shared split grip. The id
/// doubles as the test selector, so a drag can find the handle without knowing its layout.
pub(crate) fn section_resize_handle<T: 'static>(
    id: &'static str,
    dragging: bool,
    payload: T,
) -> AnyElement {
    div()
        .id(id)
        .debug_selector(|| id.into())
        .w_full()
        .flex_none()
        .cursor_row_resize()
        .block_mouse_except_scroll()
        .on_drag(payload, |_, _, _, cx| cx.new(|_| gpui::Empty))
        .child(SplitGrip::new(gpui::Axis::Vertical).highlighted(dragging))
        .into_any_element()
}

/// The height a section's content was last drawn at. A section yields to a short dock, so this
/// can be less than the height it was dragged to, and a drag has to start from what is on screen:
/// from the stored height, the seam would stay put while that crawled down to the drawn one.
#[derive(Clone, Default)]
pub(crate) struct DrawnHeight(Rc<Cell<Option<Pixels>>>);

impl DrawnHeight {
    /// `stored`, or the drawn height when that is less.
    pub(crate) fn fit(&self, stored: Pixels) -> Pixels {
        self.0.get().map_or(stored, |drawn| stored.min(drawn))
    }

    /// Forgets the measurement of content that is not drawn: a section folded, or laid out where
    /// its height is not the one a drag changes, would otherwise hand a stale height to the next
    /// drag, which keeps it.
    pub(crate) fn clear(&self) {
        self.0.set(None);
    }

    /// Measures the element it is a child of, taking no room and no input. Read on the next
    /// drag rather than redrawn for, so it records without a notify.
    pub(crate) fn measure(&self) -> AnyElement {
        let drawn = self.0.clone();
        gpui::canvas(
            move |bounds, _, _| drawn.set(Some(bounds.size.height)),
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
        .into_any_element()
    }
}

pub(crate) const SECTION_HEADER_HEIGHT: Rems = rems(1.75);
const SECTION_HEADER_PADDING_LEFT: f32 = 10.;
const SECTION_HEADER_PADDING_RIGHT: f32 = 10.;

/// A collapsible section inside the git panel: disclosure triangle, label, an
/// optional count badge, a row of actions revealed on hover, and content that
/// folds away when collapsed.
#[derive(IntoElement)]
pub(crate) struct PanelSection {
    /// Names the header row, the disclosure and the hover group. Kept separate from `label`,
    /// which is display text and free to be reworded.
    id: SharedString,
    label: SharedString,
    /// Kept out of the uppercased label: a branch name's case is part of its name.
    detail: Option<SharedString>,
    /// Always visible, unlike `actions`; for a status that belongs to the section's title.
    trailing: Option<AnyElement>,
    expanded: bool,
    badge: Option<usize>,
    /// Whether the expanded content claims the panel's leftover height. Off by default, so a
    /// section is only as tall as its rows and sections cannot end up dividing the panel between
    /// themselves.
    fills_height: bool,
    /// A fixed content height. Set for sections whose content is unbounded (a commit log, a
    /// graph): they scroll inside this height instead of growing the panel.
    height: Option<Pixels>,
    drawn_height: Option<DrawnHeight>,
    /// Rendered on the section's top edge, above the header, so it sits on the boundary with the
    /// section that gives up the space rather than against the bottom of the panel.
    resize_handle: Option<AnyElement>,
    badge_tooltip: Option<Box<dyn Fn(&mut Window, &mut App) -> AnyView + 'static>>,
    on_badge_click: Option<Arc<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    actions: Vec<AnyElement>,
    on_toggle: Option<Arc<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    children: Vec<AnyElement>,
}

impl PanelSection {
    pub(crate) fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        expanded: bool,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            detail: None,
            trailing: None,
            expanded,
            badge: None,
            fills_height: false,
            height: None,
            drawn_height: None,
            resize_handle: None,
            badge_tooltip: None,
            on_badge_click: None,
            actions: Vec::new(),
            on_toggle: None,
            children: Vec::new(),
        }
    }

    pub(crate) fn detail(mut self, detail: impl Into<Option<String>>) -> Self {
        self.detail = detail.into().map(SharedString::from);
        self
    }

    pub(crate) fn trailing(mut self, trailing: impl IntoElement) -> Self {
        self.trailing = Some(trailing.into_any_element());
        self
    }

    pub(crate) fn badge(mut self, count: impl Into<Option<usize>>) -> Self {
        self.badge = count.into();
        self
    }

    /// Let this section's content take whatever height the panel has left. At most one section
    /// should claim it.
    pub(crate) fn fills_height(mut self) -> Self {
        debug_assert!(
            self.height.is_none(),
            "a section cannot both fill the panel and hold a fixed height"
        );
        self.fills_height = true;
        self
    }

    /// Pin the content to `height`, recording into `drawn` what it is drawn at, and hang
    /// `resize_handle` on it. The content is expected to manage its own scrolling; the box only
    /// clips. Mutually exclusive with [`Self::fills_height`].
    pub(crate) fn fixed_height(
        mut self,
        height: Pixels,
        drawn: &DrawnHeight,
        resize_handle: impl IntoElement,
    ) -> Self {
        debug_assert!(
            !self.fills_height,
            "a section cannot both fill the panel and hold a fixed height"
        );
        self.height = Some(height);
        self.drawn_height = Some(drawn.clone());
        self.resize_handle = Some(resize_handle.into_any_element());
        self
    }

    /// Makes the count badge itself actionable. The handler stops the click from reaching the
    /// header row, which would otherwise fold the section instead.
    pub(crate) fn on_badge_click(
        mut self,
        tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.badge_tooltip = Some(Box::new(tooltip));
        self.on_badge_click = Some(Arc::new(handler));
        self
    }

    pub(crate) fn actions(mut self, actions: impl IntoIterator<Item = AnyElement>) -> Self {
        self.actions.extend(actions);
        self
    }

    pub(crate) fn on_toggle(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_toggle = Some(Arc::new(handler));
        self
    }
}

impl ParentElement for PanelSection {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for PanelSection {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let hover_group = SharedString::from(format!("{}-hover", self.id));
        let disclosure_id = ElementId::Name(format!("{}-disclosure", self.id).into());
        let content_selector = format!("{}-content", self.id);
        let content_id = ElementId::Name(content_selector.clone().into());
        let expanded = self.expanded;
        if !expanded && let Some(drawn) = &self.drawn_height {
            drawn.clear();
        }
        let on_toggle = self.on_toggle;
        // Taken before the closures below capture the rest of `self`.
        let resize_handle = self.resize_handle;

        v_flex()
            .w_full()
            // Shrinkable, down to its header, rather than `flex_none`: in a dock too short for the
            // heights the sections were dragged to, a section that held its height ran past the
            // panel's bottom edge, and the list inside, sized to the height it was given rather
            // than the one on screen, could never scroll its last rows into view.
            .flex_shrink()
            .min_h(SECTION_HEADER_HEIGHT)
            // On the section's own top edge, which is the boundary it shares with the section above
            // — the section that yields the space. A handle under the content would put the last
            // section's handle against the bottom of the panel, and would grow a section downwards
            // while its top edge, the edge the pointer is on, stayed put.
            .when(expanded, |this| this.children(resize_handle))
            .child(
                h_flex()
                    .id(ElementId::Name(self.id))
                    .group(hover_group.clone())
                    .h(SECTION_HEADER_HEIGHT)
                    .w_full()
                    .flex_none()
                    .items_center()
                    .pl(px(SECTION_HEADER_PADDING_LEFT))
                    .pr(px(SECTION_HEADER_PADDING_RIGHT))
                    .gap_1()
                    .when_some(on_toggle.clone(), |this, on_toggle| {
                        this.cursor_pointer()
                            .on_click(move |event, window, cx| on_toggle(event, window, cx))
                    })
                    .child(Disclosure::new(disclosure_id, expanded).on_toggle_expanded(on_toggle))
                    .child(
                        h_flex()
                            .flex_1()
                            .gap_1()
                            .overflow_hidden()
                            .child(
                                Label::new(self.label.to_uppercase())
                                    .size(LabelSize::XSmall)
                                    .weight(FontWeight::SEMIBOLD)
                                    .color(Color::Muted)
                                    .line_height_style(LineHeightStyle::UiLabel)
                                    .single_line(),
                            )
                            .when_some(self.detail, |this, detail| {
                                this.child(
                                    Label::new(detail)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted)
                                        .line_height_style(LineHeightStyle::UiLabel)
                                        .truncate()
                                        .single_line(),
                                )
                            })
                            .when_some(self.badge.filter(|count| *count > 0), |this, count| {
                                let on_badge_click = self.on_badge_click;
                                this.child(
                                    h_flex()
                                        .id("badge")
                                        .flex_none()
                                        .px(px(6.))
                                        .rounded(px(9.))
                                        .bg(cx.theme().colors().element_background)
                                        .when_some(on_badge_click, |this, on_badge_click| {
                                            this.cursor_pointer()
                                                .hover(|this| {
                                                    this.bg(cx.theme().colors().element_hover)
                                                })
                                                .on_click(move |event, window, cx| {
                                                    cx.stop_propagation();
                                                    on_badge_click(event, window, cx);
                                                })
                                        })
                                        .when_some(self.badge_tooltip, |this, tooltip| {
                                            this.tooltip(tooltip)
                                        })
                                        .child(
                                            Label::new(count.to_string())
                                                .size(LabelSize::XSmall)
                                                .color(Color::Muted)
                                                .line_height_style(LineHeightStyle::UiLabel),
                                        ),
                                )
                            }),
                    )
                    .children(
                        self.trailing
                            .map(|trailing| div().flex_none().child(trailing)),
                    )
                    .when(!self.actions.is_empty(), |this| {
                        this.child(
                            h_flex()
                                .flex_none()
                                .gap_0p5()
                                .visible_on_hover(hover_group)
                                .children(self.actions),
                        )
                    }),
            )
            .when(expanded, |this| {
                let fills_height = self.fills_height;
                let height = self.height;
                let drawn_height = self.drawn_height;
                this.when(fills_height, |this| this.flex_1()).child(
                    v_flex()
                        .id(content_id)
                        .debug_selector(move || content_selector)
                        .when(fills_height, |this| this.flex_1().min_h_0())
                        .w_full()
                        // Clip in both cases: a fixed-height section's content scrolls itself
                        // (a `uniform_list`), and a second scroll region stacked on top of that
                        // would fight it for the wheel.
                        .when_some(height, |this, height| this.h(height))
                        .min_h_0()
                        .overflow_hidden()
                        .children(drawn_height.map(|drawn| drawn.measure()))
                        .children(self.children),
                )
            })
    }
}
