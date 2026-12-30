use crate::{
    AgentView,
    agent_view::SessionIntent,
    session_history::{panel::AgentHistoryPanel, session_folder::in_folder_of},
};
use agent_sessions::{
    AgentCommand, AgentKind, Deletion, Fork, SessionProvider, SessionSummary,
    wire::WireDeleteOutcome,
};
use anyhow::Context as _;
use gpui::{App, AppContext as _, ClipboardItem, Context, Entity, SharedString, Task, Window};
use i18n::{error_text, mark, t, tr, tr_message, tr_plural, translate};
use project::agent_session_host::{
    AgentSessionHost, CommandDeleteOutcome, race_command_delete, run_command_delete,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use util::ResultExt as _;
use workspace::notifications::NotificationId;
use zode_actions::agent::PermissionPrompts;

/// Whether the directory a session ran in is still there.
///
/// The row's badge and every control that would run something in that directory
/// read this. A resume into a directory that no longer exists would start the CLI
/// in a place with none of the files the conversation is about.
pub(crate) fn cwd_exists(session: &SessionSummary) -> bool {
    directory_exists(&session.cwd)
}

pub(crate) use project::agent_session_host::directory_exists;

/// Why [`resume_session`] would do nothing for a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeRefusal {
    /// The agent has no way to do what was asked -- Codex and Copilot cannot
    /// fork.
    Unsupported,
    /// The directory the session ran in is not there any more.
    CwdGone,
}

/// Whether [`resume_session`] would refuse `session`, and why.
///
/// `resume_session` returns nothing and opens nothing when it refuses, which is
/// right for a button that is already disabled and wrong for a caller that has
/// to tell somebody else why nothing happened. This is the same two checks, in
/// the same order, asked first.
pub fn resume_refusal(session: &SessionSummary, fork: Fork) -> Option<ResumeRefusal> {
    if agent_cannot_resume(session, fork) {
        return Some(ResumeRefusal::Unsupported);
    }
    if !cwd_exists(session) {
        return Some(ResumeRefusal::CwdGone);
    }
    None
}

/// Whether the agent has no way to do `fork` with `session`.
///
/// Asked only so the control stays disabled where the agent cannot honour it
/// -- Codex has no fork. The command itself is rebuilt at spawn time from the
/// id, so what comes back here is discarded, and building it reads nothing.
fn agent_cannot_resume(session: &SessionSummary, fork: Fork) -> bool {
    agent_sessions::provider_for(session.agent)
        .resume_command(session, fork)
        .is_none()
}

/// [`resume_refusal`], asked of the host the session is on: whether the agent
/// can do it, and whether the directory it ran in is there *on that host*.
///
/// A remote session's directory names a path on the remote, which on this
/// machine may be nothing at all -- a WSL path is not even absolute on Windows
/// -- or, worse, some unrelated local folder that happens to share it.
///
/// An error is a host that could not be asked, which is not an answer about
/// the directory: a caller refuses the resume, since a tab opened into a
/// directory nobody could check would be a guess, and says why -- a server
/// that is out of date has a fix, and a refusal that reads as "the folder is
/// gone" hides it.
pub fn resume_refusal_on(
    host: &AgentSessionHost,
    session: &SessionSummary,
    fork: Fork,
    cx: &App,
) -> Task<anyhow::Result<Option<ResumeRefusal>>> {
    if agent_cannot_resume(session, fork) {
        return Task::ready(Ok(Some(ResumeRefusal::Unsupported)));
    }
    let checked = host.directories_exist(vec![session.cwd.clone()], cx);
    let agent = project::AgentId::new(session.agent.builtin_agent_id());
    // These sessions go with the account they ran under, and the row stays
    // until the next look at the stores.
    let held = (matches!(host, AgentSessionHost::Local(_))
        && crate::account_launch::separate::cli(&agent).is_some())
    .then(|| host.find(session.agent, &session.id, cx));
    let agent_label = session.agent.label();
    cx.background_spawn(async move {
        let exists = checked
            .await
            .context(mark("could not check the session's folder on its host"))?;
        if exists.first() != Some(&true) {
            return Ok(Some(ResumeRefusal::CwdGone));
        }
        if let Some(held) = held {
            anyhow::ensure!(
                held.await?.is_some(),
                tr_message!("This {agent_label} session is no longer on this machine. It was deleted, or the \
                 account it ran under was removed.", agent_label));
        }
        Ok(None)
    })
}

/// What a tab opened onto `session` is bound to.
///
/// A fork is deliberately NOT tracked. `--fork-session` makes the CLI mint a
/// *new* id, so a tab carrying the id we resumed from would come back on the
/// original conversation rather than the fork -- the one failure this whole
/// feature exists to avoid, and silent. It is not untracked either: a tab with
/// no intent starts the CLI with no arguments, and nothing would have been
/// forked. It carries its source instead, which is only read to build the
/// command that branches off it.
fn intent_for_resume(session: &SessionSummary, fork: Fork) -> SessionIntent {
    let id: gpui::SharedString = session.id.to_string().into();
    match fork {
        Fork::Continue => SessionIntent::Tracked(id),
        Fork::New => SessionIntent::Fork(id),
    }
}

/// Opens a tab back on `session`, or branches a new one off it.
///
/// Free rather than a method on the history panel: the sidebar reaches the same
/// sessions through the shared session index, and the rules about what may be
/// resumed -- the agent must support it, the working directory must still exist,
/// a fork must not carry the id it forked from -- belong to the operation, not
/// to whichever surface asked for it.
///
/// Whether it may be resumed is decided off the foreground thread, by the host
/// the session is on (see [`resume_refusal_on`]), so the tab opens a moment
/// after this returns, and not at all when the answer is no.
pub fn resume_session(
    workspace: &Entity<workspace::Workspace>,
    session: &SessionSummary,
    fork: Fork,
    window: &mut Window,
    cx: &mut App,
) {
    resume_session_with_prompts(
        workspace,
        session,
        fork,
        PermissionPrompts::AsConfigured,
        window,
        cx,
    );
}

/// [`resume_session`], with the permission prompts the resumed agent runs
/// with. `SkipOnce` is for this tab only, exactly as for a new session.
pub fn resume_session_with_prompts(
    workspace: &Entity<workspace::Workspace>,
    session: &SessionSummary,
    fork: Fork,
    prompts: PermissionPrompts,
    window: &mut Window,
    cx: &mut App,
) {
    // A collaboration guest's sessions are on a collaborator's machine, which
    // nothing here can ask; a tab opened anyway would start fresh while
    // looking resumed.
    let Some(host) = session_host(workspace, cx) else {
        refuse_shared_resume(workspace, cx);
        return;
    };
    let refusal = resume_refusal_on(&host, session, fork, cx);
    let agent = session.agent.builtin_agent_id();
    // `SessionOrigin::new` drops the title of a tab that is not tracked -- so a
    // fork does not inherit the name of the conversation it branched from
    // without a second branch here.
    // Pinned to this very summary, not just its id: the caller has already
    // looked the session up and checked it against what may be opened, and a
    // second lookup by id can name a different copy of it.
    let origin = crate::SessionOrigin::new(
        intent_for_resume(session, fork),
        Some(session.title.as_str()),
    )
    .anchored_on(session);
    let workspace = workspace.downgrade();
    window
        .spawn(cx, async move |cx| {
            match refusal.await {
                Ok(None) => {}
                // The control that asked is disabled for these already.
                Ok(Some(_)) => return,
                Err(error) => {
                    log::warn!("not resuming a session: {error:#}");
                    workspace
                        .update(cx, |workspace, cx| {
                            show_message(
                                workspace,
                                (
                                    NotificationId::unique::<ResumeCheckFailed>(),
                                    error_text(&error).into(),
                                ),
                                cx,
                            )
                        })
                        .log_err();
                    return;
                }
            }
            workspace
                .update_in(cx, |workspace, window, cx| {
                    AgentView::open_tracked_with_prompts(
                        workspace, agent, origin, prompts, window, cx,
                    );
                })
                .log_err();
        })
        .detach();
}

/// The notification a resume raises when the session's host could not say
/// whether its folder is there.
pub(crate) struct ResumeCheckFailed;

/// What refusing a resume in a collaboration guest's project tells the
/// reader: its sessions are on the collaborator's machine.
pub(crate) const SHARED_RESUME_REFUSAL: &str =
    mark("Resuming a session of a shared project is not supported");

fn refuse_shared_resume(workspace: &Entity<workspace::Workspace>, cx: &mut App) {
    workspace.update(cx, |workspace, cx| {
        show_message(workspace, named_message(SHARED_RESUME_REFUSAL), cx)
    });
}

/// A message whose notification is named by its own text, so the same message
/// raised twice refreshes one toast rather than stacking a second.
fn named_message(text: &'static str) -> (NotificationId, SharedString) {
    (
        NotificationId::named(SharedString::new_static(text)),
        SharedString::new_static(translate(text)),
    )
}

fn show_message(
    workspace: &mut workspace::Workspace,
    (id, text): (NotificationId, SharedString),
    cx: &mut Context<workspace::Workspace>,
) {
    workspace.show_notification(id, cx, |cx| {
        cx.new(|cx| {
            workspace::notifications::simple_message_notification::MessageNotification::new(
                text, cx,
            )
        })
    });
}

/// What a confirmation adds when sessions it is about to take are running in
/// open tabs.
///
/// Said because the delete closes those tabs: a tab left open would go on
/// writing to a transcript that has been moved, and the row would come back.
pub(crate) fn running_in_tabs_note(running: usize, total: usize) -> Option<String> {
    Some(match (running, total) {
        (0, _) => return None,
        (_, 1) => t(
            "An open tab is running this session. It will be closed before the session is deleted.",
        )
        .to_string(),
        (running, _) => tr_plural!(
            running,
            "{count} of these sessions is running in an open tab. It will be closed before the session is deleted.",
            "{count} of these sessions are running in open tabs. It will be closed before the session is deleted."
        ),
    })
}

/// How many of `sessions` a tab whose agent is alive is running.
pub(crate) fn running_in_tabs<'a>(
    sessions: impl IntoIterator<Item = (AgentKind, &'a Arc<str>)>,
    cx: &App,
) -> usize {
    let running = crate::agent_tabs::running_sessions(cx);
    if running.is_empty() {
        return 0;
    }
    sessions
        .into_iter()
        .filter(|(agent, id)| {
            running.contains(&(
                project::AgentId::new(agent.builtin_agent_id()),
                gpui::SharedString::from(id.to_string()),
            ))
        })
        .count()
}

/// How long a delete waits for the agents of the sessions it takes to exit.
const AGENT_EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Closes the tabs that have any of `sessions` open, once a delete is
/// confirmed, and waits for their agents to exit: `true` once none is running,
/// `false` when one outlived [`AGENT_EXIT_WAIT`].
///
/// Waited for because a CLI that is still shutting down writes its last lines
/// after the tab is gone, and a write landing after the delete puts the
/// session back -- a Copilot or Claude transcript reappears in the list.
pub fn close_session_tabs_and_wait<'a>(
    sessions: impl IntoIterator<Item = (AgentKind, &'a Arc<str>)>,
    cx: &mut App,
) -> Task<bool> {
    let sessions: collections::HashSet<_> = sessions
        .into_iter()
        .map(|(agent, id)| {
            (
                project::AgentId::new(agent.builtin_agent_id()),
                gpui::SharedString::from(id.to_string()),
            )
        })
        .collect();
    // One may also run in the background with no tab to show it.
    let keys: Vec<_> = sessions
        .iter()
        .map(|(agent, id)| (agent.clone(), crate::hosted::session_key(agent, id)))
        .collect();
    let views = crate::agent_tabs::tabs_with(&sessions, cx);
    let exited = stop_agent_tabs_and_wait(&views, cx);
    crate::agent_tabs::close_tabs(&sessions, cx);
    cx.background_spawn(async move {
        let exited = exited.await;
        match crate::hosted::end_sessions(&keys) {
            Ok(ended) => exited && ended,
            Err(error) => {
                log::error!("looking for the sessions' background agents: {error:#}");
                false
            }
        }
    })
}

