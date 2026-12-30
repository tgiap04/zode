//! Tests for the panel's rebuild discipline.
//!
//! The panel's whole performance story rests on one claim: a panel nobody is
//! looking at does no work. That is true *by construction* -- the rebuild lives
//! inside `render`, and a hidden panel is not rendered -- but construction is
//! not evidence. `rebuild_count` makes the claim falsifiable, and these tests
//! are what falsify it if someone later moves the rebuild to the event handler.

use gpui::{AppContext as _, TestAppContext, VisualTestContext};
use project::Project;
use settings::SettingsStore;
use workspace::dock::Panel as _;
use workspace::{AppState, Workspace};

use crate::branch_panel::panel::BranchPanel;

fn init_test(cx: &mut TestAppContext) -> std::sync::Arc<AppState> {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        // A database of this test's own. Without it `AppDatabase::global` falls
        // back to a process-wide static (`db.rs:85-86`), and since the checkout
        // record moved to one un-scoped key, every test in this binary would
        // then read and write the same row -- which is a flake, not a suite.
        cx.set_global(db::AppDatabase::test_new());
        let state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        crate::init(cx);
        state
    })
}

/// A panel over a project that really holds a repository, so `collect_repos`
/// has something to find.
///
/// The plain `panel` helper opens an empty project, which leaves the rebuild
/// with no repositories and nothing to say about how a repository is drawn.
pub(in crate::branch_panel) async fn panel_over_a_repo(
    cx: &mut TestAppContext,
) -> (gpui::Entity<BranchPanel>, &mut VisualTestContext) {
    init_test(cx);
    let fs = fs::FakeFs::new(cx.background_executor.clone());
    fs.insert_tree(
        "/repos/zode",
        serde_json::json!({
            ".git": {},
            "src": { "main.rs": "fn main() {}" },
        }),
    )
    .await;
    let project = Project::test(fs.clone(), ["/repos/zode".as_ref()], cx).await;
    let (workspace, cx) = cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        BranchPanel::new(workspace, window, cx)
    });
    (panel, cx)
}

async fn panel(cx: &mut TestAppContext) -> (gpui::Entity<BranchPanel>, &mut VisualTestContext) {
    let app_state = init_test(cx);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let (workspace, cx) = cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        BranchPanel::new(workspace, window, cx)
    });
    (panel, cx)
}

/// A panel that has never been shown must not have built anything, however many
/// git events arrived while it was hidden.
#[gpui::test]
async fn a_hidden_panel_does_not_rebuild(cx: &mut TestAppContext) {
    let (panel, cx) = panel(cx).await;

    panel.update(cx, |panel, cx| {
        assert!(!panel.is_active, "a fresh panel starts hidden");
        for _ in 0..20 {
            panel.mark_stale(cx);
        }
        assert_eq!(
            panel.rebuild_count, 0,
            "twenty events while hidden must cost zero rebuilds"
        );
        assert!(panel.rows.is_empty());
    });
}

/// Ports are scanned only while the panel is on screen: a hidden panel runs
/// no `lsof`, and hiding a shown one stops the scan it started.
#[gpui::test]
async fn ports_are_scanned_only_while_the_panel_is_shown(cx: &mut TestAppContext) {
    let (panel, cx) = panel(cx).await;

    panel.update_in(cx, |panel, _, cx| {
        panel.stale = true;
        panel.refresh_if_stale(cx);
        assert!(panel._ports_scan.is_none(), "a hidden panel does not scan");

        panel.is_active = true;
        panel.stale = true;
        panel.refresh_if_stale(cx);
        assert!(panel._ports_scan.is_some(), "a shown panel scans");
    });
    panel.update_in(cx, |panel, window, cx| {
        panel.set_active(false, window, cx);
        assert!(panel._ports_scan.is_none(), "hiding it stops the scan");
    });
}

/// A burst of events collapses into one rebuild rather than one each. This is
/// what keeps a `git fetch` that touches fifty refs from rebuilding the tree
/// fifty times.
#[gpui::test]
async fn a_burst_of_events_costs_one_rebuild(cx: &mut TestAppContext) {
    let (panel, cx) = panel(cx).await;

    panel.update_in(cx, |panel, window, cx| {
        panel.set_active(true, window, cx);
        for _ in 0..20 {
            panel.mark_stale(cx);
        }
        panel.refresh_if_stale(cx);
        assert_eq!(
            panel.rebuild_count, 1,
            "the stale flag is read once at render, not once per event"
        );
    });
}

/// Pressing reload must actually cause a rebuild, not merely schedule a git scan whose
/// result the panel then ignores.
///
/// What this does NOT cover: that `git worktree list` really re-ran. That half lives in
/// the store's keyed job queue, which is not observable from here, and the harness builds
/// a project with no repository at all -- so `refresh_all_repositories` iterates nothing.
/// The scan is asserted by reading `refresh_all_repositories`, not by this test; what is
/// asserted here is the panel half, which is the half that could silently regress if
/// someone dropped the `mark_stale` call believing the subscription would cover it.
#[gpui::test]
async fn reload_marks_the_tree_stale_so_the_next_frame_rebuilds(cx: &mut TestAppContext) {
    let (panel, cx) = panel(cx).await;

    panel.update_in(cx, |panel, window, cx| {
        panel.set_active(true, window, cx);
        panel.refresh_if_stale(cx);
        let before = panel.rebuild_count;

        panel.reload(cx);
        panel.refresh_if_stale(cx);
        assert_eq!(
            panel.rebuild_count,
            before + 1,
            "reload must rebuild the tree, not just poke git"
        );
    });
}

/// The spinner must settle. A reload that finds nothing changed emits no repository event
/// at all, so if the icon were keyed off `GitWorktreeListChanged` it would spin forever in
/// the commonest case -- which is why `reload` awaits the scan instead. This asserts the
/// far end of that: `reloading` goes back to false on its own.
#[gpui::test]
async fn the_reload_spinner_settles_when_the_scan_finishes(cx: &mut TestAppContext) {
    let (panel, cx) = panel(cx).await;

    panel.update_in(cx, |panel, window, cx| {
        panel.set_active(true, window, cx);
        panel.reload(cx);
        assert!(panel.reloading, "the icon spins as soon as it is pressed");
    });

    cx.run_until_parked();
    panel.update(cx, |panel, _| {
        assert!(
            panel.reloading,
            "a scan that finishes at once still leaves the spinner up long enough to be seen"
        );
    });

    cx.executor()
        .advance_clock(std::time::Duration::from_millis(600));
    cx.run_until_parked();

    panel.update(cx, |panel, _| {
        assert!(
            !panel.reloading,
            "the icon must settle once the scan is done, not spin forever"
        );
    });
}

/// Reload obeys the same rule as every other trigger here: a panel nobody is looking at
/// does no work. Pressing it cannot be the one path that rebuilds a hidden panel.
#[gpui::test]
async fn reload_on_a_hidden_panel_still_costs_nothing(cx: &mut TestAppContext) {
    let (panel, cx) = panel(cx).await;

    panel.update(cx, |panel, cx| {
        assert!(!panel.is_active, "a fresh panel starts hidden");
        // Also the no-repository path: this project has none, so reload must be a safe
        // no-op rather than a panic.
        for _ in 0..5 {
            panel.reload(cx);
        }
        assert_eq!(
            panel.rebuild_count, 0,
            "five reloads while hidden must cost zero rebuilds"
        );
    });
}

/// Rendering an unchanged panel repeatedly must not rebuild: the flag, not the
/// frame, decides.
#[gpui::test]
async fn rendering_an_unchanged_panel_rebuilds_nothing(cx: &mut TestAppContext) {
    let (panel, cx) = panel(cx).await;

    panel.update_in(cx, |panel, window, cx| {
        panel.set_active(true, window, cx);
        panel.refresh_if_stale(cx);
        let after_first = panel.rebuild_count;

        for _ in 0..5 {
            panel.refresh_if_stale(cx);
        }
        assert_eq!(
            panel.rebuild_count, after_first,
            "five more frames with nothing changed cost nothing"
        );
    });
}

/// Being shown again marks the tree stale, because events that arrived while
/// hidden were deliberately not acted on.
#[gpui::test]
async fn becoming_visible_schedules_exactly_one_rebuild(cx: &mut TestAppContext) {
    let (panel, cx) = panel(cx).await;

    panel.update_in(cx, |panel, window, cx| {
        panel.set_active(true, window, cx);
        panel.refresh_if_stale(cx);
        panel.set_active(false, window, cx);

        panel.mark_stale(cx);
        assert_eq!(panel.rebuild_count, 1, "still hidden, still no work");

        panel.set_active(true, window, cx);
        panel.refresh_if_stale(cx);
        assert_eq!(panel.rebuild_count, 2, "one rebuild on being shown again");
    });
}

/// Hiding the panel stops the agent-activity tick.
///
/// The tick is the one thing here that runs while the user does nothing, so it
/// has to answer to the same rule as everything else: a panel nobody is
/// looking at costs nothing. Nothing else would notice it leaking -- it fires
/// into an entity that is simply not being drawn -- which is exactly why it is
/// asserted rather than trusted.
#[gpui::test]
async fn hiding_the_panel_stops_the_activity_tick(cx: &mut TestAppContext) {
    let (panel, cx) = panel(cx).await;

    panel.update_in(cx, |panel, window, cx| {
        panel.set_active(true, window, cx);
        panel._activity_tick = Some(gpui::Task::ready(()));

        panel.set_active(false, window, cx);
        assert!(
            panel._activity_tick.is_none(),
            "a hidden panel must not keep asking to be redrawn"
        );
    });
}

/// With nothing live to watch, the tick is not started at all.
#[gpui::test]
async fn a_panel_with_no_live_agent_runs_no_tick(cx: &mut TestAppContext) {
    let (panel, cx) = panel(cx).await;

    panel.update_in(cx, |panel, window, cx| {
        panel.set_active(true, window, cx);
        panel.refresh_if_stale(cx);
        panel.track_agent_activity(cx);
        assert!(
            panel._activity_tick.is_none(),
            "finished transcripts have no mark that can change"
        );
    });
}

/// Opening an agent tab has to reach the panel.
///
/// It did not. The panel learned about agents only when something else
/// rebuilt it -- a git event, or switching checkouts, which throws the panel
/// away and builds a new one. So pressing New Agent on the rail or in the
/// editor added nothing visible, and the list appeared to "need" a switch away
/// and back. That was not a refresh; it was a different panel.
///
/// The tab here never starts a CLI -- there is no agent binary in a test -- and
/// it does not need to. What is asserted is that the tab's arrival reaches the
/// panel at all, which is the link that was missing.
#[gpui::test]
async fn opening_an_agent_tab_marks_the_panel_stale(cx: &mut TestAppContext) {
    let (panel, cx) = panel(cx).await;

    let workspace = panel.read_with(cx, |panel, _| panel.workspace.clone());

    panel.update_in(cx, |panel, window, cx| {
        panel.set_active(true, window, cx);
        panel.refresh_if_stale(cx);
        assert!(!panel.stale, "nothing has happened yet");
    });

    workspace
        .update_in(cx, |workspace, window, cx| {
            agent_ui::AgentView::open_tracked(
                workspace,
                project::CLAUDE_CODE_AGENT_ID,
                Default::default(),
                window,
                cx,
            );
        })
        .unwrap();
    cx.run_until_parked();

    panel.read_with(cx, |panel, _| {
        assert!(
            panel.stale,
            "a new agent tab must reach the panel without a checkout switch"
        );
    });
}

/// Opening a file must not.
///
/// The same subscription sees every item this workspace opens, and rebuilding
/// the tree on each one would undo the panel's whole rebuild discipline for
/// events that cannot change what it shows.
#[gpui::test]
async fn opening_an_ordinary_item_does_not(cx: &mut TestAppContext) {
    let (panel, cx) = panel(cx).await;

    let workspace = panel.read_with(cx, |panel, _| panel.workspace.clone());

    panel.update_in(cx, |panel, window, cx| {
        panel.set_active(true, window, cx);
        panel.refresh_if_stale(cx);
    });

    workspace
        .update_in(cx, |workspace, window, cx| {
            let editor = cx.new(|cx| editor::Editor::single_line(window, cx));
            workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
        })
        .unwrap();
    cx.run_until_parked();

    panel.read_with(cx, |panel, _| {
        assert!(
            !panel.stale,
            "opening a file is not news to the branch panel"
        );
    });
}

/// Restoring the expanded sections from the shared record must be a one-shot
/// per repository, and the record itself must be the same one every panel and
/// every restart reads.
///
/// It was not: under the old two-set design the stored entries were
/// re-applied on every rebuild, and since collapsing a row *is* a rebuild, any
/// section that was open when the panel was last saved sprang straight back
/// open. With `CheckoutViewState` there is one path-keyed set behind every
/// panel, so there is nothing left to re-apply -- `toggle` removes the key
/// from the only set that exists.
mod restoring_expansion {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use project::git_store::RepositoryId;

    use crate::branch_panel::checkout_state::CheckoutViewState;
    use crate::branch_panel::state::{BRANCH_PANEL_KEY, SerializedBranchPanel, StoredKey};
    use crate::branch_panel::tree::{RepoData, RowKey};

    use super::panel;
    use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};

    use crate::branch_panel::panel::BranchPanel;

    const REPO_PATH: &str = "/repos/zode";

    /// **T7.** `BranchPanel::load` is the only path production ever takes, and
    /// until now nothing exercised it — every other test builds the panel with
    /// `BranchPanel::new` and steps straight over the legacy-seed ordering.
    ///
    /// The ordering is the part that can silently invert: `seed_from_legacy`
    /// no-ops once a shared record was found, but that flag is only correct
    /// after the shared read has finished. Offer the legacy blob too early and
    /// a record from a previous layout overwrites the one this build wrote.
    #[gpui::test]
    async fn load_lets_the_shared_record_win_over_a_legacy_one(cx: &mut TestAppContext) {
        super::init_test(cx);
        let fs = fs::FakeFs::new(cx.background_executor.clone());
        let project = project::Project::test(fs, [], cx).await;
        let window =
            cx.add_window(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));

        let shared = StoredKey::WorktreeAgents(REPO_PATH.to_string(), "/repos/zode/shared".into());
        let stale = StoredKey::WorktreeAgents(REPO_PATH.to_string(), "/repos/zode/stale".into());

        // A shared record on disk, as this build would have written it.
        let record = SerializedBranchPanel {
            expanded: [shared.clone()].into_iter().collect(),
            ..Default::default()
        };
        let value = serde_json::to_string(&record).expect("the record must serialise");
        cx.update(|cx| db::kvp::KeyValueStore::global(cx))
            .write_kvp(BRANCH_PANEL_KEY.to_string(), value)
            .await
            .expect("seeding the shared record must succeed");

        let panel = window
            .update(cx, |multi, window, cx| {
                let weak = multi.workspace().downgrade();
                cx.spawn_in(window, async move |_, cx| {
                    BranchPanel::load(weak, cx.clone()).await
                })
            })
            .expect("the window must still be open")
            .await
            .expect("the panel must load");

        let state: Entity<CheckoutViewState> =
            panel.read_with(cx, |panel, _| panel.checkout_state.clone());
        state.read_with(cx, |state: &CheckoutViewState, _| {
            assert!(
                state.is_open(&shared),
                "the shared record must be the one that came back -- if this fails, \
                 `load` is not reading the un-scoped key at all"
            );
            assert!(
                !state.is_open(&stale),
                "and a legacy record must not be seeded over it"
            );
        });
    }

    /// A second `BranchPanel` over the same workspace `panel_a` is already on.
    ///
    /// Built rather than opening a second window through `panel(cx)` again:
    /// that helper reruns `init_test`, which resets globals (the settings
    /// store, `AppState`, `crate::init`) that must run exactly once per test.
    /// Two panels sharing one `CheckoutViewState` is the property under test,
    /// and `BranchPanel::new` gets that from the global unconditionally --
    /// sharing the workspace too is incidental, not what T1/T6 assert.
    fn second_panel_over_the_same_workspace(
        panel_a: &Entity<BranchPanel>,
        cx: &mut VisualTestContext,
    ) -> Entity<BranchPanel> {
        let workspace = panel_a
            .read_with(cx, |panel, _| panel.workspace.clone())
            .upgrade()
            .expect("the first panel's workspace is still alive");
        workspace.update_in(cx, |workspace, window, cx| {
            BranchPanel::new(workspace, window, cx)
        })
    }

    fn repo_data(id: RepositoryId) -> RepoData {
        RepoData {
            local_branches: Vec::new(),
            branch_agents: Default::default(),
            id,
            path: Arc::from(PathBuf::from(REPO_PATH).as_path()),
            anchor: Arc::from(PathBuf::from(REPO_PATH).as_path()),
            name: "zode".into(),
            current_branch: Some("develop".into()),
            branches: Vec::new(),
            worktrees: Arc::from([]),
            agents: Default::default(),
        }
    }

    /// A repository nobody has closed is open, and a checkout's agents stay
    /// shut until somebody asks for them.
    ///
    /// The two rows go opposite ways round on purpose. Closing a repository
    /// hides every checkout under it, so "closed unless recorded otherwise"
    /// meant a worktree you had just made, a project you had just opened, or a
    /// fresh machine all arrived at a panel listing nothing at all.
    #[gpui::test]
    async fn a_repository_nobody_has_closed_is_open(cx: &mut TestAppContext) {
        let (panel, cx) = panel(cx).await;
        let id = RepositoryId(1);
        let checkout = Arc::from(Path::new("/repos/zode/wt"));

        panel.update(cx, |panel, cx| {
            panel.repos = vec![repo_data(id)];

            assert!(
                panel.row_is_open(&RowKey::Repo(id), cx),
                "a repository with nothing recorded against it must draw open"
            );
            assert!(
                !panel.row_is_open(&RowKey::WorktreeAgents(id, checkout), cx),
                "a checkout's agents must still stay shut until asked for"
            );
        });
    }

    /// **T1.** A second panel over the same checkout -- a different
    /// `RepositoryId`, the same path -- must see what the first one opened.
    ///
    /// Both panels stand in the *same* checkout here, which is only half of
    /// what a switch produces: the second workspace is opened at the checkout
    /// it switched to, so its repository reports a different path as well.
    /// That half is
    /// `an_agent_list_opened_in_one_checkout_is_still_open_from_another`, and
    /// it stayed broken for as long as this test was the only one, because
    /// two panels standing in the same place agree on the key whether or not
    /// the key is the right one.
    ///
    /// Falsifiable today by the two-set design this replaces: each panel held
    /// its own `expanded: HashSet<RowKey>`, keyed by the session-local id, and
    /// even the persisted half was read from a workspace-scoped KVP key, so a
    /// second panel over the same path had nothing in common with the first
    /// at all. `CheckoutViewState` is one process-global entity, so there is
    /// only one record for both panels to read.
    #[gpui::test]
    async fn a_second_panel_sees_what_the_first_opened(cx: &mut TestAppContext) {
        let (panel_a, cx) = panel(cx).await;
        let panel_b = second_panel_over_the_same_workspace(&panel_a, cx);

        let id_a = RepositoryId(1);
        let id_b = RepositoryId(2);
        let checkout: Arc<Path> = Arc::from(Path::new("/repos/zode/wt"));

        panel_a.update(cx, |panel, _| panel.repos = vec![repo_data(id_a)]);
        panel_b.update(cx, |panel, _| panel.repos = vec![repo_data(id_b)]);

        panel_a.update(cx, |panel, cx| {
            panel.toggle_row(RowKey::WorktreeAgents(id_a, Arc::clone(&checkout)), cx);
        });

        panel_b.read_with(cx, |panel, cx| {
            assert!(
                panel.row_is_open(&RowKey::WorktreeAgents(id_b, Arc::clone(&checkout)), cx),
                "a second panel over the same checkout, under a different \
                 RepositoryId, must see what the first one opened"
            );
        });
    }

    /// The same repository as `repo_data`, seen from one of its linked
    /// worktrees rather than from its original checkout.
    ///
    /// That is what the workspace on the far side of a checkout switch holds:
    /// a fresh `RepositoryId`, `work_directory_abs_path` naming the checkout it
    /// was opened at, and `original_repo_abs_path` still naming the repository
    /// (`git_store.rs`, where `is_main_worktree` is exactly the comparison of
    /// the two).
    fn repo_data_standing_in(id: RepositoryId, checkout: &str) -> RepoData {
        RepoData {
            local_branches: Vec::new(),
            branch_agents: Default::default(),
            path: Arc::from(Path::new(checkout)),
            ..repo_data(id)
        }
    }

    /// The defect the reader reported: they open a checkout's agent list, switch
    /// to another checkout, and find it closed again.
    ///
    /// The record was keyed by `work_directory_abs_path` -- the checkout the
    /// panel is open at -- so every row re-keyed itself the moment the reader
    /// switched, and nothing written on one side could be found from the other.
    /// Keying by the repository's anchor is what makes the question the same
    /// question from both.
    #[gpui::test]
    async fn an_agent_list_opened_in_one_checkout_is_still_open_from_another(
        cx: &mut TestAppContext,
    ) {
        let (panel_a, cx) = panel(cx).await;
        let panel_b = second_panel_over_the_same_workspace(&panel_a, cx);

        let id_a = RepositoryId(1);
        let id_b = RepositoryId(2);
        let opened: Arc<Path> = Arc::from(Path::new("/repos/zode/wt-a"));

        panel_a.update(cx, |panel, _| {
            panel.repos = vec![repo_data_standing_in(id_a, "/repos/zode/wt-a")];
        });
        panel_a.update(cx, |panel, cx| {
            panel.toggle_row(RowKey::WorktreeAgents(id_a, Arc::clone(&opened)), cx);
        });
        panel_a.read_with(cx, |panel, cx| {
            assert!(
                panel.row_is_open(&RowKey::WorktreeAgents(id_a, Arc::clone(&opened)), cx),
                "the list must be open where the reader opened it -- without this                  the assertion below could pass on a record that holds nothing"
            );
        });

        // The switch: a second workspace over the same repository, open at a
        // different checkout.
        panel_b.update(cx, |panel, _| {
            panel.repos = vec![repo_data_standing_in(id_b, "/repos/zode/wt-b")];
        });

        panel_b.read_with(cx, |panel, cx| {
            assert!(
                panel.row_is_open(&RowKey::WorktreeAgents(id_b, Arc::clone(&opened)), cx),
                "an agent list opened while standing in one checkout must still                  be open after switching to another"
            );
        });
    }

    /// The same property for the other polarity. A repository the reader closed
    /// stays closed across a switch -- and, more to the point, one they never
    /// closed does not come back closed because some other checkout's namespace
    /// happened to hold an entry for it.
    #[gpui::test]
    async fn a_repository_closed_in_one_checkout_is_closed_from_another(cx: &mut TestAppContext) {
        let (panel_a, cx) = panel(cx).await;
        let panel_b = second_panel_over_the_same_workspace(&panel_a, cx);

        let id_a = RepositoryId(1);
        let id_b = RepositoryId(2);

        panel_a.update(cx, |panel, _| {
            panel.repos = vec![repo_data_standing_in(id_a, "/repos/zode/wt-a")];
        });
        panel_b.update(cx, |panel, _| {
            panel.repos = vec![repo_data_standing_in(id_b, "/repos/zode/wt-b")];
        });

        panel_b.read_with(cx, |panel, cx| {
            assert!(
                panel.row_is_open(&RowKey::Repo(id_b), cx),
                "nothing has been closed yet, so the repository draws open"
            );
        });

        panel_a.update(cx, |panel, cx| panel.toggle_row(RowKey::Repo(id_a), cx));

        panel_b.read_with(cx, |panel, cx| {
            assert!(
                !panel.row_is_open(&RowKey::Repo(id_b), cx),
                "closing a repository in one checkout must close it in the others"
            );
        });
    }

    /// A blob from before repositories recorded their closure lists the ones
    /// that were open. Those entries govern nothing now: `is_open` for a
    /// `Repo` key never consults `expanded`, only `collapsed` -- a fact
    /// pinned directly in `checkout_state`'s own
    /// `a_stray_repo_entry_in_legacy_expanded_is_dropped`. This is the
    /// panel-level half: it must still draw open with such an entry seeded.
    #[gpui::test]
    async fn a_repository_entry_from_the_old_format_is_not_kept(cx: &mut TestAppContext) {
        let (panel, cx) = panel(cx).await;
        let id = RepositoryId(1);

        let state = panel.read_with(cx, |panel, _| panel.checkout_state.clone());
        state.update(cx, |state, cx| {
            state.seed_from_legacy(
                crate::branch_panel::state::SerializedBranchPanel {
                    expanded: [StoredKey::Repo(REPO_PATH.to_string())]
                        .into_iter()
                        .collect(),
                    collapsed: Default::default(),
                    pinned: Vec::new(),
                    order: Vec::new(),
                },
                cx,
            );
        });

        panel.update(cx, |panel, cx| {
            panel.repos = vec![repo_data(id)];
            assert!(
                panel.row_is_open(&RowKey::Repo(id), cx),
                "a repository entry stray in the opened set must not close it -- \
                 dropping it leaves the repository at its default, which is open"
            );
        });
    }

    /// Closing a repository is remembered, and survives the restore.
    #[gpui::test]
    async fn a_repository_the_reader_closed_stays_closed(cx: &mut TestAppContext) {
        let (panel, cx) = panel(cx).await;
        let id = RepositoryId(1);
        let key = RowKey::Repo(id);

        panel.update(cx, |panel, cx| {
            panel.repos = vec![repo_data(id)];

            panel.toggle_row(key.clone(), cx);
            assert!(
                !panel.row_is_open(&key, cx),
                "the gesture has to close a repository that was open"
            );

            panel.toggle_row(key.clone(), cx);
            assert!(
                panel.row_is_open(&key, cx),
                "and open it again, rather than the set filling up one way"
            );

            panel.toggle_row(key.clone(), cx);
            assert!(
                !panel.row_is_open(&key, cx),
                "closed once more, ready for the restore below"
            );
        });

        // What a restart hands back: a brand new `CheckoutViewState`, reading
        // the same on-disk record rather than the cached global -- the half a
        // single, un-consumed set makes possible. `panel` is left alive on
        // purpose: the point is that *this* reader, which never touched the
        // toggle above, still gets the closed answer. The write is throttled
        // 500ms behind the toggle, so the clock has to be advanced before a
        // fresh reader can see it land.
        cx.background_executor
            .advance_clock(Duration::from_millis(600));
        cx.run_until_parked();

        let fresh = cx.new(|_| CheckoutViewState::new());
        fresh.update(cx, |state, cx| state.load(cx)).await;
        fresh.read_with(cx, |state, _| {
            assert!(
                !state.is_open(&StoredKey::Repo(REPO_PATH.to_string())),
                "a repository the reader closed must come back closed on a fresh read"
            );
        });
    }

    /// **T2.** A restored-open row can be closed, and the closure survives
    /// both a rebuild *and* a completely independent read of the record --
    /// the guarantee the old consume-on-adopt trick protected by mutating a
    /// copy of `stored_expanded` on every build (see
    /// `lifecycle.rs:349-357`'s doc, before this phase, for the reasoning).
    ///
    /// With one path-keyed set there is nothing left to consume: `toggle`
    /// removes the key from the only set that exists, the next rebuild asks
    /// that same set, and the next reader off disk gets the same set too. If
    /// a second set is ever reintroduced, this is where it would show: the
    /// live toggle would land in the new set while the persisted copy still
    /// said open, and the fresh reader below would get the stale answer.
    #[gpui::test]
    async fn a_restored_open_row_can_be_closed_and_stays_closed(cx: &mut TestAppContext) {
        let (panel, cx) = panel(cx).await;
        let id = RepositoryId(1);
        let checkout: Arc<Path> = Arc::from(Path::new("/repos/zode/wt"));
        let key = RowKey::WorktreeAgents(id, Arc::clone(&checkout));
        let stored = StoredKey::WorktreeAgents(REPO_PATH.to_string(), "/repos/zode/wt".to_string());

        // Seeded open, the way a restart would find it.
        let state = panel.read_with(cx, |panel, _| panel.checkout_state.clone());
        state.update(cx, |state, cx| state.toggle(stored.clone(), cx));

        // Prove the record is genuinely reaching disk BEFORE trusting what its
        // absence means further down. `is_open` answers `false` for an agent
        // list that was never recorded just as readily as for one that was
        // recorded closed -- so the closing assertion at the end of this test
        // passes just as well against a `toggle` that writes nothing at all.
        // This positive read is the half that can tell those apart.
        cx.background_executor
            .advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        let seeded = cx.new(|_| CheckoutViewState::new());
        seeded.update(cx, |state, cx| state.load(cx)).await;
        seeded.read_with(cx, |state, _| {
            assert!(
                state.is_open(&stored),
                "the open state must survive a fresh read, or nothing below \
                 this line is measuring persistence at all"
            );
        });

        panel.update(cx, |panel, cx| {
            panel.repos = vec![repo_data(id)];
            assert!(
                panel.row_is_open(&key, cx),
                "seeded open must draw open on the first build after a restore"
            );

            panel.toggle_row(key.clone(), cx);
            assert!(!panel.row_is_open(&key, cx), "the gesture has to close it");

            // Rebuild: the old bug re-adopted the stored entry on every
            // rebuild, and since closing a row is itself a rebuild, the row
            // reopened the instant it closed.
            panel.repos = vec![repo_data(id)];
            assert!(
                !panel.row_is_open(&key, cx),
                "a rebuild must not reopen what was just closed"
            );
        });

        // The write is throttled 500ms behind the toggle; let it land before
        // a fresh reader asks for the record.
        cx.background_executor
            .advance_clock(Duration::from_millis(600));
        cx.run_until_parked();

        let fresh = cx.new(|_| CheckoutViewState::new());
        fresh.update(cx, |state, cx| state.load(cx)).await;
        fresh.read_with(cx, |state, _| {
            assert!(
                !state.is_open(&stored),
                "a fresh, independent read of the record must still show it closed -- \
                 this is the half a second set would fail"
            );
        });
    }

    #[gpui::test]
    async fn a_collapsed_section_stays_collapsed(cx: &mut TestAppContext) {
        let (panel, cx) = panel(cx).await;
        let id = RepositoryId(1);
        let checkout = Arc::from(Path::new("/repos/zode/wt"));
        let key = RowKey::WorktreeAgents(id, Arc::clone(&checkout));

        let state = panel.read_with(cx, |panel, _| panel.checkout_state.clone());
        state.update(cx, |state, cx| {
            state.toggle(
                StoredKey::WorktreeAgents(REPO_PATH.to_string(), "/repos/zode/wt".to_string()),
                cx,
            );
        });

        panel.update(cx, |panel, cx| {
            panel.repos = vec![repo_data(id)];
            assert!(
                panel.row_is_open(&key, cx),
                "a stored checkout must open on the first build after it is restored"
            );

            panel.toggle_row(key.clone(), cx);
            assert!(
                !panel.row_is_open(&key, cx),
                "a card the user closed must not be reopened by the restored state"
            );
        });
    }

    /// **T6.** A pin set in one panel is visible in another -- the deliberate
    /// scope decision recorded as R5 in phase 2's plan: one record, one key,
    /// one write path, made falsifiable rather than assumed.
    #[gpui::test]
    async fn a_pin_set_in_one_panel_is_visible_in_another(cx: &mut TestAppContext) {
        let (panel_a, cx) = panel(cx).await;
        let panel_b = second_panel_over_the_same_workspace(&panel_a, cx);
        let path = PathBuf::from("/repos/zode/wt");

        panel_a.update(cx, |panel, cx| panel.toggle_pinned(&path, cx));

        panel_b.read_with(cx, |panel, cx| {
            assert!(
                panel.pinned(cx).contains(&path),
                "a pin set through one panel must be visible through another -- \
                 they share the one record"
            );
        });
    }
}

