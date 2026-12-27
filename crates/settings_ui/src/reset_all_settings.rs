use anyhow::{Context as _, Result, anyhow};
use chrono::NaiveDateTime;
use fs::{CopyOptions, Fs, RemoveOptions};
use futures::{FutureExt as _, StreamExt as _};
use gpui::{
    App, AppContext as _, AsyncApp, DismissEvent, PromptButton, PromptLevel, SharedString, Window,
};
use i18n::{mark, t, tr, tr_message, translate};
use settings::SettingsStore;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use ui::IconName;
use util::ResultExt as _;
use workspace::notifications::{
    ErrorMessagePrompt, NotificationId, show_app_notification,
    simple_message_notification::MessageNotification,
};

/// The most backups kept. The one a reset has just made is always among them,
/// whatever its name sorts to; the oldest of the others go first.
pub const BACKUPS_KEPT: usize = 10;

const BACKUP_PREFIX: &str = "settings.backup-";
const BACKUP_SUFFIX: &str = ".json";
const STAMP_FORMAT: &str = "%Y%m%d-%H%M%S";
const STAMP_LENGTH: usize = "YYYYMMDD-HHMMSS".len();

/// Replaces the user settings file with the shipped starter content, after
/// copying the current file aside. Returns the backup path, or `None` when
/// there was no settings file to preserve.
///
/// The copy comes first and its failure aborts the reset, so the only way to
/// lose the old settings is to have already saved them. Backups are made with
/// `Fs::copy_file`, which keeps the original's permission bits on Unix; the
/// file may hold API keys, so it must not end up more readable than the source.
pub async fn reset_user_settings(
    fs: Arc<dyn Fs>,
    settings_path: &Path,
    now: NaiveDateTime,
) -> Result<Option<PathBuf>> {
    let directory = settings_path.parent().with_context(|| {
        tr_message!(
            "{settings_path} has no parent directory",
            settings_path = format_args!("{:?}", settings_path)
        )
    })?;
    let defaults = settings::initial_user_settings_content().into_owned();

    let (target, backup) = if fs.is_file(settings_path).await {
        // Write through a symlinked settings.json instead of replacing the link.
        let target = fs.canonicalize(settings_path).await.with_context(|| {
            tr_message!(
                "Failed to resolve {settings_path}",
                settings_path = format_args!("{:?}", settings_path)
            )
        })?;
        let backup = back_up(fs.as_ref(), &target, directory, now).await?;
        (target, Some(backup))
    } else {
        fs.create_dir(directory).await.with_context(|| {
            tr_message!(
                "Failed to create {directory}",
                directory = format_args!("{:?}", directory)
            )
        })?;
        (settings_path.to_path_buf(), None)
    };

    if let Err(error) = fs.atomic_write(target.clone(), defaults).await {
        // The write is atomic, so the settings file is as it was and the copy
        // just made only duplicates it. Left behind, every retry of a failing
        // reset would add another copy of a file that may hold API keys.
        if let Some(backup) = &backup {
            fs.remove_file(backup, RemoveOptions::default())
                .await
                .log_err();
        }
        return Err(error).with_context(|| {
            tr_message!(
                "Failed to write default settings to {target}",
                target = format_args!("{:?}", target)
            )
        });
    }

    // The reset has already happened; failing it over housekeeping would
    // tell the user nothing changed when everything did.
    prune_backups(fs.as_ref(), directory, backup.as_deref())
        .await
        .log_err();
    Ok(backup)
}

async fn back_up(
    fs: &dyn Fs,
    source: &Path,
    directory: &Path,
    now: NaiveDateTime,
) -> Result<PathBuf> {
    let stamp = now.format(STAMP_FORMAT);
    let mut attempt = 0u32;
    loop {
        let name = match attempt {
            0 => format!("{BACKUP_PREFIX}{stamp}{BACKUP_SUFFIX}"),
            _ => format!("{BACKUP_PREFIX}{stamp}-{attempt}{BACKUP_SUFFIX}"),
        };
        let candidate = directory.join(name);
        // Anything that is not a plain file (a directory, say) is left for the
        // copy to refuse: that is a real failure, not a name to step around.
        if !fs.is_file(&candidate).await {
            fs.copy_file(source, &candidate, CopyOptions::default())
                .await
                .with_context(|| {
                    tr_message!(
                        "Failed to back up settings to {candidate}",
                        candidate = format_args!("{:?}", candidate)
                    )
                })?;
            return Ok(candidate);
        }
        attempt += 1;
    }
}

