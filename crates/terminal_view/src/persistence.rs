use anyhow::Result;
use async_recursion::async_recursion;
use collections::HashSet;
use futures::future::join_all;
use gpui::{AppContext as _, AsyncWindowContext, Axis, Entity, Task, WeakEntity};
use project::Project;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use ui::{App, Context, Window};
use util::ResultExt as _;

use db::{
    query,
    sqlez::{domain::Domain, statement::Statement, thread_safe_connection::ThreadSafeConnection},
    sqlez_macros::sql,
};
use workspace::{
    ItemHandle, ItemId, Member, Pane, PaneAxis, PaneGroup, SerializableItem as _, Workspace,
    WorkspaceDb, WorkspaceId,
};

use crate::{
    TerminalView,
    agent_resume::AgentSession,
    default_working_directory,
    terminal_panel::{TerminalPanel, new_terminal_pane},
};

pub(crate) fn serialize_pane_group(
    pane_group: &PaneGroup,
    active_pane: &Entity<Pane>,
    cx: &mut App,
) -> SerializedPaneGroup {
    build_serialized_pane_group(&pane_group.root, active_pane, cx)
}

fn build_serialized_pane_group(
    pane_group: &Member,
    active_pane: &Entity<Pane>,
    cx: &mut App,
) -> SerializedPaneGroup {
    match pane_group {
        Member::Axis(PaneAxis {
            axis,
            members,
            flexes,
            bounding_boxes: _,
        }) => SerializedPaneGroup::Group {
            axis: SerializedAxis(*axis),
            children: members
                .iter()
                .map(|member| build_serialized_pane_group(member, active_pane, cx))
                .collect::<Vec<_>>(),
            flexes: Some(flexes.lock().clone()),
        },
        Member::Pane(pane_handle) => {
            SerializedPaneGroup::Pane(serialize_pane(pane_handle, pane_handle == active_pane, cx))
        }
    }
}

fn serialize_pane(pane: &Entity<Pane>, active: bool, cx: &mut App) -> SerializedPane {
    let mut items_to_serialize = HashSet::default();
    let pane = pane.read(cx);
    let children = pane
        .items()
        .filter_map(|item| {
            let terminal_view = item.act_as::<TerminalView>(cx)?;
            // A tab the workspace keeps out of its own layout is kept out of
            // this one too: restored here it would be a local shell standing
            // in for whatever the tab showed.
            item.to_serializable_item_handle(cx)?;
            if terminal_view.read(cx).terminal().read(cx).task().is_some() {
                None
            } else {
                let id = item.item_id().as_u64();
                items_to_serialize.insert(id);
                Some(id)
            }
        })
        .collect::<Vec<_>>();
    let active_item = pane
        .active_item()
        .map(|item| item.item_id().as_u64())
        .filter(|active_id| items_to_serialize.contains(active_id));

    let pinned_count = pane.pinned_count();
    SerializedPane {
        active,
        children,
        active_item,
        pinned_count,
    }
}

pub(crate) fn deserialize_terminal_panel(
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    database_id: WorkspaceId,
    serialized_panel: SerializedTerminalPanel,
    window: &mut Window,
    cx: &mut App,
) -> Task<anyhow::Result<Entity<TerminalPanel>>> {
    window.spawn(cx, async move |cx| {
        let terminal_panel = workspace.update_in(cx, |workspace, window, cx| {
            cx.new(|cx| TerminalPanel::new(workspace, window, cx))
        })?;
        match &serialized_panel.items {
            SerializedItems::NoSplits(item_ids) => {
                let items = deserialize_terminal_views(
                    database_id,
                    project,
                    workspace,
                    item_ids.as_slice(),
                    cx,
                )
                .await;
                let active_item = serialized_panel.active_item_id;
                terminal_panel.update_in(cx, |terminal_panel, window, cx| {
                    terminal_panel.active_pane.update(cx, |pane, cx| {
                        populate_pane_items(pane, items, active_item, window, cx);
                    });
                })?;
            }
            SerializedItems::WithSplits(serialized_pane_group) => {
                let center_pane = deserialize_pane_group(
                    workspace,
                    project,
                    terminal_panel.clone(),
                    database_id,
                    serialized_pane_group,
                    cx,
                )
                .await;
                if let Some((center_group, active_pane)) = center_pane {
                    terminal_panel.update(cx, |terminal_panel, _| {
                        terminal_panel.center = PaneGroup::with_root(center_group);
                        terminal_panel.active_pane =
                            active_pane.unwrap_or_else(|| terminal_panel.center.first_pane());
                    });
                }
            }
        }

        Ok(terminal_panel)
    })
}

