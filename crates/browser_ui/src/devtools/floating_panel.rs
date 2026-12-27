use gpui::{AnyView, Context, DragMoveEvent, Empty, MouseButton, MouseDownEvent, Render, Window};
use i18n::t;
use ui::{IconButton, IconButtonShape, Tooltip, prelude::*};

use crate::browser_view::BrowserView;
use crate::devtools::console_panel::ConsolePanel;
use crate::devtools::devtools_panels::{PanelDrag, PanelKind};
use crate::devtools::network_panel::NetworkPanel;
use crate::devtools::performance_panel::PerformancePanel;
use crate::devtools::storage_panel::StoragePanel;

const HEADER_HEIGHT: f32 = 28.;
const EDGE: f32 = 6.;

/// What a drag on a panel carries; it draws nothing under the mouse, since the
/// panel itself follows.
#[derive(Clone)]
pub(crate) struct DraggedPanel;

impl Render for DraggedPanel {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

impl BrowserView {
    pub(crate) fn toggle_devtools_panel(
        &mut self,
        kind: PanelKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.devtools_panels.toggle(kind);
        if self.devtools_panels.is_open(kind) {
            let view = self.make_panel_view(kind, window, cx);
            self.devtools_panel_views.insert(kind, view);
        } else {
            self.devtools_panel_views.remove(&kind);
        }
        cx.notify();
    }

    /// Opens the Network panel, or brings it forward, with `id` shown in it.
    pub(crate) fn reveal_request(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if !self.devtools_panels.is_open(PanelKind::Network) {
            self.toggle_devtools_panel(PanelKind::Network, window, cx);
        }
        self.devtools_panels.raise(PanelKind::Network);
        if let Some(network) = self
            .devtools_panel_views
            .get(&PanelKind::Network)
            .and_then(|view| view.clone().downcast::<NetworkPanel>().ok())
        {
            // Deferred: showing a request asks this tab's page for its body,
            // and the tab is being updated now.
            window.defer(cx, move |window, cx| {
                network.update(cx, |network, cx| network.reveal(id, window, cx));
            });
        }
        cx.notify();
    }

    pub(crate) fn close_devtools_panel(&mut self, kind: PanelKind, cx: &mut Context<Self>) {
        self.devtools_panels.close(kind);
        self.devtools_panel_views.remove(&kind);
        if kind == PanelKind::Notes {
            self.stop_picking(cx);
        }
        cx.notify();
    }

