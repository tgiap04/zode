//! Which notebook each tab showed, so that the tab comes back after a restart.
//! Only the path is kept: the notebook is read from the disk again.

use i18n::mark;
use std::path::PathBuf;

use db::{
    query,
    sqlez::{domain::Domain, thread_safe_connection::ThreadSafeConnection},
    sqlez_macros::sql,
};
use workspace::{ItemId, SerializableItem, WorkspaceDb, WorkspaceId, delete_unloaded_items};

use super::*;

impl SerializableItem for NotebookEditor {
    fn serialized_item_kind() -> &'static str {
        "NotebookEditor"
    }

    fn cleanup(
        workspace_id: WorkspaceId,
        alive_items: Vec<ItemId>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>> {
        let db = NotebookEditorDb::global(cx);
        delete_unloaded_items(alive_items, workspace_id, "notebook_editors", &db, cx)
    }

    fn deserialize(
        project: Entity<Project>,
        _workspace: WeakEntity<Workspace>,
        workspace_id: WorkspaceId,
        item_id: ItemId,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Entity<Self>>> {
        let db = NotebookEditorDb::global(cx);
        window.spawn(cx, async move |cx| {
            let path = db
                .get_notebook_path(item_id, workspace_id)?
                .context(mark("no notebook was saved for this tab"))?;
            let (worktree, relative_path) = project
                .update(cx, |project, cx| {
                    project.find_or_create_worktree(path.clone(), false, cx)
                })
                .await
                .with_context(|| format!("looking for {}", path.display()))?;
            let project_path = ProjectPath {
                worktree_id: worktree.read_with(cx, |worktree, _| worktree.id()),
                path: relative_path,
            };
            let notebook_item = cx
                .update(|_, cx| NotebookItem::try_open(&project, &project_path, cx))?
                .with_context(|| format!("{} is not a notebook", path.display()))?
                .await
                .with_context(|| format!("reading the notebook {}", path.display()))?;
            cx.update(|window, cx| {
                cx.new(|cx| NotebookEditor::new(project, notebook_item, window, cx))
            })
        })
    }

    fn serialize(
        &mut self,
        workspace: &mut Workspace,
        item_id: ItemId,
        closing: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<()>>> {
        // A tab that is saved as it closes is closed without asking, which would
        // lose what the file does not hold. Unsaved changes are asked about, as
        // the editor's are where it does not keep them over a restart.
        if closing && self.has_unsaved_changes(cx) {
            return None;
        }
        let workspace_id = workspace.database_id()?;
        let item = self.notebook_item.read(cx);
        let path = self
            .project
            .read(cx)
            .absolute_path(&item.project_path, cx)?;
        let db = NotebookEditorDb::global(cx);
        Some(cx.background_spawn(async move {
            db.save_notebook_path(item_id, workspace_id, path).await
        }))
    }

    fn should_serialize(&self, event: &Self::Event) -> bool {
        matches!(event, ItemEvent::UpdateTab | ItemEvent::UpdateBreadcrumbs)
    }
}

pub(super) struct NotebookEditorDb(ThreadSafeConnection);

impl Domain for NotebookEditorDb {
    const NAME: &str = stringify!(NotebookEditorDb);

    const MIGRATIONS: &[&str] = &[sql!(
        CREATE TABLE notebook_editors (
            workspace_id INTEGER,
            item_id INTEGER UNIQUE,

            notebook_path BLOB,

            PRIMARY KEY(workspace_id, item_id),
            FOREIGN KEY(workspace_id) REFERENCES workspaces(workspace_id)
            ON DELETE CASCADE
        ) STRICT;
    )];
}

db::static_connection!(NotebookEditorDb, [WorkspaceDb]);

impl NotebookEditorDb {
    query! {
        pub async fn save_notebook_path(
            item_id: ItemId,
            workspace_id: WorkspaceId,
            notebook_path: PathBuf
        ) -> Result<()> {
            INSERT OR REPLACE INTO notebook_editors(item_id, workspace_id, notebook_path)
            VALUES (?, ?, ?)
        }
    }

    query! {
        pub fn get_notebook_path(item_id: ItemId, workspace_id: WorkspaceId) -> Result<Option<PathBuf>> {
            SELECT notebook_path
            FROM notebook_editors
            WHERE item_id = ? AND workspace_id = ?
        }
    }
}
