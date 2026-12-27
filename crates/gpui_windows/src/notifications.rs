use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::VecDeque,
    fmt::Display,
};

use windows::{
    Data::Xml::Dom::XmlDocument,
    Foundation::TypedEventHandler,
    UI::Notifications::{
        ToastDismissedEventArgs, ToastFailedEventArgs, ToastNotification, ToastNotificationManager,
        ToastTemplateType,
    },
    Win32::{
        Foundation::{LPARAM, WPARAM},
        System::{
            Com::CoTaskMemFree,
            Threading::{GetStartupInfoW, STARTF_TITLEISAPPID, STARTUPINFOW},
            WinRT::{RO_INIT_SINGLETHREADED, RoInitialize},
        },
        UI::{Shell::GetCurrentProcessExplicitAppUserModelID, WindowsAndMessaging::PostMessageW},
    },
    core::HSTRING,
};

use crate::{
    SafeHwnd, WM_GPUI_NOTIFICATION_EVENT,
    toast_availability::{ToastAvailability, choose_app_user_model_id},
};
use gpui::{Notification, SharedString};

/// Caps how many live toasts we hold for `Activated`/`Dismissed`/`Failed`
/// wiring. A dropped `ToastNotification` stops delivering events, so
/// something must own it -- but Action Center, not us, is the source of
/// truth for what's still visible, so an unbounded map would just leak COM
/// objects for toasts nobody can act on any more.
const MAX_LIVE_TOASTS: usize = 16;

type LiveToasts = RefCell<VecDeque<(SharedString, ToastNotification)>>;

/// What `handle_notification_event` (in `platform.rs`) unpacks on the main
/// thread. `activated` distinguishes a click (which must reach the caller's
/// callback) from a `Dismissed`/`Failed` event (which exists only to evict
/// `NotificationState::live_toasts`).
pub(crate) struct NotificationEvent {
    pub(crate) id: SharedString,
    pub(crate) activated: bool,
}

pub(crate) struct NotificationState {
    com_initialized: Cell<bool>,
    app_user_model_id: OnceCell<Option<HSTRING>>,
    availability: Cell<ToastAvailability>,
    live_toasts: LiveToasts,
}

impl NotificationState {
    pub(crate) fn new() -> Self {
        Self {
            com_initialized: Cell::new(false),
            app_user_model_id: OnceCell::new(),
            availability: Cell::new(ToastAvailability::default()),
            live_toasts: RefCell::new(VecDeque::new()),
        }
    }

    /// Whether a toast can still be shown. `false` once one has failed, so callers fall
    /// back to what they do on a platform without notifications.
    pub(crate) fn can_post(&self) -> bool {
        self.app_user_model_id().is_some() && self.availability.get().is_available()
    }

    /// Builds and shows a toast for `notification`, then keeps it alive in
    /// `live_toasts` so `Activated`/`Dismissed`/`Failed` can still fire on it.
    ///
    /// `ToastNotifier::Show` is a synchronous local call into the shell's notification
    /// broker, not a network round trip, so running it inline does not violate
    /// `Platform::post_notification`'s "must not block" contract.
    pub(crate) fn post(
        &self,
        notification: &Notification,
        silent: bool,
        platform_window: SafeHwnd,
        validation_number: usize,
    ) {
        let Some(app_user_model_id) = self.app_user_model_id() else {
            return;
        };
        if !self.availability.get().is_available() || !self.ensure_com_initialized() {
            return;
        }
        match build_and_show(
            notification,
            silent,
            app_user_model_id,
            platform_window,
            validation_number,
        ) {
            Ok(toast) => remember_toast(&self.live_toasts, notification.id.clone(), toast),
            Err(error) => self.turn_off(
                log::Level::Error,
                format_args!("the toast for {} failed: {error}", notification.id),
            ),
        }
    }

    /// Evicts `id` from the live-toast map. Called from the main thread once
    /// a `Dismissed`, `Failed`, or `Activated` event for it has been
    /// delivered -- see `handle_notification_event` in `platform.rs`.
    pub(crate) fn forget(&self, id: &str) {
        forget_toast(&self.live_toasts, id);
    }

    fn app_user_model_id(&self) -> Option<&HSTRING> {
        self.app_user_model_id
            .get_or_init(|| {
                let id = current_app_user_model_id();
                if id.is_none() {
                    self.turn_off(
                        log::Level::Warn,
                        "this process has no AppUserModelID, so Windows cannot tie a toast to \
                         an installed app; start Zode from its Start menu shortcut",
                    );
                }
                id
            })
            .as_ref()
    }

    fn ensure_com_initialized(&self) -> bool {
        if self.com_initialized.get() {
            return true;
        }
        // `OleInitialize` already ran in `WindowsPlatform::new`, establishing a
        // single-threaded apartment for classic OLE on this thread.
        // `RoInitialize(RO_INIT_SINGLETHREADED)` here returns `S_FALSE` ("already
        // initialized, same model"), which `windows-rs` treats as success -- not
        // redundant paranoia, this is what makes WinRT (as opposed to classic
        // OLE) activation work on this thread at all.
        match unsafe { RoInitialize(RO_INIT_SINGLETHREADED) } {
            Ok(()) => self.com_initialized.set(true),
            Err(error) => self.turn_off(
                log::Level::Error,
                format_args!("RoInitialize failed: {error}"),
            ),
        }
        self.com_initialized.get()
    }

    fn turn_off(&self, level: log::Level, reason: impl Display) {
        let mut availability = self.availability.get();
        if availability.turn_off() {
            log::log!(
                level,
                "toast notifications are off until Zode restarts, desktop notifications \
                 will not be shown: {reason}"
            );
        }
        self.availability.set(availability);
    }
}