/// Ends the agent CLI of each of `views` and waits for every one to exit:
/// `true` once none is running, `false` when one outlived
/// [`AGENT_EXIT_WAIT`]. The tabs stay open; closing them is the caller's.
///
/// For a caller that finds the tabs itself -- removing a checkout takes every
/// agent tab rooted in it, tracked or not.
pub fn stop_agent_tabs_and_wait(views: &[Entity<AgentView>], cx: &mut App) -> Task<bool> {
    // Ended before the tabs close, so a tab still on screen does not react to
    // its CLI's exit by starting a shell.
    let stopping = views
        .iter()
        .filter_map(|view| crate::agent_tabs::stop_for_delete(view, cx))
        .collect();
    crate::agent_tabs::wait_for_exit(stopping, AGENT_EXIT_WAIT, cx)
}

/// Says that a delete took nothing because an agent it waited on is still
/// running.
fn notify_agent_still_running(
    workspace: &gpui::WeakEntity<workspace::Workspace>,
    cx: &mut impl gpui::AppContext,
) {
    workspace
        .update(cx, |workspace, cx| {
            workspace.show_notification(NotificationId::unique::<AgentStillRunning>(), cx, |cx| {
                cx.new(|cx| {
                    workspace::notifications::simple_message_notification::MessageNotification::new(
                        t(
                            "An agent running a session you are deleting is still running, \
                             so nothing was deleted. Close it and try again.",
                        ),
                        cx,
                    )
                })
            });
        })
        .log_err();
}

/// The sessions a delete is under way for, from its confirmation to its end
/// whatever the outcome; a second delete of one of them is refused quietly.
#[derive(Default)]
struct PendingDeletes(HashSet<Arc<str>>);

impl gpui::Global for PendingDeletes {}

fn delete_pending(id: &Arc<str>, cx: &App) -> bool {
    cx.try_global::<PendingDeletes>()
        .is_some_and(|pending| pending.0.contains(id))
}

/// Marks `ids` as being deleted until `delete` ends, however it ends.
fn hold_while_deleting(ids: Vec<Arc<str>>, delete: Task<()>, cx: &mut App) {
    cx.default_global::<PendingDeletes>()
        .0
        .extend(ids.iter().cloned());
    cx.spawn(async move |cx| {
        delete.await;
        cx.update(|cx| {
            let pending = &mut cx.default_global::<PendingDeletes>().0;
            for id in &ids {
                pending.remove(id);
            }
        });
    })
    .detach();
}

/// Whether a running tab that follows no session it can name may be writing
/// `session`, so deleting it now could lose the race with that tab's CLI: the
/// file trashed under it is written again, or the store row comes back.
///
/// For a store, any such tab of the agent in the same project; for files, any
/// in the session's folder. A tab whose project or folder is unknown counts.
fn untracked_tab_in_the_way(
    project: gpui::EntityId,
    session: &SessionSummary,
    deletion: &Deletion,
    cx: &App,
) -> bool {
    if !matches!(deletion, Deletion::Store | Deletion::Trash(_)) {
        return false;
    }
    let agent = project::AgentId::new(session.agent.builtin_agent_id());
    crate::agent_tabs::running_untracked_tabs(&agent, cx)
        .iter()
        .any(|tab| match deletion {
            Deletion::Store => tab.project.is_none_or(|tab_project| tab_project == project),
            _ => tab.folder.as_deref().is_none_or(|folder| {
                folder.starts_with(&session.cwd) || session.cwd.starts_with(folder)
            }),
        })
}

/// Type tag for the toast a delete raises when an untracked tab may be
/// writing what it would take.
pub(crate) struct UntrackedTabRunning;

fn notify_untracked_tab_running(workspace: &Entity<workspace::Workspace>, cx: &mut App) {
    workspace.update(cx, |workspace, cx| {
        show_message(
            workspace,
            (
                NotificationId::unique::<UntrackedTabRunning>(),
                t(
                    "An agent tab Zode cannot match to a session is running here and may be \
                 writing what this delete would take, so nothing was deleted. Close that \
                 tab first, then delete.",
                )
                .into(),
            ),
            cx,
        )
    });
}

/// Type tag for the toast a checkout removal raises when it kept the
/// checkout's sessions because an agent there had not exited.
struct CheckoutSessionsKept;

/// Says that a checkout went but its sessions stayed, because an agent
/// running one of them outlived the wait: a session deleted under a CLI that
/// is still writing comes back.
pub fn notify_checkout_sessions_kept(workspace: &Entity<workspace::Workspace>, cx: &mut App) {
    workspace.update(cx, |workspace, cx| {
        show_message(
            workspace,
            (
                NotificationId::unique::<CheckoutSessionsKept>(),
                t(
                    "The checkout was removed, but an agent running in it has not exited yet, \
                 so its sessions were kept. Delete them from the history once it has.",
                )
                .into(),
            ),
            cx,
        )
    });
}

/// `detail` with the note about open tabs added when there is one.
fn with_running_note(detail: String, note: Option<String>) -> String {
    match note {
        Some(note) => format!("{detail}\n\n{note}"),
        None => detail,
    }
}

/// What a "delete all" leaves alone, and why.
fn staying_note(count: usize) -> String {
    tr_plural!(
        count,
        "{count} conversation stays: it also belongs to another folder, or Zode could not tell \
         whether it does.",
        "{count} conversations stay: they also belong to other folders, or Zode could not tell \
         whether they do."
    )
}

/// Moves a session's transcript to the trash, after asking.
///
/// Free rather than a method on the history panel, for the reason
/// [`resume_session`] is: the panel is no longer the only surface listing
/// sessions, and what a delete takes -- and what it warns about before taking
/// it -- belongs to the operation rather than to whichever list asked.
///
/// The confirmation names every path and the bytes involved: "delete session"
/// and "delete forty megabytes of a conversation nobody has read since" look
/// identical from a menu.
pub fn delete_session(
    workspace: &Entity<workspace::Workspace>,
    session: &SessionSummary,
    window: &mut Window,
    cx: &mut App,
) {
    let provider = agent_sessions::provider_for(session.agent);
    delete_session_with(workspace, session, provider, window, cx);
}

/// [`delete_session`] through `provider`, which answers for this machine's
/// store of the session's agent.
pub(crate) fn delete_session_with(
    workspace: &Entity<workspace::Workspace>,
    session: &SessionSummary,
    provider: Arc<dyn SessionProvider>,
    window: &mut Window,
    cx: &mut App,
) {
    if !provider.offers_delete() || delete_pending(&session.id, cx) {
        return;
    }
    // The paths a provider here names are this machine's, and `project.fs()`
    // of a remote project is this machine's too: a delete here would take a
    // local transcript that merely shares a path with the remote one. A remote
    // project's sessions are deleted by its host, and a collaboration guest's
    // by nobody.
    let deleting = match session_host(workspace, cx) {
        Some(AgentSessionHost::Local(_)) => {
            let deletion = provider.deletion(session);
            let project = workspace.read(cx).project().entity_id();
            if untracked_tab_in_the_way(project, session, &deletion, cx) {
                notify_untracked_tab_running(workspace, cx);
                return;
            }
            match deletion {
                Deletion::Nothing => {
                    offer_to_drop_the_row(crate::SessionStore::global(cx), session, window, cx);
                    return;
                }
                Deletion::Trash(paths) => delete_via_trash(workspace, session, paths, window, cx),
                Deletion::Command(command) => {
                    delete_via_command(workspace, provider, session, command, window, cx)
                }
                Deletion::Store => delete_via_store(workspace, provider, session, window, cx),
            }
        }
        Some(AgentSessionHost::Remote(remote)) => {
            let project = workspace.read(cx).project().clone();
            let store = crate::SessionStore::for_project(&project, cx);
            delete_on_remote_host(
                workspace,
                store,
                session,
                move |agent, id, cx| remote.delete(agent, &id, cx),
                window,
                cx,
            )
        }
        None => {
            notify_shared_delete_refused(workspace, cx);
            return;
        }
    };
    hold_while_deleting(vec![session.id.clone()], deleting, cx);
}

/// The `Store` half of [`delete_session`]: the provider removes the session
/// from the agent's own store, off the foreground. Not recoverable -- the
/// prompt says so. The row is forgotten only once the store let go of it; a
/// refusal keeps it and says why.
fn delete_via_store(
    workspace: &Entity<workspace::Workspace>,
    provider: Arc<dyn SessionProvider>,
    session: &SessionSummary,
    window: &mut Window,
    cx: &mut App,
) -> Task<()> {
    let agent = session.agent;
    let agent_label = agent.label();
    let detail = with_running_note(
        tr!(
            "{title}\n\n{agent} keeps this session in its own store and has no command \
             that deletes it, so Zode removes it there: its entry in the list and its \
             own files, with the subagent conversations it ran. This cannot be undone.",
            title = session.title,
            agent = agent_label
        ),
        running_in_tabs_note(running_in_tabs([(session.agent, &session.id)], cx), 1),
    );
    let prompt = window.prompt(
        gpui::PromptLevel::Warning,
        t("Delete this session?"),
        Some(&detail),
        &[
            gpui::PromptButton::new(t("Delete")),
            gpui::PromptButton::cancel(t("Cancel")),
        ],
        cx,
    );

    let workspace_weak = workspace.downgrade();
    let store = crate::SessionStore::global(cx);
    let id = session.id.clone();
    cx.spawn(async move |cx| {
        if prompt.await.ok() != Some(0) {
            return;
        }
        let stopped = cx.update(|cx| close_session_tabs_and_wait([(agent, &id)], cx));
        if !stopped.await {
            notify_agent_still_running(&workspace_weak, cx);
            return;
        }
        let removed = cx
            .background_spawn({
                let id = id.clone();
                async move { provider.remove_from_store(&id) }
            })
            .await;
        match removed {
            Ok(()) => store.update(cx, |store, cx| store.forget(&id, cx)),
            Err(error) => {
                log::warn!("deleting {agent_label} session {id} failed: {error:#}");
                notify_delete_failed(&workspace_weak, agent_label, &id, &error_text(&error), cx);
            }
        }
    })
}

