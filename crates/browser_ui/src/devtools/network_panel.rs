use editor::Editor;
use gpui::{
    ClickEvent, ClipboardItem, Context, DragMoveEvent, Empty, Entity, MouseButton, MouseDownEvent,
    Pixels, Render, ScrollStrategy, Subscription, Task, UniformListScrollHandle, WeakEntity,
    Window, uniform_list,
};
use i18n::{mark, t, tr};
use ui::{ContextMenu, ContextMenuEntry, Tooltip, prelude::*, right_click_menu};

use crate::browser_url::is_web_url;
use crate::browser_view::BrowserView;
use crate::devtools::devtools_copy::{curl_command, fetch_snippet, headers_text};
use crate::devtools::devtools_protocol::RequestKind;
use crate::devtools::devtools_store::{DevtoolsStore, RequestEntry};
use crate::devtools::devtools_ui::{
    ROW_HEIGHT, empty_state, request_icon, search_box, section_title, status_color, toolbar,
    toolbar_divider,
};
#[cfg(test)]
pub(crate) use crate::devtools::response_view::Body;
use crate::devtools::response_view::{
    BodySource, MAX_BODY_ANSWER_BYTES, ResponseView, body_source, page_body_script,
};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum KindFilter {
    All,
    FetchXhr,
    Document,
    Script,
    Stylesheet,
    Image,
    WebSocket,
    Other,
}

impl KindFilter {
    const ALL: [KindFilter; 8] = [
        KindFilter::All,
        KindFilter::FetchXhr,
        KindFilter::Document,
        KindFilter::Script,
        KindFilter::Stylesheet,
        KindFilter::Image,
        KindFilter::WebSocket,
        KindFilter::Other,
    ];

