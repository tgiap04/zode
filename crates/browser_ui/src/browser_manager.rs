//! The window for what the browser keeps: profiles, cookies taken over from
//! other browsers, saved passwords and extensions.

mod cookies_page;
mod extensions_page;
mod passwords_page;
mod profiles_page;

#[cfg(test)]
mod browser_manager_tests;

use anyhow::{Context as _, Result};
use browser_data::profiles::ProfileId;
use gpui::{
    AnyView, App, AppContext as _, Context, DismissEvent, EventEmitter, FocusHandle, Focusable,
    PathPromptOptions, Render, SharedString, Task, WeakEntity, Window,
};
use i18n::{mark, t, tr};
use std::path::PathBuf;
use ui::{ContextMenu, DropdownMenu, prelude::*};
use ui_input::manager_parts::{Fallible, ManagerEntry, manager_window};
use workspace::{ModalView, Workspace};
use zode_actions::browser::ManageBrowser;

use crate::browser_profiles;

use cookies_page::CookiesPage;
use extensions_page::ExtensionsPage;
use passwords_page::PasswordsPage;
use profiles_page::ProfilesPage;

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ManageBrowser, window, cx| {
        open(workspace, Page::Profiles, window, cx)
    });
}

/// Opens the window at `page`, or turns it to that page when it is open.
pub(crate) fn open_page(page: Page, window: &mut Window, cx: &mut App) {
    if let Some(workspace) = Workspace::for_window(window, cx) {
        workspace.update(cx, |workspace, cx| open(workspace, page, window, cx));
    }
}

fn open(workspace: &mut Workspace, page: Page, window: &mut Window, cx: &mut Context<Workspace>) {
    if let Some(manager) = workspace.active_modal::<BrowserManager>(cx) {
        manager.update(cx, |manager, cx| manager.turn_to(page, window, cx));
        return;
    }
    let handle = cx.weak_entity();
    workspace.toggle_modal(window, cx, |window, cx| BrowserManager {
        view: page.open(handle.clone(), window, cx),
        workspace: handle,
        focus_handle: cx.focus_handle(),
        page,
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    Profiles,
    Cookies,
    Passwords,
    Extensions,
}

impl Page {
    const ALL: [Self; 4] = [
        Self::Profiles,
        Self::Cookies,
        Self::Passwords,
        Self::Extensions,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Profiles => t("Profiles"),
            Self::Cookies => t("Import Cookies"),
            Self::Passwords => t("Passwords"),
            Self::Extensions => t("Extensions"),
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::Profiles => IconName::Person,
            Self::Cookies => IconName::Download,
            Self::Passwords => IconName::LockOutlined,
            Self::Extensions => IconName::Blocks,
        }
    }

    fn open(self, workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut App) -> AnyView {
        match self {
            Self::Profiles => cx.new(|cx| ProfilesPage::new(window, cx)).into(),
            Self::Cookies => cx.new(|cx| CookiesPage::new(window, cx)).into(),
            Self::Passwords => cx.new(|cx| PasswordsPage::new(window, cx)).into(),
            Self::Extensions => cx
                .new(|cx| ExtensionsPage::new(workspace, window, cx))
                .into(),
        }
    }
}

pub(crate) struct BrowserManager {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    page: Page,
    view: AnyView,
}

impl BrowserManager {
    fn turn_to(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if self.page == page {
            return;
        }
        self.page = page;
        // The field that had the focus goes with its page, and Escape is heard
        // only where the focus is.
        window.focus(&self.focus_handle, cx);
        self.view = page.open(self.workspace.clone(), window, cx);
        cx.notify();
    }
}

impl Focusable for BrowserManager {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<DismissEvent> for BrowserManager {}
impl ModalView for BrowserManager {
    fn has_own_close_button(&self) -> bool {
        true
    }
}

impl Render for BrowserManager {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entries = Page::ALL.map(|page| ManagerEntry {
            title: page.title(),
            icon: page.icon(),
            selected: self.page == page,
            count: 0,
            on_click: Box::new(
                cx.listener(move |this, _, window, cx| this.turn_to(page, window, cx)),
            ),
        });
        manager_window(
            t("Manage Browser"),
            entries,
            self.view.clone(),
            cx.listener(|_, _, _, cx| cx.emit(DismissEvent)),
            window,
            cx,
        )
        .key_context("BrowserManager")
        .track_focus(&self.focus_handle)
        .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
    }
}

/// A page about one profile, which the user picks at its top.
trait OfProfile: Fallible + 'static {
    fn profile(&self) -> &ProfileId;
    fn turn_to_profile(&mut self, profile: ProfileId, window: &mut Window, cx: &mut Context<Self>);
    /// Empties what was typed for the profile the page was about.
    fn clear_fields(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
}

/// Said when what was asked for on a page arrives after it has turned.
const TURNED: &str = mark(
    "This page is about another profile now, so nothing was brought into it. \
    Choose it again here.",
);

/// Has the page turn to the default profile once its own is removed, which
/// another window can do.
fn leave_removed_profile<T: OfProfile>(window: &mut Window, cx: &mut Context<T>) {
    let store = browser_profiles::global(cx);
    cx.observe_in(&store, window, |page, store, window, cx| {
        let store = store.read(cx);
        if !store.has(page.profile()) {
            let default = store.list().default_profile();
            let name = store.name(&default);
            page.turn_to_profile(default, window, cx);
            page.clear_fields(window, cx);
            *page.problem() = Some(
                tr!(
                    "The profile this page was about was removed. It now shows {name}.",
                    name
                )
                .into(),
            );
        }
    })
    .detach();
}

fn profile_picker<T: OfProfile>(
    page: &T,
    window: &mut Window,
    cx: &mut Context<T>,
) -> DropdownMenu {
    let store = browser_profiles::global(cx).read(cx);
    let name = store.name(page.profile());
    let (profiles, current) = (store.all(), page.profile().clone());
    let this = cx.weak_entity();
    let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
        for profile in profiles {
            let this = this.clone();
            menu = menu.toggleable_entry(
                profile.name,
                profile.id == current,
                ui::IconPosition::Start,
                None,
                move |window, cx| {
                    this.update(cx, |page, cx| {
                        page.turn_to_profile(profile.id.clone(), window, cx)
                    })
                    .ok();
                },
            );
        }
        menu
    });
    DropdownMenu::new("browser-manager-profile", name, menu)
}

/// Asks for one file, or one folder; `None` when the user picks none.
fn ask_for_path(folder: bool, prompt: &'static str, cx: &App) -> Task<Result<Option<PathBuf>>> {
    let asked = cx.prompt_for_paths(PathPromptOptions {
        files: !folder,
        directories: folder,
        multiple: false,
        show_hidden: false,
        prompt: Some(SharedString::from(prompt)),
    });
    cx.background_spawn(async move {
        let paths = asked
            .await
            .context(mark("The system's file dialog closed"))??;
        Ok(paths.and_then(|mut paths| paths.pop()))
    })
}