/// An open row shows what its tab is called *now*, not what it was called when
/// the tree was built.
///
/// The row stores a label at build time and a rename rebuilds nothing, so the
/// stored copy goes stale the moment the user commits one. Built with a
/// deliberately wrong stored label: if the accessor ever goes back to reading
/// it, this says so immediately.
#[gpui::test]
async fn an_open_rows_label_follows_its_tab(cx: &mut TestAppContext) {
    use crate::branch_panel::tree::AgentEntry;

    let (panel, cx) = panel(cx).await;
    let workspace = panel.read_with(cx, |panel, _| panel.workspace.clone());

    workspace
        .update_in(cx, |workspace, window, cx| {
            agent_ui::AgentView::open_tracked(
                workspace,
                project::CLAUDE_CODE_AGENT_ID,
                Default::default(),
                window,
                cx,
            );
        })
        .unwrap();
    cx.run_until_parked();

    let view = workspace
        .read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<agent_ui::AgentView>(cx)
                .next()
                .expect("the agent tab just opened")
        })
        .unwrap();
    let live = view.read_with(cx, |view, _| view.tab_label());

    let entry = AgentEntry::Open {
        label: "what it was called an hour ago".into(),
        agent: project::CLAUDE_CODE_AGENT_ID.into(),
        view: view.downgrade(),
        details: Default::default(),
    };

    cx.update(|_, cx| {
        assert_eq!(
            entry.label(cx),
            live,
            "the row must read the tab, not the copy taken when it was built"
        );
        assert_eq!(
            entry.stored_label().as_ref(),
            "what it was called an hour ago",
            "and the build-time copy is still there as the fallback"
        );
    });
}

/// Renaming a tab has to redraw the panel even when its agent has already
/// exited.
///
/// The 250ms activity tick carries the live case, but it stops as soon as no
/// listed agent is running -- so without a listener a tab renamed after its
/// agent finished kept its old name until something unrelated rebuilt the
/// panel. `UpdateTab` is the event a rename emits; this raises exactly that.
#[gpui::test]
async fn renaming_an_agent_tab_redraws_the_panel(cx: &mut TestAppContext) {
    let (panel, cx) = panel(cx).await;
    let workspace = panel.read_with(cx, |panel, _| panel.workspace.clone());

    workspace
        .update_in(cx, |workspace, window, cx| {
            agent_ui::AgentView::open_tracked(
                workspace,
                project::CLAUDE_CODE_AGENT_ID,
                Default::default(),
                window,
                cx,
            );
        })
        .unwrap();
    cx.run_until_parked();

    // Active and rebuilt: that is when the panel picks up its listeners.
    panel.update_in(cx, |panel, window, cx| {
        panel.set_active(true, window, cx);
        panel.refresh_if_stale(cx);
    });
    cx.run_until_parked();
    panel.read_with(cx, |panel, _| {
        assert_eq!(
            panel._agent_tab_names.len(),
            1,
            "the panel must be listening to the one open agent tab"
        );
    });

    let redraws = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let _watcher = cx.new(|cx| {
        let redraws = redraws.clone();
        vec![
            cx.observe(&panel, move |_: &mut Vec<gpui::Subscription>, _, _| {
                redraws.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }),
        ]
    });

    let view = workspace
        .read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<agent_ui::AgentView>(cx)
                .next()
                .expect("the agent tab is open")
        })
        .unwrap();
    view.update(cx, |_, cx| {
        cx.emit(agent_ui::AgentViewEvent::UpdateTab);
    });
    cx.run_until_parked();

    assert!(
        redraws.load(std::sync::atomic::Ordering::SeqCst) > 0,
        "a renamed tab must wake the panel that names it"
    );
}

/// The complaint itself, end to end: a workspace with nothing recorded against
/// it draws its repository open, so the checkouts under it are on screen.
///
/// The tests above pin `row_is_open` and the restore in isolation. This one
/// goes through the real rebuild -- `collect_repos` off the git store, then
/// `build_rows` -- which is where the bug actually lived.
#[gpui::test]
async fn a_workspace_with_nothing_recorded_lists_its_checkouts(cx: &mut TestAppContext) {
    use crate::branch_panel::tree::TreeRow;

    let (panel, cx) = panel_over_a_repo(cx).await;
    cx.run_until_parked();

    let repo_rows = panel.update(cx, |panel, cx| {
        panel.stale = true;
        panel.refresh_if_stale(cx);
        panel
            .rows
            .iter()
            .filter_map(|row| match row {
                TreeRow::Repo { expanded, .. } => Some(*expanded),
                _ => None,
            })
            .collect::<Vec<_>>()
    });

    // Guards against the test passing by finding nothing to check: an empty
    // row list would satisfy "no closed repository" without proving anything.
    assert!(
        !repo_rows.is_empty(),
        "the harness must give the rebuild a repository to draw, or this proves nothing"
    );
    assert!(
        repo_rows.iter().all(|expanded| *expanded),
        "a repository nobody has closed must be drawn open, so its checkouts show"
    );
}

/// Rows drop their tooltip while one of this panel's menus is open, because
/// GPUI paints tooltips after every deferred draw and a menu is a deferred
/// draw — so a row's tooltip lands on top of the menu that row just opened.
/// `menu_is_open` is the whole of that suppression, which makes its lifecycle
/// load-bearing: leave it stuck on and every tooltip in the panel disappears
/// for good; leave it stuck off and the menu goes back under the tooltip.
///
/// What this does NOT prove is that no tooltip is painted — `tooltip_requests`
/// is `pub(crate)` to `gpui`, so no crate outside it can observe one. The
/// painting order was read from the source (`gpui/src/window.rs:2552` then
/// `:2559`) and the suppression itself is structural.
#[gpui::test]
async fn a_menu_suppresses_tooltips_only_while_it_is_open(cx: &mut TestAppContext) {
    let (panel, cx) = panel(cx).await;

    panel.update(cx, |panel, _| {
        assert!(
            !panel.menu_is_open(),
            "a panel with no menu must not be suppressing tooltips"
        );
    });

    let menu = panel.update_in(cx, |panel, window, cx| {
        let menu = ui::ContextMenu::build(window, cx, |menu, _, _| menu);
        panel.open_context_menu(menu.clone(), gpui::Point::default(), window, cx);
        menu
    });
    panel.update(cx, |panel, _| {
        assert!(
            panel.menu_is_open(),
            "an open menu must suppress the row tooltips that would cover it"
        );
    });

    // Dismissal runs through the subscription `open_context_menu` registered;
    // if that ever stops clearing the field, tooltips never come back.
    menu.update(cx, |_, cx| cx.emit(gpui::DismissEvent));
    cx.run_until_parked();
    panel.update(cx, |panel, _| {
        assert!(
            !panel.menu_is_open(),
            "a dismissed menu must hand the tooltips back"
        );
    });
}

/// Tests for `hold_known_agents` -- Defect 2: a checkout's agent list blinking
/// empty for a moment that says nothing about the checkout itself.
///
/// T16 and T20 drive the real workspace (an actual agent tab, actually
/// closed), because that is the case the phase exists for and the one whose
/// timing (`is_scanning()` already true the instant the tab closes) is worth
/// exercising for real. T17-T19 build `RepoData` fixtures directly and call
/// `hold_known_agents` on them, the same way `restoring_expansion` above
/// builds `RepoData` fixtures for `toggle_row`/`row_is_open` -- what is under
/// test there is the three-case rule and the eviction pass, not `collect_repos`
/// or the workspace, and driving those from hand-built input keeps each test
/// pinned to exactly the transition it names instead of however the test's own
/// git/session-store setup happens to shake out.
mod hold_known_agents {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::SystemTime;

    use git::repository::Worktree as GitWorktree;
    use gpui::{TestAppContext, VisualTestContext};
    use project::git_store::RepositoryId;
    use workspace::dock::Panel as _;

    use crate::branch_panel::panel::BranchPanel;
    use crate::branch_panel::tree::{AgentEntry, RepoData, RowKey, TreeRow};

    use super::{panel, panel_over_a_repo};

    const REPO_PATH: &str = "/repos/zode";

    fn worktree(path: &str) -> GitWorktree {
        GitWorktree {
            path: PathBuf::from(path),
            ref_name: Some("refs/heads/main".into()),
            sha: "abc123".into(),
            is_main: path == REPO_PATH,
            is_bare: false,
            is_prunable: false,
        }
    }

    fn agent_entry(label: &str) -> AgentEntry {
        AgentEntry::Past {
            label: label.to_string().into(),
            agent: "claude-acp".into(),
            id: Arc::from(label),
            updated_at: SystemTime::UNIX_EPOCH,
            details: Default::default(),
        }
    }

    fn entry_label(entry: &AgentEntry) -> String {
        match entry {
            AgentEntry::Past { label, .. } | AgentEntry::Open { label, .. } => label.to_string(),
        }
    }

    fn repo_data(id: RepositoryId, worktrees: Vec<GitWorktree>) -> RepoData {
        repo_data_at(id, REPO_PATH, worktrees)
    }

    /// A second repository, so a test can say something about one project that
    /// is not also true of every project at once.
    fn repo_data_at(id: RepositoryId, path: &str, worktrees: Vec<GitWorktree>) -> RepoData {
        RepoData {
            local_branches: Vec::new(),
            branch_agents: Default::default(),
            id,
            path: Arc::from(Path::new(path)),
            anchor: Arc::from(Path::new(path)),
            name: path.rsplit('/').next().unwrap_or(path).to_string().into(),
            current_branch: Some("main".into()),
            branches: Vec::new(),
            agents: Default::default(),
            worktrees: Arc::from(worktrees),
        }
    }

    /// The one checkout row the fixtures above (and `panel_over_a_repo`) put
    /// on screen, resolved from a live panel's actual rows -- the same shape
    /// `tree::tests`' own `agents_of` reads, but off a rendered panel instead
    /// of a hand-built one.
    fn agents_of(panel: &BranchPanel) -> (Arc<[AgentEntry]>, bool) {
        panel
            .rows
            .iter()
            .find_map(|row| match row {
                TreeRow::Worktree {
                    agents, expanded, ..
                } => Some((agents.clone(), *expanded)),
                _ => None,
            })
            .expect("the one checkout under test is listed")
    }

    /// The same question as `agents_of`, for T17-T19's hand-built fixtures:
    /// those tests call `hold_known_agents` directly and never run
    /// `build_rows`, so `panel.rows` stays empty and the answer has to come
    /// from `panel.repos` -- the exact map `hold_known_agents` writes to --
    /// instead.
    fn agents_in_repos(panel: &BranchPanel, path: &Path) -> Arc<[AgentEntry]> {
        panel.repos[0]
            .agents
            .get(path)
            .cloned()
            .unwrap_or_else(|| Arc::from([]))
    }

    /// Opens an agent tab against `panel_over_a_repo`'s own checkout and
    /// rebuilds so the row shows it as an open tab. The session store is
    /// created and its initial sweep already settled by the time this
    /// returns -- the state a real `render` would have reached before any tab
    /// could close.
    async fn panel_with_open_agent_tab(
        cx: &mut TestAppContext,
    ) -> (
        gpui::Entity<BranchPanel>,
        gpui::Entity<workspace::pane::Pane>,
        gpui::EntityId,
        &mut VisualTestContext,
    ) {
        let (panel, cx) = panel_over_a_repo(cx).await;
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.clone())
            .upgrade()
            .expect("workspace still alive");

        panel.update_in(cx, |panel, window, cx| {
            panel.set_active(true, window, cx);
            panel.ensure_session_store(cx);
        });
        cx.run_until_parked();
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));

        workspace.update_in(cx, |workspace, window, cx| {
            agent_ui::AgentView::open_tracked(
                workspace,
                project::CLAUDE_CODE_AGENT_ID,
                Default::default(),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));

        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
        let item_id = pane.read_with(cx, |pane, _| {
            pane.items()
                .next()
                .expect("the agent tab was just opened")
                .item_id()
        });

        (panel, pane, item_id, cx)
    }

    /// **T16.** The control survives the gap: an agent tab's session is not on
    /// disk the instant its tab closes, so without the hold the very next
    /// rebuild finds nothing for that checkout at all.
    ///
    /// Fails against `HEAD` today: `agents_by_checkout` returns nothing for
    /// the closed tab's path once no source is holding it, `tree/build.rs:79`
    /// sets `expanded: false` because `has_agents` is false, and
    /// `render_tree/agent.rs:31` (`render_agents`) returns `None` -- the
    /// checkout's agent list, and its disclosure control, disappears rather
    /// than reading as closed.
    #[gpui::test]
    async fn the_control_survives_the_gap(cx: &mut TestAppContext) {
        let (panel, pane, item_id, cx) = panel_with_open_agent_tab(cx).await;

        let (before, _) = panel.read_with(cx, |panel, _| agents_of(panel));
        assert_eq!(before.len(), 1, "the open tab is listed before it closes");

        pane.update_in(cx, |pane, window, cx| {
            pane.remove_item(item_id, true, true, window, cx);
        });
        // Deliberately not parked yet, the same reason T12 in `data.rs` is
        // not: `observe_agent_tabs` asks the session index to resweep on this
        // close, and the window this test exists to catch is the one between
        // that resweep starting and it landing. Parking first would let the
        // sweep of an index that never had this session on disk settle before
        // the rebuild below ever saw it in flight.
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));

        panel.read_with(cx, |panel, cx| {
            assert!(
                panel
                    .session_store
                    .as_ref()
                    .expect("ensure_session_store already ran")
                    .read(cx)
                    .is_scanning(),
                "the resweep must still be in flight, or this is not testing the hold at all"
            );
        });

        let (after, _) = panel.read_with(cx, |panel, _| agents_of(panel));
        assert_eq!(
            after.len(),
            1,
            "a sweep in flight must not be believed when it says nothing"
        );

        cx.run_until_parked();
    }

    /// **T20.** The expanded flag still follows the held list: a row the
    /// reader opened must not draw closed just because its source blinked.
    ///
    /// Fails against `HEAD` for the same reason as T16: with the list empty,
    /// `has_agents` in `tree/build.rs:74` is false, so
    /// `expanded: has_agents && expanded(..)` is false whatever
    /// `CheckoutViewState` recorded.
    #[gpui::test]
    async fn the_expanded_flag_still_follows_the_held_list(cx: &mut TestAppContext) {
        let (panel, pane, item_id, cx) = panel_with_open_agent_tab(cx).await;

        let key = panel.read_with(cx, |panel, _| {
            let repo = &panel.repos[0];
            RowKey::WorktreeAgents(repo.id, Arc::from(repo.worktrees[0].path.as_path()))
        });
        panel.update(cx, |panel, cx| panel.toggle_row(key, cx));
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));

        let (_, expanded_before) = panel.read_with(cx, |panel, _| agents_of(panel));
        assert!(expanded_before, "the row was just opened");

        pane.update_in(cx, |pane, window, cx| {
            pane.remove_item(item_id, true, true, window, cx);
        });
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));

        let (agents, expanded) = panel.read_with(cx, |panel, _| agents_of(panel));
        assert_eq!(
            agents.len(),
            1,
            "the held list must still be there for the row to draw open over"
        );
        assert!(
            expanded,
            "a row the reader opened must not close just because the source blinked"
        );

        cx.run_until_parked();
    }

    /// **T17.** A checkout that genuinely has nothing keeps nothing -- the
    /// counterweight that stops T16's fix from holding forever.
    ///
    /// Seeds a real hold (a rebuild that actually saw an agent), then rebuilds
    /// twice more with nothing to show and the index already settled
    /// (`is_scanning() == false` throughout, so `settling` is false on both
    /// calls): once to retire the hold, once to confirm it stays retired.
    /// Green both before this phase (nothing is ever held) and after
    /// (something is held, and then correctly let go) -- see the falsification
    /// note below for the version of this that is green only by accident.
    #[gpui::test]
    async fn a_settled_sweep_is_believed(cx: &mut TestAppContext) {
        let (panel, cx) = panel(cx).await;
        let id = RepositoryId(1);
        let path: Arc<Path> = Arc::from(Path::new(REPO_PATH));

        panel.update(cx, |panel, cx| panel.ensure_session_store(cx));
        cx.run_until_parked();
        panel.read_with(cx, |panel, cx| {
            assert!(
                !panel.index_is_settling(cx),
                "the initial sweep must have already settled, or every assertion below \
                 would pass with `settling` true throughout instead of false"
            );
        });

        // A rebuild that actually saw an agent: this is what puts something in
        // `last_known_agents` to retire.
        panel.update(cx, |panel, cx| {
            let mut repo = repo_data(id, vec![worktree(REPO_PATH)]);
            repo.agents
                .insert(path.clone(), Arc::from([agent_entry("A")]));
            panel.repos = vec![repo];
            panel.hold_known_agents(cx);
        });
        panel.read_with(cx, |panel, _| {
            assert!(
                panel.last_known_agents.contains_key(&path),
                "a rebuild that saw an agent must record it"
            );
        });

        // Now the checkout has nothing, and the index is not mid-sweep.
        panel.update(cx, |panel, cx| {
            panel.repos = vec![repo_data(id, vec![worktree(REPO_PATH)])];
            panel.hold_known_agents(cx);
        });
        panel.read_with(cx, |panel, _| {
            let agents = agents_in_repos(panel, &path);
            assert!(
                agents.is_empty(),
                "once the index has genuinely settled with nothing, the empty answer \
                 must be believed rather than papered over"
            );
            assert!(
                !panel.last_known_agents.contains_key(&path),
                "a settled empty answer must retire the hold, not just decline to show it"
            );
        });
    }

    /// **T18.** A held list is replaced, not merged, when a fresher non-empty
    /// answer arrives -- and the replacement is what a later restore hands
    /// back, not the union of everything ever seen.
    ///
    /// Falsifiable by extending instead of replacing in the non-empty branch
    /// of `hold_known_agents` (`self.last_known_agents.entry(path).or_default()
    /// .extend(...)` instead of `.insert(path, agents.clone())`): performed
    /// below, see the assertion message for the exact failure.
    #[gpui::test]
    async fn a_held_list_is_replaced_not_merged(cx: &mut TestAppContext) {
        let (panel, cx) = panel(cx).await;
        let id = RepositoryId(1);
        let path: Arc<Path> = Arc::from(Path::new(REPO_PATH));

        panel.update(cx, |panel, cx| panel.ensure_session_store(cx));
        cx.run_until_parked();

        // First non-empty answer: "A" becomes the hold.
        panel.update(cx, |panel, cx| {
            let mut repo = repo_data(id, vec![worktree(REPO_PATH)]);
            repo.agents
                .insert(path.clone(), Arc::from([agent_entry("A")]));
            panel.repos = vec![repo];
            panel.hold_known_agents(cx);
        });

        // A second, different non-empty answer must replace it, not sit
        // beside it.
        panel.update(cx, |panel, cx| {
            let mut repo = repo_data(id, vec![worktree(REPO_PATH)]);
            repo.agents
                .insert(path.clone(), Arc::from([agent_entry("B")]));
            panel.repos = vec![repo];
            panel.hold_known_agents(cx);
        });

        // Force the restore branch (checkout empty, sweep in flight) to prove
        // which list is actually held -- a rendered non-empty answer proves
        // nothing about what got cached alongside it.
        panel.update(cx, |panel, cx| {
            panel
                .session_store
                .clone()
                .expect("ensure_session_store already ran")
                .update(cx, |store, cx| store.refresh(cx));
            assert!(
                panel.index_is_settling(cx),
                "the sweep must be in flight for this rebuild to take the restore branch"
            );
            panel.repos = vec![repo_data(id, vec![worktree(REPO_PATH)])];
            panel.hold_known_agents(cx);
        });

        panel.read_with(cx, |panel, _| {
            let agents = agents_in_repos(panel, &path);
            assert_eq!(
                agents.len(),
                1,
                "a merge would restore both \"A\" and \"B\"; a replace restores exactly \
                 the fresher one"
            );
            assert_eq!(
                entry_label(&agents[0]),
                "B",
                "the restored entry must be the replacement, not the one it replaced"
            );
        });

        cx.run_until_parked();
    }

    /// **T19.** A held entry is evicted once its checkout stops being listed,
    /// bounded by the checkouts actually on screen (CLAUDE.md: no unbounded
    /// caches).
    ///
    /// Two checkouts so the eviction pass's own warm-up guard -- skip while
    /// any repository lists no checkouts at all -- does not itself suppress
    /// eviction: a single-checkout repository going to zero worktrees would
    /// look exactly like a git store still warming up.
    ///
    /// Falsifiable by dropping the eviction pass entirely: performed below,
    /// see the assertion message for the exact failure.
    #[gpui::test]
    #[gpui::test]
    async fn a_held_entry_is_evicted_once_its_checkout_stops_being_listed(cx: &mut TestAppContext) {
        let (panel, cx) = panel(cx).await;
        let id = RepositoryId(1);
        let removed_path: Arc<Path> = Arc::from(Path::new("/repos/zode/wt-a"));

        panel.update(cx, |panel, cx| panel.ensure_session_store(cx));
        cx.run_until_parked();

        panel.update(cx, |panel, cx| {
            let mut repo = repo_data(id, vec![worktree(REPO_PATH), worktree("/repos/zode/wt-a")]);
            repo.agents
                .insert(removed_path.clone(), Arc::from([agent_entry("A")]));
            panel.repos = vec![repo];
            panel.hold_known_agents(cx);
        });
        panel.read_with(cx, |panel, _| {
            assert!(
                panel.last_known_agents.contains_key(&removed_path),
                "the hold must be recorded while the checkout is still listed"
            );
        });

        // The second worktree is gone from this rebuild's list -- as it would
        // be once it is removed on disk -- while the repository still lists
        // its other checkout, so the warm-up guard does not apply.
        panel.update(cx, |panel, cx| {
            panel.repos = vec![repo_data(id, vec![worktree(REPO_PATH)])];
            panel.hold_known_agents(cx);
        });
        panel.read_with(cx, |panel, _| {
            assert!(
                !panel.last_known_agents.contains_key(&removed_path),
                "a checkout that is no longer listed must not keep its hold forever"
            );
        });
    }

    /// One project still being read must not hold every other project's
    /// entries alive.
    ///
    /// The warm-up guard spares a repository whose checkouts have not come back
    /// from git yet — but it has to spare only that repository. Applied as a
    /// blanket "skip eviction while any repo is warming", a single project
    /// sitting empty keeps every other project's holds forever, which is how a
    /// bounded cache stops being bounded. T19 cannot see the difference: it has
    /// one repository, so both readings behave identically.
    #[gpui::test]
    async fn a_warming_repository_does_not_hold_another_projects_entries(cx: &mut TestAppContext) {
        let (panel, cx) = panel(cx).await;
        let settled = RepositoryId(1);
        let warming = RepositoryId(2);
        let removed: Arc<Path> = Arc::from(Path::new("/repos/zode/wt-a"));
        let warming_checkout: Arc<Path> = Arc::from(Path::new("/repos/other/wt"));

        panel.update(cx, |panel, cx| panel.ensure_session_store(cx));
        cx.run_until_parked();

        // Both repositories listing their checkouts, both holding something.
        panel.update(cx, |panel, cx| {
            let mut first = repo_data(
                settled,
                vec![worktree(REPO_PATH), worktree("/repos/zode/wt-a")],
            );
            first
                .agents
                .insert(removed.clone(), Arc::from([agent_entry("A")]));
            let mut second =
                repo_data_at(warming, "/repos/other", vec![worktree("/repos/other/wt")]);
            second
                .agents
                .insert(warming_checkout.clone(), Arc::from([agent_entry("B")]));
            panel.repos = vec![first, second];
            panel.hold_known_agents(cx);
        });

        // Now the second repository comes back with no checkouts at all — it is
        // warming up — while the first has genuinely lost one.
        panel.update(cx, |panel, cx| {
            panel.repos = vec![
                repo_data(settled, vec![worktree(REPO_PATH)]),
                repo_data_at(warming, "/repos/other", vec![]),
            ];
            panel.hold_known_agents(cx);
        });

        panel.read_with(cx, |panel, _| {
            assert!(
                panel.last_known_agents.contains_key(&warming_checkout),
                "the warming repository's own hold must survive: its checkouts \
                 are missing because git has not answered yet, not because they are gone"
            );
            assert!(
                !panel.last_known_agents.contains_key(&removed),
                "but a settled repository's removed checkout must still be evicted -- \
                 one project warming up cannot keep another project's entries alive"
            );
        });
    }
}

/// The per-checkout agent permission bypass: what it takes to switch on, what it
/// takes to switch off, and what the card shows once it is on.
mod permission_bypass {
    use std::path::PathBuf;
    use std::sync::Arc;