/// The `Trash` half of [`delete_session`]: moves every path to the OS trash and
/// forgets the row only once every one of them is really gone.
///
/// A path already missing is not a failure -- `fs::RemoveOptions::ignore_if_not_exists`
/// says so, and the `!path.exists()` check below skips the call rather than
/// routing a no-op through it. What must not happen is forgetting the row when a
/// real path survived the attempt (H7): a permission error, a full disk, or a
/// mount with no trash service must leave the row describing a transcript that is
/// still there, matching the discipline `delete_all` already keeps in
/// `every_path_gone`.
fn delete_via_trash(
    workspace: &Entity<workspace::Workspace>,
    session: &SessionSummary,
    paths: Vec<PathBuf>,
    window: &mut Window,
    cx: &mut App,
) -> Task<()> {
    let fs = workspace.read(cx).project().read(cx).fs().clone();

    let detail = with_running_note(
        tr!(
            "{title}\n\n{paths} will move to the trash ({size}).",
            title = session.title,
            paths = paths
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join("\n"),
            size = format_bytes(session.log_bytes)
        ),
        running_in_tabs_note(running_in_tabs([(session.agent, &session.id)], cx), 1),
    );
    let prompt = window.prompt(
        gpui::PromptLevel::Warning,
        t("Delete this session?"),
        Some(&detail),
        &[
            gpui::PromptButton::new(t("Move to Trash")),
            gpui::PromptButton::cancel(t("Cancel")),
        ],
        cx,
    );

    let store = crate::SessionStore::global(cx);
    let workspace_weak = workspace.downgrade();
    let id = session.id.clone();
    let agent = session.agent;
    cx.spawn(async move |cx| {
        if prompt.await.ok() != Some(0) {
            return;
        }
        let stopped = cx.update(|cx| close_session_tabs_and_wait([(agent, &id)], cx));
        if !stopped.await {
            notify_agent_still_running(&workspace_weak, cx);
            return;
        }
        let mut failures = Vec::new();
        for path in paths {
            if !path.exists() {
                continue;
            }
            let trashed = fs
                .trash(
                    &path,
                    fs::RemoveOptions {
                        recursive: true,
                        ignore_if_not_exists: true,
                    },
                )
                .await;
            if let Err(error) = trashed {
                log::warn!("trashing {} failed: {error:#}", path.display());
                failures.push(format!("{}: {}", path.display(), error_text(&error)));
            }
        }
        // Drop the entry rather than re-sweeping: the delete already knows
        // exactly what it removed, and a sweep would open every other
        // transcript on disk to learn one fact it was told. But only once
        // every path really went (H7) -- a row must not outlive the one thing
        // that was tracking it. A row that stays says why: left alone, it
        // reads as a Delete button that does nothing.
        if failures.is_empty() {
            store.update(cx, |store, cx| store.forget(&id, cx));
        } else {
            let message = tr!(
                "could not move to the trash: {errors}",
                errors = failures.join("; ")
            );
            notify_delete_failed(&workspace_weak, agent.label(), &id, &message, cx);
        }
    })
}

/// The `Command` half of [`delete_session`]. Not recoverable -- the prompt says
/// so -- and the binary is resolved through `AgentServerStore` rather than
/// trusting `command.program`, which `agent_task` already treats as advisory
/// only.
fn delete_via_command(
    workspace: &Entity<workspace::Workspace>,
    provider: Arc<dyn SessionProvider>,
    session: &SessionSummary,
    command: AgentCommand,
    window: &mut Window,
    cx: &mut App,
) -> Task<()> {
    let agent = session.agent;
    let agent_label = agent.label();
    let detail = with_running_note(
        tr!(
            "{title}\n\n{agent}'s own store holds this session, not a file this editor \
             can move to the trash. Deleting it asks {agent} to remove it there. \
             This cannot be undone.",
            title = session.title,
            agent = agent_label
        ),
        running_in_tabs_note(running_in_tabs([(session.agent, &session.id)], cx), 1),
    );
    let prompt = window.prompt(
        gpui::PromptLevel::Warning,
        t("Delete this session?"),
        Some(&detail),
        &[
            gpui::PromptButton::new(t("Delete")),
            gpui::PromptButton::cancel(t("Cancel")),
        ],
        cx,
    );

    let agent_store = workspace
        .read(cx)
        .project()
        .read(cx)
        .agent_server_store()
        .clone();
    let workspace_weak = workspace.downgrade();
    let store = crate::SessionStore::global(cx);
    let id = session.id.clone();
    let title = session.title.clone();

    window.spawn(cx, async move |cx| {
        if prompt.await.ok() != Some(0) {
            return;
        }
        let Ok(stopped) = cx.update(|_, cx| close_session_tabs_and_wait([(agent, &id)], cx)) else {
            return;
        };
        if !stopped.await {
            notify_agent_still_running(&workspace_weak, cx);
            return;
        }
        let executor = cx.background_executor().clone();
        let outcome =
            delete_through_cli(&provider, &agent_store, &executor, agent, &id, &command, cx).await;
        match outcome {
            CommandDeleteOutcome::Gone => {
                store.update(cx, |store, cx| store.forget(&id, cx));
            }
            CommandDeleteOutcome::BinaryMissing(missing) => {
                let binary = missing.binary;
                let detail = tr!(
                    "{title}\n\n`{binary}` was not found on this machine, so \
                         {agent} cannot be asked to remove this session from its \
                         own store. Zode cannot delete it without {binary}.\n\nRemoving \
                         it here only takes it off this list. It does not touch \
                         {agent}'s own store, so the row comes back if \
                         {agent} still lists the session.",
                    title,
                    binary,
                    agent = agent_label
                );
                let title_text = tr!("{binary} is not installed", binary);
                let follow_up = cx.prompt(
                    gpui::PromptLevel::Warning,
                    &title_text,
                    Some(&detail),
                    &[
                        gpui::PromptButton::new(t("Remove From List")),
                        gpui::PromptButton::cancel(t("Cancel")),
                    ],
                );
                if follow_up.await.ok() != Some(0) {
                    return;
                }
                store.update(cx, |store, cx| store.forget(&id, cx));
            }
            CommandDeleteOutcome::Failed(message) => {
                notify_delete_failed(&workspace_weak, agent_label, &id, message.shown(), cx);
            }
        }
    })
}

/// [`run_command_delete`], under the account that holds the session when it is
/// not the CLI's own.
async fn delete_through_cli<C: gpui::AppContext>(
    provider: &Arc<dyn SessionProvider>,
    agent_store: &Entity<project::AgentServerStore>,
    executor: &gpui::BackgroundExecutor,
    agent: AgentKind,
    id: &Arc<str>,
    command: &AgentCommand,
    cx: &mut C,
) -> CommandDeleteOutcome {
    let agent_id = project::AgentId::new(agent.builtin_agent_id());
    let account = executor
        .spawn({
            let (provider, agent_id, id) = (provider.clone(), agent_id.clone(), id.clone());
            async move {
                // One that is already in no store is what a delete is for.
                if provider.find(&id)?.is_none() {
                    return Ok(None);
                }
                crate::account_launch::account_of_session(&agent_id, &id)
            }
        })
        .await;
    let account = match account {
        Ok(Some(account)) => account,
        Ok(None) => {
            return run_command_delete(provider, agent_store, executor, agent, id, command, cx)
                .await;
        }
        Err(error) => return CommandDeleteOutcome::Failed(i18n::Message::of(&error)),
    };
    let resolved = agent_store.update(cx, |store, cx| store.resolve_agent_binary(&agent_id, cx));
    let binary = match resolved.await {
        Ok(project::AgentBinary::Found(binary)) => binary,
        Ok(project::AgentBinary::Missing(missing)) => {
            return CommandDeleteOutcome::BinaryMissing(missing);
        }
        Err(error) => return CommandDeleteOutcome::Failed(i18n::Message::of(&error)),
    };
    let cwd = command.cwd.clone();
    let cwd = executor
        .spawn(async move { directory_exists(&cwd).then_some(cwd) })
        .await;
    let mut process = delete_process(&binary, command, account, cwd.as_deref());
    race_command_delete(provider, executor, id, process.output(), cx).await
}

fn delete_process(
    binary: &Path,
    command: &AgentCommand,
    account: crate::account_launch::AccountLaunch,
    cwd: Option<&Path>,
) -> util::command::Command {
    let mut process = util::command::Command::new(binary);
    process.args(command.args.iter()).envs(account.env);
    if let Some(cwd) = cwd {
        process.current_dir(cwd);
    }
    process
}

/// Where `workspace`'s project keeps its sessions; `None` for a collaboration
/// guest. See [`project::Project::agent_session_host`].
fn session_host(workspace: &Entity<workspace::Workspace>, cx: &App) -> Option<AgentSessionHost> {
    workspace.read(cx).project().read(cx).agent_session_host(cx)
}

/// Whether a delete is on offer for `session`'s agent at all. A store that
/// cannot honour one disables the control rather than offering it.
pub(crate) fn session_offers_delete(session: &SessionSummary) -> bool {
    agent_sessions::provider_for(session.agent).offers_delete()
}

/// What a delete on a remote host will do, as far as the confirmation can say
/// before asking it: opencode's and Antigravity's sessions are removed from
/// their own stores, so their delete cannot be undone; every other store's
/// files go to the host's trash.
///
/// Decided by agent rather than by the provider's own `deletion`, which would
/// read this machine's disk for a session that is not on it.
fn deletes_for_good(agent: AgentKind) -> bool {
    matches!(agent, AgentKind::OpenCode | AgentKind::Antigravity)
}

/// The body of a remote delete's confirmation, and its confirm button.
///
/// Worded per agent from the row's own paths, to name everything the host's
/// provider takes rather than only the transcript: Claude's subagent folder
/// beside it, and Copilot's whole session folder.
pub(crate) fn remote_delete_prompt(session: &SessionSummary) -> (String, &'static str) {
    let agent_label = session.agent.label();
    if deletes_for_good(session.agent) {
        let body = if matches!(session.agent, AgentKind::OpenCode) {
            tr!(
                "{agent}'s own store on the remote host holds this session. Deleting it asks \
                 {agent} there to remove it. This cannot be undone.",
                agent = agent_label
            )
        } else {
            tr!(
                "{agent}'s own store on the remote host holds this session. Deleting it removes \
                 it there. This cannot be undone.",
                agent = agent_label
            )
        };
        return (body, t("Delete"));
    }
    let log = session
        .log_path
        .as_ref()
        .map(|path| path.display().to_string());
    let size = format_bytes(session.log_bytes);
    let body = match (session.agent, log) {
        (AgentKind::Claude, Some(log)) => tr!(
            "{log} and its subagent folder will move to the trash on the remote host ({size}).",
            log,
            size
        ),
        (AgentKind::Copilot, log) => match session
            .log_path
            .as_deref()
            .and_then(Path::parent)
            .filter(|_| log.is_some())
        {
            Some(folder) => tr!(
                "The session folder {folder} will move to the trash on the remote host ({size}).",
                folder = folder.display(),
                size
            ),
            None => tr!(
                "The session folder will move to the trash on the remote host ({size}).",
                size
            ),
        },
        (_, Some(log)) => tr!(
            "{log} will move to the trash on the remote host ({size}).",
            log,
            size
        ),
        (_, None) => tr!(
            "Its files will move to the trash on the remote host ({size}).",
            size
        ),
    };
    (body, t("Move to Trash"))
}

