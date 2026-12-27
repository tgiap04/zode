//! A worktree whose branch Zode named is offered a name made from the work,
//! once its agent has been asked for some.

use std::path::{Path, PathBuf};

use agent_ui::{AgentViewEvent, SessionStore};
use collections::{HashMap, HashSet};
use gpui::{App, Context, Entity, EntityId, Global, Subscription, WeakEntity, Window, prelude::*};
use i18n::{t, tr};
use project::git_store::Repository;
use workspace::Workspace;
use workspace::notifications::{NotificationId, simple_message_notification::MessageNotification};

const MAX_WORDS: usize = 5;
const MAX_CHARACTERS: usize = 40;
/// Words that say nothing about what the work is.
const FILLER: &[&str] = &[
    "a", "an", "and", "are", "be", "can", "could", "do", "for", "i", "in", "is", "it", "me", "my",
    "of", "on", "or", "our", "please", "so", "some", "that", "the", "this", "to", "we", "with",
    "you",
];

/// A branch name made from the first words of `prompt`, or `None` when they
/// say nothing to name it by.
fn branch_name_from_prompt(prompt: &str) -> Option<String> {
    let mut name = String::new();
    let mut characters = 0;
    let mut words = 0;
    let written = prompt
        .split_whitespace()
        .enumerate()
        // A command given to the agent, which is not about this work.
        .filter(|(index, token)| !(*index == 0 && token.starts_with('/')))
        .flat_map(|(_, token)| token.split(|character: char| !character.is_alphanumeric()));
    for word in written {
        let word = word.to_lowercase();
        if word.is_empty() || FILLER.contains(&word.as_str()) {
            continue;
        }
        let length = word.chars().count();
        if words == 0 {
            name.extend(word.chars().take(MAX_CHARACTERS));
            characters = length.min(MAX_CHARACTERS);
        } else if characters + 1 + length <= MAX_CHARACTERS {
            name.push('-');
            name.push_str(&word);
            characters += 1 + length;
        } else {
            break;
        }
        words += 1;
        if words == MAX_WORDS {
            break;
        }
    }
    (!name.is_empty()).then_some(name)
}

/// `name`, or `name-2` and so on when a branch already has it.
fn untaken(name: String, taken: &HashSet<String>) -> String {
    if !taken.contains(&name) {
        return name;
    }
    let mut number = 2;
    loop {
        let numbered = format!("{name}-{number}");
        if !taken.contains(&numbered) {
            return numbered;
        }
        number += 1;
    }
}

/// The checkouts of one new worktree, waiting for something to name them by.
struct Waiting {
    workspace: WeakEntity<Workspace>,
    store: Entity<SessionStore>,
    checkouts: Vec<PathBuf>,
    branch: String,
    tabs: Vec<Subscription>,
    _subscriptions: [Subscription; 2],
}

/// By workspace. An entry goes once its offer is made, can no longer be made,
/// or the workspace closes.
#[derive(Default)]
struct Offers(HashMap<EntityId, Entity<Waiting>>);

impl Global for Offers {}

/// Waits for the first prompt of an agent working in `checkouts`, then offers
/// to rename `branch` after it.
pub(crate) fn watch(
    workspace: &Entity<Workspace>,
    checkouts: Vec<PathBuf>,
    branch: String,
    window: &mut Window,
    cx: &mut App,
) {
    let project = workspace.read(cx).project().clone();
    let store = SessionStore::for_project(&project, cx);
    let id = workspace.entity_id();
    let waiting = cx.new(|cx| {
        let subscriptions = [
            cx.observe(&store, |this: &mut Waiting, _, cx| this.look(cx)),
            agent_ui::observe_tabs(cx, |this: &mut Waiting, cx| this.listen_to_tabs(cx)),
        ];
        let mut waiting = Waiting {
            workspace: workspace.downgrade(),
            store,
            checkouts,
            branch,
            tabs: Vec::new(),
            _subscriptions: subscriptions,
        };
        waiting.listen_to_tabs(cx);
        waiting
    });
    cx.default_global::<Offers>().0.insert(id, waiting);
    window
        .observe_release(workspace, cx, move |_, _, cx| {
            cx.default_global::<Offers>().0.remove(&id);
        })
        .detach();
}

impl Waiting {
    /// The store reads the transcripts again when asked, so it is asked when
    /// an agent of this window starts or ends a turn.
    fn listen_to_tabs(&mut self, cx: &mut Context<Self>) {
        let tabs = agent_ui::all_agent_tabs(cx)
            .into_iter()
            .filter(|view| view.read(cx).workspace() == self.workspace)
            .collect::<Vec<_>>();
        self.tabs = tabs
            .iter()
            .map(|view| {
                cx.subscribe(view, |this, _, event, cx| {
                    if matches!(event, AgentViewEvent::Activity | AgentViewEvent::Turn(_)) {
                        this.store.update(cx, |store, cx| store.refresh(cx));
                    }
                })
            })
            .collect();
    }