fn populate_pane_items(
    pane: &mut Pane,
    items: Vec<Entity<TerminalView>>,
    active_item: Option<u64>,
    window: &mut Window,
    cx: &mut Context<Pane>,
) {
    let mut item_index = pane.items_len();
    let mut active_item_index = None;
    for item in items {
        if Some(item.item_id().as_u64()) == active_item {
            active_item_index = Some(item_index);
        }
        pane.add_item(Box::new(item), false, false, None, window, cx);
        item_index += 1;
    }
    if let Some(index) = active_item_index {
        pane.activate_item(index, false, false, window, cx);
    }
}

#[async_recursion(?Send)]
async fn deserialize_pane_group(
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    panel: Entity<TerminalPanel>,
    workspace_id: WorkspaceId,
    serialized: &SerializedPaneGroup,
    cx: &mut AsyncWindowContext,
) -> Option<(Member, Option<Entity<Pane>>)> {
    match serialized {
        SerializedPaneGroup::Group {
            axis,
            flexes,
            children,
        } => {
            let mut current_active_pane = None;
            let mut members = Vec::new();
            for child in children {
                if let Some((new_member, active_pane)) = deserialize_pane_group(
                    workspace.clone(),
                    project.clone(),
                    panel.clone(),
                    workspace_id,
                    child,
                    cx,
                )
                .await
                {
                    members.push(new_member);
                    current_active_pane = current_active_pane.or(active_pane);
                }
            }

            if members.is_empty() {
                return None;
            }

            if members.len() == 1 {
                return Some((members.remove(0), current_active_pane));
            }

            Some((
                Member::Axis(PaneAxis::load(axis.0, members, flexes.clone())),
                current_active_pane,
            ))
        }
        SerializedPaneGroup::Pane(serialized_pane) => {
            let active = serialized_pane.active;

            let pane = panel
                .update_in(cx, |terminal_panel, window, cx| {
                    new_terminal_pane(
                        workspace.clone(),
                        project.clone(),
                        terminal_panel.active_pane.read(cx).is_zoomed(),
                        window,
                        cx,
                    )
                })
                .log_err()?;
            let active_item = serialized_pane.active_item;
            let pinned_count = serialized_pane.pinned_count;
            let new_items = deserialize_terminal_views(
                workspace_id,
                project.clone(),
                workspace.clone(),
                serialized_pane.children.as_slice(),
                cx,
            );
            cx.spawn({
                let pane = pane.downgrade();
                async move |cx| {
                    let new_items = new_items.await;

                    let items = pane.update_in(cx, |pane, window, cx| {
                        populate_pane_items(pane, new_items, active_item, window, cx);
                        pane.set_pinned_count(pinned_count.min(pane.items_len()));
                        pane.items_len()
                    });
                    // Avoid blank panes in splits
                    if items.is_ok_and(|items| items == 0) {
                        let working_directory = workspace
                            .update(cx, |workspace, cx| default_working_directory(workspace, cx))
                            .ok()
                            .flatten();
                        let terminal = project
                            .update(cx, |project, cx| {
                                project.create_tab_terminal(working_directory, cx)
                            })
                            .await
                            .log_err();
                        let Some(terminal) = terminal else {
                            return;
                        };
                        pane.update_in(cx, |pane, window, cx| {
                            let terminal_view = Box::new(cx.new(|cx| {
                                TerminalView::new(
                                    terminal,
                                    workspace.clone(),
                                    Some(workspace_id),
                                    project.downgrade(),
                                    window,
                                    cx,
                                )
                            }));
                            pane.add_item(terminal_view, true, false, None, window, cx);
                        })
                        .ok();
                    }
                }
            })
            .await;
            Some((Member::Pane(pane.clone()), active.then_some(pane)))
        }
    }
}

