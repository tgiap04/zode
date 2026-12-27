use gpui::{ClipboardItem, Context, Entity, Render, Subscription, WeakEntity, Window};
use i18n::t;
use ui::{ContextMenu, ContextMenuEntry, Tooltip, prelude::*, right_click_menu};

use crate::devtools::devtools_ui::section_title;

use crate::browser_url::is_web_url;
use crate::browser_view::BrowserView;
use crate::devtools::devtools_protocol::VitalName;
use crate::devtools::devtools_store::{DevtoolsStore, RequestEntry};
use crate::devtools::network_panel::{format_duration, format_size, short_name};

const SLOWEST_SHOWN: usize = 10;

/// web.dev's limits: at or under the first is good, over the second is poor.
fn limits(vital: VitalName) -> (f64, f64) {
    match vital {
        VitalName::Lcp => (2500., 4000.),
        VitalName::Cls => (0.1, 0.25),
        VitalName::Inp => (200., 500.),
    }
}

pub(crate) fn rating(vital: VitalName, value: f64) -> Color {
    let (good, poor) = limits(vital);
    if value <= good {
        Color::Success
    } else if value <= poor {
        Color::Warning
    } else {
        Color::Error
    }
}

/// Ranks by reference and copies only the few shown: the panel redraws with
/// every batch while the store holds up to 500 requests with their headers.
pub(crate) fn slowest<'a>(requests: impl Iterator<Item = &'a RequestEntry>) -> Vec<RequestEntry> {
    let mut finished: Vec<(f64, &RequestEntry)> = requests
        .filter_map(|request| Some((request.duration?, request)))
        .collect();
    finished.sort_by(|a, b| b.0.total_cmp(&a.0));
    finished
        .into_iter()
        .take(SLOWEST_SHOWN)
        .map(|(_, request)| request.clone())
        .collect()
}

pub(crate) struct PerformancePanel {
    store: Entity<DevtoolsStore>,
    tab: WeakEntity<BrowserView>,
    _subscription: Subscription,
}

impl PerformancePanel {
    pub(crate) fn new(
        store: Entity<DevtoolsStore>,
        tab: WeakEntity<BrowserView>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.observe(&store, |_, _, cx| cx.notify());
        Self {
            store,
            tab,
            _subscription: subscription,
        }
    }

    /// Shows the request in the Network panel, opening it if need be. Deferred:
    /// opening a panel updates the tab, which may be drawing this one.
    pub(crate) fn reveal_in_network(&self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.tab.clone();
        window.defer(cx, move |window, cx| {
            tab.update(cx, |tab, cx| tab.reveal_request(id, window, cx))
                .ok();
        });
    }

    fn open_in_new_tab(&self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(url) = self
            .store
            .read(cx)
            .request(id)
            .map(|request| request.url.to_string())
            .filter(|url| is_web_url(url))
        else {
            return;
        };
        if let Some(tab) = self.tab.upgrade() {
            tab.update(cx, |tab, cx| tab.open_requested_window(url, window, cx));
        }
    }

    fn copy_url(&self, id: u64, cx: &mut Context<Self>) {
        if let Some(request) = self.store.read(cx).request(id) {
            cx.write_to_clipboard(ClipboardItem::new_string(request.url.to_string()));
        }
    }