    use gpui::TestAppContext;
    use project::git_store::RepositoryId;

    use crate::branch_panel::render_tree::bypass_mark;
    use crate::branch_panel::tree::RepoData;

    use super::panel;

    const ANCHOR: &str = "/repos/zode";
    const CHECKOUT: &str = "/repos/zode/wt";

    fn repo_data(id: RepositoryId) -> RepoData {
        RepoData {
            local_branches: Vec::new(),
            branch_agents: Default::default(),
            id,
            path: Arc::from(std::path::Path::new(CHECKOUT)),
            // Deliberately different from `path`: the record must be keyed off
            // this, and a test where the two are equal cannot tell them apart.
            anchor: Arc::from(std::path::Path::new(ANCHOR)),
            name: "zode".into(),
            current_branch: None,
            branches: Vec::new(),
            agents: Default::default(),
            worktrees: Arc::from([]),
        }
    }

    /// These panels open local projects, so their checkouts are this machine's.
    const LOCAL: agent_ui::BypassHost = agent_ui::BypassHost::Local;

    fn store(cx: &mut gpui::VisualTestContext) -> gpui::Entity<agent_ui::PermissionBypassStore> {
        cx.update(|_, cx| agent_ui::PermissionBypassStore::global(cx))
    }

    /// Switching a safety control off is asked about, and a click the reader
    /// took back must leave nothing behind.
    #[gpui::test]
    async fn declining_the_confirmation_writes_nothing(cx: &mut TestAppContext) {
        let (panel, cx) = panel(cx).await;
        let id = RepositoryId(1);
        panel.update(cx, |panel, _| panel.repos = vec![repo_data(id)]);

        panel.update_in(cx, |panel, window, cx| {
            panel.toggle_agent_permission_bypass(id, PathBuf::from(CHECKOUT), window, cx);
        });
        cx.run_until_parked();

        assert!(
            cx.pending_prompt().is_some(),
            "enabling must ask before it writes"
        );
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();

        store(cx).read_with(cx, |store, _| {
            assert!(
                !store.is_enabled(&LOCAL, std::path::Path::new(CHECKOUT)),
                "a declined confirmation must not switch the prompts off"
            );
        });
    }

    /// Accepting writes it -- and writes the repository's **anchor**, not the
    /// checkout. Proven through `prune`, which is the only thing that reads the
    /// anchor: pruning that repository with a live list that omits this checkout
    /// must drop the entry. Had the checkout path been stored as the anchor, the
    /// entry would not match this repository at all and would survive.
    #[gpui::test]
    async fn accepting_writes_the_repository_anchor(cx: &mut TestAppContext) {
        let (panel, cx) = panel(cx).await;
        let id = RepositoryId(1);
        panel.update(cx, |panel, _| panel.repos = vec![repo_data(id)]);

        panel.update_in(cx, |panel, window, cx| {
            panel.toggle_agent_permission_bypass(id, PathBuf::from(CHECKOUT), window, cx);
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer("Enable");
        cx.run_until_parked();

        let store = store(cx);
        store.read_with(cx, |store, _| {
            assert!(store.is_enabled(&LOCAL, std::path::Path::new(CHECKOUT)));
        });

        store.update(cx, |store, cx| {
            store.prune(
                &LOCAL,
                std::path::Path::new(ANCHOR),
                &[PathBuf::from("/repos/zode/other")],
                cx,
            );
            assert!(
                !store.is_enabled(&LOCAL, std::path::Path::new(CHECKOUT)),
                "this repository's prune must reach the entry, which it can only \
                 do if the anchor was stored rather than the checkout path"
            );
        });
    }

    /// Turning it back on has no friction. A prompt here would be friction in
    /// the direction of staying unsafe.
    #[gpui::test]
    async fn disabling_takes_effect_without_a_prompt(cx: &mut TestAppContext) {
        let (panel, cx) = panel(cx).await;
        let id = RepositoryId(1);
        panel.update(cx, |panel, _| panel.repos = vec![repo_data(id)]);

        store(cx).update(cx, |store, cx| {
            store.set(
                &LOCAL,
                std::path::Path::new(CHECKOUT),
                std::path::Path::new(ANCHOR),
                true,
                cx,
            );
        });

        panel.update_in(cx, |panel, window, cx| {
            panel.toggle_agent_permission_bypass(id, PathBuf::from(CHECKOUT), window, cx);
        });
        cx.run_until_parked();

        assert!(
            cx.pending_prompt().is_none(),
            "switching the prompts back on must not itself prompt"
        );
        store(cx).read_with(cx, |store, _| {
            assert!(!store.is_enabled(&LOCAL, std::path::Path::new(CHECKOUT)));
        });
    }

    /// Both halves in one test on purpose: an unconditional mark is the easy way
    /// to make a one-sided version of this pass.
    ///
    /// **Holds the condition, not the render site.** The card is not built here,
    /// so removing the `.children(super::bypass_mark(..))` call from
    /// `worktree_card.rs` leaves this green. Said out loud because the name
    /// promises more than the body asserts, which is this repo's recurring
    /// failure.
    #[test]
    fn a_checkout_with_bypass_draws_the_mark_and_one_without_does_not() {
        assert!(bypass_mark(true).is_some());
        assert!(bypass_mark(false).is_none());
    }
}

/// `confirm_delete_checkout`, driven directly rather than through the menu
/// entry that calls it.
///
/// **What these do not cover.** A session actually surviving or actually
/// going: `agent_ui::SessionStore`'s only way to stock a session without
/// sweeping the real transcripts on this machine is
/// `set_index_for_test`, gated behind agent_ui's own `test-support`
/// feature -- which `git_ui`'s `Cargo.toml` does not enable, and which is
/// out of scope here (the wiring under test owns `checkout_menu.rs` and this file
/// only). Every worktree path used below is deliberately never registered
/// with the fake repository, so `remove_worktree` always answers `Err` --
/// enough to drive the worktree-only and failed-removal branches and prove
/// they touch neither the pinned/order state nor the session store, and that
/// neither takes down the process on a leased workspace. Exercising the
/// third button against a real, non-empty plan -- and the successful
/// combined branch's tab-closing and `execute_session_deletion` call -- is
/// left to a follow-up once that feature gate is wired in, and to the manual
/// pass this plan already calls for.
mod confirm_delete_checkout {
    use crate::branch_panel::checkout_deletion::agent_tabs_in;
    use crate::branch_panel::checkout_deletion::fakes::{
        live_agent_in, live_agent_over, open_mirror, open_remote_shell_in, open_remote_terminal,
        open_terminal,
    };
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::SystemTime;

    use agent_sessions::{AgentKind, SessionSummary};
    use gpui::{TestAppContext, VisualTestContext};
    use project::git_store::RepositoryId;

    use crate::branch_panel::panel::BranchPanel;

    use super::panel_over_a_repo;

    const TARGET: &str = "/repos/zode-wt-a";
    const WORKTREE_GIT_DIR: &str = "/repos/zode/.git/worktrees/wt-a";
    const HEAD_COMMIT: &str = "abc1234abc1234abc1234abc1234abc1234abc12";
    const LATER_COMMIT: &str = "def5678def5678def5678def5678def5678def56";
    const IGNORED: &str = "Files Git ignores in a removed worktree, such as a copied .env or \
                           local databases, are deleted with it.";
    const STOPPED_FIRST: &str = "Any agent still running in this worktree will be stopped first.";

    /// What is asked about `TARGET` where Git lists no such worktree.
    fn unlisted_detail() -> String {
        format!(
            "wt-a\n\nThe worktree at {TARGET} will be removed. Zode could not check whether a \
             branch or tag holds its commits: any that none holds go with it.\n\n{IGNORED}"
        )
    }

    /// Leaves `TARGET` with its HEAD detached at `commit`, of which `held_only_there`
    /// commits are held by nothing else.
    async fn detach_target(fs: &Arc<fs::FakeFs>, commit: &str, held_only_there: usize) {
        fs.insert_file(
            std::path::Path::new(WORKTREE_GIT_DIR).join("HEAD"),
            commit.as_bytes().to_vec(),
        )
        .await;
        fs.with_git_state(&PathBuf::from(TARGET).join(".git"), false, |state| {
            state.commits_left_behind = held_only_there;
        })
        .expect("the worktree has a git directory");
    }

    fn commit_of_branch(fs: &Arc<fs::FakeFs>, branch: &str) -> Option<String> {
        fs.with_git_state("/repos/zode/.git".as_ref(), false, |state| {
            state.refs.get(&format!("refs/heads/{branch}")).cloned()
        })
        .expect("the repository has git state")
    }

    fn ask_to_delete(
        panel: &gpui::Entity<BranchPanel>,
        id: RepositoryId,
        cx: &mut VisualTestContext,
    ) -> Option<String> {
        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_delete_checkout(id, PathBuf::from(TARGET), "wt-a".into(), window, cx);
        });
        cx.run_until_parked();
        cx.pending_prompt().map(|(_, detail)| detail)
    }

    fn answer(button: &str, cx: &mut VisualTestContext) {
        cx.simulate_prompt_answer(button);
        cx.run_until_parked();
    }

    async fn target_is_there(fs: &Arc<fs::FakeFs>) -> bool {
        fs::Fs::is_dir(fs.as_ref(), std::path::Path::new(TARGET)).await
    }

    #[gpui::test]
    async fn commits_only_a_detached_checkout_holds_are_kept_on_a_branch(cx: &mut TestAppContext) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        detach_target(&fs, HEAD_COMMIT, 2).await;

        let detail = ask_to_delete(&panel, id, cx).expect("the delete must prompt");
        assert!(
            detail.contains("No branch or tag holds the last 2 commits up to abc1234:"),
            "{detail}"
        );
        assert!(!detail.contains("commits stay"), "{detail}");
        answer("Create Branch detached-abc1234", cx);

