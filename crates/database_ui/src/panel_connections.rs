//! Opening connections and walking their schemas.
//!
//! Split from `database_panel.rs` to keep either side readable: this half is
//! all driver round trips and the state they land in, the other is the panel's
//! own shape and its `Panel` contract.

use crate::connection_store::read_secret;
use crate::database_panel::{DatabasePanel, NodeState, OpenTable, SchemaNode};
use crate::driver_registry::{self, DriverHost};
use crate::panel_refresh::schema_expanded;
use crate::query::TableBrowse;
use crate::session::Session;
use crate::team_connections::choose_secret;
use anyhow::Context as _;
use database::client::DriverError;
use database::protocol::{ColumnDef, ErrorCode};
use gpui::{App, Context, Task, Window};
use i18n::{error_text, t, tr};
use std::sync::Arc;

/// What opening a connection came to, decided while the node is borrowed and
/// acted on once it is not.
enum Outcome {
    /// With the shared password to keep, when one opened it.
    Connected(Option<zeroize::Zeroizing<String>>),
    /// The driver said the credentials were rejected, which is the one failure
    /// the user can answer here rather than in settings.
    NeedsPassword,
    Failed,
}

impl Outcome {
    /// Which failure the user can answer here, and which one they cannot.
    ///
    /// Only a rejection of the credentials themselves: an unreachable host or a
    /// driver that will not start is answered by editing settings, and putting
    /// a password box in front of either would be asking for the wrong thing.
    fn for_error(error: &anyhow::Error) -> Self {
        match error.downcast_ref::<DriverError>().map(DriverError::code) {
            Some(ErrorCode::Authentication) => Outcome::NeedsPassword,
            _ => Outcome::Failed,
        }
    }
}

/// Whether a refusal for want of a password asks for one. Not for a
/// connection opened on its own: the project's databases open together, and a
/// prompt for each at once is a wall nobody asked for. Clicking one asks.
pub(crate) fn after_refusal(unattended: bool) -> bool {
    !unattended
}

impl DatabasePanel {
    /// Opens a connection nobody clicked: a project's own, as it opens.
    pub(crate) fn connect_unattended(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(node) = self.connections.get_mut(index) else {
            return;
        };
        if !matches!(node.state, NodeState::Idle) {
            return;
        }
        node.unattended = true;
        self.toggle_connection(index, window, cx);
        // An open that never started -- a driver not installed -- must not
        // leave the flag for the click that follows.
        if let Some(node) = self.connections.get_mut(index)
            && !matches!(node.state, NodeState::Connecting)
        {
            node.unattended = false;
        }
    }

    /// The drivers of the machine this panel's project lives on, `None` once
    /// its workspace is gone. Never this machine's in place of a remote host's.
    pub(crate) fn drivers(&mut self, cx: &mut App) -> Option<DriverHost> {
        if self.drivers.is_none() {
            let project = self.workspace.upgrade()?.read(cx).project().clone();
            self.drivers = Some(driver_registry::for_project(&project, cx));
        }
        self.drivers.clone()
    }

