//! Shows, in the status bar, which machines this project's things run on and
//! how far the copy of its files there has caught up.

use gpui::{
    Context, Entity, IntoElement, ParentElement as _, Render, Styled as _, Subscription,
    WeakEntity, Window,
};
use i18n::{t, tr};
use project::Project;
use ui::{Color, Icon, IconName, IconSize, Label, LabelSize, Tooltip, h_flex, prelude::*};
use workspace::{ItemHandle, StatusItemView};

use crate::{ExecutionHosts, SyncStatus};

#[derive(Debug, PartialEq)]
pub(crate) struct HostLabel {
    pub(crate) text: String,
    pub(crate) failure: Option<String>,
}

/// What one machine's entry says: its name, how much of a sync is left, or
/// that syncing failed and why.
pub(crate) fn host_label(host_name: &str, statuses: &[SyncStatus]) -> HostLabel {
    if let Some(reason) = statuses.iter().find_map(|status| match status {
        SyncStatus::Failed(reason) => Some(reason.shown().to_string()),
        _ => None,
    }) {
        return HostLabel {
            text: tr!("{host}: sync failed", host = host_name),
            failure: Some(reason),
        };
    }
    let (sent, to_send) = statuses
        .iter()
        .fold((0, 0), |(sent, to_send), status| match status {
            SyncStatus::Syncing {
                sent: done,
                to_send: total,
            } => (sent + done, to_send + total),
            _ => (sent, to_send),
        });
    let text = if to_send > sent {
        tr!(
            "{host}: syncing {sent}/{to_send}",
            host = host_name,
            sent,
            to_send
        )
    } else {
        host_name.to_string()
    };
    HostLabel {
        text,
        failure: None,
    }
}

pub struct ExecutionIndicator {
    project: WeakEntity<Project>,
    hosts: Entity<ExecutionHosts>,
    _observe_hosts: Subscription,
    observe_syncs: Vec<Subscription>,
}

impl ExecutionIndicator {
    pub fn new(
        project: WeakEntity<Project>,
        hosts: Entity<ExecutionHosts>,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe_hosts = cx.observe(&hosts, |this, _, cx| {
            this.watch_syncs(cx);
            cx.notify();
        });
        let mut this = Self {
            project,
            hosts,
            _observe_hosts: observe_hosts,
            observe_syncs: Vec::new(),
        };
        this.watch_syncs(cx);
        this
    }

    fn watch_syncs(&mut self, cx: &mut Context<Self>) {
        let Some(project) = self.project.upgrade() else {
            return;
        };
        let sessions = self.hosts.read(cx).sessions_for(&project);
        let syncs = sessions
            .iter()
            .flat_map(|session| {
                session
                    .read(cx)
                    .mirrors()
                    .iter()
                    .map(|mirror| mirror.sync.clone())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        self.observe_syncs = syncs
            .iter()
            .map(|sync| cx.observe(sync, |_, _, cx| cx.notify()))
            .collect();
    }
}

impl Render for ExecutionIndicator {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(project) = self.project.upgrade() else {
            return h_flex();
        };
        let labels = self
            .hosts
            .read(cx)
            .sessions_for(&project)
            .into_iter()
            .map(|session| {
                let session = session.read(cx);
                let statuses = session
                    .mirrors()
                    .iter()
                    .map(|mirror| mirror.sync.read(cx).status().clone())
                    .collect::<Vec<_>>();
                host_label(session.host_name(), &statuses)
            })
            .collect::<Vec<_>>();
        h_flex()
            .gap_2()
            .children(labels.into_iter().enumerate().map(|(index, label)| {
                let failed = label.failure.is_some();
                let tooltip = label
                    .failure
                    .clone()
                    .unwrap_or_else(|| t("Things in this project run on this machine").to_string());
                h_flex()
                    .id(("execution-host", index))
                    .gap_1()
                    .child(
                        Icon::new(if failed {
                            IconName::Warning
                        } else {
                            IconName::Server
                        })
                        .size(IconSize::Small)
                        .color(if failed {
                            Color::Error
                        } else {
                            Color::Muted
                        }),
                    )
                    .child(
                        Label::new(label.text)
                            .size(LabelSize::Caption)
                            .color(if failed { Color::Error } else { Color::Muted }),
                    )
                    .tooltip(Tooltip::text(tooltip))
            }))
    }
}

impl StatusItemView for ExecutionIndicator {
    /// Where things run belongs to the project, not to the tab in front.
    fn set_active_pane_item(
        &mut self,
        _active_pane_item: Option<&dyn ItemHandle>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_label_names_the_host_until_a_sync_has_work_left() {
        assert_eq!(host_label("win", &[SyncStatus::Idle]).text, "win");
        assert_eq!(
            host_label(
                "win",
                &[
                    SyncStatus::Syncing {
                        sent: 2,
                        to_send: 10
                    },
                    SyncStatus::Syncing {
                        sent: 1,
                        to_send: 5
                    },
                ]
            )
            .text,
            "win: syncing 3/15"
        );
        assert_eq!(
            host_label(
                "win",
                &[SyncStatus::Syncing {
                    sent: 4,
                    to_send: 4
                }]
            )
            .text,
            "win"
        );
    }

    #[test]
    fn a_failure_wins_and_carries_its_reason() {
        let label = host_label(
            "win",
            &[
                SyncStatus::Syncing {
                    sent: 0,
                    to_send: 3,
                },
                SyncStatus::Failed("disk full".into()),
            ],
        );
        assert_eq!(label.text, "win: sync failed");
        assert_eq!(label.failure.as_deref(), Some("disk full"));
    }
}
