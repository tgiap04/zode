//! The switch of each kind of notification, the sound, and the Dock badge.
//! Nothing here makes a noise: the player is replaced by one that records.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use agent_ui::{AgentView, SessionIntent, SessionOrigin, TurnEvent};
use gpui::{
    AppContext as _, Entity, EntityId, Focusable as _, TestAppContext, UpdateGlobal as _,
    VisualTestContext,
};
use settings::{AgentFinishedNotificationContent, SettingsStore};
use workspace::Workspace;
use zode_actions::agent::AgentViewMode;

use crate::agent_notify_settings::NotificationSound;
use crate::agent_notify_tests::{notifier, open_tab};

const QUIET: Duration = Duration::from_millis(12_000);
const CONFIRMATION: Duration = Duration::from_secs(3);
const TITLE: &str = "Claude Code";

fn configure(
    cx: &mut VisualTestContext,
    change: impl FnOnce(&mut AgentFinishedNotificationContent),
) {
    cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                change(content.agent_finished_notification.get_or_insert_default());
            });
        });
    });
    cx.run_until_parked();
}

/// The three events a tab can notify, one after the other, and the bodies
/// posted for them.
fn all_three_events(cx: &mut VisualTestContext, id: EntityId) -> Vec<String> {
    let notifier = notifier(cx);
    notifier.update(cx, |n, cx| {
        n.on_turn(id, TurnEvent::Ended, true, TITLE.into(), cx)
    });
    cx.executor().advance_clock(CONFIRMATION);
    cx.run_until_parked();
    notifier.update(cx, |n, cx| {
        n.on_turn(id, TurnEvent::ApprovalNeeded, true, TITLE.into(), cx)
    });
    notifier.update(cx, |n, cx| n.fire_exit(id, &TITLE.into(), cx));
    cx.run_until_parked();
    cx.posted_notifications()
        .iter()
        .map(|notification| notification.body.to_string())
        .collect()
}

#[gpui::test]
async fn every_kind_notifies_for_settings_written_before_the_switches(cx: &mut TestAppContext) {
    let (_workspace, id, cx) = open_tab(cx).await;
    configure(cx, |content| content.enabled = Some(true));
    assert_eq!(
        all_three_events(cx, id),
        [
            "Finished answering",
            "Waiting for your answer",
            "Session ended"
        ]
    );
    assert!(cx.silent_notifications().is_empty());
}

#[gpui::test]
async fn a_file_written_before_with_everything_off_stays_off(cx: &mut TestAppContext) {
    let (_workspace, id, cx) = open_tab(cx).await;
    cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.set_user_settings(
                r#"{ "agent_finished_notification": { "enabled": false } }"#,
                cx,
            )
        })
    })
    .result()
    .expect("an old settings file still parses");
    assert_eq!(all_three_events(cx, id), Vec::<String>::new());
}

#[test]
fn the_sound_setting_is_a_word_or_a_path() {
    let parse = |sound: &str| NotificationSound::from_setting(sound, 3.0);
    assert_eq!(parse("default"), NotificationSound::SystemDefault);
    assert_eq!(parse(""), NotificationSound::SystemDefault);
    assert_eq!(parse("none"), NotificationSound::Silent);
    assert_eq!(
        parse("/sounds/chime.wav"),
        NotificationSound::File {
            path: PathBuf::from("/sounds/chime.wav"),
            volume: 1.0
        }
    );
    assert!(matches!(
        parse("~/chime.wav"),
        NotificationSound::File { path, .. } if !path.starts_with("~")
    ));
    assert!(matches!(
        NotificationSound::from_setting("/chime.wav", f32::NAN),
        NotificationSound::File { volume, .. } if volume == 1.0
    ));
}

#[gpui::test]
async fn finished_off_leaves_the_other_two(cx: &mut TestAppContext) {
    let (_workspace, id, cx) = open_tab(cx).await;
    configure(cx, |content| content.finished = Some(false));
    assert_eq!(
        all_three_events(cx, id),
        ["Waiting for your answer", "Session ended"]
    );
}

#[gpui::test]
async fn needs_you_off_leaves_the_other_two(cx: &mut TestAppContext) {
    let (_workspace, id, cx) = open_tab(cx).await;
    configure(cx, |content| content.needs_you = Some(false));
    assert_eq!(
        all_three_events(cx, id),
        ["Finished answering", "Session ended"]
    );
}

#[gpui::test]
async fn cli_ended_off_leaves_the_other_two(cx: &mut TestAppContext) {
    let (_workspace, id, cx) = open_tab(cx).await;
    configure(cx, |content| content.cli_ended = Some(false));
    assert_eq!(
        all_three_events(cx, id),
        ["Finished answering", "Waiting for your answer"]
    );
}

#[gpui::test]
async fn a_quiet_tab_does_not_notify_with_finished_off(cx: &mut TestAppContext) {
    let (_workspace, id, cx) = open_tab(cx).await;
    configure(cx, |content| content.finished = Some(false));
    let notifier = notifier(cx);
    notifier.update(cx, |n, cx| {
        n.on_activity(id, false, false, TITLE.into(), cx)
    });
    cx.executor().advance_clock(QUIET);
    cx.run_until_parked();
    assert!(cx.posted_notifications().is_empty());
}

type Played = Arc<Mutex<Vec<(usize, f32)>>>;

