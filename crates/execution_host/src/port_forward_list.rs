//! The "Ports" list of the machine a project is on, and its entry in the status
//! bar.

use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, WeakEntity, Window,
};
use i18n::{t, tr};
use ui::{Button, Color, Icon, IconName, IconSize, Label, LabelSize, Tooltip, prelude::*};
use workspace::{ItemHandle, ModalView, StatusItemView, Workspace};
use zode_actions::browser::OpenUrlInBrowser;

use crate::port_forward_hosts::{HostKey, HostPorts, PortList, PortRow, forward_and_report};

pub(crate) struct PortsModal {
    key: HostKey,
    ports: Entity<HostPorts>,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    _observe_ports: Subscription,
}

impl PortsModal {
    pub(crate) fn new(
        key: HostKey,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let ports = HostPorts::global(cx);
        let observe_ports = cx.observe(&ports, |_, _, cx| cx.notify());
        ports.update(cx, |ports, cx| ports.retry(&key, cx));
        Self {
            key,
            ports,
            workspace,
            focus_handle: cx.focus_handle(),
            _observe_ports: observe_ports,
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn render_row(&self, row: PortRow, cx: &mut Context<Self>) -> impl IntoElement {
        let port = row.port;
        let number = usize::from(port);
        let process = if !row.listening {
            t("Nothing is listening").into()
        } else if row.process_name.is_empty() {
            t("Unknown program").into()
        } else {
            row.process_name
        };
        h_flex()
            .w_full()
            .gap_2()
            .px_2()
            .py_0p5()
            .child(div().w_12().flex_none().child(Label::new(port.to_string())))
            .child(div().flex_none().child(Label::new(process)))
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(row.folder)
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate(),
                ),
            )
            .when_some(row.local_port, |this, local_port| {
                this.child(
                    Label::new(format!("localhost:{local_port}"))
                        .size(LabelSize::Small)
                        .color(Color::Accent),
                )
                .child(
                    div()
                        .debug_selector(move || format!("open-port-{port}"))
                        .child(
                            Button::new(("open-port", number), t("Open in Browser"))
                                .label_size(LabelSize::Small)
                                .on_click(move |_, window, cx| {
                                    open_in_browser(local_port, window, cx)
                                }),
                        ),
                )
            })
            .map(|this| {
                if row.from_settings {
                    this.child(
                        Label::new(t("From SSH settings"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                } else if row.local_port.is_some() {
                    this.child(
                        div()
                            .debug_selector(move || format!("stop-port-{port}"))
                            .child(
                                Button::new(("stop-port", number), t("Stop"))
                                    .label_size(LabelSize::Small)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.ports.update(cx, |ports, cx| {
                                            ports.stop(&this.key, port, cx)
                                        });
                                    })),
                            ),
                    )
                } else {
                    this.child(
                        div()
                            .debug_selector(move || format!("forward-port-{port}"))
                            .child(
                                Button::new(("forward-port", number), t("Forward"))
                                    .label_size(LabelSize::Small)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        forward_and_report(&this.workspace, &this.key, port, cx);
                                    })),
                            ),
                    )
                }
            })
    }
}

/// Opens the forwarded port in Zode's browser or the system's, as links are.
/// Not through `workspace::open_link`, which would take the address for one on
/// the host and forward it again.
fn open_in_browser(local_port: u16, window: &mut Window, cx: &mut App) {
    let url = format!("http://localhost:{local_port}");
    let in_the_ide = cx
        .try_global::<workspace::InIdeBrowser>()
        .is_some_and(|browser| browser.available && browser.opens_links_by_default);
    if in_the_ide {
        window.dispatch_action(Box::new(OpenUrlInBrowser { url }), cx);
    } else {
        cx.open_url(&url);
    }
}

impl EventEmitter<DismissEvent> for PortsModal {}

impl Focusable for PortsModal {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for PortsModal {}

impl Render for PortsModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = self.ports.read(cx).list(&self.key, cx);
        let (title, note, rows) = match list {
            Some(PortList {
                host_name,
                rows,
                unavailable,
                read,
            }) => {
                let note = match unavailable {
                    Some(reason) => Some(tr!("Ports cannot be listed: {reason}", reason)),
                    None if !read => Some(t("Reading the ports…").to_string()),
                    None if rows.is_empty() => Some(t("No program is listening yet.").to_string()),
                    None => None,
                };
                (tr!("Ports on {host}", host = host_name), note, rows)
            }
            None => (
                t("Ports").to_string(),
                Some(t("The project on this host is closed.").to_string()),
                Vec::new(),
            ),
        };
        let rows: Vec<_> = rows
            .into_iter()
            .map(|row| self.render_row(row, cx).into_any_element())
            .collect();
        v_flex()
            .key_context("PortsModal")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .w(rems(42.))
            .elevation_3(cx)
            .p_2()
            .gap_1()
            .child(div().px_2().child(Label::new(title)))
            .when_some(note, |this, note| {
                this.child(
                    div()
                        .px_2()
                        .child(Label::new(note).size(LabelSize::Small).color(Color::Muted)),
                )
            })
            .child(
                v_flex()
                    .id("ports")
                    .max_h(rems(24.))
                    .overflow_y_scroll()
                    .children(rows),
            )
    }
}

/// Opens the list; shows how many ports are forwarded.
pub(crate) struct PortsIndicator {
    key: HostKey,
    ports: Entity<HostPorts>,
    _observe_ports: Subscription,
}

impl PortsIndicator {
    pub(crate) fn new(key: HostKey, cx: &mut Context<Self>) -> Self {
        let ports = HostPorts::global(cx);
        let observe_ports = cx.observe(&ports, |_, _, cx| cx.notify());
        Self {
            key,
            ports,
            _observe_ports: observe_ports,
        }
    }
}

impl Render for PortsIndicator {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let forwarded = self.ports.read(cx).list(&self.key, cx).map_or(0, |list| {
            list.rows
                .iter()
                .filter(|row| row.local_port.is_some())
                .count()
        });
        let label = if forwarded == 0 {
            t("Ports").to_string()
        } else {
            tr!("Ports: {count}", count = forwarded)
        };
        div().child(
            Button::new("host-ports", label)
                .label_size(LabelSize::Small)
                .start_icon(
                    Icon::new(IconName::Link)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
                .tooltip(Tooltip::text(t("Ports on this project's host")))
                .on_click(|_, window, cx| {
                    window.dispatch_action(Box::new(crate::ShowPorts), cx);
                }),
        )
    }
}

impl StatusItemView for PortsIndicator {
    /// The ports belong to the host, not to the tab in front.
    fn set_active_pane_item(
        &mut self,
        _active_pane_item: Option<&dyn ItemHandle>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
}
