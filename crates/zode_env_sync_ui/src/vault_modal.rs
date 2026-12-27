use std::path::{Path, PathBuf};

use gpui::{
    App, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, PathPromptOptions,
    PromptLevel, Subscription, WeakEntity, Window,
};
use i18n::{t, tr, tr_plural};
use ui::design_metrics::dialog;
use ui::{
    CommonAnimationExt, ListItem, ListSeparator, Modal, ModalFooter, ModalHeader, Section,
    Severity, Tooltip, dialog_banner, prelude::*,
};
use ui_input::{ErasedEditorEvent, InputField};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};
use zode_account::{Account, PlanSummary};
use zode_env_sync::{Checkout, EntryId, EnvSession, EnvStatus, ProjectId};

use crate::team_vault_section::{self, TeamVaultSection};
use crate::{ActiveEnvFile, EnvDiffModal, WirePanel};

/// Why the window is open, and therefore what a project row does when clicked.
///
/// One window rather than three: the list of projects, the empty state, the
/// name field and the status line are identical in all three cases, and the
/// only thing that genuinely differs is what picking a project *means*.
enum Purpose {
    /// Browsing everything on the account.
    Browse,
    /// Answering "which project is this checkout?".
    Bind { checkout: Checkout },
    /// Opened from an environment file that is not in the catalogue yet: pick
    /// the project it belongs to, and send it.
    Send { file: ActiveEnvFile },
}

/// Everything stored on this account, and the one place to put more there.
///
/// The names and paths shown here were decrypted on this machine a moment ago.
/// The server that stores them sees thirty-two hexadecimal characters per
/// file and nothing else — which is the point, and is why this list cannot be
/// rendered anywhere but inside the editor.
pub struct VaultModal {
    session: Entity<EnvSession>,
    /// Needed only to hand off to [`WirePanel`] after a file is added, since
    /// swapping one modal for another goes through the workspace.
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    purpose: Purpose,
    /// The name being typed for a new project, and whether that row is open.
    name_input: Entity<InputField>,
    naming: bool,
    /// The new name for a stored file, and which one is being renamed.
    ///
    /// Its own editor rather than sharing `name_input`: both rows can be open
    /// at once, and one field holding two answers would show the wrong one.
    rename_input: Entity<InputField>,
    renaming: Option<EntryId>,
    /// The Team tab, made the first time it is chosen: choosing it is what
    /// reads the team, so the window opening alone does not.
    team: Option<Entity<TeamVaultSection>>,
    showing_team: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DismissEvent> for VaultModal {}
impl ModalView for VaultModal {}

impl Focusable for VaultModal {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl VaultModal {
    pub fn new(
        session: Entity<EnvSession>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_purpose(session, workspace, Purpose::Browse, window, cx)
    }

    /// The same window, opened to bind a checkout.
    ///
    /// Binding is deliberately a choice from this list rather than something
    /// derived from a git remote or a path: a second machine has to land on
    /// the SAME project, and the only thing that reliably knows which one that
    /// is, is the person who made it.
    pub fn binding(
        session: Entity<EnvSession>,
        workspace: WeakEntity<Workspace>,
        checkout: Checkout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_purpose(session, workspace, Purpose::Bind { checkout }, window, cx)
    }

    /// The same window, opened from an environment file that has no entry yet.
    pub fn sending(
        session: Entity<EnvSession>,
        workspace: WeakEntity<Workspace>,
        file: ActiveEnvFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_purpose(session, workspace, Purpose::Send { file }, window, cx)
    }

    fn with_purpose(
        session: Entity<EnvSession>,
        workspace: WeakEntity<Workspace>,
        purpose: Purpose,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name_input = cx.new(|cx| InputField::new(window, cx, "acme-api"));
        let rename_input = cx.new(|cx| InputField::new(window, cx, "services/api/.env"));

        // Only the name field is watched: the Add button's enabled state
        // follows what is typed there, while the rename row has no control
        // that reads its text before the user presses Save.
        let name_editor = name_input.read(cx).editor().clone();
        let name_edited = name_editor.subscribe(
            Box::new({
                let this = cx.weak_entity();
                move |event, _window, cx| {
                    if event == ErasedEditorEvent::BufferEdited {
                        this.update(cx, |_this, cx| cx.notify()).log_err();
                    }
                }
            }),
            window,
            cx,
        );
        let mut subscriptions = vec![
            cx.observe(&session, |_this, _session, cx| cx.notify()),
            name_edited,
        ];
        // Opening this window is one of the moments the plan is read, and the
        // banner below follows it when the answer arrives.
        if let Some(account) = Account::global(cx) {
            subscriptions.push(cx.observe(&account, |_this, _account, cx| cx.notify()));
            account.update(cx, |account, cx| account.refresh_plan(cx));
        }

        // Unlock first, THEN load. Both were kicked off together before, and
        // because unlocking is asynchronous the load always ran without a key
        // and set "enter your recovery key" for a moment — a message that was
        // wrong by the time anyone read it.
        let unlock = session.update(cx, |session, cx| session.unlock(cx));
        cx.spawn({
            let session = session.clone();
            async move |_this, cx| {
                unlock.await;
                _ = session.update(cx, |session, cx| {
                    if session.is_unlocked(cx) {
                        session.load_vault(cx);
                    }
                });
            }
        })
        .detach();

        Self {
            session,
            workspace,
            focus_handle: cx.focus_handle(),
            purpose,
            name_input,
            naming: false,
            rename_input,
            renaming: None,
            team: None,
            showing_team: false,
            _subscriptions: subscriptions,
        }
    }

    fn select_tab(&mut self, team: bool, cx: &mut Context<Self>) {
        if team
            && self.team.is_none()
            && let Some(session) = zode_team_vault::TeamVaultSession::global(cx)
        {
            let workspace = self.workspace.clone();
            self.team = Some(cx.new(|cx| TeamVaultSection::new(session, workspace, cx)));
        }
        self.showing_team = team && self.team.is_some();
        cx.notify();
    }

    /// Acts on the project the user just picked, according to why the window
    /// is open.
    fn choose(&mut self, project: ProjectId, window: &mut Window, cx: &mut Context<Self>) {
        match &self.purpose {
            Purpose::Browse => {}
            Purpose::Bind { checkout } => {
                let checkout = checkout.clone();
                self.session.update(cx, |session, cx| {
                    session.bind_checkout(&checkout, project, cx)
                });
                cx.emit(DismissEvent);
            }
            Purpose::Send { file } => {
                let file = file.clone();
                self.send(project, file, window, cx);
            }
        }
    }

