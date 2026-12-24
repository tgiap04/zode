use crate::browser_profiles;
use crate::browser_view::{BrowserView, BrowserViewEvent};
use crate::media_file::MediaFile;
use file_icons::FileIcons;
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, SharedString, Task, WeakEntity, Window,
};
use persistence::BrowserTabsDb;
use project::Project;
use settings::Settings as _;
use std::path::Path;
use ui::{Icon, IconName};
use util::paths::PathExt as _;
use workspace::{
    ItemId, ItemSettings, Pane, Workspace, WorkspaceId, delete_unloaded_items,
    invalid_item_view::InvalidItemView,
    item::{Item, ItemBufferKind, ItemEvent, ProjectItem, SerializableItem},
};

impl Item for BrowserView {
    type Event = BrowserViewEvent;

    fn tab_content_text(&self, _detail: usize, cx: &App) -> SharedString {
        match self.shown_file(cx) {
            Some(file) => file.read(cx).file_name().to_string().into(),
            None => self.tab_label(),
        }
    }

    fn tab_icon(&self, _window: &Window, cx: &App) -> Option<Icon> {
        match self.shown_file(cx) {
            Some(file) => ItemSettings::get_global(cx)
                .file_icons
                .then(|| FileIcons::get_icon(Path::new(file.read(cx).file_name()), cx))
                .flatten()
                .map(Icon::from_path),
            None => Some(Icon::new(IconName::Public)),
        }
    }

    fn tab_tooltip_text(&self, cx: &App) -> Option<SharedString> {
        match self.shown_file(cx) {
            Some(file) => {
                let path = file.read(cx).source_path().compact();
                Some(path.to_string_lossy().into_owned().into())
            }
            None => Some(self.url.clone().into()),
        }
    }

    fn for_each_project_item(
        &self,
        cx: &App,
        f: &mut dyn FnMut(EntityId, &dyn project::ProjectItem),
    ) {
        if let Some(file) = self.shown_file(cx) {
            f(file.entity_id(), file.read(cx));
        }
    }

    fn buffer_kind(&self, cx: &App) -> ItemBufferKind {
        match self.shown_file(cx) {
            Some(_) => ItemBufferKind::Singleton,
            None => ItemBufferKind::None,
        }
    }

    fn telemetry_event_text(&self) -> Option<&'static str> {
        Some("Browser Tab Opened")
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        match event {
            BrowserViewEvent::TabChanged => f(ItemEvent::UpdateTab),
            // What keeps a preview tab from being replaced by the next file.
            BrowserViewEvent::LeftFile => f(ItemEvent::Edit),
            BrowserViewEvent::Closed => f(ItemEvent::CloseItem),
        }
    }
}

impl ProjectItem for BrowserView {
    type Item = MediaFile;

    fn for_project_item(
        project: Entity<Project>,
        _pane: Option<&Pane>,
        file: Entity<MediaFile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let url = file.read(cx).url().to_string();
        let project_folder = project
            .read(cx)
            .visible_worktrees(cx)
            .next()
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf());
        let profile = browser_profiles::global(cx)
            .read(cx)
            .list()
            .for_new_tab(project_folder.as_deref());
        let mut view = BrowserView::new(url, 1.0, window, cx).in_profile(profile);
        view.media_file = Some(file);
        view
    }

    fn for_broken_project_item(
        abs_path: &Path,
        is_local: bool,
        error: &anyhow::Error,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<InvalidItemView> {
        Some(InvalidItemView::new(abs_path, is_local, error, window, cx))
    }
}