    fn label(self) -> &'static str {
        match self {
            KindFilter::All => t("All"),
            KindFilter::FetchXhr => "Fetch/XHR",
            KindFilter::Document => "Doc",
            KindFilter::Script => "JS",
            KindFilter::Stylesheet => "CSS",
            KindFilter::Image => "Img",
            KindFilter::WebSocket => "WS",
            KindFilter::Other => t("Other"),
        }
    }

    pub(crate) fn matches(self, kind: RequestKind) -> bool {
        match self {
            KindFilter::All => true,
            KindFilter::FetchXhr => matches!(kind, RequestKind::Fetch | RequestKind::Xhr),
            KindFilter::Document => kind == RequestKind::Document,
            KindFilter::Script => kind == RequestKind::Script,
            KindFilter::Stylesheet => kind == RequestKind::Stylesheet,
            KindFilter::Image => kind == RequestKind::Image,
            KindFilter::WebSocket => kind == RequestKind::WebSocket,
            KindFilter::Other => matches!(kind, RequestKind::Font | RequestKind::Other),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum SortBy {
    Start,
    Status,
    Size,
    Duration,
}

/// The part of a request the detail pane shows, as a browser's tabs there.
const DEFAULT_DETAIL_HEIGHT: Pixels = px(240.);
const MIN_DETAIL_HEIGHT: Pixels = px(80.);
/// What the toolbar, the column heads and a row of the list keep of the panel.
const MIN_LIST_HEIGHT: Pixels = px(80.);

/// The edge between the list and a request's detail, being dragged.
pub(crate) struct DraggedDetailEdge;

impl Render for DraggedDetailEdge {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// The detail's height with its top edge at `top` in a panel whose bottom
/// is `bottom` and height `panel_height`, kept between its least and most.
pub(crate) fn dragged_detail_height(top: Pixels, bottom: Pixels, panel_height: Pixels) -> Pixels {
    let most = (panel_height - MIN_LIST_HEIGHT).max(MIN_DETAIL_HEIGHT);
    (bottom - top).clamp(MIN_DETAIL_HEIGHT, most)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum DetailTab {
    Headers,
    Response,
    Timing,
}

pub(crate) struct NetworkPanel {
    store: Entity<DevtoolsStore>,
    tab: WeakEntity<BrowserView>,
    kind: KindFilter,
    sort: SortBy,
    descending: bool,
    filter: Entity<Editor>,
    selected: Option<u64>,
    detail_tab: DetailTab,
    scroll: UniformListScrollHandle,
    response: Option<Entity<ResponseView>>,
    /// The detail takes the whole panel, the list hidden.
    detail_expanded: bool,
    detail_height: Pixels,
    /// Where the pointer went down on the edge, and the edge's top then.
    edge_grab: Option<(Pixels, Pixels)>,
    pointer_down_y: Pixels,
    _copy_body: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl NetworkPanel {
    pub(crate) fn new(
        store: Entity<DevtoolsStore>,
        tab: WeakEntity<BrowserView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_translated_placeholder_text(mark("Filter URLs"), window, cx);
            editor
        });
        let subscriptions = vec![
            cx.observe(&store, |this, store, cx| {
                if let Some(id) = this.selected
                    && store.read(cx).request(id).is_none()
                {
                    this.select(None, cx);
                }
                cx.notify();
            }),
            cx.subscribe(&filter, |_, _, event: &editor::EditorEvent, cx| {
                if matches!(event, editor::EditorEvent::BufferEdited) {
                    cx.notify();
                }
            }),
        ];
        Self {
            store,
            tab,
            kind: KindFilter::All,
            sort: SortBy::Start,
            descending: false,
            filter,
            selected: None,
            detail_tab: DetailTab::Headers,
            scroll: UniformListScrollHandle::new(),
            response: None,
            detail_expanded: false,
            detail_height: DEFAULT_DETAIL_HEIGHT,
            edge_grab: None,
            pointer_down_y: px(0.),
            _copy_body: Task::ready(()),
            _subscriptions: subscriptions,
        }
    }

    /// The ids of the requests to list, in the chosen order.
    pub(crate) fn shown(&self, cx: &App) -> Vec<u64> {
        let query = self.filter.read(cx).text(cx).to_lowercase();
        let mut rows: Vec<&RequestEntry> = self
            .store
            .read(cx)
            .requests()
            .filter(|request| {
                self.kind.matches(request.kind)
                    && (query.is_empty() || request.url.to_lowercase().contains(&query))
            })
            .collect();
        let key = |request: &RequestEntry| -> f64 {
            match self.sort {
                SortBy::Start => request.start,
                SortBy::Status => request.status.map_or(-1., f64::from),
                SortBy::Size => request.size.map_or(-1., |size| size as f64),
                SortBy::Duration => request.duration.unwrap_or(-1.),
            }
        };
        rows.sort_by(|a, b| key(a).total_cmp(&key(b)));
        if self.descending {
            rows.reverse();
        }
        rows.into_iter().map(|request| request.id).collect()
    }

    pub(crate) fn set_kind(&mut self, kind: KindFilter, cx: &mut Context<Self>) {
        self.kind = kind;
        cx.notify();
    }

    pub(crate) fn sort_by(&mut self, sort: SortBy, cx: &mut Context<Self>) {
        if self.sort == sort {
            self.descending = !self.descending;
        } else {
            self.sort = sort;
            self.descending = sort != SortBy::Start;
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn body<'a>(&self, cx: &'a App) -> Option<&'a Body> {
        self.response
            .as_ref()
            .filter(|response| Some(response.read(cx).request_id()) == self.selected)
            .map(|response| response.read(cx).body())
    }

    /// Shows the request in full. A body the page kept is asked for at once,
    /// as that is cheap; loading one again waits for the Response tab.
    pub(crate) fn select(&mut self, id: Option<u64>, cx: &mut Context<Self>) {
        self.selected = id;
        self.response = None;
        if id.is_some() {
            let page_kept = id
                .and_then(|id| self.request(id, cx))
                .is_some_and(|request| body_source(&request) == Some(BodySource::Page));
            if page_kept || self.detail_tab == DetailTab::Response {
                self.ensure_response(cx);
            }
        }
        cx.notify();
    }

    fn ensure_response(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.selected.and_then(|id| self.request(id, cx)) else {
            return;
        };
        if self
            .response
            .as_ref()
            .is_some_and(|response| response.read(cx).request_id() == request.id)
        {
            return;
        }
        if body_source(&request).is_none() {
            return;
        }
        let tab = self.tab.clone();
        self.response = Some(cx.new(|cx| ResponseView::new(request, tab, cx)));
    }

    fn show_detail_tab(&mut self, tab: DetailTab, cx: &mut Context<Self>) {
        self.detail_tab = tab;
        if tab == DetailTab::Response {
            self.ensure_response(cx);
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn show_detail_tab_for_test(&mut self, tab: DetailTab, cx: &mut Context<Self>) {
        self.show_detail_tab(tab, cx);
    }

    #[cfg(test)]
    pub(crate) fn response(&self) -> Option<Entity<ResponseView>> {
        self.response.clone()
    }

    #[cfg(test)]
    pub(crate) fn selected(&self) -> Option<u64> {
        self.selected
    }

    #[cfg(test)]
    pub(crate) fn kind(&self) -> KindFilter {
        self.kind
    }

    /// Shows `id` and scrolls to it, clearing the filters that hide it.
    pub(crate) fn reveal(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = self.request(id, cx) else {
            return;
        };
        if !self.kind.matches(request.kind) {
            self.kind = KindFilter::All;
        }
        let query = self.filter.read(cx).text(cx).to_lowercase();
        if !request.url.to_lowercase().contains(&query) {
            self.filter
                .update(cx, |filter, cx| filter.set_text("", window, cx));
        }
        self.select(Some(id), cx);
        if let Some(row) = self.shown(cx).iter().position(|shown| *shown == id) {
            self.scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
    }

    fn request(&self, id: u64, cx: &App) -> Option<RequestEntry> {
        self.store.read(cx).request(id).cloned()
    }

    fn copy(&self, id: u64, text: fn(&RequestEntry) -> String, cx: &mut Context<Self>) {
        if let Some(request) = self.request(id, cx) {
            cx.write_to_clipboard(ClipboardItem::new_string(text(&request)));
        }
    }

    /// Copies the body the page kept, asking it again unless it is on show.
    pub(crate) fn copy_response(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(text) = self
            .response
            .as_ref()
            .map(|response| response.read(cx))
            .filter(|response| response.request_id() == id)
            .and_then(|response| response.shown_text())
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
            return;
        }
        let Some(tab) = self.tab.upgrade() else {
            return;
        };
        let Some(page_id) = self
            .request(id, cx)
            .and_then(|request| self.store.read(cx).page_body_id(&request))
        else {
            log::debug!("the page no longer holds the body of request {id}");
            return;
        };
        let answer =
            tab.read(cx)
                .run_page_script(&page_body_script(page_id), MAX_BODY_ANSWER_BYTES, cx);
        self._copy_body = cx.spawn(async move |_, cx| match answer.await {
            Ok(Some(text)) => {
                cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(text)))
            }
            Ok(None) => log::debug!("the page no longer holds the body of request {id}"),
            Err(error) => log::debug!("reading a request body to copy: {error:#}"),
        });
    }

    fn copy_all(&self, text: fn(&RequestEntry) -> String, separator: &str, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let all = self
            .shown(cx)
            .into_iter()
            .filter_map(|id| store.request(id).map(text))
            .collect::<Vec<_>>()
            .join(separator);
        cx.write_to_clipboard(ClipboardItem::new_string(all));
    }

    pub(crate) fn open_in_new_tab(&self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = self
            .request(id, cx)
            .filter(|request| is_web_url(&request.url))
        else {
            return;
        };
        if let Some(tab) = self.tab.upgrade() {
            tab.update(cx, |tab, cx| {
                tab.open_requested_window(request.url.to_string(), window, cx)
            });
        }
    }

    pub(crate) fn clear(&mut self, cx: &mut Context<Self>) {
        self.select(None, cx);
        self.store.update(cx, |store, cx| {
            store.clear_requests();
            cx.notify();
        });
    }

    fn click_row(
        &mut self,
        id: u64,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A click shows it and a double click opens it too, as a browser's
        // devtools do; the detail pane's close button hides it again.
        match event.click_count() {
            2 => self.open_in_new_tab(id, window, cx),
            _ if self.selected != Some(id) => self.select(Some(id), cx),
            _ => {}
        }
    }

    pub(crate) fn row_menu(
        panel: WeakEntity<Self>,
        id: u64,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<ContextMenu> {
        let request = panel
            .upgrade()
            .and_then(|panel| panel.read(cx).request(id, cx));
        let opens = request
            .as_ref()
            .is_some_and(|request| is_web_url(&request.url));
        let has_body = request.as_ref().is_some_and(|request| request.has_body)
            || panel.upgrade().is_some_and(|panel| {
                panel.read(cx).response.as_ref().is_some_and(|response| {
                    let response = response.read(cx);
                    response.request_id() == id && response.shown_text().is_some()
                })
            });
        let act = move |action: fn(&mut Self, u64, &mut Window, &mut Context<Self>)| {
            let panel = panel.clone();
            move |window: &mut Window, cx: &mut App| {
                panel
                    .update(cx, |panel, cx| action(panel, id, window, cx))
                    .ok();
            }
        };
        ContextMenu::build(window, cx, move |menu, _, _| {
            menu.item(
                ContextMenuEntry::new(t("Open in New Tab"))
                    .disabled(!opens)
                    .handler(act(|this, id, window, cx| {
                        this.open_in_new_tab(id, window, cx)
                    })),
            )
            .separator()
            .entry(
                t("Copy URL"),
                None,
                act(|this, id, _, cx| this.copy(id, |request| request.url.to_string(), cx)),
            )
            .entry(
                t("Copy as cURL (bash)"),
                None,
                act(|this, id, _, cx| this.copy(id, curl_command, cx)),
            )
            .entry(
                t("Copy as fetch"),
                None,
                act(|this, id, _, cx| this.copy(id, fetch_snippet, cx)),
            )
            .entry(
                t("Copy Request Headers"),
                None,
                act(|this, id, _, cx| {
                    this.copy(id, |request| headers_text(&request.request_headers), cx)
                }),
            )
            .entry(
                t("Copy Response Headers"),
                None,
                act(|this, id, _, cx| {
                    this.copy(id, |request| headers_text(&request.response_headers), cx)
                }),
            )
            .item(
                ContextMenuEntry::new(t("Copy Response"))
                    .disabled(!has_body)
                    .handler(act(|this, id, _, cx| this.copy_response(id, cx))),
            )
            .separator()
            .entry(
                t("Copy All URLs"),
                None,
                act(|this, _, _, cx| this.copy_all(|request| request.url.to_string(), "\n", cx)),
            )
            .entry(
                t("Copy All as cURL (bash)"),
                None,
                act(|this, _, _, cx| this.copy_all(curl_command, " ;\n", cx)),
            )
            .separator()
            .entry(t("Clear"), None, act(|this, _, _, cx| this.clear(cx)))
        })
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store.read(cx);
        let count = store.request_count();
        let dropped = store.dropped();
        toolbar(cx)
            .child(search_box(self.filter.clone(), px(160.), cx))
            .child(toolbar_divider(cx))
            .children(KindFilter::ALL.iter().enumerate().map(|(index, kind)| {
                let kind = *kind;
                Button::new(("network-kind", index), kind.label())
                    .label_size(LabelSize::XSmall)
                    .toggle_state(self.kind == kind)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_kind(kind, cx)))
            }))
            .child(div().flex_1())
            .child(toolbar_divider(cx))
            .child(
                Label::new(if dropped > 0 {
                    tr!("{count} requests, {dropped} dropped", count, dropped)
                } else {
                    tr!("{count} requests", count)
                })
                .size(LabelSize::XSmall)
                .color(Color::Muted),
            )
            .child(
                IconButton::new("network-clear", IconName::Trash)
                    .icon_size(IconSize::XSmall)
                    .tooltip(Tooltip::text(t("Clear")))
                    .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
            )
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let column =
            |label: &'static str, sort: SortBy, width: Option<f32>, cx: &mut Context<Self>| {
                let arrow = if self.sort != sort {
                    ""
                } else if self.descending {
                    " ↓"
                } else {
                    " ↑"
                };
                div()
                    .id(label)
                    .when_some(width, |this, width| this.w(px(width)).flex_none())
                    .when(width.is_none(), |this| this.flex_1().min_w_0())
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.sort_by(sort, cx)))
                    .child(
                        Label::new(format!("{label}{arrow}"))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
            };
        h_flex()
            .flex_none()
            .h(px(22.))
            .px_3()
            .gap_2()
            .bg(cx.theme().colors().title_bar_background)
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(column(t("Status"), SortBy::Status, Some(48.), cx))
            .child(column(t("Name"), SortBy::Start, None, cx))
            .child(column(t("Size"), SortBy::Size, Some(64.), cx))
            .child(column(t("Time"), SortBy::Duration, Some(64.), cx))
    }

    fn render_detail(&self, request: RequestEntry, cx: &mut Context<Self>) -> impl IntoElement {
        let headers = |title: &'static str, headers: &[(SharedString, SharedString)]| {
            v_flex()
                .gap_1()
                .child(section_title(IconName::ListTree, title))
                .when(headers.is_empty(), |this| {
                    this.child(
                        Label::new(t("None recorded"))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                })
                .children(headers.iter().map(|(name, value)| {
                    h_flex()
                        .items_start()
                        .gap_2()
                        .pl_4()
                        .child(
                            div().w(px(160.)).flex_none().child(
                                Label::new(name.clone())
                                    .size(LabelSize::XSmall)
                                    .buffer_font(cx)
                                    .color(Color::Muted),
                            ),
                        )
                        .child(
                            div().flex_1().min_w_0().child(
                                Label::new(value.clone())
                                    .size(LabelSize::XSmall)
                                    .buffer_font(cx),
                            ),
                        )
                }))
        };
        let status = match (&request.error, request.status) {
            (Some(error), _) => error.to_string(),
            (None, Some(status)) => format!("{status} {}", request.status_text),
            (None, None) => t("Pending").to_string(),
        };
        let tabs = [
            (DetailTab::Headers, t("Headers")),
            (DetailTab::Response, t("Response")),
            (DetailTab::Timing, t("Timing")),
        ];
        let content = match self.detail_tab {
            DetailTab::Headers => v_flex()
                .gap_3()
                .child(
                    v_flex()
                        .gap_1()
                        .child(section_title(IconName::Info, t("General")))
                        .child(
                            h_flex()
                                .pl_4()
                                .gap_2()
                                .child(
                                    Label::new(request.method.clone())
                                        .size(LabelSize::XSmall)
                                        .buffer_font(cx)
                                        .color(Color::Accent),
                                )
                                .child(
                                    div().flex_1().min_w_0().child(
                                        Label::new(request.url.clone())
                                            .size(LabelSize::XSmall)
                                            .buffer_font(cx),
                                    ),
                                ),
                        )
                        .child(
                            h_flex()
                                .pl_4()
                                .gap_1()
                                .child(
                                    Icon::new(if request.failed() {
                                        IconName::XCircle
                                    } else {
                                        IconName::Check
                                    })
                                    .size(IconSize::XSmall)
                                    .color(status_color(request.status, request.failed())),
                                )
                                .child(
                                    Label::new(status)
                                        .size(LabelSize::XSmall)
                                        .color(status_color(request.status, request.failed())),
                                ),
                        ),
                )
                .when_some(request.frames, |this, frames| {
                    this.child(Label::new(tr!("{frames} frames", frames)).size(LabelSize::XSmall))
                })
                .child(headers(t("Request headers"), &request.request_headers))
                .child(headers(t("Response headers"), &request.response_headers)),
            DetailTab::Response => match self.response.clone() {
                Some(response) => div().size_full().child(response),
                None => {
                    let id = request.id;
                    let opens = is_web_url(&request.url) && request.kind != RequestKind::WebSocket;
                    v_flex()
                        .gap_1()
                        .child(
                            Label::new(missing_body_note(&request))
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                        .when(opens, |this| {
                            this.child(
                                Button::new("network-detail-open", t("Open in New Tab"))
                                    .label_size(LabelSize::XSmall)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_in_new_tab(id, window, cx)
                                    })),
                            )
                        })
                }
            },
            DetailTab::Timing => {
                let row = |name: &'static str, value: String| {
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .w(px(110.))
                                .child(Label::new(name).size(LabelSize::XSmall)),
                        )
                        .child(Label::new(value).size(LabelSize::XSmall).buffer_font(cx))
                };
                v_flex()
                    .gap_0p5()
                    .child(row(t("Started at"), format_duration(Some(request.start))))
                    .child(row(t("Duration"), format_duration(request.duration)))
                    .child(row(t("Size"), format_size(request.size)))
                    .child(
                        Label::new(t("Times count from when the page started loading"))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
            }
        };
        let expanded = self.detail_expanded;
        let scrolls = self.detail_tab != DetailTab::Response;
        v_flex()
            .debug_selector(|| "browser-network-detail-pane".into())
            .when(expanded, |this| this.flex_1().min_h_0())
            .when(!expanded, |this| {
                // Shrinks before the panel overflows; the list gives way first.
                this.flex_shrink()
                    .h(self.detail_height)
                    .min_h(MIN_DETAIL_HEIGHT)
            })
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .when(!expanded, |this| {
                this.child(
                    div()
                        .id("network-detail-edge")
                        .flex_none()
                        .w_full()
                        .h(px(5.))
                        .mb(px(-5.))
                        .cursor_ns_resize()
                        .hover(|style| style.bg(cx.theme().colors().border_focused))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, event: &MouseDownEvent, _, _| {
                                this.pointer_down_y = event.position.y;
                            }),
                        )
                        // GPUI measures `offset` from where the drag began, past its
                        // threshold, so the edge's top is found from the pointer now.
                        .on_drag(DraggedDetailEdge, {
                            let panel = cx.weak_entity();
                            move |_, offset, window, cx| {
                                let edge_top = window.mouse_position().y - offset.y;
                                panel
                                    .update(cx, |panel, _| {
                                        panel.edge_grab = Some((panel.pointer_down_y, edge_top));
                                    })
                                    .ok();
                                cx.new(|_| DraggedDetailEdge)
                            }
                        })
                        .tooltip(Tooltip::text(t("Drag to size the detail"))),
                )
            })
            .child(
                h_flex()
                    .flex_none()
                    .px_2()
                    .py_0p5()
                    .gap_0p5()
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .children(tabs.into_iter().map(|(tab, label)| {
                        Button::new(("network-detail-tab", tab as usize), label)
                            .start_icon(
                                Icon::new(match tab {
                                    DetailTab::Headers => IconName::ListTree,
                                    DetailTab::Response => IconName::FileCode,
                                    DetailTab::Timing => IconName::Clock,
                                })
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                            )
                            .label_size(LabelSize::XSmall)
                            .toggle_state(self.detail_tab == tab)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.show_detail_tab(tab, cx)),
                            )
                    }))
                    .child(div().flex_1())
                    .child(
                        IconButton::new(
                            "network-detail-expand",
                            if expanded {
                                IconName::Minimize
                            } else {
                                IconName::Maximize
                            },
                        )
                        .icon_size(IconSize::XSmall)
                        .tooltip(Tooltip::text(if expanded {
                            t("Show the list")
                        } else {
                            t("Fill the panel")
                        }))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.detail_expanded = !this.detail_expanded;
                            cx.notify();
                        })),
                    )
                    .child(
                        IconButton::new("network-detail-close", IconName::Close)
                            .icon_size(IconSize::XSmall)
                            .tooltip(Tooltip::text(t("Close")))
                            .on_click(cx.listener(|this, _, _, cx| this.select(None, cx))),
                    ),
            )
            .child(
                v_flex()
                    .id("network-detail")
                    .debug_selector(|| "browser-network-detail".into())
                    .flex_1()
                    .min_h_0()
                    .when(scrolls, |this| this.overflow_y_scroll())
                    .px_3()
                    .py_2()
                    .child(content),
            )
    }
}

