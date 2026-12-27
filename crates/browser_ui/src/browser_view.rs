use crate::address_suggestions::AddressSuggestions;
use crate::browser_passwords::{self, SaveOffer};
use crate::browser_profiles::{self, BrowserProfiles};
use crate::browser_settings::BrowserSettings;
use crate::browser_url::{is_page_url, resolve_address_input};
use crate::browser_viewport::{ViewportPreset, viewport_bounds};
use crate::design_mode::DesignNotes;
use crate::devtools::devtools_panels::{DevtoolsPanels, PanelKind};
use crate::devtools::devtools_store::DevtoolsStore;
use crate::media_file::{self, MediaFile};
use crate::page_view::PageCookie;
use crate::page_view::{
    BrowserMissing, DevToolsLevel, PageEvent, PageEvents, PageOptions, PageView, ScreenshotArea,
    page_view_factory,
};
use crate::painted_page::Painting;
use anyhow::Context as _;
use browser_data::{Extension, profiles::ProfileId};
use editor::{Editor, EditorEvent};
use futures::StreamExt as _;
use gpui::{
    App, AppContext as _, Bounds, Context, Entity, EventEmitter, FocusHandle, Focusable,
    NativeViewId, NativeViewListener, NativeViewState, Pixels, SharedString, Task, Window,
};
use i18n::{mark, t, tr, tr_message, translate};
use settings::Settings as _;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};
use workspace::Workspace;

pub(crate) const BLANK_URL: &str = "about:blank";
const ZOOM_STEP: f64 = 0.1;
const MIN_ZOOM: f64 = 0.3;
const MAX_ZOOM: f64 = 3.0;

pub enum BrowserViewEvent {
    TabChanged,
    /// The page closed itself, as one opened to sign in does when it is done.
    Closed,
    /// The tab has gone from the file it was opened to show.
    LeftFile,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DownloadStatus {
    pub(crate) path: Option<PathBuf>,
    /// `None` while the download runs.
    pub(crate) succeeded: Option<bool>,
}

/// The page calls a newly made page still needs. Each runs WebView2's message
/// loop, so they are made once the update that decided on them is over.
struct PageCalls {
    load_url: Option<String>,
    focus: bool,
}

#[derive(Default)]
struct PageCreationTurns(HashMap<Option<ProfileId>, Rc<futures::lock::Mutex<()>>>);

impl gpui::Global for PageCreationTurns {}

/// Lets one page be made at a time across every tab. WebView2's start-up runs a
/// message loop, which runs other tabs' tasks, and a second start-up begun from
/// inside it would nest in the first. On Linux each profile has a browser of
/// its own, and one that is slow to start holds up only its own tabs.
pub(crate) fn page_creation_turn(
    profile: &ProfileId,
    cx: &mut App,
) -> Rc<futures::lock::Mutex<()>> {
    let of = cfg!(target_os = "linux").then(|| profile.clone());
    let turns = &mut cx.default_global::<PageCreationTurns>().0;
    turns.entry(of).or_default().clone()
}

/// Runs `call` on `page` from a task of its own, once the current update is
/// over. Loading, focusing, hiding, inspecting and closing a WebView2 page run
/// its message loop or move focus to GPUI's window, which calls back into
/// GPUI, and an app held by an update cannot answer.
fn call_page_outside_update(
    page: &Rc<dyn PageView>,
    cx: &App,
    call: impl FnOnce(&dyn PageView) + 'static,
) {
    let page = page.clone();
    cx.foreground_executor()
        .spawn(async move { call(page.as_ref()) })
        .detach();
}

/// Closes `page` the same way: its webview closes with the last handle to it.
fn close_page_outside_update(page: Rc<dyn PageView>, cx: &App) {
    cx.foreground_executor()
        .spawn(async move { drop(page) })
        .detach();
}

/// More are not listed: the storage panel lists at most this many entries.
const MAX_COOKIES: usize = 500;

/// A browser tab. Its webview exists only while the tab has been shown and not
/// since released: a restored or long-hidden tab is just a URL until it is seen.
pub struct BrowserView {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) page_focus: FocusHandle,
    pub(crate) address_bar: Entity<Editor>,
    pub(crate) suggestions: AddressSuggestions,
    pub(crate) url: String,
    pub(crate) title: Option<String>,
    pub(crate) loading: bool,
    pub(crate) zoom: f64,
    pub(crate) error: Option<SharedString>,
    pub(crate) viewport: ViewportPreset,
    pub(crate) rotated: bool,
    /// Whose cookies and storage the page has.
    pub(crate) profile: ProfileId,
    pub(crate) find_bar: Option<Entity<Editor>>,
    /// The last one, which is shown.
    pub(crate) download: Option<DownloadStatus>,
    /// By file and not by number: a download that pauses is told as finished
    /// more than once, and one of a page since dropped may still report.
    downloads_running: HashSet<PathBuf>,
    /// What the page's capture script has reported, for the devtools panels.
    pub(crate) devtools: Entity<DevtoolsStore>,
    /// Whether the page made last was given that script.
    pub(crate) page_is_recorded: bool,
    pub(crate) devtools_panels: DevtoolsPanels,
    /// The page area's own bounds as last laid out, which panels are placed
    /// in and dragged against. Not the page's: a preview size makes it smaller.
    pub(crate) page_area: Rc<std::cell::Cell<Option<gpui::Bounds<Pixels>>>>,
    /// The open panels' contents, made when a panel opens and dropped when it
    /// closes, so a closed panel costs nothing.
    pub(crate) devtools_panel_views: HashMap<PanelKind, gpui::AnyView>,
    pub(crate) design_notes: Entity<DesignNotes>,
    /// What the page's picker signs its messages with, while elements are
    /// being picked.
    pub(crate) picking: Option<String>,
    /// What a page signed in with, until the user says whether to save it.
    pub(crate) save_offer: Option<SaveOffer>,
    /// Something that did not work, shown until it is dismissed.
    pub(crate) notice: Option<SharedString>,
    /// The file this tab was opened for. Kept when the tab goes elsewhere: the
    /// copy of a remote file lasts as long as the tab, which may go back to it.
    pub(crate) media_file: Option<Entity<MediaFile>>,
    /// For a page the tab draws itself.
    pub(crate) painting: Painting,
    page: Option<Rc<dyn PageView>>,
    native_view_id: NativeViewId,
    native_state: Option<NativeViewState>,
    /// Where the page's webview is known to be on screen. The window lets the
    /// page show through only there: the webview follows its tab's layout a
    /// frame late, and where it has not arrived the window would show what
    /// lies behind it.
    page_on_screen: Option<Bounds<Pixels>>,
    /// Whether the page was last told to take input, so it is told only of a
    /// change; `None` for a page not told yet.
    page_takes_input: Option<bool>,
    events: PageEvents,
    _event_loop: Task<()>,
    create_page_task: Option<Task<()>>,
    release_page_task: Option<Task<()>>,
    devtools_watch: Option<Task<()>>,
    /// Whether `devtools_watch` was started by the page's context menu, which
    /// a page can open as often as it likes.
    watching_for_menu: bool,
    /// Set for the browser in a window of its own, which floats above the
    /// editor's windows and so hides developer tools opened at the usual level.
    pub(crate) in_floating_window: bool,
    /// Set for a tab an agent opened, whose pages are kept in no history.
    pub(crate) opened_by_agent: bool,
}

