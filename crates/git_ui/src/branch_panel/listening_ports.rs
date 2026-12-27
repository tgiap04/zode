//! The ports a checkout's dev servers listen on, shown on its card.
//!
//! Scanned only while the panel is on screen and the project is local: a
//! scan runs `lsof`, and a port on another machine is not one a click here
//! could open.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::Duration,
};

use gpui::{AnyElement, ClipboardItem, Context, MouseButton, MouseDownEvent, Window};
use i18n::{t, tr};
use process_footprint::listening_ports::{self, ListeningPort};
use ui::{ContextMenu, Tooltip, prelude::*};
use util::ResultExt as _;

use super::BranchPanel;

const SCAN_EVERY: Duration = Duration::from_secs(15);

impl BranchPanel {
    /// Starts the scan when the panel is shown over a local project, stops it
    /// otherwise. Called after each rebuild, so a checkout added or removed
    /// is picked up by the next pass.
    pub(crate) fn track_listening_ports(&mut self, cx: &mut Context<Self>) {
        let local = self
            .workspace
            .upgrade()
            .is_some_and(|workspace| workspace.read(cx).project().read(cx).is_local());
        if !self.is_active || !local {
            self._ports_scan = None;
            self.listening_ports.clear();
            return;
        }
        if self._ports_scan.is_some() {
            return;
        }
        self._ports_scan = Some(cx.spawn(async move |panel, cx| {
            loop {
                // Read each pass: agent tabs open and close between scans.
                let Ok((checkouts, agent_processes)) = panel.read_with(cx, |panel, cx| {
                    (panel.checkout_paths(), agent_ui::agent_process_ids(cx))
                }) else {
                    return;
                };
                let found = cx
                    .background_spawn(async move {
                        let ports = listening_ports::listening_ports().log_err()?;
                        let pids: Vec<_> = ports.iter().map(|port| port.pid).collect();
                        let processes = listening_ports::process_details(&pids);
                        // An agent CLI listens on a port of its own (Claude Code's
                        // IDE bridge, opencode's server), and not only in this
                        // window: another Zode, or a terminal, may have started
                        // it in the same checkout. Its tab's pid catches a
                        // custom agent; the program name catches the rest.
                        let agent_programs: Vec<&str> =
                            project::known_agents().map(|agent| agent.binary).collect();
                        let skip = processes_to_skip(
                            listening_ports::processes_running(&pids, &agent_programs),
                            agent_processes,
                        );
                        Some(listening_ports::ports_by_checkout(
                            ports, &processes, &checkouts, &skip,
                        ))
                    })
                    .await;
                // A failed scan keeps what the last one found rather than
                // blanking every card until lsof answers again.
                let Some(found) = found else {
                    cx.background_executor().timer(SCAN_EVERY).await;
                    continue;
                };
                let updated = panel.update(cx, |panel, cx| {
                    if panel.listening_ports != found {
                        panel.listening_ports = found;
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    return;
                }
                cx.background_executor().timer(SCAN_EVERY).await;
            }
        }));
    }

    fn checkout_paths(&self) -> Vec<PathBuf> {
        self.repos
            .iter()
            .flat_map(|repo| repo.worktrees.iter())
            .filter(|worktree| !worktree.is_prunable)
            .map(|worktree| worktree.path.clone())
            .collect()
    }

    /// One chip per port a process in `checkout` listens on; nothing when it
    /// has none.
    pub(super) fn render_listening_ports(
        &self,
        ix: usize,
        checkout: &std::path::Path,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ports = self.listening_ports.get(checkout)?;
        Some(
            h_flex()
                .flex_wrap()
                .gap_1()
                .children(ports.iter().enumerate().map(|(port_ix, port)| {
                    let open = port.clone();
                    let menu_for = port.clone();
                    let tooltip = tr!(
                        "{process_name} (pid {pid}) on {url} — click to open, right-click for more",
                        process_name = port.process_name,
                        pid = port.pid,
                        url = port.url()
                    );
                    div()
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |panel, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                let menu = panel.port_menu(menu_for.clone(), window, cx);
                                panel.open_context_menu(menu, event.position, window, cx);
                            }),
                        )
                        .child(
                            Button::new(
                                SharedString::from(format!("port-{ix}-{port_ix}")),
                                format!(":{}", port.port),
                            )
                            .label_size(LabelSize::XSmall)
                            .style(ButtonStyle::Tinted(ui::TintColor::Accent))
                            .tooltip(Tooltip::text(tooltip))
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                workspace::open_link(
                                    &open.url(),
                                    workspace::OpenLinkTarget::Default,
                                    window,
                                    cx,
                                );
                            }),
                        )
                }))
                .into_any_element(),
        )
    }

    fn port_menu(
        &self,
        port: ListeningPort,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Entity<ContextMenu> {
        let panel = cx.entity();
        ContextMenu::build(window, cx, move |menu, _, _| {
            let open = port.url();
            let copy = port.url();
            let stop = port.clone();
            menu.entry(t("Open in Browser"), None, move |window, cx| {
                workspace::open_link(&open, workspace::OpenLinkTarget::Default, window, cx);
            })
            .entry(t("Copy URL"), None, move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
            })
            .separator()
            .entry(t("Stop Process\u{2026}"), None, move |window, cx| {
                panel.update(cx, |panel, cx| {
                    panel.confirm_stop_process(&stop, window, cx)
                });
            })
        })
    }

    pub(super) fn confirm_stop_process(
        &mut self,
        port: &ListeningPort,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let detail = tr!(
            "{process_name} (pid {pid}) is listening on port {port}. It is sent SIGTERM, as closing its terminal would.",
            process_name = port.process_name,
            pid = port.pid,
            port = port.port
        );
        let prompt = window.prompt(
            gpui::PromptLevel::Warning,
            t("Stop this process?"),
            Some(&detail),
            &[
                gpui::PromptButton::new(t("Stop Process")),
                gpui::PromptButton::cancel(t("Cancel")),
            ],
            cx,
        );
        let pid = port.pid;
        let port = port.clone();
        cx.spawn_in(window, async move |panel, cx| {
            if prompt.await.ok() != Some(0) {
                return;
            }
            let stopped = cx
                .background_spawn(async move { listening_ports::stop_process(&port) })
                .await;
            panel
                .update_in(cx, |panel, window, cx| {
                    if stopped.is_ok() {
                        for ports in panel.listening_ports.values_mut() {
                            ports.retain(|port| port.pid != pid);
                        }
                        panel.listening_ports.retain(|_, ports| !ports.is_empty());
                        cx.notify();
                    }
                    panel.report_failure(gpui::Task::ready(stopped), "stop process", window, cx);
                })
                .ok();
        })
        .detach();
    }
}

pub(crate) type PortsByCheckout = HashMap<PathBuf, Vec<ListeningPort>>;

/// The processes whose ports are not offered: agent CLIs, found by program
/// or by this window's tabs, and this app itself, which a terminal inside a
/// checkout may have started there.
fn processes_to_skip(
    agent_programs: HashSet<u32>,
    agent_tabs: impl IntoIterator<Item = u32>,
) -> HashSet<u32> {
    let mut skip = agent_programs;
    skip.extend(agent_tabs);
    skip.insert(std::process::id());
    skip
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_app_and_every_agent_are_skipped() {
        let skip = processes_to_skip(HashSet::from([10]), [20]);
        assert!(skip.contains(&10), "an agent found by its program");
        assert!(skip.contains(&20), "an agent tab of this window");
        assert!(
            skip.contains(&std::process::id()),
            "this app, started from a terminal inside a checkout"
        );
    }
}
