//! The pull request each card's branch is in, asked for through the GitHub
//! tab's sign-in and only while somebody can see the answer.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use collections::HashMap;
use github::{
    BranchPullRequest, ChecksState, MAX_BRANCHES_PER_LOOKUP, PullRequestState, ReviewDecision,
};
use gpui::{App, Context, Entity, Global, SharedString, Task, Window, prelude::*};
use i18n::t;
use project::git_store::{Repository, RepositoryId};
use settings::Settings as _;
use ui::{Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::MultiWorkspace;

use crate::branch_panel::panel::BranchPanel;
use crate::branch_panel::settings::BranchPanelSettings;
use crate::pull_request_host::registered_host;

/// The least time between two questions about one repository.
const REFRESH_AFTER: Duration = Duration::from_secs(120);
/// How often a panel on screen looks at whether that time has passed.
const LOOK_EVERY: Duration = Duration::from_secs(30);

/// What has been learnt, for every panel of every window.
#[derive(Default)]
pub(crate) struct PullRequestCards {
    repositories: HashMap<CardsKey, Looked>,
}

/// The directory of the repository itself, which all its checkouts share, and
/// where its pull requests are: two machines can have the same directory, and
/// one repository can be given another remote.
#[derive(Clone, PartialEq, Eq, Hash)]
struct CardsKey {
    anchor: Arc<Path>,
    origin: Option<String>,
    upstream: Option<String>,
}

impl CardsKey {
    fn of(repository: &Repository) -> Self {
        Self {
            anchor: repository.original_repo_abs_path.clone(),
            origin: repository.remote_origin_url.clone(),
            upstream: repository.remote_upstream_url.clone(),
        }
    }
}

struct Looked {
    asked: Instant,
    found: HashMap<String, BranchPullRequest>,
    _load: Task<()>,
}

struct GlobalPullRequestCards(Entity<PullRequestCards>);

impl Global for GlobalPullRequestCards {}

impl PullRequestCards {
    pub(crate) fn global(cx: &mut App) -> Entity<Self> {
        if let Some(cards) = cx.try_global::<GlobalPullRequestCards>() {
            return cards.0.clone();
        }
        let cards = cx.new(|_| Self::default());
        cx.set_global(GlobalPullRequestCards(cards.clone()));
        cards
    }

    pub(crate) fn forget(cx: &mut App) {
        let Some(cards) = cx.try_global::<GlobalPullRequestCards>() else {
            return;
        };
        cards.0.clone().update(cx, |cards, cx| {
            cards.repositories.clear();
            cx.notify();
        });
    }

    fn found<'a>(
        cx: &'a App,
        repository: &CardsKey,
        branch: &str,
    ) -> Option<&'a BranchPullRequest> {
        cx.try_global::<GlobalPullRequestCards>()?
            .0
            .read(cx)
            .repositories
            .get(repository)?
            .found
            .get(branch)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl PullRequestCards {
    /// Something learnt, of no repository in particular.
    pub(crate) fn learn_for_test(cx: &mut App) {
        let key = CardsKey {
            anchor: Path::new("/repo").into(),
            origin: None,
            upstream: None,
        };
        let looked = Looked {
            asked: cx.background_executor().now(),
            found: HashMap::default(),
            _load: Task::ready(()),
        };
        Self::global(cx).update(cx, |cards, _| cards.repositories.insert(key, looked));
    }

    pub(crate) fn has_learnt(cx: &App) -> bool {
        cx.try_global::<GlobalPullRequestCards>()
            .is_some_and(|cards| !cards.0.read(cx).repositories.is_empty())
    }
}

/// What a card says about a pull request after its number.
fn described(pull_request: &BranchPullRequest) -> Vec<(&'static str, Color)> {
    let state = match pull_request.state {
        PullRequestState::Merged => (t("Merged"), Color::Accent),
        PullRequestState::Closed => (t("Closed"), Color::Error),
        PullRequestState::Open if pull_request.is_draft => (t("Draft"), Color::Muted),
        PullRequestState::Open => (t("Open"), Color::Success),
    };
    let mut words = vec![state];
    // Neither matters any more once it is merged or closed.
    if pull_request.state != PullRequestState::Open {
        return words;
    }
    words.extend(pull_request.review_decision.map(|decision| match decision {
        ReviewDecision::Approved => (t("Approved"), Color::Success),
        ReviewDecision::ChangesRequested => (t("Changes requested"), Color::Error),
        ReviewDecision::ReviewRequired => (t("Review required"), Color::Muted),
    }));
    words.extend(pull_request.checks.map(|checks| match checks {
        ChecksState::Passing => (t("Checks passing"), Color::Success),
        ChecksState::Failing => (t("Checks failing"), Color::Error),
        ChecksState::Running => (t("Checks running"), Color::Warning),
    }));
    words
}

impl BranchPanel {
    /// Keeps looking for as long as the dock shows the panel.
    pub(crate) fn watch_pull_requests(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._pull_request_poll = Some(cx.spawn_in(window, async move |panel, cx| {
            loop {
                let looked = panel.update_in(cx, |panel, window, cx| {
                    panel.ask_pull_requests(window, cx);
                });
                if looked.is_err() {
                    break;
                }
                cx.background_executor().timer(LOOK_EVERY).await;
            }
        }));
    }

    pub(crate) fn pull_requests_changed(&mut self, cx: &mut Context<Self>) {
        // A card gains or loses a line, which its variant does not say.
        self.list_state.remeasure();
        cx.notify();
    }

    /// Asks about the branches of the cards, once per repository, for those
    /// not asked about lately.
    pub(crate) fn ask_pull_requests(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_active
            || !window.is_window_active()
            || !BranchPanelSettings::get_global(cx).show_pull_requests
        {
            return;
        }
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        // Another workspace of this window is on screen instead.
        if window
            .root::<MultiWorkspace>()
            .flatten()
            .is_some_and(|root| *root.read(cx).workspace() != workspace)
        {
            return;
        }
        let Some(host) = registered_host(cx) else {
            return;
        };
        let cards = PullRequestCards::global(cx);
        let now = cx.background_executor().now();
        for repo in &self.repos {
            let Some(repository) = self.repository(repo.id, cx) else {
                continue;
            };
            let key = CardsKey::of(repository.read(cx));
            let asked_lately = cards
                .read(cx)
                .repositories
                .get(&key)
                .is_some_and(|looked| now.duration_since(looked.asked) < REFRESH_AFTER);
            if asked_lately {
                continue;
            }
            let branches = repo
                .worktrees
                .iter()
                .filter_map(|worktree| worktree.branch_name().map(str::to_string))
                .take(MAX_BRANCHES_PER_LOOKUP)
                .collect::<Vec<_>>();
            if branches.is_empty() {
                continue;
            }
            // `None` when nobody is signed in, and nothing was sent.
            let Some(lookup) =
                host.branch_pull_requests(workspace.read(cx), repository.read(cx), branches, cx)
            else {
                continue;
            };
            cards.update(cx, |cards, cx| {
                let load = cx.spawn({
                    let key = key.clone();
                    async move |cards, cx| {
                        // What was known stays when GitHub cannot be reached.
                        let Some(found) = lookup.await.log_err() else {
                            return;
                        };
                        cards
                            .update(cx, |cards, cx| {
                                if let Some(looked) = cards.repositories.get_mut(&key) {
                                    looked.found = found.into_iter().collect();
                                    cx.notify();
                                }
                            })
                            .ok();
                    }
                });
                let found = cards
                    .repositories
                    .remove(&key)
                    .map(|looked| looked.found)
                    .unwrap_or_default();
                cards.repositories.insert(
                    key,
                    Looked {
                        asked: now,
                        found,
                        _load: load,
                    },
                );
            });
        }
    }

    pub(super) fn render_card_pull_request(
        &self,
        ix: usize,
        id: RepositoryId,
        branch: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !BranchPanelSettings::get_global(cx).show_pull_requests {
            return None;
        }
        let key = CardsKey::of(self.repository(id, cx)?.read(cx));
        let pull_request = PullRequestCards::found(cx, &key, branch?)?;
        let number = pull_request.number;
        let title: SharedString = pull_request.title.clone().into();
        Some(
            h_flex()
                .id(("card-pull-request", ix))
                .debug_selector(|| "card-pull-request".into())
                .w_full()
                .flex_wrap()
                .gap_1p5()
                .cursor_pointer()
                .child(
                    Label::new(format!("#{number}"))
                        .size(LabelSize::Caption)
                        .color(Color::Accent),
                )
                .children(
                    described(pull_request).into_iter().map(|(words, color)| {
                        Label::new(words).size(LabelSize::Caption).color(color)
                    }),
                )
                .tooltip(Tooltip::text(title))
                .on_click(cx.listener(move |panel, _, window, cx| {
                    // Not the card's own click, which goes to the checkout.
                    cx.stop_propagation();
                    panel.open_card_pull_request(id, number, window, cx);
                }))
                .into_any_element(),
        )
    }

    fn open_card_pull_request(
        &mut self,
        id: RepositoryId,
        number: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(host), Some(repository)) = (registered_host(cx), self.repository(id, cx)) else {
            return;
        };
        let workspace = self.workspace.clone();
        // Opening a tab reaches back into the panel's workspace.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    host.open_pull_request(workspace, repository, number, window, cx);
                })
                .ok();
        });
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use anyhow::Result;
    use askpass::AskPassDelegate;
    use gpui::{TestAppContext, VisualTestContext};
    use workspace::Workspace;

    use super::*;
    use crate::branch_panel::lifecycle::tests::panel_over_a_repo;
    use crate::pull_request_host::{
        LinkedIssue, OpenedPullRequest, PullRequestHost, PullRequestText,
        register_pull_request_host,
    };

    #[derive(Default)]
    struct FakeHost {
        signed_in: RefCell<bool>,
        asked: RefCell<Vec<Vec<String>>>,
        opened: RefCell<Vec<u64>>,
    }

    fn pull_request(number: u64) -> BranchPullRequest {
        BranchPullRequest {
            number,
            title: "Add the billing page".into(),
            state: PullRequestState::Open,
            is_draft: false,
            review_decision: Some(ReviewDecision::Approved),
            checks: Some(ChecksState::Failing),
        }
    }

    impl PullRequestHost for FakeHost {
        fn target(&self, _: &Repository) -> Option<SharedString> {
            None
        }

        fn open_form(
            &self,
            _: Entity<Workspace>,
            _: Entity<Repository>,
            _: Option<LinkedIssue>,
            _: bool,
            _: &mut Window,
            _: &mut App,
        ) -> Task<bool> {
            Task::ready(false)
        }

        fn check(
            &self,
            _: Entity<Workspace>,
            _: Entity<Repository>,
            _: &mut Window,
            _: &mut App,
        ) -> Task<Result<()>> {
            Task::ready(Ok(()))
        }

        fn create(
            &self,
            _: Entity<Workspace>,
            _: Entity<Repository>,
            _: PullRequestText,
            _: AskPassDelegate,
            _: &mut Window,
            _: &mut App,
        ) -> Task<Result<OpenedPullRequest>> {
            Task::ready(Err(anyhow::anyhow!("not used")))
        }

        fn branch_pull_requests(
            &self,
            _: &Workspace,
            _: &Repository,
            branches: Vec<String>,
            _: &App,
        ) -> Option<Task<Result<std::collections::HashMap<String, BranchPullRequest>>>> {
            if !*self.signed_in.borrow() {
                return None;
            }
            let found = branches
                .iter()
                .map(|branch| (branch.clone(), pull_request(12)))
                .collect();
            self.asked.borrow_mut().push(branches);
            Some(Task::ready(Ok(found)))
        }

        fn open_pull_request(
            &self,
            _: &mut Workspace,
            _: Entity<Repository>,
            number: u64,
            _: &mut Window,
            _: &mut Context<Workspace>,
        ) {
            self.opened.borrow_mut().push(number);
        }
    }

    async fn shown_panel(
        signed_in: bool,
        cx: &mut TestAppContext,
    ) -> (Entity<BranchPanel>, Rc<FakeHost>, &mut VisualTestContext) {
        let (panel, cx) = panel_over_a_repo(cx).await;
        let host = Rc::new(FakeHost::default());
        *host.signed_in.borrow_mut() = signed_in;
        cx.update(|window, cx| {
            register_pull_request_host(host.clone(), cx);
            window.activate_window();
        });
        cx.run_until_parked();
        let fs = panel.read_with(cx, |panel, cx| {
            let workspace = panel.workspace.upgrade().expect("the window is open");
            workspace.read(cx).project().read(cx).fs().as_fake()
        });
        fs.set_branch_name("/repos/zode/.git".as_ref(), Some("billing"));
        cx.run_until_parked();
        panel.update_in(cx, |panel, window, cx| {
            workspace::dock::Panel::set_active(panel, true, window, cx);
            panel.refresh_if_stale(cx);
            panel.ask_pull_requests(window, cx);
        });
        cx.run_until_parked();
        (panel, host, cx)
    }

    fn asked(host: &FakeHost) -> usize {
        host.asked.borrow().len()
    }

    #[test]
    fn a_card_says_state_review_and_checks() {
        let words = |pull_request: &BranchPullRequest| {
            described(pull_request)
                .into_iter()
                .map(|(words, _)| words)
                .collect::<Vec<_>>()
        };
        let mut shown = pull_request(1);
        assert_eq!(words(&shown), ["Open", "Approved", "Checks failing"]);
        shown.is_draft = true;
        shown.review_decision = None;
        shown.checks = None;
        assert_eq!(words(&shown), ["Draft"]);
        let mut merged = pull_request(2);
        merged.state = PullRequestState::Merged;
        assert_eq!(words(&merged), ["Merged"]);
    }

    #[gpui::test]
    async fn one_question_a_repository_and_no_more_often_than_every_two_minutes(
        cx: &mut TestAppContext,
    ) {
        let (panel, host, cx) = shown_panel(true, cx).await;
        assert_eq!(asked(&host), 1);

        cx.executor().advance_clock(Duration::from_secs(90));
        cx.run_until_parked();
        assert_eq!(asked(&host), 1, "not yet two minutes");
        cx.executor().advance_clock(Duration::from_secs(60));
        cx.run_until_parked();
        assert_eq!(asked(&host), 2);

        panel.update_in(cx, |panel, window, cx| {
            workspace::dock::Panel::set_active(panel, false, window, cx);
        });
        cx.executor().advance_clock(Duration::from_secs(600));
        cx.run_until_parked();
        assert_eq!(asked(&host), 2, "a panel nobody sees asks nothing");
    }

    #[gpui::test]
    async fn nothing_is_shown_or_sent_before_anybody_signs_in(cx: &mut TestAppContext) {
        let (panel, host, cx) = shown_panel(false, cx).await;
        assert_eq!(asked(&host), 0);
        assert!(cx.debug_bounds("card-pull-request").is_none());

        *host.signed_in.borrow_mut() = true;
        cx.executor().advance_clock(Duration::from_secs(40));
        cx.run_until_parked();
        assert_eq!(asked(&host), 1, "found at the next look");
        panel.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
    }

    fn is_shown(panel: &Entity<BranchPanel>, cx: &mut VisualTestContext) -> bool {
        cx.run_until_parked();
        panel.update_in(cx, |panel, _, cx| {
            let id = panel.repos[0].id;
            panel
                .render_card_pull_request(0, id, Some("billing"), cx)
                .is_some()
        })
    }

    #[gpui::test]
    async fn what_was_learnt_is_forgotten_with_the_sign_in(cx: &mut TestAppContext) {
        let (panel, host, cx) = shown_panel(true, cx).await;
        assert!(is_shown(&panel, cx));

        *host.signed_in.borrow_mut() = false;
        cx.update(|_, cx| crate::pull_request_host::forget_pull_requests(cx));
        assert!(!is_shown(&panel, cx));

        *host.signed_in.borrow_mut() = true;
        panel.update_in(cx, |panel, window, cx| panel.ask_pull_requests(window, cx));
        assert!(is_shown(&panel, cx), "asked again, however lately it was");
        assert_eq!(asked(&host), 2);
    }

    #[gpui::test]
    async fn another_remote_has_pull_requests_of_its_own(cx: &mut TestAppContext) {
        let (panel, host, cx) = shown_panel(true, cx).await;
        assert!(is_shown(&panel, cx));
        let fs = panel.read_with(cx, |panel, cx| {
            let workspace = panel.workspace.upgrade().expect("the window is open");
            workspace.read(cx).project().read(cx).fs().as_fake()
        });
        fs.with_git_state("/repos/zode/.git".as_ref(), true, |state| {
            state
                .remotes
                .insert("origin".into(), "git@github.com:me/other.git".into());
        })
        .expect("the repository is there");
        assert!(!is_shown(&panel, cx), "nothing of the old remote");
        panel.update_in(cx, |panel, window, cx| panel.ask_pull_requests(window, cx));
        assert!(is_shown(&panel, cx));
        assert_eq!(asked(&host), 2);
    }

    #[gpui::test]
    async fn a_setting_turns_it_off(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
        });
        let (panel, host, cx) = shown_panel(false, cx).await;
        cx.update(|_, cx| {
            cx.update_global::<settings::SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings
                        .branch_panel
                        .get_or_insert_default()
                        .show_pull_requests = Some(false);
                });
            });
        });
        *host.signed_in.borrow_mut() = true;
        panel.update_in(cx, |panel, window, cx| panel.ask_pull_requests(window, cx));
        cx.run_until_parked();
        assert_eq!(asked(&host), 0);
    }

    #[gpui::test]
    async fn the_line_on_a_card_opens_the_pull_request(cx: &mut TestAppContext) {
        let (panel, host, cx) = shown_panel(true, cx).await;
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.upgrade())
            .expect("the window is open");
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_panel(panel.clone(), window, cx);
            workspace.open_panel::<BranchPanel>(window, cx);
        });
        cx.run_until_parked();

        let line = cx
            .debug_bounds("card-pull-request")
            .expect("the card shows the pull request");
        cx.simulate_click(line.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert_eq!(*host.opened.borrow(), [12]);
    }
}