fn deserialize_terminal_views(
    workspace_id: WorkspaceId,
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    item_ids: &[u64],
    cx: &mut AsyncWindowContext,
) -> impl Future<Output = Vec<Entity<TerminalView>>> + use<> {
    let deserialized_items = join_all(item_ids.iter().filter_map(|item_id| {
        cx.update(|window, cx| {
            TerminalView::deserialize(
                project.clone(),
                workspace.clone(),
                workspace_id,
                *item_id,
                window,
                cx,
            )
        })
        .ok()
    }));
    async move {
        deserialized_items
            .await
            .into_iter()
            .filter_map(|item| item.log_err())
            .collect()
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SerializedTerminalPanel {
    pub items: SerializedItems,
    // A deprecated field, kept for backwards compatibility for the code before terminal splits were introduced.
    pub active_item_id: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum SerializedItems {
    // The data stored before terminal splits were introduced.
    NoSplits(Vec<u64>),
    WithSplits(SerializedPaneGroup),
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum SerializedPaneGroup {
    Pane(SerializedPane),
    Group {
        axis: SerializedAxis,
        flexes: Option<Vec<f32>>,
        children: Vec<SerializedPaneGroup>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SerializedPane {
    pub active: bool,
    pub children: Vec<u64>,
    pub active_item: Option<u64>,
    #[serde(default)]
    pub pinned_count: usize,
}

#[derive(Debug)]
pub(crate) struct SerializedAxis(pub Axis);

impl Serialize for SerializedAxis {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self.0 {
            Axis::Horizontal => serializer.serialize_str("horizontal"),
            Axis::Vertical => serializer.serialize_str("vertical"),
        }
    }
}

impl<'de> Deserialize<'de> for SerializedAxis {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        match s.as_str() {
            "horizontal" => Ok(SerializedAxis(Axis::Horizontal)),
            "vertical" => Ok(SerializedAxis(Axis::Vertical)),
            invalid => Err(serde::de::Error::custom(format!(
                "Invalid axis value: '{invalid}'"
            ))),
        }
    }
}

pub struct TerminalDb(ThreadSafeConnection);

impl Domain for TerminalDb {
    const NAME: &str = stringify!(TerminalDb);

    const MIGRATIONS: &[&str] = &[
        sql!(
            CREATE TABLE terminals (
                workspace_id INTEGER,
                item_id INTEGER UNIQUE,
                working_directory BLOB,
                PRIMARY KEY(workspace_id, item_id),
                FOREIGN KEY(workspace_id) REFERENCES workspaces(workspace_id)
                ON DELETE CASCADE
            ) STRICT;
        ),
        // Remove the unique constraint on the item_id table
        // SQLite doesn't have a way of doing this automatically, so
        // we have to do this silly copying.
        sql!(
            CREATE TABLE terminals2 (
                workspace_id INTEGER,
                item_id INTEGER,
                working_directory BLOB,
                PRIMARY KEY(workspace_id, item_id),
                FOREIGN KEY(workspace_id) REFERENCES workspaces(workspace_id)
                ON DELETE CASCADE
            ) STRICT;

            INSERT INTO terminals2 (workspace_id, item_id, working_directory)
            SELECT workspace_id, item_id, working_directory FROM terminals;

            DROP TABLE terminals;

            ALTER TABLE terminals2 RENAME TO terminals;
        ),
        sql! (
            ALTER TABLE terminals ADD COLUMN working_directory_path TEXT;
            UPDATE terminals SET working_directory_path = CAST(working_directory AS TEXT);
        ),
        sql! (
            ALTER TABLE terminals ADD COLUMN custom_title TEXT;
        ),
        // The agent session running in the tab, as JSON, so a restart can
        // resume it. Absent for a tab with no agent in it.
        sql! (
            ALTER TABLE terminals ADD COLUMN agent_session TEXT;
        ),
        // What the tab's terminal is found by again, when it outlives the app.
        sql! (
            ALTER TABLE terminals ADD COLUMN kept_terminal TEXT;
        ),
    ];
}

db::static_connection!(TerminalDb, [WorkspaceDb]);

impl TerminalDb {
    query! {
       pub async fn update_workspace_id(
            new_id: WorkspaceId,
            old_id: WorkspaceId,
            item_id: ItemId
        ) -> Result<()> {
            UPDATE terminals
            SET workspace_id = ?
            WHERE workspace_id = ? AND item_id = ?
        }
    }

    pub async fn save_working_directory(
        &self,
        item_id: ItemId,
        workspace_id: WorkspaceId,
        working_directory: PathBuf,
    ) -> Result<()> {
        log::debug!(
            "Saving working directory {working_directory:?} for item {item_id} in workspace {workspace_id:?}"
        );
        let query =
            "INSERT INTO terminals(item_id, workspace_id, working_directory, working_directory_path)
            VALUES (?1, ?2, ?3, ?4)
            ON CONFLICT DO UPDATE SET
                item_id = ?1,
                workspace_id = ?2,
                working_directory = ?3,
                working_directory_path = ?4"
        ;
        self.write(move |conn| {
            let mut statement = Statement::prepare(conn, query)?;
            let mut next_index = statement.bind(&item_id, 1)?;
            next_index = statement.bind(&workspace_id, next_index)?;
            next_index = statement.bind(&working_directory, next_index)?;
            statement.bind(
                &working_directory.to_string_lossy().into_owned(),
                next_index,
            )?;
            statement.exec()
        })
        .await
    }

    query! {
        pub fn get_working_directory(item_id: ItemId, workspace_id: WorkspaceId) -> Result<Option<PathBuf>> {
            SELECT working_directory
            FROM terminals
            WHERE item_id = ? AND workspace_id = ?
        }
    }

    pub async fn save_custom_title(
        &self,
        item_id: ItemId,
        workspace_id: WorkspaceId,
        custom_title: Option<String>,
    ) -> Result<()> {
        log::debug!(
            "Saving custom title {:?} for item {} in workspace {:?}",
            custom_title,
            item_id,
            workspace_id
        );
        self.write(move |conn| {
            let query = "INSERT INTO terminals (item_id, workspace_id, custom_title)
                VALUES (?1, ?2, ?3)
                ON CONFLICT (workspace_id, item_id) DO UPDATE SET
                    custom_title = excluded.custom_title";
            let mut statement = Statement::prepare(conn, query)?;
            let mut next_index = statement.bind(&item_id, 1)?;
            next_index = statement.bind(&workspace_id, next_index)?;
            statement.bind(&custom_title, next_index)?;
            statement.exec()
        })
        .await
    }

    query! {
        pub fn get_custom_title(item_id: ItemId, workspace_id: WorkspaceId) -> Result<Option<String>> {
            SELECT custom_title
            FROM terminals
            WHERE item_id = ? AND workspace_id = ?
        }
    }

    pub async fn save_agent_session(
        &self,
        item_id: ItemId,
        workspace_id: WorkspaceId,
        agent_session: Option<AgentSession>,
    ) -> Result<()> {
        let agent_session = agent_session
            .map(|session| serde_json::to_string(&session))
            .transpose()?;
        self.write(move |conn| {
            let query = "INSERT INTO terminals (item_id, workspace_id, agent_session)
                VALUES (?1, ?2, ?3)
                ON CONFLICT (workspace_id, item_id) DO UPDATE SET
                    agent_session = excluded.agent_session";
            let mut statement = Statement::prepare(conn, query)?;
            let mut next_index = statement.bind(&item_id, 1)?;
            next_index = statement.bind(&workspace_id, next_index)?;
            statement.bind(&agent_session, next_index)?;
            statement.exec()
        })
        .await
    }

    pub async fn save_kept_terminal(
        &self,
        item_id: ItemId,
        workspace_id: WorkspaceId,
        kept_terminal: Option<String>,
    ) -> Result<()> {
        self.write(move |conn| {
            let query = "INSERT INTO terminals (item_id, workspace_id, kept_terminal)
                VALUES (?1, ?2, ?3)
                ON CONFLICT (workspace_id, item_id) DO UPDATE SET
                    kept_terminal = excluded.kept_terminal";
            let mut statement = Statement::prepare(conn, query)?;
            let mut next_index = statement.bind(&item_id, 1)?;
            next_index = statement.bind(&workspace_id, next_index)?;
            statement.bind(&kept_terminal, next_index)?;
            statement.exec()
        })
        .await
    }

    query! {
        pub fn get_kept_terminal(item_id: ItemId, workspace_id: WorkspaceId) -> Result<Option<String>> {
            SELECT kept_terminal
            FROM terminals
            WHERE item_id = ? AND workspace_id = ? AND kept_terminal IS NOT NULL
        }
    }

    /// The agent session the tab was running. A row this build cannot read —
    /// written by a later one in another shape — reads as no session, so the
    /// tab still comes back as a shell. Its flags are typed into that shell,
    /// so they pass the same checks as ones read off a live command line.
    pub fn get_agent_session(
        &self,
        item_id: ItemId,
        workspace_id: WorkspaceId,
    ) -> Result<Option<AgentSession>> {
        Ok(self
            .get_agent_session_json(item_id, workspace_id)?
            .and_then(|json| serde_json::from_str::<AgentSession>(&json).log_err())
            .map(AgentSession::revalidated))
    }

    // sqlez reads a NULL text column as "", so a tab saved without an agent
    // would otherwise come back as empty JSON.
    query! {
        fn get_agent_session_json(item_id: ItemId, workspace_id: WorkspaceId) -> Result<Option<String>> {
            SELECT agent_session
            FROM terminals
            WHERE item_id = ? AND workspace_id = ? AND agent_session IS NOT NULL
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use project::FakeFs;
    use settings::SettingsStore;
    use workspace::{MultiWorkspace, WorkspaceDb};

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            crate::init(cx);
        });
    }

    /// A terminal tab with no process behind it, which is how a tab for a
    /// terminal on another computer is built.
    fn surface_tab(
        workspace: &Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<TerminalView> {
        let (commands, _unread) = futures::channel::mpsc::unbounded();
        let builder = terminal::TerminalBuilder::new_remote_backed(
            commands,
            terminal::RemoteBackedOptions::default(),
            Default::default(),
            settings::AlternateScroll::On,
            None,
            0,
            cx.background_executor(),
            util::paths::PathStyle::local(),
        )
        .expect("a terminal surface");
        let terminal = cx.new(|cx| builder.subscribe(cx));
        let weak_workspace = cx.weak_entity();
        let project = workspace.project().downgrade();
        cx.new(|cx| TerminalView::new(terminal, weak_workspace, None, project, window, cx))
    }

    /// The tab's other columns are written by their own upserts, so writing
    /// the agent must neither wipe them nor be wiped by them, and a tab whose
    /// agent has exited must stop resuming it.
    #[gpui::test]
    async fn an_agent_session_round_trips_beside_the_folder_and_the_title(
        _cx: &mut TestAppContext,
    ) {
        // Opened first and under the same name: `terminals` has a foreign key
        // into `workspaces`.
        let workspaces = WorkspaceDb::open_test_db("an_agent_session_round_trips").await;
        let db = TerminalDb::open_test_db("an_agent_session_round_trips").await;
        let workspace_id = workspaces.next_id().await.expect("workspace row inserts");
        let session = AgentSession {
            session_id: "52350b06-89c9-4d88-b65b-ccc7f914a079".to_string(),
            flags: vec!["--dangerously-skip-permissions".to_string()],
        };

        assert_eq!(
            db.get_agent_session(7, workspace_id).expect("query runs"),
            None
        );
        db.save_working_directory(7, workspace_id, PathBuf::from("/elsewhere"))
            .await
            .expect("folder saves");
        db.save_agent_session(7, workspace_id, Some(session.clone()))
            .await
            .expect("agent saves");
        db.save_custom_title(7, workspace_id, Some("work".to_string()))
            .await
            .expect("title saves");

        assert_eq!(
            db.get_agent_session(7, workspace_id).expect("query runs"),
            Some(session)
        );
        assert_eq!(
            db.get_working_directory(7, workspace_id)
                .expect("query runs"),
            Some(PathBuf::from("/elsewhere"))
        );
        assert_eq!(
            db.get_custom_title(7, workspace_id).expect("query runs"),
            Some("work".to_string())
        );

        db.save_agent_session(7, workspace_id, None)
            .await
            .expect("agent clears");
        assert_eq!(
            db.get_agent_session(7, workspace_id).expect("query runs"),
            None
        );
    }

    /// A tab saved with a folder but no agent has a row whose agent column is
    /// NULL; reading it must not hand an empty string to the JSON parser.
    #[gpui::test]
    async fn a_tab_without_an_agent_has_no_agent_json(_cx: &mut TestAppContext) {
        let workspaces = WorkspaceDb::open_test_db("a_tab_without_an_agent").await;
        let db = TerminalDb::open_test_db("a_tab_without_an_agent").await;
        let workspace_id = workspaces.next_id().await.expect("workspace row inserts");
        db.save_working_directory(9, workspace_id, PathBuf::from("/elsewhere"))
            .await
            .expect("folder saves");

        assert_eq!(
            db.get_agent_session_json(9, workspace_id)
                .expect("query runs"),
            None
        );
        assert_eq!(
            db.get_agent_session(9, workspace_id).expect("query runs"),
            None
        );
    }

    /// A row in a shape this build cannot read still lets the tab come back,
    /// as a shell.
    #[gpui::test]
    async fn an_unreadable_agent_session_reads_as_none(_cx: &mut TestAppContext) {
        let workspaces = WorkspaceDb::open_test_db("an_unreadable_agent_session").await;
        let db = TerminalDb::open_test_db("an_unreadable_agent_session").await;
        let workspace_id = workspaces.next_id().await.expect("workspace row inserts");
        db.write(move |conn| {
            let mut statement = Statement::prepare(
                conn,
                "INSERT INTO terminals (item_id, workspace_id, agent_session) VALUES (?1, ?2, ?3)",
            )?;
            let mut next_index = statement.bind(&3_u64, 1)?;
            next_index = statement.bind(&workspace_id, next_index)?;
            statement.bind(&"{\"agent\":\"from the future\"}", next_index)?;
            statement.exec()
        })
        .await
        .expect("row inserts");

        assert_eq!(
            db.get_agent_session(3, workspace_id).expect("query runs"),
            None
        );
    }

    /// The flags are typed into a shell on restore, so a row edited outside
    /// this editor is held to the same rules as a command line read live.
    #[gpui::test]
    async fn flags_read_back_are_held_to_the_launch_rules(_cx: &mut TestAppContext) {
        let workspaces = WorkspaceDb::open_test_db("flags_read_back_are_held").await;
        let db = TerminalDb::open_test_db("flags_read_back_are_held").await;
        let workspace_id = workspaces.next_id().await.expect("workspace row inserts");
        let tampered = serde_json::json!({
            "session_id": "52350b06-89c9-4d88-b65b-ccc7f914a079",
            "flags": [
                "--mcp-config", "x",
                "$(x)",
                "--model", "$(whoami)",
                "--model", "opus",
                "--dangerously-skip-permissions",
            ],
        })
        .to_string();
        db.write(move |conn| {
            let mut statement = Statement::prepare(
                conn,
                "INSERT INTO terminals (item_id, workspace_id, agent_session) VALUES (?1, ?2, ?3)",
            )?;
            let mut next_index = statement.bind(&4_u64, 1)?;
            next_index = statement.bind(&workspace_id, next_index)?;
            statement.bind(&tampered.as_str(), next_index)?;
            statement.exec()
        })
        .await
        .expect("row inserts");

        assert_eq!(
            db.get_agent_session(4, workspace_id).expect("query runs"),
            Some(AgentSession {
                session_id: "52350b06-89c9-4d88-b65b-ccc7f914a079".to_string(),
                flags: vec![
                    "--model".to_string(),
                    "opus".to_string(),
                    "--dangerously-skip-permissions".to_string(),
                ],
            })
        );
    }

    #[gpui::test]
    async fn a_tab_the_workspace_does_not_record_is_not_recorded_in_the_panel(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));

        let (terminal_panel, ordinary) = window
            .update(cx, |multi_workspace, window, cx| {
                multi_workspace.workspace().update(cx, |workspace, cx| {
                    let panel = cx.new(|cx| TerminalPanel::new(workspace, window, cx));
                    let ordinary = surface_tab(workspace, window, cx);
                    let kept_out = surface_tab(workspace, window, cx);
                    workspace::exclude_from_serialization(&kept_out, cx);
                    let pane = panel.read(cx).active_pane.clone();
                    pane.update(cx, |pane, cx| {
                        pane.add_item(Box::new(ordinary.clone()), true, true, None, window, cx);
                        pane.add_item(Box::new(kept_out.clone()), true, true, None, window, cx);
                    });
                    (panel, ordinary)
                })
            })
            .unwrap();

        let recorded = terminal_panel.update(cx, |panel, cx| {
            serialize_pane_group(&panel.center, &panel.active_pane, cx)
        });

        let SerializedPaneGroup::Pane(pane) = recorded else {
            panic!("a panel that was never split is one pane");
        };
        assert_eq!(
            pane.children,
            vec![ordinary.entity_id().as_u64()],
            "only the tab the workspace records is recorded"
        );
        assert_eq!(
            pane.active_item, None,
            "the active tab is the one left out, so none is recorded as active"
        );
    }
}
