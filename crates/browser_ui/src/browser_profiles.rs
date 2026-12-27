//! The browser's profiles, each signed in to its own accounts, and what is
//! kept for one: its website data and its extensions.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result};
use browser_data::{
    Cookie, Extension, data_directory, extensions,
    profiles::{Profile, ProfileId, Profiles},
};
use futures::lock::Mutex;
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, Global, SharedString, Task, Window};
use i18n::{Message, error_text, mark};
use util::ResultExt as _;
use workspace::Workspace;

use crate::{
    browser_history::{self, KeptHistory},
    browser_passwords,
    browser_view::{BLANK_URL, page_creation_turn},
    page_view::{PageEvents, PageOptions, PageView, page_view_factory},
};

pub(crate) const REMOVED: &str = mark("This browser profile was removed.");
/// A removed profile's files are in use until the browser of its last page has
/// ended. What is left after this many tries waits for the next start.
const REMOVAL_ATTEMPTS: usize = 40;
pub(crate) const REMOVAL_INTERVAL: Duration = Duration::from_millis(500);
/// How many cookies go in before the window gets to draw again.
const COOKIES_AT_ONCE: usize = 100;

pub(crate) struct BrowserProfiles {
    profiles: Profiles,
    /// Where they are kept, or nowhere at all in tests.
    folder: Option<PathBuf>,
    /// Why the list on disk could not be read. It is then left as it is, for
    /// writing over it would lose every profile.
    problem: Option<SharedString>,
    /// Whose turn it is to change the list: a change is written first, and what
    /// it became is only then on show.
    turn: Arc<Mutex<()>>,
    extensions: HashMap<ProfileId, Vec<Extension>>,
    /// Pages now open: a profile's cookies and extensions are reached through
    /// any page of it.
    pages: Vec<(ProfileId, Weak<dyn PageView>)>,
    pub(crate) history: KeptHistory,
}

struct GlobalBrowserProfiles(Entity<BrowserProfiles>);

impl Global for GlobalBrowserProfiles {}

pub(crate) fn init(folder: Option<PathBuf>, cx: &mut App) {
    let (profiles, problem) = match folder
        .as_deref()
        .map(list_file)
        .map(|file| Profiles::load(&file))
    {
        Some(Ok(profiles)) => (profiles, None),
        Some(Err(error)) => {
            log::error!("reading the browser's profiles: {error:#}");
            (Profiles::default(), Some(error_text(&error).into()))
        }
        None => (Profiles::default(), None),
    };
    let store = cx.new(|_| BrowserProfiles {
        profiles,
        history: KeptHistory::new(folder.clone()),
        folder,
        problem,
        turn: Arc::default(),
        extensions: HashMap::new(),
        pages: Vec::new(),
    });
    cx.set_global(GlobalBrowserProfiles(store.clone()));
    store.update(cx, |store, cx| {
        cx.on_app_quit(|store, cx| store.history.write_waiting(cx))
            .detach();
        let unfinished: Vec<_> = store.profiles.removed().cloned().collect();
        for profile in unfinished {
            store.delete_data(profile, cx).detach();
        }
    });
    cx.background_spawn(async { browser_data::delete_old_copies() })
        .detach();
}

fn list_file(folder: &Path) -> PathBuf {
    folder.join("browser-profiles.json")
}

pub(crate) fn global(cx: &App) -> Entity<BrowserProfiles> {
    cx.global::<GlobalBrowserProfiles>().0.clone()
}

/// The profile a tab was saved with, if it is still there.
pub(crate) fn known(saved: Option<&str>, cx: &App) -> ProfileId {
    saved
        .and_then(ProfileId::parse)
        .filter(|id| global(cx).read(cx).has(id))
        .unwrap_or_default()
}

/// The profile a new tab of `workspace` gets: its project's, or the default.
pub(crate) fn for_new_tab(workspace: &Workspace, cx: &App) -> ProfileId {
    let project = project_folder(workspace, cx);
    global(cx).read(cx).list().for_new_tab(project.as_deref())
}

