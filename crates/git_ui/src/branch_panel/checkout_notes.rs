//! What a checkout's card says its work is -- how far it is, a note, and the
//! issue it was made for -- and the menu entries and dialog that change it.

use std::path::{Path, PathBuf};

use agent_ui::{BypassHost, CheckoutNotes, CheckoutNotesStore, LinkedIssue, WorkStatus};
use gpui::{
    AnyElement, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Render, WeakEntity,
    Window,
};
use i18n::{t, tr};
use project::Project;
use project::git_store::{Repository, RepositoryId};
use ui::{
    Chip, ContextMenu, ContextMenuEntry, KeyBinding, Modal, ModalFooter, ModalHeader, Section,
    Tooltip, prelude::*,
};
use ui_input::InputField;
use workspace::ModalView;

use crate::branch_panel::panel::BranchPanel;

fn status_color(status: WorkStatus) -> Color {
    match status {
        WorkStatus::Todo => Color::Muted,
        WorkStatus::InProgress => Color::Accent,
        WorkStatus::InReview => Color::Warning,
        WorkStatus::Done => Color::Success,
    }
}

/// The issue's address when it is one a browser opens: the record can be
/// written by hand, and a click must not run what it names.
fn browser_address(issue: &LinkedIssue) -> Option<&str> {
    issue.url.starts_with("https://").then_some(&issue.url)
}

/// The issue the checkout of `repository` was made for, or was linked to.
pub fn linked_issue(
    project: &Entity<Project>,
    repository: &Entity<Repository>,
    cx: &mut App,
) -> Option<LinkedIssue> {
    let host = BypassHost::for_project(project.read(cx), cx)?;
    let checkout = repository.read(cx).work_directory_abs_path.clone();
    CheckoutNotesStore::global(cx)
        .read(cx)
        .get(&host, &checkout)?
        .issue
        .clone()
}

impl BranchPanel {
    pub(super) fn checkout_notes(
        &self,
        checkout: &Path,
        cx: &mut Context<Self>,
    ) -> Option<CheckoutNotes> {
        let host = self.bypass_host(cx)?;
        CheckoutNotesStore::global(cx)
            .read(cx)
            .get(&host, checkout)
            .cloned()
    }

    pub(super) fn change_checkout_notes(
        &mut self,
        id: RepositoryId,
        checkout: &Path,
        change: impl FnOnce(&mut CheckoutNotes),
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.bypass_host(cx) else {
            return;
        };
        let Some(repo) = self.repos.iter().find(|repo| repo.id == id) else {
            return;
        };
        let anchor = repo.anchor.clone();
        CheckoutNotesStore::global(cx).update(cx, |notes, cx| {
            notes.change(&host, checkout, &anchor, change, cx)
        });
    }