impl EventEmitter<BrowserViewEvent> for BrowserView {}

impl Focusable for BrowserView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.url == BLANK_URL {
            self.address_bar.focus_handle(cx)
        } else {
            self.page_focus.clone()
        }
    }
}

impl BrowserView {
    pub fn new(url: String, zoom: f64, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let address_bar = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_translated_placeholder_text(mark("Search or enter an address"), window, cx);
            if url != BLANK_URL {
                editor.set_text(url.as_str(), window, cx);
            }
            editor
        });
        cx.subscribe_in(&address_bar, window, |this, _, event, window, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.address_edited(window, cx);
            }
        })
        .detach();
        cx.on_blur(&address_bar.focus_handle(cx), window, |this, _, cx| {
            this.dismiss_suggestions(cx);
        })
        .detach();
        let page_focus = cx.focus_handle();
        cx.on_focus(&page_focus, window, |this, _window, cx| {
            if let Some(page) = &this.page {
                call_page_outside_update(page, cx, |page| page.focus());
            }
        })
        .detach();
        cx.on_blur(&page_focus, window, |this, _window, cx| {
            if let Some(page) = &this.page {
                call_page_outside_update(page, cx, |page| page.focus_parent());
            }
        })
        .detach();
        if BrowserProfiles::is_ready(cx) {
            cx.observe_in(
                &browser_profiles::global(cx),
                window,
                |this, profiles, window, cx| {
                    // A tab whose profile was removed goes on in the default one.
                    if !profiles.read(cx).has(&this.profile) {
                        this.set_profile(ProfileId::default(), window, cx);
                    }
                    cx.notify();
                },
            )
            .detach();
        }
        // A closed tab is released inside an update.
        cx.on_release(|this, cx| {
            this.painting.clear(cx);
            if let Some(page) = this.page.take() {
                close_page_outside_update(page, cx);
            }
        })
        .detach();

        let (events, mut receiver) = PageEvents::channel();
        events.set_tab_address(&url);
        let event_loop = cx.spawn_in(window, {
            let events = events.clone();
            async move |this, cx| {
                while let Some(event) = receiver.next().await {
                    events.received(&event);
                    let updated = this.update_in(cx, |this, window, cx| {
                        this.handle_page_event(event, window, cx)
                    });
                    if updated.is_err() {
                        break;
                    }
                }
            }
        });

        Self {
            focus_handle: cx.focus_handle(),
            page_focus,
            address_bar,
            suggestions: AddressSuggestions::default(),
            url,
            title: None,
            loading: false,
            zoom,
            error: None,
            viewport: ViewportPreset::Responsive,
            rotated: false,
            profile: ProfileId::default(),
            find_bar: None,
            download: None,
            downloads_running: HashSet::default(),
            devtools: cx.new(|_| DevtoolsStore::default()),
            page_is_recorded: false,
            devtools_panels: DevtoolsPanels::default(),
            page_area: Rc::default(),
            devtools_panel_views: HashMap::default(),
            design_notes: {
                let tab = cx.weak_entity();
                cx.new(|cx| DesignNotes::new(tab, cx))
            },
            picking: None,
            save_offer: None,
            notice: None,
            media_file: None,
            painting: Painting::default(),
            page: None,
            native_view_id: NativeViewId::new(),
            native_state: None,
            page_on_screen: None,
            page_takes_input: None,
            events,
            _event_loop: event_loop,
            create_page_task: None,
            release_page_task: None,
            devtools_watch: None,
            watching_for_menu: false,
            in_floating_window: false,
            opened_by_agent: false,
        }
    }

    /// For a tab that is just being made: its first page has `profile`.
    pub(crate) fn in_profile(mut self, profile: ProfileId) -> Self {
        self.profile = profile;
        self
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// The file the tab is for, while it is at that file's address.
    pub(crate) fn shown_file(&self, cx: &App) -> Option<&Entity<MediaFile>> {
        self.media_file
            .as_ref()
            .filter(|file| file.read(cx).is_at(&self.url))
    }

    pub fn shows_file(&self, cx: &App) -> bool {
        self.shown_file(cx).is_some()
    }

    fn set_url(&mut self, url: String, cx: &mut Context<Self>) {
        let showed_file = self.shows_file(cx);
        self.url = url;
        self.events.set_tab_address(&self.url);
        if showed_file && !self.shows_file(cx) {
            cx.emit(BrowserViewEvent::LeftFile);
        }
    }

    /// What a restart is to load.
    pub(crate) fn url_to_save(&self, cx: &App) -> String {
        match self.shown_file(cx) {
            Some(file) if file.read(cx).is_temporary_copy() => {
                crate::browser_item::REMOTE_COPY_URL.to_string()
            }
            _ => self.url.clone(),
        }
    }

    pub fn has_live_page(&self) -> bool {
        self.page.is_some()
    }

    pub(crate) fn native_view_id(&self) -> NativeViewId {
        self.native_view_id
    }

    pub(crate) fn native_view_listener(&self, cx: &Context<Self>) -> NativeViewListener {
        let this = cx.weak_entity();
        Rc::new(move |state, window, cx| {
            this.update(cx, |this, cx| this.native_state_changed(state, window, cx))
                .ok();
        })
    }

    /// Where the window lets the page show through, while it is shown.
    pub(crate) fn page_hole(&self) -> Option<Bounds<Pixels>> {
        self.page_on_screen.filter(|_| self.shows_page())
    }

    /// The page stays on screen while something covers it, beneath what
    /// covers it; it only stops taking the mouse.
    pub fn shows_page(&self) -> bool {
        self.native_view_wanted()
            && self.page.is_some()
            && self.native_state.is_some_and(|state| state.visible)
    }

    /// A blank tab has nothing for the web view to show, and a web view in front
    /// of the new-tab page would hide it behind a white rectangle.
    fn native_view_wanted(&self) -> bool {
        self.url != BLANK_URL
    }

    /// Shows or hides the page, and lets it take the mouse or not, from a task
    /// of its own as for every page call. What to send is read as each call is
    /// made, not when the task is queued: a WebView2 call runs the app's queued
    /// tasks, so a later sync can run in full inside an earlier one.
    fn sync_page(&mut self, cx: &mut Context<Self>) {
        if self.page.is_none() || self.native_state.is_none() {
            return;
        }
        if !self.shows_page() {
            self.page_on_screen = None;
        }
        cx.spawn(async move |this, cx| {
            let Some((page, visible)) = this
                .read_with(cx, |this, _| Some((this.page.clone()?, this.shows_page())))
                .ok()
                .flatten()
            else {
                return;
            };
            page.set_visible(visible);
            let takes_input = this
                .update(cx, |this, _| this.input_to_send(&page))
                .ok()
                .flatten();
            if let Some(takes_input) = takes_input {
                page.set_input_enabled(takes_input);
            }
            if visible {
                this.update(cx, |this, cx| this.page_shown(&page, cx)).ok();
            }
        })
        .detach();
    }

    fn is_current_page(&self, page: &Rc<dyn PageView>) -> bool {
        self.page
            .as_ref()
            .is_some_and(|current| Rc::ptr_eq(current, page))
    }

    /// Whether `page` should take input, when that is not what it was last told.
    fn input_to_send(&mut self, page: &Rc<dyn PageView>) -> Option<bool> {
        if !self.is_current_page(page) {
            return None;
        }
        let takes_input = self.native_state?.takes_input();
        (self.page_takes_input.replace(takes_input) != Some(takes_input)).then_some(takes_input)
    }

    fn page_shown(&mut self, page: &Rc<dyn PageView>, cx: &mut Context<Self>) {
        let Some(state) = self.native_state else {
            return;
        };
        if !self.shows_page() || !self.is_current_page(page) {
            return;
        }
        let on_screen = Some(self.page_bounds(state));
        if self.page_on_screen != on_screen {
            self.page_on_screen = on_screen;
            cx.notify();
        }
    }

    /// Moves the page to where its tab lays it out; once it is there, the
    /// window lets it show through there too.
    fn move_page(&mut self, state: NativeViewState, cx: &mut Context<Self>) {
        let Some(page) = &self.page else {
            return;
        };
        let bounds = self.page_bounds(state);
        page.set_bounds(bounds);
        if self
            .page_on_screen
            .is_some_and(|on_screen| on_screen != bounds)
        {
            self.page_on_screen = Some(bounds);
            cx.notify();
        }
    }

    fn native_state_changed(
        &mut self,
        state: NativeViewState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_showing = self.shows_page();
        self.native_state = Some(state);
        if state.visible {
            self.release_page_task = None;
            if self.page.is_none() && self.error.is_none() {
                self.create_page(window, cx);
            }
        } else if self.page.is_some() && self.release_page_task.is_none() {
            self.schedule_page_release(cx);
        }
        self.move_page(state, cx);
        self.sync_page(cx);
        if was_showing != self.shows_page() {
            cx.notify();
        }
    }

    /// Makes the page from a task of its own, outside any update: WebView2
    /// runs a message loop while it starts, which runs GPUI's tasks and window
    /// callbacks, and those cannot reach an app that is being updated.
    fn create_page(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.create_page_task.is_some() {
            return;
        }
        let Some(factory) = page_view_factory(cx) else {
            self.error = Some(t("The in-IDE browser is not available on this system.").into());
            cx.notify();
            return;
        };
        let profile = self.profile.clone();
        let turn = page_creation_turn(&profile, cx);
        self.create_page_task = Some(cx.spawn_in(window, async move |this, cx| {
            // Taken before the request is read, so the request is what the tab
            // wants once its page can actually be made.
            let creating = turn.lock().await;
            // Another Zode may have removed the profile. The list then says
            // so, and the tab is given the default one before this goes on.
            let there = cx.update(|_, cx| {
                browser_profiles::global(cx)
                    .update(cx, |profiles, cx| profiles.still_there(&profile, cx))
            });
            let Ok(there) = there else {
                return;
            };
            // Nothing is looked for in the folders of a profile that is gone.
            let extensions = if there.await {
                let extensions = cx.update(|_, cx| {
                    browser_profiles::global(cx)
                        .update(cx, |profiles, cx| profiles.read_extensions(&profile, cx))
                });
                let Ok(extensions) = extensions else {
                    return;
                };
                Some(extensions.await)
            } else {
                None
            };
            // The tab may have been given another profile while it waited. The
            // turn and the extensions are the old one's: a page made with them
            // would start a second browser beside the new profile's own, and
            // have that browser drop the extensions the old one lacks.
            let moved = this.update_in(cx, |this, window, cx| {
                if this.profile == profile {
                    return false;
                }
                this.create_page_task = None;
                this.create_page(window, cx);
                true
            });
            if !matches!(moved, Ok(false)) {
                return;
            }
            let Some(extensions) = extensions else {
                this.update(cx, |this, cx| {
                    this.create_page_task = None;
                    this.error = Some(translate(browser_profiles::REMOVED).into());
                    cx.notify();
                })
                .ok();
                return;
            };
            let request = this
                .update(cx, |this, cx| this.page_request(extensions, cx))
                .ok()
                .flatten();
            let Some(request) = request else {
                this.update(cx, |this, _| this.create_page_task = None).ok();
                return;
            };
            let window = cx.window_handle();
            let page = factory.create(request.clone(), window, cx).await;
            drop(creating);
            let page = match page {
                Ok(page) => page,
                Err(error) => {
                    this.update(cx, |this, cx| this.page_failed(error, cx)).ok();
                    return;
                }
            };
            let calls = this
                .update_in(cx, |this, window, cx| {
                    this.page_created(&page, request, window, cx)
                })
                .ok()
                .flatten();
            if let Some(calls) = calls {
                if let Some(url) = calls.load_url {
                    page.load_url(&url);
                }
                if calls.focus {
                    page.focus();
                }
            }
            // A page the tab did not keep, because it closed meanwhile or now
            // wants another, closes here, outside any update.
        }));
    }

    /// What a page made now needs, or `None` when the tab no longer wants one.
    fn page_request(
        &mut self,
        extensions: Option<Vec<Extension>>,
        cx: &App,
    ) -> Option<PageOptions> {
        if self.page.is_some() || self.error.is_some() {
            return None;
        }
        let state = self.native_state.filter(|state| state.visible)?;
        if let Some(file) = &self.media_file {
            self.events.set_tab_file(file.read(cx).url());
        }
        self.events.new_page_asked_for(&self.url);
        self.page_is_recorded = BrowserSettings::get_global(cx).devtools_capture;
        Some(PageOptions {
            url: self.url.clone(),
            bounds: self.page_bounds(state),
            user_agent: self.viewport.user_agent(),
            profile: self.profile.clone(),
            extensions,
            events: self.events.clone(),
            devtools_capture: self.page_is_recorded,
            sign_in_capture: BrowserSettings::get_global(cx).password_manager,
        })
    }

    fn page_failed(&mut self, error: anyhow::Error, cx: &mut Context<Self>) {
        self.create_page_task = None;
        log::error!("failed to create the in-IDE browser page: {error:#}");
        // On Linux a browser that is there can fail to start this once.
        if !cfg!(target_os = "linux") || error.is::<BrowserMissing>() {
            crate::mark_available(false, cx);
        }
        let reason = if error.is::<BrowserMissing>() {
            translate(BrowserMissing::REASON).to_string()
        } else {
            error.to_string()
        };
        self.error = Some(tr!("Could not start the browser: {error}", error = reason).into());
        cx.notify();
    }

    /// The tab may have moved on while the page was being made: it may now
    /// show another address, need another user agent, or be hidden. Returns
    /// the calls the kept page still needs, or `None` when it is not kept.
    fn page_created(
        &mut self,
        page: &Rc<dyn PageView>,
        request: PageOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<PageCalls> {
        self.create_page_task = None;
        crate::mark_available(true, cx);
        if request.user_agent != self.viewport.user_agent() || request.profile != self.profile {
            self.create_page(window, cx);
            return None;
        }
        let calls = PageCalls {
            load_url: (request.url != self.url).then(|| self.url.clone()),
            focus: self.page_focus.is_focused(window),
        };
        if let Some(url) = &calls.load_url {
            self.events.page_asked_for(url);
        }
        if (self.zoom - 1.0).abs() > f64::EPSILON {
            page.set_zoom(self.zoom);
        }
        self.page = Some(page.clone());
        browser_profiles::global(cx).update(cx, |profiles, _| {
            profiles.page_opened(self.profile.clone(), page)
        });
        match self.native_state {
            Some(state) if state.visible => {
                if let Some(page) = &self.page {
                    page.set_bounds(self.page_bounds(state));
                }
            }
            _ => {
                if self.release_page_task.is_none() {
                    self.schedule_page_release(cx);
                }
            }
        }
        self.sync_page(cx);
        cx.notify();
        Some(calls)
    }

    /// Releasing a hidden page frees its web process; the URL stays, and the
    /// page loads again when the tab is next shown.
    fn schedule_page_release(&mut self, cx: &mut Context<Self>) {
        let minutes = BrowserSettings::get_global(cx).unload_hidden_tabs_after_minutes;
        if minutes == 0 {
            return;
        }
        let delay = Duration::from_secs(minutes.min(MAX_UNLOAD_MINUTES).saturating_mul(60));
        self.release_page_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |this, cx| this.release_page(cx)).ok();
        }));
    }

    pub(crate) fn release_page(&mut self, cx: &mut Context<Self>) {
        self.release_page_task = None;
        if self.page.is_none() {
            return;
        }
        // A song or a film may be playing in a tab out of sight, and dropping
        // the page would cancel its downloads. Both are looked at again later,
        // as the page may have moved on by then.
        if media_file::is_audio_or_video(&self.url) || !self.downloads_running.is_empty() {
            self.schedule_page_release(cx);
            return;
        }
        self.drop_page(cx);
        cx.notify();
    }

    /// Drops the page, and with it a download it was still running, which
    /// would otherwise stay "in progress" forever.
    fn drop_page(&mut self, cx: &mut App) -> bool {
        let Some(page) = self.page.take() else {
            return false;
        };
        self.painting.clear(cx);
        self.page_on_screen = None;
        self.page_takes_input = None;
        close_page_outside_update(page, cx);
        // It was about the page that is gone.
        self.notice = None;
        self.loading = false;
        self.downloads_running.clear();
        self.download = self
            .download
            .take()
            .filter(|download| download.succeeded.is_some());
        true
    }

    /// The page went away by itself: it crashed, or its browser ended.
    pub(crate) fn page_gone(&mut self, cx: &mut Context<Self>) {
        if self.drop_page(cx) {
            self.error = Some(t("The page stopped working. Reload to open it again.").into());
        }
    }

    pub(crate) fn page_closed(&mut self, cx: &mut Context<Self>) {
        if !self.drop_page(cx) {
            return;
        }
        if self.design_notes.read(cx).count() > 0 {
            self.error = Some(t("The page closed itself. Reload to open it again.").into());
        } else {
            cx.emit(BrowserViewEvent::Closed);
        }
    }

    pub(crate) fn page(&self) -> Option<Rc<dyn PageView>> {
        self.page.clone()
    }

    /// Where the page is in the window now, as far as it is shown.
    pub(crate) fn page_bounds_now(&self) -> Option<Bounds<Pixels>> {
        let state = self.native_state.filter(|state| state.visible)?;
        Some(self.page_bounds(state))
    }

    pub(crate) fn handle_page_event(
        &mut self,
        event: PageEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PageEvent::TitleChanged(title) => {
                let title = (!title.trim().is_empty()).then_some(title);
                if title != self.title {
                    self.title = title;
                    cx.emit(BrowserViewEvent::TabChanged);
                }
            }
            PageEvent::UrlChanged(url) => self.page_url_changed(url, window, cx),
            PageEvent::UrlMayHaveChanged => {
                let url = self.page.as_ref().and_then(|page| page.current_url());
                if let Some(url) = url {
                    self.page_url_changed(url, window, cx);
                }
            }
            PageEvent::LoadStarted => {
                self.page_load_started();
                // WebKit ends the load of audio and video in a failure nothing
                // reports, so it would seem to load for ever.
                self.loading = !media_file::is_audio_or_video(&self.url);
                self.close_page_popups(window, cx);
                self.devtools.update(cx, |store, cx| {
                    store.navigated();
                    cx.notify();
                });
            }
            PageEvent::LoadFinished => {
                self.loading = false;
                self.address_reached(cx);
                self.start_picker(cx);
                if browser_passwords::is_on(cx) {
                    browser_passwords::of(&self.profile, cx)
                        .update(cx, |passwords, cx| passwords.open_for_page(cx));
                }
            }
            PageEvent::NewWindowRequested(url) => self.open_requested_window(url, window, cx),
            PageEvent::PageClicked => window.focus(&self.page_focus, cx),
            // The menu stays open while the person chooses, so the tools may
            // open well after it does.
            PageEvent::ContextMenuOpened => {
                if !self.watching_for_menu {
                    self.watch_devtools(DEVTOOLS_MENU_CHECKS, true, cx);
                }
            }
            PageEvent::FileNotShown(file) => self.file_not_shown(&file, window, cx),
            PageEvent::FileNotOpened(name) => {
                let message = tr!(
                    "{name} was not opened: a tab showing a file goes to no other file",
                    name
                );
                self.notice = Some(message.into());
            }
            PageEvent::DownloadStarted(path) => {
                self.downloads_running.insert(path.clone());
                self.download = Some(DownloadStatus {
                    path: Some(path),
                    succeeded: None,
                });
            }
            PageEvent::DownloadFinished {
                started_as,
                path,
                succeeded,
            } => {
                // Counted under the name it began with: the file may have been
                // kept under another.
                match started_as.as_ref().or(path.as_ref()) {
                    Some(began_as) => {
                        self.downloads_running.remove(began_as);
                    }
                    // Which one is not said. With several running the page is
                    // kept, which costs memory and no file.
                    None if self.downloads_running.len() == 1 => self.downloads_running.clear(),
                    None => {}
                }
                // macOS never reports the path on completion; keep the one chosen at the start.
                let path = path.or_else(|| {
                    self.download
                        .as_ref()
                        .and_then(|download| download.path.clone())
                });
                self.download = Some(DownloadStatus {
                    path,
                    succeeded: Some(succeeded),
                });
            }
            PageEvent::SignedIn(sign_in) => self.signed_in(sign_in, cx),
            PageEvent::Design(message) => self.receive_design_message(&message, window, cx),
            PageEvent::Painted(event) => self.painted_event(event, window, cx),
            PageEvent::Devtools(batch) => {
                let badges =
                    |store: &DevtoolsStore| (store.error_count(), store.failed_request_count());
                let changed = self.devtools.update(cx, |store, cx| {
                    let before = badges(store);
                    store.apply(batch);
                    cx.notify();
                    badges(store) != before
                });
                // The tab itself only shows the counts on its buttons; a page
                // that logs all the time should not redraw it four times a
                // second for nothing.
                if !changed {
                    return;
                }
            }
        }
        cx.notify();
    }

    /// The web view was about to save `file` as it does with one it cannot
    /// show, and was refused.
    fn file_not_shown(&mut self, file: &Path, window: &mut Window, cx: &mut Context<Self>) {
        // The tab may have sent the page elsewhere since.
        let asked = self.events.asked_address();
        if media_file::local_media(&asked).is_none_or(|(asked, _)| asked != file) {
            return;
        }
        // Dropping the page would cancel the downloads it still runs.
        if !self.downloads_running.is_empty() {
            self.notice = Some(translate(media_file::CANNOT_SHOW_FILE).into());
            return;
        }
        self.drop_page(cx);
        self.error = Some(translate(media_file::CANNOT_SHOW_FILE).into());
        // The page may have reported being somewhere else as it gave up.
        if asked != self.url {
            self.set_url(asked, cx);
            if !self.address_bar.focus_handle(cx).is_focused(window) {
                self.show_url_in_address_bar(window, cx);
            }
            cx.emit(BrowserViewEvent::TabChanged);
        }
    }

    /// Whether `url` is a page of an extension this tab's profile has.
    fn is_extension_page(&self, url: &str, cx: &App) -> bool {
        let Some(id) = crate::browser_url::extension_of(url) else {
            return false;
        };
        browser_profiles::global(cx)
            .read(cx)
            .extensions(&self.profile)
            .iter()
            .any(|extension| extension.id == id)
    }

    /// The address a page reports being at. Only the web, a blank page and the
    /// profile's extensions are shown; anything else a page reports is ignored.
    fn page_url_changed(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        // What a page dropped for an error still had queued says nothing of
        // where the tab is.
        if self.error.is_some() && self.page.is_none() {
            return;
        }
        // The one local file a page may say it is at, as going back to it does.
        let own_file = self
            .media_file
            .as_ref()
            .is_some_and(|file| file.read(cx).is_at(&url));
        if !(is_page_url(&url) || own_file || self.is_extension_page(&url, cx)) || url == self.url {
            return;
        }
        self.set_url(url, cx);
        self.sync_page(cx);
        if !self.address_bar.focus_handle(cx).is_focused(window) {
            self.show_url_in_address_bar(window, cx);
        }
        // A page that changes its address without loading; one that loads is
        // counted when it has.
        if !self.loading {
            self.address_reached(cx);
        }
        cx.emit(BrowserViewEvent::TabChanged);
    }

    /// A page asked for a window of its own. In an editor window the link
    /// becomes a tab; a window with no workspace, such as the floating browser,
    /// follows it in place. Only web addresses are followed either way.
    pub(crate) fn open_requested_window(
        &mut self,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !is_page_url(&url) {
            log::warn!("ignored a page's request to open a non-web address: {url}");
            return;
        }
        if Workspace::for_window(window, cx).is_none() {
            self.navigate(url, window, cx);
            return;
        }
        // Deferred: opening the tab changes the active item, which tells this
        // view, and it is being updated now.
        let profile = self.profile.clone();
        let opened_by_agent = self.opened_by_agent;
        window.defer(cx, move |window, cx| {
            if let Some(workspace) = Workspace::for_window(window, cx) {
                workspace.update(cx, |workspace, cx| {
                    let tab = crate::open_tab_in(profile, workspace, url, window, cx);
                    tab.update(cx, |tab, _| tab.opened_by_agent = opened_by_agent);
                });
            }
        });
    }

    fn show_url_in_address_bar(&self, window: &mut Window, cx: &mut Context<Self>) {
        let text = if self.url == BLANK_URL {
            String::new()
        } else {
            self.url.clone()
        };
        self.address_bar
            .update(cx, |editor, cx| editor.set_text(text, window, cx));
    }

    pub fn navigate(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        self.load(url, window, cx);
        window.focus(&self.page_focus, cx);
    }

    /// Loads the page again, or anew when it failed or stopped working.
    pub(crate) fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page.is_none() && self.error.is_some() {
            self.load(self.url.clone(), window, cx);
        } else {
            self.with_page(|page| page.reload());
        }
    }

    /// Loads `url` without taking focus, for an agent driving the page while
    /// someone keeps typing elsewhere.
    pub(crate) fn load(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = self.page.clone().filter(|page| !page.can_navigate()) {
            // The page says why. The tab stays at the address it shows.
            call_page_outside_update(&page, cx, move |page| page.load_url(&url));
            self.show_url_in_address_bar(window, cx);
            return;
        }
        self.set_url(url, cx);
        self.error = None;
        self.sync_page(cx);
        self.show_url_in_address_bar(window, cx);
        if let Some(page) = &self.page {
            let url = self.url.clone();
            self.events.page_asked_for(&url);
            call_page_outside_update(page, cx, move |page| page.load_url(&url));
        } else if self.native_state.is_some_and(|state| state.visible) {
            self.create_page(window, cx);
        }
        cx.emit(BrowserViewEvent::TabChanged);
        cx.notify();
    }

    pub(crate) fn confirm_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.address_bar.read(cx).text(cx);
        let search_url = BrowserSettings::get_global(cx).search_url.clone();
        if let Some(url) = resolve_address_input(&input, &search_url) {
            self.navigate(url, window, cx);
        }
    }

    /// Where the developer tools' window belongs. The switch is one for every
    /// tab, since their windows are raised together; the floating browser's
    /// tools always go above it, or they would open out of sight.
    pub(crate) fn devtools_level(&self, cx: &App) -> DevToolsLevel {
        if self.in_floating_window {
            DevToolsLevel::AboveFloatingWindow
        } else if self.devtools_on_top(cx) {
            DevToolsLevel::OnTop
        } else {
            DevToolsLevel::Normal
        }
    }

    /// Whether the developer tools' window is kept above the editor.
    pub(crate) fn devtools_on_top(&self, cx: &App) -> bool {
        cx.try_global::<DevToolsOnTop>()
            .is_some_and(|on_top| on_top.0)
    }

    pub(crate) fn toggle_devtools_on_top(&mut self, cx: &mut Context<Self>) {
        let on_top = !self.devtools_on_top(cx);
        cx.set_global(DevToolsOnTop(on_top));
        let level = self.devtools_level(cx);
        self.with_page(|page| page.set_devtools_level(level));
        cx.notify();
    }

    pub(crate) fn toggle_devtools(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.page.clone() else {
            return;
        };
        // Opening or closing the tools runs WebView2's message loop, so it is
        // done once this update is over.
        cx.spawn(async move |this, cx| {
            if page.toggle_devtools() {
                this.update(cx, |this, cx| {
                    this.watch_devtools(DEVTOOLS_OPEN_CHECKS, false, cx)
                })
                .ok();
            }
        })
        .detach();
    }

    /// The tools' window is made a moment after it is asked for, docked or
    /// not as WebKit last left it, and no webview says when it exists. So it
    /// is looked for a few times: undocked once found, and raised whenever its
    /// level is not the normal one.
    fn watch_devtools(&mut self, checks: usize, from_menu: bool, cx: &mut Context<Self>) {
        self.watching_for_menu = from_menu;
        self.devtools_watch = Some(cx.spawn(async move |this, cx| {
            let mut checks_since_open = 0;
            for _ in 0..checks {
                cx.background_executor()
                    .timer(DEVTOOLS_CHECK_INTERVAL)
                    .await;
                let checked = this.update(cx, |this, cx| {
                    let level = this.devtools_level(cx);
                    let page = this.page.as_ref()?;
                    let open = page.undock_devtools();
                    if level != DevToolsLevel::Normal {
                        page.set_devtools_level(level);
                    }
                    Some((open, level != DevToolsLevel::Normal))
                });
                let Ok(Some((open, raised))) = checked else {
                    break;
                };
                match open {
                    // A window may still be on its way after the tools report
                    // open, so it is raised a few more times.
                    Some(true) => {
                        checks_since_open += 1;
                        if checks_since_open > DEVTOOLS_CHECKS_AFTER_OPEN {
                            break;
                        }
                    }
                    Some(false) => {}
                    None if !raised => break,
                    None => {}
                }
            }
            if from_menu {
                this.update(cx, |this, _| this.watching_for_menu = false)
                    .ok();
            }
        }));
    }

    /// Evaluates `expression` in the page and answers with the string it
    /// gives, or `None` for anything else, a throw included. An answer of
    /// more than `max_answer_bytes`, as JSON, is refused unread.
    ///
    /// The page owns every builtin the expression calls, so it decides what
    /// comes back; WebKit turns the result into JSON with an `unwrap` that
    /// aborts the app on a `NaN`. Only a string or `null` ever leaves the page.
    pub(crate) fn run_page_script(
        &self,
        expression: &str,
        max_answer_bytes: usize,
        cx: &App,
    ) -> Task<anyhow::Result<Option<String>>> {
        let Some(page) = self.page.clone() else {
            return Task::ready(Err(anyhow::anyhow!(mark("The page is not open"))));
        };
        let script = format!(
            "(() => {{ let result; try {{ result = ({expression}); }} catch (_) {{ return null; }} \
             return typeof result === 'string' ? result : null; }})()"
        );
        cx.foreground_executor().spawn(async move {
            // Asked outside any update: WebView2 runs a message loop for it.
            let answer = page
                .evaluate_script(&script)
                .await
                .map_err(|_| anyhow::anyhow!(mark("The page did not answer")))?;
            // WebKit answers an empty string where it has no value at all.
            if answer.is_empty() {
                return Ok(None);
            }
            anyhow::ensure!(
                answer.len() <= max_answer_bytes,
                tr_message!(
                    "The page's answer of {count} bytes is over the {max_answer_bytes}-byte limit",
                    count = answer.len(),
                    max_answer_bytes
                )
            );
            serde_json::from_str::<Option<String>>(&answer)
                .context(mark("The page's answer is not JSON"))
        })
    }

    /// A PNG picture of the page, which has to be on screen: a hidden page is
    /// not drawn, so its picture never comes.
    pub(crate) fn screenshot(
        &self,
        area: ScreenshotArea,
        cx: &App,
    ) -> Task<anyhow::Result<Vec<u8>>> {
        let Some(page) = self.page.clone().filter(|_| self.shows_page()) else {
            return Task::ready(Err(anyhow::anyhow!(mark("The page is not on screen"))));
        };
        cx.foreground_executor().spawn(async move {
            page.screenshot(area.bounded())
                .await
                .context(mark("The page closed before its picture was taken"))?
        })
    }

    /// The cookies the page would send to its own address.
    pub(crate) fn page_cookies(&self, cx: &App) -> Task<anyhow::Result<Vec<PageCookie>>> {
        let (Some(page), url) = (self.page.clone(), self.url.clone()) else {
            return Task::ready(Ok(Vec::new()));
        };
        cx.foreground_executor().spawn(async move {
            let mut cookies = page.cookies(&url).await?;
            cookies.truncate(MAX_COOKIES);
            Ok(cookies)
        })
    }

    /// The `Cookie` header the page would send to `url`, so the app can load
    /// what the page loaded as the page would. Only for an address of the
    /// page's own origin: the requests listed are the page's word, and its
    /// cookies, HttpOnly ones included, must not go wherever it names.
    pub(crate) fn cookie_header(
        &self,
        url: &str,
        cx: &App,
    ) -> Task<anyhow::Result<Option<String>>> {
        let Some(page) = self
            .page
            .clone()
            .filter(|_| crate::browser_url::same_origin(url, &self.url))
        else {
            return Task::ready(Ok(None));
        };
        let url = url.to_string();
        cx.foreground_executor().spawn(async move {
            let cookies = page.cookies(&url).await?;
            Ok((!cookies.is_empty()).then(|| {
                cookies
                    .iter()
                    .map(|cookie| format!("{}={}", cookie.name, cookie.value))
                    .collect::<Vec<_>>()
                    .join("; ")
            }))
        })
    }

    pub(crate) fn change_page_cookie(
        &self,
        cookie: PageCookie,
        delete: bool,
        cx: &App,
    ) -> Task<anyhow::Result<()>> {
        let Some(page) = self.page.clone() else {
            return Task::ready(Err(anyhow::anyhow!(mark("the page is not open"))));
        };
        cx.foreground_executor().spawn(async move {
            if delete {
                return page.delete_cookie(cookie).await;
            }
            let taken = page.set_cookies(vec![cookie]).await?;
            anyhow::ensure!(taken == 1, mark("The browser refused this cookie"));
            Ok(())
        })
    }

    /// The size of the area the page is laid out in, where devtools panels
    /// float; a generous guess before the area was first drawn.
    pub(crate) fn page_area_size(&self) -> gpui::Size<Pixels> {
        self.page_area
            .get()
            .map(|bounds| bounds.size)
            .unwrap_or(gpui::size(gpui::px(1200.), gpui::px(800.)))
    }

    pub(crate) fn page_area_origin(&self) -> gpui::Point<Pixels> {
        self.page_area
            .get()
            .map(|bounds| bounds.origin)
            .unwrap_or_default()
    }

    pub(crate) fn with_page(&self, f: impl FnOnce(&dyn PageView)) {
        if let Some(page) = &self.page {
            f(page.as_ref());
        }
    }

    pub(crate) fn change_zoom(&mut self, zoom: f64, cx: &mut Context<Self>) {
        let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        let changed = (zoom - self.zoom).abs() > f64::EPSILON;
        self.zoom = zoom;
        self.with_page(|page| page.set_zoom(self.zoom));
        if changed {
            // The zoom is saved with the tab, which saves when it changes.
            cx.emit(BrowserViewEvent::TabChanged);
        }
        cx.notify();
    }

    pub(crate) fn zoom_in(&mut self, cx: &mut Context<Self>) {
        self.change_zoom(self.zoom + ZOOM_STEP, cx);
    }

    pub(crate) fn zoom_out(&mut self, cx: &mut Context<Self>) {
        self.change_zoom(self.zoom - ZOOM_STEP, cx);
    }

    fn page_bounds(&self, state: NativeViewState) -> gpui::Bounds<gpui::Pixels> {
        viewport_bounds(state.bounds, self.viewport, self.rotated)
    }

    fn relayout_page(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self.native_state {
            self.move_page(state, cx);
        }
    }

    /// A preset with a different user agent needs a new page: a webview's user
    /// agent is fixed when it is made.
    pub(crate) fn set_viewport(
        &mut self,
        preset: ViewportPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let user_agent_changed = preset.user_agent() != self.viewport.user_agent();
        self.viewport = preset;
        self.rotated = false;
        if user_agent_changed && self.drop_page(cx) {
            if self.native_state.is_some_and(|state| state.visible) {
                self.create_page(window, cx);
            }
        } else {
            self.relayout_page(cx);
        }
        cx.notify();
    }

    /// Signs the tab in as another profile, which takes a new page: whose data
    /// a webview has is fixed when it is made.
    pub(crate) fn set_profile(
        &mut self,
        profile: ProfileId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if profile == self.profile {
            return;
        }
        self.profile = profile;
        self.forget_counted_address();
        self.save_offer = None;
        self.error = None;
        self.drop_page(cx);
        if self.native_state.is_some_and(|state| state.visible) {
            self.create_page(window, cx);
        }
        // The profile is saved with the tab, which saves when it changes.
        cx.emit(BrowserViewEvent::TabChanged);
        cx.notify();
    }

    pub(crate) fn rotate_viewport(&mut self, cx: &mut Context<Self>) {
        if self.viewport != ViewportPreset::Responsive {
            self.rotated = !self.rotated;
            self.relayout_page(cx);
            cx.notify();
        }
    }

    pub(crate) fn open_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let find_bar = self
            .find_bar
            .get_or_insert_with(|| {
                cx.new(|cx| {
                    let mut editor = Editor::single_line(window, cx);
                    editor.set_translated_placeholder_text(mark("Find in page"), window, cx);
                    editor
                })
            })
            .clone();
        window.focus(&find_bar.focus_handle(cx), cx);
        find_bar.update(cx, |editor, cx| {
            editor.select_all(&Default::default(), window, cx)
        });
        cx.notify();
    }

    pub(crate) fn close_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find_bar.take().is_some() {
            window.focus(&self.page_focus, cx);
            cx.notify();
        }
    }

    pub(crate) fn find(&self, backwards: bool, cx: &App) {
        let Some(find_bar) = &self.find_bar else {
            return;
        };
        let query = find_bar.read(cx).text(cx);
        if !query.is_empty() {
            self.with_page(|page| page.find(&query, backwards));
        }
    }

    pub(crate) fn dismiss_download(&mut self, cx: &mut Context<Self>) {
        self.download = None;
        cx.notify();
    }

    pub(crate) fn tab_label(&self) -> SharedString {
        if let Some(title) = &self.title {
            return title.clone().into();
        }
        if self.url == BLANK_URL {
            return t("New Tab").into();
        }
        self.url
            .split_once("://")
            .map_or(self.url.as_str(), |(_, rest)| rest)
            .trim_end_matches('/')
            .to_string()
            .into()
    }
}

/// The switch that keeps the developer tools above the editor, for this run of
/// the app.
struct DevToolsOnTop(bool);

impl gpui::Global for DevToolsOnTop {}

/// A year. A timer further out than the clock can count to panics, and a
/// setting this large means "never" anyway.
const MAX_UNLOAD_MINUTES: u64 = 365 * 24 * 60;
const DEVTOOLS_CHECK_INTERVAL: Duration = Duration::from_millis(250);
/// About three seconds after the toolbar opens the tools.
const DEVTOOLS_OPEN_CHECKS: usize = 12;
/// About fifteen seconds after the page's context menu opens.
const DEVTOOLS_MENU_CHECKS: usize = 60;
const DEVTOOLS_CHECKS_AFTER_OPEN: usize = 4;