/// Replaces the player with one that records the length and volume of what it
/// was given.
fn record_sounds(cx: &mut VisualTestContext) -> Played {
    let played = Played::default();
    let recorded = played.clone();
    notifier(cx).update(cx, |n, _| {
        n.play_sound = Arc::new(move |data, volume| {
            recorded
                .lock()
                .expect("no test panics while holding this")
                .push((data.len(), volume));
        });
    });
    played
}

fn post_exit(cx: &mut VisualTestContext, id: EntityId) {
    notifier(cx).update(cx, |n, cx| n.fire_exit(id, &TITLE.into(), cx));
    cx.run_until_parked();
}

fn sound_file(contents: &[u8]) -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("chime.wav");
    std::fs::write(&path, contents).expect("writing the sound file");
    (directory, path)
}

#[gpui::test]
async fn sound_none_posts_silently(cx: &mut TestAppContext) {
    let (_workspace, id, cx) = open_tab(cx).await;
    configure(cx, |content| content.sound = Some("none".into()));
    let played = record_sounds(cx);
    post_exit(cx, id);
    assert_eq!(cx.posted_notifications().len(), 1);
    assert_eq!(cx.silent_notifications(), [format!("{id}-exit")]);
    assert!(played.lock().expect("unpoisoned").is_empty());
}

#[gpui::test]
async fn a_sound_file_is_played_in_place_of_the_system_sound(cx: &mut TestAppContext) {
    let (_workspace, id, cx) = open_tab(cx).await;
    let wav = crate::agent_notify_sound::tests::silent_wav();
    let (_directory, path) = sound_file(&wav);
    configure(cx, |content| {
        content.sound = Some(path.to_string_lossy().into_owned());
        content.volume = Some(0.25);
    });
    let played = record_sounds(cx);
    post_exit(cx, id);
    assert_eq!(cx.silent_notifications(), [format!("{id}-exit")]);
    assert_eq!(*played.lock().expect("unpoisoned"), [(wav.len(), 0.25)]);
}

#[gpui::test]
async fn a_bad_sound_file_falls_back_to_the_default_and_is_reported_once(cx: &mut TestAppContext) {
    let (_workspace, id, cx) = open_tab(cx).await;
    let (_directory, path) = sound_file(b"not a sound");
    configure(cx, |content| {
        content.sound = Some(path.to_string_lossy().into_owned());
    });
    let played = record_sounds(cx);
    let notifier = notifier(cx);

    post_exit(cx, id);
    assert!(notifier.update(cx, |n, _| !n.note_sound_failure(&path)));
    post_exit(cx, id);

    assert_eq!(cx.posted_notifications().len(), 2);
    assert!(cx.silent_notifications().is_empty());
    assert!(played.lock().expect("unpoisoned").is_empty());
}

fn tracked_tab(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<AgentView> {
    let view = workspace.update_in(cx, |workspace, window, cx| {
        let project = workspace.project().clone();
        let handle = workspace.weak_handle();
        let view = cx.new(|cx| {
            AgentView::test_new(
                project::AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()),
                AgentViewMode::Terminal,
                project,
                handle,
                SessionOrigin::new(SessionIntent::Tracked("session".into()), None),
                cx,
            )
        });
        view.update(cx, |view, cx| view.watch_attention_for_tests(window, cx));
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, false, window, cx);
        view
    });
    cx.run_until_parked();
    view
}

fn approval(view: &Entity<AgentView>, asking: bool, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| view.simulate_approval(asking, cx));
    cx.run_until_parked();
}

#[gpui::test]
async fn the_badge_counts_the_tabs_waiting_and_clears_as_they_are_seen(cx: &mut TestAppContext) {
    let (workspace, _id, cx) = open_tab(cx).await;
    let first = tracked_tab(&workspace, cx);
    let second = tracked_tab(&workspace, cx);
    assert_eq!(cx.dock_badge(), 0);

    first.update(cx, |view, cx| {
        view.simulate_turn_events(&[TurnEvent::Ended], cx)
    });
    cx.run_until_parked();
    assert_eq!(cx.dock_badge(), 1);
    approval(&second, true, cx);
    assert_eq!(cx.dock_badge(), 2);

    first.update_in(cx, |view, window, cx| {
        let handle = view.focus_handle(cx);
        window.activate_window();
        window.focus(&handle, cx);
    });
    cx.run_until_parked();
    assert_eq!(cx.dock_badge(), 1);

    approval(&second, false, cx);
    assert_eq!(cx.dock_badge(), 0);
}

#[gpui::test]
async fn the_badge_follows_its_settings_and_a_closed_tab(cx: &mut TestAppContext) {
    let (workspace, _id, cx) = open_tab(cx).await;
    let view = tracked_tab(&workspace, cx);
    approval(&view, true, cx);
    assert_eq!(cx.dock_badge(), 1);

    configure(cx, |content| content.dock_badge = Some(false));
    assert_eq!(cx.dock_badge(), 0);
    configure(cx, |content| content.dock_badge = Some(true));
    assert_eq!(cx.dock_badge(), 1);
    configure(cx, |content| content.enabled = Some(false));
    assert_eq!(cx.dock_badge(), 0);
    configure(cx, |content| content.enabled = Some(true));
    assert_eq!(cx.dock_badge(), 1);

    let id = view.entity_id();
    drop(view);
    let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
    pane.update_in(cx, |pane, window, cx| {
        pane.remove_item(id, false, false, window, cx)
    });
    cx.run_until_parked();
    cx.update(|_, _| {});
    assert_eq!(cx.dock_badge(), 0);
}
