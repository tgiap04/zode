use auto_update::{AutoUpdateStatus, AutoUpdater, VersionCheckType, release_notes_url};
use editor::{Editor, MultiBuffer};
use gpui::{App, DismissEvent, Entity, Window, actions, prelude::*};
use i18n::{t, tr};
use markdown_preview::markdown_preview_view::{MarkdownPreviewMode, MarkdownPreviewView};
use release_channel::{AppVersion, ReleaseChannel};
use util::{ResultExt as _, maybe};
use workspace::{
    Workspace,
    notifications::{
        ErrorMessagePrompt, NotificationId, show_app_notification,
        simple_message_notification::MessageNotification,
    },
};
use zode_actions::ShowUpdateNotification;

actions!(
    auto_update,
    [
        /// Opens the release notes for the current version in a new tab.
        ViewReleaseNotesLocally
    ]
);

pub fn init(cx: &mut App) {
    notify_if_app_was_updated(cx);
    notify_when_update_is_available(cx);
    cx.observe_new(|workspace: &mut Workspace, _window, cx| {
        workspace.register_action(|workspace, _: &ViewReleaseNotesLocally, window, cx| {
            view_release_notes_locally(workspace, window, cx);
        });

        if matches!(
            ReleaseChannel::global(cx),
            ReleaseChannel::Nightly | ReleaseChannel::Dev
        ) {
            workspace.register_action(|_workspace, _: &ShowUpdateNotification, _window, cx| {
                show_update_notification(cx);
            });
        }
    })
    .detach();
}

fn notify_release_notes_failed_to_show(
    workspace: &mut Workspace,
    _window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    struct ViewReleaseNotesError;
    workspace.show_notification(
        NotificationId::unique::<ViewReleaseNotesError>(),
        cx,
        |cx| {
            cx.new(move |cx| {
                let url = release_notes_url(cx);
                let mut prompt = ErrorMessagePrompt::new(t("Couldn't load release notes"), cx);
                if let Some(url) = url {
                    prompt = prompt.with_link_button(t("View in Browser").to_string(), url);
                }
                prompt
            })
        },
    );
}

fn view_release_notes_locally(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    // A dev build was never released, and a nightly build's notes live on the rolling
    // prerelease rather than on a version tag. Both go to the web page instead.
    if matches!(
        ReleaseChannel::global(cx),
        ReleaseChannel::Nightly | ReleaseChannel::Dev
    ) {
        if let Some(url) = release_notes_url(cx) {
            cx.open_url(&url);
        }
        return;
    }

    let Some(updater) = AutoUpdater::get(cx) else {
        notify_release_notes_failed_to_show(workspace, window, cx);
        return;
    };

    let mut version = AppVersion::global(cx);
    // The release is tagged with the bare version; channel and commit live in the build
    // metadata of the running binary and are not part of the tag.
    version.pre = semver::Prerelease::EMPTY;
    version.build = semver::BuildMetadata::EMPTY;

    let markdown = workspace
        .app_state()
        .languages
        .language_for_name("Markdown");

    cx.spawn_in(window, async move |workspace, cx| {
        let markdown = markdown.await.log_err();
        let notes = AutoUpdater::fetch_release_notes(&updater, &version, cx)
            .await
            .log_err()
            .flatten();
        let Some(notes) = notes else {
            workspace
                .update_in(cx, notify_release_notes_failed_to_show)
                .log_err();
            return;
        };

        let res: Option<()> = maybe!(async {
            let project = workspace
                .read_with(cx, |workspace, _| workspace.project().clone())
                .ok()?;
            let (language_registry, buffer) = project.update(cx, |project, cx| {
                (
                    project.languages().clone(),
                    project.create_buffer(markdown, false, cx),
                )
            });
            let buffer = buffer.await.ok()?;
            buffer.update(cx, |buffer, cx| buffer.edit([(0..0, notes)], None, cx));

            let buffer = cx.new(|cx| {
                MultiBuffer::singleton(buffer, cx)
                    .with_title(tr!("Release Notes: v{version}", version))
            });

            let ws_handle = workspace.clone();
            workspace
                .update_in(cx, |workspace, window, cx| {
                    let editor =
                        cx.new(|cx| Editor::for_multibuffer(buffer, Some(project), window, cx));
                    let markdown_preview: Entity<MarkdownPreviewView> = MarkdownPreviewView::new(
                        MarkdownPreviewMode::Default,
                        editor,
                        ws_handle,
                        language_registry,
                        window,
                        cx,
                    );
                    workspace.add_item_to_active_pane(
                        Box::new(markdown_preview),
                        None,
                        true,
                        window,
                        cx,
                    );
                    cx.notify();
                })
                .ok()
        })
        .await;
        if res.is_none() {
            workspace
                .update_in(cx, notify_release_notes_failed_to_show)
                .log_err();
        }
    })
    .detach();
}