/// The remote half of [`delete_session`]: asks, then has the host delete the
/// session by its id. The host finds the session in its own store and decides
/// what to take, so nothing here names a path to it.
///
/// `delete` is the request to the host, taken as a function so the outcomes
/// can be driven without a connection.
pub(crate) fn delete_on_remote_host(
    workspace: &Entity<workspace::Workspace>,
    store: Entity<crate::SessionStore>,
    session: &SessionSummary,
    delete: impl FnOnce(AgentKind, Arc<str>, &mut App) -> Task<anyhow::Result<WireDeleteOutcome>>
    + 'static,
    window: &mut Window,
    cx: &mut App,
) -> Task<()> {
    let agent_label = session.agent.label();
    let (body, confirm) = remote_delete_prompt(session);
    let detail = with_running_note(
        format!("{}\n\n{body}", session.title),
        running_in_tabs_note(running_in_tabs([(session.agent, &session.id)], cx), 1),
    );
    let prompt = window.prompt(
        gpui::PromptLevel::Warning,
        t("Delete this session?"),
        Some(&detail),
        &[
            gpui::PromptButton::new(confirm),
            gpui::PromptButton::cancel(t("Cancel")),
        ],
        cx,
    );

    let workspace_weak = workspace.downgrade();
    let agent = session.agent;
    let id = session.id.clone();
    let title = session.title.clone();
    window.spawn(cx, async move |cx| {
        if prompt.await.ok() != Some(0) {
            return;
        }
        let Ok(stopped) = cx.update(|_, cx| close_session_tabs_and_wait([(agent, &id)], cx)) else {
            return;
        };
        if !stopped.await {
            notify_agent_still_running(&workspace_weak, cx);
            return;
        }
        let outcome = match cx.update(|_, cx| delete(agent, id.clone(), cx)) {
            Ok(deleting) => deleting.await,
            Err(error) => Err(error),
        };
        match outcome {
            Ok(WireDeleteOutcome::Gone) => {
                store.update(cx, |store, cx| store.forget(&id, cx));
            }
            Ok(WireDeleteOutcome::NothingToDelete) => {
                let detail = nothing_left_detail(&title, agent_label, true);
                let follow_up = cx.prompt(
                    gpui::PromptLevel::Info,
                    translate(NOTHING_LEFT_TITLE),
                    Some(&detail),
                    &[
                        gpui::PromptButton::new(t("Remove From List")),
                        gpui::PromptButton::cancel(t("Cancel")),
                    ],
                );
                if follow_up.await.ok() == Some(0) {
                    store.update(cx, |store, cx| store.forget(&id, cx));
                }
            }
            Ok(WireDeleteOutcome::BinaryMissing { binary }) => {
                let message = tr!(
                    "`{binary}` is not installed on the remote host, so {agent} \
                         cannot be asked to remove it",
                    binary,
                    agent = agent_label
                );
                notify_delete_failed(&workspace_weak, agent_label, &id, &message, cx);
            }
            Ok(WireDeleteOutcome::Failed { message }) => {
                notify_delete_failed(&workspace_weak, agent_label, &id, &message, cx);
            }
            Err(error) => {
                notify_delete_failed(&workspace_weak, agent_label, &id, &error_text(&error), cx);
            }
        }
    })
}

/// Type tag for the failed-delete toast. Paired with the session id it gives
/// one notification per session, so deleting the same session twice refreshes
/// one toast rather than stacking a second copy -- the idiom
/// `missing_binary::notify` already uses.
pub(crate) struct DeleteFailed;

/// Type tag for the toast a delete raises when an agent it waited on is still
/// running.
pub(crate) struct AgentStillRunning;

fn notify_delete_failed(
    workspace: &gpui::WeakEntity<workspace::Workspace>,
    agent_label: &'static str,
    id: &Arc<str>,
    message: &str,
    cx: &mut impl gpui::AppContext,
) {
    let text = tr!(
        "Deleting the {agent} session failed: {message}",
        agent = agent_label,
        message
    );
    workspace
        .update(cx, |workspace, cx| {
            workspace.show_notification(
                NotificationId::composite::<DeleteFailed>(id.clone()),
                cx,
                |cx| {
                    cx.new(|cx| {
                        workspace::notifications::simple_message_notification::MessageNotification::new(
                            text.clone(),
                            cx,
                        )
                    })
                },
            );
        })
        .log_err();
}

/// One session's worth of a bulk delete: the id to forget, and what has to
/// happen to it before it may be forgotten.
///
/// Produced by [`plan_delete_all`] and consumed by [`execute_session_deletion`].
/// A caller assembling its own bulk delete builds these from a session and the
/// `Deletion` its provider reports, and hands the `Vec` straight to
/// `execute_session_deletion` -- there is nothing else to do with one.
pub struct DeleteTarget {
    /// The session id to forget from the shared index once every path or
    /// command below is confirmed gone.
    pub id: Arc<str>,
    /// The agent that owns this session, needed to resolve the right CLI for
    /// a `Deletion::Command` target.
    pub agent: AgentKind,
    /// What this target actually takes.
    pub deletion: TargetDeletion,
}

impl DeleteTarget {
    /// Whether the host the session is on decides what goes: the target names
    /// the session and carries nothing a sweep here could act on.
    pub fn is_on_host(&self) -> bool {
        matches!(self.deletion, TargetDeletion::OnHost(_))
    }
}

/// What one target of a bulk delete takes.
pub enum TargetDeletion {
    /// What this machine's provider says the session owns: nothing, a set of
    /// paths to trash, or a command to run against the agent's own store. The
    /// local sweep acts on exactly this.
    Here(Deletion),
    /// A session on the project's remote host, as the confirmation counts it.
    /// The host decides what goes, so this carries nothing a sweep here could
    /// act on -- no path, no command.
    OnHost(HostDeletion),
}

impl From<Deletion> for TargetDeletion {
    fn from(deletion: Deletion) -> Self {
        Self::Here(deletion)
    }
}

/// What a remote host's delete of a session is expected to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostDeletion {
    /// Files the host moves to its trash.
    Trash,
    /// A record only the agent's CLI on the host may remove, for good.
    Command,
}

/// Everything a "delete all" will take, decided before anything is asked or
/// touched.
///
/// Built as plain data so the counts and the size in the confirmation are the
/// same numbers the sweep then acts on -- a prompt that says "12 sessions" and
/// a sweep that takes 14 is the kind of disagreement nobody notices until it
/// has already happened. A caller builds one with [`plan_delete_all`], reads
/// [`Self::trashed`]/[`Self::commanded`]/[`Self::total_bytes`] to word its own
/// confirmation (see [`delete_all_detail`]), then passes `targets` to
/// [`execute_session_deletion`] once the user agrees.
pub struct DeleteAll {
    pub targets: Vec<DeleteTarget>,
    /// Only ever grown by `Trash` targets: a `Command` session has no file this
    /// editor can stat, so it always carries `log_bytes: 0` and would otherwise
    /// inflate this total with a number nobody measured.
    pub total_bytes: u64,
}

impl DeleteAll {
    /// How many sessions the plan will take in total, trash and command
    /// targets combined.
    pub fn count(&self) -> usize {
        self.targets.len()
    }

    /// Whether the plan takes nothing at all -- every in-scope session
    /// answered `Deletion::Nothing`. A caller checks this before prompting:
    /// there is nothing to confirm.
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    /// How many targets move to the OS trash and can be recovered from there.
    pub fn trashed(&self) -> usize {
        self.targets
            .iter()
            .filter(|target| {
                matches!(
                    target.deletion,
                    TargetDeletion::Here(Deletion::Trash(_))
                        | TargetDeletion::OnHost(HostDeletion::Trash)
                )
            })
            .count()
    }

    /// How many targets are removed from their agent's own store, by its CLI
    /// or by its provider, and cannot be recovered. The bulk prompt has to say
    /// so whenever this is not zero.
    pub fn commanded(&self) -> usize {
        self.targets
            .iter()
            .filter(|target| {
                matches!(
                    target.deletion,
                    TargetDeletion::Here(Deletion::Command(_) | Deletion::Store)
                        | TargetDeletion::OnHost(HostDeletion::Command)
                )
            })
            .count()
    }
}

/// The sessions a bulk delete may take: every one that ran inside `roots`.
///
/// **It takes no query, and that is the point.** The panel's list is narrowed
/// twice -- by project, then by whatever is typed in the search box -- and only
/// the first narrowing belongs to a delete. A button that took "everything you
/// can currently see" would quietly mean something different depending on a
/// half-typed filter. Adding a `query` parameter here is how that regression
/// would arrive, so there is nowhere to put one. A caller outside the panel
/// passes whatever roots define its own scope -- a single checkout's path, for
/// instance -- and feeds the result straight to [`plan_delete_all`].
pub fn sessions_in_project<'a>(
    sessions: &'a [SessionSummary],
    roots: &'a [PathBuf],
) -> impl Iterator<Item = &'a SessionSummary> {
    sessions
        .iter()
        .filter(move |session| session.is_within(roots))
}

/// Turns the in-scope sessions and their deletions into the plan to act on.
///
/// A session whose provider answers `Nothing` is dropped rather than carried:
/// it has nothing on disk or in a store to take, so counting it would inflate
/// the number in the prompt and forgetting it would drop a row describing
/// something that is still there. A caller resolves each session's `Deletion`
/// through its own provider lookup (`agent_sessions::provider_for` for a
/// caller with no reason to cache providers), pairs it with the session, and
/// hands the pairs here.
pub fn plan_delete_all<'a>(
    scoped: impl IntoIterator<Item = (&'a SessionSummary, Deletion)>,
) -> DeleteAll {
    let mut targets = Vec::new();
    let mut total_bytes = 0;
    for (session, deletion) in scoped {
        if matches!(deletion, Deletion::Nothing) {
            continue;
        }
        // A `Command` session always carries `log_bytes: 0` -- there is no
        // file here for this editor to have measured -- so only a `Trash`
        // session ever moves this total. Added unconditionally because that
        // invariant is what makes doing so safe.
        total_bytes += session.log_bytes;
        targets.push(DeleteTarget {
            id: session.id.clone(),
            agent: session.agent,
            deletion: deletion.into(),
        });
    }
    DeleteAll {
        targets,
        total_bytes,
    }
}

impl DeleteAll {
    /// [`plan_delete_all`] for sessions on a remote host, counted without
    /// reading anything: this machine has none of their files. Its targets
    /// name a session and nothing else, so what [`execute_session_deletion`]
    /// takes for them is whatever the host decides, by agent and id.
    pub fn on_host<'a>(sessions: impl IntoIterator<Item = &'a SessionSummary>) -> Self {
        let mut targets = Vec::new();
        let mut total_bytes = 0;
        for session in sessions {
            let Some(deletion) = remote_deletion_preview(session) else {
                continue;
            };
            total_bytes += session.log_bytes;
            targets.push(DeleteTarget {
                id: session.id.clone(),
                agent: session.agent,
                deletion: TargetDeletion::OnHost(deletion),
            });
        }
        Self {
            targets,
            total_bytes,
        }
    }
}

/// The session-history panel's own scope sentence, passed to
/// [`delete_all_detail`] as its `scope` argument. States plainly that the
/// search box narrows what is *shown*, not what a bulk delete *takes* --
/// wrong outside the panel, where there is no search box to disclaim, so a
/// caller with a different scope (a single checkout's sessions, say) passes
/// its own sentence instead of this one.
pub const PROJECT_SCOPE: &str =
    mark("Every session for this project goes, not just the ones the search shows.");