        assert!(!cx.has_pending_prompt());
        assert_eq!(
            commit_of_branch(&fs, "detached-abc1234").as_deref(),
            Some(HEAD_COMMIT)
        );
        assert!(!target_is_there(&fs).await, "then the worktree goes");
    }

    #[gpui::test]
    async fn a_detached_checkout_with_nothing_of_its_own_claims_no_branch(cx: &mut TestAppContext) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        detach_target(&fs, HEAD_COMMIT, 0).await;

        let detail = ask_to_delete(&panel, id, cx).expect("the delete must prompt");
        assert_eq!(
            detail,
            format!(
                "wt-a\n\nThe worktree at {TARGET} will be removed. No branch is checked out in \
                 it, and no commit is lost with it.\n\n{IGNORED}"
            )
        );
        answer("Delete", cx);
        assert!(!target_is_there(&fs).await);
    }

    #[gpui::test]
    async fn commits_that_cannot_be_counted_are_offered_a_branch(cx: &mut TestAppContext) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        detach_target(&fs, HEAD_COMMIT, 0).await;
        // Without it Git cannot be asked anything in the worktree.
        fs::Fs::remove_file(
            fs.as_ref(),
            &PathBuf::from(TARGET).join(".git"),
            Default::default(),
        )
        .await
        .expect("the worktree has a .git file");

        let detail = ask_to_delete(&panel, id, cx).expect("the delete must prompt");
        assert!(detail.contains("could not check"), "{detail}");
        assert!(detail.contains("up to abc1234"), "{detail}");
        answer("Create Branch detached-abc1234", cx);
        assert_eq!(
            commit_of_branch(&fs, "detached-abc1234").as_deref(),
            Some(HEAD_COMMIT)
        );
    }

    /// An agent goes on committing while the question stands.
    #[gpui::test]
    async fn commits_made_while_the_question_stands_are_asked_about(cx: &mut TestAppContext) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        detach_target(&fs, HEAD_COMMIT, 0).await;
        ask_to_delete(&panel, id, cx).expect("the delete must prompt");

        detach_target(&fs, LATER_COMMIT, 1).await;
        answer("Delete", cx);
        let (_, detail) = cx.pending_prompt().expect("asked about the new commit too");
        assert!(
            detail.contains("No branch or tag holds the last commit up to def5678:"),
            "{detail}"
        );
        assert!(target_is_there(&fs).await);
        answer("Cancel", cx);
        assert!(target_is_there(&fs).await);
    }

    /// The agent is stopped on the way, and may have committed until then.
    #[gpui::test]
    async fn commits_made_before_the_agent_stopped_keep_the_worktree(cx: &mut TestAppContext) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        detach_target(&fs, HEAD_COMMIT, 0).await;
        let mut agent = live_agent_in(fs.clone(), TARGET.as_ref(), cx).await;
        ask_to_delete(&panel, id, cx).expect("the delete must prompt");
        answer("Delete", cx);
        assert!(agent.was_told_to_stop());

        detach_target(&fs, LATER_COMMIT, 1).await;
        agent.exit(cx);
        assert!(target_is_there(&fs).await);
    }

    async fn a_live_agent_is_stopped_before_the_removal(
        button: &str,
        with_sessions: bool,
        cx: &mut TestAppContext,
    ) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        if with_sessions {
            stock_sessions_inside_target(&panel, cx);
        }
        let mut agent = live_agent_in(fs.clone(), TARGET.as_ref(), cx).await;

        let detail = ask_to_delete(&panel, id, cx).expect("the delete must prompt");
        assert!(detail.contains(STOPPED_FIRST), "{detail}");
        answer(button, cx);
        assert!(agent.was_told_to_stop(), "{button}");
        assert!(
            target_is_there(&fs).await,
            "Git is not asked to remove it while the agent still runs"
        );

        agent.exit(cx);
        assert!(!target_is_there(&fs).await, "{button}");
    }

    #[gpui::test]
    async fn deleting_the_worktree_only_stops_its_agent_first(cx: &mut TestAppContext) {
        a_live_agent_is_stopped_before_the_removal("Delete Worktree Only", false, cx).await;
    }

    #[gpui::test]
    async fn deleting_with_the_branch_stops_the_agent_first(cx: &mut TestAppContext) {
        a_live_agent_is_stopped_before_the_removal("Delete Worktree and Branch", false, cx).await;
    }

    #[gpui::test]
    async fn deleting_with_the_sessions_stops_the_agent_first(cx: &mut TestAppContext) {
        a_live_agent_is_stopped_before_the_removal("Delete Worktree and Sessions", true, cx).await;
    }

    #[gpui::test]
    async fn an_agent_that_does_not_stop_keeps_the_worktree(cx: &mut TestAppContext) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        let mut agent = live_agent_in(fs.clone(), TARGET.as_ref(), cx).await;
        ask_to_delete(&panel, id, cx).expect("the delete must prompt");
        answer("Delete Worktree and Branch", cx);
        assert!(agent.was_told_to_stop());

        cx.executor()
            .advance_clock(std::time::Duration::from_secs(120));
        cx.run_until_parked();
        assert!(target_is_there(&fs).await);
        assert!(commit_of_branch(&fs, "wt-a").is_some());
    }

    /// Stopping an agent for a removal Git refuses would cost its work and
    /// gain nothing.
    #[gpui::test]
    async fn an_agent_is_left_running_when_git_would_keep_the_worktree(cx: &mut TestAppContext) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        let mut agent = live_agent_in(fs.clone(), TARGET.as_ref(), cx).await;
        fs.with_git_state("/repos/zode/.git".as_ref(), false, |state| {
            state
                .worktree_removal_refusals
                .insert(PathBuf::from(TARGET), "contains modified files".into());
        })
        .expect("the repository has git state");

        ask_to_delete(&panel, id, cx).expect("the delete must prompt");
        answer("Delete Worktree Only", cx);
        assert!(!agent.was_told_to_stop());
        assert!(target_is_there(&fs).await);
    }

    #[gpui::test]
    async fn cleaning_up_leaves_a_worktree_with_a_terminal_in_it(cx: &mut TestAppContext) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.upgrade())
            .expect("the window is open");
        let _shell = open_terminal(&workspace, &PathBuf::from(TARGET).join("src"), cx);

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_clean_up_worktrees(id, window, cx);
        });
        cx.run_until_parked();
        assert!(
            cx.pending_prompt().is_none(),
            "nothing is offered for removal: {:?}",
            cx.pending_prompt()
        );
        assert!(target_is_there(&fs).await);
    }

    /// A task that ran in the checkout and ended leaves its tab, which holds
    /// nothing there any more.
    #[gpui::test]
    async fn a_finished_task_does_not_keep_a_worktree_in_use(cx: &mut TestAppContext) {
        let (panel, id, _fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.upgrade())
            .expect("the window is open");
        open_terminal(&workspace, TARGET.as_ref(), cx).exit(cx);

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_clean_up_worktrees(id, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt(), "it is still offered");
        answer("Cancel", cx);
    }

    /// The delete tasks and the question after them take a while, in which
    /// somebody can go back to the worktree.
    #[gpui::test]
    async fn cleaning_up_keeps_a_worktree_entered_during_its_delete_tasks(cx: &mut TestAppContext) {
        use crate::delete_hook::fake_tasks::{Run, TASKS_JSON, Tasks};

        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        fs.insert_tree(
            "/repos/zode/.zode",
            serde_json::json!({ "tasks.json": TASKS_JSON }),
        )
        .await;
        cx.run_until_parked();
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.upgrade())
            .expect("the window is open");
        let provider = Tasks::new(Run::Ends(1));
        workspace.update(cx, |workspace, _| workspace.set_terminal_provider(provider));

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_clean_up_worktrees(id, window, cx);
        });
        cx.run_until_parked();
        answer("Remove 1 Worktree", cx);
        let (title, _) = cx.pending_prompt().expect("the task failed");
        assert_eq!(title, "Remove the worktree anyway?");
        let _shell = open_terminal(&workspace, TARGET.as_ref(), cx);
        answer("Remove Anyway", cx);

        assert!(target_is_there(&fs).await, "it stays");
        let told = workspace.read_with(cx, |workspace, _| {
            workspace.notification_ids().contains(
                &workspace::notifications::NotificationId::unique::<
                    crate::branch_panel::stale_worktrees::StaleWorktree,
                >(),
            )
        });
        assert!(told, "and is named to the user");
    }

    /// The workspace whose window holds `panel`.
    fn workspace_of(
        panel: &gpui::Entity<BranchPanel>,
        cx: &mut VisualTestContext,
    ) -> gpui::Entity<workspace::Workspace> {
        panel
            .read_with(cx, |panel, _| panel.workspace.upgrade())
            .expect("the window is open")
    }

    /// Asks for the clean-up and says whether any worktree was offered.
    fn clean_up_offers_something(
        panel: &gpui::Entity<BranchPanel>,
        id: RepositoryId,
        cx: &mut VisualTestContext,
    ) -> bool {
        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_clean_up_worktrees(id, window, cx);
        });
        cx.run_until_parked();
        cx.has_pending_prompt()
    }

    fn task_started_in(folder: Option<&str>) -> task::SpawnInTerminal {
        task::SpawnInTerminal {
            cwd: folder.map(PathBuf::from),
            ..Default::default()
        }
    }

    /// A second worktree with nothing done in it for a month, which the clean-up
    /// offers beside `TARGET`.
    async fn add_idle_worktree(
        panel: &gpui::Entity<BranchPanel>,
        fs: &Arc<fs::FakeFs>,
        path: &str,
        branch: &str,
        cx: &mut VisualTestContext,
    ) {
        make_branch(fs, branch, "deadbeef");
        fs.add_linked_worktree_for_repo(
            "/repos/zode/.git".as_ref(),
            true,
            git::repository::Worktree {
                path: PathBuf::from(path),
                ref_name: Some(format!("refs/heads/{branch}").into()),
                sha: "deadbeef".into(),
                is_main: false,
                is_bare: false,
                is_prunable: false,
            },
        )
        .await;
        cx.run_until_parked();
        panel.update(cx, |panel, cx| {
            panel.stale = true;
            panel.refresh_if_stale(cx);
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn a_remote_shell_holds_the_worktree_it_was_started_in(cx: &mut TestAppContext) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        add_idle_worktree(&panel, &fs, "/repos/zode-wt-b", "wt-b", cx).await;
        let workspace = workspace_of(&panel, cx);
        let _elsewhere = open_remote_shell_in(&workspace, "/repos/zode".as_ref(), cx);
        let _inside = open_remote_shell_in(&workspace, &PathBuf::from(TARGET).join("src"), cx);

        assert!(clean_up_offers_something(&panel, id, cx));
        let (_, detail) = cx.pending_prompt().expect("the other worktree is offered");
        assert!(detail.contains("\u{2022} wt-b"), "{detail}");
        assert!(!detail.contains("\u{2022} wt-a"), "{detail}");
    }

    #[gpui::test]
    async fn a_mirror_of_another_computers_terminal_holds_no_worktree(cx: &mut TestAppContext) {
        let (panel, id, _fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        let workspace = workspace_of(&panel, cx);
        let _mirror = open_mirror(&workspace, None, cx);

        assert!(clean_up_offers_something(&panel, id, cx));
    }

    /// The agent host's stand-in, holding agents that no tab shows.
    fn background_agents(
        agents: &[(&str, bool)],
        cx: &mut VisualTestContext,
    ) -> Arc<std::sync::Mutex<Vec<(PathBuf, bool)>>> {
        let agents = agents
            .iter()
            .map(|(folder, ends)| (PathBuf::from(folder), *ends))
            .collect();
        cx.update(|_, cx| agent_ui::BackgroundAgents::stand_in(agents, cx))
    }

    fn folders_of(running: &std::sync::Mutex<Vec<(PathBuf, bool)>>) -> Vec<PathBuf> {
        running
            .lock()
            .expect("no test panicked holding it")
            .iter()
            .map(|(folder, _)| folder.clone())
            .collect()
    }

    #[gpui::test]
    async fn an_agent_kept_running_without_a_tab_is_ended_with_its_worktree(
        cx: &mut TestAppContext,
    ) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        add_idle_worktree(&panel, &fs, "/repos/zode-wt-a/nested", "nested", cx).await;
        let running = background_agents(
            &[
                ("/repos/zode-wt-a/src", true),
                ("/repos/zode-wt-a/nested", true),
                ("/repos/zode", true),
            ],
            cx,
        );

        let detail = ask_to_delete(&panel, id, cx).expect("the delete must prompt");
        assert!(detail.contains(STOPPED_FIRST), "{detail}");
        answer("Delete Worktree Only", cx);

        assert!(!target_is_there(&fs).await);
        assert_eq!(
            folders_of(&running),
            [
                PathBuf::from("/repos/zode-wt-a/nested"),
                PathBuf::from("/repos/zode")
            ]
        );
    }

    #[gpui::test]
    async fn a_kept_agent_that_does_not_stop_keeps_the_worktree(cx: &mut TestAppContext) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        let running = background_agents(&[(TARGET, false)], cx);

        ask_to_delete(&panel, id, cx).expect("the delete must prompt");
        answer("Delete Worktree Only", cx);

        assert!(target_is_there(&fs).await);
        assert_eq!(folders_of(&running).len(), 1);
    }

    #[gpui::test]
    async fn cleaning_up_leaves_a_worktree_a_kept_agent_works_in(cx: &mut TestAppContext) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        let running = background_agents(&[(TARGET, true)], cx);

        assert!(
            !clean_up_offers_something(&panel, id, cx),
            "{:?}",
            cx.pending_prompt()
        );
        assert!(target_is_there(&fs).await);
        assert_eq!(folders_of(&running).len(), 1, "cleaning up ends nobody");
    }

    #[gpui::test]
    async fn a_kept_agent_started_during_the_clean_up_question_keeps_the_worktree(
        cx: &mut TestAppContext,
    ) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;

        assert!(clean_up_offers_something(&panel, id, cx));
        let running = background_agents(&[(TARGET, true)], cx);
        answer("Remove 1 Worktree", cx);

        assert!(target_is_there(&fs).await);
        assert_eq!(folders_of(&running).len(), 1, "cleaning up ends nobody");
    }

    /// The list of branches is what was read before another process made one.
    #[gpui::test]
    async fn a_branch_made_between_the_second_look_and_the_write_is_not_moved(
        cx: &mut TestAppContext,
    ) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        detach_target(&fs, HEAD_COMMIT, 2).await;
        ask_to_delete(&panel, id, cx).expect("the delete must prompt");

        // In the refs alone, which the fake's list of branches does not read.
        fs.with_git_state("/repos/zode/.git".as_ref(), false, |state| {
            state.refs.insert(
                "refs/heads/detached-abc1234".to_string(),
                LATER_COMMIT.to_string(),
            );
        })
        .expect("the repository has git state");
        answer("Create Branch detached-abc1234", cx);

        assert_eq!(
            commit_of_branch(&fs, "detached-abc1234").as_deref(),
            Some(LATER_COMMIT)
        );
        assert!(target_is_there(&fs).await);
        assert!(!cx.has_pending_prompt());
    }

    /// Nothing tells where a shell on a remote host is that was started in no
    /// folder Zode named, so it may be anywhere.
    #[gpui::test]
    async fn cleaning_up_offers_nothing_while_a_remote_shell_is_open(cx: &mut TestAppContext) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        let workspace = workspace_of(&panel, cx);
        let _shell = open_remote_terminal(&workspace, None, cx);

        assert!(
            !clean_up_offers_something(&panel, id, cx),
            "{:?}",
            cx.pending_prompt()
        );
        assert!(target_is_there(&fs).await);
        let told = workspace.read_with(cx, |workspace, _| workspace.notification_ids().len());
        assert_eq!(told, 1, "and the user is told why");
    }

    #[gpui::test]
    async fn a_remote_task_is_where_it_was_started(cx: &mut TestAppContext) {
        let (panel, id, _fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        let workspace = workspace_of(&panel, cx);

        let _elsewhere =
            open_remote_terminal(&workspace, Some(task_started_in(Some("/repos/zode"))), cx);
        assert!(clean_up_offers_something(&panel, id, cx));
        answer("Cancel", cx);

        let inside = PathBuf::from(TARGET).join("src");
        let _inside = open_remote_terminal(&workspace, Some(task_started_in(inside.to_str())), cx);
        assert!(
            !clean_up_offers_something(&panel, id, cx),
            "{:?}",
            cx.pending_prompt()
        );
    }

    #[gpui::test]
    async fn a_remote_task_with_no_known_folder_may_be_anywhere(cx: &mut TestAppContext) {
        let (panel, id, _fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        let workspace = workspace_of(&panel, cx);

        for folder in [None, Some("~/zode")] {
            let task = open_remote_terminal(&workspace, Some(task_started_in(folder)), cx);
            assert!(!clean_up_offers_something(&panel, id, cx), "{folder:?}");
            task.exit(cx);
        }
        assert!(
            clean_up_offers_something(&panel, id, cx),
            "a task that ended holds nothing"
        );
        answer("Cancel", cx);
    }

    /// A terminal of unknown folder counts for the worktrees of its own project
    /// only, and for those of any window on this repository.
    #[gpui::test]
    async fn a_remote_shell_of_another_window_counts_for_its_own_repository(
        cx: &mut TestAppContext,
    ) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        fs.insert_tree("/repos/other", serde_json::json!({ "file.txt": "" }))
            .await;
        for (root, shares_the_repository) in [("/repos/other", false), ("/repos/zode", true)] {
            let project = project::Project::test(fs.clone(), [root.as_ref()], &mut cx.cx).await;
            let (multi_workspace, other) = cx.cx.add_window_view(|window, cx| {
                workspace::MultiWorkspace::test_new(project, window, cx)
            });
            let workspace = multi_workspace.read_with(other, |multi_workspace, _| {
                multi_workspace.workspace().clone()
            });
            let _shell = open_remote_terminal(&workspace, None, other);

            assert_eq!(
                clean_up_offers_something(&panel, id, cx),
                !shares_the_repository,
                "{root}"
            );
            if !shares_the_repository {
                answer("Cancel", cx);
            }
        }
    }

    #[gpui::test]
    async fn a_remote_shell_opened_during_the_question_keeps_the_worktree(cx: &mut TestAppContext) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        let workspace = workspace_of(&panel, cx);

        assert!(clean_up_offers_something(&panel, id, cx));
        let _shell = open_remote_terminal(&workspace, None, cx);
        answer("Remove 1 Worktree", cx);
        assert!(target_is_there(&fs).await);
    }

    #[gpui::test]
    async fn a_branch_made_while_the_question_stands_is_not_moved(cx: &mut TestAppContext) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        detach_target(&fs, HEAD_COMMIT, 2).await;
        ask_to_delete(&panel, id, cx).expect("the delete must prompt");

        make_branch(&fs, "detached-abc1234", LATER_COMMIT);
        answer("Create Branch detached-abc1234", cx);

        assert_eq!(
            commit_of_branch(&fs, "detached-abc1234").as_deref(),
            Some(LATER_COMMIT),
            "the branch keeps its own commits"
        );
        assert!(target_is_there(&fs).await);
        assert!(!cx.has_pending_prompt());
        let told = workspace_of(&panel, cx).read_with(cx, |workspace, cx| {
            workspace
                .toast_layer()
                .read(cx)
                .active_toast::<notifications::status_toast::StatusToast>()
                .map(|toast| toast.read(cx).text().to_string())
        });
        assert!(
            told.as_ref()
                .is_some_and(|told| told.contains("update-ref failed") && !told.contains("git git")),
            "and the user is told: {told:?}"
        );
    }

    fn make_branch(fs: &Arc<fs::FakeFs>, branch: &str, commit: &str) {
        fs.with_git_state("/repos/zode/.git".as_ref(), true, |state| {
            state.branches.insert(branch.to_string());
            state
                .refs
                .insert(format!("refs/heads/{branch}"), commit.to_string());
        })
        .expect("the repository has git state");
    }

    /// Only the offered name differs afterwards: the same commits are lost.
    #[gpui::test]
    async fn a_branch_name_taken_while_the_agent_stops_does_not_keep_the_worktree(
        cx: &mut TestAppContext,
    ) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        detach_target(&fs, HEAD_COMMIT, 2).await;
        let mut agent = live_agent_in(fs.clone(), TARGET.as_ref(), cx).await;
        ask_to_delete(&panel, id, cx).expect("the delete must prompt");
        answer("Delete", cx);
        assert!(agent.was_told_to_stop());

        make_branch(&fs, "detached-abc1234", LATER_COMMIT);
        agent.exit(cx);
        assert!(!target_is_there(&fs).await);
    }

    #[gpui::test]
    async fn more_commits_at_stake_after_the_agent_stopped_keep_the_worktree(
        cx: &mut TestAppContext,
    ) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        detach_target(&fs, HEAD_COMMIT, 2).await;
        let mut agent = live_agent_in(fs.clone(), TARGET.as_ref(), cx).await;
        ask_to_delete(&panel, id, cx).expect("the delete must prompt");
        answer("Delete", cx);
        assert!(agent.was_told_to_stop());

        detach_target(&fs, HEAD_COMMIT, 3).await;
        agent.exit(cx);
        assert!(target_is_there(&fs).await);
    }

    fn tabs_of_the_checkout(
        panel_workspace: &gpui::Entity<workspace::Workspace>,
        other: &gpui::Entity<workspace::Workspace>,
        cx: &mut VisualTestContext,
    ) -> usize {
        cx.update(|_, cx| {
            agent_tabs_in(
                TARGET.as_ref(),
                &panel_workspace.downgrade(),
                std::slice::from_ref(other),
                cx,
            )
            .len()
        })
    }

    #[gpui::test]
    async fn an_agent_working_in_another_root_is_left_running(cx: &mut TestAppContext) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        fs.insert_tree("/repos/other", serde_json::json!({ "file.txt": "" }))
            .await;
        let project = project::Project::test(
            fs.clone(),
            [TARGET.as_ref(), "/repos/other".as_ref()],
            &mut cx.cx,
        )
        .await;
        let (other_workspace, mut agent) = live_agent_over(
            project,
            Some("/repos/other".as_ref()),
            task_started_in(Some("/repos/other")),
            cx,
        );
        let panel_workspace = workspace_of(&panel, cx);
        assert_eq!(
            tabs_of_the_checkout(&panel_workspace, &other_workspace, cx),
            0,
            "nor is its tab closed afterwards"
        );

        let detail = ask_to_delete(&panel, id, cx).expect("the delete must prompt");
        assert!(!detail.contains(STOPPED_FIRST), "{detail}");
        answer("Delete Worktree Only", cx);
        assert!(!agent.was_told_to_stop());
        assert!(!target_is_there(&fs).await);
    }

    /// A session resumed from elsewhere runs where it ran before.
    #[gpui::test]
    async fn an_agent_of_another_project_working_in_the_worktree_is_stopped(
        cx: &mut TestAppContext,
    ) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        fs.insert_tree("/repos/other", serde_json::json!({ "file.txt": "" }))
            .await;
        let project =
            project::Project::test(fs.clone(), ["/repos/other".as_ref()], &mut cx.cx).await;
        let (_workspace, mut agent) = live_agent_over(
            project,
            Some(TARGET.as_ref()),
            task_started_in(Some(TARGET)),
            cx,
        );

        ask_to_delete(&panel, id, cx).expect("the delete must prompt");
        answer("Delete Worktree Only", cx);
        assert!(agent.was_told_to_stop());
        assert!(target_is_there(&fs).await, "it has not ended yet");
        agent.exit(cx);
        assert!(!target_is_there(&fs).await);
    }

    /// What a remote host says of a repository at `/repos/zode`, in which
    /// `TARGET` is a detached worktree, and what it is told to write there.
    #[derive(Clone, Default)]
    struct HostRepository {
        branches: Arc<std::sync::Mutex<Vec<&'static str>>>,
        /// The refs it was told to write and the worktrees to remove.
        written: Arc<std::sync::Mutex<Vec<String>>>,
    }

    /// A remote host's project rooted at the path `TARGET` has here, with
    /// `repository` when the host is to have one.
    async fn project_on_another_machine(
        repository: Option<HostRepository>,
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) -> (gpui::Entity<project::Project>, gpui::Entity<()>) {
        // Sets up what a connection needs on both sides, and lends a client
        // that no workspace has registered its handlers on.
        let fs = fs::FakeFs::new(cx.background_executor.clone());
        let (lender, _) = project::Project::test_remote(fs.clone(), cx, server_cx).await;
        let (client, user_store, languages) = lender.read_with(cx, |project, _| {
            (
                project.client(),
                project.user_store(),
                project.languages().clone(),
            )
        });
        let node_runtime = cx.update(workspace::AppState::test).node_runtime.clone();

        let (options, server, connect_guard) = remote::RemoteClient::fake_server(cx, server_cx);
        let keepalive = gpui::AppContext::new(server_cx, |_| ());
        server.add_request_handler(
            keepalive.downgrade(),
            |_, _: proto::TypedEnvelope<proto::Ping>, _| async { Ok(proto::Ack {}) },
        );
        server.add_request_handler(
            keepalive.downgrade(),
            |_, envelope: proto::TypedEnvelope<proto::AddWorktree>, _| async move {
                Ok(proto::AddWorktreeResponse {
                    worktree_id: 1,
                    canonicalized_path: envelope.payload.path,
                    root_repo_common_dir: None,
                })
            },
        );
        drop(connect_guard);
        let connection = remote::RemoteClient::connect_mock(options, cx).await;
        let project = cx.update(|cx| {
            project::Project::remote(
                connection,
                client,
                node_runtime,
                user_store,
                languages,
                fs,
                false,
                cx,
            )
        });
        project
            .update(cx, |project, cx| {
                project.find_or_create_worktree(TARGET, true, cx)
            })
            .await
            .expect("the host adds the folder");
        if let Some(repository) = repository {
            server.add_request_handler(keepalive.downgrade(), {
                let branches = repository.branches.clone();
                move |_, _: proto::TypedEnvelope<proto::GitGetBranches>, _| {
                    let branches = branches
                        .lock()
                        .expect("no test panicked holding it")
                        .iter()
                        .map(|name| proto::Branch {
                            is_head: *name == "main",
                            ref_name: format!("refs/heads/{name}"),
                            unix_timestamp: None,
                            upstream: None,
                            most_recent_commit: None,
                        })
                        .collect();
                    async move { Ok(proto::GitBranchesResponse { branches }) }
                }
            });
            server.add_request_handler(
                keepalive.downgrade(),
                |_, _: proto::TypedEnvelope<proto::GitGetWorktrees>, _| async {
                    let worktree = |path: &str, branch: &str, sha: &str| proto::Worktree {
                        path: path.to_string(),
                        ref_name: branch.to_string(),
                        sha: sha.to_string(),
                        is_main: path != TARGET,
                        is_bare: false,
                        is_prunable: false,
                    };
                    Ok(proto::GitWorktreesResponse {
                        worktrees: vec![
                            worktree("/repos/zode", "refs/heads/main", LATER_COMMIT),
                            worktree(TARGET, "", HEAD_COMMIT),
                        ],
                    })
                },
            );
            server.add_request_handler(keepalive.downgrade(), {
                let written = repository.written.clone();
                move |_, envelope: proto::TypedEnvelope<proto::GitEditRef>, _| {
                    written
                        .lock()
                        .expect("no test panicked holding it")
                        .push(envelope.payload.ref_name);
                    async { Ok(proto::Ack {}) }
                }
            });
            server.add_request_handler(keepalive.downgrade(), {
                let written = repository.written.clone();
                move |_, envelope: proto::TypedEnvelope<proto::GitRemoveWorktree>, _| {
                    written
                        .lock()
                        .expect("no test panicked holding it")
                        .push(envelope.payload.path);
                    async { Ok(proto::Ack {}) }
                }
            });
            server
                .send(proto::UpdateRepository {
                    project_id: proto::REMOTE_SERVER_PROJECT_ID,
                    id: 1,
                    abs_path: "/repos/zode".into(),
                    is_last_update: true,
                    ..Default::default()
                })
                .expect("the host tells of its repository");
        }
        (project, keepalive)
    }

    /// Windows takes either case for the same folder, and a resumed agent keeps
    /// the one it was given.
    #[cfg(windows)]
    #[gpui::test]
    async fn an_agent_is_matched_to_its_worktree_however_the_folder_is_cased(
        cx: &mut TestAppContext,
    ) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        add_idle_worktree(&panel, &fs, "/repos/zode-wt-a/nested", "nested", cx).await;
        fs.insert_tree("/repos/other", serde_json::json!({ "file.txt": "" }))
            .await;
        let project =
            project::Project::test(fs.clone(), ["/repos/other".as_ref()], &mut cx.cx).await;
        let nested_project =
            project::Project::test(fs.clone(), ["/repos/other".as_ref()], &mut cx.cx).await;
        let there = "/Repos/Zode-WT-A";
        let (_workspace, mut agent) = live_agent_over(
            project,
            Some(there.as_ref()),
            task_started_in(Some(there)),
            cx,
        );
        let below = "/Repos/Zode-WT-A/Nested";
        let (_nested_workspace, mut nested_agent) = live_agent_over(
            nested_project,
            Some(below.as_ref()),
            task_started_in(Some(below)),
            cx,
        );

        let detail = ask_to_delete(&panel, id, cx).expect("the delete must prompt");
        assert!(detail.contains(STOPPED_FIRST), "{detail}");
        answer("Delete Worktree Only", cx);
        assert!(agent.was_told_to_stop());
        assert!(!nested_agent.was_told_to_stop());
    }

    /// The request to a remote host carries no old value, so only the second
    /// reading of the branches keeps one made meanwhile where it is.
    #[gpui::test]
    async fn a_branch_made_on_a_remote_host_while_the_question_stands_is_not_moved(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        super::init_test(cx);
        let repository = HostRepository::default();
        repository
            .branches
            .lock()
            .expect("no test panicked holding it")
            .push("main");
        let (project, _keepalive) =
            project_on_another_machine(Some(repository.clone()), cx, server_cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| workspace::Workspace::test_new(project, window, cx));
        let panel = workspace.update_in(cx, |workspace, window, cx| {
            BranchPanel::new(workspace, window, cx)
        });
        cx.run_until_parked();
        panel.update(cx, |panel, cx| {
            panel.stale = true;
            panel.refresh_if_stale(cx);
        });
        cx.run_until_parked();
        let id = panel.read_with(cx, |panel, _| panel.repos[0].id);

        ask_to_delete(&panel, id, cx).expect("the delete must prompt");
        repository
            .branches
            .lock()
            .expect("no test panicked holding it")
            .push("detached-abc1234");
        answer("Create Branch detached-abc1234", cx);

        assert_eq!(
            *repository
                .written
                .lock()
                .expect("no test panicked holding it"),
            Vec::<String>::new(),
            "nothing is written or removed on the host"
        );
        assert!(!cx.has_pending_prompt());
    }

    #[gpui::test]
    async fn an_agent_on_another_machine_is_left_running(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        let (project, _keepalive) = project_on_another_machine(None, &mut cx.cx, server_cx).await;
        let (other_workspace, mut agent) =
            live_agent_over(project, None, task_started_in(Some(TARGET)), cx);
        let panel_workspace = workspace_of(&panel, cx);
        assert_eq!(
            other_workspace.read_with(cx, |workspace, cx| workspace.root_paths(cx).len()),
            1,
            "the fixture's root is the same path as the local worktree"
        );
        assert_eq!(
            tabs_of_the_checkout(&panel_workspace, &other_workspace, cx),
            0
        );

        let detail = ask_to_delete(&panel, id, cx).expect("the delete must prompt");
        assert!(!detail.contains(STOPPED_FIRST), "{detail}");
        answer("Delete Worktree Only", cx);
        assert!(!agent.was_told_to_stop());
        assert!(!target_is_there(&fs).await);
    }

    /// A panel over a real (fake) repository, with its `repos` populated so
    /// `confirm_delete_checkout`'s own `self.repository(id, cx)` lookup and
    /// `other_live_worktrees` scan have something to read.
    async fn panel_ready_to_delete(
        cx: &mut TestAppContext,
    ) -> (
        gpui::Entity<BranchPanel>,
        RepositoryId,
        &mut VisualTestContext,
    ) {
        let (panel, cx) = panel_over_a_repo(cx).await;
        cx.run_until_parked();
        let id = panel.update(cx, |panel, cx| {
            panel.stale = true;
            panel.refresh_if_stale(cx);
            panel.repos[0].id
        });
        (panel, id, cx)
    }

    /// A checkout on a branch of its own, so the delete prompt offers to take
    /// the branch -- and the panel reads that branch from its own `repos`
    /// rather than from the picker's list.
    async fn delete_a_checkout_on_a_branch_answering(
        answer: &str,
        cx: &mut TestAppContext,
    ) -> Vec<String> {
        super::init_test(cx);
        let fs = fs::FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(
            "/repos/zode",
            serde_json::json!({ ".git": {}, "src": { "main.rs": "fn main() {}" } }),
        )
        .await;
        fs.insert_branches("/repos/zode/.git".as_ref(), &["main", "wt-a"]);
        fs.add_linked_worktree_for_repo(
            "/repos/zode/.git".as_ref(),
            false,
            git::repository::Worktree {
                path: PathBuf::from(TARGET),
                ref_name: Some("refs/heads/wt-a".into()),
                sha: "deadbeef".into(),
                is_main: false,
                is_bare: false,
                is_prunable: false,
            },
        )
        .await;
        let project = project::Project::test(fs.clone(), ["/repos/zode".as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| workspace::Workspace::test_new(project, window, cx));
        let panel = workspace.update_in(cx, |workspace, window, cx| {
            BranchPanel::new(workspace, window, cx)
        });
        cx.run_until_parked();
        panel.update(cx, |panel, cx| {
            panel.stale = true;
            panel.refresh_if_stale(cx);
        });
        cx.run_until_parked();
        let id = panel.read_with(cx, |panel, _| panel.repos[0].id);

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_delete_checkout(id, PathBuf::from(TARGET), "wt-a".into(), window, cx);
        });
        cx.run_until_parked();
        let (_, detail) = cx.pending_prompt().expect("the delete must prompt");
        assert!(
            detail.contains("Its branch wt-a stays unless you delete it too"),
            "the prompt names the branch it can take: {detail}"
        );
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();

        let mut branches = fs
            .with_git_state("/repos/zode/.git".as_ref(), false, |state| {
                state.branches.iter().cloned().collect::<Vec<_>>()
            })
            .expect("the repository has git state");
        branches.sort();
        branches
    }

    /// A repository with one linked worktree, `TARGET`, on a branch whose
    /// only commit the fake dates at the Unix epoch. `made_at` stamps the
    /// worktree's own git files; `None` leaves them as old as the commit.
    async fn panel_with_a_worktree_on_an_old_commit(
        made_at: Option<std::time::SystemTime>,
        cx: &mut TestAppContext,
    ) -> (
        gpui::Entity<BranchPanel>,
        RepositoryId,
        Arc<fs::FakeFs>,
        &mut VisualTestContext,
    ) {
        super::init_test(cx);
        let fs = fs::FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(
            "/repos/zode",
            serde_json::json!({ ".git": {}, "src": { "main.rs": "fn main() {}" } }),
        )
        .await;
        fs.insert_branches("/repos/zode/.git".as_ref(), &["main", "wt-a"]);
        // A commit the fake reports at the Unix epoch: decades without one.
        fs.with_git_state("/repos/zode/.git".as_ref(), false, |state| {
            state
                .refs
                .insert("refs/heads/wt-a".to_string(), "deadbeef".to_string());
        })
        .expect("the repository has git state");
        if let Some(made_at) = made_at {
            fs.set_next_mtime(made_at);
        }
        fs.add_linked_worktree_for_repo(
            "/repos/zode/.git".as_ref(),
            false,
            git::repository::Worktree {
                path: PathBuf::from(TARGET),
                ref_name: Some("refs/heads/wt-a".into()),
                sha: "deadbeef".into(),
                is_main: false,
                is_bare: false,
                is_prunable: false,
            },
        )
        .await;
        let project = project::Project::test(fs.clone(), ["/repos/zode".as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| workspace::Workspace::test_new(project, window, cx));
        let panel = workspace.update_in(cx, |workspace, window, cx| {
            BranchPanel::new(workspace, window, cx)
        });
        cx.run_until_parked();
        panel.update(cx, |panel, cx| {
            panel.stale = true;
            panel.refresh_if_stale(cx);
        });
        cx.run_until_parked();
        let id = panel.read_with(cx, |panel, _| panel.repos[0].id);

        (panel, id, fs, cx)
    }

    /// A worktree whose branch has gone a month without a commit is offered,
    /// and removed once the reader agrees; its branch stays.
    #[gpui::test]
    async fn cleaning_up_removes_an_idle_worktree_and_keeps_its_branch(cx: &mut TestAppContext) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_clean_up_worktrees(id, window, cx);
        });
        cx.run_until_parked();
        let (_, detail) = cx.pending_prompt().expect("the clean-up must ask first");
        assert!(detail.contains("• wt-a — untouched for"), "{detail}");
        cx.simulate_prompt_answer("Remove 1 Worktree");
        cx.run_until_parked();
        panel.update(cx, |panel, cx| panel.refresh_if_stale(cx));
        cx.run_until_parked();

        panel.read_with(cx, |panel, _| {
            assert!(
                !panel.repos[0]
                    .worktrees
                    .iter()
                    .any(|worktree| worktree.path.as_path() == std::path::Path::new(TARGET)),
                "the idle worktree was removed"
            );
        });
        let branches = fs
            .with_git_state("/repos/zode/.git".as_ref(), false, |state| {
                state.branches.contains("wt-a")
            })
            .expect("the repository has git state");
        assert!(branches, "its branch stays");
    }

    /// What changed while the question was open counts: a worktree somebody
    /// went back to is kept, and said to be.
    #[gpui::test]
    async fn cleaning_up_keeps_a_worktree_used_since_the_question(cx: &mut TestAppContext) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.upgrade())
            .expect("the window is open");

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_clean_up_worktrees(id, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());
        // Somebody commits there: Git rewrites the worktree's own index.
        fs.set_next_mtime(std::time::SystemTime::now());
        let git_dir = fs::Fs::load(fs.as_ref(), &std::path::Path::new(TARGET).join(".git"))
            .await
            .expect("a linked worktree has a .git file");
        let git_dir = git_dir.trim().trim_start_matches("gitdir:").trim();
        fs.insert_file(std::path::Path::new(git_dir).join("index"), vec![1])
            .await;
        cx.simulate_prompt_answer("Remove 1 Worktree");
        cx.run_until_parked();

        assert!(
            fs::Fs::is_dir(fs.as_ref(), std::path::Path::new(TARGET)).await,
            "it stays"
        );
        let told = workspace.read_with(cx, |workspace, _| workspace.notification_ids().len());
        assert_eq!(told, 1, "and the user is told");
    }

    /// Sizes are counted only when asked for, and the question comes back
    /// with them.
    #[gpui::test]
    async fn the_clean_up_counts_sizes_when_asked(cx: &mut TestAppContext) {
        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        fs.insert_file(std::path::Path::new(TARGET).join("big.bin"), vec![0; 2048])
            .await;

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_clean_up_worktrees(id, window, cx);
        });
        cx.run_until_parked();
        let (_, detail) = cx.pending_prompt().expect("the clean-up must ask first");
        assert!(
            !detail.contains("KiB"),
            "nothing is counted unasked: {detail}"
        );
        cx.simulate_prompt_answer("Show Sizes");
        cx.run_until_parked();

        let (_, detail) = cx.pending_prompt().expect("it asks again");
        assert!(detail.contains("2.0KiB"), "{detail}");
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());
        assert!(fs::Fs::is_file(fs.as_ref(), &std::path::Path::new(TARGET).join("big.bin")).await);
    }

    #[gpui::test]
    async fn the_size_of_a_worktree_is_shown_when_asked(cx: &mut TestAppContext) {
        let (panel, _id, _fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.upgrade())
            .expect("the window is open");
        let before = workspace.read_with(cx, |workspace, _| workspace.notification_ids().len());

        panel.update_in(cx, |panel, window, cx| {
            panel.show_checkout_size(TARGET.into(), "wt-a".to_string(), window, cx);
        });
        cx.run_until_parked();

        workspace.read_with(cx, |workspace, _| {
            assert_eq!(
                workspace.notification_ids().len(),
                before + 1,
                "the size is told, and the notice of measuring is gone"
            );
        });
    }

    /// A worktree made today from a branch whose last commit is decades old
    /// is new work: the clean-up must not offer it.
    #[gpui::test]
    async fn cleaning_up_leaves_a_worktree_made_today_from_an_old_commit(cx: &mut TestAppContext) {
        let (panel, id, _fs, cx) =
            panel_with_a_worktree_on_an_old_commit(Some(std::time::SystemTime::now()), cx).await;

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_clean_up_worktrees(id, window, cx);
        });
        cx.run_until_parked();
        assert!(
            cx.pending_prompt().is_none(),
            "nothing is offered for removal: {:?}",
            cx.pending_prompt()
        );
    }

    /// A worktree whose delete task fails is removed only when the user says
    /// so, from the row's menu and from the clean-up alike.
    #[gpui::test]
    async fn a_failed_delete_task_keeps_the_worktree_unless_told(cx: &mut TestAppContext) {
        use crate::delete_hook::fake_tasks::{Run, TASKS_JSON, Tasks};

        let (panel, id, fs, cx) = panel_with_a_worktree_on_an_old_commit(None, cx).await;
        fs.insert_tree(
            "/repos/zode/.zode",
            serde_json::json!({ "tasks.json": TASKS_JSON }),
        )
        .await;
        cx.run_until_parked();
        let tasks = Tasks::new(Run::Ends(1));
        let provider = tasks.clone();
        panel.update(cx, |panel, cx| {
            panel
                .workspace
                .update(cx, |workspace, _| workspace.set_terminal_provider(provider))
                .expect("the workspace is there");
        });
        let is_there = |cx: &mut VisualTestContext| {
            panel.update(cx, |panel, cx| {
                panel.stale = true;
                panel.refresh_if_stale(cx);
            });
            cx.run_until_parked();
            panel.read_with(cx, |panel, _| {
                panel.repos[0]
                    .worktrees
                    .iter()
                    .any(|worktree| worktree.path.as_path() == std::path::Path::new(TARGET))
            })
        };
        let answer_to = |question: &str, button: &str, cx: &mut VisualTestContext| {
            let (title, _) = cx.pending_prompt().expect("the user is asked");
            assert_eq!(title, question);
            cx.simulate_prompt_answer(button);
            cx.run_until_parked();
        };

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_delete_checkout(id, PathBuf::from(TARGET), "wt-a".into(), window, cx);
        });
        cx.run_until_parked();
        answer_to("Delete this worktree?", "Delete Worktree and Branch", cx);
        answer_to("Remove the worktree anyway?", "Cancel", cx);
        assert!(is_there(cx), "the row's delete was called off");

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_clean_up_worktrees(id, window, cx);
        });
        cx.run_until_parked();
        answer_to("Clean up worktrees?", "Remove 1 Worktree", cx);
        answer_to("Remove the worktree anyway?", "Cancel", cx);
        assert!(is_there(cx), "the clean-up left it");

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_clean_up_worktrees(id, window, cx);
        });
        cx.run_until_parked();
        answer_to("Clean up worktrees?", "Remove 1 Worktree", cx);
        answer_to("Remove the worktree anyway?", "Remove Anyway", cx);
        assert!(!is_there(cx));
        assert_eq!(tasks.spawned.borrow().len(), 3);
    }

    #[gpui::test]
    async fn deleting_a_checkout_with_its_branch_takes_the_branch(cx: &mut TestAppContext) {
        let branches =
            delete_a_checkout_on_a_branch_answering("Delete Worktree and Branch", cx).await;
        assert_eq!(branches, vec!["main".to_string()]);
    }

    #[gpui::test]
    async fn deleting_a_checkout_only_keeps_its_branch(cx: &mut TestAppContext) {
        let branches = delete_a_checkout_on_a_branch_answering("Delete Worktree Only", cx).await;
        assert_eq!(branches, vec!["main".to_string(), "wt-a".to_string()]);
    }

    /// The safety gate. `TARGET` is pinned first so a pruned pin is
    /// observable evidence that the delete ran at all -- proving cancel left
    /// it alone is only meaningful next to proof that answering would not
    /// have.
    #[gpui::test]
    async fn cancelling_takes_nothing(cx: &mut TestAppContext) {
        let (panel, id, cx) = panel_ready_to_delete(cx).await;
        let target = PathBuf::from(TARGET);

        panel.update(cx, |panel, cx| panel.toggle_pinned(&target, cx));

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_delete_checkout(id, target.clone(), "wt-a".into(), window, cx);
        });
        cx.run_until_parked();
        assert!(
            cx.pending_prompt().is_some(),
            "a delete must ask before it does anything"
        );
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();

        panel.read_with(cx, |panel, cx| {
            let pinned = panel.checkout_state.read(cx).pinned().to_vec();
            assert!(
                pinned.iter().any(|pinned| pinned == TARGET),
                "cancelling must not prune anything -- the pin from before the \
                 prompt has to still be there"
            );
        });
    }

    /// A worktree with no sessions in the store gets exactly today's prompt:
    /// two buttons, and the same sentence the old, session-blind code wrote.
    /// Proven by answering with the label the old code used -- if a third
    /// button had appeared, that label would not be the one at its index and
    /// the harness would panic identifying the mismatch.
    #[gpui::test]
    async fn a_checkout_with_no_sessions_shows_todays_two_buttons(cx: &mut TestAppContext) {
        let (panel, id, cx) = panel_ready_to_delete(cx).await;
        let target = PathBuf::from(TARGET);

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_delete_checkout(id, target.clone(), "wt-a".into(), window, cx);
        });
        cx.run_until_parked();

        let (_, detail) = cx.pending_prompt().expect("the delete must prompt");
        assert_eq!(detail, unlisted_detail());
        cx.simulate_prompt_answer("Delete");
        cx.run_until_parked();
    }

    /// "Delete Worktree Only" is unreachable without a session store to
    /// offer it (see the module doc for why), so this drives the same
    /// two-button `Some(0)` route `delete_choice_for` maps to
    /// `DeleteChoice::WorktreeOnly` regardless, and checks its two
    /// consequences: the pin is pruned, and the session store -- present,
    /// just never stocked with anything by this test -- is never asked to
    /// refresh.
    #[gpui::test]
    async fn worktree_only_prunes_state_without_touching_the_session_store(
        cx: &mut TestAppContext,
    ) {
        let (panel, id, cx) = panel_ready_to_delete(cx).await;
        let target = PathBuf::from(TARGET);

        panel.update_in(cx, |panel, _window, cx| {
            panel.toggle_pinned(&target, cx);
            panel.ensure_session_store(cx);
        });
        cx.run_until_parked();
        let generation_before = panel.read_with(cx, |panel, cx| {
            panel
                .session_store
                .as_ref()
                .expect("ensure_session_store just ran")
                .read(cx)
                .generation()
        });

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_delete_checkout(id, target.clone(), "wt-a".into(), window, cx);
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer("Delete");
        cx.run_until_parked();

        panel.read_with(cx, |panel, cx| {
            let pinned = panel.checkout_state.read(cx).pinned().to_vec();
            assert!(
                !pinned.iter().any(|pinned| pinned == TARGET),
                "the pin must be pruned once a delete actually ran"
            );
            assert_eq!(
                panel
                    .session_store
                    .as_ref()
                    .expect("still the same store")
                    .read(cx)
                    .generation(),
                generation_before,
                "a worktree-only delete must never ask the session store to refresh"
            );
        });
    }

    /// The removal git refuses must not crash the process, and must not take
    /// the pin down with it. `TARGET` was never registered as a worktree, so
    /// the fake repository's `remove_worktree` answers `Err` deterministically
    /// -- the same shape a real dirty tree produces against a real one.
    ///
    /// This is also the process-abort regression test: `report_failure` runs
    /// from a spawned closure specifically so this does not double-lease the
    /// workspace, and a panic here (rather than a clean failing assertion)
    /// is what that regression would look like.
    #[gpui::test]
    async fn a_failed_removal_prunes_and_reports_without_a_lease_panic(cx: &mut TestAppContext) {
        let (panel, id, cx) = panel_ready_to_delete(cx).await;
        let target = PathBuf::from(TARGET);
        panel.update(cx, |panel, cx| panel.toggle_pinned(&target, cx));

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_delete_checkout(id, target.clone(), "wt-a".into(), window, cx);
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer("Delete");
        cx.run_until_parked();

        panel.read_with(cx, |panel, cx| {
            let pinned = panel.checkout_state.read(cx).pinned().to_vec();
            assert!(
                !pinned.iter().any(|pinned| pinned == TARGET),
                "a failed removal still prunes the pin -- the checkout's own \
                 state does not wait on git to agree"
            );
        });
    }

    /// A stocked session inside the checkout under test, shaped like a real
    /// Claude row: `log_path` set is what makes `deletion()` answer `Trash`
    /// rather than `Nothing`, which is what makes the plan -- and so the
    /// third button -- non-empty at all.
    fn session_in(id: &str, cwd: PathBuf) -> SessionSummary {
        let log_path = cwd.join(format!("{id}.jsonl"));
        SessionSummary {
            id: Arc::from(id),
            agent: AgentKind::Claude,
            title: id.to_string(),
            preview: String::new(),
            preview_speaker: None,
            cwd,
            branch: None,
            model: None,
            updated_at: SystemTime::UNIX_EPOCH,
            log_path: Some(log_path),
            log_bytes: 1024,
        }
    }

    /// Stocks the shared session store with two sessions inside `TARGET` --
    /// one at its own root, one nested under it -- so "every one of those
    /// sessions" below has more than a single member to fail on. Waits out
    /// the store's real (empty) initial sweep first, the same ordering
    /// `worktree_only_prunes_state_without_touching_the_session_store` above
    /// already relies on, so that sweep landing later can never clobber the
    /// stocked index with an empty one.
    fn stock_sessions_inside_target(
        panel: &gpui::Entity<BranchPanel>,
        cx: &mut VisualTestContext,
    ) -> gpui::Entity<agent_ui::SessionStore> {
        panel.update(cx, |panel, cx| panel.ensure_session_store(cx));
        cx.run_until_parked();
        let store = panel
            .read_with(cx, |panel, _| panel.session_store.clone())
            .expect("ensure_session_store just ran");
        store.update(cx, |store, cx| {
            store.set_index_for_test(
                vec![
                    session_in("inside-root", PathBuf::from(TARGET)),
                    session_in("inside-nested", PathBuf::from(TARGET).join("nested")),
                ],
                cx,
            );
        });
        cx.run_until_parked();
        store
    }

    /// The button that promises to keep sessions has to actually keep them:
    /// both the checkout's own session and the one nested under it must still
    /// be in the store afterwards, not merely absent from what the prompt
    /// named.
    #[gpui::test]
    async fn worktree_only_leaves_every_session(cx: &mut TestAppContext) {
        let (panel, id, cx) = panel_ready_to_delete(cx).await;
        let target = PathBuf::from(TARGET);
        let store = stock_sessions_inside_target(&panel, cx);

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_delete_checkout(id, target.clone(), "wt-a".into(), window, cx);
        });
        cx.run_until_parked();

        // Proves the prompt actually saw the stocked sessions, so this test
        // is driving the non-empty, three-button branch and not the
        // no-sessions path `a_checkout_with_no_sessions_shows_todays_two_buttons`
        // already covers.
        let (_, detail) = cx.pending_prompt().expect("the delete must prompt");
        assert!(
            detail.contains("2 sessions"),
            "both stocked sessions must be counted, or this is not the branch \
             under test: {detail}"
        );
        cx.simulate_prompt_answer("Delete Worktree Only");
        cx.run_until_parked();

        store.read_with(cx, |store, _| {
            let ids: Vec<Arc<str>> = store
                .index()
                .sessions()
                .iter()
                .map(|session| session.id.clone())
                .collect();
            assert!(
                ids.iter().any(|id| id.as_ref() == "inside-root"),
                "the session at the checkout's own root must survive"
            );
            assert!(
                ids.iter().any(|id| id.as_ref() == "inside-nested"),
                "and so must the one nested inside it"
            );
        });
    }

    /// A collaboration guest's checkout offers no sessions to delete: its
    /// sessions are on a collaborator's machine, so the stocked sessions that
    /// spell the checkout's path are this machine's, merely sharing a path.
    #[gpui::test]
    async fn a_checkout_not_on_this_machine_plans_no_session_deletion(cx: &mut TestAppContext) {
        let (panel, id, cx) = panel_ready_to_delete(cx).await;
        let target = PathBuf::from(TARGET);
        stock_sessions_inside_target(&panel, cx);
        let project = panel
            .read_with(cx, |panel, _| panel.workspace.clone())
            .upgrade()
            .expect("the panel's workspace is still alive")
            .read_with(cx, |workspace, _| workspace.project().clone());
        project.update(cx, |project, _| project.mark_as_collab_for_testing());

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_delete_checkout(id, target.clone(), "wt-a".into(), window, cx);
        });
        cx.run_until_parked();

        let (_, detail) = cx.pending_prompt().expect("the delete must prompt");
        assert_eq!(
            detail,
            unlisted_detail(),
            "the local sessions that share the path must not be offered"
        );
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
    }

    /// `TARGET` is never registered as a worktree (see the module doc), so
    /// `remove_worktree` answers `Err` even when the reader presses the
    /// button that asks for sessions to go too --
    /// `confirm_delete_checkout` takes the same nothing-happened branch on a
    /// failed removal as it does for worktree-only, before a single session
    /// is read or a single tab is closed. Proven by pressing the destructive
    /// button and checking both the session store and an open agent tab came
    /// out untouched.
    #[gpui::test]
    async fn a_failed_removal_leaves_every_session(cx: &mut TestAppContext) {
        let (panel, id, cx) = panel_ready_to_delete(cx).await;
        let target = PathBuf::from(TARGET);
        let store = stock_sessions_inside_target(&panel, cx);
        let generation_before = store.read_with(cx, |store, _| store.generation());

        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.clone())
            .upgrade()
            .expect("the panel's workspace is still alive");
        workspace.update_in(cx, |workspace, window, cx| {
            agent_ui::AgentView::open_tracked(
                workspace,
                project::CLAUDE_CODE_AGENT_ID,
                Default::default(),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        let tabs_before = workspace.read_with(cx, |workspace, cx| {
            workspace.items_of_type::<agent_ui::AgentView>(cx).count()
        });
        assert_eq!(
            tabs_before, 1,
            "the tab this test guards must actually be open"
        );

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_delete_checkout(id, target.clone(), "wt-a".into(), window, cx);
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer("Delete Worktree and Sessions");
        cx.run_until_parked();

        store.read_with(cx, |store, _| {
            assert_eq!(
                store.generation(),
                generation_before,
                "a failed removal must never ask the session store to refresh \
                 or forget anything"
            );
            let ids: Vec<Arc<str>> = store
                .index()
                .sessions()
                .iter()
                .map(|session| session.id.clone())
                .collect();
            assert!(
                ids.iter().any(|id| id.as_ref() == "inside-root"),
                "no session goes down with a removal git itself refused"
            );
            assert!(ids.iter().any(|id| id.as_ref() == "inside-nested"));
        });
        workspace.read_with(cx, |workspace, cx| {
            assert_eq!(
                workspace.items_of_type::<agent_ui::AgentView>(cx).count(),
                1,
                "a removal git refused must not close any agent tab either"
            );
        });
    }
}

/// A single "Delete Session…" from the branch panel: the row has to leave the
/// panel with no manual refresh.
///
/// `agent_ui::delete_session` checks `path.exists()` on the host's real disk
/// before it asks the injected `Fs` to trash anything, so each fixture is a
/// real file under the temp directory that is also registered with the fake
/// filesystem.
mod single_delete {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::SystemTime;

    use agent_sessions::{AgentKind, SessionSummary};
    use gpui::{TestAppContext, VisualTestContext};
    use workspace::dock::Panel as _;

    use crate::branch_panel::panel::BranchPanel;
    use crate::branch_panel::tree::{AgentEntry, TreeRow};

    use super::panel_over_a_repo;

    const CHECKOUT: &str = "/repos/zode";

    struct RealLog(PathBuf);

    impl Drop for RealLog {
        fn drop(&mut self) {
            std::fs::remove_file(&self.0).ok();
        }
    }

    fn session_with_log(id: &str, log_path: PathBuf) -> SessionSummary {
        SessionSummary {
            id: Arc::from(id),
            agent: AgentKind::Claude,
            title: id.to_string(),
            preview: String::new(),
            preview_speaker: None,
            cwd: PathBuf::from(CHECKOUT),
            branch: None,
            model: None,
            updated_at: SystemTime::UNIX_EPOCH,
            log_path: Some(log_path),
            log_bytes: 16,
        }
    }

    fn listed_ids(panel: &BranchPanel) -> Vec<String> {
        panel
            .rows
            .iter()
            .filter_map(|row| match row {
                TreeRow::Worktree { agents, .. } => Some(agents.clone()),
                _ => None,
            })
            .flat_map(|agents| agents.iter().cloned().collect::<Vec<_>>())
            .filter_map(|entry| match entry {
                AgentEntry::Past { id, .. } => Some(id.to_string()),
                AgentEntry::Open { .. } => None,
            })
            .collect()
    }

    /// An active panel with its store swept once and settled, and one stocked
    /// session whose transcript exists on both disks.
    async fn panel_listing_one_session<'a>(
        cx: &'a mut TestAppContext,
        name: &str,
    ) -> (
        gpui::Entity<BranchPanel>,
        gpui::Entity<agent_ui::SessionStore>,
        SessionSummary,
        RealLog,
        &'a mut VisualTestContext,
    ) {
        let (panel, cx) = panel_over_a_repo(cx).await;
        panel.update_in(cx, |panel, window, cx| {
            panel.set_active(true, window, cx);
            panel.ensure_session_store(cx);
        });
        cx.run_until_parked();

        let log_path = std::env::temp_dir().join(format!(
            "zode-single-delete-{}-{name}.jsonl",
            std::process::id()
        ));
        std::fs::write(&log_path, "{}").expect("writing the real fixture must succeed");
        let real_log = RealLog(log_path.clone());

        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.clone())
            .upgrade()
            .expect("workspace still alive");
        let fake_fs = workspace.read_with(cx, |workspace, cx| {
            workspace.project().read(cx).fs().clone()
        });
        let fake = fake_fs.as_fake();
        if let Some(parent) = log_path.parent() {
            fake.insert_tree(parent, serde_json::json!({})).await;
        }
        fake.insert_file(&log_path, b"{}".to_vec()).await;

        let session = session_with_log(name, log_path);
        let store = panel
            .read_with(cx, |panel, _| panel.session_store.clone())
            .expect("ensure_session_store just ran");
        store.update(cx, |store, cx| {
            store.set_index_for_test(vec![session.clone()], cx);
        });
        cx.run_until_parked();
        panel.update_in(cx, |panel, _, cx| {
            panel.stale = true;
            panel.refresh_if_stale(cx);
        });
        panel.read_with(cx, |panel, _| {
            assert_eq!(
                listed_ids(panel),
                vec![name.to_string()],
                "the fixture must start out listed"
            );
        });
        (panel, store, session, real_log, cx)
    }

    /// A row whose session the store knows can be carried on in another agent,
    /// from the same submenu the history panel offers; one it does not know
    /// has nothing to hand over.
    #[gpui::test]
    async fn a_row_with_a_session_offers_continuing_in_another_agent(cx: &mut TestAppContext) {
        let (panel, _store, _session, _log, cx) = panel_listing_one_session(cx, "handoff").await;
        let labels = |id: &'static str, cx: &mut VisualTestContext| {
            let entry = AgentEntry::Past {
                label: "Fix the parser".into(),
                agent: project::CLAUDE_CODE_AGENT_ID.into(),
                id: id.into(),
                updated_at: SystemTime::UNIX_EPOCH,
                details: Default::default(),
            };
            let menu = panel.update_in(cx, |panel, window, cx| {
                panel.agent_context_menu(&entry, window, cx)
            });
            menu.read_with(cx, |menu, _| menu.submenu_labels())
        };
        let known = labels("handoff", cx);
        assert!(
            known
                .iter()
                .any(|label| label.as_ref() == "Continue in Another Agent"),
            "{known:?}"
        );
        let unknown = labels("nobody-has-this", cx);
        assert!(
            !unknown
                .iter()
                .any(|label| label.as_ref() == "Continue in Another Agent"),
            "{unknown:?}"
        );
    }

    /// Picking an agent opens a tab of that agent, in the directory the
    /// session ran in.
    #[gpui::test]
    async fn continuing_in_another_agent_opens_its_tab(cx: &mut TestAppContext) {
        let (panel, _store, _session, _log, cx) = panel_listing_one_session(cx, "handoff").await;
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.clone())
            .upgrade()
            .expect("workspace still alive");
        let entry = AgentEntry::Past {
            label: "Fix the parser".into(),
            agent: project::CLAUDE_CODE_AGENT_ID.into(),
            id: "handoff".into(),
            updated_at: SystemTime::UNIX_EPOCH,
            details: Default::default(),
        };
        panel.update_in(cx, |panel, window, cx| {
            panel.continue_in_another_agent(&entry, project::CODEX_AGENT_ID, window, cx)
        });
        cx.run_until_parked();
        let agents: Vec<String> = workspace.read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<agent_ui::AgentView>(cx)
                .map(|view| view.read(cx).agent_id().to_string())
                .collect()
        });
        assert_eq!(agents, vec![project::CODEX_AGENT_ID.to_string()]);
    }

    /// A row with a tab open on it can be deleted too, and the tab is closed
    /// with the session rather than left writing to a moved transcript.
    #[gpui::test]
    async fn deleting_an_open_row_closes_its_tab(cx: &mut TestAppContext) {
        use gpui::AppContext as _;
        let (panel, _store, _session, _log, cx) = panel_listing_one_session(cx, "open").await;
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.clone())
            .upgrade()
            .expect("workspace still alive");
        let view = workspace.update_in(cx, |workspace, window, cx| {
            let project = workspace.project().clone();
            let weak_workspace = workspace.weak_handle();
            let view = cx.new(|cx| {
                agent_ui::AgentView::test_new(
                    project::AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                    zode_actions::agent::AgentViewMode::Terminal,
                    project,
                    weak_workspace,
                    agent_ui::SessionOrigin::new(
                        agent_ui::SessionIntent::Tracked("open".into()),
                        None,
                    ),
                    cx,
                )
            });
            workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
            view
        });
        cx.run_until_parked();
        let entry = AgentEntry::Open {
            label: "Claude Code".into(),
            agent: project::CLAUDE_CODE_AGENT_ID.into(),
            view: view.downgrade(),
            details: Default::default(),
        };

        panel.update_in(cx, |panel, window, cx| {
            panel.delete_agent_session(&entry, window, cx)
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt(), "an open row's delete must confirm");
        cx.simulate_prompt_answer("Move to Trash");
        cx.run_until_parked();

        let still_open = workspace.read_with(cx, |workspace, cx| {
            workspace
                .items(cx)
                .any(|item| item.item_id() == view.entity_id())
        });
        assert!(!still_open, "the deleted session's tab must be closed");
    }

    /// A finished session is listed under the name it was given in a tab, and
    /// naming it redraws the list without waiting for a sweep.
    #[gpui::test]
    async fn a_finished_session_is_listed_under_its_name(cx: &mut TestAppContext) {
        let (panel, _store, session, _log, cx) =
            panel_listing_one_session(cx, "renamed-session").await;

        cx.update(|_, cx| {
            agent_ui::SessionNames::global(cx).update(cx, |names, cx| {
                names.set(session.id.clone(), Some("review".into()), cx)
            });
        });
        cx.run_until_parked();
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));

        let labels: Vec<String> = panel.read_with(cx, |panel, _| {
            panel
                .rows
                .iter()
                .filter_map(|row| match row {
                    TreeRow::Worktree { agents, .. } => Some(agents.clone()),
                    _ => None,
                })
                .flat_map(|agents| agents.iter().cloned().collect::<Vec<_>>())
                .filter_map(|entry| match entry {
                    AgentEntry::Past { label, .. } => Some(label.to_string()),
                    AgentEntry::Open { .. } => None,
                })
                .collect()
        });
        assert_eq!(labels, vec!["review".to_string()]);
    }

    fn start_delete(
        panel: &gpui::Entity<BranchPanel>,
        session: &SessionSummary,
        cx: &mut VisualTestContext,
    ) {
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.clone())
            .upgrade()
            .expect("workspace still alive");
        let session = session.clone();
        panel.update_in(cx, |_, window, cx| {
            agent_ui::delete_session(&workspace, &session, window, cx);
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer("Move to Trash");
        cx.run_until_parked();
    }

    /// A row's delete goes to the operation that deletes a session on its
    /// project's host. A collaboration guest's has no host here that could, so
    /// it is refused out loud rather than dropped without a word.
    #[gpui::test]
    async fn a_guest_rows_delete_is_refused_out_loud(cx: &mut TestAppContext) {
        let (panel, _store, _session, _log, cx) = panel_listing_one_session(cx, "guest").await;
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.clone())
            .upgrade()
            .expect("workspace still alive");
        let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
        project.update(cx, |project, _| project.mark_as_collab_for_testing());
        let entry = panel.read_with(cx, |panel, _| {
            panel
                .rows
                .iter()
                .filter_map(|row| match row {
                    TreeRow::Worktree { agents, .. } => Some(agents.clone()),
                    _ => None,
                })
                .flat_map(|agents| agents.iter().cloned().collect::<Vec<_>>())
                .find(|entry| matches!(entry, AgentEntry::Past { .. }))
                .expect("the fixture lists one finished session")
        });

        panel.update_in(cx, |panel, window, cx| {
            panel.delete_agent_session(&entry, window, cx)
        });
        cx.run_until_parked();

        assert!(!cx.has_pending_prompt(), "nothing is offered for deletion");
        let refusal = workspace::notifications::NotificationId::named(
            "Deleting sessions of a shared project is not supported".into(),
        );
        assert!(
            workspace.read_with(cx, |workspace, _| workspace
                .notification_ids()
                .contains(&refusal)),
            "the refusal is said, not swallowed"
        );
        panel.read_with(cx, |panel, _| {
            assert_eq!(listed_ids(panel), vec!["guest".to_string()]);
        });
    }

    /// The fold of a session's subagents is kept while the session is listed
    /// and forgotten once it is not, so the set does not grow forever.
    #[gpui::test]
    async fn folded_subagents_of_unlisted_sessions_are_forgotten(cx: &mut TestAppContext) {
        let (panel, _store, _session, _log, cx) = panel_listing_one_session(cx, "fold").await;
        let listed = panel.read_with(cx, |panel, _| {
            panel
                .rows
                .iter()
                .filter_map(|row| match row {
                    TreeRow::Worktree { agents, .. } => Some(agents.clone()),
                    _ => None,
                })
                .flat_map(|agents| agents.iter().cloned().collect::<Vec<_>>())
                .next()
                .map(|entry| BranchPanel::subagents_key(&entry))
                .expect("the fixture lists one session")
        });
        panel.update(cx, |panel, cx| {
            panel.collapsed_subagents.insert(listed.clone());
            panel
                .collapsed_subagents
                .insert("agent-session-long-gone".into());
            panel.stale = true;
            panel.refresh_if_stale(cx);
        });

        panel.read_with(cx, |panel, _| {
            assert_eq!(
                panel.collapsed_subagents,
                collections::HashSet::from_iter([listed]),
                "only the listed session's fold is kept"
            );
        });
    }

    /// Prompt answered, store idle.
    #[gpui::test]
    async fn the_row_leaves_the_panel_when_the_store_is_idle(cx: &mut TestAppContext) {
        let (panel, _store, session, _log, cx) = panel_listing_one_session(cx, "h1").await;

        start_delete(&panel, &session, cx);
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));

        panel.read_with(cx, |panel, _| {
            assert!(
                listed_ids(panel).is_empty(),
                "the deleted session must leave the branch panel with no refresh"
            );
        });
    }

    /// A sweep is in flight at the moment of the delete, so the store
    /// is scanning when the panel rebuilds. The held list for the checkout must
    /// not hand the deleted row back.
    #[gpui::test]
    async fn the_row_does_not_come_back_from_the_hold_while_a_sweep_runs(cx: &mut TestAppContext) {
        let (panel, store, _session, _log, cx) = panel_listing_one_session(cx, "h3").await;

        store.update(cx, |store, cx| {
            store.refresh(cx);
            store.forget("h3", cx);
        });
        assert!(store.read_with(cx, |store, _| store.is_scanning()));
        panel.update_in(cx, |panel, _, cx| {
            panel.stale = true;
            panel.refresh_if_stale(cx);
        });

        panel.read_with(cx, |panel, _| {
            assert!(
                listed_ids(panel).is_empty(),
                "a forgotten session must not be held over while a sweep runs"
            );
        });
        cx.run_until_parked();
    }

    /// The panel is hidden when the delete lands; rows must be right
    /// the moment it is shown again.
    #[gpui::test]
    async fn a_hidden_panel_shows_the_right_rows_once_active_again(cx: &mut TestAppContext) {
        let (panel, _store, session, _log, cx) = panel_listing_one_session(cx, "h4").await;

        panel.update_in(cx, |panel, window, cx| panel.set_active(false, window, cx));
        start_delete(&panel, &session, cx);
        panel.update_in(cx, |panel, window, cx| {
            panel.set_active(true, window, cx);
            panel.refresh_if_stale(cx);
        });

        panel.read_with(cx, |panel, _| {
            assert!(
                listed_ids(panel).is_empty(),
                "a delete made while the panel was hidden must not be listed on return"
            );
        });
    }

    /// A tab that is still open stays listed through the workspace's
    /// tab source, whatever the index says. Expected, not a bug: the tab is
    /// genuinely open.
    #[gpui::test]
    async fn an_open_tab_stays_listed_after_its_session_leaves_the_index(cx: &mut TestAppContext) {
        let (panel, store, _session, _log, cx) = panel_listing_one_session(cx, "h5").await;
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.clone())
            .upgrade()
            .expect("workspace still alive");
        workspace.update_in(cx, |workspace, window, cx| {
            agent_ui::AgentView::open_tracked(
                workspace,
                project::CLAUDE_CODE_AGENT_ID,
                Default::default(),
                window,
                cx,
            );
        });
        cx.run_until_parked();

        store.update(cx, |store, cx| store.forget("h5", cx));
        cx.run_until_parked();
        panel.update_in(cx, |panel, _, cx| {
            panel.stale = true;
            panel.refresh_if_stale(cx);
        });

        panel.read_with(cx, |panel, _| {
            let open_tabs = panel
                .rows
                .iter()
                .filter_map(|row| match row {
                    TreeRow::Worktree { agents, .. } => Some(agents.clone()),
                    _ => None,
                })
                .flat_map(|agents| agents.iter().cloned().collect::<Vec<_>>())
                .filter(|entry| matches!(entry, AgentEntry::Open { .. }))
                .count();
            assert_eq!(
                open_tabs, 1,
                "the open tab is listed independently of the index"
            );
            assert!(listed_ids(panel).is_empty());
        });
    }

    /// A refresh that arrives during a sweep is coalesced into a second sweep
    /// that starts with an empty record of what was forgotten. The deleted row
    /// must already be gone from the hold by then.
    #[gpui::test]
    async fn the_row_does_not_come_back_while_a_coalesced_second_sweep_runs(
        cx: &mut TestAppContext,
    ) {
        let (panel, store, _session, _log, cx) = panel_listing_one_session(cx, "rescan").await;

        store.update(cx, |store, cx| {
            store.refresh(cx);
            store.refresh(cx);
            store.forget("rescan", cx);
        });
        panel.update_in(cx, |panel, _, cx| {
            panel.stale = true;
            panel.refresh_if_stale(cx);
        });

        let generation_after_forget = store.read_with(cx, |store, _| store.generation());
        for _ in 0..1000 {
            if store.read_with(cx, |store, _| store.generation()) != generation_after_forget {
                break;
            }
            cx.executor().tick();
        }
        assert!(
            store.read_with(cx, |store, _| store.generation() != generation_after_forget
                && store.is_scanning()),
            "the first sweep must have landed with the second still running"
        );

        panel.update_in(cx, |panel, _, cx| {
            panel.stale = true;
            panel.refresh_if_stale(cx);
        });
        panel.read_with(cx, |panel, _| {
            assert!(
                listed_ids(panel).is_empty(),
                "a deleted row must not be redrawn from the hold while the second sweep runs"
            );
        });
        cx.run_until_parked();
    }
}