/// Why the Response tab has no body to show for `request`.
pub(crate) fn missing_body_note(request: &RequestEntry) -> &'static str {
    if request.status.is_none() && request.error.is_none() {
        return t("Waiting for the answer");
    }
    if request.failed() {
        return t("The request failed, so there is no body");
    }
    match request.kind {
        RequestKind::WebSocket => t("A WebSocket's frames are counted, not kept"),
        _ => t("Not kept by the page, and only a GET is sent again to read its body"),
    }
}

pub(crate) fn short_name(url: &str) -> &str {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let trimmed = without_query.trim_end_matches('/');
    match trimmed.rsplit_once('/') {
        Some((_, last)) if !last.is_empty() => last,
        _ => url,
    }
}

pub(crate) fn format_size(size: Option<u64>) -> String {
    match size {
        None => "—".into(),
        Some(size) if size < 1024 => format!("{size} B"),
        Some(size) if size < 1024 * 1024 => format!("{:.1} KB", size as f64 / 1024.),
        Some(size) => format!("{:.1} MB", size as f64 / (1024. * 1024.)),
    }
}

pub(crate) fn format_duration(milliseconds: Option<f64>) -> String {
    match milliseconds {
        None => "—".into(),
        Some(ms) if ms < 1000. => format!("{ms:.0} ms"),
        Some(ms) => format!("{:.2} s", ms / 1000.),
    }
}