struct UpdateAvailableNotification;
struct RestartToUpdateNotification;

/// What to put in front of the person after the updater's status changes.
#[derive(Clone, Debug, PartialEq)]
enum Offer {
    /// A newer release was found: update to it, or not now.
    Update(semver::Version),
    /// The update is installed and waits for a restart.
    Restart(semver::Version),
}

/// The offer `status` calls for, unless the same one was already made this session.
///
/// The updater notifies on every status change, and a notification someone closed must stay
/// closed, so each offer is only ever made once per version per session.
fn next_offer(status: &AutoUpdateStatus, last_offer: &mut Option<Offer>) -> Option<Offer> {
    let offer = match status {
        AutoUpdateStatus::UpdateAvailable {
            version: VersionCheckType::Semantic(version),
        } => Offer::Update(version.clone()),
        AutoUpdateStatus::Updated {
            version: VersionCheckType::Semantic(version),
        } => Offer::Restart(version.clone()),
        _ => {
            // Leaving the offered state (a failed download, a dismissal) ends that offer,
            // so the same release found again by a later check is worth offering again.
            *last_offer = None;
            return None;
        }
    };
    if last_offer.as_ref() == Some(&offer) {
        return None;
    }
    *last_offer = Some(offer.clone());
    Some(offer)
}

/// Asks before spending the bandwidth. A check that turns up a newer release stops there and
/// leaves the updater holding it; this puts that offer in front of the person, who can start
/// the download or leave it for later -- nothing over a hundred megabytes moves unasked. Once
/// the update is installed, it asks whether to restart into it now.
///
/// Declining closes the notification only: the status bar keeps showing the update, so it can
/// still be taken later in the session.
fn notify_when_update_is_available(cx: &mut App) {
    let Some(updater) = AutoUpdater::get(cx) else {
        return;
    };

    let mut last_offer: Option<Offer> = None;
    cx.observe(&updater, move |updater, cx| {
        let status = updater.read(cx).status();
        let Some(offer) = next_offer(&status, &mut last_offer) else {
            return;
        };
        let app_name = ReleaseChannel::global(cx).display_name();
        match offer {
            Offer::Update(version) => show_app_notification(
                NotificationId::unique::<UpdateAvailableNotification>(),
                cx,
                move |cx| {
                    cx.new(|cx| {
                        MessageNotification::new(
                            tr!(
                                "{app_name} {version} is available. Update now?",
                                app_name,
                                version
                            ),
                            cx,
                        )
                        .primary_message(t("Update"))
                        .primary_on_click(|_, cx| {
                            if let Some(updater) = AutoUpdater::get(cx) {
                                updater.update(cx, |updater, cx| updater.download_update(cx));
                            }
                            cx.emit(DismissEvent);
                        })
                        .secondary_message(t("Not Now"))
                        .secondary_on_click(|_, cx| cx.emit(DismissEvent))
                        .show_suppress_button(false)
                    })
                },
            ),
            Offer::Restart(version) => show_app_notification(
                NotificationId::unique::<RestartToUpdateNotification>(),
                cx,
                move |cx| {
                    cx.new(|cx| {
                        MessageNotification::new(
                            tr!(
                                "{app_name} {version} is installed. Restart to use it?",
                                app_name,
                                version
                            ),
                            cx,
                        )
                        .primary_message(t("Restart Now"))
                        .primary_on_click(|_, cx| cx.restart())
                        .secondary_message(t("Later"))
                        .secondary_on_click(|_, cx| cx.emit(DismissEvent))
                        .show_suppress_button(false)
                    })
                },
            ),
        }
    })
    .detach();
}

struct UpdateNotification;

