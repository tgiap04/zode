//! One container, opened: its logs following live, and the buttons that change
//! what it is doing.
//!
//! The logs are read straight from the engine and shown in columns (see
//! `log_view.rs`); the raw log in a real terminal is one click away for search,
//! colour and a longer scrollback.
//!
//! Replaces the list rather than splitting beside it: a log line is long, the
//! table is wide, and a pane holding both gives each half of a width neither can
//! spare. A back button returns.

use std::rc::Rc;

use container::resource::row_key;
use container::{Resource, ResourceKind, RunState};
use gpui::{Entity, Window};
use i18n::t;
use ui::design_metrics::container as metrics;
use ui::prelude::*;

use crate::container_panel::ContainerPanel;
use crate::detail_history::HistoryState;
use crate::detail_inspect::InspectState;
use crate::detail_stats::StatsState;
use crate::detail_tabs::DetailTab;
use crate::log_view::{FollowAgain, LogState, LogView};
use crate::terminal::TerminalIntent;

/// The container being looked at, and the view following its logs.
pub(crate) struct Detail {
    /// Which tab is showing.
    pub(crate) tab: DetailTab,
    /// What the Inspect tab has loaded and what is revealed. Owned by the open
    /// row, so closing it cancels the request and forgets every reveal.
    pub(crate) inspect: InspectState,
    /// What the Stats tab has sampled, and the polling loop itself.
    pub(crate) stats: StatsState,
    /// The layers of an image, once asked for.
    pub(crate) history: HistoryState,
    /// The row as it was when it was opened, refreshed from each list that
    /// arrives.
    ///
    /// Held by value rather than by id: the header shows the name and state, and
    /// looking both up in `state` on every frame would put a linear scan in the
    /// render path for a row that is already in hand.
    pub(crate) resource: Resource,
    /// `None` until the Logs tab is first shown, and after a failure to start.
    /// Dropping it ends the process following the log.
    pub(crate) logs: Option<Entity<LogView>>,
    /// Why there is no log, when there is none.
    ///
    /// Shown rather than logged. A blank panel where logs were asked for is the
    /// failure mode this field exists to prevent.
    pub(crate) trouble: Option<String>,
    /// The git checkout a compose container was built from, once read.
    ///
    /// `None` for anything without a compose working directory, and for one
    /// whose directory is not a checkout: neither gets a Switch Branch button.
    pub(crate) checkout: Option<crate::compose_checkout::Checkout>,
}

impl ContainerPanel {
    /// Opens one resource on its first tab.
    pub(crate) fn open_detail(
        &mut self,
        resource: Resource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_detail_on(resource, None, window, cx);
    }

    /// Opens one resource on `tab` when it has it, else on its first.
    pub(crate) fn open_detail_on(
        &mut self,
        resource: Resource,
        tab: Option<DetailTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Re-opening the row already open would tear down the log view only to
        // build the same one, losing whatever lines it had collected.
        if self
            .detail
            .as_ref()
            .is_some_and(|detail| row_key(&detail.resource) == row_key(&resource))
        {
            if let Some(tab) = tab {
                self.select_detail_tab(tab, window, cx);
            }
            return;
        }

        let tabs = self.detail_tabs();
        let Some(first) = tab
            .filter(|tab| tabs.contains(tab))
            .or_else(|| tabs.first().copied())
        else {
            return;
        };

        self.detail = Some(Detail {
            tab: first,
            inspect: InspectState::default(),
            stats: StatsState::default(),
            history: HistoryState::default(),
            resource,
            logs: None,
            trouble: None,
            checkout: None,
        });
        self.probe_checkout(cx);
        self.enter_detail_tab(first, window, cx);
        cx.notify();
    }

    /// Starts following the open row's logs, once.
    ///
    /// Not again when a view is already there or failed to start: switching
    /// back to the tab must not drop the lines it has, nor retry a failure
    /// every time it is looked at.
    pub(crate) fn start_logs_if_needed(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let kind = self.active_kind;
        let Some(detail) = self.detail.as_ref() else {
            return;
        };
        if detail.logs.is_some() || detail.trouble.is_some() {
            return;
        }
        let Some(backend) = self.backend().cloned() else {
            return;
        };
        self.start_logs(backend, kind, cx);
    }