fn render_row(
    request: &RequestEntry,
    selected: bool,
    cx: &mut Context<NetworkPanel>,
) -> AnyElement {
    let colors = cx.theme().colors();
    let id = request.id;
    let failed = request.failed();
    let status = match (&request.error, request.status) {
        (Some(_), _) => t("Failed").to_string(),
        (None, Some(status)) => status.to_string(),
        (None, None) => "…".to_string(),
    };
    let text_color = if failed { Color::Error } else { Color::Default };
    let panel = cx.weak_entity();
    let row = h_flex()
        .id(("network-row", id as usize))
        .w_full()
        .h(ROW_HEIGHT)
        .px_3()
        .gap_2()
        .border_b_1()
        .border_color(colors.border_variant)
        .hover(|style| style.bg(colors.element_hover))
        .when(selected, |this| this.bg(colors.element_selected))
        .on_click(cx.listener(move |this, event, window, cx| this.click_row(id, event, window, cx)))
        .child(
            div().w(px(48.)).flex_none().child(
                Label::new(status)
                    .size(LabelSize::XSmall)
                    .color(status_color(request.status, failed)),
            ),
        )
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_1p5()
                .child(
                    Icon::new(request_icon(request.kind))
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                )
                .when(request.method != "GET", |this| {
                    this.child(
                        Label::new(request.method.clone())
                            .size(LabelSize::XSmall)
                            .buffer_font(cx)
                            .color(Color::Accent),
                    )
                })
                .child(
                    div().flex_1().min_w_0().child(
                        Label::new(short_name(&request.url).to_string())
                            .size(LabelSize::Small)
                            .color(text_color)
                            .single_line()
                            .truncate(),
                    ),
                ),
        )
        .child(
            div()
                .w(px(64.))
                .flex_none()
                .child(Label::new(format_size(request.size)).size(LabelSize::XSmall)),
        )
        .child(
            div()
                .w(px(64.))
                .flex_none()
                .child(Label::new(format_duration(request.duration)).size(LabelSize::XSmall)),
        )
        .into_any_element();
    right_click_menu(("network-row-menu", id as usize))
        .trigger(move |_, _, _| row)
        .menu(move |window, cx| NetworkPanel::row_menu(panel.clone(), id, window, cx))
        .into_any_element()
}

