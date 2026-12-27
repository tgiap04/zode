//! Adding a connection without opening a settings file.
//!
//! Two screens: pick an engine, then fill in what that engine asks for. The
//! second is the interesting one -- **the driver says what the fields are**.
//! Zode starts it, reads `connection_form` out of `initialize`, and builds the
//! form from that, so nothing in this crate learns what a host or a file path
//! means to any particular engine.
//!
//! A driver that declares no form is asked for a URL and nothing else, which is
//! what every driver written before `connection_form` existed still gets, and
//! what "Import from URL" switches to deliberately.

use crate::connection_store::{DatabaseSettings, write_secret};
use crate::driver_registry::{self, CatalogueEntry, DriverHost};
use crate::session::driver_capabilities;
use database::install::InstallProgress;
use database::protocol::{ConnectionField, ConnectionForm};
use database::registry::DriverDescriptor;
use gpui::{
    App, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, SharedString, Subscription,
    Task, WeakEntity, Window,
};
use i18n::{error_text, t, tr};
use settings::Settings as _;
use ui::prelude::*;
use ui_input::{ErasedEditorEvent, InputField};
use workspace::{ModalView, Workspace};

/// What a driver that declares nothing is asked for.
fn fallback_form() -> ConnectionForm {
    ConnectionForm {
        fields: vec![ConnectionField {
            key: "url".into(),
            label: "URL".into(),
            group: Some(t("Connection").into()),
            placeholder: Some("engine://user@host:5432/database".into()),
            ..Default::default()
        }],
        url_template: "{url}".into(),
    }
}

/// A stand-in engine for the URL-only path, so the second screen has a name and
/// a driver like any other.
/// Every engine, installed ones first.
fn sorted_catalogue(drivers: &DriverHost, cx: &mut App) -> Vec<CatalogueEntry> {
    sort_engines(driver_registry::catalogue(drivers, cx))
}

/// Groups kept whole, in the order the catalogue first names them; inside a
/// group, installed engines first and then by name.
///
/// The list is drawn as a header per run of one group, so sorting across groups
/// -- installed first, then by name, which this used to do -- cut a group in two
/// and showed its header twice. Sorting here rather than regrouping when drawn
/// keeps the drawn order and the arrow-key order the same list.
fn sort_engines(mut engines: Vec<CatalogueEntry>) -> Vec<CatalogueEntry> {
    let mut group_order: Vec<SharedString> = Vec::new();
    for engine in &engines {
        if !group_order.contains(&engine.group) {
            group_order.push(engine.group.clone());
        }
    }
    let rank = |group: &SharedString| group_order.iter().position(|known| known == group);
    engines.sort_by(|a, b| {
        rank(&a.group)
            .cmp(&rank(&b.group))
            .then(b.installed.cmp(&a.installed))
            .then(a.name.cmp(&b.name))
    });
    engines
}

fn imported_entry() -> CatalogueEntry {
    CatalogueEntry {
        driver: SharedString::new_static(""),
        name: SharedString::new_static(t("Connection")),
        description: SharedString::new_static(t("From a URL")),
        group: SharedString::new_static(t("Relational")),
        installed: true,
        downloaded: false,
        hand_placed: false,
    }
}

pub(crate) enum Step {
    /// Choosing which engine.
    PickEngine,
    /// Fetching a driver that is not on this machine yet.
    ///
    /// Ahead of [`Step::Asking`] because it has to be: there is nothing to ask
    /// until there is a driver to ask. Unlike `Asking` it has a position worth
    /// drawing and can be given up on, which is why it is a step of its own
    /// rather than a flag on that one.
    Downloading {
        engine: CatalogueEntry,
        progress: InstallProgress,
    },
    /// Waiting for the chosen driver to say what it wants asked.
    Asking { engine: CatalogueEntry },
    Filling {
        engine: CatalogueEntry,
        form: ConnectionForm,
        /// One input per field, in the driver's order.
        inputs: Vec<Entity<InputField>>,
    },
    /// The driver could not be started, or would not answer.
    Unreachable {
        engine: CatalogueEntry,
        message: SharedString,
    },
}

/// What the Status row is saying.
pub(crate) enum TestState {
    Untested,
    Running,
    Reached(SharedString),
    Refused(SharedString),
}

pub(crate) struct ConnectionModal {
    pub(crate) focus_handle: FocusHandle,
    /// Held for the project's `Fs`, which is what writes the settings file, and
    /// for reaching the panel after "Save & Connect".
    workspace: WeakEntity<Workspace>,
    /// Whose drivers are listed, downloaded and started: this machine's, or
    /// those of the remote host the project lives on.
    pub(crate) drivers: DriverHost,
    pub(crate) engines: Vec<CatalogueEntry>,
    /// Which row the picker has highlighted. `Continue` acts on it, so a click
    /// selects rather than commits -- an engine chosen by a stray click is one
    /// nobody meant to choose.
    pub(crate) selected: usize,
    pub(crate) search_editor: Entity<InputField>,
    pub(crate) step: Step,
    /// What the connection is called. Separate from the driver's fields because
    /// it is Zode's, not the engine's: it is how a project pins a connection.
    pub(crate) name_editor: Entity<InputField>,
    pub(crate) test: TestState,
    pub(crate) error: Option<SharedString>,
    /// Where a URL is pasted to fill the chosen engine's form.
    pub(crate) url_import: Entity<InputField>,
    /// What the last import filled, and what the URL held that the form has no
    /// field for.
    pub(crate) url_import_note: Option<SharedString>,
    _task: Option<Task<()>>,
    _test_task: Option<Task<()>>,
    _refresh_task: Task<()>,
    _search_edited: Subscription,
}