    fn start_logs(
        &mut self,
        backend: std::sync::Arc<dyn container::ContainerBackend>,
        kind: ResourceKind,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = self.detail.as_ref() else {
            return;
        };
        let id = detail.resource.id.clone();
        if backend.logs_command(kind, &id).is_none() {
            self.report_no_logs("this engine has no logs command for it", cx);
            return;
        }
        // The stream is the backend's, never assembled here: `docker logs` and
        // `kubectl logs` are one intention in two vocabularies.
        let Some(lines) = backend.log_lines(kind, &id) else {
            self.report_no_logs("the engine's logs command could not be started", cx);
            return;
        };
        let panel = cx.weak_entity();
        let follow_again: FollowAgain = Rc::new(move |_window, cx| {
            if let Err(error) = panel.update(cx, |panel, cx| panel.follow_logs_again(cx)) {
                log::debug!("panel gone before the log was followed again: {error}");
            }
        });
        let view = cx.new(|cx| LogView::new(lines, follow_again, cx));
        if let Some(detail) = self.detail.as_mut() {
            detail.logs = Some(view);
        }
        cx.notify();
    }

    /// Drops the open row's log view and follows its log from a fresh stream.
    /// The old view's stream has ended; only the engine's last lines come back.
    pub(crate) fn follow_logs_again(&mut self, cx: &mut Context<Self>) {
        let Some(backend) = self.backend().cloned() else {
            return;
        };
        let Some(detail) = self.detail.as_mut() else {
            return;
        };
        detail.logs = None;
        detail.trouble = None;
        self.start_logs(backend, self.active_kind, cx);
    }

    fn report_no_logs(&mut self, reason: &str, cx: &mut Context<Self>) {
        if let Some(detail) = self.detail.as_mut() {
            detail.trouble = Some(reason.to_string());
        }
        cx.notify();
    }

    /// Goes back to the list.
    ///
    /// Drops the log view, which stops `logs -f`. Keeping it alive behind the
    /// list would leave a child process per row anybody had ever clicked.
    pub(crate) fn close_detail(&mut self, cx: &mut Context<Self>) {
        self.detail = None;
        self.checkout_probe = None;
        cx.notify();
    }

    /// Brings the open row up to date with a list that has just arrived.
    ///
    /// The header shows a state, and a header still saying "Running" after the
    /// Stop button worked is the specific lie this exists to prevent. A row that
    /// has left the list entirely closes the detail -- there is nothing left to
    /// show and its logs are following something that is gone.
    ///
    /// A container that starts again after its log ended gets a new log view:
    /// the old one reads a process that is gone and would look live forever.
    pub(crate) fn refresh_detail(&mut self, resources: &[Resource], cx: &mut Context<Self>) {
        let Some(detail) = self.detail.as_mut() else {
            return;
        };
        let open = row_key(&detail.resource);
        let Some(fresh) = resources.iter().find(|resource| row_key(resource) == open) else {
            self.detail = None;
            return;
        };
        let started =
            detail.resource.state != RunState::Running && fresh.state == RunState::Running;
        detail.resource = fresh.clone();
        let log_ended = detail
            .logs
            .as_ref()
            .is_some_and(|logs| logs.read(cx).state() == LogState::Ended);
        if !(started && log_ended) {
            return;
        }
        if detail.tab == DetailTab::Logs {
            self.follow_logs_again(cx);
        } else {
            // Followed lazily when the tab is next shown, as for a new row.
            detail.logs = None;
            detail.trouble = None;
        }
    }
}

impl ContainerPanel {
    /// The open row: what it is and what can be done to it, over its tabs.
    pub(crate) fn render_detail(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let Some(detail) = self.detail.as_ref() else {
            return div().into_any_element();
        };
        let resource = detail.resource.clone();
        let tab = detail.tab;

        let body = match tab {
            DetailTab::Logs => self.render_logs_body(cx),
            DetailTab::Inspect => self.render_inspect(window, cx),
            DetailTab::Stats => self.render_stats(window, cx),
            DetailTab::History => self.render_history(cx),
        };

        v_flex()
            .size_full()
            .debug_selector(|| "container-detail".into())
            .child(self.render_detail_header(&resource, cx))
            .children(self.render_detail_tabs(tab, cx))
            .child(div().flex_1().min_h_0().overflow_hidden().child(body))
            .into_any_element()
    }