/// What the branch panel draws under an agent row: the subagents running right
/// now, and nothing else.
mod running_subagents {
    use std::sync::Arc;
    use std::time::SystemTime;

    use agent_sessions::SubagentSummary;
    use gpui::{TestAppContext, VisualTestContext};
    use workspace::dock::Panel as _;

    use super::{BranchPanel, panel_over_a_repo};
    use crate::branch_panel::tree::{AgentEntry, RowKey};

    fn background(id: &str) -> SubagentSummary {
        SubagentSummary {
            id: Arc::from(id),
            kind: Arc::from("reviewer"),
            description: Arc::from("Reads the diff"),
            tool_use_id: Arc::from(format!("toolu_{id}")),
            background: true,
            spawned_at: SystemTime::now(),
        }
    }

    /// A panel docked in a real window with one Claude tab open and the
    /// checkout's agent list expanded, so the card draws its agent row.
    pub(super) async fn panel_showing_an_agent(
        cx: &mut TestAppContext,
    ) -> (
        gpui::Entity<BranchPanel>,
        gpui::Entity<agent_ui::AgentView>,
        &mut VisualTestContext,
    ) {
        let (panel, cx) = panel_over_a_repo(cx).await;
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.clone())
            .upgrade()
            .expect("workspace still alive");

        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_panel(panel.clone(), window, cx);
            workspace.open_panel::<BranchPanel>(window, cx);
        });
        panel.update_in(cx, |panel, window, cx| {
            panel.set_active(true, window, cx);
            panel.ensure_session_store(cx);
        });
        cx.run_until_parked();

        workspace.update_in(cx, |workspace, window, cx| {
            agent_ui::AgentView::open_tracked(
                workspace,
                project::CLAUDE_CODE_AGENT_ID,
                Default::default(),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));

        let key = panel.read_with(cx, |panel, _| {
            let repo = &panel.repos[0];
            RowKey::WorktreeAgents(repo.id, Arc::from(repo.worktrees[0].path.as_path()))
        });
        panel.update(cx, |panel, cx| panel.toggle_row(key, cx));
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));

        let view = workspace.read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<agent_ui::AgentView>(cx)
                .next()
                .expect("the agent tab just opened")
        });
        view.update(cx, |view, cx| view.simulate_cli_alive(true, cx));
        cx.run_until_parked();
        (panel, view, cx)
    }

    /// Lets the window draw and publish the frame, which is what fills in
    /// `debug_bounds`: parking alone leaves it empty.
    pub(super) fn draw(cx: &mut VisualTestContext) {
        cx.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(800.)));
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn a_running_background_subagent_gets_one_row_with_a_typing_mark(
        cx: &mut TestAppContext,
    ) {
        let (_panel, view, cx) = panel_showing_an_agent(cx).await;

        view.update(cx, |view, cx| {
            view.simulate_subagent_pass(vec![background("agent-a")], &[], cx)
        });
        cx.run_until_parked();
        draw(cx);

        assert!(cx.debug_bounds("subagent-row:agent-a").is_some());
        assert!(
            cx.debug_bounds("subagent-spinner:agent-a").is_some(),
            "a running subagent spins"
        );
    }

    #[gpui::test]
    async fn a_subagent_that_stops_loses_its_row(cx: &mut TestAppContext) {
        let (_panel, view, cx) = panel_showing_an_agent(cx).await;
        let listed = vec![background("agent-a")];

        view.update(cx, |view, cx| {
            view.simulate_subagent_pass(listed.clone(), &[], cx)
        });
        draw(cx);
        assert!(cx.debug_bounds("subagent-row:agent-a").is_some());

        view.update(cx, |view, cx| {
            view.simulate_subagent_pass(listed, &[Arc::from("agent-a")], cx)
        });
        // No resize this time: the panel has to notice by itself, on its own
        // activity tick, which is what happens when a subagent stops in a
        // window nobody is touching. The resize above is only the first frame.
        cx.executor()
            .advance_clock(crate::branch_panel::lifecycle::ACTIVITY_TICK);
        cx.run_until_parked();

        assert!(
            cx.debug_bounds("subagent-row:agent-a").is_none(),
            "a finished subagent draws nothing"
        );
    }

    #[gpui::test]
    async fn a_tab_whose_cli_is_gone_draws_no_subagent_rows(cx: &mut TestAppContext) {
        let (_panel, view, cx) = panel_showing_an_agent(cx).await;
        view.update(cx, |view, cx| {
            view.simulate_subagent_pass(vec![background("agent-a")], &[], cx)
        });
        draw(cx);
        assert!(cx.debug_bounds("subagent-row:agent-a").is_some());

        view.update(cx, |view, cx| view.simulate_cli_alive(false, cx));
        cx.run_until_parked();
        draw(cx);

        assert!(
            view.read_with(cx, |view, cx| view.running_subagents(cx).next().is_none()),
            "the tracker still lists it as running; the tab's own state is what hides it"
        );
        assert!(cx.debug_bounds("subagent-row:agent-a").is_none());
    }

    #[gpui::test]
    async fn a_past_entry_in_the_panel_draws_no_subagent_rows(cx: &mut TestAppContext) {
        let (panel, cx) = panel_over_a_repo(cx).await;
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.clone())
            .upgrade()
            .expect("workspace still alive");
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_panel(panel.clone(), window, cx);
            workspace.open_panel::<BranchPanel>(window, cx);
        });
        panel.update_in(cx, |panel, window, cx| {
            panel.set_active(true, window, cx);
            panel.ensure_session_store(cx);
        });
        cx.run_until_parked();
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));

        // A session on disk and no tab open on it: the panel lists it as past.
        let store = panel
            .read_with(cx, |panel, _| panel.session_store.clone())
            .expect("the store was just created");
        store.update(cx, |store, cx| {
            store.set_index_for_test(
                vec![agent_sessions::SessionSummary {
                    id: Arc::from("old-session"),
                    agent: agent_sessions::AgentKind::Claude,
                    title: "an old session".into(),
                    preview: String::new(),
                    preview_speaker: None,
                    cwd: std::path::PathBuf::from("/repos/zode"),
                    branch: None,
                    model: None,
                    updated_at: SystemTime::now(),
                    log_path: None,
                    log_bytes: 0,
                }],
                cx,
            )
        });
        cx.run_until_parked();
        let key = panel.read_with(cx, |panel, _| {
            let repo = &panel.repos[0];
            RowKey::WorktreeAgents(repo.id, Arc::from(repo.worktrees[0].path.as_path()))
        });
        panel.update(cx, |panel, cx| panel.toggle_row(key, cx));
        panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));
        draw(cx);

        panel.read_with(cx, |panel, _| {
            let shown = panel.rows.iter().any(|row| match row {
                crate::branch_panel::tree::TreeRow::Worktree {
                    agents, expanded, ..
                } => *expanded && agents.iter().any(|agent| !agent.is_open()),
                _ => false,
            });
            assert!(
                shown,
                "the past session is on screen, or this proves nothing"
            );
        });
        assert!(
            cx.debug_bounds("subagent-row:agent-a").is_none()
                && cx.debug_bounds("subagent-spinner:agent-a").is_none()
        );
    }

    #[gpui::test]
    async fn the_others_stay_when_one_of_two_stops(cx: &mut TestAppContext) {
        let (_panel, view, cx) = panel_showing_an_agent(cx).await;
        let listed = vec![background("agent-a"), background("agent-b")];

        view.update(cx, |view, cx| {
            view.simulate_subagent_pass(listed.clone(), &[], cx)
        });
        draw(cx);
        assert!(cx.debug_bounds("subagent-row:agent-a").is_some());
        assert!(cx.debug_bounds("subagent-row:agent-b").is_some());

        view.update(cx, |view, cx| {
            view.simulate_subagent_pass(listed, &[Arc::from("agent-a")], cx)
        });
        draw(cx);

        assert!(cx.debug_bounds("subagent-row:agent-a").is_none());
        assert!(cx.debug_bounds("subagent-row:agent-b").is_some());
    }

    /// The row's state has a slot of its own, beside a logo that stays still.
    #[gpui::test]
    async fn the_state_mark_follows_the_tab(cx: &mut TestAppContext) {
        let (_panel, view, cx) = panel_showing_an_agent(cx).await;
        draw(cx);
        assert!(cx.debug_bounds("agent-state:Ready").is_some());

        view.update(cx, |view, cx| view.simulate_answering(true, cx));
        draw(cx);
        assert!(cx.debug_bounds("agent-state:Responding").is_some());
        assert!(cx.debug_bounds("agent-state:Ready").is_none());

        view.update(cx, |view, cx| view.simulate_approval(true, cx));
        draw(cx);
        assert!(
            cx.debug_bounds("agent-state:AwaitingApproval").is_some(),
            "a dialog waiting on the user outranks the reply in progress"
        );

        view.update(cx, |view, cx| view.simulate_cli_alive(false, cx));
        draw(cx);
        assert!(cx.debug_bounds("agent-state:Gone").is_some());
    }

    /// Folding a session's subagents hides their rows and says how many there
    /// are; unfolding brings them back.
    #[gpui::test]
    async fn a_sessions_subagents_fold_into_a_count(cx: &mut TestAppContext) {
        let (_panel, view, cx) = panel_showing_an_agent(cx).await;
        view.update(cx, |view, cx| {
            view.simulate_subagent_pass(vec![background("agent-a"), background("agent-b")], &[], cx)
        });
        draw(cx);
        assert!(cx.debug_bounds("subagent-row:agent-a").is_some());
        assert!(
            cx.debug_bounds("subagent-count:2").is_none(),
            "open by default"
        );

        let toggle = cx
            .debug_bounds("subagent-toggle")
            .expect("a session with subagents has a toggle");
        cx.simulate_click(
            toggle.origin + gpui::point(gpui::px(4.), gpui::px(4.)),
            gpui::Modifiers::default(),
        );
        draw(cx);
        assert!(cx.debug_bounds("subagent-row:agent-a").is_none());
        assert!(cx.debug_bounds("subagent-row:agent-b").is_none());
        assert!(cx.debug_bounds("subagent-count:2").is_some());

        let toggle = cx.debug_bounds("subagent-toggle").expect("still there");
        cx.simulate_click(
            toggle.origin + gpui::point(gpui::px(4.), gpui::px(4.)),
            gpui::Modifiers::default(),
        );
        draw(cx);
        assert!(cx.debug_bounds("subagent-row:agent-a").is_some());
    }

    /// A tab's row shows what its session's summary says: the last message and
    /// the model, and how long ago.
    #[test]
    fn an_open_rows_details_come_from_its_session() {
        let summary = |id: &str| agent_sessions::SessionSummary {
            id: Arc::from(id),
            agent: agent_sessions::AgentKind::Claude,
            title: "t".into(),
            preview: "  done with the parser  ".into(),
            preview_speaker: None,
            cwd: std::path::PathBuf::from("/repos/zode"),
            branch: None,
            model: Some("claude-opus".into()),
            updated_at: SystemTime::UNIX_EPOCH,
            log_path: None,
            log_bytes: 0,
        };
        let details = crate::branch_panel::tree::SessionDetails::from_summary(&summary("s"));
        assert_eq!(
            details.preview.as_ref().map(|text| text.as_ref()),
            Some("done with the parser")
        );
        assert_eq!(
            details.model.as_ref().map(|text| text.as_ref()),
            Some("claude-opus")
        );
        assert_eq!(details.updated_at, Some(SystemTime::UNIX_EPOCH));

        let blank = agent_sessions::SessionSummary {
            preview: "   ".into(),
            model: Some(String::new()),
            ..summary("s")
        };
        let details = crate::branch_panel::tree::SessionDetails::from_summary(&blank);
        assert_eq!(
            details.preview, None,
            "nothing to say leaves the slot empty"
        );
        assert_eq!(details.model, None);
    }

    #[gpui::test]
    async fn a_session_without_a_tab_shows_no_subagents(cx: &mut TestAppContext) {
        let (_panel, _view, cx) = panel_showing_an_agent(cx).await;
        let past = AgentEntry::Past {
            label: "an old session".into(),
            agent: project::CLAUDE_CODE_AGENT_ID.into(),
            id: Arc::from("old-session"),
            updated_at: SystemTime::now(),
            details: Default::default(),
        };

        cx.update(|_, cx| {
            assert!(
                past.running_subagents(cx).is_empty(),
                "a finished session has no running subagents to show"
            );
        });
    }
}