/// What a project's choice of profile is kept under.
pub(crate) fn project_folder(workspace: &Workspace, cx: &App) -> Option<PathBuf> {
    let worktree = workspace.visible_worktrees(cx).next()?;
    Some(worktree.read(cx).abs_path().to_path_buf())
}

impl BrowserProfiles {
    pub(crate) fn is_ready(cx: &App) -> bool {
        cx.has_global::<GlobalBrowserProfiles>()
    }

    pub(crate) fn list(&self) -> &Profiles {
        &self.profiles
    }

    /// Whether `id` is still there. With a list that cannot be read there is no
    /// telling, and its tabs keep what they were saved with.
    pub(crate) fn has(&self, id: &ProfileId) -> bool {
        self.problem.is_some() || self.profiles.get(id).is_some()
    }

    pub(crate) fn problem(&self) -> Option<&SharedString> {
        self.problem.as_ref()
    }

    pub(crate) fn name(&self, id: &ProfileId) -> SharedString {
        self.profiles
            .get(id)
            .map_or_else(SharedString::default, |profile| shown_name(profile).into())
    }

    pub(crate) fn all(&self) -> Vec<Profile> {
        let mut profiles = self.profiles.all();
        for profile in &mut profiles {
            profile.name = shown_name(profile.clone());
        }
        profiles
    }

    /// Changes the list and keeps it, or leaves it as it was.
    pub(crate) fn change<R: Send + 'static>(
        &mut self,
        change: impl FnOnce(&mut Profiles) -> Result<R> + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<R>> {
        if let Some(problem) = &self.problem {
            return Task::ready(Err(anyhow::anyhow!("{problem}")));
        }
        let turn = self.turn.clone();
        let file = self.folder.as_deref().map(list_file);
        let profiles = self.profiles.clone();
        cx.spawn(async move |this, cx| {
            let _turn = turn.lock().await;
            let (profiles, changed) = cx
                .background_spawn(async move {
                    match file {
                        Some(file) => Profiles::change(&file, change),
                        None => {
                            let mut profiles = profiles;
                            let changed = change(&mut profiles)?;
                            Ok((profiles, changed))
                        }
                    }
                })
                .await?;
            this.update(cx, |this, cx| {
                this.profiles = profiles;
                cx.notify();
            })?;
            Ok(changed)
        })
    }

    /// Takes a profile off the list and deletes what was kept for it, once the
    /// tabs that had it have let go of it.
    pub(crate) fn remove(&mut self, id: ProfileId, cx: &mut Context<Self>) -> Task<Result<()>> {
        let removing = self.change(
            {
                let id = id.clone();
                move |profiles| profiles.remove(&id)
            },
            cx,
        );
        cx.spawn(async move |this, cx| {
            removing.await?;
            this.update(cx, |this, cx| this.let_go_of(id, cx))
        })
    }

    /// Whether `profile` is on the list as it now is on disk, where another
    /// Zode may have removed it since this one read the list: what is kept for
    /// a profile after that, nothing deletes. If it is gone, this Zode takes the
    /// list as it is, which moves its tabs, and lets go of the profile.
    pub(crate) fn still_there(&self, profile: &ProfileId, cx: &mut Context<Self>) -> Task<bool> {
        if !self.has(profile) {
            return Task::ready(false);
        }
        let file = self.folder.as_deref().map(list_file);
        let Some(file) = file.filter(|_| self.problem.is_none()) else {
            return Task::ready(true);
        };
        let (turn, profile) = (self.turn.clone(), profile.clone());
        cx.spawn(async move |this, cx| {
            let _turn = turn.lock().await;
            let read = cx.background_spawn(async move { list_on_disk(&file) });
            let Some(profiles) = read.await else {
                return true;
            };
            if profiles.get(&profile).is_some() {
                return true;
            }
            this.update(cx, |this, cx| {
                this.profiles = profiles;
                this.let_go_of(profile, cx);
                cx.notify();
            })
            .ok();
            false
        })
    }

    /// Drops what this Zode holds of a profile that is off the list. What was
    /// kept for it is deleted only when the list names it as removed: one put
    /// back from a copy leaves a profile out that nobody removed.
    fn let_go_of(&mut self, profile: ProfileId, cx: &mut Context<Self>) {
        self.extensions.remove(&profile);
        browser_passwords::forget(&profile, cx);
        if self.profiles.removed().any(|removed| *removed == profile) {
            self.delete_data(profile, cx).detach();
        }
    }

