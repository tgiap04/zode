//! The saved connections and a host for each, shared by every window so that
//! one connection has one queue of writes.
//!
//! The list (never a secret) is kept in Zode's key-value store.

use std::collections::HashMap;
use std::sync::Arc;

use code_hosts::{
    CodeHost, Connection, HostError, HostResult, Secret, delete_secret, http_host, read_secret,
    write_secret,
};
use credentials_provider::CredentialsProvider;
use db::kvp::KeyValueStore;
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, Global, Task};
use i18n::{t, tr};
use util::ResultExt as _;

pub(crate) const STORE_KEY: &str = "code_hosts.connections";

pub type HostFactory =
    Arc<dyn Fn(&Connection, Secret, &mut App) -> HostResult<Arc<dyn CodeHost>> + Send + Sync>;

/// What the tab reaches outside itself, so a test can swap both.
#[derive(Clone)]
pub struct CodeHostEnvironment {
    pub credentials: Arc<dyn CredentialsProvider>,
    pub make_host: HostFactory,
}

impl Global for CodeHostEnvironment {}

impl CodeHostEnvironment {
    fn get(cx: &App) -> Self {
        cx.try_global::<Self>().cloned().unwrap_or_else(|| Self {
            credentials: zode_credentials_provider::global(cx),
            make_host: Arc::new(|connection, secret, cx| {
                http_host(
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
    hosts: HashMap<String, Arc<dyn CodeHost>>,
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
            hosts: HashMap::default(),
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

    /// Reads the account with the secret, and only then saves both. Returns
    /// the connection with whose account it is. Await the task to its end: a
    /// dropped one can leave a secret saved for no connection.
    pub fn connect(
        &mut self,
        mut connection: Connection,
        secret: Secret,
        cx: &mut Context<Self>,
    ) -> Task<HostResult<Connection>> {
        let environment = CodeHostEnvironment::get(cx);
        let host = (environment.make_host)(&connection, secret.clone(), cx);
        cx.spawn(async move |this, cx| {
            let host = host?;
            connection.account = host.clone().viewer().await?.name;
            write_secret(&*environment.credentials, &connection, &secret, cx).await?;
            let list = this
                .update(cx, |this, cx| {
                    this.list.push(connection.clone());
                    this.hosts.insert(connection.id.clone(), host);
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
    pub fn disconnect(&mut self, id: String, cx: &mut Context<Self>) -> Task<HostResult<()>> {
        let environment = CodeHostEnvironment::get(cx);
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
        self.hosts.remove(id);
        cx.notify();
    }

    /// The host of a saved connection, reading its secret the first time.
    pub fn host(
        &mut self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Task<HostResult<Arc<dyn CodeHost>>> {
        if let Some(host) = self.hosts.get(id) {
            return Task::ready(Ok(host.clone()));
        }
        let Some(connection) = self.get(id).cloned() else {
            return Task::ready(Err(removed()));
        };
        let environment = CodeHostEnvironment::get(cx);
        cx.spawn(async move |this, cx| {
            let secret = read_secret(&*environment.credentials, &connection, cx).await?;
            let host = cx.update(|cx| (environment.make_host)(&connection, secret, cx))?;
            this.update(cx, |this, _| {
                // Disconnected while the keychain was being asked.
                if this.get(&connection.id).is_none() {
                    return Err(removed());
                }
                Ok(this
                    .hosts
                    .entry(connection.id.clone())
                    .or_insert(host)
                    .clone())
            })
            .map_err(|_| removed())?
        })
    }
}

fn removed() -> HostError {
    HostError::InvalidInput {
        message: t("This connection was disconnected.").to_string(),
    }
}

async fn save(list: Vec<Connection>, cx: &mut AsyncApp) -> HostResult<()> {
    let store = cx.update(|cx| KeyValueStore::global(cx));
    let written = match serde_json::to_string(&list) {
        Ok(json) => store.write_kvp(STORE_KEY.to_string(), json).await,
        Err(error) => Err(error.into()),
    };
    written.map_err(|error| HostError::InvalidInput {
        message: tr!("Could not save the list of connections: {error}", error),
    })
}