/// How the panel is drawn around its rows: the header, the repository heading,
/// the empty state, and the toggle on a checkout's agents.
///
/// Drawn in a real window because the claims are about geometry and about which
/// element a click lands on, and neither exists until `Render` has run.
mod panel_chrome {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;

    use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
    use workspace::dock::Panel as _;

    use super::running_subagents::{draw, panel_showing_an_agent};
    use super::{BranchPanel, panel, panel_over_a_repo};
    use crate::branch_panel::tree::RowKey;

    /// Docks the panel, makes it the active one and draws a frame.
    fn dock(panel: &Entity<BranchPanel>, cx: &mut VisualTestContext) {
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
        draw(cx);
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} was not drawn, so it cannot be clicked"));
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.run_until_parked();
        draw(cx);
    }

    fn row_is_open(panel: &Entity<BranchPanel>, key: &RowKey, cx: &mut VisualTestContext) -> bool {
        panel.read_with(cx, |panel, cx| panel.row_is_open(key, cx))
    }

    #[gpui::test]
    async fn the_header_is_as_tall_as_every_other_panel_header(cx: &mut TestAppContext) {
        let (panel, cx) = panel_over_a_repo(cx).await;
        dock(&panel, cx);

        let header = cx
            .debug_bounds("worktrees-header")
            .expect("the header was not drawn");
        let expected = cx.update(|_, cx| ui::Tab::container_height(cx));
        assert_eq!(
            header.size.height, expected,
            "a panel header is one tab bar tall, in every panel"
        );
    }

    #[gpui::test]
    async fn the_panel_ends_with_a_card_that_creates_a_worktree(cx: &mut TestAppContext) {
        let (panel, cx) = panel_over_a_repo(cx).await;
        dock(&panel, cx);

        let header = cx
            .debug_bounds("worktrees-header")
            .expect("the header was not drawn");
        let card = cx
            .debug_bounds("worktrees-create-card")
            .expect("the create-worktree card was not drawn");
        assert!(
            card.origin.y > header.origin.y + header.size.height,
            "the card sits below the header, at the foot of the list"
        );
    }

    async fn draw_a_linked_checkout(is_prunable: bool, cx: &mut TestAppContext) -> bool {
        use std::path::PathBuf;

        super::init_test(cx);
        let fs = fs::FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(
            "/repos/zode",
            serde_json::json!({ ".git": {}, "src": { "main.rs": "fn main() {}" } }),
        )
        .await;
        fs.insert_branches("/repos/zode/.git".as_ref(), &["main", "wt-a"]);
        fs.add_linked_worktree_for_repo(
            "/repos/zode/.git".as_ref(),
            false,
            git::repository::Worktree {
                path: PathBuf::from("/repos/zode-wt-a"),
                ref_name: Some("refs/heads/wt-a".into()),
                sha: "deadbeef".into(),
                is_main: false,
                is_bare: false,
                is_prunable: false,
            },
        )
        .await;
        if is_prunable {
            fs::Fs::remove_dir(
                fs.as_ref(),
                "/repos/zode-wt-a".as_ref(),
                fs::RemoveOptions {
                    recursive: true,
                    ignore_if_not_exists: true,
                },
            )
            .await
            .unwrap();
        }
        let project = project::Project::test(fs.clone(), ["/repos/zode".as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| workspace::Workspace::test_new(project, window, cx));
        let panel = workspace.update_in(cx, |workspace, window, cx| {
            BranchPanel::new(workspace, window, cx)
        });
        cx.run_until_parked();
        panel.update(cx, |panel, cx| {
            panel.stale = true;
            panel.refresh_if_stale(cx);
        });
        cx.run_until_parked();
        dock(&panel, cx);
        assert!(
            cx.debug_bounds("worktree-card").is_some(),
            "the checkout's card was not drawn, so neither answer below means anything"
        );
        cx.debug_bounds("worktree-path-missing").is_some()
    }

    #[gpui::test]
    async fn a_checkout_git_cannot_find_wears_a_path_missing_chip(cx: &mut TestAppContext) {
        assert!(
            draw_a_linked_checkout(true, cx).await,
            "a prunable checkout says its path is gone"
        );
    }

    #[gpui::test]
    async fn a_healthy_checkout_wears_no_path_missing_chip(cx: &mut TestAppContext) {
        assert!(
            !draw_a_linked_checkout(false, cx).await,
            "a checkout that exists carries no warning"
        );
    }

    /// The chevron and the row both toggle, so a click that reached both would
    /// open the repository and shut it again in one gesture.
    #[gpui::test]
    async fn clicking_the_disclosure_toggles_the_repository_once(cx: &mut TestAppContext) {
        let (panel, cx) = panel_over_a_repo(cx).await;
        dock(&panel, cx);
        let key = panel.read_with(cx, |panel, _| RowKey::Repo(panel.repos[0].id));

        assert!(row_is_open(&panel, &key, cx));
        click("repo-disclosure", cx);
        assert!(
            !row_is_open(&panel, &key, cx),
            "one click on the chevron closes the repository"
        );
        click("repo-disclosure", cx);
        assert!(
            row_is_open(&panel, &key, cx),
            "and the next one opens it again"
        );
    }

    #[gpui::test]
    async fn clicking_the_repository_row_toggles_it_too(cx: &mut TestAppContext) {
        let (panel, cx) = panel_over_a_repo(cx).await;
        dock(&panel, cx);
        let key = panel.read_with(cx, |panel, _| RowKey::Repo(panel.repos[0].id));

        click("repo-row", cx);
        assert!(
            !row_is_open(&panel, &key, cx),
            "the whole heading is the target, not only the chevron"
        );
    }

    /// Opening a list is not asking to switch to the checkout it sits in.
    #[gpui::test]
    async fn the_agents_disclosure_opens_the_list_without_switching_checkout(
        cx: &mut TestAppContext,
    ) {
        let (panel, _view, cx) = panel_showing_an_agent(cx).await;
        draw(cx);
        let switched = Rc::new(Cell::new(0usize));
        cx.update(|_, cx| {
            let switched = switched.clone();
            cx.on_action(move |_: &zode_actions::SwitchWorktree, _| {
                switched.set(switched.get() + 1)
            });
        });
        let key = panel.read_with(cx, |panel, _| {
            let repo = &panel.repos[0];
            RowKey::WorktreeAgents(repo.id, Arc::from(repo.worktrees[0].path.as_path()))
        });

        assert!(row_is_open(&panel, &key, cx));
        click("branch-agents-disclosure", cx);
        assert!(
            !row_is_open(&panel, &key, cx),
            "one click on the chevron closes the list"
        );
        click("branch-agents-disclosure", cx);
        assert!(row_is_open(&panel, &key, cx));
        assert_eq!(
            switched.get(),
            0,
            "the click must not fall through to the card and check the branch out"
        );
    }

    /// Going to an agent is not asking to switch to the branch or checkout its
    /// row sits in: a click that reached the card too would ask about a switch
    /// nobody requested, over an agent that has already opened.
    #[gpui::test]
    async fn clicking_an_agent_opens_it_without_switching_checkout(cx: &mut TestAppContext) {
        let (_panel, _view, cx) = panel_showing_an_agent(cx).await;
        draw(cx);
        let switched = Rc::new(Cell::new(0usize));
        cx.update(|_, cx| {
            let switched = switched.clone();
            cx.on_action(move |_: &zode_actions::SwitchWorktree, _| {
                switched.set(switched.get() + 1)
            });
        });

        click("agent-state:Ready", cx);
        assert_eq!(
            switched.get(),
            0,
            "the click must not fall through to the card around the agent"
        );
    }

    /// One glyph per meaning: worktrees are `GitWorktree` here, in the title bar
    /// and everywhere else they are drawn.
    #[gpui::test]
    async fn the_panel_is_registered_under_the_worktree_glyph(cx: &mut TestAppContext) {
        let (panel, cx) = panel(cx).await;

        let icon = cx.update(|window, cx| panel.read(cx).icon(window, cx));

        assert_eq!(icon, Some(ui::IconName::GitWorktree));
    }

    /// A project with no repository has nothing to list, and says so in the
    /// middle of the panel rather than in its corner.
    #[gpui::test]
    async fn an_empty_panel_centres_its_message(cx: &mut TestAppContext) {
        let (panel, cx) = panel(cx).await;
        dock(&panel, cx);

        let area = cx
            .debug_bounds("worktrees-empty")
            .expect("the empty state was not drawn");
        let message = cx
            .debug_bounds("worktrees-empty-message")
            .expect("the empty message was not drawn");
        assert!(
            (area.center().x - message.center().x).abs() < gpui::px(1.),
            "centred across the panel"
        );
        assert!(
            (area.center().y - message.center().y).abs() < gpui::px(1.),
            "and down it"
        );
    }
}

/// Re-reading the agent sessions on disk, asked for from one checkout's card.
///
/// Driven against a store installed over a provider this test controls, so a
/// session can appear on "disk" after the first sweep -- the case the reload
/// exists for: a session run from a terminal outside Zode.
mod reload_sessions {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime};

    use agent_sessions::{
        AgentCommand, AgentKind, Availability, Deletion, Fork, SessionCounts, SessionProvider,
        SessionSummary,
    };
    use gpui::{TestAppContext, VisualTestContext};
    use workspace::dock::Panel as _;

    use crate::branch_panel::panel::BranchPanel;

    use super::panel;

    const CHECKOUT: &str = "/repos/zode-wt-a";
    const OTHER_CHECKOUT: &str = "/repos/zode-wt-b";

    /// Lists whatever the test last put on its "disk".
    struct DiskProvider(Arc<Mutex<Vec<SessionSummary>>>);

    impl SessionProvider for DiskProvider {
        fn agent(&self) -> AgentKind {
            AgentKind::Claude
        }
        fn availability(&self) -> Availability {
            Availability::Ready
        }
        fn list(&self) -> anyhow::Result<Vec<SessionSummary>> {
            Ok(self
                .0
                .lock()
                .map_err(|_| anyhow::anyhow!("poisoned"))?
                .clone())
        }
        fn find(&self, _id: &str) -> anyhow::Result<Option<SessionSummary>> {
            Ok(None)
        }
        fn new_session_command(&self, _id: &str, _cwd: &Path) -> Option<AgentCommand> {
            None
        }
        fn counts(&self, _session: &SessionSummary) -> anyhow::Result<SessionCounts> {
            Ok(SessionCounts::default())
        }
        fn resume_command(&self, _s: &SessionSummary, _f: Fork) -> Option<AgentCommand> {
            None
        }
        fn deletion(&self, _session: &SessionSummary) -> Deletion {
            Deletion::Nothing
        }
    }

    fn session_in(id: &str, cwd: &str) -> SessionSummary {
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
            log_bytes: 0,
        }
    }

    /// A shown panel whose first sweep has already landed over an empty disk.
    async fn panel_after_first_sweep(
        cx: &mut TestAppContext,
    ) -> (
        gpui::Entity<BranchPanel>,
        Arc<Mutex<Vec<SessionSummary>>>,
        &mut VisualTestContext,
    ) {
        let (panel, cx) = panel(cx).await;
        let disk = Arc::new(Mutex::new(Vec::new()));
        cx.update(|_, cx| {
            agent_ui::SessionStore::install_global_for_test(
                vec![Arc::new(DiskProvider(disk.clone()))],
                cx,
            );
        });
        panel.update_in(cx, |panel, window, cx| {
            panel.set_active(true, window, cx);
            panel.ensure_session_store(cx);
        });
        cx.run_until_parked();
        (panel, disk, cx)
    }

    fn indexed_ids(panel: &gpui::Entity<BranchPanel>, cx: &mut VisualTestContext) -> Vec<String> {
        panel.read_with(cx, |panel, cx| {
            panel
                .session_store
                .as_ref()
                .expect("the panel's store exists once it has been drawn")
                .read(cx)
                .index()
                .sessions()
                .iter()
                .map(|session| session.id.to_string())
                .collect()
        })
    }

    /// The reload has to actually read the disk again: a session written after
    /// the first sweep shows up, where before it waited for a restart.
    #[gpui::test]
    async fn a_session_written_after_the_first_sweep_appears(cx: &mut TestAppContext) {
        let (panel, disk, cx) = panel_after_first_sweep(cx).await;
        assert!(indexed_ids(&panel, cx).is_empty());

        disk.lock()
            .expect("not poisoned")
            .push(session_in("from-a-terminal", CHECKOUT));
        panel.update(cx, |panel, cx| {
            panel.reload_sessions(PathBuf::from(CHECKOUT), cx)
        });
        cx.run_until_parked();

        assert_eq!(indexed_ids(&panel, cx), vec!["from-a-terminal"]);
    }

    /// The spinner belongs to the card that asked, stays up long enough to be
    /// seen even though this sweep lands at once, and then comes down.
    #[gpui::test]
    async fn the_spinner_is_on_the_asking_card_and_settles(cx: &mut TestAppContext) {
        let (panel, _disk, cx) = panel_after_first_sweep(cx).await;

        panel.update(cx, |panel, cx| {
            panel.reload_sessions(PathBuf::from(CHECKOUT), cx);
            assert!(panel.is_reloading_sessions(Path::new(CHECKOUT)));
            assert!(
                !panel.is_reloading_sessions(Path::new(OTHER_CHECKOUT)),
                "a card that did not ask must not spin"
            );
        });

        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            assert!(
                panel.is_reloading_sessions(Path::new(CHECKOUT)),
                "a sweep that lands at once still leaves the spinner up long enough to be seen"
            );
        });

        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            assert!(
                !panel.is_reloading_sessions(Path::new(CHECKOUT)),
                "the spinner must come down once the sweep is in"
            );
        });
    }

    /// The floor passing is not enough: while a sweep is still reading, the
    /// spinner stays, and it is the sweep landing that takes it down.
    ///
    /// Driven by hand rather than by the clock, because under the test
    /// executor a sweep always lands before any timer fires.
    #[gpui::test]
    async fn the_spinner_waits_for_a_sweep_still_in_flight(cx: &mut TestAppContext) {
        let (panel, _disk, cx) = panel_after_first_sweep(cx).await;

        panel.update(cx, |panel, cx| {
            panel.reload_sessions(PathBuf::from(CHECKOUT), cx);
            if let Some(reload) = panel.session_reload.as_mut() {
                reload.shown_long_enough = true;
            }
            panel.settle_session_reload(cx);
            assert!(
                panel.is_reloading_sessions(Path::new(CHECKOUT)),
                "the floor has passed but the sweep has not landed"
            );
        });

        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            assert!(
                !panel.is_reloading_sessions(Path::new(CHECKOUT)),
                "the sweep landing must take the spinner down by itself"
            );
        });
    }

    /// Asking again from another card moves the spinner there rather than
    /// leaving both spinning over one shared sweep.
    #[gpui::test]
    async fn asking_from_another_card_moves_the_spinner(cx: &mut TestAppContext) {
        let (panel, _disk, cx) = panel_after_first_sweep(cx).await;

        panel.update(cx, |panel, cx| {
            panel.reload_sessions(PathBuf::from(CHECKOUT), cx);
            panel.reload_sessions(PathBuf::from(OTHER_CHECKOUT), cx);
            assert!(!panel.is_reloading_sessions(Path::new(CHECKOUT)));
            assert!(panel.is_reloading_sessions(Path::new(OTHER_CHECKOUT)));
        });

        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        panel.read_with(cx, |panel, _| {
            assert!(panel.session_reload.is_none());
        });
    }

    /// The header's reload re-reads the sessions too, not only git: it is the
    /// panel-wide reload, and the sessions are half of what the panel shows.
    #[gpui::test]
    async fn the_header_reload_rereads_the_sessions(cx: &mut TestAppContext) {
        let (panel, disk, cx) = panel_after_first_sweep(cx).await;

        disk.lock()
            .expect("not poisoned")
            .push(session_in("from-a-terminal", CHECKOUT));
        panel.update(cx, |panel, cx| panel.reload(cx));
        cx.run_until_parked();

        assert_eq!(indexed_ids(&panel, cx), vec!["from-a-terminal"]);
    }
}

/// What GPUI keeps for a row between frames -- a press in flight, an animation's
/// clock -- is filed under the row's id and the ids above it. Rows keyed by
/// position hand that state to whichever session slides into the place.
mod agent_row_identity {
    use gpui::{Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext};
    use workspace::SaveIntent;

    use super::running_subagents::{draw, panel_showing_an_agent};

    fn row_selector(view: &Entity<agent_ui::AgentView>) -> &'static str {
        // `debug_bounds` wants `'static`; a leaked string per call is fine in a test.
        Box::leak(
            format!(
                "agent-row:{}",
                gpui::ElementId::from(("agent", view.entity_id()))
            )
            .into_boxed_str(),
        )
    }

    fn top_of(view: &Entity<agent_ui::AgentView>, cx: &mut VisualTestContext) -> f32 {
        let bounds = cx
            .debug_bounds(row_selector(view))
            .expect("every open tab has a row");
        f32::from(bounds.origin.y)
    }

    #[gpui::test]
    async fn a_press_does_not_finish_on_the_row_that_slid_under_it(cx: &mut TestAppContext) {
        let (panel, _first, cx) = panel_showing_an_agent(cx).await;
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.clone())
            .upgrade()
            .expect("workspace still alive");
        for _ in 0..2 {
            workspace.update_in(cx, |workspace, window, cx| {
                agent_ui::AgentView::open_tracked(
                    workspace,
                    project::CLAUDE_CODE_AGENT_ID,
                    Default::default(),
                    window,
                    cx,
                );
            });
            cx.run_until_parked();
        }
        let refresh = |cx: &mut VisualTestContext| {
            panel.update(cx, |panel, cx| panel.mark_stale(cx));
            panel.update_in(cx, |panel, _, cx| panel.refresh_if_stale(cx));
            draw(cx);
        };
        refresh(cx);

        let views = workspace.read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<agent_ui::AgentView>(cx)
                .collect::<Vec<_>>()
        });
        let mut by_height = views
            .into_iter()
            .map(|view| (top_of(&view, cx), view))
            .collect::<Vec<_>>();
        by_height.sort_by(|a, b| a.0.total_cmp(&b.0));
        let [above, pressed, slides_in]: [Entity<agent_ui::AgentView>; 3] = by_height
            .into_iter()
            .map(|(_, view)| view)
            .collect::<Vec<_>>()
            .try_into()
            .expect("three tabs were opened, so three rows are drawn");

        // In front already, so that the press finishing on the wrong row is the
        // only thing that can change which tab is.
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.activate_item(&pressed, true, true, window, cx);
        });
        cx.run_until_parked();

        let target = cx
            .debug_bounds(row_selector(&pressed))
            .expect("the row to press is drawn")
            .center();
        cx.simulate_mouse_move(target, None, Modifiers::default());
        cx.simulate_mouse_down(target, MouseButton::Left, Modifiers::default());

        above.update(cx, |view, cx| view.simulate_cli_alive(false, cx));
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.active_pane().update(cx, |pane, cx| {
                pane.close_item_by_id(above.entity_id(), SaveIntent::Skip, window, cx)
                    .detach_and_log_err(cx);
            });
        });
        cx.run_until_parked();
        refresh(cx);

        let slid = cx
            .debug_bounds(row_selector(&slides_in))
            .expect("the row below is still drawn");
        assert!(
            slid.contains(&target),
            "the row below must have slid up under the pointer, or this proves nothing"
        );
        cx.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();

        let active = workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item_as::<agent_ui::AgentView>(cx)
                .map(|view| view.entity_id())
        });
        assert_eq!(
            active,
            Some(pressed.entity_id()),
            "a press that began on one session finished on another"
        );
    }
}