    /// What the earliest session in the new checkouts is called, which is its
    /// first prompt until the agent thinks of a title.
    fn first_prompt(&self, cx: &App) -> Option<String> {
        self.store
            .read(cx)
            .index()
            .sessions()
            .iter()
            .filter(|session| {
                self.checkouts
                    .iter()
                    .any(|checkout| session.cwd.starts_with(checkout))
            })
            .filter(|session| {
                !session.title.is_empty() && session.title.as_str() != session.id.as_ref()
            })
            .min_by_key(|session| session.updated_at)
            .map(|session| session.title.clone())
    }

    fn look(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self
            .first_prompt(cx)
            .and_then(|prompt| branch_name_from_prompt(&prompt))
        else {
            return;
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let found = repositories_in(&workspace, &self.checkouts, cx);
        // Not read yet: look again at the next change.
        if found.is_empty() {
            return;
        }
        let renamed = still_on(&found, &self.branch, cx);
        if !renamed.is_empty() {
            let taken = renamed
                .iter()
                .flat_map(|repository| repository.read(cx).branch_list.iter())
                .map(|branch| branch.name().to_string())
                .collect();
            offer(
                &workspace,
                self.checkouts.clone(),
                self.branch.clone(),
                untaken(name, &taken),
                cx,
            );
        }
        let id = workspace.entity_id();
        cx.defer(move |cx| {
            cx.default_global::<Offers>().0.remove(&id);
        });
    }
}

fn repositories_in(
    workspace: &Entity<Workspace>,
    checkouts: &[PathBuf],
    cx: &App,
) -> Vec<Entity<Repository>> {
    let project = workspace.read(cx).project().read(cx);
    project
        .repositories(cx)
        .values()
        .filter(|repository| {
            let directory: &Path = &repository.read(cx).work_directory_abs_path;
            checkouts.iter().any(|checkout| checkout == directory)
        })
        .cloned()
        .collect()
}

/// Those of `repositories` still on `branch`, and only when it was never
/// pushed or set to follow another: renaming it then would leave that behind.
fn still_on(
    repositories: &[Entity<Repository>],
    branch: &str,
    cx: &App,
) -> Vec<Entity<Repository>> {
    repositories
        .iter()
        .filter(|repository| {
            repository
                .read(cx)
                .branch
                .as_ref()
                .is_some_and(|head| head.name() == branch && head.upstream.is_none())
        })
        .cloned()
        .collect()
}

struct BranchNameOffer;

fn offer(
    workspace: &Entity<Workspace>,
    checkouts: Vec<PathBuf>,
    branch: String,
    name: String,
    cx: &mut App,
) {
    let weak_workspace = workspace.downgrade();
    workspace.update(cx, |workspace, cx| {
        workspace.show_notification(NotificationId::unique::<BranchNameOffer>(), cx, |cx| {
            cx.new(|cx| {
                MessageNotification::new(
                    tr!(
                        "Rename this worktree's branch from {branch} to {name}?",
                        branch,
                        name
                    ),
                    cx,
                )
                .primary_message(t("Rename"))
                .primary_on_click(move |_, cx| {
                    rename(&weak_workspace, &checkouts, &branch, &name, cx);
                })
                .secondary_message(t("Not Now"))
                .secondary_on_click(|_, _| {})
            })
        });
    });
}

/// Renames the branch wherever it is still as it was when offered.
fn rename(
    workspace: &WeakEntity<Workspace>,
    checkouts: &[PathBuf],
    branch: &str,
    name: &str,
    cx: &mut App,
) {
    let Some(strong) = workspace.upgrade() else {
        return;
    };
    let renamed = still_on(&repositories_in(&strong, checkouts, cx), branch, cx);
    let receivers = renamed
        .iter()
        .map(|repository| {
            repository.update(cx, |repository, _| {
                repository.rename_branch(branch.to_string(), name.to_string())
            })
        })
        .collect::<Vec<_>>();
    let workspace = workspace.clone();
    cx.spawn(async move |cx| {
        let mut failure = receivers
            .is_empty()
            .then(|| t("Nothing was renamed: the branch is not as it was").to_string());
        for receiver in receivers {
            match receiver.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    failure = Some(tr!(
                        "The branch was not renamed: {error}",
                        error = format!("{:#}", error)
                    ))
                }
                Err(_) => failure = Some(t("The branch was not renamed").to_string()),
            }
        }
        let Some(failure) = failure else {
            return;
        };
        // The window may have closed, and then there is nobody left to tell.
        workspace
            .update(cx, |workspace, cx| {
                workspace.show_error(&anyhow::anyhow!(failure), cx);
            })
            .ok();
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use agent_sessions::{AgentKind, SessionSummary};
    use fs::FakeFs;
    use gpui::{TestAppContext, VisualTestContext};
    use std::sync::Arc;
    use workspace::MultiWorkspace;

    use super::*;
    use crate::worktree_service::folder_of_checkouts::{directory, open, repository};

    #[test]
    fn a_name_is_made_from_the_words_that_say_something() {
        let name = |prompt: &str| branch_name_from_prompt(prompt);
        assert_eq!(
            name("Fix the login page crash on Safari, please").as_deref(),
            Some("fix-login-page-crash-safari")
        );
        assert_eq!(
            name("/tobi:kamui add a dark mode").as_deref(),
            Some("add-dark-mode")
        );
        assert_eq!(
            name("Sửa lỗi đăng nhập").as_deref(),
            Some("sửa-lỗi-đăng-nhập")
        );
        assert_eq!(
            name("--force; rm -rf ../..").as_deref(),
            Some("force-rm-rf"),
            "nothing that reads as an option or a path"
        );
        assert_eq!(name("please, can you do this for me?"), None);
        assert_eq!(name("  "), None);
        let long = name(&"x".repeat(90)).expect("a name");
        assert_eq!(long.chars().count(), 40);
        let wordy =
            name("internationalization localization configuration tooling").expect("a name");
        assert_eq!(wordy, "internationalization-localization");
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let taken = ["fix", "fix-2"].map(String::from).into_iter().collect();
        assert_eq!(untaken("fix".to_string(), &taken), "fix-3");
        assert_eq!(untaken("other".to_string(), &taken), "other");
    }

    fn session(cwd: PathBuf, title: &str) -> SessionSummary {
        SessionSummary {
            id: Arc::from("session-1"),
            agent: AgentKind::Claude,
            title: title.to_string(),
            preview: String::new(),
            preview_speaker: None,
            cwd,
            branch: None,
            model: None,
            updated_at: SystemTime::UNIX_EPOCH,
            log_path: None,
            log_bytes: 0,
        }
    }

    /// The `api` checkout of the fake project stands for the new worktree.
    async fn watching(
        cx: &mut TestAppContext,
    ) -> (Arc<FakeFs>, Entity<MultiWorkspace>, &mut VisualTestContext) {
        let (fs, window, cx) = open(cx).await;
        let workspace = window.read_with(cx, |window, _| window.workspace().clone());
        cx.update(|window, cx| {
            watch(
                &workspace,
                vec![directory("api")],
                "main".to_string(),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        (fs, window, cx)
    }

    fn prompted(title: &str, window: &Entity<MultiWorkspace>, cx: &mut VisualTestContext) {
        let workspace = window.read_with(cx, |window, _| window.workspace().clone());
        cx.update(|_, cx| {
            let project = workspace.read(cx).project().clone();
            let store = SessionStore::for_project(&project, cx);
            store.update(cx, |store, cx| {
                store.set_index_for_test(vec![session(directory("api").join("src"), title)], cx);
                cx.notify();
            });
        });
        cx.run_until_parked();
    }

    fn offers(window: &Entity<MultiWorkspace>, cx: &mut VisualTestContext) -> usize {
        window.read_with(cx, |window, cx| {
            window.workspace().read(cx).notification_ids().len()
        })
    }

    fn head(window: &Entity<MultiWorkspace>, cx: &mut VisualTestContext) -> Option<String> {
        let repository = repository("api", window, cx);
        cx.run_until_parked();
        repository.read_with(cx, |repository, _| {
            repository
                .branch
                .as_ref()
                .map(|branch| branch.name().to_string())
        })
    }

    #[gpui::test]
    async fn a_name_is_offered_once_the_agent_has_a_prompt_and_never_taken_unasked(
        cx: &mut TestAppContext,
    ) {
        let (_fs, window, cx) = watching(cx).await;
        assert_eq!(offers(&window, cx), 0, "nothing has been asked yet");

        prompted("Add the billing page", &window, cx);
        assert_eq!(offers(&window, cx), 1);
        assert_eq!(head(&window, cx).as_deref(), Some("main"), "only offered");
        assert!(cx.update(|_, cx| cx.default_global::<Offers>().0.is_empty()));

        let workspace = window.read_with(cx, |window, _| window.workspace().downgrade());
        cx.update(|_, cx| {
            rename(
                &workspace,
                &[directory("api")],
                "main",
                "add-billing-page",
                cx,
            )
        });
        cx.run_until_parked();
        assert_eq!(head(&window, cx).as_deref(), Some("add-billing-page"));
    }

    #[gpui::test]
    async fn a_session_without_a_title_is_nothing_to_name_it_by(cx: &mut TestAppContext) {
        let (_fs, window, cx) = watching(cx).await;
        prompted("session-1", &window, cx);
        assert_eq!(offers(&window, cx), 0);
        assert!(cx.update(|_, cx| !cx.default_global::<Offers>().0.is_empty()));
    }

    #[gpui::test]
    async fn a_branch_that_follows_another_is_left_alone(cx: &mut TestAppContext) {
        let (fs, window, cx) = watching(cx).await;
        fs.with_git_state(&directory("api/.git"), true, |state| {
            state.upstreams.insert(
                "main".into(),
                (
                    "refs/remotes/origin/main".into(),
                    git::repository::UpstreamTrackingStatus {
                        ahead: 0,
                        behind: 0,
                    },
                ),
            );
        })
        .expect("the fake repository is there");
        cx.run_until_parked();
        prompted("Add the billing page", &window, cx);
        assert_eq!(offers(&window, cx), 0);
    }
}
