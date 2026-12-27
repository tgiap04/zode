//! The saved connections and a tracker for each, shared by every window so
//! that one connection has one queue of writes.
//!
//! The list (never a secret) is kept in Zode's key-value store.

use std::collections::HashMap;
use std::sync::Arc;

use credentials_provider::CredentialsProvider;
use db::kvp::KeyValueStore;
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, Global, Task};
use i18n::{mark, t, tr, translate};
use issue_trackers::{
    Connection, IssueTracker, Secret, TrackerError, TrackerKind, TrackerResult, delete_secret,
    http_tracker, read_secret, write_secret,
};
use util::ResultExt as _;

pub(crate) const STORE_KEY: &str = "issue_trackers.connections";

pub type TrackerFactory = Arc<
    dyn Fn(&Connection, Secret, &mut App) -> TrackerResult<Arc<dyn IssueTracker>> + Send + Sync,
>;

/// What the tab reaches outside itself, so a test can swap both.
#[derive(Clone)]
pub struct TrackerEnvironment {
    pub credentials: Arc<dyn CredentialsProvider>,
    pub make_tracker: TrackerFactory,
}

impl Global for TrackerEnvironment {}

impl TrackerEnvironment {
    fn get(cx: &App) -> Self {
        cx.try_global::<Self>().cloned().unwrap_or_else(|| Self {
            credentials: zode_credentials_provider::global(cx),
            make_tracker: Arc::new(|connection, secret, cx| {
                http_tracker(
                    connection,
                    secret,
                    cx.http_client(),
                    cx.background_executor().clone(),
                )
            }),
        })
    }
}

pub(crate) struct GlobalConnections(Entity<Connections>);

impl Global for GlobalConnections {}

pub struct Connections {
    list: Vec<Connection>,
    trackers: HashMap<String, Arc<dyn IssueTracker>>,
}

impl Connections {
    pub fn global(cx: &mut App) -> Entity<Self> {
        if let Some(global) = cx.try_global::<GlobalConnections>() {
            return global.0.clone();
        }
        let list = KeyValueStore::global(cx)
            .read_kvp(STORE_KEY)
            .log_err()
            .flatten()
            .and_then(|saved| serde_json::from_str(&saved).log_err())
            .unwrap_or_default();
        let connections = cx.new(|_| Self {
            list,
            trackers: HashMap::default(),
        });
        cx.set_global(GlobalConnections(connections.clone()));
        connections
    }

    pub fn list(&self) -> &[Connection] {
        &self.list
    }

    pub fn get(&self, id: &str) -> Option<&Connection> {
        self.list.iter().find(|connection| connection.id == id)
    }

    /// What the tracker of `id` reads in comments and descriptions.
    pub(crate) fn markup(&self, id: &str) -> &'static str {
        translate(match self.get(id).map(|connection| connection.kind) {
            Some(TrackerKind::JiraServer) => mark("Jira markup"),
            _ => mark("Markdown"),
        })
    }

    /// Reads the account with the secret, and only then saves both. Returns
    /// the connection with whose account it is. Await the task to its end: a
    /// dropped one can leave a secret saved for no connection.
    pub fn connect(
        &mut self,
        mut connection: Connection,
        secret: Secret,
        cx: &mut Context<Self>,
    ) -> Task<TrackerResult<Connection>> {
        let environment = TrackerEnvironment::get(cx);
        let tracker = (environment.make_tracker)(&connection, secret.clone(), cx);
        cx.spawn(async move |this, cx| {
            let tracker = tracker?;
            connection.account = tracker.viewer().await?.name;
            write_secret(&*environment.credentials, &connection, &secret, cx).await?;
            let list = this
                .update(cx, |this, cx| {
                    this.list.push(connection.clone());
                    this.trackers.insert(connection.id.clone(), tracker);
                    cx.notify();
                    this.list.clone()
                })
                .map_err(|_| removed())?;
            if let Err(error) = save(list, cx).await {
                delete_secret(&*environment.credentials, &connection.id, cx)
                    .await
                    .log_err();
                this.update(cx, |this, cx| this.forget(&connection.id, cx))
                    .map_err(|_| removed())?;
                return Err(error);
            }
            Ok(connection)
        })
    }

    /// Deletes the secret, then the connection. A keychain that refuses
    /// leaves both, so it can be tried again.
    pub fn disconnect(&mut self, id: String, cx: &mut Context<Self>) -> Task<TrackerResult<()>> {
        let environment = TrackerEnvironment::get(cx);
        cx.spawn(async move |this, cx| {
            delete_secret(&*environment.credentials, &id, cx).await?;
            let list = this
                .update(cx, |this, cx| {
                    this.forget(&id, cx);
                    this.list.clone()
                })
                .map_err(|_| removed())?;
            save(list, cx).await
        })
    }

    fn forget(&mut self, id: &str, cx: &mut Context<Self>) {
        self.list.retain(|connection| connection.id != id);
        self.trackers.remove(id);
        cx.notify();
    }

    /// The tracker of a saved connection, reading its secret the first time.
    pub fn tracker(
        &mut self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Task<TrackerResult<Arc<dyn IssueTracker>>> {
        if let Some(tracker) = self.trackers.get(id) {
            return Task::ready(Ok(tracker.clone()));
        }
        let Some(connection) = self.get(id).cloned() else {
            return Task::ready(Err(removed()));
        };
        let environment = TrackerEnvironment::get(cx);
        cx.spawn(async move |this, cx| {
            let secret = read_secret(&*environment.credentials, &connection, cx).await?;
            let tracker = cx.update(|cx| (environment.make_tracker)(&connection, secret, cx))?;
            this.update(cx, |this, _| {
                // Disconnected while the keychain was being asked.
                if this.get(&connection.id).is_none() {
                    return Err(removed());
                }
                Ok(this
                    .trackers
                    .entry(connection.id.clone())
                    .or_insert(tracker)
                    .clone())
            })
            .map_err(|_| removed())?
        })
    }
}

fn removed() -> TrackerError {
    TrackerError::InvalidInput {
        message: t("This connection was disconnected.").to_string(),
    }
}

async fn save(list: Vec<Connection>, cx: &mut AsyncApp) -> TrackerResult<()> {
    let store = cx.update(|cx| KeyValueStore::global(cx));
    let written = match serde_json::to_string(&list) {
        Ok(json) => store.write_kvp(STORE_KEY.to_string(), json).await,
        Err(error) => Err(error.into()),
    };
    written.map_err(|error| TrackerError::InvalidInput {
        message: tr!("Could not save the list of connections: {error}", error),
    })
}
