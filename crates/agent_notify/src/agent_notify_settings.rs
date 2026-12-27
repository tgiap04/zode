//! The `agent_finished_notification` setting.

use std::{path::PathBuf, time::Duration};

use gpui::App;
use settings::{RegisterSetting, Settings, SettingsContent};

/// Floor on [`AgentFinishedNotificationSetting::quiet_period`].
///
/// The debounce this setting sits on top of (`AgentView`'s own answering
/// debounce, `ACTIVITY_TICK` in `agent_view.rs`) already settles on a scale of
/// a couple of seconds. A `quiet_period_ms` below that would notify on every
/// pause inside a single reply -- the exact strobe that debounce exists to
/// prevent one layer down.
const MIN_QUIET_PERIOD: Duration = Duration::from_millis(2000);

/// The shipped default, mirrored in `assets/settings/default.json`.
const DEFAULT_QUIET_PERIOD_MS: u64 = 12_000;

/// Which of the things an agent tab can say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotificationKind {
    Finished,
    NeedsYou,
    CliEnded,
}

/// What a notification sounds like.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum NotificationSound {
    /// Whatever the operating system does with it.
    SystemDefault,
    Silent,
    File {
        path: PathBuf,
        volume: f32,
    },
}

impl NotificationSound {
    pub(crate) fn from_setting(sound: &str, volume: f32) -> Self {
        match sound.trim() {
            "" | "default" => Self::SystemDefault,
            "none" => Self::Silent,
            path => Self::File {
                path: PathBuf::from(shellexpand::tilde(path).into_owned()),
                // `f32::clamp` passes NaN through.
                volume: if volume.is_nan() {
                    1.0
                } else {
                    volume.clamp(0.0, 1.0)
                },
            },
        }
    }
}

/// Whether to notify, of what, how it sounds and how long to wait before
/// believing an agent is done.
///
/// Read through `try_get` with the documented defaults as fallback, the way
/// `KeepDisplayAwakeSetting::is_enabled` does, so a context without a
/// settings store -- a test, or startup before settings load -- behaves like
/// the shipped default instead of silently doing nothing.
#[derive(Debug, Clone, RegisterSetting)]
pub(crate) struct AgentFinishedNotificationSetting {
    enabled: bool,
    quiet_period: Duration,
    finished: bool,
    needs_you: bool,
    cli_ended: bool,
    sound: NotificationSound,
    dock_badge: bool,
}

impl Settings for AgentFinishedNotificationSetting {
    fn from_settings(content: &SettingsContent) -> Self {
        // `unwrap()` here is the documented contract of `Settings::from_settings`,
        // not an exception to it: `default.json` carries every field, so a
        // missing value means the settings ritual (settings_content.rs +
        // default.json in one commit) was not followed, and this is meant to
        // panic in every binary that links this crate until it is fixed --
        // exactly as `KeepDisplayAwakeSetting` and `WhichKeySettings` do.
        let content = content.agent_finished_notification.as_ref().unwrap();
        let quiet_period_ms = content.quiet_period_ms.unwrap();
        Self {
            enabled: content.enabled.unwrap(),
            quiet_period: Duration::from_millis(quiet_period_ms).max(MIN_QUIET_PERIOD),
            finished: content.finished.unwrap(),
            needs_you: content.needs_you.unwrap(),
            cli_ended: content.cli_ended.unwrap(),
            sound: NotificationSound::from_setting(
                content.sound.as_deref().unwrap(),
                content.volume.unwrap(),
            ),
            dock_badge: content.dock_badge.unwrap(),
        }
    }
}

impl AgentFinishedNotificationSetting {
    /// Whether a notification of this kind is wanted.
    pub(crate) fn wants(kind: NotificationKind, cx: &App) -> bool {
        Self::try_get(cx).is_none_or(|setting| {
            setting.enabled
                && match kind {
                    NotificationKind::Finished => setting.finished,
                    NotificationKind::NeedsYou => setting.needs_you,
                    NotificationKind::CliEnded => setting.cli_ended,
                }
        })
    }

    pub(crate) fn wants_dock_badge(cx: &App) -> bool {
        Self::try_get(cx).is_none_or(|setting| setting.enabled && setting.dock_badge)
    }

    pub(crate) fn sound(cx: &App) -> NotificationSound {
        Self::try_get(cx)
            .map(|setting| setting.sound.clone())
            .unwrap_or(NotificationSound::SystemDefault)
    }

    pub(crate) fn quiet_period(cx: &App) -> Duration {
        Self::try_get(cx)
            .map(|setting| setting.quiet_period)
            .unwrap_or(Duration::from_millis(DEFAULT_QUIET_PERIOD_MS))
    }
}