    /// Records the open file under a project and shows what would be sent.
    fn send(
        &mut self,
        project: ProjectId,
        file: ActiveEnvFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entry = self.session.update(cx, |session, cx| {
            // Binding here is not a side effect smuggled in — it is the answer
            // the user just gave. "This file, in this checkout, belongs to
            // that project" is exactly what a binding records, and having it
            // recorded is what lets the catalogue store `services/api/.env`
            // instead of a bare `.env`, so a pull on the next machine lands in
            // the right directory. It is local and never sent.
            if session.project_for_checkout(&file.checkout).is_none() {
                session.bind_checkout(&file.checkout, project, cx);
            }
            session.add_file_in(project, &file.checkout, file.absolute.clone(), cx)
        });
        // `add_file` has already put the reason on the status line.
        let Some(entry) = entry else {
            cx.notify();
            return;
        };
        self.show_push(entry, file, window, cx);
    }

    /// Builds the push, then hands the bytes to the window that displays them.
    ///
    /// Built, then shown, then sent — in that order, always. There is no path
    /// from this window to the network that skips the display.
    fn show_push(
        &mut self,
        entry: EntryId,
        file: ActiveEnvFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(local_path) = file.file.local_path() {
            let local_path = local_path.to_path_buf();
            self.session
                .update(cx, |session, cx| session.prepare(entry, local_path, cx));
            self.hand_off_prepared(entry, window, cx);
            return;
        }
        // A remote file is read over the connection first, so the hand-off
        // waits for that read.
        let prepared = self.session.update(cx, |session, cx| {
            session.prepare_file(entry, file.file.clone(), file.absolute.clone(), cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            prepared.await;
            this.update_in(cx, |this, window, cx| {
                this.hand_off_prepared(entry, window, cx)
            })
            .log_err();
        })
        .detach();
    }

    fn hand_off_prepared(&mut self, entry: EntryId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(wire) = self.session.read(cx).prepared().cloned() else {
            // Nothing to send, or it failed to build. The status line says
            // which, so the window stays open to show it.
            cx.notify();
            return;
        };

        // Untestable by design rather than by omission: `WeakEntity` is
        // `new_invalid()` under test, so the handoff is skipped there. What it
        // hands over — the prepared bytes — is asserted in `zode_env_sync`.
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let session = self.session.clone();
        cx.emit(DismissEvent);
        workspace.update(cx, |_workspace, cx| {
            // Deferred because `toggle_modal` would otherwise close the window
            // it just opened: this one is still being torn down.
            cx.defer_in(window, move |workspace, window, cx| {
                let handle = workspace.weak_handle();
                workspace.toggle_modal(window, cx, |window, cx| {
                    WirePanel::new(session, wire, entry, window, cx).returning_to_vault(handle)
                });
            });
        });
    }

    /// Brings a stored file down to this machine.
    ///
    /// The vault could list a file and delete it, and nothing else -- so a
    /// fetch that landed here had no way to finish, which is what clicking a
    /// row and watching nothing happen was.
    fn fetch_entry(&mut self, entry: EntryId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(local_path) = self.session.read(cx).local_path_for(entry) {
            self.pull_into(entry, local_path, window, cx);
            return;
        }

        // No checkout on this machine claims this project, so nothing knows
        // where the file goes. Asked rather than guessed: a guess would write
        // a production environment into a directory nobody named.
        let Some(relative) = self.session.read(cx).relative_path_for(entry) else {
            return;
        };
        let folders = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            show_hidden: true,
            prompt: Some(t("Put the file here").into()),
        });

        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut chosen))) = folders.await else {
                return;
            };
            let Some(folder) = chosen.pop() else {
                return;
            };
            _ = this.update_in(cx, |this, window, cx| {
                this.pull_into(entry, folder.join(&relative), window, cx)
            });
        })
        .detach();
    }

    /// Asks before fetching onto a file that is already there.
    ///
    /// A file already sitting at the destination is the one thing this window
    /// cannot show, and what the user got instead -- "already up to date" --
    /// reads as a refusal rather than an answer. Asked with the platform's own
    /// alert, because replacing a file the user did not know was there is the
    /// kind of surprise an editor should never spring.
    ///
    /// Placed here rather than at the call sites so no route into a fetch can
    /// skip it.
    fn pull_into(
        &mut self,
        entry: EntryId,
        local_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !local_path.exists() {
            self.start_pull(entry, local_path, window, cx);
            return;
        }

        let answer = window.prompt(
            PromptLevel::Warning,
            t("A file is already there"),
            Some(&tr!("{path} exists on this machine. Replacing it copies the current one aside first, outside this project, and you still see what changes before anything is written.", path = local_path.display())),
            &[gpui::PromptButton::new(t("Replace")), gpui::PromptButton::cancel(t("Cancel"))],
            cx,
        );

        cx.spawn_in(window, async move |this, cx| {
            // Anything but the first button -- Cancel, or the alert failing to
            // answer at all -- leaves the file alone.
            if answer.await != Ok(0) {
                return;
            }
            _ = this.update_in(cx, |this, window, cx| {
                this.start_pull(entry, local_path, window, cx)
            });
        })
        .detach();
    }

    /// Starts the fetch and hands off to the window that shows what it found.
    fn start_pull(
        &mut self,
        entry: EntryId,
        local_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name: SharedString = local_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| ".env".into())
            .into();

        self.session
            .update(cx, |session, cx| session.pull(entry, local_path, cx));

        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let session = self.session.clone();
        cx.emit(DismissEvent);
        workspace.update(cx, |_workspace, cx| {
            cx.defer_in(window, move |workspace, window, cx| {
                workspace.toggle_modal(window, cx, |_window, cx| {
                    EnvDiffModal::new(session, name, cx)
                });
            });
        });
    }

    /// Opens the rename row on one stored file.
    fn start_rename(&mut self, entry: EntryId, window: &mut Window, cx: &mut Context<Self>) {
        let current = self
            .session
            .read(cx)
            .relative_path_for(entry)
            .unwrap_or_default();
        self.rename_input
            .update(cx, |field, cx| field.set_text(&current, window, cx));
        self.renaming = Some(entry);
        window.focus(&self.rename_input.focus_handle(cx), cx);
        cx.notify();
    }

    fn commit_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.renaming else {
            return;
        };
        let wanted = self.rename_input.read(cx).text(cx);

        // Refused names leave the row open: the status line says what is wrong
        // with it, and closing would throw away what was typed along with the
        // explanation.
        if !self
            .session
            .update(cx, |session, cx| session.rename_entry(entry, &wanted, cx))
        {
            cx.notify();
            return;
        }

        self.renaming = None;
        self.rename_input
            .update(cx, |field, cx| field.clear(window, cx));
        cx.notify();
    }

    fn create_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name_input.read(cx).text(cx).trim().to_string();
        if name.is_empty() {
            return;
        }
        let created = self
            .session
            .update(cx, |session, cx| session.add_project(name, cx));
        self.naming = false;
        self.name_input
            .update(cx, |field, cx| field.clear(window, cx));
        cx.notify();

        // A project made while a file is waiting exists *for* that file, and a
        // checkout being bound was going to be bound to something. Making the
        // user then pick it out of a one-row list would be a step that asks
        // nothing.
        if let Some(project) = created {
            self.choose(project, window, cx);
        }
    }

    /// Asks for a file, then hands off.
    ///
    /// Stays too thin to hold a bug: `TestPlatform::prompt_for_paths` is
    /// `unimplemented!()`, so nothing a test could catch may live here. Every
    /// real decision is in `EnvSession::add_file`.
    fn choose_file(&mut self, project: ProjectId, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            // Without this the picker cannot see a single file it exists to
            // choose: every name it is looking for starts with a dot, and
            // macOS hides those by default.
            show_hidden: true,
            prompt: Some(t("Add environment file").into()),
        });
        let session = self.session.clone();

        cx.spawn_in(window, async move |this, cx| {
            // A channel error, an `Err` and a `None` all mean the same thing —
            // no file was chosen — and none is worth reporting.
            let Ok(Ok(Some(mut chosen))) = paths.await else {
                return;
            };
            let Some(path) = chosen.pop() else {
                return;
            };
            let Some(entry) = session.update(cx, |session, cx| {
                session.add_file(project, path.clone(), cx)
            }) else {
                return;
            };
            _ = this.update_in(cx, |this, window, cx| {
                // A file inside a checkout already bound to this project was
                // stored relative to that root. One from anywhere else was
                // stored under its bare name, so its parent is the root that
                // makes the label match what was actually recorded.
                let worktree_root = session
                    .read(cx)
                    .bindings()
                    .worktrees_for(project)
                    .into_iter()
                    .find(|root| path.starts_with(root))
                    .or_else(|| path.parent().map(Path::to_path_buf))
                    .unwrap_or_else(|| path.clone());
                let file = ActiveEnvFile::local(worktree_root, path.clone());
                this.show_push(entry, file, window, cx);
            });
        })
        .detach();
    }

    fn status_line(&self, cx: &App) -> Option<(SharedString, Color)> {
        match self.session.read(cx).status() {
            EnvStatus::Idle => None,
            EnvStatus::Working => Some((t("working…").into(), Color::Muted)),
            EnvStatus::Done(message) => Some((message.clone(), Color::Muted)),
            EnvStatus::NeedsRecoveryKey => Some((
                t("Enter your recovery key first — Account → Enter Recovery Key…").into(),
                Color::Warning,
            )),
            EnvStatus::KeyMismatch => Some((
                t("These files were encrypted with a different key, probably rotated elsewhere.")
                    .into(),
                Color::Error,
            )),
            EnvStatus::Rollback { seen, got } => Some((
                tr!("The server offered version {got} of a file this machine already has at {seen}. Nothing was written.", got, seen)
                .into(),
                Color::Error,
            )),
            EnvStatus::PlanLimited(limit) => Some((limit.sentence().into(), Color::Warning)),
            EnvStatus::Failed(message) => Some((message.clone(), Color::Error)),
        }
    }

    /// The headline and the sentence under it, which say why the window opened.
    fn heading(&self) -> (SharedString, SharedString) {
        match &self.purpose {
            Purpose::Browse => (
                t("Environment files").into(),
                t("Names and paths are decrypted here. The server holds ciphertext and opaque identifiers.").into(),
            ),
            Purpose::Bind { .. } => (
                t("Which project is this checkout?").into(),
                t("Recorded on this machine only — the answer is never sent.").into(),
            ),
            Purpose::Send { file } => (
                tr!("Send {file}", file = file.display_name()).into(),
                tr!("Pick the project {file} belongs to. You will see the exact bytes before anything leaves.", file = file.relative_label())
                .into(),
            ),
        }
    }
}