fn show_update_notification(cx: &mut App) {
    let Some(updater) = AutoUpdater::get(cx) else {
        return;
    };

    let mut version = updater.read(cx).current_version();
    version.pre = semver::Prerelease::EMPTY;
    version.build = semver::BuildMetadata::EMPTY;
    let app_name = ReleaseChannel::global(cx).display_name();

    show_app_notification(
        NotificationId::unique::<UpdateNotification>(),
        cx,
        move |cx| {
            let workspace_handle = cx.entity().downgrade();
            cx.new(|cx| {
                MessageNotification::new(
                    tr!("Updated to {app_name} {version}", app_name, version),
                    cx,
                )
                .primary_message(t("View Release Notes"))
                .primary_on_click(move |window, cx| {
                    if let Some(workspace) = workspace_handle.upgrade() {
                        workspace.update(cx, |workspace, cx| {
                            crate::view_release_notes_locally(workspace, window, cx);
                        })
                    }
                    cx.emit(DismissEvent);
                })
                .show_suppress_button(false)
            })
        },
    );
}

/// Shows a notification across all workspaces if an update was previously automatically installed
/// and this notification had not yet been shown.
pub fn notify_if_app_was_updated(cx: &mut App) {
    let Some(updater) = AutoUpdater::get(cx) else {
        return;
    };

    if let ReleaseChannel::Nightly = ReleaseChannel::global(cx) {
        return;
    }

    let should_show_notification = updater.read(cx).should_show_update_notification(cx);

    cx.spawn(async move |cx| {
        let should_show_notification = should_show_notification.await?;

        if should_show_notification {
            cx.update(|cx| {
                show_update_notification(cx);
                updater.update(cx, |updater, cx| {
                    updater
                        .set_should_show_update_notification(false, cx)
                        .detach_and_log_err(cx);
                });
            });
        }
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(minor: u64) -> semver::Version {
        semver::Version::new(0, minor, 0)
    }

    fn available(minor: u64) -> AutoUpdateStatus {
        AutoUpdateStatus::UpdateAvailable {
            version: VersionCheckType::Semantic(version(minor)),
        }
    }

    fn installed(minor: u64) -> AutoUpdateStatus {
        AutoUpdateStatus::Updated {
            version: VersionCheckType::Semantic(version(minor)),
        }
    }

    #[test]
    fn a_found_release_is_offered_once_and_its_install_asks_to_restart_once() {
        let mut last = None;
        assert_eq!(
            next_offer(&available(2), &mut last),
            Some(Offer::Update(version(2)))
        );
        assert_eq!(
            next_offer(&available(2), &mut last),
            None,
            "a closed offer stays closed while the status repeats"
        );
        assert_eq!(next_offer(&AutoUpdateStatus::Checking, &mut last), None);
        assert_eq!(
            next_offer(&installed(2), &mut last),
            Some(Offer::Restart(version(2)))
        );
        assert_eq!(next_offer(&installed(2), &mut last), None);
    }

    #[test]
    fn a_newer_release_found_later_is_offered_again() {
        let mut last = None;
        next_offer(&available(2), &mut last);
        assert_eq!(
            next_offer(&available(3), &mut last),
            Some(Offer::Update(version(3)))
        );
    }

    #[test]
    fn a_release_offered_again_after_a_failed_download_is_offered_anew() {
        let mut last = None;
        next_offer(&available(2), &mut last);
        let failed = AutoUpdateStatus::Errored {
            error: std::sync::Arc::new(anyhow::anyhow!("download failed")),
        };
        assert_eq!(next_offer(&failed, &mut last), None);
        assert_eq!(
            next_offer(&available(2), &mut last),
            Some(Offer::Update(version(2)))
        );
    }

    #[test]
    fn idle_checking_and_failed_statuses_offer_nothing() {
        let mut last = None;
        for status in [
            AutoUpdateStatus::Idle,
            AutoUpdateStatus::Checking,
            AutoUpdateStatus::Downloading {
                version: VersionCheckType::Semantic(version(2)),
            },
            AutoUpdateStatus::Installing {
                version: VersionCheckType::Semantic(version(2)),
            },
        ] {
            assert_eq!(next_offer(&status, &mut last), None, "{status:?}");
        }
    }
}