/// The body of the confirmation.
///
/// Branches on which kinds of session are in the plan: a `Command`
/// session is not recoverable, so a prompt that only ever said "move to the
/// trash ... can be recovered from there" would tell the user the opposite of
/// the truth the moment the plan held even one of them. The two counts are
/// never merged into one -- their consequences differ, and merging them is
/// exactly how a bulk sweep would say "recoverable" about a batch that is not.
///
/// `scope` is a sentence describing what the plan reaches -- the panel passes
/// [`PROJECT_SCOPE`], a caller with a narrower or differently-worded scope
/// passes its own. With `scope == PROJECT_SCOPE`, every branch below produces
/// exactly the string this function always has.
pub fn delete_all_detail(
    trashed: usize,
    commanded: usize,
    total_bytes: u64,
    scope: &str,
) -> String {
    let bytes = format_bytes(total_bytes);
    let to_trash = || {
        tr_plural!(
            trashed,
            "{count} session will move to the trash ({bytes}).",
            "{count} sessions will move to the trash ({bytes}).",
            bytes
        )
    };
    let for_good = || {
        tr_plural!(
            commanded,
            "{count} session will be deleted from their agents' own stores. This cannot be undone.",
            "{count} sessions will be deleted from their agents' own stores. This cannot be undone."
        )
    };
    match (trashed > 0, commanded > 0) {
        (true, false) => {
            let recoverable = t("They move to the OS trash and can be recovered from there.");
            format!("{}\n\n{scope} {recoverable}", to_trash())
        }
        (false, true) => format!("{}\n\n{scope}", for_good()),
        (true, true) => {
            let recoverable = tr_plural!(
                trashed,
                "{count} session will move to the trash ({bytes}) and can be recovered from there.",
                "{count} sessions will move to the trash ({bytes}) and can be recovered from there.",
                bytes
            );
            format!("{recoverable}\n\n{}\n\n{scope}", for_good())
        }
        // `plan.is_empty()` is checked before this is ever called, so this arm
        // is unreachable in practice. Kept as a real sentence rather than a
        // panic or an `unreachable!()`: a caller that skips the empty check
        // some day gets a truthful string, not a crash.
        (false, false) => t("Nothing is left to delete.").to_string(),
    }
}

/// What to do when a session owns nothing a delete could take.
///
/// Returning quietly is what this used to do, and from the outside it is
/// indistinguishable from a broken button: the user presses Delete and the row
/// sits there. Every route into it is a real state -- a transcript deleted
/// outside the editor, a store that keeps its own record of a session whose
/// files are gone -- so it is worth saying which one they are in.
///
/// The row can still go, and that is all that is on offer here: the agents'
/// stores belong to the agents, and this editor does not write to them. Said
/// plainly, because a row that reappears on the next sweep with no explanation
/// is the second half of the same confusion.
fn offer_to_drop_the_row(
    store: Entity<crate::SessionStore>,
    session: &SessionSummary,
    window: &mut Window,
    cx: &mut App,
) {
    let detail = nothing_left_detail(&session.title, session.agent.label(), false);
    let prompt = window.prompt(
        gpui::PromptLevel::Info,
        translate(NOTHING_LEFT_TITLE),
        Some(&detail),
        &[
            gpui::PromptButton::new(t("Remove From List")),
            gpui::PromptButton::cancel(t("Cancel")),
        ],
        cx,
    );

    let id = session.id.clone();
    cx.spawn(async move |cx| {
        if prompt.await.ok() != Some(0) {
            return;
        }
        store.update(cx, |store, cx| store.forget(&id, cx));
    })
    .detach();
}

const NOTHING_LEFT_TITLE: &str = mark("Nothing left to delete");

/// The body of [`offer_to_drop_the_row`]'s prompt, for what is left on this
/// machine's disk or on the remote host.
fn nothing_left_detail(title: &str, agent: &str, on_remote_host: bool) -> String {
    if on_remote_host {
        tr!(
            "{title}\n\nNothing this session owns is still on the remote host, so there is nothing \
             to move to the trash.\n\nRemoving it here only takes it off this list. It does not \
             touch {agent}'s own store, so the row comes back if {agent} still lists the session.",
            title,
            agent
        )
    } else {
        tr!(
            "{title}\n\nNothing this session owns is still on disk, so there is nothing to move to \
             the trash.\n\nRemoving it here only takes it off this list. It does not touch \
             {agent}'s own store, so the row comes back if {agent} still lists the session.",
            title,
            agent
        )
    }
}

/// Runs a plan already agreed to: takes every `target`, then forgets the ones
/// it actually finished.
///
/// Free rather than a method on the panel, for the reason [`delete_session`]
/// is: a second surface with its own targets -- a worktree checkout, for
/// instance -- runs the identical sweep rather than reimplementing it.
///
/// Where the sweep runs follows the project. A local project's runs here,
/// through the project's `fs` and agent-server store: `Command` runs one at a
/// time (they are writers against one sqlite database in WAL mode), one
/// failure never strands the rest of the batch, and a session is forgotten
/// only once everything it owns is confirmed gone, matching the rule
/// [`delete_via_trash`] keeps for a single delete. A remote project's runs on
/// its host, one session at a time by agent and id (see
/// [`sweep_on_remote_host`]). A collaboration guest's is refused with a
/// notification. Either sweep forgets through the store rather than any
/// panel, so a window closed mid-sweep still leaves the index agreeing with
/// the stores.
///
/// The returned [`Task`] must be awaited or detached like any other -- dropped
/// early, it cancels the rest of the sweep the same way any other `Task` would.
pub fn execute_session_deletion(
    workspace: &Entity<workspace::Workspace>,
    targets: Vec<DeleteTarget>,
    cx: &mut App,
) -> Task<()> {
    let project = workspace.read(cx).project().clone();
    if project.read(cx).is_local() {
        let fs = project.read(cx).fs().clone();
        let agent_store = project.read(cx).agent_server_store().clone();
        return sweep_session_deletion(fs, agent_store, targets, agent_sessions::provider_for, cx);
    }
    let Some(remote) = project.read(cx).remote_session_host(cx) else {
        notify_shared_delete_refused(workspace, cx);
        return Task::ready(());
    };
    let store = crate::SessionStore::for_project(&project, cx);
    let sweep = sweep_on_remote_host(
        store,
        targets,
        move |agent, id, cx| remote.delete(agent, &id, cx),
        cx,
    );
    let workspace = workspace.downgrade();
    cx.spawn(async move |cx| {
        let Some(message) = sweep.await.stopped_message() else {
            return;
        };
        workspace
            .update(cx, |workspace, cx| {
                show_message(
                    workspace,
                    (
                        NotificationId::unique::<RemoteSweepStopped>(),
                        message.into(),
                    ),
                    cx,
                )
            })
            .log_err();
    })
}

/// What refusing a delete in a collaboration guest's project tells the
/// reader: its sessions are on the collaborator's machine.
pub(crate) const SHARED_DELETE_REFUSAL: &str =
    mark("Deleting sessions of a shared project is not supported");

fn notify_shared_delete_refused(workspace: &Entity<workspace::Workspace>, cx: &mut App) {
    workspace.update(cx, |workspace, cx| {
        show_message(workspace, named_message(SHARED_DELETE_REFUSAL), cx)
    });
}

struct RemoteSweepStopped;

/// How a sweep on a remote host went.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RemoteSweepReport {
    /// Targets there was something to ask the host about.
    pub(crate) planned: usize,
    /// Targets the host said are gone, and so were forgotten.
    pub(crate) deleted: usize,
    /// Why the sweep ended before asking about every target: the host could
    /// not be reached at all.
    pub(crate) stopped: Option<String>,
}

impl RemoteSweepReport {
    /// The one message a sweep the host stopped answering ends on.
    pub(crate) fn stopped_message(&self) -> Option<String> {
        let error = self.stopped.as_ref()?;
        Some(tr!(
            "Deleted {deleted} of {planned} sessions; the remote host stopped answering: {error}",
            deleted = self.deleted,
            planned = self.planned,
            error
        ))
    }
}

/// The sweep behind [`execute_session_deletion`] for a remote project: each
/// target is deleted by the host, one at a time, by agent and id alone.
///
/// A session is forgotten only once the host says it is gone. An answer that
/// the host could not delete one session moves on to the next, as the local
/// sweep does; no answer at all ends the batch, since every request after it
/// would wait out the same deadline on the same dead link.
pub(crate) fn sweep_on_remote_host(
    store: Entity<crate::SessionStore>,
    targets: Vec<DeleteTarget>,
    delete: impl Fn(AgentKind, Arc<str>, &mut App) -> Task<anyhow::Result<WireDeleteOutcome>> + 'static,
    cx: &mut App,
) -> Task<RemoteSweepReport> {
    cx.spawn(async move |cx| {
        let targets: Vec<DeleteTarget> = targets
            .into_iter()
            .filter(|target| !matches!(target.deletion, TargetDeletion::Here(Deletion::Nothing)))
            .collect();
        let mut report = RemoteSweepReport {
            planned: targets.len(),
            deleted: 0,
            stopped: None,
        };
        let mut forget: HashSet<Arc<str>> = HashSet::default();
        for target in targets {
            let outcome = cx
                .update(|cx| delete(target.agent, target.id.clone(), cx))
                .await;
            match outcome {
                Ok(WireDeleteOutcome::Gone) => {
                    forget.insert(target.id);
                }
                Ok(WireDeleteOutcome::NothingToDelete) => {
                    log::info!(
                        "bulk delete: session {} has nothing left on the remote host, kept",
                        target.id
                    );
                }
                Ok(WireDeleteOutcome::BinaryMissing { binary }) => {
                    log::warn!(
                        "bulk delete: {binary} missing on the remote host, session {} kept",
                        target.id
                    );
                }
                Ok(WireDeleteOutcome::Failed { message }) => {
                    log::warn!("bulk delete: session {} failed: {message}", target.id);
                }
                Err(error) => {
                    log::warn!(
                        "bulk delete: the remote host did not answer for session {}: {error:#}",
                        target.id
                    );
                    report.stopped = Some(error_text(&error));
                    break;
                }
            }
        }
        report.deleted = forget.len();
        store.update(cx, |store, cx| store.forget_many(&forget, cx));
        report
    })
}

/// What a remote session's delete is expected to take, for the bulk
/// confirmation to count, or `None` when there is nothing to ask the host.
/// Built without reading anything -- this machine has none of the session's
/// files.
///
/// Copilot's session folder is all its delete takes and is there whether or
/// not a transcript is; the host finds it. Claude's and Codex's stores own
/// nothing without their transcript.
fn remote_deletion_preview(session: &SessionSummary) -> Option<HostDeletion> {
    if deletes_for_good(session.agent) {
        return Some(HostDeletion::Command);
    }
    match (session.agent, &session.log_path) {
        (_, Some(_)) | (AgentKind::Copilot, None) => Some(HostDeletion::Trash),
        (_, None) => None,
    }
}