impl Render for VaultModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (headline, description) = self.heading();

        // Read out of the purpose before the session borrow, so the row
        // closures below do not have to hold on to `self`.
        let bind_root = match &self.purpose {
            Purpose::Bind { checkout } => Some(checkout.clone()),
            _ => None,
        };
        let picking = !matches!(self.purpose, Purpose::Browse);
        let renaming = self.renaming;
        let team_tab = !picking && team_vault_section::team_tab_available(cx);
        let team_section = self.team.clone().filter(|_| team_tab && self.showing_team);
        let showing_team = team_section.is_some();

        let plan = Account::global(cx);
        let plan = plan.as_ref().and_then(|account| account.read(cx).plan());
        let read_only = shows_read_only_banner(plan);
        let grandfathered = grandfather_note(plan);
        let session = self.session.read(cx);
        let unlocked = session.is_unlocked(cx);
        let working = matches!(session.status(), EnvStatus::Working);
        let plan_limited = matches!(session.status(), EnvStatus::PlanLimited(_));
        let manifest = session.manifest();
        let deleted_elsewhere: Vec<EntryId> = session.reconciliation().deleted_elsewhere.clone();

        let mut rows = v_flex().w_full().gap_1();

        if unlocked && let Some(note) = grandfathered {
            rows = rows.child(
                h_flex()
                    .gap_2()
                    .p_2()
                    .justify_between()
                    .child(Label::new(note).size(LabelSize::Small).color(Color::Muted))
                    .child(upgrade_button("env-vault-grandfather-upgrade")),
            );
        }

        if unlocked && read_only {
            // Said, not enforced: the server decides, and a plan read a minute
            // ago must not stop someone who has just upgraded.
            rows = rows.child(
                h_flex()
                    .gap_2()
                    .p_2()
                    .justify_between()
                    .child(
                        Label::new(t(
                            "Your files stay readable and removable here; Pro keeps them in sync.",
                        ))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                    )
                    .child(upgrade_button("env-vault-banner-upgrade")),
            );
        }

        if !unlocked {
            // Not a list, and not an empty one either: this account has no
            // environment key yet, so there is nothing to list and one button
            // to press. Saying "no projects" here would be true and useless.
            rows = rows.child(
                v_flex()
                    .gap_2()
                    .p_2()
                    .child(
                        Label::new(
                            t("Environment sync is not set up on this account yet. Setting it up creates a key, wrapped under the recovery key you already have — there is no second phrase to write down."),
                        )
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                    )
                    .child(
                        Button::new("env-vault-set-up", t("Set Up Environment Sync"))
                            .style(ButtonStyle::Filled)
                            .start_icon(Icon::new(IconName::LockOutlined).size(IconSize::Small))
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.session
                                    .update(cx, |session, cx| session.create_key(cx))
                                    .detach_and_log_err(cx);
                            })),
                    ),
            );
        } else if manifest.projects.is_empty() {
            // An empty state that only describes itself is a dead end, so the
            // action that resolves it sits inside it.
            rows = rows.child(
                v_flex()
                    .gap_2()
                    .p_2()
                    .items_start()
                    .child(
                        Label::new(if picking {
                            t("No projects yet. Name one and this file goes straight into it.")
                        } else {
                            t("No projects yet. Make one, then add the files that belong to it.")
                        })
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                    )
                    .when(!self.naming, |this| {
                        this.child(
                            Button::new("env-vault-first-project", t("New Project\u{2026}"))
                                .style(ButtonStyle::Filled)
                                .start_icon(Icon::new(IconName::Plus).size(IconSize::Small))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.naming = true;
                                    window.focus(&this.name_input.focus_handle(cx), cx);
                                    cx.notify();
                                })),
                        )
                    }),
            );
        }

        for (project_id, project) in &manifest.projects {
            let project_id = *project_id;
            let file_count = project.entries.len();
            let bound_here = bind_root
                .as_ref()
                .is_some_and(|checkout| session.project_for_checkout(checkout) == Some(project_id));

            let mut header = ListItem::new(SharedString::from(format!(
                "env-vault-project-{}",
                project_id.as_hex()
            )))
            .rounded()
            .start_slot(
                Icon::new(IconName::Folder)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(Label::new(project.name.clone()))
                    .child(
                        Label::new(match file_count {
                            0 => t("no files").to_string(),
                            many => tr_plural!(many, "{count} file", "{count} files"),
                        })
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                    ),
            );

            if picking {
                // The whole row is the target rather than a small button at
                // its end: it is the only thing this window is asking for.
                header = header
                    .selectable(true)
                    .end_slot(if bound_here {
                        Icon::new(IconName::Check)
                            .size(IconSize::Small)
                            .color(Color::Accent)
                    } else {
                        Icon::new(IconName::ArrowUp)
                            .size(IconSize::Small)
                            .color(Color::Muted)
                    })
                    .tooltip(Tooltip::text(if bound_here {
                        t("Already this checkout's project")
                    } else {
                        t("Use this project")
                    }))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.choose(project_id, window, cx)),
                    );
            } else {
                header = header.end_slot(
                    Button::new(
                        SharedString::from(format!("env-vault-add-file-{}", project_id.as_hex())),
                        t("Add File\u{2026}"),
                    )
                    .start_icon(Icon::new(IconName::Plus).size(IconSize::Small))
                    .tooltip(Tooltip::text(t(
                        "Pick a file on this machine, including dotfiles",
                    )))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose_file(project_id, window, cx)
                    })),
                );
            }

            let mut entries = v_flex().w_full().gap_0p5();
            for (entry_id, entry) in &project.entries {
                let entry_id = *entry_id;
                let missing = deleted_elsewhere.contains(&entry_id);
                let being_renamed = renaming == Some(entry_id);
                entries = entries.child(
                    ListItem::new(SharedString::from(format!(
                        "env-vault-entry-{}",
                        entry_id.as_hex()
                    )))
                    .rounded()
                    .indent_level(1)
                    .start_slot(
                        Icon::new(if missing {
                            IconName::Warning
                        } else {
                            IconName::FileLock
                        })
                        .size(IconSize::Small)
                        .color(if missing {
                            Color::Warning
                        } else {
                            Color::Muted
                        }),
                    )
                    .child(if being_renamed {
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_center()
                            .child(div().flex_1().child(self.rename_input.clone()))
                            .child(
                                Button::new(
                                    SharedString::from(format!(
                                        "env-vault-rename-save-{}",
                                        entry_id.as_hex()
                                    )),
                                    t("Save"),
                                )
                                .style(ButtonStyle::Filled)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit_rename(window, cx)
                                })),
                            )
                            .into_any_element()
                    } else {
                        v_flex()
                            .child(Label::new(entry.path.clone()).size(LabelSize::Small))
                            .when(missing, |this| {
                                this.child(
                                    Label::new(
                                        t("deleted on another machine — the local file is untouched"),
                                    )
                                    .size(LabelSize::XSmall)
                                    .color(Color::Warning),
                                )
                            })
                            .into_any_element()
                    })
                    .end_slot(
                        h_flex()
                            .gap_0p5()
                            .when(!being_renamed, |this| {
                                this.child(
                                    IconButton::new(
                                        SharedString::from(format!(
                                            "env-vault-rename-{}",
                                            entry_id.as_hex()
                                        )),
                                        IconName::Pencil,
                                    )
                                    .icon_size(IconSize::Small)
                                    .tooltip(Tooltip::text(
                                        t("Rename it. The name is also where a fetch writes the file, on every machine"),
                                    ))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.start_rename(entry_id, window, cx)
                                    })),
                                )
                            })
                            .child(
                                IconButton::new(
                                    SharedString::from(format!(
                                        "env-vault-fetch-{}",
                                        entry_id.as_hex()
                                    )),
                                    IconName::CloudDownload,
                                )
                                .icon_size(IconSize::Small)
                                .tooltip(Tooltip::text(
                                    t("Bring this file down. You see what changes before anything is written"),
                                ))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.fetch_entry(entry_id, window, cx)
                                })),
                            )
                            .child(
                                IconButton::new(
                                    SharedString::from(format!(
                                        "env-vault-forget-{}",
                                        entry_id.as_hex()
                                    )),
                                    IconName::Trash,
                                )
                                .icon_size(IconSize::Small)
                                .tooltip(Tooltip::text(
                                    t("Removes it from your account. The file on this machine is left alone"),
                                ))
                                .on_click(cx.listener(move |this, _, _window, cx| {
                                    this.session.update(cx, |session, cx| {
                                        session.forget_entry(entry_id, cx)
                                    });
                                })),
                            ),
                    ),
                );
            }

            rows = rows.child(
                v_flex()
                    .w_full()
                    .child(header)
                    .when(!picking, |this| this.child(entries)),
            );
        }

        let status = self.status_line(cx).filter(|_| !showing_team);
        let this = cx.weak_entity();

        div()
            .key_context("EnvVaultModal")
            .track_focus(&self.focus_handle)
            .elevation_3(cx)
            .occlude()
            .w(rems_from_px(dialog::OTHER_ZODES_WIDTH))
            .max_h(rems(40.))
            .debug_selector(|| "env-vault-modal".into())
            .on_action(cx.listener(|this, _: &menu::Cancel, _window, cx| {
                // The open row first, the window second. Escape closing
                // everything would throw away a half-typed name to answer
                // "never mind this one".
                if this.renaming.take().is_some() {
                    cx.notify();
                    return;
                }
                cx.emit(DismissEvent);
            }))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                if this.renaming.is_some() {
                    this.commit_rename(window, cx);
                } else if this.naming {
                    this.create_project(window, cx);
                }
            }))
            .child(
                Modal::new("env-vault", None)
                    .header(
                        ModalHeader::new()
                            .icon(
                                Icon::new(IconName::FileLock)
                                    .size(IconSize::Small)
                                    .color(Color::Muted),
                            )
                            .headline(headline)
                            .description(description),
                    )
                    .section(
                        Section::new().padded(false).child(
                            v_flex()
                                .w_full()
                                .when(team_tab, |container| {
                                    container.child(team_vault_section::tab_bar(
                                        showing_team,
                                        move |team, _window, cx| {
                                            this.update(cx, |modal, cx| modal.select_tab(team, cx))
                                                .log_err();
                                        },
                                    ))
                                })
                                .child(ListSeparator)
                                .map(|container| match team_section {
                                    Some(section) => container.child(section),
                                    None => container.child(
                                        div()
                                            .id("env-vault-body")
                                            .w_full()
                                            .max_h(rems(22.))
                                            .p_1()
                                            .overflow_y_scroll()
                                            .child(rows),
                                    ),
                                })
                                .when(unlocked && self.naming && !showing_team, |this| {
                                    this.child(ListSeparator).child(
                                        v_flex()
                                            .w_full()
                                            .p_2()
                                            .gap_1()
                                            // A visible label, not just a
                                            // placeholder: the placeholder is
                                            // an example name and vanishes the
                                            // moment anything is typed.
                                            .child(
                                                Label::new(t("Project name"))
                                                    .size(LabelSize::Small)
                                                    .color(Color::Muted),
                                            )
                                            .child(
                                                h_flex()
                                                    .w_full()
                                                    .gap_2()
                                                    .items_center()
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .child(self.name_input.clone()),
                                                    )
                                                    .child(
                                                        Button::new("env-vault-create", t("Add"))
                                                            .style(ButtonStyle::Filled)
                                                            .disabled(
                                                                self.name_input.read(cx).is_empty(cx),
                                                            )
                                                            .on_click(cx.listener(
                                                                |this, _, window, cx| {
                                                                    this.create_project(window, cx)
                                                                },
                                                            )),
                                                    ),
                                            ),
                                    )
                                })
                                .when_some(status, |this, (message, color)| {
                                    let severity = match color {
                                        Color::Error => Some(Severity::Error),
                                        Color::Muted => None,
                                        _ => Some(Severity::Warning),
                                    }
                                    .filter(|_| !working);
                                    let content = h_flex()
                                        .w_full()
                                        .gap_1p5()
                                        .items_center()
                                        .when(working, |this| {
                                            this.child(
                                                Icon::new(IconName::LoadCircle)
                                                    .size(IconSize::Small)
                                                    .color(Color::Muted)
                                                    .with_rotate_animation(2),
                                            )
                                        })
                                        .when_some(severity, |this, severity| {
                                            this.child(
                                                Icon::new(if severity == Severity::Error {
                                                    IconName::XCircle
                                                } else {
                                                    IconName::Warning
                                                })
                                                .size(IconSize::XSmall)
                                                .color(color),
                                            )
                                        })
                                        .child(
                                            Label::new(message).size(LabelSize::Small).color(color),
                                        )
                                        .when(plan_limited, |this| {
                                            this.child(div().flex_1())
                                                .child(upgrade_button("env-vault-upgrade"))
                                                .child(
                                                    Button::new(
                                                        "env-vault-manage-plan",
                                                        t("Manage Plan\u{2026}"),
                                                    )
                                                    .tooltip(Tooltip::text(
                                                        t("Opens your billing page in your browser"),
                                                    ))
                                                    .on_click(|_, _window, cx| {
                                                        cx.open_url(&zode_account::billing_url())
                                                    }),
                                                )
                                        });
                                    this.child(ListSeparator).child(
                                        v_flex()
                                            .w_full()
                                            .px(px(dialog::MODAL_BODY_X))
                                            .py_2()
                                            .child(match severity {
                                                Some(severity) => dialog_banner(severity, cx)
                                                    .items_center()
                                                    .child(content)
                                                    .into_any_element(),
                                                None => content.into_any_element(),
                                            }),
                                    )
                                }),
                        ),
                    )
                    .footer(
                        ModalFooter::new()
                            .start_slot(
                                div().when(
                                    unlocked && !manifest.projects.is_empty() && !showing_team,
                                    |this| {
                                    this.child(
                                        Button::new("env-vault-new-project", t("New Project\u{2026}"))
                                            .start_icon(
                                                Icon::new(IconName::Plus).size(IconSize::Small),
                                            )
                                            .tooltip(Tooltip::text(
                                                t("A project groups the environment files that belong together"),
                                            ))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.naming = !this.naming;
                                                if this.naming {
                                                    window
                                                        .focus(&this.name_input.focus_handle(cx), cx);
                                                }
                                                cx.notify();
                                            })),
                                    )
                                }),
                            )
                            .end_slot(
                                h_flex().gap_1().child(
                                    Button::new("env-vault-close", t("Close"))
                                        .style(ButtonStyle::Filled)
                                        .on_click(
                                        cx.listener(|_this, _, _window, cx| cx.emit(DismissEvent)),
                                    ),
                                ),
                            ),
                    ),
            )
    }
}