/// Sort key for a backup file name: its timestamp, then its same-second suffix.
/// `None` for any other file, so unrelated files are never deleted.
fn backup_sort_key(file_name: &str) -> Option<(NaiveDateTime, u32)> {
    let body = file_name
        .strip_prefix(BACKUP_PREFIX)?
        .strip_suffix(BACKUP_SUFFIX)?;
    let (stamp, rest) = body.split_at_checked(STAMP_LENGTH)?;
    let attempt = match rest {
        "" => 0,
        _ => rest.strip_prefix('-')?.parse().ok()?,
    };
    let stamp = NaiveDateTime::parse_from_str(stamp, STAMP_FORMAT).ok()?;
    Some((stamp, attempt))
}

/// Deletes the oldest backups beyond `BACKUPS_KEPT`, never `protected`.
///
/// Backups are ordered by the local time in their names, which a changed clock
/// or time zone can put before every older backup, so "oldest" cannot be trusted
/// to exclude the copy that was just made.
async fn prune_backups(fs: &dyn Fs, directory: &Path, protected: Option<&Path>) -> Result<()> {
    let mut entries = fs.read_dir(directory).await.with_context(|| {
        tr_message!(
            "Failed to list {directory}",
            directory = format_args!("{:?}", directory)
        )
    })?;
    let mut backups = Vec::new();
    let mut protected_count = 0;
    while let Some(entry) = entries.next().await {
        let path = entry?;
        if Some(path.as_path()) == protected {
            protected_count += 1;
            continue;
        }
        let key = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(backup_sort_key);
        if let Some(key) = key {
            backups.push((key, path));
        }
    }
    backups.sort();

    let surplus = (backups.len() + protected_count).saturating_sub(BACKUPS_KEPT);
    for (_, path) in backups.into_iter().take(surplus) {
        fs.remove_file(
            &path,
            RemoveOptions {
                recursive: false,
                ignore_if_not_exists: true,
            },
        )
        .await
        .with_context(|| {
            tr_message!(
                "Failed to remove old backup {path}",
                path = format_args!("{:?}", path)
            )
        })?;
    }
    Ok(())
}

struct ResetAllSettingsNotice;

/// Asks for confirmation, then resets the user settings file. Nothing on disk
/// changes unless the user picks the reset button.
///
/// The reset runs in the settings store's write queue, so a settings edit that
/// is already waiting to be written lands first and cannot be written back over
/// the defaults afterwards.
pub fn confirm_and_reset_all_settings(
    fs: Arc<dyn Fs>,
    settings_path: PathBuf,
    window: &mut Window,
    cx: &mut App,
) {
    let directory = settings_path.parent().unwrap_or(&settings_path);
    let detail = tr!(
        "Your whole settings file goes back to the defaults. Your keymap, tasks and project \
         settings are not touched.\n\nA copy of the current file is saved first, as \
         {file}\n(at most {count} copies are kept; the oldest are deleted).",
        file = directory
            .join(format!("{BACKUP_PREFIX}YYYYMMDD-HHMMSS{BACKUP_SUFFIX}"))
            .display(),
        count = BACKUPS_KEPT
    );
    // Cancel goes first: the first button is what Return picks, and a reset
    // must not be one keystroke away.
    let buttons = [
        PromptButton::cancel(translate(CANCEL_BUTTON)),
        PromptButton::new(translate(RESET_BUTTON)),
    ];
    let answer = window.prompt(
        PromptLevel::Warning,
        t("Reset all settings?"),
        Some(&detail),
        &buttons,
        cx,
    );

    cx.spawn(async move |cx| {
        if answer.await != Ok(RESET_ANSWER) {
            return;
        }
        let queued = cx.update(|cx| {
            cx.global::<SettingsStore>()
                .run_in_settings_file_queue(move |cx| {
                    async move {
                        let now = chrono::Local::now().naive_local();
                        let backup = reset_user_settings(fs, &settings_path, now).await?;
                        reload_defaults(&cx);
                        Ok(backup)
                    }
                    .boxed_local()
                })
        });
        let outcome = queued.await.unwrap_or_else(|_| {
            Err(anyhow!(mark(
                "the settings store closed before the reset ran"
            )))
        });
        cx.update(|cx| match outcome {
            Ok(backup) => show_reset_notice(backup, cx),
            Err(error) => show_reset_failure(&error, cx),
        });
    })
    .detach();
}