/// The AppUserModelID toasts are posted under.
///
/// An unpackaged app has to name one: `CreateToastNotifier()` without an id looks for a
/// package identity, and fails with "Element not found" (0x80070490) when there is none.
/// The id must be one Windows can tie to the app, which for this installer means the
/// one on its Start menu shortcut. Launched from that shortcut, the shell hands the id
/// to the process in its startup info.
fn current_app_user_model_id() -> Option<HSTRING> {
    let explicit = unsafe { GetCurrentProcessExplicitAppUserModelID() }
        .ok()
        .and_then(|id| {
            let text = unsafe { id.to_string() }.ok();
            unsafe { CoTaskMemFree(Some(id.0 as _)) };
            text
        });

    let mut startup_info = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    unsafe { GetStartupInfoW(&mut startup_info) };
    let launched_with = (startup_info.dwFlags.contains(STARTF_TITLEISAPPID)
        && !startup_info.lpTitle.is_null())
    .then(|| unsafe { startup_info.lpTitle.to_string() }.ok())
    .flatten();

    choose_app_user_model_id(explicit, launched_with).map(HSTRING::from)
}

fn remember_toast(live_toasts: &LiveToasts, id: SharedString, toast: ToastNotification) {
    let mut live = live_toasts.borrow_mut();
    if live.len() >= MAX_LIVE_TOASTS {
        live.pop_front();
    }
    live.push_back((id, toast));
}

fn forget_toast(live_toasts: &LiveToasts, id: &str) {
    live_toasts
        .borrow_mut()
        .retain(|(toast_id, _)| toast_id.as_ref() != id);
}

fn build_and_show(
    notification: &Notification,
    silent: bool,
    app_user_model_id: &HSTRING,
    platform_window: SafeHwnd,
    validation_number: usize,
) -> windows::core::Result<ToastNotification> {
    let xml = ToastNotificationManager::GetTemplateContent(ToastTemplateType::ToastText02)?;
    set_text(&xml, 0, notification.title.as_ref())?;
    set_text(&xml, 1, notification.body.as_ref())?;
    if silent {
        silence(&xml)?;
    }

    let toast = ToastNotification::CreateToastNotification(&xml)?;
    // `Tag`/`Group` are what let a second post with the same
    // `Notification::id` replace the banner in place -- Windows has no
    // notion of our `id` on its own.
    toast.SetTag(&HSTRING::from(notification.id.as_ref()))?;
    toast.SetGroup(&HSTRING::from("zode-agent"))?;

    // `Activated` hands back `IInspectable` rather than the documented
    // `ToastActivatedEventArgs` -- a known windows-rs gap for this event.
    let id = notification.id.clone();
    toast.Activated(&TypedEventHandler::<
        ToastNotification,
        windows::core::IInspectable,
    >::new(move |_, _| {
        forward_to_foreground(platform_window, validation_number, &id, true);
        Ok(())
    }))?;

    let id = notification.id.clone();
    toast.Dismissed(&TypedEventHandler::<
        ToastNotification,
        ToastDismissedEventArgs,
    >::new(move |_, _| {
        forward_to_foreground(platform_window, validation_number, &id, false);
        Ok(())
    }))?;

    let id = notification.id.clone();
    toast.Failed(
        &TypedEventHandler::<ToastNotification, ToastFailedEventArgs>::new(move |_, _| {
            forward_to_foreground(platform_window, validation_number, &id, false);
            Ok(())
        }),
    )?;

    let notifier = ToastNotificationManager::CreateToastNotifierWithId(app_user_model_id)?;
    notifier.Show(&toast)?;

    Ok(toast)
}

fn set_text(xml: &XmlDocument, index: u32, text: &str) -> windows::core::Result<()> {
    let nodes = xml.GetElementsByTagName(&HSTRING::from("text"))?;
    nodes.Item(index)?.SetInnerText(&HSTRING::from(text))
}

/// Adds `<audio silent="true"/>`, without which a toast plays the system sound.
fn silence(xml: &XmlDocument) -> windows::core::Result<()> {
    let audio = xml.CreateElement(&HSTRING::from("audio"))?;
    audio.SetAttribute(&HSTRING::from("silent"), &HSTRING::from("true"))?;
    xml.DocumentElement()?.AppendChild(&audio)?;
    Ok(())
}

/// Marshals a toast event from whatever thread WinRT delivered it on back to
/// the main thread, by posting a custom message to the platform window --
/// the same idiom `handle_gpu_device_lost` uses to reach the main thread
/// from its own background thread. Can't use `foreground_executor` instead:
/// `TypedEventHandler::new` requires `Send + 'static`, and `ForegroundExecutor`
/// is deliberately `!Send` (`PhantomData<Rc<()>>`), so it can't be captured.
fn forward_to_foreground(
    platform_window: SafeHwnd,
    validation_number: usize,
    id: &SharedString,
    activated: bool,
) {
    let payload = Box::new(NotificationEvent {
        id: id.clone(),
        activated,
    });
    let lparam = LPARAM(Box::into_raw(payload) as isize);
    let post_result = unsafe {
        PostMessageW(
            Some(platform_window.as_raw()),
            WM_GPUI_NOTIFICATION_EVENT,
            WPARAM(validation_number),
            lparam,
        )
    };
    if let Err(error) = post_result {
        log::error!("failed to forward toast event to the main thread, dropping it: {error}");
        // SAFETY: `lparam` was produced by `Box::into_raw` immediately above
        // and ownership never passed to the message queue because
        // `PostMessageW` failed, so reclaiming it here is the only way to
        // avoid leaking it.
        drop(unsafe { Box::from_raw(lparam.0 as *mut NotificationEvent) });
    }
}