    /// Deletes all that was kept for a removed profile. The list has it as
    /// removed until nothing is left, so that Zode quitting only delays this.
    fn delete_data(&self, profile: ProfileId, cx: &mut Context<Self>) -> Task<()> {
        let Some(folder) = self.folder.clone() else {
            return Task::ready(());
        };
        let vault = browser_passwords::vault_file(&folder, &profile);
        let history = browser_history::history_file(&folder, &profile);
        self.history.forget(&profile);
        let kept = [
            data_directory(&folder, &profile),
            extensions_folder(&folder, &profile),
            vault.with_added_extension("lock"),
            history.with_added_extension("lock"),
            history,
        ];
        cx.spawn(async move |this, cx| {
            let mut problem = None;
            for _ in 0..REMOVAL_ATTEMPTS {
                cx.background_executor().timer(REMOVAL_INTERVAL).await;
                let in_use = this.read_with(cx, |this, _| this.has_open_page(&profile));
                match in_use {
                    Ok(false) => {}
                    Ok(true) => continue,
                    Err(_) => return,
                }
                let outside = cx.update(|cx| match page_view_factory(cx) {
                    Some(factory) => factory.forget_profile(&profile, cx),
                    None => Task::ready(Ok(false)),
                });
                let outside = outside.await;
                let (vault, kept) = (vault.clone(), kept.clone());
                let inside = cx
                    .background_spawn(async move {
                        let mut found = false;
                        if vault.try_exists()? {
                            // Another Zode may be saving to it.
                            let _turn = browser_data::lock(&vault)?;
                            found |= delete(&vault).context("deleting its passwords")?;
                        }
                        for path in &kept {
                            found |= delete(path)
                                .with_context(|| format!("deleting {}", path.display()))?;
                        }
                        anyhow::Ok(found)
                    })
                    .await;
                match outside.and_then(|outside| Ok(inside? || outside)) {
                    // A browser that is ending may write some of it once more.
                    Ok(true) => problem = None,
                    Ok(false) => {
                        let done = this.update(cx, |this, cx| {
                            let profile = profile.clone();
                            this.change(
                                move |profiles| {
                                    profiles.data_deleted(&profile);
                                    Ok(())
                                },
                                cx,
                            )
                        });
                        if let Ok(done) = done {
                            done.await.log_err();
                        }
                        return;
                    }
                    Err(error) => problem = Some(error),
                }
            }
            log::warn!(
                "a removed browser profile still has data, to be deleted at the next start: {}",
                problem.map_or_else(|| "it is in use".to_string(), |error| format!("{error:#}"))
            );
        })
    }

    pub(crate) fn page_opened(&mut self, profile: ProfileId, page: &Rc<dyn PageView>) {
        self.pages.retain(|(_, page)| page.strong_count() > 0);
        self.pages.push((profile, Rc::downgrade(page)));
    }

    fn has_open_page(&self, profile: &ProfileId) -> bool {
        self.pages
            .iter()
            .any(|(of, page)| of == profile && page.strong_count() > 0)
    }

    fn open_page(&self, profile: &ProfileId) -> Option<Rc<dyn PageView>> {
        self.pages
            .iter()
            .filter(|(of, _)| of == profile)
            .find_map(|(_, page)| page.upgrade())
    }

    /// The folder `profile`'s extensions are kept in, which no test has.
    pub(crate) fn extensions_folder(&self, profile: &ProfileId) -> Option<PathBuf> {
        Some(extensions_folder(self.folder.as_deref()?, profile))
    }

    /// What is known to be installed for `profile`, without looking.
    pub(crate) fn extensions(&self, profile: &ProfileId) -> &[Extension] {
        self.extensions.get(profile).map_or(&[], Vec::as_slice)
    }