pub const RESET_BUTTON: &str = mark("Reset All Settings");
pub const CANCEL_BUTTON: &str = mark("Cancel");
const RESET_ANSWER: usize = 1;

// The file watcher would pick the new content up too; applying it here keeps
// the UI from showing stale values while the watcher's debounce runs out.
fn reload_defaults(cx: &AsyncApp) {
    let defaults = settings::initial_user_settings_content();
    cx.update_global(|store: &mut SettingsStore, cx| {
        store.set_user_settings(&defaults, cx).result().log_err();
    });
}

fn show_reset_notice(backup: Option<PathBuf>, cx: &mut App) {
    let message: SharedString = match &backup {
        Some(path) => tr!(
            "Settings reset to defaults. Backup: {path}",
            path = path.display()
        )
        .into(),
        None => t("Settings reset to defaults.").into(),
    };
    show_app_notification(NotificationId::unique::<ResetAllSettingsNotice>(), cx, {
        move |cx| {
            let backup = backup.clone();
            cx.new(|cx| {
                let notice = MessageNotification::new(message.clone(), cx);
                let Some(backup) = backup else {
                    return notice;
                };
                notice
                    .primary_message(t("Open Backup"))
                    .primary_icon(IconName::File)
                    .primary_on_click(move |_, cx| {
                        let app_state = workspace::AppState::global(cx);
                        workspace::open_paths(
                            std::slice::from_ref(&backup),
                            app_state,
                            workspace::OpenOptions::default(),
                            cx,
                        )
                        .detach_and_log_err(cx);
                        cx.emit(DismissEvent);
                    })
            })
        }
    });
}