    fn make_panel_view(
        &self,
        kind: PanelKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyView {
        let store = self.devtools.clone();
        let tab = cx.weak_entity();
        match kind {
            PanelKind::Console => cx
                .new(|cx| ConsolePanel::new(store, tab, window, cx))
                .into(),
            PanelKind::Network => cx
                .new(|cx| NetworkPanel::new(store, tab, window, cx))
                .into(),
            PanelKind::Storage => cx.new(|cx| StoragePanel::new(tab, window, cx)).into(),
            PanelKind::Performance => cx.new(|cx| PerformancePanel::new(store, tab, cx)).into(),
            PanelKind::Notes => self.design_notes.clone().into(),
        }
    }

    /// The open panels, drawn over the page in their order, and the listener
    /// that moves or resizes the one being dragged.
    pub(crate) fn render_devtools_panels(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let area = self.page_area_size();
        self.devtools_panels
            .open_panels()
            .iter()
            .filter_map(|kind| {
                let view = self.devtools_panel_views.get(kind)?.clone();
                Some(self.render_panel(*kind, view, area, cx).into_any_element())
            })
            .collect()
    }

    pub(crate) fn follow_panel_drag(
        &mut self,
        event: &DragMoveEvent<DraggedPanel>,
        cx: &mut Context<Self>,
    ) {
        let mouse = event.event.position - event.bounds.origin;
        if self.devtools_panels.drag_to(mouse, event.bounds.size) {
            cx.notify();
        }
    }

    fn render_panel(
        &self,
        kind: PanelKind,
        view: AnyView,
        area: gpui::Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let frame = self.devtools_panels.frame(kind, area);
        let colors = cx.theme().colors();
        let (background, border, border_variant, header_background) = (
            colors.elevated_surface_background,
            colors.border,
            colors.border_variant,
            colors.title_bar_background,
        );
        let edge = |id: &'static str, drag: PanelDrag, cx: &mut Context<Self>| {
            div()
                .id((id, kind.index()))
                .absolute()
                .on_mouse_down(MouseButton::Left, start_drag(kind, drag, cx))
                .on_drag(DraggedPanel, |dragged, _, _, cx| {
                    cx.new(|_| dragged.clone())
                })
        };
        v_flex()
            .id(("browser-devtools-panel", kind.index()))
            .debug_selector(move || format!("browser-devtools-panel-{}", kind.title()))
            .key_context("BrowserDevtoolsPanel")
            .absolute()
            .left(frame.origin.x)
            .top(frame.origin.y)
            .w(frame.size.width)
            .h(frame.size.height)
            .occlude_in_place()
            .bg(background)
            .border_1()
            .border_color(border)
            .rounded_md()
            .shadow_lg()
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _window, cx| {
                    if this.devtools_panels.raise(kind) {
                        cx.notify();
                    }
                }),
            )
            .on_action(cx.listener(move |this, _: &menu::Cancel, _window, cx| {
                this.close_devtools_panel(kind, cx)
            }))
            .child(
                h_flex()
                    .id(("browser-devtools-panel-header", kind.index()))
                    .debug_selector(move || format!("browser-devtools-header-{}", kind.title()))
                    .flex_none()
                    .h(px(HEADER_HEIGHT))
                    .pl_2()
                    .pr_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(border_variant)
                    .bg(header_background)
                    .cursor_move()
                    .on_mouse_down(MouseButton::Left, start_drag(kind, PanelDrag::Move, cx))
                    .on_drag(DraggedPanel, |dragged, _, _, cx| {
                        cx.new(|_| dragged.clone())
                    })
                    .child(
                        Label::new(kind.title())
                            .size(LabelSize::Small)
                            .weight(gpui::FontWeight::SEMIBOLD),
                    )
                    .child(div().flex_1())
                    .child(
                        IconButton::new(("browser-devtools-close", kind.index()), IconName::Close)
                            .shape(IconButtonShape::Square)
                            .icon_size(IconSize::XSmall)
                            .tooltip(Tooltip::text(t("Close")))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                cx.stop_propagation();
                                this.close_devtools_panel(kind, cx)
                            })),
                    ),
            )
            .child(div().flex_1().min_h_0().child(view))
            .child(
                edge(
                    "browser-devtools-resize-right",
                    PanelDrag::Resize {
                        width: true,
                        height: false,
                    },
                    cx,
                )
                .top(px(HEADER_HEIGHT))
                .right_0()
                .bottom(px(EDGE))
                .w(px(EDGE))
                .cursor_ew_resize(),
            )
            .child(
                edge(
                    "browser-devtools-resize-bottom",
                    PanelDrag::Resize {
                        width: false,
                        height: true,
                    },
                    cx,
                )
                .left_0()
                .right(px(EDGE))
                .bottom_0()
                .h(px(EDGE))
                .cursor_ns_resize(),
            )
            .child(
                edge(
                    "browser-devtools-resize-corner",
                    PanelDrag::Resize {
                        width: true,
                        height: true,
                    },
                    cx,
                )
                .debug_selector(move || format!("browser-devtools-corner-{}", kind.title()))
                .right_0()
                .bottom_0()
                .size(px(EDGE * 2.))
                .cursor_nwse_resize(),
            )
    }
}

fn start_drag(
    kind: PanelKind,
    drag: PanelDrag,
    cx: &mut Context<BrowserView>,
) -> impl Fn(&MouseDownEvent, &mut Window, &mut gpui::App) + 'static {
    cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
        // Measured from the page area's top left, as the drag listener on the
        // page area measures the mouse.
        let mouse = event.position - this.page_area_origin();
        let area = this.page_area_size();
        this.devtools_panels.start_drag(kind, drag, mouse, area);
        cx.notify();
    })
}

pub(crate) fn badge_label(count: usize) -> Option<SharedString> {
    match count {
        0 => None,
        1..=99 => Some(count.to_string().into()),
        _ => Some("99+".into()),
    }
}