/// The local sweep behind [`execute_session_deletion`], given what it acts
/// through.
pub(crate) fn sweep_session_deletion(
    fs: Arc<dyn fs::Fs>,
    agent_store: Entity<project::AgentServerStore>,
    targets: Vec<DeleteTarget>,
    provider_for: impl Fn(AgentKind) -> Arc<dyn SessionProvider> + 'static,
    cx: &mut App,
) -> Task<()> {
    let store = crate::SessionStore::global(cx);

    cx.spawn(async move |cx| {
        let executor = cx.background_executor().clone();
        let mut forget: HashSet<Arc<str>> = HashSet::default();
        for target in targets {
            // The unit of success is the session, not what it took to get
            // there: a session is forgotten only once everything it owns
            // is really gone, so a half-deleted session stays listed and
            // keeps describing the truth. The sweep never aborts early
            // either -- one failure must not strand the rest of the batch
            // behind it. Commands run sequentially and one at a time.
            match target.deletion {
                TargetDeletion::Here(Deletion::Nothing) => {}
                TargetDeletion::OnHost(_) => {
                    log::error!(
                        "bulk delete: session {} is on a remote host, nothing taken here",
                        target.id
                    );
                }
                TargetDeletion::Here(Deletion::Trash(paths)) => {
                    let mut every_path_gone = true;
                    for path in &paths {
                        let trashed = fs
                            .trash(
                                path,
                                fs::RemoveOptions {
                                    recursive: true,
                                    ignore_if_not_exists: true,
                                },
                            )
                            .await
                            .log_err();
                        if trashed.is_none() {
                            every_path_gone = false;
                        }
                    }
                    if every_path_gone {
                        forget.insert(target.id);
                    }
                }
                TargetDeletion::Here(Deletion::Store) => {
                    let provider = provider_for(target.agent);
                    let removed = executor
                        .spawn({
                            let id = target.id.clone();
                            async move { provider.remove_from_store(&id) }
                        })
                        .await;
                    match removed {
                        Ok(()) => {
                            forget.insert(target.id);
                        }
                        Err(error) => {
                            log::warn!("bulk delete: session {} failed: {error:#}", target.id);
                        }
                    }
                }
                TargetDeletion::Here(Deletion::Command(command)) => {
                    let provider = provider_for(target.agent);
                    let outcome = delete_through_cli(
                        &provider,
                        &agent_store,
                        &executor,
                        target.agent,
                        &target.id,
                        &command,
                        cx,
                    )
                    .await;
                    match outcome {
                        CommandDeleteOutcome::Gone => {
                            forget.insert(target.id);
                        }
                        // A per-session toast for a sweep of two hundred is a
                        // toast storm; the rows that stay behind are the
                        // visible report, matching how a failed `fs.trash`
                        // above is handled.
                        CommandDeleteOutcome::BinaryMissing(missing) => {
                            log::warn!(
                                "bulk delete: {} missing, session {} kept",
                                missing.binary,
                                target.id
                            );
                        }
                        CommandDeleteOutcome::Failed(message) => {
                            log::warn!("bulk delete: session {} failed: {message}", target.id);
                        }
                    }
                }
            }
        }

        // Through the store handle, not the panel: a window closed mid-sweep
        // must still leave the shared index agreeing with the disk.
        store.update(cx, |store, cx| store.forget_many(&forget, cx));
    })
}

impl AgentHistoryPanel {
    /// Continue a session, or branch a new one off it.
    pub(crate) fn resume(
        &mut self,
        session: &SessionSummary,
        fork: Fork,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace().upgrade() else {
            return;
        };
        let resumed = session.clone();
        self.where_it_ran(
            &workspace,
            session,
            window,
            cx,
            move |workspace, window, cx| {
                resume_session(workspace, &resumed, fork, window, cx);
            },
        );
    }

    /// Runs `then` where `session` belongs. With every project listed that may
    /// mean opening its folder first; a list of one project holds only sessions
    /// of the folders already open.
    fn where_it_ran(
        &self,
        workspace: &Entity<workspace::Workspace>,
        session: &SessionSummary,
        window: &mut Window,
        cx: &mut App,
        then: impl FnOnce(&Entity<workspace::Workspace>, &mut Window, &mut App) + 'static,
    ) {
        if self.lists_every_project(cx) {
            in_folder_of(workspace, session, window, cx, then);
        } else {
            then(workspace, window, cx);
        }
    }

    /// Carries `session` on in a new tab of `agent`, which reads the old
    /// transcript rather than resuming it.
    pub(crate) fn continue_in_agent(
        &mut self,
        session: &SessionSummary,
        agent: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace().upgrade() else {
            return;
        };
        let continued = session.clone();
        let agent = agent.to_string();
        self.where_it_ran(
            &workspace,
            session,
            window,
            cx,
            move |workspace, window, cx| {
                crate::session_handoff::continue_in_agent(
                    workspace, &continued, &agent, window, cx,
                );
            },
        );
    }

    /// Continue a session with its agent running without permission prompts,
    /// for this tab only.
    pub(crate) fn resume_without_prompts(
        &mut self,
        session: &SessionSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace().upgrade() else {
            return;
        };
        let resumed = session.clone();
        self.where_it_ran(
            &workspace,
            session,
            window,
            cx,
            move |workspace, window, cx| {
                resume_session_with_prompts(
                    workspace,
                    &resumed,
                    Fork::Continue,
                    PermissionPrompts::SkipOnce,
                    window,
                    cx,
                );
            },
        );
    }

    pub(crate) fn copy_resume_command(&self, session: &SessionSummary, cx: &mut App) {
        let Some(provider) = self.provider_for(session) else {
            return;
        };
        // The line a person would type, quoted for a shell, because pasting it
        // into one is exactly what it is for.
        if let Some(command) = provider.resume_command(session, Fork::Continue) {
            let line = crate::account_launch::separate::shell_line(session, &command);
            cx.write_to_clipboard(ClipboardItem::new_string(line));
        }
    }

    pub(crate) fn copy(&self, text: String, cx: &mut App) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    /// Open the transcript as an ordinary editor item.
    pub(crate) fn open_log(
        &mut self,
        session: &SessionSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = session.log_path.clone() else {
            return;
        };
        self.workspace()
            .update(cx, |workspace, cx| {
                workspace
                    .open_abs_path(path, workspace::OpenOptions::default(), window, cx)
                    .detach_and_log_err(cx);
            })
            .log_err();
    }

    pub(crate) fn reveal_log(&self, session: &SessionSummary, cx: &mut App) {
        if let Some(path) = session.log_path.clone() {
            self.reveal(&path, cx);
        }
    }

    pub(crate) fn open_working_directory(&self, session: &SessionSummary, cx: &mut App) {
        // Revealed rather than opened as a project: this panel is scoped to the
        // project already open, and swapping that out from under the user because
        // they clicked a menu entry would be a surprise.
        if self.cwd_alive(&session.cwd) {
            self.reveal(&session.cwd, cx);
        }
    }

    /// Shows `path` in the system file manager, through the project: a WSL
    /// project's paths are the distro's, and the project maps them to the
    /// `\\wsl$` share this machine can open. Callers only offer this where
    /// [`Self::can_reveal`] says the file manager can reach the path at all.
    fn reveal(&self, path: &std::path::Path, cx: &mut App) {
        if !self.can_reveal(cx) {
            return;
        }
        let Some(workspace) = self.workspace().upgrade() else {
            return;
        };
        let project = workspace.read(cx).project().clone();
        project.update(cx, |project, cx| project.reveal_path(path, cx));
    }

    /// Move a session's transcript to the OS trash, after asking.
    ///
    /// The prompt names the path and the size, because this is the one thing in
    /// the panel that takes something away. The trash rather than a delete: it is
    /// the user's own conversation, and it is recoverable from there.
    pub(crate) fn delete(
        &mut self,
        session: &SessionSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace().upgrade() else {
            return;
        };
        self.counts.remove(&session.id);
        delete_session(&workspace, session, window, cx);
    }

    /// Move every session of this project to the OS trash, after asking once.
    ///
    /// A method rather than a free function, unlike [`delete_session`]: nothing
    /// but the panel header offers this, and the sweep needs a handle back to
    /// the panel to clear its cached counts. It resolves providers through
    /// [`Self::provider_for`] rather than the free `provider_for` so N sessions
    /// cost one provider rather than N -- two of the three call
    /// `std::fs::canonicalize` on construction -- and so the tests that replace
    /// `self.providers` never read the developer's real history.
    pub(crate) fn delete_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A sweep of a few hundred transcripts is not instant, and a second
        // click during it would raise a second prompt over a list already being
        // emptied.
        if self.deleting {
            return;
        }
        let Some(workspace) = self.workspace().upgrade() else {
            return;
        };
        // Before the plan is built: see `delete_session`.
        let remote = match session_host(&workspace, cx) {
            Some(AgentSessionHost::Local(_)) => false,
            Some(AgentSessionHost::Remote(_)) => true,
            None => {
                notify_shared_delete_refused(&workspace, cx);
                return;
            }
        };

        let roots = self.project_roots(cx);
        // A session another delete is already taking is left to that one.
        // One opened over several folders is not this project's alone. Whether
        // a remote one was is in its host's store, which nothing here reads, so
        // none of an agent that can do so is taken on a guess.
        let (staying, in_project): (Vec<_>, Vec<_>) =
            sessions_in_project(self.sessions(cx), &roots)
                .filter(|session| !delete_pending(&session.id, cx))
                .partition(|session| {
                    if remote {
                        matches!(session.agent, AgentKind::Antigravity)
                    } else {
                        self.provider_for(session)
                            .is_some_and(|provider| provider.spans_several_folders(session))
                    }
                });
        let staying = (!staying.is_empty()).then(|| staying_note(staying.len()));
        let plan = if remote {
            DeleteAll::on_host(in_project)
        } else {
            let scoped: Vec<(&SessionSummary, Deletion)> = in_project
                .into_iter()
                .map(|session| {
                    let deletion = self
                        .provider_for(session)
                        .map(|provider| provider.deletion(session))
                        .unwrap_or(Deletion::Nothing);
                    (session, deletion)
                })
                .collect();
            let project = workspace.read(cx).project().entity_id();
            if scoped
                .iter()
                .any(|(session, deletion)| untracked_tab_in_the_way(project, session, deletion, cx))
            {
                notify_untracked_tab_running(&workspace, cx);
                return;
            }
            plan_delete_all(scoped)
        };

        // The truthful half of the empty rule. The button is already disabled
        // when this project has no sessions, but "has sessions" and "has
        // something a delete can take" are different questions, and only this
        // one has been to the providers.
        //
        // Said rather than swallowed, for the reason `offer_to_drop_the_row`
        // gives: a button that does nothing and explains nothing reads as
        // broken. Nothing is offered here, though -- dropping a whole project's
        // rows for sessions whose files are already gone is a larger promise
        // than this button made, and each row can still be taken on its own.
        if plan.is_empty() {
            let answer = window.prompt(
                gpui::PromptLevel::Info,
                translate(NOTHING_LEFT_TITLE),
                Some(staying.as_deref().unwrap_or_else(|| {
                    t(
                        "None of this project's sessions still has anything on disk, so \
                         there is nothing to move to the trash.",
                    )
                })),
                &[gpui::PromptButton::ok(t("Ok"))],
                cx,
            );
            cx.spawn(async move |_, _| {
                answer.await.ok();
            })
            .detach();
            return;
        }

        log::debug!(
            "delete_all: sweeping {} sessions ({} trash, {} command)",
            plan.count(),
            plan.trashed(),
            plan.commanded()
        );

        // A plan holding even one `Command` target is a plan that cannot be
        // fully recovered, so both the label and the detail text below derive
        // from the same test rather than one being updated and the other not.
        let irreversible = plan.commanded() > 0;
        let confirm = if irreversible {
            t("Delete")
        } else {
            t("Move to Trash")
        };
        let mut detail = delete_all_detail(
            plan.trashed(),
            plan.commanded(),
            plan.total_bytes,
            translate(PROJECT_SCOPE),
        );
        if let Some(staying) = staying {
            detail = format!("{detail}\n\n{staying}");
        }
        let detail = with_running_note(
            detail,
            running_in_tabs_note(
                running_in_tabs(
                    plan.targets.iter().map(|target| (target.agent, &target.id)),
                    cx,
                ),
                plan.count(),
            ),
        );
        let prompt = window.prompt(
            gpui::PromptLevel::Warning,
            t("Delete all history for this project?"),
            Some(&detail),
            &[
                gpui::PromptButton::new(confirm),
                gpui::PromptButton::cancel(t("Cancel")),
            ],
            cx,
        );

        let targets = plan.targets;
        let ids = targets.iter().map(|target| target.id.clone()).collect();