impl SerializableItem for BrowserView {
    fn serialized_item_kind() -> &'static str {
        "BrowserView"
    }

    /// Restores the URL, zoom and profile only. The page itself is created when the tab
    /// is first shown, so a workspace full of browser tabs starts no web process.
    fn deserialize(
        _project: Entity<Project>,
        _workspace: WeakEntity<Workspace>,
        workspace_id: WorkspaceId,
        item_id: ItemId,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<Entity<Self>>> {
        let db = BrowserTabsDb::global(cx);
        window.spawn(cx, async move |cx| {
            let saved = db.get_tab(item_id, workspace_id)?;
            // Failing here leaves the tab out, rather than coming back blank.
            anyhow::ensure!(
                saved
                    .as_ref()
                    .is_none_or(|(url, _, _)| url != REMOTE_COPY_URL),
                "a copy of a remote file is not restored"
            );
            let (url, zoom, profile) = saved
                .filter(|(url, _, _)| crate::browser_url::is_restorable_url(url))
                .unwrap_or_else(|| (crate::browser_view::BLANK_URL.to_string(), 1.0, None));
            cx.update(|window, cx| {
                let profile = crate::browser_profiles::known(profile.as_deref(), cx);
                cx.new(|cx| BrowserView::new(url, zoom, window, cx).in_profile(profile))
            })
        })
    }

    fn cleanup(
        workspace_id: WorkspaceId,
        alive_items: Vec<ItemId>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<()>> {
        let db = BrowserTabsDb::global(cx);
        delete_unloaded_items(alive_items, workspace_id, "browser_tabs", &db, cx)
    }

    fn serialize(
        &mut self,
        workspace: &mut Workspace,
        item_id: ItemId,
        _closing: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Task<anyhow::Result<()>>> {
        let workspace_id = workspace.database_id()?;
        let url = self.url_to_save(cx);
        let zoom = self.zoom;
        let profile = Some(self.profile.to_string());
        let db = BrowserTabsDb::global(cx);
        Some(cx.background_spawn(async move {
            db.save_tab(item_id, workspace_id, url, zoom, profile).await
        }))
    }

    fn should_serialize(&self, event: &Self::Event) -> bool {
        matches!(event, BrowserViewEvent::TabChanged)
    }
}

/// Saved in place of the address of a copy of a remote file, which is gone by
/// the next start.
pub(crate) const REMOTE_COPY_URL: &str = "zode:remote-copy";

pub(crate) mod persistence {
    use db::{
        query,
        sqlez::{domain::Domain, thread_safe_connection::ThreadSafeConnection},
        sqlez_macros::sql,
    };
    use workspace::{ItemId, WorkspaceDb, WorkspaceId};

    pub struct BrowserTabsDb(ThreadSafeConnection);

    impl Domain for BrowserTabsDb {
        const NAME: &str = stringify!(BrowserTabsDb);

        const MIGRATIONS: &[&str] = &[
            sql!(
                CREATE TABLE browser_tabs (
                    workspace_id INTEGER,
                    item_id INTEGER UNIQUE,

                    url TEXT NOT NULL,
                    zoom REAL NOT NULL,

                    PRIMARY KEY(workspace_id, item_id),
                    FOREIGN KEY(workspace_id) REFERENCES workspaces(workspace_id)
                    ON DELETE CASCADE
                ) STRICT;
            ),
            sql!(ALTER TABLE browser_tabs ADD COLUMN profile TEXT;),
        ];
    }

    db::static_connection!(BrowserTabsDb, [WorkspaceDb]);

    impl BrowserTabsDb {
        query! {
            pub async fn save_tab(
                item_id: ItemId,
                workspace_id: WorkspaceId,
                url: String,
                zoom: f64,
                profile: Option<String>
            ) -> Result<()> {
                INSERT OR REPLACE INTO browser_tabs(item_id, workspace_id, url, zoom, profile)
                VALUES (?, ?, ?, ?, ?)
            }
        }

        query! {
            pub fn get_tab(item_id: ItemId, workspace_id: WorkspaceId) -> Result<Option<(String, f64, Option<String>)>> {
                SELECT url, zoom, profile
                FROM browser_tabs
                WHERE item_id = ? AND workspace_id = ?
            }
        }
    }
}