    fn render_logs_body(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(detail) = self.detail.as_ref() else {
            return div().into_any_element();
        };
        match (detail.logs.clone(), detail.trouble.clone()) {
            (Some(view), _) => div()
                .size_full()
                .relative()
                .child(view)
                .when(
                    self.workspace.is_some() && self.terminal_available(TerminalIntent::FollowLogs),
                    |body| body.child(self.render_open_in_terminal(&detail.resource, cx)),
                )
                .into_any_element(),
            (None, Some(trouble)) => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_1()
                .p_4()
                .child(
                    Icon::new(IconName::Warning)
                        .size(IconSize::XLarge)
                        .color(Color::Muted),
                )
                .child(Label::new(t("No logs here")).color(Color::Default))
                .child(
                    Label::new(trouble)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element(),
            (None, None) => crate::render::note(None, t("Attaching\u{2026}")),
        }
    }

    /// The raw log in a real terminal tab, for search and colour, as it was
    /// opened before the log had columns.
    fn render_open_in_terminal(
        &self,
        resource: &Resource,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let id = resource.id.clone();
        let name = resource.name.clone();
        div()
            .absolute()
            .top(px(metrics::LOG_PADDING_Y))
            .right(px(metrics::LOG_PADDING_X + 8.))
            .child(
                Button::new("container-logs-open-in-terminal", t("Open in Terminal"))
                    .style(ButtonStyle::Outlined)
                    .label_size(LabelSize::Small)
                    .start_icon(
                        Icon::new(IconName::Terminal)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_terminal(
                            TerminalIntent::FollowLogs,
                            id.clone(),
                            name.clone(),
                            window,
                            cx,
                        )
                    })),
            )
            .into_any_element()
    }

    /// Back, what this is, and the same buttons the row had.
    ///
    /// The buttons come from `render_trailing`, the list's own: two sets would be
    /// two things to keep in step, and the first to drift would be the one used
    /// less.
    fn render_detail_header(
        &self,
        resource: &Resource,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let subtitle = resource
            .detail
            .iter()
            .find(|(label, _)| *label == "Image")
            .map(|(_, value)| value.clone());

        h_flex()
            .debug_selector(|| "container-detail-header".into())
            .flex_none()
            .h(rems_from_px(metrics::DETAIL_HEADER_HEIGHT))
            .px(rems_from_px(metrics::HEADER_PADDING_X))
            .gap(px(metrics::HEADER_GAP))
            .justify_between()
            .bg(cx.theme().colors().panel_background)
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(
                h_flex()
                    .gap(px(metrics::HEADER_GAP))
                    .min_w_0()
                    .child(
                        IconButton::new("container-detail-back", IconName::ArrowLeft)
                            .icon_size(IconSize::Small)
                            .tooltip(|_window, cx| ui::Tooltip::simple(t("Back to the list"), cx))
                            .on_click(cx.listener(|this, _, _window, cx| this.close_detail(cx))),
                    )
                    .child(crate::render::state_dot(resource.state))
                    .child(crate::render::truncated_text(
                        "container-detail-name",
                        resource.name.clone(),
                        crate::render::CellStyle::Name,
                        cx,
                    ))
                    .when_some(subtitle, |element, subtitle| {
                        element.child(
                            Label::new(subtitle)
                                .size(LabelSize::Small)
                                .data_font(cx)
                                .color(Color::Muted)
                                .truncate(),
                        )
                    })
                    .children(self.render_checkout_chip(cx)),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(metrics::HEADER_GAP))
                    .children(self.render_switch_branch(cx))
                    .child(self.render_header_actions(resource, cx)),
            )
            .into_any_element()
    }

    fn render_header_actions(
        &self,
        resource: &Resource,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let handle = cx.entity().downgrade();
        if resource.kind == ResourceKind::ComposeProject {
            crate::compose_render::render_compose_trailing(
                resource,
                &self.compose_context(resource, None),
                self.busy_for(&row_key(resource)),
                false,
                handle,
            )
        } else {
            crate::render::render_trailing(
                resource,
                self.available_actions(),
                self.busy_for(&row_key(resource)),
                self.terminal_available(TerminalIntent::FollowLogs),
                self.terminal_available(TerminalIntent::Shell),
                self.removable(),
                handle,
            )
        }
    }
}