/// Agent tabs open in a workspace other than the panel's own: another worktree
/// of the same repository, in the same window or in another one.
mod foreign_tabs {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::SystemTime;

    use agent_sessions::{AgentKind, SessionSummary};
    use fs::FakeFs;
    use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext, WindowHandle};
    use project::Project;
    use serde_json::json;
    use workspace::dock::Panel as _;
    use workspace::{MultiWorkspace, Workspace};

    use super::init_test;
    use crate::branch_panel::panel::BranchPanel;
    use crate::branch_panel::tree::{AgentActivity, AgentEntry};

    const MAIN: &str = "/repos/zode";
    const LINKED: &str = "/repos/zode-linked";

    struct Fixture {
        panel: Entity<BranchPanel>,
        window: WindowHandle<MultiWorkspace>,
        main: Entity<Workspace>,
        fs: Arc<FakeFs>,
        cx: VisualTestContext,
    }

    /// A repository with one linked worktree, and a panel for the workspace
    /// standing in the main checkout.
    async fn fixture(cx: &mut TestAppContext) -> Fixture {
        init_test(cx);
        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(
            MAIN,
            json!({
                ".git": { "worktrees": { "linked": {
                    "HEAD": "ref: refs/heads/linked",
                    "commondir": "../..",
                    "gitdir": "/repos/zode-linked/.git",
                } } },
                "src": { "main.rs": "fn main() {}" },
            }),
        )
        .await;
        fs.insert_tree(
            LINKED,
            json!({
                ".git": "gitdir: /repos/zode/.git/worktrees/linked",
                "src": { "main.rs": "fn main() {}" },
            }),
        )
        .await;
        let project = Project::test(fs.clone(), [MAIN.as_ref()], cx).await;
        let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let main = window
            .read_with(&cx, |multi, _| multi.workspace().clone())
            .expect("the window is open");
        let panel = main.update_in(&mut cx, |workspace, window, cx| {
            BranchPanel::new(workspace, window, cx)
        });
        cx.run_until_parked();
        panel.update_in(&mut cx, |panel, window, cx| {
            panel.set_active(true, window, cx);
            panel.ensure_session_store(cx);
        });
        // The first sweep has to land before a test stocks the index, or it
        // overwrites what the test put there.
        cx.run_until_parked();
        panel.update_in(&mut cx, |panel, _, cx| panel.refresh_if_stale(cx));
        assert_eq!(
            panel.read_with(&cx, |panel, _| panel.repos[0].worktrees.len()),
            2,
            "the fixture repository must list its linked worktree"
        );
        Fixture {
            panel,
            window,
            main,
            fs,
            cx,
        }
    }

    impl Fixture {
        /// A workspace for the linked worktree in the panel's own window.
        async fn second_workspace_in_the_window(&mut self) -> Entity<Workspace> {
            let project = Project::test(self.fs.clone(), [LINKED.as_ref()], &mut self.cx).await;
            self.window
                .update(&mut self.cx, |multi, window, cx| {
                    multi.test_enable_background_retention(cx);
                    multi.retain_active_workspace(cx);
                    multi.test_add_workspace(project, window, cx)
                })
                .expect("the window is open")
        }

        /// A window of its own holding the linked worktree.
        async fn second_window(&mut self) -> (WindowHandle<MultiWorkspace>, Entity<Workspace>) {
            let project = Project::test(self.fs.clone(), [LINKED.as_ref()], &mut self.cx).await;
            let window = self
                .cx
                .add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
            let workspace = window
                .read_with(&self.cx, |multi, _| multi.workspace().clone())
                .expect("the window is open");
            (window, workspace)
        }

        fn rebuild(&mut self) {
            self.panel.update_in(&mut self.cx, |panel, _, cx| {
                panel.stale = true;
                panel.refresh_if_stale(cx);
            });
        }

        fn open_entries_under(&mut self, checkout: &str) -> Vec<AgentEntry> {
            self.panel.read_with(&self.cx, |panel, _| {
                panel.repos[0]
                    .agents
                    .get(Path::new(checkout))
                    .map(|agents| agents.iter().filter(|a| a.is_open()).cloned().collect())
                    .unwrap_or_default()
            })
        }

        fn past_ids_under(&mut self, checkout: &str) -> Vec<String> {
            self.panel.read_with(&self.cx, |panel, _| {
                panel.repos[0]
                    .agents
                    .get(Path::new(checkout))
                    .map(|agents| {
                        agents
                            .iter()
                            .filter_map(|agent| match agent {
                                AgentEntry::Past { id, .. } => Some(id.to_string()),
                                AgentEntry::Open { .. } => None,
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            })
        }
    }

    fn tab_in(
        session: Option<&str>,
        workspace: &Entity<Workspace>,
        cx: &mut VisualTestContext,
    ) -> Entity<agent_ui::AgentView> {
        workspace.update_in(cx, |workspace, window, cx| {
            let project = workspace.project().clone();
            let weak_workspace = workspace.weak_handle();
            let intent = session.map_or(agent_ui::SessionIntent::Untracked, |id| {
                agent_ui::SessionIntent::Tracked(id.to_string().into())
            });
            let view = cx.new(|cx| {
                agent_ui::AgentView::test_new(
                    project::AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                    zode_actions::agent::AgentViewMode::Terminal,
                    project,
                    weak_workspace,
                    agent_ui::SessionOrigin::new(intent, None),
                    cx,
                )
            });
            workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
            view
        })
    }

    fn active_item_of(
        workspace: &Entity<Workspace>,
        cx: &mut VisualTestContext,
    ) -> Option<gpui::EntityId> {
        workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_pane()
                .read(cx)
                .active_item()
                .map(|item| item.item_id())
        })
    }

    fn finished_session(id: &str) -> SessionSummary {
        SessionSummary {
            id: Arc::from(id),
            agent: AgentKind::Claude,
            title: id.to_string(),
            preview: String::new(),
            preview_speaker: None,
            cwd: PathBuf::from(LINKED),
            branch: None,
            model: None,
            updated_at: SystemTime::UNIX_EPOCH,
            log_path: None,
            log_bytes: 0,
        }
    }

    #[gpui::test]
    async fn a_live_tab_in_another_worktrees_workspace_shows_under_that_worktree(
        cx: &mut TestAppContext,
    ) {
        let mut fixture = fixture(cx).await;
        let other = fixture.second_workspace_in_the_window().await;
        let tab = tab_in(Some("one"), &other, &mut fixture.cx);
        tab.update(&mut fixture.cx, |view, cx| {
            view.simulate_cli_alive(true, cx)
        });
        fixture.cx.run_until_parked();
        fixture.rebuild();

        let linked = fixture.open_entries_under(LINKED);
        assert_eq!(linked.len(), 1, "the tab belongs to the linked worktree");
        assert!(
            fixture.open_entries_under(MAIN).is_empty(),
            "and not to the checkout the panel's own workspace is in"
        );
        let activity = |fixture: &mut Fixture| fixture.cx.update(|_, cx| linked[0].activity(cx));
        assert_eq!(activity(&mut fixture), AgentActivity::Ready);

        tab.update(&mut fixture.cx, |view, cx| {
            view.simulate_answering(true, cx)
        });
        assert_eq!(activity(&mut fixture), AgentActivity::Responding);
        drop(tab);
    }

    #[gpui::test]
    async fn a_live_tab_in_another_window_shows_and_starts_the_activity_tick(
        cx: &mut TestAppContext,
    ) {
        let mut fixture = fixture(cx).await;
        let (_window, other) = fixture.second_window().await;
        assert!(
            fixture
                .panel
                .read_with(&fixture.cx, |panel, _| panel._activity_tick.is_none()),
            "nothing live yet"
        );
        let tab = tab_in(Some("one"), &other, &mut fixture.cx);
        tab.update(&mut fixture.cx, |view, cx| {
            view.simulate_cli_alive(true, cx)
        });
        fixture.cx.run_until_parked();
        fixture.rebuild();
        fixture
            .panel
            .update(&mut fixture.cx, |panel, cx| panel.track_agent_activity(cx));

        assert_eq!(fixture.open_entries_under(LINKED).len(), 1);
        assert!(
            fixture
                .panel
                .read_with(&fixture.cx, |panel, _| panel._activity_tick.is_some()),
            "a live tab elsewhere has a mark that must keep animating"
        );
        drop(tab);
    }

    #[gpui::test]
    async fn a_tab_opening_or_closing_elsewhere_rebuilds_the_panel(cx: &mut TestAppContext) {
        let mut fixture = fixture(cx).await;
        let other = fixture.second_workspace_in_the_window().await;
        fixture.rebuild();
        fixture.panel.read_with(&fixture.cx, |panel, _| {
            assert!(!panel.stale, "control: freshly rebuilt");
        });

        let tab = tab_in(Some("one"), &other, &mut fixture.cx);
        fixture.cx.run_until_parked();
        fixture.panel.read_with(&fixture.cx, |panel, _| {
            assert!(
                panel.stale,
                "a tab opening in another workspace must reach the panel"
            );
        });
        fixture.rebuild();
        assert_eq!(fixture.open_entries_under(LINKED).len(), 1);

        let pane = other.read_with(&fixture.cx, |workspace, _| workspace.active_pane().clone());
        let item_id = tab.entity_id();
        pane.update_in(&mut fixture.cx, |pane, window, cx| {
            pane.remove_item(item_id, true, true, window, cx);
        });
        drop(tab);
        fixture.cx.update(|_, _| {});
        fixture.cx.run_until_parked();
        fixture.panel.read_with(&fixture.cx, |panel, _| {
            assert!(
                panel.stale,
                "a tab closing in another workspace must reach the panel"
            );
        });
        fixture.rebuild();
        assert!(fixture.open_entries_under(LINKED).is_empty());
    }

    #[gpui::test]
    async fn a_tab_closing_elsewhere_asks_the_index_to_resweep(cx: &mut TestAppContext) {
        let mut fixture = fixture(cx).await;
        cx.update(|cx| {
            agent_ui::SessionStore::install_global_for_test(Vec::new(), cx);
        });
        fixture
            .panel
            .update(&mut fixture.cx, |panel, cx| panel.ensure_session_store(cx));
        fixture.cx.run_until_parked();
        let other = fixture.second_workspace_in_the_window().await;
        let tab = tab_in(Some("one"), &other, &mut fixture.cx);
        fixture.cx.run_until_parked();
        fixture.panel.read_with(&fixture.cx, |panel, cx| {
            assert!(
                !panel
                    .session_store
                    .as_ref()
                    .expect("store")
                    .read(cx)
                    .is_scanning(),
                "control: nothing has closed"
            );
        });

        let pane = other.read_with(&fixture.cx, |workspace, _| workspace.active_pane().clone());
        let item_id = tab.entity_id();
        pane.update_in(&mut fixture.cx, |pane, window, cx| {
            pane.remove_item(item_id, true, true, window, cx);
        });
        drop(tab);
        fixture.cx.update(|_, _| {});
        fixture.panel.read_with(&fixture.cx, |panel, cx| {
            assert!(
                panel
                    .session_store
                    .as_ref()
                    .expect("store")
                    .read(cx)
                    .is_scanning(),
                "a transcript lands on disk when any tab closes, not only this workspace's"
            );
        });
    }

    #[gpui::test]
    async fn a_foreign_tab_open_before_the_panel_still_asks_for_a_resweep_when_it_closes(
        cx: &mut TestAppContext,
    ) {
        let mut fixture = fixture(cx).await;
        let other = fixture.second_workspace_in_the_window().await;
        let tab = tab_in(Some("one"), &other, &mut fixture.cx);
        fixture.cx.run_until_parked();

        // Built after the tab, so nothing will ever announce it to this panel.
        let main = fixture.main.clone();
        fixture.panel = main.update_in(&mut fixture.cx, |workspace, window, cx| {
            BranchPanel::new(workspace, window, cx)
        });
        fixture
            .panel
            .update_in(&mut fixture.cx, |panel, window, cx| {
                panel.set_active(true, window, cx);
                panel.ensure_session_store(cx);
            });
        fixture.cx.run_until_parked();
        fixture.panel.read_with(&fixture.cx, |panel, cx| {
            assert!(
                !panel
                    .session_store
                    .as_ref()
                    .expect("store")
                    .read(cx)
                    .is_scanning(),
                "control: the first sweep has settled"
            );
        });

        let pane = other.read_with(&fixture.cx, |workspace, _| workspace.active_pane().clone());
        let item_id = tab.entity_id();
        pane.update_in(&mut fixture.cx, |pane, window, cx| {
            pane.remove_item(item_id, true, true, window, cx);
        });
        drop(tab);
        fixture.cx.update(|_, _| {});
        fixture.panel.read_with(&fixture.cx, |panel, cx| {
            assert!(
                panel
                    .session_store
                    .as_ref()
                    .expect("store")
                    .read(cx)
                    .is_scanning(),
                "a tab that was open before the panel existed must still be noticed closing"
            );
        });
    }

    #[gpui::test]
    async fn a_live_tab_in_another_repository_is_not_listed_here(cx: &mut TestAppContext) {
        let mut fixture = fixture(cx).await;
        fixture
            .fs
            .insert_tree("/elsewhere", json!({ "b.txt": "" }))
            .await;
        let project =
            Project::test(fixture.fs.clone(), ["/elsewhere".as_ref()], &mut fixture.cx).await;
        let window = fixture
            .cx
            .add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = window
            .read_with(&fixture.cx, |multi, _| multi.workspace().clone())
            .expect("the window is open");
        let store = fixture
            .panel
            .read_with(&fixture.cx, |panel, _| panel.session_store.clone())
            .expect("the fixture ensured the store");
        store.update(&mut fixture.cx, |store, cx| {
            store.set_index_for_test(vec![finished_session("one")], cx);
        });
        let tab = tab_in(Some("one"), &workspace, &mut fixture.cx);
        tab.update(&mut fixture.cx, |view, cx| {
            view.simulate_cli_alive(true, cx)
        });
        fixture.cx.run_until_parked();
        fixture.rebuild();

        assert!(fixture.open_entries_under(MAIN).is_empty());
        assert!(fixture.open_entries_under(LINKED).is_empty());
        assert_eq!(
            fixture.past_ids_under(LINKED),
            vec!["one".to_string()],
            "no row here stands for that tab, so the finished one stays"
        );
        drop(tab);
    }

    #[gpui::test]
    async fn an_open_foreign_session_is_not_listed_again_as_finished(cx: &mut TestAppContext) {
        let mut fixture = fixture(cx).await;
        let store = fixture
            .panel
            .read_with(&fixture.cx, |panel, _| panel.session_store.clone())
            .expect("the fixture ensured the store");
        store.update(&mut fixture.cx, |store, cx| {
            store.set_index_for_test(vec![finished_session("one")], cx);
        });
        fixture.cx.run_until_parked();
        fixture.rebuild();
        assert_eq!(
            fixture.past_ids_under(LINKED),
            vec!["one".to_string()],
            "control: with no tab the session is a finished one"
        );

        let (_window, other) = fixture.second_window().await;
        let tab = tab_in(Some("one"), &other, &mut fixture.cx);
        fixture.cx.run_until_parked();
        fixture.rebuild();
        assert_eq!(fixture.open_entries_under(LINKED).len(), 1);
        assert!(
            fixture.past_ids_under(LINKED).is_empty(),
            "the session is the open tab, not also a row to resume into a second copy"
        );
        drop(tab);
    }

    #[gpui::test]
    async fn clicking_an_open_row_brings_its_tab_forward_in_its_own_workspace(
        cx: &mut TestAppContext,
    ) {
        let mut fixture = fixture(cx).await;
        let other = fixture.second_workspace_in_the_window().await;
        let target = tab_in(Some("one"), &other, &mut fixture.cx);
        let neighbour = tab_in(None, &other, &mut fixture.cx);
        fixture.cx.run_until_parked();
        fixture.rebuild();
        assert_eq!(
            active_item_of(&other, &mut fixture.cx),
            Some(neighbour.entity_id())
        );
        // Another workspace is in front, as it is when the row is clicked.
        let main = fixture.main.clone();
        fixture
            .window
            .update(&mut fixture.cx, |multi, window, cx| {
                multi.activate(main, None, window, cx)
            })
            .expect("the window is open");
        let entry = fixture.open_entries_under(LINKED).remove(0);
        fixture
            .panel
            .update_in(&mut fixture.cx, |panel, window, cx| {
                panel.open_agent(&entry, window, cx);
            });
        fixture.cx.run_until_parked();

        assert_eq!(
            active_item_of(&other, &mut fixture.cx),
            Some(target.entity_id())
        );
        let active = fixture
            .window
            .read_with(&fixture.cx, |multi, _| multi.workspace().clone())
            .expect("window");
        assert_eq!(
            active, other,
            "the tab's workspace must be the window's active one"
        );
    }

    #[gpui::test]
    async fn clicking_an_open_row_reaches_a_tab_in_another_window(cx: &mut TestAppContext) {
        let mut fixture = fixture(cx).await;
        let (other_window, other) = fixture.second_window().await;
        let target = tab_in(Some("one"), &other, &mut fixture.cx);
        let neighbour = tab_in(None, &other, &mut fixture.cx);
        fixture.cx.run_until_parked();
        fixture.rebuild();
        assert_eq!(
            active_item_of(&other, &mut fixture.cx),
            Some(neighbour.entity_id())
        );

        let entry = fixture.open_entries_under(LINKED).remove(0);
        fixture
            .panel
            .update_in(&mut fixture.cx, |panel, window, cx| {
                panel.open_agent(&entry, window, cx);
            });
        fixture.cx.run_until_parked();

        assert_eq!(
            active_item_of(&other, &mut fixture.cx),
            Some(target.entity_id())
        );
        assert_eq!(
            fixture.cx.update(|_, cx| cx.active_window()),
            Some(other_window.into()),
            "the window holding the tab must come forward"
        );
    }
}

/// Switching the checkout's branch from a branch row, with an agent in it.
mod branch_switching {
    use std::path::Path;

    use gpui::{TestAppContext, VisualTestContext};

    use super::running_subagents::panel_showing_an_agent;
    use crate::branch_panel::branch_switch::StartOnBranch;
    use crate::branch_panel::panel::BranchPanel;
    use crate::branch_panel::tree::TreeRow;

    const DOT_GIT: &str = "/repos/zode/.git";

    fn fake_fs(
        panel: &gpui::Entity<BranchPanel>,
        cx: &mut VisualTestContext,
    ) -> std::sync::Arc<fs::FakeFs> {
        panel.read_with(cx, |panel, cx| {
            let workspace = panel.workspace.upgrade().expect("workspace alive");
            workspace.read(cx).project().read(cx).fs().as_fake()
        })
    }

    fn current_branch(fs: &fs::FakeFs) -> Option<String> {
        fs.with_git_state(Path::new(DOT_GIT), false, |state| {
            state.current_branch_name.clone()
        })
        .expect("the repository exists")
    }

    /// A panel with an agent tab open in the checkout, on `main`, with
    /// `feature` listed below the checkout to switch to.
    async fn panel_on_main(
        cx: &mut TestAppContext,
    ) -> (
        gpui::Entity<BranchPanel>,
        gpui::Entity<agent_ui::AgentView>,
        std::sync::Arc<fs::FakeFs>,
        &mut VisualTestContext,
    ) {
        let (panel, view, cx) = panel_showing_an_agent(cx).await;
        let fs = fake_fs(&panel, cx);
        fs.insert_branches(Path::new(DOT_GIT), &["main", "feature"]);
        cx.run_until_parked();
        panel.update_in(cx, |panel, _, cx| {
            panel.mark_stale(cx);
            panel.refresh_if_stale(cx);
        });
        let listed = panel.read_with(cx, |panel, _| {
            panel.rows.iter().any(
                |row| matches!(row, TreeRow::Branch { branch, .. } if branch.name() == "feature"),
            )
        });
        assert!(listed, "the branch to switch to is listed");
        (panel, view, fs, cx)
    }

    fn switch_to_feature(panel: &gpui::Entity<BranchPanel>, cx: &mut VisualTestContext) {
        panel.update_in(cx, |panel, window, cx| {
            let id = panel.repos[0].id;
            panel.switch_branch(id, "feature".into(), window, cx);
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn a_running_agent_makes_the_switch_ask_first_and_cancel_keeps_the_branch(
        cx: &mut TestAppContext,
    ) {
        let (panel, view, fs, cx) = panel_on_main(cx).await;
        switch_to_feature(&panel, cx);
        assert!(cx.has_pending_prompt(), "asked before the files move");
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert_eq!(current_branch(&fs).as_deref(), Some("main"));
        assert!(
            view.read_with(cx, |view, cx| view.is_working(cx)),
            "the agent is untouched"
        );
    }

    #[gpui::test]
    async fn switching_anyway_moves_the_checkout_and_leaves_the_agent_running(
        cx: &mut TestAppContext,
    ) {
        let (panel, view, fs, cx) = panel_on_main(cx).await;
        switch_to_feature(&panel, cx);
        cx.simulate_prompt_answer("Switch Anyway");
        cx.run_until_parked();
        assert_eq!(current_branch(&fs).as_deref(), Some("feature"));
        assert!(
            view.read_with(cx, |view, cx| view.is_working(cx)),
            "the tab and its CLI survive the switch"
        );
    }

    fn agent_tabs(panel: &gpui::Entity<BranchPanel>, cx: &mut VisualTestContext) -> usize {
        let workspace = panel
            .read_with(cx, |panel, _| panel.workspace.clone())
            .upgrade()
            .expect("workspace alive");
        workspace.read_with(cx, |workspace, cx| {
            workspace.items_of_type::<agent_ui::AgentView>(cx).count()
        })
    }

    fn has_branch(fs: &fs::FakeFs, name: &str) -> bool {
        fs.with_git_state(Path::new(DOT_GIT), false, |state| {
            state.branches.contains(name)
        })
        .expect("the repository exists")
    }

    /// Gives `feature` an upstream on `origin` that is `ahead`/`behind` it,
    /// with the remote's tip at `remote_tip`, and lists it again.
    fn track_origin(
        panel: &gpui::Entity<BranchPanel>,
        fs: &fs::FakeFs,
        ahead: u32,
        behind: u32,
        cx: &mut VisualTestContext,
    ) {
        fs.with_git_state(Path::new(DOT_GIT), true, |state| {
            state
                .remotes
                .insert("origin".into(), "git@example.com:zode.git".into());
            state
                .refs
                .insert("refs/heads/feature".into(), "local-tip".into());
            state
                .refs
                .insert("refs/remotes/origin/feature".into(), "remote-tip".into());
            state.branches.insert("origin/feature".into());
            state.upstreams.insert(
                "feature".into(),
                (
                    "refs/remotes/origin/feature".into(),
                    git::repository::UpstreamTrackingStatus { ahead, behind },
                ),
            );
        })
        .expect("the repository exists");
        cx.run_until_parked();
        panel.update_in(cx, |panel, _, cx| {
            panel.mark_stale(cx);
            panel.refresh_if_stale(cx);
        });
        cx.run_until_parked();
    }

    fn feature_tip(fs: &fs::FakeFs) -> Option<String> {
        fs.with_git_state(Path::new(DOT_GIT), false, |state| {
            state.refs.get("refs/heads/feature").cloned()
        })
        .expect("the repository exists")
    }

    fn run_on_feature(
        panel: &gpui::Entity<BranchPanel>,
        op: crate::branch_panel::remote::RemoteOp,
        cx: &mut VisualTestContext,
    ) {
        panel.update_in(cx, |panel, window, cx| {
            let id = panel.repos[0].id;
            panel.run_branch_op(id, "feature".into(), op, window, cx);
        });
        cx.run_until_parked();
    }

    /// Made from `origin/main` and tracking it, the branch must not end up
    /// there on a click.
    #[gpui::test]
    async fn pushing_a_branch_that_tracks_another_name_asks_first(cx: &mut TestAppContext) {
        let (panel, _view, fs, cx) = panel_on_main(cx).await;
        track_origin(&panel, &fs, 1, 0, cx);
        fs.with_git_state(Path::new(DOT_GIT), true, |state| {
            if let Some((name, _)) = state.upstreams.get_mut("feature") {
                *name = "refs/remotes/origin/main".into();
            }
        })
        .expect("the repository exists");
        panel.update_in(cx, |panel, _, cx| {
            panel.mark_stale(cx);
            panel.refresh_if_stale(cx);
        });
        cx.run_until_parked();
        let pushed = || {
            fs.with_git_state(Path::new(DOT_GIT), false, |state| {
                state.remote_refs.get("origin").cloned().unwrap_or_default()
            })
            .expect("the repository exists")
        };

        run_on_feature(&panel, crate::branch_panel::remote::RemoteOp::Push, cx);
        let (question, _) = cx.pending_prompt().expect("it asks first");
        assert_eq!(question, "Push feature to origin/main?");
        assert!(pushed().is_empty());
        cx.simulate_prompt_answer("Push to origin/feature");
        cx.run_until_parked();
        assert_eq!(
            pushed().keys().collect::<Vec<_>>(),
            ["refs/heads/feature"],
            "main is left alone"
        );
    }

    /// Pull on a branch no checkout has out moves it up to its upstream,
    /// without switching to it -- the agent's checkout stays on `main`.
    #[gpui::test]
    async fn pulling_a_branch_behind_its_remote_fast_forwards_it(cx: &mut TestAppContext) {
        let (panel, _view, fs, cx) = panel_on_main(cx).await;
        track_origin(&panel, &fs, 0, 2, cx);
        assert!(panel.read_with(cx, |panel, _| {
            panel.branch_has_upstream(panel.repos[0].id, "feature")
        }));

        run_on_feature(&panel, crate::branch_panel::remote::RemoteOp::Pull, cx);

        assert_eq!(feature_tip(&fs).as_deref(), Some("remote-tip"));
        assert_eq!(current_branch(&fs).as_deref(), Some("main"));
        assert!(
            !panel.read_with(cx, |panel, _| panel
                .is_running(crate::branch_panel::remote::RemoteOp::Pull)),
            "the pull is no longer in flight"
        );
    }

    /// A branch with commits of its own is never moved: that would drop them.
    #[gpui::test]
    async fn pulling_a_diverged_branch_leaves_it_where_it_is(cx: &mut TestAppContext) {
        let (panel, _view, fs, cx) = panel_on_main(cx).await;
        track_origin(&panel, &fs, 1, 2, cx);

        run_on_feature(&panel, crate::branch_panel::remote::RemoteOp::Pull, cx);

        assert_eq!(feature_tip(&fs).as_deref(), Some("local-tip"));
    }

    /// Fetch only reads the remote: the branch keeps its commit.
    #[gpui::test]
    async fn fetching_a_branch_does_not_move_it(cx: &mut TestAppContext) {
        let (panel, _view, fs, cx) = panel_on_main(cx).await;
        track_origin(&panel, &fs, 0, 2, cx);

        run_on_feature(&panel, crate::branch_panel::remote::RemoteOp::Fetch, cx);

        assert_eq!(feature_tip(&fs).as_deref(), Some("local-tip"));
    }

    /// With no upstream there is nothing to fetch or pull from.
    #[gpui::test]
    async fn a_branch_without_an_upstream_cannot_pull(cx: &mut TestAppContext) {
        let (panel, _view, fs, cx) = panel_on_main(cx).await;
        assert!(!panel.read_with(cx, |panel, _| {
            panel.branch_has_upstream(panel.repos[0].id, "feature")
        }));

        run_on_feature(&panel, crate::branch_panel::remote::RemoteOp::Pull, cx);

        assert_eq!(feature_tip(&fs), None);
        assert!(!panel.read_with(cx, |panel, _| {
            panel.is_running(crate::branch_panel::remote::RemoteOp::Pull)
        }));
    }

    /// "New Claude Code" on a branch switches first, then starts the agent --
    /// in that order, so it begins its work on the branch asked for.
    #[gpui::test]
    async fn a_new_agent_on_a_branch_starts_after_the_switch(cx: &mut TestAppContext) {
        let (panel, view, fs, cx) = panel_on_main(cx).await;
        view.update(cx, |view, cx| view.simulate_cli_alive(false, cx));
        let before = agent_tabs(&panel, cx);
        panel.update_in(cx, |panel, window, cx| {
            let id = panel.repos[0].id;
            panel.start_on_branch(
                id,
                "feature".into(),
                StartOnBranch::Agent(project::CLAUDE_CODE_AGENT_ID.to_string()),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        assert_eq!(current_branch(&fs).as_deref(), Some("feature"));
        assert_eq!(agent_tabs(&panel, cx), before + 1, "one new agent tab");
    }

    /// The safe way out of the prompt: the checkout and its agents stay put.
    #[gpui::test]
    async fn choosing_a_new_worktree_leaves_this_checkout_on_its_branch(cx: &mut TestAppContext) {
        let (panel, view, fs, cx) = panel_on_main(cx).await;
        switch_to_feature(&panel, cx);
        cx.simulate_prompt_answer("Open in New Worktree");
        cx.run_until_parked();
        assert_eq!(current_branch(&fs).as_deref(), Some("main"));
        assert!(view.read_with(cx, |view, cx| view.is_working(cx)));
    }

    #[gpui::test]
    async fn deleting_a_branch_asks_and_cancel_keeps_it(cx: &mut TestAppContext) {
        let (panel, _view, fs, cx) = panel_on_main(cx).await;
        let delete = |panel: &gpui::Entity<BranchPanel>, cx: &mut VisualTestContext| {
            panel.update_in(cx, |panel, window, cx| {
                let id = panel.repos[0].id;
                panel.confirm_delete_branch(id, "feature".into(), window, cx);
            });
            cx.run_until_parked();
        };
        delete(&panel, cx);
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert!(has_branch(&fs, "feature"));

        delete(&panel, cx);
        cx.simulate_prompt_answer("Delete");
        cx.run_until_parked();
        assert!(!has_branch(&fs, "feature"));
        assert_eq!(current_branch(&fs).as_deref(), Some("main"));
    }

    /// A pinned branch sorts above the more recent ones, and its pin goes when
    /// the branch does.
    #[gpui::test]
    async fn a_pinned_branch_sorts_first_and_loses_its_pin_when_deleted(cx: &mut TestAppContext) {
        let (panel, _view, fs, cx) = panel_on_main(cx).await;
        fs.insert_branches(Path::new(DOT_GIT), &["spike"]);
        cx.run_until_parked();
        let order = |panel: &gpui::Entity<BranchPanel>, cx: &mut VisualTestContext| {
            panel.update_in(cx, |panel, _, cx| {
                panel.mark_stale(cx);
                panel.refresh_if_stale(cx);
                panel.repos[0]
                    .local_branches
                    .iter()
                    .map(|branch| branch.name().to_string())
                    .collect::<Vec<_>>()
            })
        };
        let unpinned = order(&panel, cx);
        let last = unpinned.last().cloned().expect("two branches listed");
        assert_eq!(unpinned.len(), 2);

        panel.update_in(cx, |panel, _, cx| {
            let key =
                crate::branch_panel::branch_menu::branch_pin_key(&panel.repos[0].anchor, &last);
            panel.toggle_pinned(&key, cx);
        });
        assert_eq!(
            order(&panel, cx).first(),
            Some(&last),
            "the pinned one leads"
        );
        let id = panel.read_with(cx, |panel, _| panel.repos[0].id);
        assert!(panel.read_with(cx, |panel, cx| panel.branch_is_pinned(id, &last, cx)));

        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_delete_branch(id, last.clone(), window, cx);
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer("Delete");
        cx.run_until_parked();
        assert!(!panel.read_with(cx, |panel, cx| panel.branch_is_pinned(id, &last, cx)));
    }

    const MAIN_RS: &str = "/repos/zode/src/main.rs";
    const COMMITTED: &str = "fn main() {}";
    const EDITED: &str = "fn main() { edited }";

    /// Commits `src/main.rs` as it is, then edits it in the working tree.
    async fn edit_a_committed_file(fs: &fs::FakeFs, cx: &mut VisualTestContext) {
        fs.set_head_and_index_for_repo(
            Path::new(DOT_GIT),
            &[("src/main.rs", COMMITTED.to_string())],
        );
        fs.insert_file(MAIN_RS, EDITED.as_bytes().to_vec()).await;
        cx.run_until_parked();
    }

    fn main_rs(fs: &fs::FakeFs) -> String {
        String::from_utf8(fs.read_file_sync(MAIN_RS).expect("the file exists"))
            .expect("the file is text")
    }

    fn stashed_on(fs: &fs::FakeFs) -> Vec<Option<String>> {
        fs.with_git_state(Path::new(DOT_GIT), false, |state| {
            state
                .stash_entries
                .entries
                .iter()
                .map(|entry| entry.branch.clone())
                .collect()
        })
        .expect("the repository exists")
    }

    /// The checkout on `main` with an edit nobody committed and no agent at
    /// work in it.
    async fn edited_checkout_on_main(
        cx: &mut TestAppContext,
    ) -> (
        gpui::Entity<BranchPanel>,
        std::sync::Arc<fs::FakeFs>,
        &mut VisualTestContext,
    ) {
        let (panel, view, fs, cx) = panel_on_main(cx).await;
        view.update(cx, |view, cx| view.simulate_cli_alive(false, cx));
        edit_a_committed_file(&fs, cx).await;
        (panel, fs, cx)
    }

    /// The changes the panel's own view of the repository still lists, with
    /// every file the fake file system holds, to tell a stale status from a
    /// file the stash did not reach.
    fn listed_changes(
        panel: &gpui::Entity<BranchPanel>,
        fs: &fs::FakeFs,
        cx: &mut VisualTestContext,
    ) -> (Vec<String>, Vec<std::path::PathBuf>) {
        let changes = panel.read_with(cx, |panel, cx| {
            let id = panel.repos[0].id;
            let repo = panel.repository(id, cx).expect("the repository is open");
            repo.read(cx)
                .cached_status()
                .map(|entry| format!("{:?} {:?}", entry.repo_path, entry.status))
                .collect()
        });
        (changes, fs.files())
    }

    fn switch_to(panel: &gpui::Entity<BranchPanel>, branch: &str, cx: &mut VisualTestContext) {
        panel.update_in(cx, |panel, window, cx| {
            let id = panel.repos[0].id;
            panel.switch_branch(id, branch.into(), window, cx);
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn stash_and_switch_parks_the_changes_and_offers_them_back(cx: &mut TestAppContext) {
        let (panel, fs, cx) = edited_checkout_on_main(cx).await;
        switch_to(&panel, "feature", cx);
        assert!(cx.has_pending_prompt(), "uncommitted changes ask first");
        cx.simulate_prompt_answer("Stash & Switch");
        cx.run_until_parked();
        assert_eq!(current_branch(&fs).as_deref(), Some("feature"));
        assert_eq!(main_rs(&fs), COMMITTED, "the edit left the working tree");
        assert_eq!(stashed_on(&fs), vec![Some("main".to_string())]);
        let (changes, files) = listed_changes(&panel, &fs, cx);
        assert!(
            changes.is_empty(),
            "the checkout is clean after the stash; listed {changes:?}, files {files:?}"
        );

        switch_to(&panel, "main", cx);
        assert_eq!(current_branch(&fs).as_deref(), Some("main"));
        assert!(
            cx.has_pending_prompt(),
            "the stash made on main is offered back"
        );
        cx.simulate_prompt_answer("Restore");
        cx.run_until_parked();
        assert_eq!(main_rs(&fs), EDITED);
        assert!(stashed_on(&fs).is_empty());
    }

    /// The stash rewrites files, but the file events that would refresh the
    /// repository's status can come late: the switch back must still see the
    /// checkout as clean and offer the stash, not ask about changes it no
    /// longer has.
    #[gpui::test]
    async fn switching_back_before_file_events_arrive_offers_the_stash(cx: &mut TestAppContext) {
        let (panel, fs, cx) = edited_checkout_on_main(cx).await;
        switch_to(&panel, "feature", cx);
        fs.pause_events();
        cx.simulate_prompt_answer("Stash & Switch");
        cx.run_until_parked();
        assert_eq!(current_branch(&fs).as_deref(), Some("feature"));

        switch_to(&panel, "main", cx);
        assert_eq!(current_branch(&fs).as_deref(), Some("main"));
        cx.simulate_prompt_answer("Restore");
        cx.run_until_parked();
        assert_eq!(main_rs(&fs), EDITED);
        fs.unpause_events_and_flush();
        cx.run_until_parked();
    }

    /// Coming back with new edits stashes those first, which pushes the older
    /// stash down a place: the one offered back is still the one made on
    /// `main`, not the one just made on `feature`.
    #[gpui::test]
    async fn returning_with_new_edits_restores_the_stash_made_on_that_branch(
        cx: &mut TestAppContext,
    ) {
        let (panel, fs, cx) = edited_checkout_on_main(cx).await;
        switch_to(&panel, "feature", cx);
        cx.simulate_prompt_answer("Stash & Switch");
        cx.run_until_parked();

        const ON_FEATURE: &str = "fn main() { on feature }";
        fs.insert_file(MAIN_RS, ON_FEATURE.as_bytes().to_vec())
            .await;
        cx.run_until_parked();
        switch_to(&panel, "main", cx);
        cx.simulate_prompt_answer("Stash & Switch");
        cx.run_until_parked();
        assert_eq!(current_branch(&fs).as_deref(), Some("main"));
        cx.simulate_prompt_answer("Restore");
        cx.run_until_parked();

        assert_eq!(main_rs(&fs), EDITED, "main's own edit came back");
        assert_eq!(stashed_on(&fs), vec![Some("feature".to_string())]);
    }

    fn repository(
        panel: &gpui::Entity<BranchPanel>,
        cx: &mut VisualTestContext,
    ) -> gpui::Entity<project::git_store::Repository> {
        panel.update(cx, |panel, cx| {
            let id = panel.repos[0].id;
            panel.repository(id, cx).expect("the repository is open")
        })
    }

    /// A push over paths that match HEAD makes no entry, and must not be read
    /// as having made one: popping `stash@{0}` then would apply an older,
    /// unrelated stash.
    #[gpui::test]
    async fn a_stash_that_saves_nothing_is_not_mistaken_for_one(cx: &mut TestAppContext) {
        let (panel, fs, cx) = edited_checkout_on_main(cx).await;
        switch_to(&panel, "feature", cx);
        cx.simulate_prompt_answer("Stash & Switch");
        cx.run_until_parked();
        assert_eq!(stashed_on(&fs), vec![Some("main".to_string())]);

        // `src/main.rs` matches HEAD now, as a stale status would not know.
        let repo = repository(&panel, cx);
        let made = panel
            .update(cx, |_, cx| {
                cx.spawn(async move |_, cx| {
                    crate::branch_panel::branch_switch::stash_tracked(
                        &repo,
                        vec![
                            git::repository::RepoPath::new("src/main.rs").expect("a relative path"),
                        ],
                        "zode: switched away from main".into(),
                        cx,
                    )
                    .await
                })
            })
            .await
            .expect("the push succeeds");
        assert_eq!(made, None);
        assert_eq!(
            stashed_on(&fs),
            vec![Some("main".to_string())],
            "the older stash is untouched"
        );
    }

    /// Bringing changes along pops them on the branch; an older stash for that
    /// branch is not offered over them.
    #[gpui::test]
    async fn bringing_changes_along_offers_no_older_stash(cx: &mut TestAppContext) {
        let (panel, fs, cx) = edited_checkout_on_main(cx).await;
        // A stash for `feature`: made leaving it with an edit.
        switch_to(&panel, "feature", cx);
        cx.simulate_prompt_answer("Stash & Switch");
        cx.run_until_parked();
        fs.insert_file(MAIN_RS, b"fn main() { on feature }".to_vec())
            .await;
        cx.run_until_parked();
        switch_to(&panel, "main", cx);
        cx.simulate_prompt_answer("Stash & Switch");
        cx.run_until_parked();
        cx.simulate_prompt_answer("Not Now");
        cx.run_until_parked();

        fs.insert_file(MAIN_RS, b"fn main() { again }".to_vec())
            .await;
        cx.run_until_parked();
        switch_to(&panel, "feature", cx);
        cx.simulate_prompt_answer("Bring Changes Along");
        cx.run_until_parked();
        assert_eq!(current_branch(&fs).as_deref(), Some("feature"));
        assert_eq!(main_rs(&fs), "fn main() { again }");
        assert!(
            !cx.has_pending_prompt(),
            "nothing is offered over the changes brought"
        );
    }

    /// The question is asked with no agent at work; one that starts before
    /// it is answered must not have its edits stashed away.
    #[gpui::test]
    async fn an_agent_started_while_asking_blocks_the_stash(cx: &mut TestAppContext) {
        let (panel, view, fs, cx) = panel_on_main(cx).await;
        view.update(cx, |view, cx| view.simulate_cli_alive(false, cx));
        edit_a_committed_file(&fs, cx).await;
        switch_to(&panel, "feature", cx);
        assert!(cx.has_pending_prompt());
        view.update(cx, |view, cx| view.simulate_cli_alive(true, cx));
        cx.run_until_parked();
        cx.simulate_prompt_answer("Stash & Switch");
        cx.run_until_parked();
        assert_eq!(current_branch(&fs).as_deref(), Some("main"));
        assert_eq!(main_rs(&fs), EDITED);
        assert!(stashed_on(&fs).is_empty());
    }

    #[gpui::test]
    async fn not_now_leaves_the_stash_for_later(cx: &mut TestAppContext) {
        let (panel, fs, cx) = edited_checkout_on_main(cx).await;
        switch_to(&panel, "feature", cx);
        cx.simulate_prompt_answer("Stash & Switch");
        cx.run_until_parked();
        switch_to(&panel, "main", cx);
        cx.simulate_prompt_answer("Not Now");
        cx.run_until_parked();
        assert_eq!(main_rs(&fs), COMMITTED);
        assert_eq!(stashed_on(&fs), vec![Some("main".to_string())]);
    }

    #[gpui::test]
    async fn bringing_changes_along_moves_them_to_the_branch(cx: &mut TestAppContext) {
        let (panel, fs, cx) = edited_checkout_on_main(cx).await;
        switch_to(&panel, "feature", cx);
        cx.simulate_prompt_answer("Bring Changes Along");
        cx.run_until_parked();
        assert_eq!(current_branch(&fs).as_deref(), Some("feature"));
        assert_eq!(main_rs(&fs), EDITED);
        assert!(
            stashed_on(&fs).is_empty(),
            "nothing is left behind in the stash"
        );
        assert!(!cx.has_pending_prompt(), "nothing to offer back");
    }

    #[gpui::test]
    async fn cancel_on_uncommitted_changes_keeps_everything(cx: &mut TestAppContext) {
        let (panel, fs, cx) = edited_checkout_on_main(cx).await;
        switch_to(&panel, "feature", cx);
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert_eq!(current_branch(&fs).as_deref(), Some("main"));
        assert_eq!(main_rs(&fs), EDITED);
        assert!(stashed_on(&fs).is_empty());
    }

    /// With an agent at work, switching leaves its edits where they are: git
    /// carries them, and nothing is stashed out from under it.
    #[gpui::test]
    async fn with_an_agent_running_the_changes_are_never_stashed(cx: &mut TestAppContext) {
        let (panel, view, fs, cx) = panel_on_main(cx).await;
        edit_a_committed_file(&fs, cx).await;
        switch_to(&panel, "feature", cx);
        cx.simulate_prompt_answer("Switch Anyway");
        cx.run_until_parked();
        assert_eq!(current_branch(&fs).as_deref(), Some("feature"));
        assert_eq!(main_rs(&fs), EDITED);
        assert!(stashed_on(&fs).is_empty());
        assert!(view.read_with(cx, |view, cx| view.is_working(cx)));
    }

    /// Starting an agent on a branch never switches a busy checkout: the edit
    /// stays, and no question is asked -- the branch gets a worktree.
    #[gpui::test]
    async fn starting_an_agent_on_a_busy_checkout_leaves_it_alone(cx: &mut TestAppContext) {
        let (panel, fs, cx) = edited_checkout_on_main(cx).await;
        panel.update_in(cx, |panel, window, cx| {
            let id = panel.repos[0].id;
            panel.start_on_branch(
                id,
                "feature".into(),
                StartOnBranch::Agent(project::CLAUDE_CODE_AGENT_ID.to_string()),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());
        assert_eq!(current_branch(&fs).as_deref(), Some("main"));
        assert_eq!(main_rs(&fs), EDITED);
        assert!(stashed_on(&fs).is_empty());
    }

    /// Starts a pull on `feature` without running it, so a test can change
    /// the repository as another process would during a slow fetch.
    fn start_pull_on_feature(panel: &gpui::Entity<BranchPanel>, cx: &mut VisualTestContext) {
        panel.update_in(cx, |panel, window, cx| {
            let id = panel.repos[0].id;
            panel.run_branch_op(
                id,
                "feature".into(),
                crate::branch_panel::remote::RemoteOp::Pull,
                window,
                cx,
            );
        });
    }

    /// A commit made on the branch while its remote was fetched must survive:
    /// moving the ref to the upstream would orphan it.
    #[gpui::test]
    async fn a_branch_that_moves_during_the_fetch_is_not_overwritten(cx: &mut TestAppContext) {
        let (panel, _view, fs, cx) = panel_on_main(cx).await;
        track_origin(&panel, &fs, 0, 2, cx);

        start_pull_on_feature(&panel, cx);
        fs.with_git_state(Path::new(DOT_GIT), true, |state| {
            state
                .refs
                .insert("refs/heads/feature".into(), "committed-meanwhile".into());
        })
        .expect("the repository exists");
        cx.run_until_parked();

        assert_eq!(feature_tip(&fs).as_deref(), Some("committed-meanwhile"));
        assert!(!panel.read_with(cx, |panel, _| {
            panel.is_running(crate::branch_panel::remote::RemoteOp::Pull)
        }));
    }

    /// A branch checked out while its remote was fetched is left alone: moving
    /// it under that checkout would show its files as reverse changes.
    #[gpui::test]
    async fn a_branch_checked_out_during_the_fetch_is_not_moved(cx: &mut TestAppContext) {
        let (panel, _view, fs, cx) = panel_on_main(cx).await;
        track_origin(&panel, &fs, 0, 2, cx);

        start_pull_on_feature(&panel, cx);
        fs.with_git_state(Path::new(DOT_GIT), true, |state| {
            state.current_branch_name = Some("feature".into());
        })
        .expect("the repository exists");
        cx.run_until_parked();

        assert_eq!(feature_tip(&fs).as_deref(), Some("local-tip"));
    }

    /// A second switch asked for while one is still stashing, checking out or
    /// popping is ignored rather than run in the middle of it.
    #[gpui::test]
    async fn a_second_switch_while_one_runs_is_ignored(cx: &mut TestAppContext) {
        let (panel, view, fs, cx) = panel_on_main(cx).await;
        view.update(cx, |view, cx| view.simulate_cli_alive(false, cx));
        cx.run_until_parked();
        panel.update_in(cx, |panel, window, cx| {
            let id = panel.repos[0].id;
            panel.switch_branch(id, "feature".into(), window, cx);
            panel.switch_branch(id, "main".into(), window, cx);
        });
        cx.run_until_parked();
        assert_eq!(current_branch(&fs).as_deref(), Some("feature"));
        assert!(
            !panel.read_with(cx, |panel, _| panel.switching),
            "the guard is lifted once the switch ends"
        );

        switch_to(&panel, "main", cx);
        assert_eq!(current_branch(&fs).as_deref(), Some("main"));
    }

    /// A stash the user made on the branch is theirs: coming back to the
    /// branch must not offer it as one this panel made on leaving.
    #[gpui::test]
    async fn a_stash_made_by_hand_on_the_branch_is_not_offered(cx: &mut TestAppContext) {
        let (panel, fs, cx) = edited_checkout_on_main(cx).await;
        fs.with_git_state(Path::new(DOT_GIT), true, |state| {
            state.stash_entries = git::stash::GitStash {
                entries: vec![git::stash::StashEntry {
                    index: 0,
                    oid: git::Oid::from_bytes(&[7; 20]).expect("20 bytes"),
                    message: "1a2b3c4 work in progress".into(),
                    branch: Some("feature".into()),
                    timestamp: 0,
                }]
                .into(),
            };
        })
        .expect("the repository exists");
        cx.run_until_parked();

        switch_to(&panel, "feature", cx);
        cx.simulate_prompt_answer("Stash & Switch");
        cx.run_until_parked();
        assert_eq!(current_branch(&fs).as_deref(), Some("feature"));
        assert!(
            !cx.has_pending_prompt(),
            "the hand-made stash is not offered"
        );
        assert_eq!(
            stashed_on(&fs),
            vec![Some("main".to_string()), Some("feature".to_string())],
            "both stashes are kept"
        );
    }

    /// What was staged when the checkout left the branch is staged again when
    /// its changes come back.
    #[gpui::test]
    async fn restoring_puts_staged_changes_back_in_the_index(cx: &mut TestAppContext) {
        let (panel, fs, cx) = edited_checkout_on_main(cx).await;
        fs.set_index_for_repo(Path::new(DOT_GIT), &[("src/main.rs", EDITED.to_string())]);
        cx.run_until_parked();
        let staged = |fs: &fs::FakeFs| {
            fs.with_git_state(Path::new(DOT_GIT), false, |state| {
                state
                    .index_contents
                    .get(&git::repository::RepoPath::new("src/main.rs").expect("a relative path"))
                    .cloned()
            })
            .expect("the repository exists")
        };

        switch_to(&panel, "feature", cx);
        cx.simulate_prompt_answer("Stash & Switch");
        cx.run_until_parked();
        assert_eq!(staged(&fs).as_deref(), Some(COMMITTED));

        switch_to(&panel, "main", cx);
        cx.simulate_prompt_answer("Restore");
        cx.run_until_parked();
        assert_eq!(main_rs(&fs), EDITED);
        assert_eq!(staged(&fs).as_deref(), Some(EDITED), "still staged");
        assert!(stashed_on(&fs).is_empty());
    }

    /// A restore that conflicts names the files left with markers, and keeps
    /// the changes in the stash.
    #[gpui::test]
    async fn a_conflicting_restore_names_the_files_and_keeps_the_stash(cx: &mut TestAppContext) {
        let (panel, fs, cx) = edited_checkout_on_main(cx).await;
        fs.with_git_state(Path::new(DOT_GIT), true, |state| {
            state.simulated_stash_apply_conflicts =
                vec![git::repository::RepoPath::new("src/main.rs").expect("a relative path")];
        })
        .expect("the repository exists");
        let repo = repository(&panel, cx);
        let error = panel
            .update(cx, |_, cx| {
                cx.spawn(async move |_, cx| {
                    let oid = crate::branch_panel::branch_switch::stash_tracked(
                        &repo,
                        vec![
                            git::repository::RepoPath::new("src/main.rs").expect("a relative path"),
                        ],
                        "zode: switched away from main".into(),
                        cx,
                    )
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("no stash was made"))?;
                    crate::branch_panel::branch_switch::restore_stash(&repo, oid, cx).await
                })
            })
            .await
            .expect_err("the restore conflicts");
        let message = format!("{error:#}");
        assert!(message.contains("src/main.rs"), "{message}");
        assert!(message.contains("kept in the stash"), "{message}");
        assert_eq!(stashed_on(&fs), vec![Some("main".to_string())]);
    }

    #[gpui::test]
    async fn with_no_live_agent_the_switch_does_not_ask(cx: &mut TestAppContext) {
        let (panel, view, fs, cx) = panel_on_main(cx).await;
        view.update(cx, |view, cx| view.simulate_cli_alive(false, cx));
        cx.run_until_parked();
        switch_to_feature(&panel, cx);
        assert!(!cx.has_pending_prompt());
        assert_eq!(current_branch(&fs).as_deref(), Some("feature"));
    }
}

/// Stopping a dev server from its port chip. Only the confirm and report
/// paths are driven here: the pid is one no process holds, so nothing is
/// ever signalled; the identity check itself is unit-tested in
/// `process_footprint::listening_ports`.
mod stop_process {
    use std::path::PathBuf;

    use gpui::{TestAppContext, VisualTestContext};
    use process_footprint::listening_ports::{ListeningPort, ProcessIdentity};

    use crate::branch_panel::panel::BranchPanel;

    use super::panel_over_a_repo;

    /// Above any pid macOS or Linux hands out by default.
    const NO_SUCH_PID: u32 = 4_000_000;

    fn port() -> ListeningPort {
        ListeningPort {
            port: 3000,
            pid: NO_SUCH_PID,
            process_name: "node".into(),
            identity: Some(ProcessIdentity {
                name: "node".into(),
                start_time: 1,
            }),
        }
    }

    async fn panel_with_a_port(
        cx: &mut TestAppContext,
    ) -> (gpui::Entity<BranchPanel>, &mut VisualTestContext) {
        let (panel, cx) = panel_over_a_repo(cx).await;
        cx.run_until_parked();
        panel.update(cx, |panel, _| {
            panel
                .listening_ports
                .insert(PathBuf::from("/repos/zode"), vec![port()]);
        });
        (panel, cx)
    }

    fn failure_toast(panel: &gpui::Entity<BranchPanel>, cx: &mut VisualTestContext) -> bool {
        panel.read_with(cx, |panel, cx| {
            panel.workspace.upgrade().is_some_and(|workspace| {
                workspace
                    .read(cx)
                    .toast_layer()
                    .read(cx)
                    .active_toast::<notifications::status_toast::StatusToast>()
                    .is_some()
            })
        })
    }

    #[gpui::test]
    async fn cancelling_the_stop_leaves_the_port_alone(cx: &mut TestAppContext) {
        let (panel, cx) = panel_with_a_port(cx).await;
        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_stop_process(&port(), window, cx)
        });
        cx.run_until_parked();
        let (_, detail) = cx.pending_prompt().expect("a stop must ask first");
        assert!(detail.contains("SIGTERM"), "{detail}");
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();

        assert!(!failure_toast(&panel, cx), "nothing was attempted");
        panel.read_with(cx, |panel, _| {
            assert_eq!(
                panel.listening_ports.get(&PathBuf::from("/repos/zode")),
                Some(&vec![port()]),
                "the chip stays"
            );
        });
    }

    #[gpui::test]
    async fn a_stop_that_fails_is_reported_and_the_chip_stays(cx: &mut TestAppContext) {
        let (panel, cx) = panel_with_a_port(cx).await;
        panel.update_in(cx, |panel, window, cx| {
            panel.confirm_stop_process(&port(), window, cx)
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer("Stop Process");
        cx.run_until_parked();

        assert!(
            failure_toast(&panel, cx),
            "the refusal is said, not swallowed"
        );
        panel.read_with(cx, |panel, _| {
            assert!(
                panel
                    .listening_ports
                    .contains_key(&PathBuf::from("/repos/zode")),
                "a failed stop removes nothing"
            );
        });
    }
}
