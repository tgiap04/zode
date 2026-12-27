use std::{path::Path, path::PathBuf, sync::Arc};

use agent_ui::{AgentView, SessionIntent, SessionOrigin};
use fs::Fs as _;
use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use project::{FakeFs, Project};
use serde_json::json;
use util::path;
use workspace::{AppState, SaveIntent, item::test::TestItem};
use zode_actions::agent::AgentViewMode;

use super::*;
use crate::jump_rows::Target;

fn init_test(cx: &mut TestAppContext) -> Arc<AppState> {
    cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        super::init(cx);
        app_state
    })
}

struct Opened {
    window: WindowHandle<MultiWorkspace>,
    workspace: Entity<Workspace>,
    project: Entity<Project>,
}

/// A window on a new project at `root`.
async fn open_window(fs: &Arc<FakeFs>, root: &str, cx: &mut TestAppContext) -> Opened {
    if !fs.is_dir(Path::new(root)).await {
        fs.insert_tree(root, json!({ "a.txt": "" })).await;
    }
    let project = Project::test(fs.clone(), [Path::new(root)], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window is open");
    cx.run_until_parked();
    Opened {
        window,
        workspace,
        project,
    }
}

fn tab(title: &'static str, cx: &mut Context<TestItem>) -> TestItem {
    let mut item = TestItem::new(cx);
    item.tab_descriptions = Some(vec![title]);
    item
}

fn add_tab(opened: &Opened, title: &'static str, cx: &mut TestAppContext) -> Entity<TestItem> {
    let item = opened
        .window
        .update(cx, |_, window, cx| {
            let item = cx.new(|cx| tab(title, cx));
            opened.workspace.update(cx, |workspace, cx| {
                workspace.add_item_to_active_pane(Box::new(item.clone()), None, true, window, cx)
            });
            item
        })
        .expect("the window is open");
    cx.run_until_parked();
    item
}

fn add_agent_tab(opened: &Opened, cx: &mut TestAppContext) -> Entity<AgentView> {
    let view = opened
        .window
        .update(cx, |_, window, cx| {
            opened.workspace.update(cx, |workspace, cx| {
                let handle = workspace.weak_handle();
                let project = opened.project.clone();
                let view = cx.new(|cx| {
                    AgentView::test_new(
                        project::AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                        AgentViewMode::Terminal,
                        project,
                        handle,
                        SessionOrigin::new(SessionIntent::Tracked("session".into()), None),
                        cx,
                    )
                });
                workspace.add_item_to_active_pane(Box::new(view.clone()), None, false, window, cx);
                view
            })
        })
        .expect("the window is open");
    cx.run_until_parked();
    view
}

/// Opens the palette in `opened`'s window.
fn open_palette<'a>(
    opened: &Opened,
    cx: &'a mut TestAppContext,
) -> (Entity<Picker<JumpDelegate>>, &'a mut VisualTestContext) {
    let cx = VisualTestContext::from_window(opened.window.into(), cx).into_mut();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.dispatch_action(Toggle);
    cx.run_until_parked();
    let picker = opened.workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<JumpPalette>(cx)
            .expect("the palette is open")
            .read(cx)
            .picker
            .clone()
    });
    (picker, cx)
}

fn titles(picker: &Entity<Picker<JumpDelegate>>, cx: &mut VisualTestContext) -> Vec<String> {
    picker.read_with(cx, |picker, _| {
        picker
            .delegate
            .matches
            .iter()
            .map(|found| found.row.title.to_string())
            .collect()
    })
}

fn selected(picker: &Entity<Picker<JumpDelegate>>, cx: &mut VisualTestContext) -> Option<String> {
    picker.read_with(cx, |picker, _| {
        let delegate = &picker.delegate;
        delegate
            .matches
            .get(delegate.selected_index)
            .map(|found| found.row.title.to_string())
    })
}