impl ConnectionModal {
    /// `drivers` is taken rather than read from `workspace`, which is being
    /// updated while the modal is built.
    pub(crate) fn new(
        workspace: WeakEntity<Workspace>,
        drivers: DriverHost,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name_editor = cx.new(|cx| InputField::new(window, cx, t("Connection name")));
        let url_import = cx.new(|cx| InputField::new(window, cx, t("Paste a connection URL")));
        let search_editor = cx.new(|cx| {
            InputField::new(window, cx, t("Search")).start_icon(IconName::MagnifyingGlass)
        });
        // Redrawn on every keystroke so the list narrows as it is typed.
        let this = cx.weak_entity();
        let search_edited = search_editor.read(cx).editor().clone().subscribe(
            Box::new(move |event, _window, cx| {
                if event == ErasedEditorEvent::BufferEdited {
                    this.update(cx, |_, cx| cx.notify()).ok();
                }
            }),
            window,
            cx,
        );

        let engines = sorted_catalogue(&drivers, cx);
        // A remote host's drivers are known only once it has said: until then
        // every engine there reads as not downloaded.
        let refresh = drivers.refresh_all(cx);
        let refresh_task = cx.spawn(async move |this, cx| {
            let refreshed = refresh.await;
            this.update(cx, |this, cx| {
                if let Err(error) = refreshed {
                    this.error = Some(error_text(&error).into());
                }
                this.reload_engines(cx);
            })
            .ok();
        });

        Self {
            focus_handle: cx.focus_handle(),
            workspace,
            drivers,
            engines,
            selected: 0,
            search_editor,
            step: Step::PickEngine,
            name_editor,
            test: TestState::Untested,
            error: None,
            url_import,
            url_import_note: None,
            _task: None,
            _test_task: None,
            _refresh_task: refresh_task,
            _search_edited: search_edited,
        }
    }

    /// The rows the picker is showing, with their index into `engines`.
    ///
    /// Matched against the description as well as the name, because half of
    /// what someone types is what the engine *is* -- "postgres" finds
    /// CockroachDB, which is exactly the point of writing the descriptions.
    pub(crate) fn matches(&self, cx: &App) -> Vec<(usize, &CatalogueEntry)> {
        let query = self.search_editor.read(cx).text(cx).trim().to_lowercase();
        self.engines
            .iter()
            .enumerate()
            .filter(|(_, engine)| {
                query.is_empty()
                    || engine.name.to_lowercase().contains(&query)
                    || engine.description.to_lowercase().contains(&query)
            })
            .collect()
    }