impl Render for NetworkPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.shown(cx);
        let selected = self
            .selected
            .and_then(|id| self.store.read(cx).request(id).cloned());
        let selected_id = self.selected;
        let list_hidden = self.detail_expanded && selected.is_some();
        v_flex()
            .size_full()
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<DraggedDetailEdge>, _, cx| {
                    let Some((down_y, edge_top)) = this.edge_grab else {
                        return;
                    };
                    // The edge sits under the detail's 1px top border.
                    let top = edge_top - px(1.) + (event.event.position.y - down_y);
                    let height =
                        dragged_detail_height(top, event.bounds.bottom(), event.bounds.size.height);
                    if height != this.detail_height {
                        this.detail_height = height;
                        cx.notify();
                    }
                }),
            )
            .child(self.render_toolbar(cx))
            .when(!list_hidden, |this| this.child(self.render_header(cx)))
            .when(!list_hidden, |this| {
                this.child(if shown.is_empty() {
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(empty_state(
                            IconName::ArrowRightLeft,
                            t("No requests"),
                            Some(t("Requests the page makes show up here")),
                        ))
                        .into_any_element()
                } else {
                    uniform_list(
                        "network-rows",
                        shown.len(),
                        cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                            let store = this.store.clone();
                            let rows: Vec<RequestEntry> = range
                                .filter_map(|row| store.read(cx).request(*shown.get(row)?).cloned())
                                .collect();
                            rows.iter()
                                .map(|request| {
                                    render_row(request, selected_id == Some(request.id), cx)
                                })
                                .collect()
                        }),
                    )
                    .track_scroll(&self.scroll)
                    .flex_1()
                    .min_h_0()
                    .into_any_element()
                })
            })
            .when_some(selected, |this, request| {
                this.child(self.render_detail(request, cx))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_body_is_explained_by_what_loaded_it() {
        let request = |kind: RequestKind, status: Option<u16>| RequestEntry {
            id: 1,
            epoch: 0,
            method: "GET".into(),
            url: "https://a.test/x".into(),
            kind,
            request_headers: Vec::new(),
            response_headers: Vec::new(),
            status,
            status_assumed: false,
            status_text: "".into(),
            error: None,
            size: None,
            start: 0.,
            duration: None,
            has_body: false,
            frames: None,
        };
        assert_eq!(
            missing_body_note(&request(RequestKind::Fetch, None)),
            "Waiting for the answer"
        );
        assert!(missing_body_note(&request(RequestKind::Xhr, Some(200))).starts_with("Not kept"));
        let mut failed = request(RequestKind::Image, Some(200));
        failed.error = Some("blocked".into());
        assert!(missing_body_note(&failed).starts_with("The request failed"));
        assert!(missing_body_note(&request(RequestKind::WebSocket, Some(101))).contains("frames"));
    }

    #[test]
    fn a_short_name_is_the_last_path_segment() {
        assert_eq!(short_name("https://a.test/api/items?page=2"), "items");
        assert_eq!(short_name("https://a.test/api/items/"), "items");
        assert_eq!(
            short_name("https://a.test/"),
            "a.test",
            "a site's root shows its host"
        );
        assert_eq!(short_name("about:blank"), "about:blank");
    }

    #[test]
    fn sizes_and_times_read_naturally() {
        assert_eq!(format_size(None), "—");
        assert_eq!(format_size(Some(1023)), "1023 B");
        assert_eq!(format_size(Some(1536)), "1.5 KB");
        assert_eq!(format_size(Some(3 * 1024 * 1024)), "3.0 MB");
        assert_eq!(format_duration(Some(999.4)), "999 ms");
        assert_eq!(format_duration(Some(1500.)), "1.50 s");
    }
}