fn row(picker: &Entity<Picker<JumpDelegate>>, title: &str, cx: &mut VisualTestContext) -> Arc<Row> {
    picker.read_with(cx, |picker, _| {
        picker
            .delegate
            .matches
            .iter()
            .find(|found| found.row.title.as_ref() == title)
            .unwrap_or_else(|| panic!("no entry called {title}"))
            .row
            .clone()
    })
}

fn type_words(picker: &Entity<Picker<JumpDelegate>>, words: &str, cx: &mut VisualTestContext) {
    picker.update_in(cx, |picker, window, cx| picker.set_query(words, window, cx));
    cx.run_until_parked();
}

fn look_again(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(REFRESH_INTERVAL);
    cx.run_until_parked();
}

fn choose(picker: &Entity<Picker<JumpDelegate>>, title: &str, cx: &mut VisualTestContext) {
    picker.update_in(cx, |picker, window, cx| {
        let index = picker
            .delegate
            .matches
            .iter()
            .position(|found| found.row.title.as_ref() == title)
            .unwrap_or_else(|| panic!("no entry called {title}"));
        picker.set_selected_index(index, None, false, window, cx);
    });
}

fn front_tab(opened: &Opened, cx: &mut VisualTestContext) -> Option<EntityId> {
    opened.workspace.read_with(cx, |workspace, cx| {
        workspace.active_item(cx).map(|item| item.item_id())
    })
}

#[gpui::test]
async fn every_tab_of_every_window_has_a_row(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let first = open_window(&fs, path!("/alpha"), cx).await;
    let second = open_window(&fs, path!("/beta"), cx).await;
    add_tab(&first, "one", cx);
    add_tab(&second, "two", cx);

    let (picker, cx) = open_palette(&first, cx);

    let one = row(&picker, "one", cx);
    assert_eq!((one.kind, one.project.as_ref()), (Kind::Tab, "alpha"));
    assert_eq!(row(&picker, "two", cx).project.as_ref(), "beta");
    assert_eq!(
        selected(&picker, cx).as_deref(),
        Some("two"),
        "the tab already in front is not the one preselected"
    );
}

#[gpui::test]
async fn waiting_agents_come_first_then_what_was_used_last(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let opened = open_window(&fs, path!("/alpha"), cx).await;
    let agent = add_agent_tab(&opened, cx);
    add_tab(&opened, "older", cx);
    add_tab(&opened, "newer", cx);
    let agent_title = agent.read_with(cx, |agent, _| agent.tab_label().to_string());

    let (picker, cx) = open_palette(&opened, cx);
    assert_eq!(
        titles(&picker, cx),
        ["newer", "older", agent_title.as_str()]
    );
    assert_eq!(row(&picker, &agent_title, cx).state, None);

    choose(&picker, "older", cx);
    agent.update(cx, |agent, cx| agent.simulate_approval(true, cx));
    look_again(cx);

    assert_eq!(
        titles(&picker, cx),
        [agent_title.as_str(), "newer", "older"]
    );
    let waiting = row(&picker, &agent_title, cx);
    assert_eq!(waiting.kind, Kind::Agent);
    assert_eq!(waiting.state, Some(AgentState::WaitsForYou));
    assert_eq!(
        selected(&picker, cx).as_deref(),
        Some("older"),
        "the selection follows its entry"
    );

    agent.update(cx, |agent, cx| {
        agent.simulate_approval(false, cx);
        agent.simulate_answering(true, cx);
    });
    look_again(cx);
    assert_eq!(
        row(&picker, &agent_title, cx).state,
        Some(AgentState::Working)
    );
}

#[gpui::test]
async fn typed_words_match_title_project_and_branch(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/service"), json!({ ".git": {}, "a.txt": "" }))
        .await;
    fs.set_branch_name(Path::new(path!("/service/.git")), Some("feature/search"));
    let service = open_window(&fs, path!("/service"), cx).await;
    let website = open_window(&fs, path!("/website"), cx).await;
    add_tab(&service, "handler", cx);
    add_tab(&website, "header", cx);

    let (picker, cx) = open_palette(&website, cx);
    type_words(&picker, "header", cx);
    assert_eq!(titles(&picker, cx), ["header"]);

    type_words(&picker, "webs head", cx);
    assert_eq!(titles(&picker, cx), ["header"]);

    type_words(&picker, "handler search", cx);
    assert_eq!(
        titles(&picker, cx).first().map(String::as_str),
        Some("handler")
    );

    type_words(&picker, "nothing like this", cx);
    assert_eq!(titles(&picker, cx), Vec::<String>::new());
}