    /// Looks for `profile`'s extensions, again if it was done before. `None`
    /// when there is no telling: a browser told of none would drop those it has.
    pub(crate) fn read_extensions(
        &self,
        profile: &ProfileId,
        cx: &mut Context<Self>,
    ) -> Task<Option<Vec<Extension>>> {
        let supported = page_view_factory(cx).is_some_and(|factory| factory.supports_extensions());
        let Some(folder) = self.extensions_folder(profile).filter(|_| supported) else {
            return Task::ready(Some(self.extensions(profile).to_vec()));
        };
        let read = cx.background_spawn(async move { installed_extensions(&folder) });
        let profile = profile.clone();
        cx.spawn(async move |this, cx| {
            let found = read
                .await
                .context("reading a browser profile's extensions")
                .log_err()?;
            this.update(cx, |this, cx| {
                let known = this.extensions.entry(profile).or_default();
                if *known != found {
                    known.clone_from(&found);
                    cx.notify();
                }
            })
            .ok();
            Some(found)
        })
    }
}

/// Only the default profile has a name that is not the user's own.
fn shown_name(profile: Profile) -> String {
    if profile.id.is_default() {
        i18n::translated(&profile.name).map_or(profile.name, str::to_string)
    } else {
        profile.name
    }
}

fn extensions_folder(folder: &Path, profile: &ProfileId) -> PathBuf {
    folder.join("browser-extensions").join(profile.as_str())
}

/// Shown for an extension that is there and cannot be described.
const UNREADABLE: &str = mark(
    "Its files could not be read, so what it can reach is not known. \
    Remove it and add it again.",
);

/// Leaves out what an installation that was cut short may have left behind.
fn installed_extensions(folder: &Path) -> std::io::Result<Vec<Extension>> {
    if !folder.try_exists()? {
        return Ok(Vec::new());
    }
    // One that is being replaced is not there for a moment.
    let _turn = extensions::lock_installed(folder)?;
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(browser_data::store_id) else {
            continue;
        };
        let folder = entry.path();
        let read = extensions::read(&folder)
            .with_context(|| format!("reading the extension in {}", folder.display()));
        match read.log_err() {
            Some(extension) => found.push(extension),
            None if folder.join("manifest.json").try_exists()? => {
                // Still named: a browser told that it is gone would delete what
                // it stored.
                found.push(Extension {
                    name: id.clone(),
                    id,
                    version: String::new(),
                    description: i18n::translate(UNREADABLE).into(),
                    permissions: Vec::new(),
                    sites: Vec::new(),
                    optional: Vec::new(),
                    popup: None,
                    options: None,
                    folder,
                });
            }
            None => {}
        }
    }
    found.sort_by_key(|extension: &Extension| extension.name.to_lowercase());
    Ok(found)
}

/// The list as it now is on disk, where another Zode may have changed it.
/// `None` when it tells nothing: it cannot be read, or it is gone, and a list
/// that is gone has removed no profile.
fn list_on_disk(file: &Path) -> Option<Profiles> {
    let read = || -> Result<Option<Profiles>> {
        if !file.try_exists()? {
            return Ok(None);
        }
        Profiles::load(file).map(Some)
    };
    read()
        .context("reading the list of browser profiles")
        .log_err()
        .flatten()
}

/// Whether `profile` is off the list as it now is on disk.
pub(crate) fn is_removed(folder: &Path, profile: &ProfileId) -> bool {
    list_on_disk(&list_file(folder)).is_some_and(|profiles| profiles.get(profile).is_none())
}