fn show_reset_failure(error: &anyhow::Error, cx: &mut App) {
    log::error!("Failed to reset settings: {error:#}");
    let message = tr!(
        "Settings were not reset: {error}",
        error = format!("{:#}", error)
    );
    show_app_notification(NotificationId::unique::<ResetAllSettingsNotice>(), cx, {
        move |cx| cx.new(|cx| ErrorMessagePrompt::new(message.clone(), cx))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use serde_json::json;
    use std::{cell::RefCell, rc::Rc};

    const SETTINGS: &str = "/config/settings.json";
    const OLD_CONTENT: &str = r#"{ "ui_font_size": 22, "secret": "hunter2" }"#;

    fn moment(second: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 12, 2)
            .and_then(|date| date.and_hms_opt(20, 39, second))
            .expect("valid test timestamp")
    }

    fn backup_names(fs: &FakeFs) -> Vec<String> {
        let mut names = fs
            .paths(false)
            .into_iter()
            .filter_map(|path| {
                let name = path.file_name()?.to_str()?.to_string();
                (path.parent()? == Path::new(util::path!("/config"))
                    && name.starts_with("settings.backup-"))
                .then_some(name)
            })
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    async fn fake_fs_with_settings(cx: &mut TestAppContext) -> Arc<FakeFs> {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/config", json!({})).await;
        fs.insert_file(SETTINGS, OLD_CONTENT.as_bytes().to_vec())
            .await;
        fs
    }

    #[gpui::test]
    async fn reset_writes_backup_with_old_content_then_defaults(cx: &mut TestAppContext) {
        let fs = fake_fs_with_settings(cx).await;
        let backup = reset_user_settings(fs.clone(), Path::new(SETTINGS), moment(1))
            .await
            .expect("reset succeeds")
            .expect("a backup is reported");

        assert_eq!(
            backup,
            PathBuf::from("/config/settings.backup-20261202-203901.json")
        );
        assert_eq!(
            fs.load(&backup).await.expect("backup readable"),
            OLD_CONTENT
        );
        assert_eq!(
            fs.load(Path::new(SETTINGS))
                .await
                .expect("settings readable"),
            settings::initial_user_settings_content()
        );
    }

    #[gpui::test]
    async fn failed_backup_leaves_settings_untouched(cx: &mut TestAppContext) {
        let fs = fake_fs_with_settings(cx).await;
        fs.create_dir(Path::new("/config/settings.backup-20261202-203901.json"))
            .await
            .expect("directory squatting on the backup name");

        let outcome = reset_user_settings(fs.clone(), Path::new(SETTINGS), moment(1)).await;

        assert!(outcome.is_err(), "a failed backup must fail the reset");
        assert_eq!(
            fs.load(Path::new(SETTINGS))
                .await
                .expect("settings readable"),
            OLD_CONTENT
        );
    }

    // The fake file system cannot fail a write, so this one is real: the
    // settings file links into a directory the reset may read but not write.
    #[cfg(unix)]
    #[gpui::test]
    async fn a_write_that_fails_leaves_no_backup_and_deletes_no_other(cx: &mut TestAppContext) {
        use std::os::unix::fs::PermissionsExt as _;

        cx.executor().allow_parking();
        let root = tempfile::tempdir().expect("temporary directory");
        let config = root.path().join("config");
        let locked = root.path().join("locked");
        std::fs::create_dir(&config).expect("config directory");
        std::fs::create_dir(&locked).expect("locked directory");
        let real_settings = locked.join("settings.json");
        std::fs::write(&real_settings, OLD_CONTENT).expect("settings written");
        let settings_path = config.join("settings.json");
        std::os::unix::fs::symlink(&real_settings, &settings_path).expect("settings link");
        let older_backup = config.join("settings.backup-20261101-090000.json");
        std::fs::write(&older_backup, "{}").expect("older backup written");
        for day in 2..=10 {
            std::fs::write(
                config.join(format!("settings.backup-202611{day:02}-090000.json")),
                "{}",
            )
            .expect("older backup written");
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555))
            .expect("directory made read-only");

        let fs: Arc<dyn Fs> = Arc::new(fs::RealFs::new(None, cx.executor()));
        let outcome = reset_user_settings(fs, &settings_path, moment(1)).await;

        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755))
            .expect("directory made writable again for cleanup");
        assert!(outcome.is_err(), "a failed write must fail the reset");
        assert_eq!(
            std::fs::read_to_string(&real_settings).expect("settings readable"),
            OLD_CONTENT
        );
        let mut backups = std::fs::read_dir(&config)
            .expect("config listed")
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.starts_with(BACKUP_PREFIX))
            .collect::<Vec<_>>();
        backups.sort();
        assert_eq!(
            backups.len(),
            10,
            "nothing changed, so the copy just made is gone: {backups:?}"
        );
        assert!(
            older_backup.exists(),
            "an older backup is not deleted to make room for a reset that did not happen"
        );
    }

    #[gpui::test]
    async fn keeps_only_the_newest_backups(cx: &mut TestAppContext) {
        let fs = fake_fs_with_settings(cx).await;
        for day in 1..=11 {
            fs.insert_file(
                format!("/config/settings.backup-202611{day:02}-000000.json"),
                b"{}".to_vec(),
            )
            .await;
        }
        fs.insert_file("/config/settings_backup.json", b"{}".to_vec())
            .await;
        fs.insert_file("/config/settings.backup-notes.json", b"{}".to_vec())
            .await;

        reset_user_settings(fs.clone(), Path::new(SETTINGS), moment(1))
            .await
            .expect("reset succeeds");

        let names = backup_names(&fs);
        assert_eq!(
            names.len(),
            BACKUPS_KEPT + 1,
            "ten dated backups plus the unrelated note"
        );
        assert!(names.contains(&"settings.backup-20261202-203901.json".to_string()));
        assert!(!names.contains(&"settings.backup-20261101-000000.json".to_string()));
        assert!(!names.contains(&"settings.backup-20261102-000000.json".to_string()));
        assert!(names.contains(&"settings.backup-20261103-000000.json".to_string()));
        assert!(names.contains(&"settings.backup-notes.json".to_string()));
        assert!(fs.is_file(Path::new("/config/settings_backup.json")).await);
    }

    #[gpui::test]
    async fn missing_settings_file_gets_defaults_and_no_backup(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/config", json!({})).await;

        let outcome = reset_user_settings(fs.clone(), Path::new(SETTINGS), moment(1))
            .await
            .expect("reset succeeds");

        assert_eq!(outcome, None);
        assert!(backup_names(&fs).is_empty());
        assert_eq!(
            fs.load(Path::new(SETTINGS))
                .await
                .expect("settings readable"),
            settings::initial_user_settings_content()
        );
    }

    #[gpui::test]
    async fn two_resets_in_one_second_keep_both_backups(cx: &mut TestAppContext) {
        let fs = fake_fs_with_settings(cx).await;
        let first = reset_user_settings(fs.clone(), Path::new(SETTINGS), moment(1))
            .await
            .expect("first reset")
            .expect("first backup");
        fs.insert_file(SETTINGS, br#"{ "ui_font_size": 30 }"#.to_vec())
            .await;
        let second = reset_user_settings(fs.clone(), Path::new(SETTINGS), moment(1))
            .await
            .expect("second reset")
            .expect("second backup");

        assert_ne!(first, second);
        assert_eq!(fs.load(&first).await.expect("first readable"), OLD_CONTENT);
        assert_eq!(
            fs.load(&second).await.expect("second readable"),
            r#"{ "ui_font_size": 30 }"#
        );
    }

    #[gpui::test]
    async fn suffixed_backups_sort_numerically(cx: &mut TestAppContext) {
        let fs = fake_fs_with_settings(cx).await;
        for suffix in ["", "-2", "-10"] {
            fs.insert_file(
                format!("/config/settings.backup-20261202-203901{suffix}.json"),
                suffix.as_bytes().to_vec(),
            )
            .await;
        }
        for day in 1..=8 {
            fs.insert_file(
                format!("/config/settings.backup-202611{day:02}-000000.json"),
                b"{}".to_vec(),
            )
            .await;
        }

        reset_user_settings(fs.clone(), Path::new(SETTINGS), moment(5))
            .await
            .expect("reset succeeds");

        let names = backup_names(&fs);
        assert_eq!(names.len(), BACKUPS_KEPT);
        assert!(names.contains(&"settings.backup-20261202-203901-10.json".to_string()));
        assert!(!names.contains(&"settings.backup-20261101-000000.json".to_string()));
    }

    #[gpui::test]
    async fn answering_cancel_changes_nothing(cx: &mut TestAppContext) {
        cx.update(settings::init);
        let fs = fake_fs_with_settings(cx).await;
        let window = cx.add_empty_window();

        window.update(|window, cx| {
            confirm_and_reset_all_settings(fs.clone(), PathBuf::from(SETTINGS), window, cx);
        });
        assert!(window.has_pending_prompt());
        window.simulate_prompt_answer(CANCEL_BUTTON);
        window.run_until_parked();

        assert_eq!(
            fs.load(Path::new(SETTINGS))
                .await
                .expect("settings readable"),
            OLD_CONTENT
        );
        assert!(backup_names(&fs).is_empty());
    }

    #[gpui::test]
    async fn a_new_backup_survives_pruning_even_when_every_other_one_is_newer(
        cx: &mut TestAppContext,
    ) {
        let fs = fake_fs_with_settings(cx).await;
        for day in 1..=BACKUPS_KEPT {
            fs.insert_file(
                format!("/config/settings.backup-202701{day:02}-000000.json"),
                b"{}".to_vec(),
            )
            .await;
        }

        let backup = reset_user_settings(fs.clone(), Path::new(SETTINGS), moment(1))
            .await
            .expect("reset succeeds")
            .expect("a backup is reported");

        assert_eq!(
            fs.load(&backup).await.expect("the new backup is kept"),
            OLD_CONTENT,
            "it holds the only copy of the settings the reset replaced"
        );
        let names = backup_names(&fs);
        assert_eq!(
            names.len(),
            BACKUPS_KEPT,
            "the new one counts toward the limit"
        );
        assert!(
            !names.contains(&"settings.backup-20270101-000000.json".to_string()),
            "the oldest of the others goes instead"
        );
        assert!(names.contains(&"settings.backup-20270102-000000.json".to_string()));
    }

    #[gpui::test(iterations = 20)]
    async fn an_edit_queued_before_the_reset_does_not_come_back_over_it(cx: &mut TestAppContext) {
        cx.update(settings::init);
        let settings_path = paths::settings_file().clone();
        let directory = settings_path.parent().expect("a parent directory");
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(directory, json!({})).await;
        fs.insert_file(&settings_path, OLD_CONTENT.as_bytes().to_vec())
            .await;
        let window = cx.add_empty_window();

        window.update(|window, cx| {
            cx.global::<SettingsStore>()
                .update_settings_file(fs.clone(), |content, _| {
                    content.vim_mode = Some(true);
                });
            confirm_and_reset_all_settings(fs.clone(), settings_path.clone(), window, cx);
        });
        window.simulate_prompt_answer(RESET_BUTTON);
        window.run_until_parked();

        assert_eq!(
            fs.load(&settings_path).await.expect("settings readable"),
            settings::initial_user_settings_content(),
            "the file ends on the defaults, whichever write was slower"
        );
        let backups = fs
            .paths(false)
            .into_iter()
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(BACKUP_PREFIX))
            })
            .collect::<Vec<_>>();
        assert_eq!(backups.len(), 1);
        assert!(
            fs.load(&backups[0])
                .await
                .expect("backup readable")
                .contains("vim_mode"),
            "the edit that was already queued is in the copy that was kept"
        );
    }

    #[gpui::test(iterations = 20)]
    async fn two_resets_confirmed_together_keep_two_backups(cx: &mut TestAppContext) {
        cx.update(settings::init);
        let fs = fake_fs_with_settings(cx).await;
        let window = cx.add_empty_window();

        window.update(|window, cx| {
            confirm_and_reset_all_settings(fs.clone(), PathBuf::from(SETTINGS), window, cx);
            confirm_and_reset_all_settings(fs.clone(), PathBuf::from(SETTINGS), window, cx);
        });
        window.simulate_prompt_answer(RESET_BUTTON);
        window.simulate_prompt_answer(RESET_BUTTON);
        window.run_until_parked();

        let names = backup_names(&fs);
        assert_eq!(names.len(), 2, "{names:?}");
        let mut contents = Vec::new();
        for name in &names {
            contents.push(
                fs.load(&Path::new("/config").join(name))
                    .await
                    .expect("backup readable"),
            );
        }
        assert!(
            contents.iter().any(|content| content == OLD_CONTENT),
            "the user's own settings are still in one of the copies"
        );
    }

    #[gpui::test]
    async fn the_prompt_does_not_make_reset_the_default_button(cx: &mut TestAppContext) {
        cx.update(settings::init);
        let fs = fake_fs_with_settings(cx).await;
        let shown = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            cx.set_prompt_builder({
                let shown = shown.clone();
                move |level, message, detail, buttons, handle, window, cx| {
                    *shown.borrow_mut() = buttons.to_vec();
                    gpui::fallback_prompt_renderer(
                        level, message, detail, buttons, handle, window, cx,
                    )
                }
            });
        });
        let window = cx.add_empty_window();

        window.update(|window, cx| {
            confirm_and_reset_all_settings(fs.clone(), PathBuf::from(SETTINGS), window, cx);
        });

        let buttons = shown.borrow().clone();
        assert_eq!(buttons.len(), 2, "{buttons:?}");
        assert!(
            buttons[0].is_cancel() && buttons[0].label() == CANCEL_BUTTON,
            "the first button is the one Return picks, so it is Cancel: {buttons:?}"
        );
        assert!(
            !buttons[1].is_cancel() && buttons[1].label() == RESET_BUTTON,
            "{buttons:?}"
        );
    }

    #[gpui::test]
    async fn the_prompt_states_how_many_backups_are_kept(cx: &mut TestAppContext) {
        cx.update(settings::init);
        let fs = fake_fs_with_settings(cx).await;
        let window = cx.add_empty_window();

        window.update(|window, cx| {
            confirm_and_reset_all_settings(fs.clone(), PathBuf::from(SETTINGS), window, cx);
        });

        let (_, detail) = window.pending_prompt().expect("the prompt is showing");
        assert!(
            detail.contains(&format!("at most {BACKUPS_KEPT} copies")),
            "{detail}"
        );
    }

    #[gpui::test]
    async fn answering_reset_backs_up_and_applies_defaults(cx: &mut TestAppContext) {
        cx.update(settings::init);
        let fs = fake_fs_with_settings(cx).await;
        let window = cx.add_empty_window();

        window.update(|window, cx| {
            confirm_and_reset_all_settings(fs.clone(), PathBuf::from(SETTINGS), window, cx);
        });
        window.simulate_prompt_answer(RESET_BUTTON);
        window.run_until_parked();

        let names = backup_names(&fs);
        assert_eq!(names.len(), 1);
        assert_eq!(
            fs.load(&Path::new("/config").join(&names[0]))
                .await
                .expect("backup readable"),
            OLD_CONTENT
        );
        assert_eq!(
            fs.load(Path::new(SETTINGS))
                .await
                .expect("settings readable"),
            settings::initial_user_settings_content()
        );
    }
}