#[gpui::test]
async fn the_list_follows_tabs_without_losing_the_words_or_the_selection(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let opened = open_window(&fs, path!("/alpha"), cx).await;
    add_tab(&opened, "note one", cx);
    let second = add_tab(&opened, "note two", cx);

    let (picker, cx) = open_palette(&opened, cx);
    type_words(&picker, "note", cx);
    choose(&picker, "note one", cx);

    opened
        .window
        .update(cx, |_, window, cx| {
            opened.workspace.update(cx, |workspace, cx| {
                let item = cx.new(|cx| tab("note three", cx));
                workspace.add_item_to_active_pane(Box::new(item), None, false, window, cx);
                let pane = workspace.active_pane().clone();
                pane.update(cx, |pane, cx| {
                    pane.close_item_by_id(second.entity_id(), SaveIntent::Skip, window, cx)
                        .detach();
                });
            });
        })
        .expect("the window is open");
    cx.run_until_parked();
    look_again(cx);

    let mut listed = titles(&picker, cx);
    listed.sort();
    assert_eq!(listed, ["note one", "note three"]);
    assert_eq!(selected(&picker, cx).as_deref(), Some("note one"));
    assert_eq!(picker.read_with(cx, |picker, cx| picker.query(cx)), "note");
}

#[gpui::test]
async fn choosing_a_tab_of_another_window_brings_that_window_forward(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let first = open_window(&fs, path!("/alpha"), cx).await;
    let second = open_window(&fs, path!("/beta"), cx).await;
    let wanted = add_tab(&second, "wanted", cx);
    add_tab(&second, "in front there", cx);
    add_tab(&first, "here", cx);

    let (picker, cx) = open_palette(&first, cx);
    choose(&picker, "wanted", cx);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();

    assert_eq!(front_tab(&second, cx), Some(wanted.entity_id()));
    assert_eq!(
        cx.update(|_, cx| cx.active_window()),
        Some(second.window.into())
    );
    let still_open = first.workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<JumpPalette>(cx).is_some()
    });
    assert!(!still_open);
}

#[gpui::test]
async fn a_tab_closed_while_listed_is_only_reported(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let opened = open_window(&fs, path!("/alpha"), cx).await;
    let doomed = add_tab(&opened, "doomed", cx);
    add_tab(&opened, "kept", cx);

    let (picker, cx) = open_palette(&opened, cx);
    choose(&picker, "doomed", cx);
    opened
        .window
        .update(cx, |_, window, cx| {
            let pane = opened.workspace.read(cx).active_pane().clone();
            pane.update(cx, |pane, cx| {
                pane.close_item_by_id(doomed.entity_id(), SaveIntent::Skip, window, cx)
                    .detach();
            });
        })
        .expect("the window is open");
    drop(doomed);
    cx.run_until_parked();
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();

    let said = opened
        .workspace
        .read_with(cx, |workspace, _| workspace.notification_ids().len());
    assert_eq!(said, 1);
}

async fn repository_with_a_worktree(fs: &Arc<FakeFs>) {
    fs.insert_tree(path!("/repo"), json!({ ".git": {}, "a.txt": "" }))
        .await;
    fs.set_branch_name(Path::new(path!("/repo/.git")), Some("main"));
    fs.add_linked_worktree_for_repo(
        Path::new(path!("/repo/.git")),
        true,
        git::repository::Worktree {
            path: PathBuf::from(path!("/worktrees/fix")),
            ref_name: Some("refs/heads/fix-it".into()),
            sha: "abc123".into(),
            is_main: false,
            is_bare: false,
            is_prunable: false,
        },
    )
    .await;
}