    /// Opens a connection, or collapses it if it is already open.
    pub(crate) fn toggle_connection(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(node) = self.connections.get(index) else {
            return;
        };
        match &node.state {
            NodeState::Connecting => return,
            NodeState::Connected(_) => {
                if let Some(node) = self.connections.get_mut(index) {
                    node.expanded = !node.expanded;
                }
                cx.notify();
                return;
            }
            NodeState::Idle | NodeState::Failed(_) => {}
        }
        // A team connection's settings are sealed in the team vault; they are
        // pulled the first time it is opened here, never before.
        if node.team.as_ref().is_some_and(|team| !team.fetched) {
            self.fetch_team_connection(index, window, cx);
            return;
        }
        let config = node.config.clone();
        // What finds this node again when the answer lands: the list may have
        // been rebuilt around it by then.
        let key = (config.name.clone(), node.origin());
        let shared_password = node
            .team
            .as_ref()
            .and_then(|team| team.shared_password.clone());

        let Some(drivers) = self.drivers(cx) else {
            if let Some(node) = self.connections.get_mut(index) {
                node.state = NodeState::Failed(t("This window is closing.").into());
            }
            cx.notify();
            return;
        };
        // A remote host is asked which drivers it has when a connection opens,
        // never answered for from what this machine has.
        let resolved = match &drivers {
            DriverHost::Local => {
                // Two different failures that used to read as one. A driver Zode
                // has never heard of is a settings or extension problem; a driver
                // Zode ships but has not downloaded yet is a click away from
                // working. The second said in the words of the first sends people
                // looking for an extension that was never the answer.
                let descriptor = drivers.registry(cx).read(cx).get(&config.driver).cloned();
                let failure = match &descriptor {
                    None => Some(tr!(
                        "no database driver called `{driver}` -- is the extension that provides it installed?",
                        driver = config.driver
                    )),
                    Some(descriptor) if !descriptor.is_installed() => Some(
                        crate::session::not_installed(&config.driver)
                            .shown()
                            .to_string(),
                    ),
                    Some(_) => None,
                };
                if let Some(message) = failure {
                    if let Some(node) = self.connections.get_mut(index) {
                        node.state = NodeState::Failed(message.into());
                    }
                    cx.notify();
                    return;
                }
                Task::ready(Ok(descriptor))
            }
            DriverHost::Remote(remote) => remote.ensure(&config.driver, false, cx),
        };

        if let Some(node) = self.connections.get_mut(index) {
            node.state = NodeState::Connecting;
        }
        let credentials = zode_credentials_provider::global(cx);
        cx.notify();

        let secret = read_secret(credentials, config.credential_key().to_string(), cx);
        self.keep_task(cx.spawn_in(window, async move |this, cx| {
            let opened = async {
                let descriptor = resolved.await?.with_context(|| {
                    format!(
                        "{} has no database driver called `{}`",
                        drivers.host_name().unwrap_or_default(),
                        config.driver
                    )
                })?;
                let choice = choose_secret(secret.await?, shared_password);
                let session = Session::open(drivers, descriptor, config, choice.secret, cx).await?;
                anyhow::Ok((session, choice.remember))
            }
            .await;

            this.update_in(cx, |this, window, cx| {
                // The list may have been rebuilt while this was connecting, and
                // the node with it: found again by name, and only taken if it is
                // still waiting for this. One that was replaced is idle, for a
                // url this session was not opened for.
                let Some(index) = this.index_of_key(&key) else {
                    return;
                };
                let outcome = {
                    let Some(node) = this
                        .connections
                        .get_mut(index)
                        .filter(|node| matches!(node.state, NodeState::Connecting))
                    else {
                        return;
                    };
                    let unattended = std::mem::take(&mut node.unattended);
                    match opened {
                        Ok((session, remember)) => {
                            node.collapse_schema_level = false;
                            node.state = NodeState::Connected(Arc::new(session));
                            // A dozen databases opened at once, each spread
                            // open, would bury the tree.
                            node.expanded = !unattended;
                            Outcome::Connected(remember)
                        }
                        Err(error) => match Outcome::for_error(&error) {
                            Outcome::NeedsPassword if !after_refusal(unattended) => {
                                node.state = NodeState::Failed(
                                    t("Needs a password: click to enter it.").into(),
                                );
                                Outcome::Failed
                            }
                            outcome => {
                                node.state = NodeState::Failed(error_text(&error).into());
                                outcome
                            }
                        },
                    }
                };
                // Outside the borrow above: both of these need the panel, and
                // holding a node out of it across either is a second mutable
                // borrow of the same thing.
                match outcome {
                    Outcome::Connected(remember) => {
                        if let Some(password) = remember {
                            this.remember_shared_password(index, password, cx);
                        }
                        this.load_schemas(index, cx)
                    }
                    Outcome::NeedsPassword => this.prompt_for_password(index, window, cx),
                    Outcome::Failed => {}
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Re-opens a connection from scratch, throwing away whatever it had.
    ///
    /// What the password prompt calls once the keychain has the new secret: the
    /// failed session is of no use, and the point of having typed a password is
    /// to try again with it.
    pub(crate) fn reconnect(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(node) = self.connections.get_mut(index) {
            node.state = NodeState::Idle;
            node.schemas.clear();
            node.schemas_load = 0;
            node.expanded = false;
        }
        self.toggle_connection(index, window, cx);
    }

    /// Reads a connection's schemas for the first time.
    pub(crate) fn load_schemas(&mut self, index: usize, cx: &mut Context<Self>) {
        self.read_schemas(index, false, cx);
    }

    /// `refreshing` is for a tree that is already showing: a failure then
    /// leaves the rows and the session as they are and says so, where a failure
    /// of the first read has nothing to keep and fails the connection.
    pub(crate) fn read_schemas(&mut self, index: usize, refreshing: bool, cx: &mut Context<Self>) {
        let Some(key) = self.node_key(index) else {
            return;
        };
        let Some(NodeState::Connected(session)) =
            self.connections.get(index).map(|node| &node.state)
        else {
            return;
        };
        let session = session.clone();
        let load = self.next_load();
        if let Some(node) = self.connections.get_mut(index) {
            node.schemas_load = load;
        }

        self.keep_task(cx.spawn(async move |this, cx| {
            let schemas = session.schemas().await;
            this.update(cx, |this, cx| {
                // By name: another connection added or removed since this was
                // asked has moved the node, and the place it had is now another's.
                let Some(index) = this.index_of_key(&key) else {
                    return;
                };
                let opened_schemas: Vec<usize> = {
                    let Some(node) = this.connections.get_mut(index) else {
                        return;
                    };
                    // A refresh, a disconnect or a newer load has named another
                    // load since this one started: its answer is about a tree
                    // that is no longer the one on screen.
                    if node.schemas_load != load {
                        return;
                    }
                    node.schemas_load = 0;
                    match schemas {
                        Ok(schemas) => {
                            // One schema, from a driver that says it will never
                            // have more: draw its tables directly rather than
                            // spending a level on a node nobody would collapse.
                            let collapse = schemas.len() == 1;
                            node.collapse_schema_level = collapse;
                            let mut previous = std::mem::take(&mut node.schemas);
                            node.schemas = schemas
                                .into_iter()
                                .map(|schema| {
                                    let before = previous
                                        .iter()
                                        .position(|old| old.schema.name == schema.name)
                                        .map(|position| previous.swap_remove(position));
                                    let expanded = schema_expanded(
                                        before.as_ref().map(|old| old.expanded),
                                        schema.is_default,
                                        collapse,
                                    );
                                    SchemaNode {
                                        expanded,
                                        schema,
                                        // Kept for an open schema until its
                                        // reload lands, so a refresh does not
                                        // blank the list it is replacing.
                                        tables: before
                                            .and_then(|old| old.tables)
                                            .filter(|_| expanded),
                                        tables_load: 0,
                                    }
                                })
                                .collect();
                            node.schemas
                                .iter()
                                .enumerate()
                                .filter(|(_, schema)| schema.expanded)
                                .map(|(schema_index, _)| schema_index)
                                .collect()
                        }
                        Err(error) if refreshing => {
                            log::warn!(
                                "could not read the schemas of `{}` again: {error:#}",
                                node.config.name
                            );
                            this.notices.insert(
                                key.clone(),
                                tr!("Could not refresh: {error}", error = error_text(&error))
                                    .into(),
                            );
                            Vec::new()
                        }
                        Err(error) => {
                            node.state = NodeState::Failed(error_text(&error).into());
                            Vec::new()
                        }
                    }
                };
                // Outside the borrow: see `toggle_connection`.
                for schema_index in opened_schemas {
                    this.load_tables(index, schema_index, cx);
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub(crate) fn toggle_schema(
        &mut self,
        index: usize,
        schema_index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(node) = self.connections.get_mut(index) else {
            return;
        };
        let Some(schema) = node.schemas.get_mut(schema_index) else {
            return;
        };
        schema.expanded = !schema.expanded;
        let needs_tables = schema.expanded && schema.tables.is_none();
        cx.notify();
        if needs_tables {
            self.load_tables(index, schema_index, cx);
        }
    }

    /// Shows a table's columns, or hides them if they are already showing.
    ///
    /// The columns are what tells you whether this is the table you meant --
    /// names alone rarely do. The tree opens them through `click_table`, which
    /// shares one description with the rows; this reads them on their own.
    #[cfg(test)]
    pub(crate) fn toggle_table(
        &mut self,
        index: usize,
        schema: &str,
        table: &str,
        cx: &mut Context<Self>,
    ) {
        if self.show_table(index, schema, table, cx) {
            self.load_columns(false, cx);
        }
    }

    /// A click on a table row: its columns open under it and its rows open in
    /// the grid.
    ///
    /// Open Data describes the table for its key, and that answer is what the
    /// columns are drawn from -- reading them here as well would ask the driver
    /// the same question twice for one click.
    pub(crate) fn click_table(
        &mut self,
        index: usize,
        schema: &str,
        table: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_table(index, schema, table, cx);
        self.open_table_data(index, schema, table, window, cx);
    }

    /// Opens a table's columns, or closes them if they are already showing.
    /// Whether they are open now. Asking for them is up to the caller.
    fn show_table(
        &mut self,
        index: usize,
        schema: &str,
        table: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.open_table.as_ref().is_some_and(|open| {
            open.connection == index && open.schema == schema && open.table == table
        }) {
            self.open_table = None;
            cx.notify();
            return false;
        }

        self.open_table = Some(OpenTable {
            connection: index,
            schema: schema.to_string(),
            table: table.to_string(),
            columns: None,
            columns_load: 0,
        });
        cx.notify();
        true
    }

    /// Gives the columns a describe came back with to the open table, if it is
    /// the table the describe was for and is still waiting for them. A table
    /// that could not be described closes, and the connection says why.
    pub(crate) fn offer_columns(
        &mut self,
        browse: &TableBrowse,
        described: &anyhow::Result<Vec<ColumnDef>>,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.index_of_key(&browse.connection) else {
            return;
        };
        let waiting = self.open_table.as_ref().is_some_and(|open| {
            open.connection == index
                && open.schema == browse.schema
                && open.table == browse.table
                && open.columns.is_none()
        });
        if !waiting {
            return;
        }
        match described {
            Ok(columns) => {
                if let Some(open) = self.open_table.as_mut() {
                    open.columns = Some(columns.clone());
                    // Names no load, so the one still out, if any, is dropped
                    // rather than landing the same columns again.
                    open.columns_load = 0;
                }
            }
            Err(error) => {
                log::warn!(
                    "could not read the columns of `{}`.`{}`: {error:#}",
                    browse.schema,
                    browse.table
                );
                self.open_table = None;
                self.set_notice(
                    index,
                    Some(tr!(
                        "Could not read the columns of {table}: {error}",
                        table = browse.table,
                        error = error_text(&error)
                    )),
                );
            }
        }
        cx.notify();
    }

    /// Asks for the open table's columns, replacing what is showing when they
    /// arrive.
    ///
    /// `refreshing` is for a table that was already open: a table dropped
    /// since then closes its columns and says so in the log, rather than
    /// failing the whole connection the way a click on a broken one does.
    pub(crate) fn load_columns(&mut self, refreshing: bool, cx: &mut Context<Self>) {
        let Some(open) = self.open_table.as_ref() else {
            return;
        };
        let Some(NodeState::Connected(session)) = self
            .connections
            .get(open.connection)
            .map(|node| &node.state)
        else {
            return;
        };
        let (session, schema, table) = (session.clone(), open.schema.clone(), open.table.clone());
        let load = self.next_load();
        if let Some(open) = self.open_table.as_mut() {
            open.columns_load = load;
        }

        self.keep_task(cx.spawn(async move |this, cx| {
            let described = session.describe(&schema, &table).await;
            this.update(cx, |this, cx| {
                // Checked against what is open *now*: two quick clicks would
                // otherwise land the first table's columns under the second.
                // Every load names itself, so this also covers a refresh
                // asked for while an earlier answer was still out.
                let Some(open) = this.open_table.as_mut() else {
                    return;
                };
                if open.columns_load != load {
                    return;
                }
                open.columns_load = 0;
                match described {
                    Ok(columns) => open.columns = Some(columns),
                    Err(error) if refreshing => {
                        log::warn!("could not read `{schema}`.`{table}` again: {error:#}");
                        this.open_table = None;
                    }
                    Err(error) => {
                        let connection = open.connection;
                        this.open_table = None;
                        if let Some(node) = this.connections.get_mut(connection) {
                            node.state = NodeState::Failed(error_text(&error).into());
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub(crate) fn load_tables(
        &mut self,
        index: usize,
        schema_index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.node_key(index) else {
            return;
        };
        let Some(node) = self.connections.get(index) else {
            return;
        };
        let NodeState::Connected(session) = &node.state else {
            return;
        };
        let Some(schema) = node.schemas.get(schema_index) else {
            return;
        };
        let (session, name) = (session.clone(), schema.schema.name.clone());
        let load = self.next_load();
        if let Some(schema) = self
            .connections
            .get_mut(index)
            .and_then(|node| node.schemas.get_mut(schema_index))
        {
            schema.tables_load = load;
        }

        self.keep_task(cx.spawn(async move |this, cx| {
            let tables = session.tables(&name).await;
            this.update(cx, |this, cx| {
                // By name, for the reason given in `read_schemas`.
                let Some(index) = this.index_of_key(&key) else {
                    return;
                };
                let Some(node) = this.connections.get_mut(index) else {
                    return;
                };
                // The name as well as the load: a schema list that was replaced
                // since may have a different schema at this position.
                let Some(schema) = node
                    .schemas
                    .get_mut(schema_index)
                    .filter(|schema| schema.tables_load == load && schema.schema.name == name)
                else {
                    return;
                };
                schema.tables_load = 0;
                match tables {
                    Ok(tables) => schema.tables = Some(tables),
                    // Tables are on screen, so this is a refresh: they stay.
                    Err(error) if schema.tables.is_some() => {
                        log::warn!("could not read the tables of `{name}` again: {error:#}");
                        this.notices.insert(
                            key.clone(),
                            tr!("Could not refresh: {error}", error = error_text(&error)).into(),
                        );
                    }
                    Err(error) => node.state = NodeState::Failed(error_text(&error).into()),
                }
                cx.notify();
            })
            .ok();
        }));
    }
}

impl DatabasePanel {
    /// Closes a connection and stops its driver.
    ///
    /// Dropping the node's `Arc<Session>` is the whole mechanism: the session
    /// owns the client, the client owns the transport, and the transport kills
    /// the child process. There is nothing to send -- a driver told to go away
    /// over a pipe that is about to close is a message nobody needs.
    ///
    /// The schemas go with it. Keeping a tree drawn from a connection that is
    /// no longer open would be showing a database that may since have changed.
    pub(crate) fn disconnect(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(node) = self.connections.get_mut(index) else {
            return;
        };
        if !matches!(node.state, NodeState::Connected(_)) {
            return;
        }
        node.state = NodeState::Idle;
        node.expanded = false;
        node.schemas.clear();
        node.schemas_load = 0;
        node.collapse_schema_level = false;
        self.set_notice(index, None);
        self.forget_connection_state(index);
        cx.notify();
    }

    /// Drops whatever one connection was showing, and only that one.
    ///
    /// A grid of rows from a session that no longer exists cannot be paged or
    /// re-run, and the index test is the part worth being careful with: clearing
    /// on the wrong comparison empties a connection nobody touched.
    pub(crate) fn forget_connection_state(&mut self, index: usize) {
        if self
            .open_table
            .as_ref()
            .is_some_and(|open| open.connection == index)
        {
            self.open_table = None;
        }
        if self.active == Some(index) {
            self.active = None;
            match self.node_key(index) {
                Some(key) => self.clear_result_of(&key),
                None => self.query = crate::query::QueryState::Idle,
            }
        }
    }

    /// Whether a connection has been asked for and has not answered yet.
    ///
    /// The row shows neither button in this state: a stop that cannot stop and
    /// a start that has already started are both worse than nothing.
    #[cfg(test)]
    pub(crate) fn is_reaching_for_a_driver(&self, index: usize) -> bool {
        self.connections
            .get(index)
            .is_some_and(|node| matches!(node.state, NodeState::Connecting))
    }

    /// Why a connection failed, for a test that cares which failure it was.
    #[cfg(test)]
    pub(crate) fn failure(&self, index: usize) -> Option<String> {
        match self.connections.get(index).map(|node| &node.state) {
            Some(NodeState::Failed(error)) => Some(error.to_string()),
            _ => None,
        }
    }

    /// Whether a connection is open, which is what decides the menu entry and
    /// the row's own button.
    pub(crate) fn is_connected(&self, index: usize) -> bool {
        self.connections
            .get(index)
            .is_some_and(|node| matches!(node.state, NodeState::Connected(_)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use database::protocol::ResponseError;

    fn driver_error(code: ErrorCode) -> anyhow::Error {
        anyhow::Error::new(DriverError(ResponseError::new(code, "refused")))
            // Wrapped, because this is how the error actually arrives: `open`
            // adds context on the way out, and `downcast_ref` has to see
            // through that.
            .context("connecting to `staging`")
    }

    /// The protocol keeps `authentication` apart from every other failure for
    /// exactly this: it is the one the user can answer without leaving the
    /// panel.
    #[test]
    fn only_rejected_credentials_open_the_password_box() {
        assert!(matches!(
            Outcome::for_error(&driver_error(ErrorCode::Authentication)),
            Outcome::NeedsPassword
        ));

        for code in [
            ErrorCode::Connection,
            ErrorCode::Syntax,
            ErrorCode::ReadOnly,
            ErrorCode::Internal,
        ] {
            assert!(
                matches!(Outcome::for_error(&driver_error(code)), Outcome::Failed),
                "{code:?} is not something a password fixes"
            );
        }
    }

    /// A driver that never started, or one that died, produces a plain error
    /// with no code at all. Asking for a password over that would be a guess.
    #[test]
    fn a_failure_with_no_driver_code_asks_for_nothing() {
        assert!(matches!(
            Outcome::for_error(&anyhow::anyhow!("could not start the driver")),
            Outcome::Failed
        ));
    }
}
