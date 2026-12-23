use crate::browser_view::{BrowserView, BrowserViewEvent};
use gpui::{App, AppContext as _, Context, Entity, SharedString, Task, WeakEntity, Window};
use persistence::BrowserTabsDb;
use project::Project;
use ui::{Icon, IconName};
use workspace::{
    ItemId, Workspace, WorkspaceId, delete_unloaded_items,
    item::{Item, ItemEvent, SerializableItem},
};

impl Item for BrowserView {
    type Event = BrowserViewEvent;

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        self.tab_label()
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Public))
    }

    fn tab_tooltip_text(&self, _cx: &App) -> Option<SharedString> {
        Some(self.url.clone().into())
    }

    fn telemetry_event_text(&self) -> Option<&'static str> {
        Some("Browser Tab Opened")
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        match event {
            BrowserViewEvent::TabChanged => f(ItemEvent::UpdateTab),
            BrowserViewEvent::Closed => f(ItemEvent::CloseItem),
        }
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
            let (url, zoom, profile) = db
                .get_tab(item_id, workspace_id)?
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
        let url = self.url.clone();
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