    pub(super) fn render_checkout_notes(
        &self,
        ix: usize,
        checkout: &Path,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let notes = self.checkout_notes(checkout, cx)?;
        let has_chips = notes.status.is_some() || notes.issue.is_some();
        Some(
            v_flex()
                .w_full()
                .gap_1()
                .when(has_chips, |this| {
                    this.child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .when_some(notes.status, |this, status| {
                                this.child(
                                    div().debug_selector(|| "checkout-status".into()).child(
                                        Chip::new(status.label())
                                            .label_size(LabelSize::XSmall)
                                            .label_color(status_color(status)),
                                    ),
                                )
                            })
                            .when_some(notes.issue, |this, issue| {
                                this.child(render_issue(ix, issue, cx))
                            }),
                    )
                })
                .when(!notes.note.is_empty(), |this| {
                    this.child(
                        div()
                            .debug_selector(|| "checkout-note".into())
                            .w_full()
                            .line_clamp(3)
                            .text_ui_sm(cx)
                            .text_color(cx.theme().colors().text_muted)
                            .child(notes.note),
                    )
                })
                .into_any_element(),
        )
    }

    /// The entries of a checkout's menu that change its card.
    pub(super) fn checkout_notes_entries(
        menu: ContextMenu,
        panel: &Entity<Self>,
        id: RepositoryId,
        checkout: &Path,
        label: SharedString,
        notes: &CheckoutNotes,
    ) -> ContextMenu {
        let status = notes.status;
        let panel_for_status = panel.downgrade();
        let checkout_for_status = checkout.to_path_buf();
        let menu = menu.submenu_with_icon(t("Status"), IconName::ListTodo, move |menu, _, _| {
            let choices = WorkStatus::ALL.map(Some).into_iter().chain([None]);
            choices.fold(menu, |menu, choice| {
                let panel = panel_for_status.clone();
                let checkout = checkout_for_status.clone();
                menu.item(
                    ContextMenuEntry::new(choice.map_or(t("None"), WorkStatus::label))
                        .toggleable(IconPosition::Start, choice == status)
                        .handler(move |_, cx| {
                            panel
                                .update(cx, |panel, cx| {
                                    panel.change_checkout_notes(
                                        id,
                                        &checkout,
                                        |notes| notes.status = choice,
                                        cx,
                                    )
                                })
                                .ok();
                        }),
                )
            })
        });

        let panel_for_note = panel.downgrade();
        let checkout_for_note = checkout.to_path_buf();
        let title = if notes.note.is_empty() {
            t("Add Note\u{2026}")
        } else {
            t("Edit Note\u{2026}")
        };
        let menu = menu.item(
            ContextMenuEntry::new(title)
                .icon(IconName::Pencil)
                .icon_position(IconPosition::Start)
                .handler(move |window, cx| {
                    panel_for_note
                        .update(cx, |panel, cx| {
                            panel.edit_checkout_note(
                                id,
                                checkout_for_note.clone(),
                                label.clone(),
                                window,
                                cx,
                            )
                        })
                        .ok();
                }),
        );

        let Some(issue) = notes.issue.clone() else {
            return menu;
        };
        let reference = issue.reference.to_string();
        let menu = match browser_address(&issue).map(str::to_string) {
            Some(address) => menu.item(
                ContextMenuEntry::new(tr!("Open Issue {reference}", reference))
                    .icon(IconName::ArrowUpRight)
                    .icon_position(IconPosition::Start)
                    .handler(move |_, cx| cx.open_url(&address)),
            ),
            None => menu,
        };
        let panel = panel.downgrade();
        let checkout = checkout.to_path_buf();
        menu.item(
            ContextMenuEntry::new(tr!("Take Issue {reference} off the Card", reference))
                .icon(IconName::Close)
                .icon_position(IconPosition::Start)
                .handler(move |_, cx| {
                    panel
                        .update(cx, |panel, cx| {
                            panel.change_checkout_notes(
                                id,
                                &checkout,
                                |notes| notes.issue = None,
                                cx,
                            )
                        })
                        .ok();
                }),
        )
    }

    fn edit_checkout_note(
        &mut self,
        id: RepositoryId,
        checkout: PathBuf,
        label: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let note = self
            .checkout_notes(&checkout, cx)
            .map(|notes| notes.note)
            .unwrap_or_default();
        let panel = cx.weak_entity();
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    CheckoutNoteModal::new(panel, id, checkout, label, &note, window, cx)
                });
            })
            .ok();
    }
}

fn render_issue(ix: usize, issue: LinkedIssue, cx: &App) -> AnyElement {
    let address = browser_address(&issue).map(str::to_string);
    let tooltip = format!("{} ({})", issue.title, issue.reference.place());
    let chip = h_flex()
        .id(("checkout-issue", ix))
        .debug_selector(|| "checkout-issue".into())
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(
            Label::new(issue.reference.to_string())
                .size(LabelSize::XSmall)
                .color(Color::Accent),
        )
        .child(
            Label::new(issue.title)
                .size(LabelSize::XSmall)
                .color(Color::Muted)
                .truncate(),
        )
        .tooltip(Tooltip::text(tooltip));
    match address {
        Some(address) => chip
            .cursor_pointer()
            .rounded_sm()
            .hover(|style| style.bg(cx.theme().colors().element_hover))
            .on_click(move |_, _, cx| {
                // The card under it would switch to the checkout.
                cx.stop_propagation();
                cx.open_url(&address);
            })
            .into_any_element(),
        None => chip.into_any_element(),
    }
}

