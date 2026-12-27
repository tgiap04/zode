//! What dictation tells the user, as toasts of the workspace it started in.

use gpui::{App, WeakEntity};
use i18n::{t, tr};
use issue_trackers::TrackerError;
use util::ResultExt as _;
use workspace::{Toast, Workspace, notifications::NotificationId};

use crate::SetApiKey;
use crate::engine::{Notice, Remedy};

/// Where a microphone that will not open is allowed.
pub(crate) const MICROPHONE_REMEDY: Option<Remedy> = if cfg!(target_os = "macos") {
    Some(Remedy::SystemSettings(
        "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone",
    ))
} else if cfg!(target_os = "windows") {
    Some(Remedy::SystemSettings("ms-settings:privacy-microphone"))
} else {
    None
};

pub(crate) struct DictationNotice;
struct ListeningNotice;

/// Deferred, since the caller may be inside an update of the workspace.
pub(crate) fn show(workspace: &WeakEntity<Workspace>, notice: Notice, cx: &mut App) {
    let workspace = workspace.clone();
    cx.defer(move |cx| {
        #[cfg(test)]
        crate::dictation_tests::record(&notice, cx);
        workspace
            .update(cx, |workspace, cx| {
                let toast = Toast::new(
                    NotificationId::unique::<DictationNotice>(),
                    notice.message.to_string(),
                );
                let toast = match notice.remedy {
                    Some(Remedy::SystemSettings(url)) => {
                        toast.on_click(t("Open System Settings"), move |_, cx| cx.open_url(url))
                    }
                    Some(Remedy::DictationSettings) => {
                        toast.on_click(t("Open Settings"), |window, cx| {
                            window.dispatch_action(
                                Box::new(zode_actions::OpenSettingsAt {
                                    path: "dictation.service_address".to_string(),
                                }),
                                cx,
                            )
                        })
                    }
                    Some(Remedy::ApiKey) => toast.on_click(t("Set API Key…"), |window, cx| {
                        window.dispatch_action(Box::new(SetApiKey), cx)
                    }),
                    None => toast,
                };
                workspace.show_toast(toast, cx);
            })
            .log_err();
    });
}

/// The status bar carries the sign that dictation listens. Where it is hidden,
/// a toast does.
pub(crate) fn show_listening(workspace: &WeakEntity<Workspace>, cx: &mut App) {
    let workspace = workspace.clone();
    cx.defer(move |cx| {
        workspace
            .update(cx, |workspace, cx| {
                if !workspace.status_bar_visible(cx) {
                    let toast = Toast::new(
                        NotificationId::unique::<ListeningNotice>(),
                        t("Dictation is listening. Press Escape to drop what you said."),
                    );
                    workspace.show_toast(toast, cx);
                }
            })
            .log_err();
    });
}

pub(crate) fn hide_listening(workspace: &WeakEntity<Workspace>, cx: &mut App) {
    let workspace = workspace.clone();
    cx.defer(move |cx| {
        // A workspace that is gone took its toasts with it.
        if let Some(workspace) = workspace.upgrade() {
            workspace.update(cx, |workspace, cx| {
                workspace.dismiss_toast(&NotificationId::unique::<ListeningNotice>(), cx)
            });
        }
    });
}

/// Why the saved API key can not be used, in dictation's own words. None of
/// them carries the key.
pub(crate) fn key_problem(error: TrackerError) -> Notice {
    let message = match error {
        TrackerError::NoSecret => t("Set the API key of your transcription service.").to_string(),
        TrackerError::OtherOrigin {
            saved_for,
            configured,
        } => tr!(
            "The saved API key is for {saved_for}. Set the key for {configured}.",
            saved_for,
            configured
        ),
        error => format!("{error:#}"),
    };
    Notice::with(message, Remedy::ApiKey)
}