        let deleting = cx.spawn(async move |this, cx| {
            if prompt.await.ok() != Some(0) {
                return;
            }
            if this
                .update(cx, |this, cx| {
                    this.deleting = true;
                    cx.notify();
                })
                .is_err()
            {
                return;
            }
            let stopped = cx.update(|cx| {
                close_session_tabs_and_wait(
                    targets.iter().map(|target| (target.agent, &target.id)),
                    cx,
                )
            });
            if !stopped.await {
                notify_agent_still_running(&workspace.downgrade(), cx);
                this.update(cx, |this, cx| {
                    this.deleting = false;
                    cx.notify();
                })
                .ok();
                return;
            }
            let deletion = this.update(cx, |_, cx| {
                execute_session_deletion(&workspace, targets, cx)
            });
            let Ok(deletion) = deletion else {
                return;
            };
            deletion.await;

            this.update(cx, |this, cx| {
                this.counts.clear();
                this.deleting = false;
                cx.notify();
            })
            .ok();
        });
        hold_while_deleting(ids, deleting, cx);
    }

    /// Whether a fork is on offer for this session's agent. Claude has
    /// `--fork-session`; Codex has nothing equivalent, so the control is disabled
    /// rather than drawn as if it worked.
    pub(crate) fn can_fork(&self, session: &SessionSummary) -> bool {
        self.provider_for(session)
            .and_then(|provider: Arc<dyn SessionProvider>| {
                provider.resume_command(session, Fork::New)
            })
            .is_some()
    }
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    const MB: f64 = 1024. * 1024.;
    const KB: f64 = 1024.;
    let bytes = bytes as f64;
    if bytes >= MB {
        format!("{:.1} MB", bytes / MB)
    } else if bytes >= KB {
        format!("{:.0} KB", bytes / KB)
    } else {
        format!("{bytes:.0} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_sessions::AgentKind;
    use std::path::Path;
    use std::time::SystemTime;

    fn session(id: &str, cwd: &str, log_bytes: u64) -> SessionSummary {
        SessionSummary {
            id: Arc::from(id),
            agent: AgentKind::Claude,
            title: id.to_string(),
            preview: String::new(),
            preview_speaker: None,
            cwd: PathBuf::from(cwd),
            branch: None,
            model: None,
            updated_at: SystemTime::UNIX_EPOCH,
            log_path: None,
            log_bytes,
        }
    }

    #[test]
    fn only_an_agent_with_a_way_to_delete_offers_it() {
        let cwd = std::env::temp_dir();
        for agent in [
            AgentKind::Claude,
            AgentKind::Codex,
            AgentKind::Copilot,
            AgentKind::OpenCode,
            AgentKind::Antigravity,
        ] {
            assert!(session_offers_delete(&session_of(agent, &cwd)), "{agent:?}");
        }
    }

    fn session_of(agent: AgentKind, cwd: &Path) -> SessionSummary {
        SessionSummary {
            agent,
            ..session("s", &cwd.to_string_lossy(), 0)
        }
    }

    #[test]
    fn continuing_tracks_the_session_and_forking_branches_off_it_without_tracking_it() {
        let session = session_of(AgentKind::Claude, &std::env::temp_dir());
        assert_eq!(
            intent_for_resume(&session, Fork::Continue),
            SessionIntent::Tracked("s".into())
        );
        assert_eq!(
            intent_for_resume(&session, Fork::New),
            SessionIntent::Fork("s".into())
        );
    }

    #[test]
    fn a_session_that_can_be_resumed_has_no_refusal() {
        let here = std::env::temp_dir();
        for fork in [Fork::Continue, Fork::New] {
            assert_eq!(
                resume_refusal(&session_of(AgentKind::Claude, &here), fork),
                None,
                "{fork:?}"
            );
        }
        assert_eq!(
            resume_refusal(&session_of(AgentKind::Codex, &here), Fork::Continue),
            None
        );
    }

    #[test]
    fn an_agent_with_no_fork_refuses_one_even_where_its_directory_is_fine() {
        let here = std::env::temp_dir();
        for agent in [AgentKind::Codex, AgentKind::Copilot] {
            assert_eq!(
                resume_refusal(&session_of(agent, &here), Fork::New),
                Some(ResumeRefusal::Unsupported),
                "{agent:?}"
            );
        }
    }

    #[test]
    fn a_directory_that_is_gone_or_is_not_a_local_path_refuses_the_resume() {
        let gone = std::env::temp_dir().join("agent-ui-resume-refusal-no-such-directory");
        for cwd in [gone.as_path(), Path::new("relative/dir"), Path::new("")] {
            assert_eq!(
                resume_refusal(&session_of(AgentKind::Claude, cwd), Fork::Continue),
                Some(ResumeRefusal::CwdGone),
                "{cwd:?}"
            );
        }
    }

    #[test]
    fn an_unsupported_fork_is_reported_before_a_missing_directory() {
        let gone = std::env::temp_dir().join("agent-ui-resume-refusal-no-such-directory");
        assert_eq!(
            resume_refusal(&session_of(AgentKind::Codex, &gone), Fork::New),
            Some(ResumeRefusal::Unsupported)
        );
    }

    fn selected(sessions: &[SessionSummary], roots: &[PathBuf]) -> Vec<String> {
        sessions_in_project(sessions, roots)
            .map(|session| session.id.to_string())
            .collect()
    }

    #[test]
    fn sizes_read_the_way_a_person_would_say_them() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(900), "900 B");
        assert_eq!(format_bytes(2048), "2 KB");
        assert_eq!(format_bytes(13 * 1024 * 1024), "13.0 MB");
    }

    #[test]
    fn only_this_projects_sessions_are_selected() {
        let sessions = vec![
            session("a", "/root", 0),
            session("b", "/root", 0),
            session("c", "/other", 0),
            session("d", "/root", 0),
        ];
        assert_eq!(
            selected(&sessions, &[PathBuf::from("/root")]),
            vec!["a", "b", "d"]
        );
    }

    /// A window with no folder open has no project, so a delete scoped to "this
    /// project" must take nothing at all -- not fall through to everything.
    #[test]
    fn a_workspace_with_no_roots_selects_nothing() {
        let sessions = vec![session("a", "/root", 0), session("b", "/other", 0)];
        assert!(selected(&sessions, &[]).is_empty());
    }

    #[test]
    fn a_session_in_a_subdirectory_of_a_root_counts() {
        let sessions = vec![session("deep", "/root/crates/ui", 0)];
        assert_eq!(selected(&sessions, &[PathBuf::from("/root")]), vec!["deep"]);
    }

    /// The scope-drift guard. `sessions_in_project` has no query parameter, so a
    /// session the search box would hide is still selected. If someone ever adds
    /// one, this stops compiling or stops passing.
    #[test]
    fn the_search_filter_cannot_narrow_the_selection() {
        let sessions = vec![
            SessionSummary {
                title: "nothing anyone would type".to_string(),
                ..session("hidden", "/root", 0)
            },
            session("visible", "/root", 0),
        ];
        assert_eq!(
            selected(&sessions, &[PathBuf::from("/root")]),
            vec!["hidden", "visible"],
            "selection is by project alone; the filter has no say in it"
        );
    }

    /// A store of OpenCode's that has one session, or none.
    struct OpenCodeStore(Option<SessionSummary>);

    impl SessionProvider for OpenCodeStore {
        fn agent(&self) -> AgentKind {
            AgentKind::OpenCode
        }
        fn availability(&self) -> agent_sessions::Availability {
            agent_sessions::Availability::Ready
        }
        fn list(&self) -> anyhow::Result<Vec<SessionSummary>> {
            Ok(self.0.iter().cloned().collect())
        }
        fn find(&self, id: &str) -> anyhow::Result<Option<SessionSummary>> {
            Ok(self.0.clone().filter(|session| &*session.id == id))
        }
        fn new_session_command(&self, _: &str, _: &Path) -> Option<AgentCommand> {
            None
        }
        fn counts(&self, _: &SessionSummary) -> anyhow::Result<agent_sessions::SessionCounts> {
            Ok(agent_sessions::SessionCounts::default())
        }
        fn resume_command(&self, _: &SessionSummary, _: Fork) -> Option<AgentCommand> {
            None
        }
        fn deletion(&self, _: &SessionSummary) -> Deletion {
            Deletion::Nothing
        }
    }

    /// Its row can still be there: the list is as old as the last sweep.
    #[gpui::test]
    async fn a_session_that_went_with_its_account_is_refused_and_says_why(
        cx: &mut gpui::TestAppContext,
    ) {
        let folder = tempfile::tempdir().unwrap();
        let session = SessionSummary {
            agent: AgentKind::OpenCode,
            ..session("ses_1", &folder.path().to_string_lossy(), 0)
        };
        let check = |store: OpenCodeStore, cx: &mut gpui::TestAppContext| {
            let host = AgentSessionHost::Local(vec![Arc::new(store)]);
            cx.update(|cx| resume_refusal_on(&host, &session, Fork::Continue, cx))
        };
        let held = check(OpenCodeStore(Some(session.clone())), cx).await;
        assert_eq!(held.unwrap(), None);
        let refused = check(OpenCodeStore(None), cx).await.unwrap_err();
        assert!(refused.to_string().contains("removed"), "{refused:#}");
    }

    #[cfg(unix)]
    #[test]
    fn a_delete_runs_under_the_account_that_holds_the_session() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = tempfile::tempdir().unwrap();
        let binary = directory.path().join("opencode");
        std::fs::write(
            &binary,
            "#!/bin/sh\necho \"$* [$XDG_DATA_HOME] [$OPENCODE_AUTH_CONTENT] $(pwd -P)\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cwd = directory.path().canonicalize().unwrap();
        let account = crate::account_launch::AccountLaunch {
            home: "/accounts/work".into(),
            env: vec![
                ("OPENCODE_AUTH_CONTENT".into(), String::new()),
                ("XDG_DATA_HOME".into(), "/accounts/work/data".into()),
            ],
        };
        let mut process = delete_process(&binary, &command("opencode"), account, Some(&cwd));
        let output = smol::block_on(process.output()).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            format!("session delete [/accounts/work/data] [] {}", cwd.display())
        );
    }

    fn command(program: &str) -> AgentCommand {
        AgentCommand {
            program: program.to_string(),
            args: vec!["session".to_string(), "delete".to_string()],
            cwd: PathBuf::from("/root"),
        }
    }

    #[test]
    fn sessions_with_nothing_to_take_are_not_planned() {
        let with_files = session("keeps", "/root", 100);
        let without = session("empty", "/root", 8_000);
        let plan = plan_delete_all(vec![
            (
                &with_files,
                Deletion::Trash(vec![PathBuf::from("/logs/keeps.jsonl")]),
            ),
            (&without, Deletion::Nothing),
        ]);

        assert_eq!(plan.count(), 1);
        assert_eq!(plan.targets[0].id.as_ref(), "keeps");
        assert_eq!(
            plan.total_bytes, 100,
            "a session with no files owns no bytes to take"
        );
    }

    #[test]
    fn the_plan_tallies_only_what_it_will_trash() {
        let first = session("first", "/root", 1024);
        let second = session("second", "/root", 1024);
        let huge_but_pathless = session("huge", "/root", 8 * 1024 * 1024);
        let plan = plan_delete_all(vec![
            (&first, Deletion::Trash(vec![PathBuf::from("/logs/first")])),
            (
                &second,
                Deletion::Trash(vec![PathBuf::from("/logs/second")]),
            ),
            (&huge_but_pathless, Deletion::Nothing),
        ]);

        assert_eq!(plan.count(), 2);
        assert_eq!(plan.total_bytes, 2048);
        assert!(!plan.is_empty());
    }

    /// A `Command` target is kept, never dropped like `Nothing` is, and never
    /// taxed for bytes it does not carry (`log_bytes` is 0 for one anyway, but
    /// the plan must not assume that -- it must simply never add it).
    #[test]
    fn a_command_target_is_kept_and_counted_separately_from_trash() {
        let trashed = session("trashed", "/root", 500);
        let commanded = session("commanded", "/root", 0);
        let plan = plan_delete_all(vec![
            (
                &trashed,
                Deletion::Trash(vec![PathBuf::from("/logs/trashed.jsonl")]),
            ),
            (&commanded, Deletion::Command(command("opencode"))),
        ]);

        assert_eq!(plan.count(), 2);
        assert_eq!(plan.trashed(), 1);
        assert_eq!(plan.commanded(), 1);
        assert_eq!(
            plan.total_bytes, 500,
            "a Command target must not inflate the trash byte total"
        );
    }

    /// C1's mechanism: the bulk button label is derived from `commanded() > 0`,
    /// so a plan holding even one irreversible target must report it.
    #[test]
    fn commanded_reports_true_only_when_the_plan_holds_one() {
        let trash_only = session("t", "/root", 10);
        let plan = plan_delete_all(vec![(
            &trash_only,
            Deletion::Trash(vec![PathBuf::from("/logs/t.jsonl")]),
        )]);
        assert_eq!(
            plan.commanded(),
            0,
            "an all-Trash plan is fully recoverable"
        );

        let commanded_session = session("c", "/root", 0);
        let mixed = plan_delete_all(vec![
            (
                &trash_only,
                Deletion::Trash(vec![PathBuf::from("/logs/t.jsonl")]),
            ),
            (&commanded_session, Deletion::Command(command("opencode"))),
        ]);
        assert!(
            mixed.commanded() > 0,
            "one Command target is enough to make the whole plan irreversible"
        );
    }

    /// A store the provider removes from cannot be undone either, so it counts
    /// with the commands, never with the trash.
    #[test]
    fn a_store_target_counts_as_irreversible() {
        let trash_only = session("t", "/root", 10);
        let stored = SessionSummary {
            agent: AgentKind::Antigravity,
            ..session("s", "/root", 0)
        };
        let plan = plan_delete_all(vec![
            (
                &trash_only,
                Deletion::Trash(vec![PathBuf::from("/logs/t.jsonl")]),
            ),
            (&stored, Deletion::Store),
        ]);
        assert_eq!(plan.count(), 2);
        assert_eq!(plan.trashed(), 1);
        assert_eq!(plan.commanded(), 1);
        assert_eq!(plan.total_bytes, 10);
    }

    /// The detail is rendered as markdown, and CommonMark turns any line
    /// indented four spaces or more after a blank line into a code block. A
    /// wrapped string literal is exactly how those spaces get in -- the safety
    /// sentence would then be shown monospaced, reading like output rather than
    /// like a warning. `contains` assertions cannot see this, so the shape of
    /// every line is checked directly, in every branch.
    #[test]
    fn the_prompt_is_prose_not_an_accidental_code_block() {
        for detail in [
            delete_all_detail(3, 0, 4096, PROJECT_SCOPE),
            delete_all_detail(0, 3, 0, PROJECT_SCOPE),
            delete_all_detail(3, 3, 4096, PROJECT_SCOPE),
        ] {
            for line in detail.lines() {
                assert!(
                    !line.starts_with("    "),
                    "a line indented four spaces renders as a code block: {line:?}"
                );
            }
        }
    }

    /// The trashed-only branch is the function's original text -- unchanged
    /// down to the byte, so the common case reads exactly as it always has.
    #[test]
    fn the_trashed_only_prompt_is_unchanged() {
        let one = delete_all_detail(1, 0, 1024, PROJECT_SCOPE);
        assert!(one.contains("1 session will"), "singular, got: {one}");
        assert!(one.contains("1 KB"), "got: {one}");

        let many = delete_all_detail(42, 0, 13 * 1024 * 1024, PROJECT_SCOPE);
        assert!(many.contains("42 sessions will"), "plural, got: {many}");
        assert!(many.contains("13.0 MB"), "got: {many}");

        for detail in [&one, &many] {
            assert!(
                detail.contains("not just the ones the search shows"),
                "the prompt must say the filter is ignored, got: {detail}"
            );
            assert!(
                detail.contains("recovered"),
                "the prompt must say the files are recoverable, got: {detail}"
            );
        }
    }

    /// The commanded-only branch: no byte figure (there is none to report),
    /// and an explicit, unambiguous statement that this cannot be undone.
    #[test]
    fn the_commanded_only_prompt_carries_no_byte_figure_and_says_it_cannot_be_undone() {
        let one = delete_all_detail(0, 1, 0, PROJECT_SCOPE);
        assert!(one.contains("1 session will"), "singular, got: {one}");
        assert!(
            one.contains("cannot be undone"),
            "an irreversible-only plan must say so, got: {one}"
        );
        assert!(
            !one.contains(" B)") && !one.contains(" KB)") && !one.contains(" MB)"),
            "there is no byte figure to report for a Command-only plan, got: {one}"
        );

        let many = delete_all_detail(0, 7, 0, PROJECT_SCOPE);
        assert!(many.contains("7 sessions will"), "plural, got: {many}");
    }

    /// The mixed branch: both counts appear, stated separately -- never one
    /// merged total, which is exactly how C1's scenario happens.
    #[test]
    fn the_mixed_prompt_states_both_counts_separately() {
        let detail = delete_all_detail(3, 40, 40 * 1024, PROJECT_SCOPE);
        assert!(
            detail.contains("3 session") && detail.contains("40 session"),
            "both counts must appear on their own, got: {detail}"
        );
        assert!(
            detail.contains("40 KB"),
            "the trash byte figure must still be reported, got: {detail}"
        );
        assert!(
            detail.contains("cannot be undone"),
            "the irreversible half must still say so, got: {detail}"
        );
        assert!(
            !detail.contains("43 session"),
            "the two counts must never be merged into one total, got: {detail}"
        );
    }

    /// The parameterisation itself: a caller with its own scope sentence sees
    /// that sentence in the output and never `PROJECT_SCOPE`'s -- proven in
    /// both a branch that has a scope sentence on its own line (mixed) and
    /// one that folds it into the middle of a paragraph (trashed-only).
    #[test]
    fn a_caller_scope_replaces_the_project_sentence() {
        const WORKTREE_SCOPE: &str = "Every session under this checkout goes.";

        let trashed_only = delete_all_detail(1, 0, 1024, WORKTREE_SCOPE);
        assert!(
            trashed_only.contains(WORKTREE_SCOPE),
            "the caller's own scope sentence must appear, got: {trashed_only}"
        );
        assert!(
            !trashed_only.contains(PROJECT_SCOPE),
            "the panel's scope sentence must not leak into another caller's \
             prompt, got: {trashed_only}"
        );

        let mixed = delete_all_detail(3, 40, 40 * 1024, WORKTREE_SCOPE);
        assert!(mixed.contains(WORKTREE_SCOPE), "got: {mixed}");
        assert!(!mixed.contains(PROJECT_SCOPE), "got: {mixed}");
    }

    /// A remote bulk delete is counted without reading anything: opencode's
    /// sessions as irreversible, a transcript as trash with its size, a
    /// Copilot session as its folder whether or not it has a transcript, and a
    /// Codex session with no rollout as nothing to take.
    #[test]
    fn a_remote_plan_counts_what_the_host_will_take_without_reading_it() {
        let transcript = SessionSummary {
            log_path: Some(PathBuf::from("/home/u/.claude/projects/-p/a.jsonl")),
            ..session("a", "/home/u/p", 2048)
        };
        let opencode = SessionSummary {
            agent: AgentKind::OpenCode,
            ..session("b", "/home/u/p", 0)
        };
        let no_files = SessionSummary {
            agent: AgentKind::Codex,
            ..session("c", "/home/u/p", 0)
        };
        let copilot_without_transcript = SessionSummary {
            agent: AgentKind::Copilot,
            ..session("d", "/home/u/p", 0)
        };

        let plan = DeleteAll::on_host([
            &transcript,
            &opencode,
            &no_files,
            &copilot_without_transcript,
        ]);

        let planned: Vec<&str> = plan
            .targets
            .iter()
            .map(|target| target.id.as_ref())
            .collect();
        assert_eq!(planned, vec!["a", "b", "d"]);
        assert_eq!(plan.trashed(), 2);
        assert_eq!(plan.commanded(), 1);
        assert_eq!(plan.total_bytes, 2048);
        assert!(
            plan.targets
                .iter()
                .all(|target| matches!(target.deletion, TargetDeletion::OnHost(_))),
            "a remote plan carries nothing a sweep here could act on"
        );
    }

    /// The prompt names what the host's provider will take, not only the
    /// transcript: Claude's subagent folder goes with it, and Copilot's whole
    /// session folder.
    #[test]
    fn a_remote_delete_prompt_names_everything_the_host_takes() {
        let with_log = |agent: AgentKind, log: &str| SessionSummary {
            agent,
            log_path: Some(PathBuf::from(log)),
            ..session("s", "/home/u/p", 2048)
        };

        let (claude, confirm) = remote_delete_prompt(&with_log(
            AgentKind::Claude,
            "/home/u/.claude/projects/-p/s.jsonl",
        ));
        assert_eq!(
            claude,
            "/home/u/.claude/projects/-p/s.jsonl and its subagent folder will move to the \
             trash on the remote host (2 KB)."
        );
        assert_eq!(confirm, "Move to Trash");

        let (copilot, _) = remote_delete_prompt(&with_log(
            AgentKind::Copilot,
            "/home/u/.copilot/session-state/abc/events.jsonl",
        ));
        assert!(
            copilot.starts_with("The session folder /home/u/.copilot/session-state/abc will move"),
            "{copilot}"
        );
        let (copilot_without_log, _) = remote_delete_prompt(&SessionSummary {
            agent: AgentKind::Copilot,
            ..session("s", "/home/u/p", 0)
        });
        assert!(
            copilot_without_log.starts_with("The session folder will move"),
            "{copilot_without_log}"
        );

        let (codex, _) = remote_delete_prompt(&with_log(
            AgentKind::Codex,
            "/home/u/.codex/sessions/rollout-s.jsonl",
        ));
        assert!(
            codex.starts_with("/home/u/.codex/sessions/rollout-s.jsonl will move"),
            "{codex}"
        );

        let (opencode, confirm) = remote_delete_prompt(&SessionSummary {
            agent: AgentKind::OpenCode,
            ..session("s", "/home/u/p", 0)
        });
        assert!(opencode.contains("cannot be undone"), "{opencode}");
        assert_eq!(confirm, "Delete");

        let antigravity = SessionSummary {
            agent: AgentKind::Antigravity,
            ..session("s", "/home/u/p", 0)
        };
        let (body, confirm) = remote_delete_prompt(&antigravity);
        assert!(body.contains("cannot be undone"), "{body}");
        assert!(!body.contains("trash"), "{body}");
        assert_eq!(confirm, "Delete");
        assert_eq!(
            remote_deletion_preview(&antigravity),
            Some(HostDeletion::Command),
            "a conversation with no transcript still has a store entry to take"
        );
    }
}