pub(crate) struct CheckoutNoteModal {
    panel: WeakEntity<BranchPanel>,
    repository: RepositoryId,
    checkout: PathBuf,
    label: SharedString,
    note_input: Entity<InputField>,
    focus_handle: FocusHandle,
}

impl CheckoutNoteModal {
    fn new(
        panel: WeakEntity<BranchPanel>,
        repository: RepositoryId,
        checkout: PathBuf,
        label: SharedString,
        note: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let note_input = cx.new(|cx| {
            let input = InputField::new(window, cx, t("What this checkout is for, or waits on"));
            input.set_text(note, window, cx);
            input
        });
        Self {
            panel,
            repository,
            checkout,
            label,
            note_input,
            focus_handle: cx.focus_handle(),
        }
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        let note = self.note_input.read(cx).text(cx);
        self.panel
            .update(cx, |panel, cx| {
                panel.change_checkout_notes(
                    self.repository,
                    &self.checkout,
                    |notes| notes.set_note(&note),
                    cx,
                )
            })
            .ok();
        cx.emit(DismissEvent);
    }
}

/// The text field, so that the dialog opens ready to be typed into.
impl Focusable for CheckoutNoteModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.note_input.focus_handle(cx)
    }
}

impl EventEmitter<DismissEvent> for CheckoutNoteModal {}
impl ModalView for CheckoutNoteModal {}