/// Whether the vault says its files no longer sync on this plan.
///
/// Only once the plan has been read and says `.env` sync is not in it -- Free,
/// after any grandfathered window has ended. An unknown plan says nothing.
fn shows_read_only_banner(plan: Option<&PlanSummary>) -> bool {
    plan.is_some_and(|plan| !plan.limits.env_sync)
}

/// When `.env` sync leaves a grandfathered Free account, while it still has it.
fn grandfather_note(plan: Option<&PlanSummary>) -> Option<String> {
    let plan = plan.filter(|plan| plan.limits.env_sync)?;
    let until = plan.grandfather_env_until.as_ref()?;
    // The server sends an ISO timestamp; the day is all a person needs.
    let day = until.get(..10).unwrap_or(until.as_ref());
    Some(tr!(
        ".env sync stays included until {day}; after that it is part of Pro.",
        day
    ))
}

fn upgrade_button(id: &'static str) -> Button {
    Button::new(id, t("Upgrade\u{2026}"))
        .style(ButtonStyle::Filled)
        .tooltip(Tooltip::text(t("Opens the plans page in your browser")))
        .on_click(|_, _window, cx| cx.open_url(&zode_account::pricing_url()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use zode_account::{Account, AccountStatus, AccountUser};
    use zode_env_sync::manifest::{Manifest, ManifestEntry, ManifestProject};

    fn init_theme(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            // The name and rename fields are `InputField`s, and the factory
            // behind every one of them is installed here.
            editor::init(cx);
        });
    }

    fn session(manifest: Option<Manifest>, cx: &mut TestAppContext) -> Entity<EnvSession> {
        let account = cx.update(|cx| {
            cx.new(|_| {
                Account::for_test(AccountStatus::SignedIn(AccountUser {
                    id: "1".into(),
                    email: "ada@example.com".into(),
                    name: None,
                    avatar_url: None,
                }))
            })
        });
        let session = cx.update(|cx| cx.new(|_| EnvSession::new(account)));
        if let Some(manifest) = manifest {
            session.update(cx, |session, cx| {
                session.set_manifest_for_test(manifest, cx)
            });
        }
        session
    }

    fn populated() -> Manifest {
        let mut manifest = Manifest::new();
        manifest.projects.insert(
            ProjectId::parse(&"11".repeat(16)).unwrap(),
            ManifestProject {
                name: "acme-api".into(),
                entries: BTreeMap::from([(
                    EntryId::parse(&"a1".repeat(16)).unwrap(),
                    ManifestEntry {
                        path: "services/api/.env.production".into(),
                        seq: 3,
                    },
                )]),
            },
        );
        manifest
    }

    fn a_file() -> ActiveEnvFile {
        ActiveEnvFile::local(
            PathBuf::from("/checkout"),
            PathBuf::from("/checkout/services/api/.env"),
        )
    }

    const WSL_HOST: &str = r#"["wsl","Ubuntu",null]"#;

    /// A file on a remote host, counting how often it is read there.
    #[derive(Default)]
    struct HostFile {
        reads: std::sync::atomic::AtomicUsize,
    }

    impl zode_env_sync::EnvFile for HostFile {
        fn read(&self) -> zode_env_sync::EnvFileFuture<'_, Option<Vec<u8>>> {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Ok(Some(b"API_KEY=on_the_host\n".to_vec())) })
        }

        fn write_atomic(&self, _contents: Vec<u8>) -> zode_env_sync::EnvFileFuture<'_, ()> {
            Box::pin(async {
                Err(zode_env_sync::EnvSyncError::Io(
                    "sending must never write".into(),
                ))
            })
        }
    }

    struct Directory(PathBuf);

    impl Drop for Directory {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    fn a_plan(env_sync: bool) -> PlanSummary {
        let tier = if env_sync { "pro" } else { "free" };
        PlanSummary::parse(
            &format!(
                r#"{{"tier":"{tier}","source":"free","status":"active","limits":{{"syncDevices":{{"used":1,"max":2}},"envSync":{env_sync},"relayDailyBytes":2147483648,"teamVault":false}}}}"#
            ),
            &zode_account::web_url(),
        )
        .expect("a valid plan")
    }

    #[test]
    fn the_read_only_banner_follows_the_plan_and_says_nothing_without_one() {
        assert!(
            !shows_read_only_banner(None),
            "an unknown plan says nothing"
        );
        assert!(!shows_read_only_banner(Some(&a_plan(true))));
        assert!(shows_read_only_banner(Some(&a_plan(false))));
    }

    /// A Free account that used `.env` sync before plans existed keeps it for a
    /// while; it is told until when, so the end is not a surprise.
    #[test]
    fn a_grandfathered_account_is_told_when_env_sync_leaves_free() {
        let grandfathered = PlanSummary::parse(
            r#"{"tier":"free","source":"grandfather","status":"active","limits":{"syncDevices":{"used":1,"max":2},"envSync":true,"relayDailyBytes":null,"teamVault":false},"grandfather":{"envSyncUntil":"2027-11-03T00:00:00.000Z"}}"#,
            &zode_account::web_url(),
        )
        .expect("a valid plan");
        let note = grandfather_note(Some(&grandfathered)).expect("a note");
        assert!(note.contains("2027-11-03"), "{note}");
        assert!(!shows_read_only_banner(Some(&grandfathered)));

        assert_eq!(grandfather_note(None), None);
        assert_eq!(
            grandfather_note(Some(&a_plan(true))),
            None,
            "Pro has nothing to end"
        );
        assert_eq!(
            grandfather_note(Some(&a_plan(false))),
            None,
            "already read-only"
        );
    }

    #[gpui::test]
    fn the_window_draws_a_plan_refusal(cx: &mut TestAppContext) {
        init_theme(cx);
        let session = session(Some(populated()), cx);
        let (modal, cx) = cx.add_window_view(|window, cx| {
            VaultModal::new(session.clone(), WeakEntity::new_invalid(), window, cx)
        });
        // Opening the window unlocks first, which settles on its own status;
        // the refusal is what a later request answered.
        cx.run_until_parked();
        session.update(cx, |session, cx| {
            session.set_status_for_test(
                EnvStatus::PlanLimited(zode_account::PlanLimit::from_body(
                    r#"{"error":"env_sync_not_in_plan"}"#,
                    &zode_account::web_url(),
                )),
                cx,
            )
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        modal.update(cx, |modal, cx| {
            let (message, color) = modal.status_line(cx).expect("the refusal is said");
            assert_eq!(
                message,
                ".env sync is part of Pro. Nothing was uploaded; your synced files are still readable."
            );
            assert_eq!(color, Color::Warning);
        });
    }

    #[gpui::test]
    fn the_window_draws_an_empty_vault(cx: &mut TestAppContext) {
        init_theme(cx);
        let session = session(None, cx);
        let (_modal, cx) = cx.add_window_view(|window, cx| {
            VaultModal::new(session, WeakEntity::new_invalid(), window, cx)
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }

    /// A window of lists is the medium tier of modal widths.
    #[gpui::test]
    fn the_window_is_530_wide(cx: &mut TestAppContext) {
        init_theme(cx);
        cx.update(|cx| {
            use gpui::UpdateGlobal as _;
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.theme.ui_font_size = Some(settings::FontSize(16.));
                });
            });
        });
        let session = session(Some(populated()), cx);
        let (_modal, cx) = cx.add_window_view(|window, cx| {
            VaultModal::new(session, WeakEntity::new_invalid(), window, cx)
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let bounds = cx
            .debug_bounds("env-vault-modal")
            .expect("the modal must be drawn");
        assert_eq!(bounds.size.width, gpui::px(530.));
    }

    /// The Add button's enabled state is read from the name field when the
    /// window draws, so an edit to the field has to reach the window. The field
    /// is its own view now, and nothing but its edit event carries that across.
    #[gpui::test]
    fn typing_a_project_name_redraws_the_window(cx: &mut TestAppContext) {
        init_theme(cx);
        let session = session(Some(populated()), cx);
        let (modal, cx) = cx.add_window_view(|window, cx| {
            VaultModal::new(session, WeakEntity::new_invalid(), window, cx)
        });
        cx.run_until_parked();

        let redraws = std::rc::Rc::new(std::cell::Cell::new(0usize));
        cx.update(|_window, cx| {
            cx.observe(&modal, {
                let redraws = redraws.clone();
                move |_modal, _cx| redraws.set(redraws.get() + 1)
            })
            .detach();
        });

        modal.update_in(cx, |modal, window, cx| {
            modal.naming = true;
            modal
                .name_input
                .update(cx, |field, cx| field.set_text("acme-web", window, cx));
        });
        cx.run_until_parked();

        assert!(
            redraws.get() > 0,
            "an edit to the name field must notify the window that reads it"
        );
    }

    #[gpui::test]
    fn the_window_draws_projects_and_files(cx: &mut TestAppContext) {
        init_theme(cx);
        let session = session(Some(populated()), cx);
        let (_modal, cx) = cx.add_window_view(|window, cx| {
            VaultModal::new(session, WeakEntity::new_invalid(), window, cx)
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn an_account_with_no_key_is_offered_set_up_rather_than_an_empty_list(cx: &mut TestAppContext) {
        // The dead end this window used to be: it said "No projects yet" to an
        // account that had no environment key, which is true and unactionable.
        init_theme(cx);
        let session = session(None, cx);
        let (modal, cx) = cx.add_window_view(|window, cx| {
            VaultModal::new(session, WeakEntity::new_invalid(), window, cx)
        });
        cx.run_until_parked();

        modal.update(cx, |modal, cx| {
            assert!(
                !modal.session.read(cx).is_unlocked(cx),
                "the fixture account has no env key, which is the case under test",
            );
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn the_new_project_row_draws_and_refuses_an_empty_name(cx: &mut TestAppContext) {
        init_theme(cx);
        let session = session(Some(populated()), cx);
        let (modal, cx) = cx.add_window_view(|window, cx| {
            VaultModal::new(session, WeakEntity::new_invalid(), window, cx)
        });
        cx.run_until_parked();

        modal.update_in(cx, |modal, window, cx| {
            modal.naming = true;
            // Nothing typed: adding must be a no-op rather than creating a
            // project with an empty name nobody can identify later.
            let before = modal.session.read(cx).manifest().projects.len();
            modal.create_project(window, cx);
            assert_eq!(modal.session.read(cx).manifest().projects.len(), before);
            assert!(modal.naming, "the row stays open so the name can be typed");
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn sending_draws_a_picker_rather_than_the_whole_vault(cx: &mut TestAppContext) {
        init_theme(cx);
        let session = session(Some(populated()), cx);
        let (modal, cx) = cx.add_window_view(|window, cx| {
            VaultModal::sending(session, WeakEntity::new_invalid(), a_file(), window, cx)
        });
        cx.run_until_parked();

        modal.update(cx, |modal, _cx| {
            let (headline, description) = modal.heading();
            assert!(
                headline.contains(".env"),
                "the headline must name the file being sent, got {headline:?}",
            );
            assert!(
                description.contains("services/api/.env"),
                "the sentence must show where in the checkout it came from, got {description:?}",
            );
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn naming_a_project_while_a_file_waits_sends_it_without_a_second_choice(
        cx: &mut TestAppContext,
    ) {
        // The complaint this answers: pushing a file used to mean binding the
        // checkout, opening the vault, making a project and then finding the
        // file picker. One name is now enough.
        init_theme(cx);
        let directory = Directory(
            std::env::temp_dir().join(format!("zode-env-vault-local-send-{}", std::process::id())),
        );
        let session = session(None, cx);
        session.update(cx, |session, _cx| {
            session.keep_files_in_for_test(&directory.0)
        });
        let (modal, cx) = cx.add_window_view({
            let session = session.clone();
            |window, cx| {
                VaultModal::sending(session, WeakEntity::new_invalid(), a_file(), window, cx)
            }
        });
        cx.run_until_parked();

        modal.update_in(cx, |modal, window, cx| {
            modal.naming = true;
            modal
                .name_input
                .update(cx, |field, cx| field.set_text("acme-api", window, cx));
            modal.create_project(window, cx);
        });
        cx.run_until_parked();

        session.update(cx, |session, _cx| {
            let projects = &session.manifest().projects;
            assert_eq!(projects.len(), 1, "the named project must exist");
            let project = projects.values().next().expect("just asserted one");
            assert_eq!(project.name, "acme-api");
            assert_eq!(
                project.entries.len(),
                1,
                "the waiting file must have been filed under it without a second prompt",
            );
            let entry = project.entries.values().next().expect("just asserted one");
            assert_eq!(
                entry.path, "services/api/.env",
                "the path must be relative to the checkout, so a pull elsewhere lands right",
            );
        });

        // Picking the project also answered "which project is this checkout?",
        // because that is the same fact.
        session.update(cx, |session, _cx| {
            assert!(
                session.project_for(&PathBuf::from("/checkout")).is_some(),
                "the checkout must be bound by the same choice",
            );
        });
    }

    #[gpui::test]
    fn fetching_onto_a_file_that_is_already_there_asks_first(cx: &mut TestAppContext) {
        // Choosing a folder that already holds the file used to answer
        // "already up to date", which reads as a refusal. The platform asks
        // now, and Cancel must leave the file completely alone.
        init_theme(cx);
        let session = session(Some(populated()), cx);
        let (modal, cx) = cx.add_window_view({
            let session = session.clone();
            |window, cx| VaultModal::new(session, WeakEntity::new_invalid(), window, cx)
        });
        cx.run_until_parked();

        let occupied = std::env::temp_dir().join(format!(
            "zode-env-occupied-{}-{}.env",
            std::process::id(),
            line!()
        ));
        std::fs::write(&occupied, b"A=already here\n").expect("the fixture");
        let entry = EntryId::parse(&"a1".repeat(16)).expect("a valid id");

        session.update(cx, |session, cx| {
            session.set_status_for_test(EnvStatus::Idle, cx)
        });
        modal.update_in(cx, |modal, window, cx| {
            modal.pull_into(entry, occupied.clone(), window, cx)
        });
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        session.update(cx, |session, _cx| {
            assert_eq!(
                session.status(),
                &EnvStatus::Idle,
                "cancelling must not start a fetch at all",
            );
        });
        assert_eq!(
            std::fs::read(&occupied).expect("the file survives"),
            b"A=already here\n",
            "cancelling must leave the file untouched",
        );

        // Replacing starts the fetch, which then stops on the missing key --
        // the observable proof that it began.
        modal.update_in(cx, |modal, window, cx| {
            modal.pull_into(entry, occupied.clone(), window, cx)
        });
        cx.simulate_prompt_answer("Replace");
        cx.run_until_parked();
        session.update(cx, |session, _cx| {
            assert_eq!(
                session.status(),
                &EnvStatus::NeedsRecoveryKey,
                "replacing must actually start the fetch",
            );
        });

        std::fs::remove_file(&occupied).ok();
    }

    #[gpui::test]
    fn renaming_a_file_draws_and_keeps_a_refused_name_on_screen(cx: &mut TestAppContext) {
        init_theme(cx);
        let session = session(Some(populated()), cx);
        let (modal, cx) = cx.add_window_view({
            let session = session.clone();
            |window, cx| VaultModal::new(session, WeakEntity::new_invalid(), window, cx)
        });
        cx.run_until_parked();

        let entry = EntryId::parse(&"a1".repeat(16)).expect("a valid id");

        modal.update_in(cx, |modal, window, cx| {
            modal.start_rename(entry, window, cx);
            assert_eq!(modal.renaming, Some(entry));
            assert_eq!(
                modal.rename_input.read(cx).text(cx),
                "services/api/.env.production",
                "the row must open on the name it is about to change",
            );
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        // A name that leaves the project is refused, and the row stays open --
        // closing it would throw away what was typed along with the reason.
        modal.update_in(cx, |modal, window, cx| {
            modal
                .rename_input
                .update(cx, |field, cx| field.set_text("../escape/.env", window, cx));
            modal.commit_rename(window, cx);
            assert_eq!(
                modal.renaming,
                Some(entry),
                "a refused name must leave the row open to fix",
            );
        });

        modal.update_in(cx, |modal, window, cx| {
            modal.rename_input.update(cx, |field, cx| {
                field.set_text("services/api/.env", window, cx)
            });
            modal.commit_rename(window, cx);
            assert_eq!(modal.renaming, None, "a good name closes the row");
        });
        cx.run_until_parked();

        session.update(cx, |session, _cx| {
            assert_eq!(
                session.relative_path_for(entry).as_deref(),
                Some("services/api/.env"),
            );
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn every_status_has_something_to_say(cx: &mut TestAppContext) {
        // Each branch of `status_line` is rendered at least once, so a new
        // variant cannot be added without a sentence for the user.
        init_theme(cx);
        let session = session(Some(populated()), cx);
        let (modal, cx) = cx.add_window_view({
            let session = session.clone();
            |window, cx| VaultModal::new(session, WeakEntity::new_invalid(), window, cx)
        });
        cx.run_until_parked();

        for status in [
            EnvStatus::Working,
            EnvStatus::Done("sent".into()),
            EnvStatus::NeedsRecoveryKey,
            EnvStatus::KeyMismatch,
            EnvStatus::Rollback { seen: 9, got: 4 },
            EnvStatus::Failed("the service is unreachable".into()),
        ] {
            session.update(cx, |session, cx| {
                session.set_status_for_test(status.clone(), cx)
            });
            cx.run_until_parked();
            modal.update(cx, |modal, cx| {
                let line = modal.status_line(cx);
                assert!(line.is_some(), "{status:?} renders nothing");
                assert!(
                    !line.unwrap().0.is_empty(),
                    "{status:?} renders an empty line"
                );
            });
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }

        session.update(cx, |session, cx| {
            session.set_status_for_test(EnvStatus::Idle, cx)
        });
        cx.run_until_parked();
        modal.update(cx, |modal, cx| assert!(modal.status_line(cx).is_none()));
    }

    #[gpui::test]
    fn sending_a_remote_file_binds_its_host_checkout_and_reads_it_there(cx: &mut TestAppContext) {
        init_theme(cx);
        let directory = Directory(
            std::env::temp_dir().join(format!("zode-env-vault-remote-send-{}", std::process::id())),
        );
        std::fs::create_dir_all(&directory.0).expect("the fixture directory");
        let session = session(None, cx);
        session.update(cx, |session, _cx| {
            session.keep_files_in_for_test(&directory.0);
            session.unlock_for_test(zode_env_sync::EnvDek::from_bytes(
                [0x33; zode_sync::DEK_LEN],
            ));
        });
        let host_file = Arc::new(HostFile::default());
        let checkout = Checkout::remote(WSL_HOST, "/home/me/acme");
        // A path on the host. Nothing is there on this machine, so a read of
        // it here would find no file and build nothing to send.
        let file = ActiveEnvFile {
            file: host_file.clone(),
            checkout: checkout.clone(),
            absolute: PathBuf::from("/home/me/acme/services/api/.env"),
        };
        let (modal, cx) = cx.add_window_view({
            let session = session.clone();
            |window, cx| VaultModal::sending(session, WeakEntity::new_invalid(), file, window, cx)
        });
        cx.run_until_parked();

        modal.update_in(cx, |modal, window, cx| {
            modal.naming = true;
            modal
                .name_input
                .update(cx, |field, cx| field.set_text("acme-api", window, cx));
            modal.create_project(window, cx);
        });
        cx.run_until_parked();

        session.read_with(cx, |session, _cx| {
            let project = session
                .project_for_checkout(&checkout)
                .expect("the host's checkout is bound by the same choice");
            assert_eq!(
                session.project_for(Path::new("/home/me/acme")),
                None,
                "the host's directory was bound as one on this machine"
            );
            let entries = &session.manifest().projects[&project].entries;
            assert_eq!(
                entries
                    .values()
                    .map(|entry| entry.path.as_str())
                    .collect::<Vec<_>>(),
                vec!["services/api/.env"],
                "the path must be relative to the host's checkout"
            );
            assert!(
                session.prepared().is_some(),
                "the push must be built from what the host holds"
            );
        });
        assert_eq!(
            host_file.reads.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the file is read on its host, once"
        );
    }

    #[gpui::test]
    fn choosing_the_team_tab_makes_the_team_section_once(cx: &mut TestAppContext) {
        init_theme(cx);
        let team = crate::team_vault_section::tests::team_session(cx);
        cx.update(|cx| zode_team_vault::TeamVaultSession::set_global(team, cx));
        let session = session(Some(populated()), cx);
        let (modal, cx) = cx.add_window_view(|window, cx| {
            VaultModal::new(session, WeakEntity::new_invalid(), window, cx)
        });
        cx.run_until_parked();

        modal.update(cx, |modal, cx| {
            assert!(modal.team.is_none(), "opening the window reads no team");
            modal.select_tab(true, cx);
            assert!(modal.showing_team);
            let first = modal.team.clone().expect("the tab made its section");
            modal.select_tab(false, cx);
            assert!(!modal.showing_team);
            modal.select_tab(true, cx);
            assert_eq!(
                modal.team.as_ref().map(Entity::entity_id),
                Some(first.entity_id()),
                "going back to the tab keeps the section rather than reading again"
            );
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}