#[gpui::test]
async fn worktrees_are_listed_whether_open_or_not(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    repository_with_a_worktree(&fs).await;
    let repository = open_window(&fs, path!("/repo"), cx).await;
    let elsewhere = open_window(&fs, path!("/other"), cx).await;

    let (picker, cx) = open_palette(&elsewhere, cx);

    let closed = row(&picker, "fix", cx);
    assert_eq!(
        (closed.kind, closed.project.as_ref(), closed.branch.as_ref()),
        (Kind::Worktree, "repo", "fix-it")
    );
    choose(&picker, "repo", cx);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| cx.active_window()),
        Some(repository.window.into()),
        "a worktree already open is gone to"
    );
}

#[gpui::test]
async fn a_worktree_removed_while_listed_is_only_reported(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    repository_with_a_worktree(&fs).await;
    let repository = open_window(&fs, path!("/repo"), cx).await;

    let (picker, cx) = open_palette(&repository, cx);
    let Target::Worktree { .. } = row(&picker, "fix", cx).target else {
        panic!("a worktree entry goes to a worktree");
    };
    choose(&picker, "fix", cx);
    let target = row(&picker, "fix", cx).target.clone();
    fs.remove_worktree_for_repo(Path::new(path!("/repo/.git")), true, "refs/heads/fix-it")
        .await;
    cx.run_until_parked();
    let origin = repository.window.into();
    cx.update(|_, cx| cx.defer(move |cx| jump(target, origin, cx)));
    cx.run_until_parked();

    let said = repository
        .workspace
        .read_with(cx, |workspace, _| workspace.notification_ids().len());
    assert_eq!(said, 1);
}

#[gpui::test]
async fn recent_projects_that_are_not_open_are_listed_last(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let opened = open_window(&fs, path!("/alpha"), cx).await;
    add_tab(&opened, "one", cx);
    let (picker, cx) = open_palette(&opened, cx);

    let recent = |id, root: &str| Recent {
        id: workspace::WorkspaceId::from_i64(id),
        location: workspace::SerializedWorkspaceLocation::Local,
        paths: workspace::PathList::new(&[PathBuf::from(root)]),
    };
    opened.workspace.update(cx, |workspace, cx| {
        let palette = workspace
            .active_modal::<JumpPalette>(cx)
            .expect("the palette is open");
        palette.update(cx, |palette, _| {
            palette.recents = vec![recent(1, path!("/alpha")), recent(2, path!("/shelved"))];
        });
    });
    look_again(cx);

    assert_eq!(titles(&picker, cx), ["one", "shelved"]);
    assert_eq!(row(&picker, "shelved", cx).kind, Kind::RecentProject);
}

#[gpui::test]
async fn two_thousand_rows_are_matched_and_an_earlier_match_is_dropped(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let opened = open_window(&fs, path!("/alpha"), cx).await;
    let (picker, cx) = open_palette(&opened, cx);
    let rows = (0..2000)
        .map(|index| Row {
            key: RowKey::Recent(workspace::WorkspaceId::from_i64(index)),
            kind: Kind::RecentProject,
            title: format!("project {index}").into(),
            project: SharedString::default(),
            branch: SharedString::default(),
            state: None,
            target: Target::Recent(Recent {
                id: workspace::WorkspaceId::from_i64(index),
                location: workspace::SerializedWorkspaceLocation::Local,
                paths: workspace::PathList::new(&[PathBuf::from(path!("/x"))]),
            }),
        })
        .collect::<Vec<_>>();
    picker.update_in(cx, |picker, window, cx| {
        assert!(picker.delegate.set_rows(rows.clone()));
        assert!(!picker.delegate.set_rows(rows), "nothing changed");
        picker.set_query("project 1999", window, cx);
        picker.set_query("project 1234", window, cx);
    });
    cx.run_until_parked();

    assert_eq!(
        titles(&picker, cx).first().map(String::as_str),
        Some("project 1234")
    );
}