impl Render for CheckoutNoteModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("CheckoutNoteModal")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|modal, _: &menu::Confirm, _, cx| modal.confirm(cx)))
            .elevation_3(cx)
            .occlude()
            .w(rems(30.))
            .child(
                Modal::new("checkout-note", None)
                    .header(
                        ModalHeader::new().child(
                            Headline::new(tr!("Note for {label}", label = self.label))
                                .size(HeadlineSize::Small),
                        ),
                    )
                    .section(Section::new().child(self.note_input.clone()))
                    .footer(
                        ModalFooter::new().end_slot(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new("cancel-note", t("Cancel"))
                                        .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                                )
                                .child(
                                    Button::new("save-note", t("Save"))
                                        .style(ButtonStyle::Brand)
                                        .key_binding(
                                            KeyBinding::for_action_in(
                                                &menu::Confirm,
                                                &self.focus_handle,
                                                cx,
                                            )
                                            .size(rems_from_px(12.)),
                                        )
                                        .on_click(cx.listener(|modal, _, _, cx| modal.confirm(cx))),
                                ),
                        ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext};
    use workspace::Workspace;
    use workspace::dock::Panel as _;

    use super::*;

    async fn shown_panel(
        cx: &mut TestAppContext,
    ) -> (
        Entity<BranchPanel>,
        Entity<Workspace>,
        RepositoryId,
        PathBuf,
        &mut VisualTestContext,
    ) {
        let (panel, cx) = crate::branch_panel::lifecycle::tests::panel_over_a_repo(cx).await;
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.clone())
            .upgrade()
            .expect("workspace still alive");
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_panel(panel.clone(), window, cx);
            workspace.open_panel::<BranchPanel>(window, cx);
        });
        panel.update_in(cx, |panel, window, cx| panel.set_active(true, window, cx));
        cx.run_until_parked();
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));
        let (id, checkout) = panel.read_with(cx, |panel, _| {
            let repo = &panel.repos[0];
            (repo.id, repo.worktrees[0].path.clone())
        });
        (panel, workspace, id, checkout, cx)
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(800.)));
        cx.run_until_parked();
    }

    fn issue(url: &str) -> LinkedIssue {
        LinkedIssue {
            reference: zode_actions::IssueReference::GitHub {
                repository: "octo/repo".to_string(),
                number: 12,
            },
            title: "Login fails".to_string(),
            url: url.to_string(),
        }
    }

    #[gpui::test]
    async fn the_card_shows_what_is_noted_and_nothing_before_that(cx: &mut TestAppContext) {
        let (panel, _workspace, id, checkout, cx) = shown_panel(cx).await;
        let shown = |cx: &mut VisualTestContext| {
            draw(cx);
            ["checkout-status", "checkout-note", "checkout-issue"]
                .map(|selector| cx.debug_bounds(selector).is_some())
        };
        assert_eq!(shown(cx), [false, false, false]);

        panel.update(cx, |panel, cx| {
            panel.change_checkout_notes(
                id,
                &checkout,
                |notes| {
                    notes.status = Some(WorkStatus::InReview);
                    notes.set_note("Waits for the API");
                    notes.issue = Some(issue("https://github.com/octo/repo/issues/12"));
                },
                cx,
            )
        });
        cx.run_until_parked();
        assert_eq!(shown(cx), [true, true, true]);
    }

    #[gpui::test]
    async fn the_menu_opens_an_issue_only_at_a_browser_address(cx: &mut TestAppContext) {
        let (panel, _workspace, id, checkout, cx) = shown_panel(cx).await;
        let labels = |notes: CheckoutNotes, cx: &mut VisualTestContext| {
            let panel = panel.clone();
            let checkout = checkout.clone();
            let menu = cx.update(|window, cx| {
                ContextMenu::build(window, cx, |menu, _, _| {
                    BranchPanel::checkout_notes_entries(
                        menu,
                        &panel,
                        id,
                        &checkout,
                        "main".into(),
                        &notes,
                    )
                })
            });
            menu.read_with(cx, |menu, _| {
                menu.entry_labels()
                    .iter()
                    .map(|label| label.to_string())
                    .collect::<Vec<_>>()
            })
        };
        let with_issue = |url: &str| {
            let mut notes = CheckoutNotes::default();
            notes.issue = Some(issue(url));
            notes
        };
        let plain = labels(CheckoutNotes::default(), cx);
        assert!(plain.contains(&"Add Note\u{2026}".to_string()), "{plain:?}");
        let web = labels(with_issue("https://github.com/octo/repo/issues/12"), cx);
        assert!(web.contains(&"Open Issue #12".to_string()), "{web:?}");
        let other = labels(with_issue("file:///C:/run.exe"), cx);
        assert!(!other.contains(&"Open Issue #12".to_string()), "{other:?}");
        assert!(
            other.contains(&"Take Issue #12 off the Card".to_string()),
            "{other:?}"
        );
    }

    #[gpui::test]
    async fn a_note_is_edited_in_the_dialog_and_taken_away_by_an_empty_one(
        cx: &mut TestAppContext,
    ) {
        let (panel, workspace, id, checkout, cx) = shown_panel(cx).await;
        for (typed, kept) in [("Waits for the API", "Waits for the API"), ("", "")] {
            panel.update_in(cx, |panel, window, cx| {
                panel.edit_checkout_note(id, checkout.clone(), "main".into(), window, cx)
            });
            let dialog = workspace
                .read_with(cx, |workspace, cx| {
                    workspace.active_modal::<CheckoutNoteModal>(cx)
                })
                .expect("the dialog is open");
            dialog.update_in(cx, |dialog, window, cx| {
                dialog
                    .note_input
                    .update(cx, |input, cx| input.set_text(typed, window, cx));
                dialog.confirm(cx);
            });
            cx.run_until_parked();
            let note = panel
                .update(cx, |panel, cx| panel.checkout_notes(&checkout, cx))
                .map(|notes| notes.note)
                .unwrap_or_default();
            assert_eq!(note, kept);
        }
    }
}