    pub(crate) fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.error = None;
        cx.notify();
    }

    /// Moves the highlight through what is on screen, not through the whole
    /// list -- arrowing into a row the search has hidden reads as a bug.
    pub(crate) fn select_next(&mut self, forward: bool, cx: &mut Context<Self>) {
        let visible: Vec<usize> = self
            .matches(cx)
            .into_iter()
            .map(|(index, _)| index)
            .collect();
        let Some(position) = visible.iter().position(|index| *index == self.selected) else {
            if let Some(first) = visible.first() {
                self.select(*first, cx);
            }
            return;
        };
        let next = if forward {
            (position + 1).min(visible.len().saturating_sub(1))
        } else {
            position.saturating_sub(1)
        };
        if let Some(index) = visible.get(next) {
            self.select(*index, cx);
        }
    }

    /// Re-reads which engines are reachable.
    ///
    /// Which of them are installed changes underneath an open dialog now: a
    /// driver downloaded for one engine lands while the list is on screen.
    pub(crate) fn reload_engines(&mut self, cx: &mut Context<Self>) {
        let selected = self.selected_engine().map(|engine| engine.name.clone());
        self.engines = sorted_catalogue(&self.drivers, cx);
        // Kept on the same engine rather than the same index: installing a
        // driver moves it up the list, and following the index would silently
        // select whatever slid into its place.
        if let Some(selected) = selected
            && let Some(index) = self
                .engines
                .iter()
                .position(|engine| engine.name == selected)
        {
            self.selected = index;
        }
        cx.notify();
    }

    pub(crate) fn selected_engine(&self) -> Option<&CatalogueEntry> {
        self.engines.get(self.selected)
    }

    /// Moves to the second screen for whatever is selected.
    pub(crate) fn advance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(engine) = self.selected_engine().cloned() else {
            return;
        };
        if !engine.installed {
            if driver_registry::is_publishable(&engine.driver) {
                // Zode publishes this one, so the honest answer is to go and
                // get it rather than to explain why it is missing.
                self.download_driver(engine, window, cx);
                return;
            }
            // Still true for the engines Zode ships no driver for -- Oracle and
            // SQL Server share a protocol with nothing here. Said rather than
            // silently ignored: a Continue button that does nothing is the
            // worst answer available.
            // An extension installed here names a path on this machine, so it
            // is no answer for a remote host.
            let message = match self.drivers.host_name() {
                Some(host_name) => {
                    tr!(
                        "No driver for {name} is available on {host_name}.",
                        name = engine.name,
                        host_name
                    )
                }
                None => tr!(
                    "No driver for {name} is installed. An extension can provide one.",
                    name = engine.name
                ),
            };
            self.error = Some(message.into());
            cx.notify();
            return;
        }
        self.open(engine, window, cx);
    }

    /// Skips the engine list and asks for a URL.
    pub(crate) fn import_from_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let engine = imported_entry();
        self.name_editor.update(cx, |editor, cx| {
            if editor.text(cx).is_empty() {
                editor.set_text("Imported", window, cx);
            }
        });
        self.show_form(engine, Some(fallback_form()), window, cx);
    }

    /// Holds the one background task this dialog runs at a time.
    ///
    /// Dropping the previous one cancels it, which is what makes leaving a step
    /// actually stop the work that step started.
    pub(crate) fn set_task(&mut self, task: impl Into<Option<Task<()>>>) {
        self._task = task.into();
    }

    /// Starts the chosen engine's driver and asks it what to put on the form.
    pub(crate) fn open(
        &mut self,
        engine: CatalogueEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(descriptor) = self.descriptor_for(&engine, cx) else {
            self.step = Step::Unreachable {
                message: tr!(
                    "No driver called `{driver}` is registered.",
                    driver = engine.driver
                )
                .into(),
                engine,
            };
            cx.notify();
            return;
        };

        self.step = Step::Asking {
            engine: engine.clone(),
        };
        self.error = None;
        cx.notify();

        let asked = driver_capabilities(self.drivers.clone(), descriptor, cx);
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let capabilities = asked.await;
            this.update_in(cx, |this, window, cx| match capabilities {
                Ok(capabilities) => {
                    this.show_form(engine, capabilities.connection_form, window, cx)
                }
                Err(error) => {
                    this.step = Step::Unreachable {
                        engine,
                        message: error_text(&error).into(),
                    };
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    fn descriptor_for(&self, engine: &CatalogueEntry, cx: &mut App) -> Option<DriverDescriptor> {
        self.drivers
            .registry(cx)
            .read(cx)
            .get(&engine.driver)
            .cloned()
    }

    /// Builds the form the driver described, or the URL-only one for a driver
    /// that described none.
    ///
    /// Separate from [`Self::open`] so it can be reached without starting a
    /// process: what is worth testing here is the form, not the spawn.
    pub(crate) fn show_form(
        &mut self,
        engine: CatalogueEntry,
        form: Option<ConnectionForm>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = form.unwrap_or_else(fallback_form);
        let inputs = form
            .fields
            .iter()
            .map(|field| Self::input_for(field, window, cx))
            .collect();
        // Named after the engine, so the common case is one edit rather than
        // one more thing to invent.
        if self.name_editor.read(cx).text(cx).is_empty() {
            self.name_editor.update(cx, |editor, cx| {
                editor.set_text(engine.name.as_ref(), window, cx);
            });
        }
        self.test = TestState::Untested;
        self.url_import_note = None;
        self.url_import
            .update(cx, |input, cx| input.set_text("", window, cx));
        self.step = Step::Filling {
            engine,
            form,
            inputs,
        };
        cx.notify();
    }

    fn input_for(
        field: &ConnectionField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputField> {
        let placeholder = field.placeholder.as_deref().unwrap_or_default();
        let input = cx.new(|cx| {
            let input = InputField::new(window, cx, placeholder);
            // Only a secret gets the masking control: `masked(false)` still
            // draws the show/hide button, on a field with nothing to hide.
            if field.secret {
                input.masked(true)
            } else {
                input
            }
        });
        if let Some(default) = &field.default {
            input.update(cx, |input, cx| input.set_text(default, window, cx));
        }
        input
    }

    /// Reads the form, and says what is missing rather than saving half of it.
    pub(crate) fn filled(&self, cx: &App) -> Result<Filled, SharedString> {
        let Step::Filling {
            engine,
            form,
            inputs,
        } = &self.step
        else {
            return Err(t("Choose an engine first.").into());
        };

        let name = self.name_editor.read(cx).text(cx).trim().to_string();
        if name.is_empty() {
            return Err(t("Give the connection a name.").into());
        }

        let mut values: Vec<(&ConnectionField, String)> = Vec::with_capacity(form.fields.len());
        for (field, input) in form.fields.iter().zip(inputs) {
            let value = input.read(cx).text(cx).trim().to_string();
            // A blank password is a server that wants none. A blank anything
            // else is an address with a hole in it.
            if value.is_empty() && !field.secret {
                return Err(tr!("{label} is needed.", label = field.label).into());
            }
            values.push((field, value));
        }

        let url = form.build_url(|key| {
            values
                .iter()
                .find(|(field, _)| field.key == key)
                .map(|(_, value)| value.clone())
                .unwrap_or_default()
        });
        // A URL that arrived already built may carry a password in its
        // userinfo, and the import path is exactly that: one plain field, no
        // `secret` on it, so `build_url` had nothing to blank and the password
        // went into the settings file in the clear. Taken out here rather than
        // at the import path alone, so no future form can reintroduce it.
        let (url, url_password) = database::protocol::split_password(&url);

        // A URL pasted into the import path arrived under a stand-in engine
        // carrying no driver at all (see `imported_entry`), and it was saved
        // that way: a connection naming no driver, which nothing can ever open,
        // and which made `Test Connection` return without a word. The scheme is
        // the only thing that says what a URL is for, so it is read here.
        let driver = if engine.driver.is_empty() {
            driver_registry::driver_for_url(&url)
                .ok_or_else(|| {
                    SharedString::from(t("That URL's scheme names no engine this build knows. \
                         Pick the engine from the list instead."))
                })?
                .to_string()
        } else {
            engine.driver.to_string()
        };

        Ok(Filled {
            name,
            driver,
            url,
            // A field marked secret wins: it is what the person typed into
            // this form, while the one in the URL may be left over from
            // whatever they pasted.
            secret: values
                .iter()
                .find(|(field, value)| field.secret && !value.is_empty())
                .map(|(_, value)| value.clone())
                .or(url_password),
        })
    }

    /// Opens the connection, reports, and closes it again.
    ///
    /// Worth having as its own button: everything else on this form is guesses
    /// until something on the other end agrees, and finding out after saving
    /// means editing a settings file to correct it.
    pub(crate) fn test_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let filled = match self.filled(cx) {
            Ok(filled) => filled,
            Err(message) => {
                self.error = Some(message);
                cx.notify();
                return;
            }
        };
        // Looked up by the driver the form resolved rather than by the engine
        // on screen: the import path's engine is a stand-in with no driver, so
        // this lookup failed for it -- and failed by returning, which is a
        // button that does nothing at all when pressed.
        let Some(descriptor) = self
            .drivers
            .registry(cx)
            .read(cx)
            .get(&filled.driver)
            .cloned()
        else {
            self.error = Some(
                tr!(
                    "No driver called `{driver}` is registered.",
                    driver = filled.driver
                )
                .into(),
            );
            cx.notify();
            return;
        };

        self.error = None;
        self.test = TestState::Running;
        cx.notify();

        let config = crate::connection_store::ConnectionConfig {
            name: filled.name.clone(),
            driver: filled.driver.clone(),
            url: filled.url.clone(),
        };
        let secret = filled.secret;
        let drivers = self.drivers.clone();
        self._test_task = Some(cx.spawn_in(window, async move |this, cx| {
            let opened =
                crate::session::Session::open(drivers, descriptor, config, secret, cx).await;
            this.update(cx, |this, cx| {
                this.test = match opened {
                    // Dropped right here, which kills the driver: this was a
                    // question, not a session.
                    Ok(session) => TestState::Reached(session.driver_name.into()),
                    Err(error) => TestState::Refused(error_text(&error).into()),
                };
                cx.notify();
            })
            .ok();
        }));
    }

    pub(crate) fn engine(&self) -> Option<&CatalogueEntry> {
        match &self.step {
            Step::Downloading { engine, .. }
            | Step::Asking { engine }
            | Step::Filling { engine, .. }
            | Step::Unreachable { engine, .. } => Some(engine),
            Step::PickEngine => None,
        }
    }

    /// Writes the connection down, and optionally opens it.
    pub(crate) fn save(&mut self, connect: bool, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        let filled = match self.filled(cx) {
            Ok(filled) => filled,
            Err(message) => {
                self.error = Some(message);
                cx.notify();
                return;
            }
        };
        if let Err(message) = filled.save(&workspace, cx) {
            self.error = Some(message);
            cx.notify();
            return;
        }

        if connect {
            filled.connect(&workspace, window, cx);
        }
        cx.emit(DismissEvent);
    }

    /// Back to the engine list, keeping whatever name was typed.
    pub(crate) fn back(&mut self, cx: &mut Context<Self>) {
        self.step = Step::PickEngine;
        self.error = None;
        self.test = TestState::Untested;
        cx.notify();
    }

    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

/// A form that has been read and found complete.
pub(crate) struct Filled {
    name: String,
    driver: String,
    pub(crate) url: String,
    /// Kept apart from `url` the whole way down: this goes to the keychain and
    /// nowhere else.
    pub(crate) secret: Option<String>,
}

impl Filled {
    /// A connection to a database that is one file: its URL is the file's
    /// path, and it has no secret.
    pub(crate) fn for_file(name: String, driver: &str, url: String) -> Self {
        Self {
            name,
            driver: driver.to_string(),
            url,
            secret: None,
        }
    }

    /// Writes the connection into the user's settings, and its password into
    /// the keychain.
    ///
    /// Settings rather than a store belonging to this dialog: a connection
    /// added here and one typed by hand must be the same thing, or the two
    /// would drift and only one of them would be in anyone's backup.
    fn save(&self, workspace: &WeakEntity<Workspace>, cx: &mut App) -> Result<(), SharedString> {
        if let Some(clash) = name_clash(&self.name, cx) {
            return Err(clash);
        }

        if let Some(secret) = &self.secret {
            write_secret(
                zode_credentials_provider::global(cx),
                self.url.clone(),
                self.name.clone(),
                secret.clone(),
                cx,
            )
            // Detached: the settings write below is what makes the connection
            // appear, and a keychain slow to answer should not hold the dialog.
            .detach();
        }

        let entry = settings::DatabaseConnectionContent {
            name: Some(self.name.clone()),
            driver: Some(self.driver.clone()),
            url: Some(self.url.clone()),
            safety: None,
        };
        // Taken from the project rather than from a global, which is also what
        // keeps this crate off a direct dependency on `fs`.
        let fs = workspace
            .update(cx, |workspace, cx| {
                workspace.project().read(cx).fs().clone()
            })
            .map_err(|_| SharedString::from(t("This window is closing.")))?;
        settings::update_settings_file(fs, cx, move |content, _cx| {
            content
                .database
                .get_or_insert_default()
                .connections
                .get_or_insert_default()
                .push(entry);
        });
        Ok(())
    }

    /// Opens the connection that was just saved.
    ///
    /// Deferred, because the node it opens does not exist yet: the settings
    /// write above is what creates it, and the panel only hears about that on
    /// the next settings notification.
    pub(crate) fn connect(
        &self,
        workspace: &WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (workspace, name) = (workspace.clone(), self.name.clone());
        window
            .spawn(cx, async move |cx| {
                // A pane item now, not a dock panel: the database lives in a tab.
                let panel = workspace
                    .update(cx, |workspace, cx| {
                        workspace.items_of_type::<crate::DatabasePanel>(cx).next()
                    })
                    .ok()
                    .flatten()?;
                panel
                    .update_in(cx, |panel, window, cx| {
                        let index = panel.index_of(&name)?;
                        panel.toggle_connection(index, window, cx);
                        panel.set_active(index, window, cx);
                        Some(())
                    })
                    .ok()
            })
            .detach();
    }
}

/// Refuses a name another connection already has.
///
/// A project pins a connection by name, so two called the same thing would pin
/// each other's -- and the keychain entry is found through the connection, not
/// through the row.
pub(crate) fn name_clash(name: &str, cx: &App) -> Option<SharedString> {
    DatabaseSettings::get_global(cx)
        .connections
        .iter()
        .any(|connection| connection.name == name)
        .then(|| tr!("There is already a connection called \"{name}\".", name).into())
}

impl ModalView for ConnectionModal {}

impl EventEmitter<DismissEvent> for ConnectionModal {}

impl Focusable for ConnectionModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.step {
            Step::PickEngine => self.search_editor.focus_handle(cx),
            Step::Filling { .. } => self.name_editor.focus_handle(cx),
            _ => self.focus_handle.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database_panel_tests::modal_for_test;
    use database::install::test_support::{
        archive_asset_for, driver_archive, manifest_for, plant_driver, sha256_of,
        signed_manifest_for,
    };
    use database::signature::SIGNED_MANIFEST_ASSET;
    use http_client::{FakeHttpClient, HttpClient};
    use tempfile::TempDir;

    /// Each group is one run, so its header is drawn once; inside it the
    /// engines that are installed come first.
    #[test]
    fn every_group_is_listed_once_and_whole() {
        let entry = |name: &'static str, group: &'static str, installed: bool| CatalogueEntry {
            name: SharedString::new_static(name),
            group: SharedString::new_static(group),
            installed,
            ..engine(installed)
        };
        let sorted = sort_engines(vec![
            entry("MariaDB", "Relational", false),
            entry("MongoDB", "Document", false),
            entry("MySQL", "Relational", true),
            entry("CockroachDB", "Relational", false),
            entry("Oracle", "Relational", false),
        ]);
        let names: Vec<_> = sorted.iter().map(|engine| engine.name.as_ref()).collect();
        assert_eq!(
            names,
            ["MySQL", "CockroachDB", "MariaDB", "Oracle", "MongoDB"]
        );
        let mut seen: Vec<&str> = Vec::new();
        for engine in &sorted {
            if seen.last() != Some(&engine.group.as_ref()) {
                assert!(
                    !seen.contains(&engine.group.as_ref()),
                    "{} appears in two places",
                    engine.group
                );
                seen.push(engine.group.as_ref());
            }
        }
    }

    fn engine(installed: bool) -> CatalogueEntry {
        CatalogueEntry {
            driver: "example".into(),
            name: "Example".into(),
            description: "An engine".into(),
            group: "Relational".into(),
            installed,
            downloaded: false,
            hand_placed: false,
        }
    }

    fn server_form() -> ConnectionForm {
        ConnectionForm {
            fields: vec![
                ConnectionField {
                    key: "host".into(),
                    label: "Host".into(),
                    group: Some("Connection".into()),
                    default: Some("localhost".into()),
                    url_encoded: true,
                    ..Default::default()
                },
                ConnectionField {
                    key: "password".into(),
                    label: "Password".into(),
                    group: Some("Authentication".into()),
                    secret: true,
                    ..Default::default()
                },
            ],
            url_template: "example://{host}".into(),
        }
    }

    /// A driver that predates `connection_form` -- or one whose DSN does not
    /// decompose -- must still be addable, not left out of the dialog.
    #[gpui::test]
    async fn a_driver_that_declares_no_form_is_asked_for_a_url(cx: &mut gpui::TestAppContext) {
        let (modal, cx) = modal_for_test(cx, &["postgres", "sqlite", "mysql", "mongodb"]).await;

        modal.update_in(cx, |modal, window, cx| {
            modal.show_form(engine(true), None, window, cx);
            let Step::Filling { form, .. } = &modal.step else {
                panic!("the form should be showing");
            };
            assert_eq!(form.fields.len(), 1);
            assert_eq!(form.fields[0].key, "url");
        });
    }

    /// A default the driver supplied is a field already answered. Making the
    /// user retype `localhost` would be asking them to do the driver's work.
    #[gpui::test]
    async fn a_declared_default_arrives_already_typed(cx: &mut gpui::TestAppContext) {
        let (modal, cx) = modal_for_test(cx, &["postgres", "sqlite", "mysql", "mongodb"]).await;

        modal.update_in(cx, |modal, window, cx| {
            modal.show_form(engine(true), Some(server_form()), window, cx);
            let Step::Filling { inputs, .. } = &modal.step else {
                panic!("the form should be showing");
            };
            assert_eq!(inputs[0].read(cx).text(cx), "localhost");
            assert_eq!(
                modal.name_editor.read(cx).text(cx),
                "Example",
                "the engine's name is a better first guess than an empty box"
            );
        });
    }

    /// A blank password is a server that wants none; a blank anything else is
    /// an address with a hole in it.
    #[gpui::test]
    async fn a_blank_required_field_is_refused_and_a_blank_password_is_not(
        cx: &mut gpui::TestAppContext,
    ) {
        let (modal, cx) = modal_for_test(cx, &["postgres", "sqlite", "mysql", "mongodb"]).await;

        modal.update_in(cx, |modal, window, cx| {
            modal.show_form(engine(true), Some(server_form()), window, cx);
            let Step::Filling { inputs, .. } = &modal.step else {
                panic!("the form should be showing");
            };
            let inputs = inputs.clone();

            inputs[0].update(cx, |editor, cx| editor.set_text("", window, cx));
            // Matched rather than `expect_err`, which would need `Debug` on a
            // struct holding a password.
            let refused = match modal.filled(cx) {
                Ok(_) => panic!("a blank host is not an address"),
                Err(message) => message,
            };
            assert!(refused.contains("Host"), "{refused}");

            inputs[0].update(cx, |editor, cx| editor.set_text("db.example", window, cx));
            let Ok(filled) = modal.filled(cx) else {
                panic!("a blank password is allowed");
            };
            assert_eq!(filled.url, "example://db.example");
            assert!(filled.secret.is_none());
        });
    }

    /// The password must reach the keychain and nothing else. This is the check
    /// that it never travels in the field written to a settings file.
    #[gpui::test]
    async fn a_typed_password_is_kept_out_of_the_url(cx: &mut gpui::TestAppContext) {
        let (modal, cx) = modal_for_test(cx, &["postgres", "sqlite", "mysql", "mongodb"]).await;

        modal.update_in(cx, |modal, window, cx| {
            modal.show_form(engine(true), Some(server_form()), window, cx);
            let Step::Filling { inputs, .. } = &modal.step else {
                panic!("the form should be showing");
            };
            inputs[1].update(cx, |editor, cx| editor.set_text("hunter2", window, cx));

            let Ok(filled) = modal.filled(cx) else {
                panic!("the form is complete");
            };
            assert!(!filled.url.contains("hunter2"), "{}", filled.url);
            assert_eq!(filled.secret.as_deref(), Some("hunter2"));
        });
    }

    /// Every engine Zode knows the name of is listed, including the ones it
    /// cannot reach. An engine missing from the picker is one nobody can
    /// discover is missing.
    ///
    /// Zode bundles no drivers, so "reachable" is now a thing a machine either
    /// has done or has not. One is installed here deliberately: the ordering
    /// this asserts only means anything when both kinds are present.
    #[gpui::test]
    async fn the_picker_lists_engines_with_no_driver_and_marks_them(cx: &mut gpui::TestAppContext) {
        let (modal, cx) = modal_for_test(cx, &["postgres"]).await;

        modal.read_with(cx, |modal, _| {
            assert!(
                modal.engines.iter().any(|engine| !engine.installed),
                "an engine with no driver must still be listed"
            );
            assert!(
                modal.engines.iter().any(|engine| engine.installed),
                "and the shipped ones must be listed as reachable"
            );
            let first_uninstalled = modal
                .engines
                .iter()
                .position(|engine| !engine.installed)
                .unwrap_or_default();
            let last_installed = modal
                .engines
                .iter()
                .rposition(|engine| engine.installed)
                .unwrap_or_default();
            assert!(
                last_installed < first_uninstalled,
                "what someone can reach today must not sit below what they cannot"
            );
        });
    }

    // ---- Downloading a driver ---------------------------------------------

    /// The version the fake server's manifest names, which is the one its archive
    /// is then fetched under.
    const PUBLISHED_VERSION: &str = "0.0.0";

    /// A release serving one driver, and nothing else: the manifest `latest`
    /// serves, the signed one beside it, and the archive.
    fn release_serving(
        manifest: Vec<u8>,
        signed_manifest: Vec<u8>,
        archive: Vec<u8>,
    ) -> std::sync::Arc<dyn HttpClient> {
        FakeHttpClient::create(move |request| {
            let manifest = manifest.clone();
            let signed_manifest = signed_manifest.clone();
            let archive = archive.clone();
            async move {
                let path = request.uri().path().to_string();
                let body = if path.ends_with("zode-db-drivers-manifest.json") {
                    manifest
                } else if path.ends_with(SIGNED_MANIFEST_ASSET) {
                    signed_manifest
                } else if path.ends_with(&archive_asset_for("postgres")) {
                    archive
                } else {
                    return Ok(http_client::Response::builder()
                        .status(404)
                        .body(Default::default())?);
                };
                Ok(http_client::Response::builder()
                    .status(200)
                    .body(body.into())?)
            }
        })
    }

    /// Points the dialog at a release a test serves, into a store it owns.
    async fn release_with(cx: &mut gpui::VisualTestContext, checksum: Checksum) -> TempDir {
        let store = tempfile::tempdir().expect("a temporary directory");
        let archive = driver_archive("postgres").await;
        let published = match checksum {
            Checksum::Correct => sha256_of(&archive),
            Checksum::Wrong => "a".repeat(64),
        };
        let manifest = manifest_for("postgres", &archive, published.clone(), PUBLISHED_VERSION);
        let signed_manifest =
            signed_manifest_for("postgres", &archive, published, PUBLISHED_VERSION);
        cx.update(|_window, cx| {
            cx.set_http_client(release_serving(manifest, signed_manifest, archive));
            driver_registry::set_installer_for_test(store.path().to_path_buf(), cx);
        });
        store
    }

    /// An archive that never arrives: the connection is up and nothing comes.
    struct NeverArrives;

    impl futures::AsyncRead for NeverArrives {
        fn poll_read(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buffer: &mut [u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            std::task::Poll::Pending
        }
    }

    /// Like [`release_with`], but the archive never finishes arriving, so a
    /// download started against it stays in flight for as long as a test wants.
    async fn stalled_release(cx: &mut gpui::VisualTestContext) -> TempDir {
        let store = tempfile::tempdir().expect("a temporary directory");
        let archive = driver_archive("postgres").await;
        let checksum = sha256_of(&archive);
        let manifest = manifest_for("postgres", &archive, checksum.clone(), PUBLISHED_VERSION);
        let signed_manifest =
            signed_manifest_for("postgres", &archive, checksum, PUBLISHED_VERSION);
        let http = FakeHttpClient::create(move |request| {
            let manifest = manifest.clone();
            let signed_manifest = signed_manifest.clone();
            async move {
                let path = request.uri().path().to_string();
                let body: http_client::AsyncBody =
                    if path.ends_with("zode-db-drivers-manifest.json") {
                        manifest.into()
                    } else if path.ends_with(SIGNED_MANIFEST_ASSET) {
                        signed_manifest.into()
                    } else if path.ends_with(&archive_asset_for("postgres")) {
                        http_client::AsyncBody::from_reader(NeverArrives)
                    } else {
                        return Ok(http_client::Response::builder()
                            .status(404)
                            .body(Default::default())?);
                    };
                Ok(http_client::Response::builder().status(200).body(body)?)
            }
        });
        cx.update(|_window, cx| {
            cx.set_http_client(http);
            driver_registry::set_installer_for_test(store.path().to_path_buf(), cx);
        });
        store
    }

    fn waiting_for_postgres(cx: &mut gpui::VisualTestContext) -> usize {
        cx.update(|_window, cx| driver_registry::installer(cx).waiters("postgres"))
    }

    /// Waits for the download to finish, whichever way it ends.
    ///
    /// `run_until_parked` alone is not enough: the install reads and writes
    /// real files, so the task parks on the IO reactor and the test would look
    /// at a bar that has not moved yet. Bounded rather than unbounded so a
    /// download that never finishes fails the test instead of hanging CI.
    async fn until_the_download_ends(
        modal: &Entity<ConnectionModal>,
        cx: &mut gpui::VisualTestContext,
    ) {
        for _ in 0..500 {
            cx.run_until_parked();
            let still_going = modal.read_with(cx, |modal, _| {
                matches!(modal.step, Step::Downloading { .. })
            });
            if !still_going {
                return;
            }
            cx.executor()
                .timer(std::time::Duration::from_millis(10))
                .await;
        }
        panic!("the download never finished");
    }

    enum Checksum {
        Correct,
        Wrong,
    }

    fn select_engine(modal: &mut ConnectionModal, driver: &str, cx: &mut Context<ConnectionModal>) {
        let index = modal
            .engines
            .iter()
            .position(|engine| engine.driver == driver)
            .unwrap_or_else(|| panic!("`{driver}` must be listed"));
        modal.select(index, cx);
    }

    fn postgres_entry(
        modal: &Entity<ConnectionModal>,
        cx: &mut gpui::VisualTestContext,
    ) -> CatalogueEntry {
        modal.read_with(cx, |modal, _| {
            modal
                .engines
                .iter()
                .find(|engine| engine.driver == "postgres")
                .cloned()
                .expect("postgres is listed")
        })
    }

    fn postgres_installed(cx: &mut gpui::VisualTestContext) -> bool {
        cx.update(|_window, cx| {
            driver_registry::global(cx)
                .read(cx)
                .get("postgres")
                .is_some_and(|driver| driver.is_installed())
        })
    }

    /// A downloaded driver can be removed, only once the person says so, and
    /// every way the dialog reads it agrees that it is gone.
    #[gpui::test]
    async fn a_downloaded_driver_is_removed_only_when_confirmed(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let (modal, cx) = modal_for_test(cx, &[]).await;
        let store = release_with(cx, Checksum::Correct).await;
        modal.update_in(cx, |modal, window, cx| {
            select_engine(modal, "postgres", cx);
            modal.advance(window, cx);
        });
        until_the_download_ends(&modal, cx).await;
        modal.update(cx, |modal, cx| modal.reload_engines(cx));
        let engine = postgres_entry(&modal, cx);
        assert!(
            engine.downloaded,
            "a driver Zode fetched is one it may remove"
        );
        let on_disk = store.path().join("postgres");
        assert!(on_disk.exists());

        modal.update_in(cx, |modal, window, cx| {
            modal.remove_driver(engine.clone(), window, cx)
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert!(on_disk.exists(), "cancelling must leave the driver alone");
        assert!(postgres_installed(cx));

        modal.update_in(cx, |modal, window, cx| {
            modal.remove_driver(engine, window, cx)
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer("Remove");
        for _ in 0..500 {
            cx.run_until_parked();
            if !postgres_installed(cx) {
                break;
            }
            cx.executor()
                .timer(std::time::Duration::from_millis(10))
                .await;
        }
        assert!(!on_disk.exists(), "every downloaded version is deleted");
        assert!(!postgres_installed(cx), "the registry no longer offers it");
        let engine = postgres_entry(&modal, cx);
        assert!(!engine.installed && !engine.downloaded);
        modal.read_with(cx, |modal, _| assert_eq!(modal.error, None));
    }

    /// The defect this whole path exists for: Zode bundles no drivers, so the
    /// ordinary state of an engine nobody has used is "absent" -- and Continue
    /// used to answer that by suggesting an extension that was never the
    /// answer for an engine Zode publishes a driver for itself.
    #[gpui::test]
    async fn downloading_a_driver_makes_it_one_the_dialog_can_open(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let (modal, cx) = modal_for_test(cx, &[]).await;
        let _store = release_with(cx, Checksum::Correct).await;

        modal.update_in(cx, |modal, window, cx| {
            select_engine(modal, "postgres", cx);
            modal.advance(window, cx);
            assert!(
                matches!(modal.step, Step::Downloading { .. }),
                "Continue on an absent driver must fetch it, not explain itself"
            );
        });
        until_the_download_ends(&modal, cx).await;

        cx.update(|_window, cx| {
            let registry = driver_registry::global(cx);
            let registry = registry.read(cx);
            assert!(
                registry
                    .get("postgres")
                    .is_some_and(|driver| driver.is_installed()),
                "the registry every other path reads must be updated before anything acts on it"
            );
        });
        modal.read_with(cx, |modal, _| {
            assert!(
                !matches!(modal.step, Step::Downloading { .. }),
                "a finished download must carry on rather than sit on the bar"
            );
            assert!(
                modal
                    .engines
                    .iter()
                    .any(|engine| engine.driver == "postgres" && engine.installed),
                "the list must stop calling it absent"
            );
        });
    }

    /// An unverifiable binary is one that gets executed, so the download is
    /// refused -- and refusing has to leave a way forward, not a dead dialog.
    #[gpui::test]
    async fn a_download_that_fails_its_checksum_says_so_and_offers_another_go(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let (modal, cx) = modal_for_test(cx, &[]).await;
        let _store = release_with(cx, Checksum::Wrong).await;

        modal.update_in(cx, |modal, window, cx| {
            select_engine(modal, "postgres", cx);
            modal.advance(window, cx);
        });
        until_the_download_ends(&modal, cx).await;

        modal.read_with(cx, |modal, _| {
            let Step::Unreachable { engine, message } = &modal.step else {
                panic!("a refused download must say so");
            };
            assert_eq!(engine.driver, "postgres");
            assert!(message.contains("checksum"), "{message}");
            assert!(
                !engine.installed,
                "nothing may be installed from a download that failed its checksum"
            );
        });

        // And the failure must not be cached: Retry has to try, not replay.
        modal.update_in(cx, |modal, window, cx| {
            modal.retry_download(window, cx);
            assert!(matches!(modal.step, Step::Downloading { .. }));
        });
    }

    #[gpui::test]
    async fn cancelling_a_download_returns_to_the_engine_list(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let (modal, cx) = modal_for_test(cx, &[]).await;
        let store = release_with(cx, Checksum::Correct).await;

        modal.update_in(cx, |modal, window, cx| {
            select_engine(modal, "postgres", cx);
            modal.advance(window, cx);
            modal.cancel_download(cx);
            assert!(matches!(modal.step, Step::PickEngine));
        });
        cx.run_until_parked();

        assert_eq!(
            database::install::store::installed_path_in(store.path(), "postgres"),
            None,
            "giving up must leave the store as it was"
        );
    }

    /// Esc, a click outside, and the window closing all drop the task that waits
    /// without going through Cancel. The installer stops a download only when
    /// the last caller waiting has left, so a place left behind by one of those
    /// would make a Cancel pressed later cancel nothing.
    #[gpui::test]
    async fn dismissing_the_dialog_gives_up_its_place_in_the_download(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let (modal, cx) = modal_for_test(cx, &[]).await;
        let _store = stalled_release(cx).await;

        modal.update_in(cx, |modal, window, cx| {
            select_engine(modal, "postgres", cx);
            modal.advance(window, cx);
        });
        assert_eq!(waiting_for_postgres(cx), 1);

        modal.update(cx, |modal, _| modal.set_task(None));
        cx.run_until_parked();

        assert_eq!(
            waiting_for_postgres(cx),
            0,
            "a dialog that was dismissed is not still waiting"
        );
    }

    #[gpui::test]
    async fn a_cancel_after_an_earlier_dismissal_still_cancels(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let (modal, cx) = modal_for_test(cx, &[]).await;
        let store = stalled_release(cx).await;
        modal.update_in(cx, |modal, window, cx| {
            select_engine(modal, "postgres", cx);
            modal.advance(window, cx);
        });
        modal.update(cx, |modal, _| modal.set_task(None));
        cx.run_until_parked();

        modal.update_in(cx, |modal, window, cx| {
            modal.step = Step::PickEngine;
            select_engine(modal, "postgres", cx);
            modal.advance(window, cx);
        });
        assert_eq!(
            waiting_for_postgres(cx),
            1,
            "the second download is a new one, with one caller waiting"
        );
        modal.update(cx, |modal, cx| modal.cancel_download(cx));
        cx.run_until_parked();

        assert_eq!(waiting_for_postgres(cx), 0, "Cancel must have cancelled it");
        assert!(
            !store.path().join("postgres").exists()
                || std::fs::read_dir(store.path().join("postgres"))
                    .map(|entries| entries.count() == 0)
                    .unwrap_or(true),
            "a cancelled download must not leave its partial file behind"
        );
    }

    /// Drivers downloaded by earlier versions of Zode have no marker, so they read
    /// as hand-placed: the trash icon has to stay, and what it asks has to name
    /// what is about to be deleted and say it may not come back.
    #[gpui::test]
    async fn a_driver_with_no_marker_is_removed_after_a_confirmation_that_names_the_path(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let (modal, cx) = modal_for_test(cx, &[]).await;
        let store = tempfile::tempdir().expect("a temporary directory");
        plant_driver(store.path(), "postgres", "0.1.4", false);
        cx.update(|_window, cx| {
            driver_registry::set_installer_for_test(store.path().to_path_buf(), cx);
            driver_registry::refresh("postgres", cx);
        });
        modal.update(cx, |modal, cx| modal.reload_engines(cx));
        let engine = postgres_entry(&modal, cx);
        assert!(
            engine.downloaded && engine.hand_placed,
            "the trash icon is offered, as for one that may be hand-placed: {engine:?}"
        );
        let directory = store.path().join("postgres");

        modal.update_in(cx, |modal, window, cx| {
            modal.remove_driver(engine.clone(), window, cx)
        });
        cx.run_until_parked();
        let (question, detail) = cx.pending_prompt().expect("it must ask first");
        let shown = directory.display().to_string();
        assert!(question.contains(&shown), "{question}");
        assert!(detail.contains(&shown), "{detail}");
        assert!(detail.contains("cannot be downloaded again"), "{detail}");
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert!(directory.exists(), "cancelling must leave the driver alone");

        modal.update_in(cx, |modal, window, cx| {
            modal.remove_driver(engine, window, cx)
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer("Remove");
        for _ in 0..500 {
            cx.run_until_parked();
            if !postgres_installed(cx) {
                break;
            }
            cx.executor()
                .timer(std::time::Duration::from_millis(10))
                .await;
        }
        assert!(!directory.exists());
        assert!(!postgres_installed(cx));
        modal.read_with(cx, |modal, _| assert_eq!(modal.error, None));
    }

    /// The protocol-mismatch message tells someone to remove the driver and
    /// download it again, so removing must be possible for every driver that
    /// message can be shown for -- including one with nothing saying who
    /// installed it, and one stray unmarked version beside the rest.
    #[gpui::test]
    async fn a_stray_unmarked_version_does_not_make_a_driver_impossible_to_remove(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let (modal, cx) = modal_for_test(cx, &[]).await;
        let store = tempfile::tempdir().expect("a temporary directory");
        plant_driver(store.path(), "postgres", "0.1.4", true);
        plant_driver(store.path(), "postgres", "0.1.3", false);
        cx.update(|_window, cx| {
            driver_registry::set_installer_for_test(store.path().to_path_buf(), cx);
            driver_registry::refresh("postgres", cx);
        });
        modal.update(cx, |modal, cx| modal.reload_engines(cx));
        let engine = postgres_entry(&modal, cx);

        modal.update_in(cx, |modal, window, cx| {
            modal.remove_driver(engine, window, cx)
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer("Remove");
        for _ in 0..500 {
            cx.run_until_parked();
            if !postgres_installed(cx) {
                break;
            }
            cx.executor()
                .timer(std::time::Duration::from_millis(10))
                .await;
        }

        assert!(!store.path().join("postgres").exists());
        modal.read_with(cx, |modal, _| assert_eq!(modal.error, None));
    }

    /// Oracle and SQL Server share a wire protocol with nothing Zode ships, so
    /// there is no driver to go and get. Offering to download one would be a
    /// button that can only fail.
    #[gpui::test]
    async fn an_engine_zode_publishes_no_driver_for_is_not_offered_a_download(
        cx: &mut gpui::TestAppContext,
    ) {
        let (modal, cx) = modal_for_test(cx, &[]).await;

        modal.update_in(cx, |modal, window, cx| {
            select_engine(modal, "oracle", cx);
            modal.advance(window, cx);

            assert!(
                matches!(modal.step, Step::PickEngine),
                "there is nothing to download, so nothing may be started"
            );
            let error = modal.error.clone().expect("it must still say why");
            assert!(error.contains("extension"), "{error}");
        });
    }

    /// Continue on an engine with no driver must say why rather than doing
    /// nothing, which is the worst answer a button can give.
    #[gpui::test]
    async fn continuing_on_an_uninstalled_engine_explains_itself(cx: &mut gpui::TestAppContext) {
        let (modal, cx) = modal_for_test(cx, &["postgres", "sqlite", "mysql", "mongodb"]).await;

        modal.update_in(cx, |modal, window, cx| {
            let index = modal
                .engines
                .iter()
                .position(|engine| !engine.installed)
                .expect("one engine has no driver");
            modal.select(index, cx);
            modal.advance(window, cx);

            assert!(
                matches!(modal.step, Step::PickEngine),
                "it must not move on to a form it cannot fill"
            );
            let error = modal.error.clone().expect("it must say why");
            assert!(error.contains("extension"), "{error}");
        });
    }

    /// Searching matches the description too: half of what someone types is
    /// what the engine *is*, which is the whole reason the descriptions exist.
    #[gpui::test]
    async fn the_search_matches_descriptions_as_well_as_names(cx: &mut gpui::TestAppContext) {
        let (modal, cx) = modal_for_test(cx, &["postgres", "sqlite", "mysql", "mongodb"]).await;

        modal.update_in(cx, |modal, window, cx| {
            modal
                .search_editor
                .update(cx, |editor, cx| editor.set_text("wire", window, cx));
            assert!(
                modal.matches(cx).is_empty(),
                "a search matching nothing must narrow to nothing"
            );

            modal
                .search_editor
                .update(cx, |editor, cx| editor.set_text("single file", window, cx));
            let found = modal.matches(cx);
            assert_eq!(
                found.len(),
                1,
                "a phrase from one description must find exactly that engine"
            );
        });
    }

    /// An extension installed here cannot serve a remote host, so in a
    /// remote window the dialog does not send anyone looking for one.
    #[gpui::test]
    async fn in_a_remote_window_an_engine_with_no_driver_is_missing_on_the_host(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::driver_registry::remote_test_support::{HOST_NAME, RecordingHost, remote_host};
        let service = std::rc::Rc::new(RecordingHost::default());
        let (modal, cx) = crate::database_panel_tests::modal_on_host_for_test(cx, &[], |cx| {
            remote_host(service.clone(), cx)
        })
        .await;
        cx.run_until_parked();

        modal.update_in(cx, |modal, window, cx| {
            select_engine(modal, "oracle", cx);
            modal.advance(window, cx);

            assert!(matches!(modal.step, Step::PickEngine));
            let error = modal.error.clone().expect("it must say why");
            assert_eq!(
                error.as_ref(),
                format!("No driver for Oracle is available on {HOST_NAME}.")
            );
        });
    }

    /// In a remote window the host installs its own driver: this machine
    /// downloads nothing, and the dialog says where the driver lives.
    #[gpui::test]
    async fn a_download_in_a_remote_window_happens_on_the_host(cx: &mut gpui::TestAppContext) {
        use crate::driver_registry::remote_test_support::{
            HOST_NAME, REMOTE_POSTGRES, RecordingHost, remote_host,
        };
        let local_store = tempfile::tempdir().expect("a temporary directory");
        let service = std::rc::Rc::new(RecordingHost::default());
        let (modal, cx) = crate::database_panel_tests::modal_on_host_for_test(cx, &[], |cx| {
            driver_registry::set_installer_for_test(local_store.path().to_path_buf(), cx);
            remote_host(service.clone(), cx)
        })
        .await;
        cx.run_until_parked();

        let engine = postgres_entry(&modal, cx);
        assert!(!engine.installed, "the host has no driver yet");
        modal.update_in(cx, |modal, window, cx| {
            assert_eq!(modal.drivers.host_name(), Some(HOST_NAME.into()));
            modal.download_driver(engine, window, cx)
        });
        cx.run_until_parked();

        assert!(
            service.asked.borrow().ends_with(&[
                ("postgres".to_string(), false),
                ("postgres".to_string(), true)
            ]),
            "resolved first, then installed on the host: {:?}",
            service.asked.borrow()
        );
        assert_eq!(
            service.command_host.programs.lock().unwrap().clone(),
            vec![REMOTE_POSTGRES.to_string()],
            "the driver asked what it can do is the host's"
        );
        assert!(
            !postgres_installed(cx),
            "nothing was installed on this machine"
        );
        assert_eq!(
            cx.update(|_window, cx| driver_registry::installer(cx).waiters("postgres")),
            0
        );
        assert!(
            database::install::test_support::directory_entries(local_store.path(), "postgres")
                .is_empty()
        );
        assert!(
            postgres_entry(&modal, cx).installed,
            "the host's answer is what the list shows"
        );
    }
}