    pub(crate) fn request_menu(
        panel: WeakEntity<Self>,
        id: u64,
        opens: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<ContextMenu> {
        let act = move |action: fn(&mut Self, u64, &mut Window, &mut Context<Self>)| {
            let panel = panel.clone();
            move |window: &mut Window, cx: &mut App| {
                panel
                    .update(cx, |panel, cx| action(panel, id, window, cx))
                    .ok();
            }
        };
        ContextMenu::build(window, cx, move |menu, _, _| {
            menu.entry(
                t("Reveal in Network Panel"),
                None,
                act(|this, id, window, cx| this.reveal_in_network(id, window, cx)),
            )
            .item(
                ContextMenuEntry::new(t("Open in New Tab"))
                    .disabled(!opens)
                    .handler(act(|this, id, window, cx| {
                        this.open_in_new_tab(id, window, cx)
                    })),
            )
            .entry(
                t("Copy URL"),
                None,
                act(|this, id, _, cx| this.copy_url(id, cx)),
            )
        })
    }
}

fn section(icon: IconName, title: &'static str) -> Div {
    v_flex().gap_1p5().child(section_title(icon, title))
}

fn metric(name: &'static str, value: String, color: Color) -> impl IntoElement {
    h_flex()
        .pl_4()
        .gap_2()
        .child(
            div()
                .w(px(150.))
                .child(Label::new(name).size(LabelSize::Small)),
        )
        .child(Label::new(value).size(LabelSize::Small).color(color))
}

impl Render for PerformancePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.store.read(cx);
        let vitals = store.vitals().clone();
        let slow = slowest(store.requests());
        let vital = |name: VitalName, label: &'static str| {
            let value = vitals.values.get(&name).copied();
            let text = match (name, value) {
                (_, None) => t("Not measured yet").to_string(),
                (VitalName::Cls, Some(value)) => format!("{value:.3}"),
                (_, Some(value)) => format_duration(Some(value)),
            };
            let color = value.map_or(Color::Muted, |value| rating(name, value));
            metric(label, text, color)
        };
        v_flex()
            .id("performance-panel")
            .size_full()
            .overflow_y_scroll()
            .px_3()
            .py_2()
            .gap_4()
            .child(
                section(IconName::Sparkle, t("Vitals"))
                    .child(vital(VitalName::Lcp, "Largest contentful paint"))
                    .child(vital(VitalName::Cls, "Cumulative layout shift"))
                    .child(vital(VitalName::Inp, t("Slowest interaction"))),
            )
            .child(match vitals.navigation {
                Some(navigation) => section(IconName::FileDoc, t("Page load"))
                    .child(metric(
                        t("First byte"),
                        format_duration(Some(navigation.ttfb)),
                        Color::Default,
                    ))
                    .child(metric(
                        "DOM content loaded",
                        format_duration(Some(navigation.dom_content_loaded)),
                        Color::Default,
                    ))
                    .child(metric(
                        t("Load"),
                        format_duration(Some(navigation.load)),
                        Color::Default,
                    ))
                    .child(metric(
                        "DNS",
                        format_duration(Some(navigation.dns)),
                        Color::Muted,
                    ))
                    .child(metric(
                        t("Connect"),
                        format_duration(Some(navigation.connect)),
                        Color::Muted,
                    )),
                None => section(IconName::FileDoc, t("Page load")).child(
                    Label::new(t("Shown once the page has loaded"))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                ),
            })
            .child(
                section(IconName::Clock, t("Main thread"))
                    .child(metric(
                        t("Long tasks"),
                        vitals.long_tasks.to_string(),
                        Color::Default,
                    ))
                    .child(metric(
                        "Total blocking time",
                        format_duration(Some(vitals.total_blocking_time)),
                        if vitals.total_blocking_time > 300. {
                            Color::Warning
                        } else {
                            Color::Default
                        },
                    )),
            )
            .child(
                section(IconName::ArrowRightLeft, t("Slowest requests"))
                    .when(slow.is_empty(), |this| {
                        this.child(
                            Label::new(t("No finished requests"))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                    })
                    .children(slow.into_iter().map(|request| {
                        let id = request.id;
                        let opens = is_web_url(&request.url);
                        let panel = cx.weak_entity();
                        let row = h_flex()
                            .id(("performance-request", id as usize))
                            .gap_2()
                            .cursor_pointer()
                            .hover(|style| style.bg(cx.theme().colors().element_hover))
                            .tooltip(Tooltip::text(t("Show in the Network panel")))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.reveal_in_network(id, window, cx)
                            }))
                            .child(
                                div().w(px(64.)).flex_none().child(
                                    Label::new(format_duration(request.duration))
                                        .size(LabelSize::XSmall),
                                ),
                            )
                            .child(
                                div().w(px(64.)).flex_none().child(
                                    Label::new(format_size(request.size))
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                ),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    Label::new(short_name(&request.url).to_string())
                                        .size(LabelSize::XSmall)
                                        .single_line()
                                        .truncate(),
                                ),
                            );
                        right_click_menu(("performance-request-menu", id as usize))
                            .trigger(move |_, _, _| row)
                            .menu(move |window, cx| {
                                PerformancePanel::request_menu(panel.clone(), id, opens, window, cx)
                            })
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vitals_are_rated_at_web_devs_limits() {
        assert_eq!(rating(VitalName::Lcp, 2500.), Color::Success);
        assert_eq!(rating(VitalName::Lcp, 2501.), Color::Warning);
        assert_eq!(rating(VitalName::Lcp, 4001.), Color::Error);
        assert_eq!(rating(VitalName::Cls, 0.1), Color::Success);
        assert_eq!(rating(VitalName::Cls, 0.26), Color::Error);
        assert_eq!(rating(VitalName::Inp, 500.), Color::Warning);
    }

    #[test]
    fn the_slowest_finished_requests_come_first_and_pending_ones_not_at_all() {
        let request = |id: u64, duration: Option<f64>| RequestEntry {
            id,
            epoch: 0,
            method: "GET".into(),
            url: format!("https://a.test/{id}").into(),
            kind: crate::devtools::devtools_protocol::RequestKind::Fetch,
            request_headers: Vec::new(),
            response_headers: Vec::new(),
            status: None,
            status_assumed: false,
            status_text: "".into(),
            error: None,
            size: None,
            start: 0.,
            duration,
            has_body: false,
            frames: None,
        };
        let mut requests: Vec<_> = (0..12).map(|id| request(id, Some(id as f64))).collect();
        requests.push(request(99, None));
        let slow = slowest(requests.iter());
        assert_eq!(slow.len(), SLOWEST_SHOWN);
        assert_eq!(slow.first().map(|request| request.id), Some(11));
        assert!(slow.iter().all(|request| request.id != 99));
    }
}