/// Deletes a file or a whole folder; false when there was none.
pub(crate) fn delete(path: &Path) -> std::io::Result<bool> {
    let deleted = match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(error) => Err(error),
    };
    match deleted {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// A page of `profile` to reach its data through: one that is open, or one made
/// for it that nobody sees, closed with its last handle. Neither may be let go
/// of inside an update.
pub(crate) fn page_of(
    profile: ProfileId,
    window: &Window,
    cx: &mut App,
) -> Task<Result<Rc<dyn PageView>>> {
    let store = global(cx);
    let turn = page_creation_turn(&profile, cx);
    window.spawn(cx, async move |cx| {
        let _creating = turn.lock().await;
        let there = store.update(cx, |store, cx| store.still_there(&profile, cx));
        anyhow::ensure!(there.await, REMOVED);
        if let Some(page) = store.read_with(cx, |store, _| store.open_page(&profile)) {
            return Ok(page);
        }
        let factory = cx
            .update(|_, cx| page_view_factory(cx))?
            .context(mark("The in-IDE browser is not available on this system."))?;
        let extensions = store
            .update(cx, |store, cx| store.read_extensions(&profile, cx))
            .await;
        let options = PageOptions {
            url: BLANK_URL.to_string(),
            bounds: gpui::Bounds::default(),
            user_agent: None,
            profile: profile.clone(),
            extensions,
            events: PageEvents::channel().0,
            devtools_capture: false,
            sign_in_capture: false,
        };
        let window = cx.window_handle();
        let page = factory.create(options, window, cx).await?;
        page.set_visible(false);
        store.update(cx, |store, _| store.page_opened(profile, &page));
        Ok(page)
    })
}

/// Puts `cookies` in `profile`, and answers with how many it took.
pub(crate) fn add_cookies(
    profile: ProfileId,
    cookies: Vec<Cookie>,
    window: &Window,
    cx: &mut App,
) -> Task<Result<usize>> {
    let page = page_of(profile, window, cx);
    cx.spawn(async move |cx: &mut AsyncApp| {
        let page = page.await?;
        let mut taken = 0;
        for cookies in cookies.chunks(COOKIES_AT_ONCE) {
            taken += page.set_cookies(cookies.to_vec()).await?;
            cx.background_executor()
                .timer(Duration::from_millis(1))
                .await;
        }
        Ok(taken)
    })
}

/// Has the pages of `profile` that are open take on the extensions now kept for
/// it. `renewed` is one whose files were replaced, which a browser does not see.
pub(crate) fn apply_extensions(
    profile: ProfileId,
    renewed: Option<String>,
    cx: &mut App,
) -> Task<Result<()>> {
    let store = global(cx);
    let turn = page_creation_turn(&profile, cx);
    cx.spawn(async move |cx: &mut AsyncApp| {
        // A page being made is given the ones that were there when it began.
        let _creating = turn.lock().await;
        let extensions = store
            .update(cx, |store, cx| store.read_extensions(&profile, cx))
            .await
            .context(mark("The profile's extensions could not be read."))?;
        // With none open, the next page takes them on as it is made.
        match store.read_with(cx, |store, _| store.open_page(&profile)) {
            Some(page) => page.sync_extensions(extensions, renewed).await,
            None => Ok(()),
        }
    })
}

/// One extension that fails keeps no other from being tried.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn all_or_errors(errors: Vec<anyhow::Error>) -> Result<()> {
    if errors.is_empty() {
        return Ok(());
    }
    anyhow::bail!(Message::joined(&errors, ". "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whole_extensions_are_listed_by_name() {
        let app_data = tempfile::tempdir().unwrap();
        let into = extensions_folder(app_data.path(), &ProfileId::default());
        for name in ["zeta", "Alpha"] {
            let source = app_data.path().join(name);
            std::fs::create_dir_all(&source).unwrap();
            let manifest = format!(r#"{{"manifest_version":3,"name":"{name}","version":"1"}}"#);
            std::fs::write(source.join("manifest.json"), manifest).unwrap();
            browser_data::install_folder(&source, &into).unwrap();
        }
        std::fs::create_dir_all(into.join(".staging-1")).unwrap();
        std::fs::create_dir_all(into.join("a".repeat(32))).unwrap();

        let found = installed_extensions(&into).unwrap();
        let names: Vec<_> = found.iter().map(|extension| &extension.name).collect();
        assert_eq!(names, ["Alpha", "zeta"]);
        let damaged = found[1].id.clone();
        std::fs::write(into.join(&damaged).join("manifest.json"), "{").unwrap();
        let found = installed_extensions(&into).unwrap();
        assert!(
            found
                .iter()
                .any(|extension| extension.id == damaged && extension.description == UNREADABLE),
            "a browser that is not told of it deletes what it stored"
        );
        let none = app_data.path().join("none");
        assert!(installed_extensions(&none).unwrap().is_empty());
        std::fs::write(&none, "").unwrap();
        assert!(
            installed_extensions(&none).is_err(),
            "that is no empty list"
        );
    }
}
