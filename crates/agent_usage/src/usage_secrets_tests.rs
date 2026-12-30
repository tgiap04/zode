use gpui::{Task, TestAppContext};

use super::*;
use crate::usage_test_keychain::{Hang, MemoryKeychain};

/// How the entry that checks the parts is named.
const HEAD: &str = "/head";

/// A cookie that begins `_token=` and then `filler`, `length` bytes in all.
fn cookie(filler: char, length: usize) -> String {
    "_token="
        .chars()
        .chain(std::iter::repeat(filler))
        .take(length)
        .collect()
}

async fn save(value: &str, cx: &mut TestAppContext) -> Result<()> {
    let value = value.to_string();
    cx.spawn(|cx| async move { write("minimax", COOKIE, &value, &cx).await })
        .await
}

async fn remove(cx: &mut TestAppContext) -> Result<()> {
    cx.spawn(|cx| async move { delete("minimax", COOKIE, &cx).await })
        .await
}

/// What a read gives, `Err` where the saved cookie cannot be had.
async fn saved(cx: &mut TestAppContext) -> Result<Option<String>, String> {
    cx.spawn(|cx| async move { answered(read("minimax", COOKIE, &cx).await) })
        .await
}

fn answered(read: Result<Option<Secret>>) -> Result<Option<String>, String> {
    read.map(|value| value.map(|value| value.to_string()))
        .map_err(|error| format!("{error:#}"))
}

/// Drops what is held in memory, as closing Zode would.
fn restart(cx: &mut TestAppContext) {
    cx.update(forget_held);
}

fn press(cx: &mut TestAppContext) {
    cx.update(|cx| ask_again(None, cx));
}

fn presence(cx: &mut TestAppContext) -> SecretState {
    cx.update(|cx| state("minimax", COOKIE, cx)).unwrap()
}

#[gpui::test]
async fn a_saved_secret_comes_back_and_only_to_its_own_agent_and_name(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    let cx = cx.to_async();

    write("deepseek", API_KEY, "sk-made-up", &cx).await.unwrap();

    let urls = keychain.urls();
    assert!(
        urls.iter()
            .all(|url| url.starts_with("zode-agent-usage://deepseek/api-key")),
        "{urls:?}"
    );
    let saved = read("deepseek", API_KEY, &cx).await.unwrap();
    assert_eq!(saved.as_deref().map(String::as_str), Some("sk-made-up"));
    assert!(read("zcode", API_KEY, &cx).await.unwrap().is_none());
    assert!(read("deepseek", COOKIE, &cx).await.unwrap().is_none());
}

/// A machine with no usable keyring must show nothing to somebody who saved
/// nothing.
#[gpui::test]
async fn what_was_never_saved_is_absent_and_the_keychain_is_not_opened(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    keychain
        .locked
        .store(true, std::sync::atomic::Ordering::SeqCst);

    assert_eq!(saved(cx).await, Ok(None));
    assert_eq!(keychain.reads(), 0);
    assert_eq!(presence(cx), SecretState::NotSaved);
}

#[gpui::test]
async fn a_value_is_read_from_the_keychain_once_and_then_held(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    save("_token=made-up", cx).await.unwrap();
    let after_saving = keychain.reads();

    assert_eq!(saved(cx).await, Ok(Some("_token=made-up".into())));
    assert_eq!(
        keychain.reads(),
        after_saving,
        "what was just saved is held"
    );

    restart(cx);
    assert_eq!(saved(cx).await, Ok(Some("_token=made-up".into())));
    let after_reading = keychain.reads();
    assert!(after_reading > after_saving);
    assert_eq!(saved(cx).await, Ok(Some("_token=made-up".into())));
    assert_eq!(keychain.reads(), after_reading);
}

#[gpui::test]
async fn deleting_can_be_repeated_and_leaves_nothing(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    save("_token=made-up", cx).await.unwrap();
    assert_eq!(presence(cx), SecretState::Saved);

    remove(cx).await.unwrap();
    remove(cx).await.unwrap();

    assert_eq!(saved(cx).await, Ok(None));
    assert_eq!(keychain.urls(), Vec::<String>::new());
    assert_eq!(presence(cx), SecretState::NotSaved);
}

/// A browser's cookie header can be longer than one Windows entry holds.
#[gpui::test]
async fn a_long_secret_is_kept_in_parts_and_a_shorter_one_leaves_none_behind(
    cx: &mut TestAppContext,
) {
    let keychain = MemoryKeychain::install(cx);
    for length in [2047, 2048, 2049, 4096, 7000, 32 * 1024] {
        let long = cookie('a', length);
        save(&long, cx).await.unwrap();
        restart(cx);

        assert!(keychain.largest_item() <= 2560, "{length}");
        assert_eq!(saved(cx).await, Ok(Some(long)), "{length}");
    }

    save("_token=short", cx).await.unwrap();
    assert_eq!(keychain.urls().len(), 2, "one part and what names it");

    remove(cx).await.unwrap();
    assert_eq!(keychain.urls(), Vec::<String>::new());

    let too_long = save(&cookie('a', 32 * 1024 + 1), cx).await;
    assert!(too_long.is_err());
    assert_eq!(keychain.urls(), Vec::<String>::new());
}

/// macOS answers a cancelled prompt as if there were no entry.
#[gpui::test]
async fn a_noted_secret_that_is_not_given_is_a_failure_and_is_asked_for_once(
    cx: &mut TestAppContext,
) {
    for cancelled in [true, false] {
        let keychain = MemoryKeychain::install(cx);
        save("_token=made-up", cx).await.unwrap();
        restart(cx);
        let flag = |value| {
            let flag = if cancelled {
                &keychain.unanswered
            } else {
                &keychain.locked
            };
            flag.store(value, std::sync::atomic::Ordering::SeqCst);
        };
        flag(true);

        assert!(saved(cx).await.is_err(), "cancelled: {cancelled}");
        let asked = keychain.reads();
        assert!(saved(cx).await.is_err());
        assert!(saved(cx).await.is_err());
        assert_eq!(keychain.reads(), asked, "a poll asks nothing again");

        flag(false);
        assert!(saved(cx).await.is_err(), "not before a person presses");
        press(cx);
        assert_eq!(saved(cx).await, Ok(Some("_token=made-up".into())));
    }
}

#[gpui::test]
async fn saving_again_ends_the_wait_a_refusal_began(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    save("_token=made-up", cx).await.unwrap();
    restart(cx);
    keychain
        .locked
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(saved(cx).await.is_err());

    // Refused too, but a person asked: the next read may ask once more.
    assert!(save("_token=other", cx).await.is_err());
    keychain
        .locked
        .store(false, std::sync::atomic::Ordering::SeqCst);

    assert_eq!(saved(cx).await, Ok(Some("_token=made-up".into())));
}

#[gpui::test]
async fn a_part_that_is_missing_or_changed_is_refused_and_never_sent(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    let long = cookie('a', 5000);
    for tampered in [None, Some(cookie('b', 2048))] {
        for part in ["/1", "/2", "/3"] {
            save(&long, cx).await.unwrap();
            restart(cx);
            keychain.tamper(part, tampered.as_deref().map(str::as_bytes));

            assert!(saved(cx).await.is_err(), "{part}");
            remove(cx).await.unwrap();
        }
    }

    save(&long, cx).await.unwrap();
    restart(cx);
    keychain.tamper(HEAD, Some(b"{\"generation\":"));
    assert!(saved(cx).await.is_err());
    restart(cx);
    keychain.tamper(HEAD, None);
    assert!(saved(cx).await.is_err(), "noted, and gone");
}

#[gpui::test]
async fn a_read_during_a_save_waits_and_gets_the_whole_of_the_new_one(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    save(&cookie('a', 5000), cx).await.unwrap();
    restart(cx);
    let release = keychain.pause_write("/2");
    let new = cookie('b', 5000);
    let saving: Task<Result<()>> = {
        let new = new.clone();
        cx.spawn(|cx| async move { write("minimax", COOKIE, &new, &cx).await })
    };
    cx.run_until_parked();
    let reading: Task<_> =
        cx.spawn(|cx| async move { answered(read("minimax", COOKIE, &cx).await) });
    cx.run_until_parked();

    release.send(()).ok();

    saving.await.unwrap();
    assert_eq!(reading.await, Ok(Some(new)));
}

#[gpui::test]
async fn two_saves_at_once_leave_the_later_one_whole(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    let release = keychain.pause_write("/2");
    let spawn_save = |value: String, cx: &mut TestAppContext| -> Task<Result<()>> {
        cx.spawn(|cx| async move { write("minimax", COOKIE, &value, &cx).await })
    };
    let first = spawn_save(cookie('a', 5000), cx);
    cx.run_until_parked();
    let second = spawn_save(cookie('b', 3000), cx);
    cx.run_until_parked();

    release.send(()).ok();
    first.await.unwrap();
    second.await.unwrap();
    restart(cx);

    assert_eq!(saved(cx).await, Ok(Some(cookie('b', 3000))));
    assert_eq!(keychain.urls().len(), 3, "two parts and what names them");
}

#[gpui::test]
async fn a_save_that_is_refused_leaves_the_old_value_working(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    let old = cookie('a', 5000);
    save(&old, cx).await.unwrap();
    let entries = keychain.urls();

    for refused in ["/1", "/3", HEAD] {
        keychain.refuse_writes(Some(refused));
        let failed = save(&cookie('b', 5000), cx).await.unwrap_err();
        keychain.refuse_writes(None);

        assert!(!format!("{failed:?}").contains("bbbb"), "{failed:?}");
        assert_eq!(keychain.urls(), entries, "nothing of the new one is left");
        assert_eq!(saved(cx).await, Ok(Some(old.clone())), "{refused}");
        restart(cx);
        assert_eq!(saved(cx).await, Ok(Some(old.clone())), "{refused}");
    }
}

#[gpui::test]
async fn a_first_save_that_is_refused_leaves_nothing_saved(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    keychain.refuse_writes(Some(HEAD));

    assert!(save("_token=made-up", cx).await.is_err());

    assert_eq!(keychain.urls(), Vec::<String>::new());
    assert_eq!(saved(cx).await, Ok(None));
    assert_eq!(presence(cx), SecretState::NotSaved);
}

#[gpui::test]
async fn a_delete_that_is_refused_says_so_and_leaves_nothing_usable(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    for refused in [HEAD, "/1", "/2"] {
        save(&cookie('a', 5000), cx).await.unwrap();
        keychain.refuse_deletes(Some(refused));

        let failed = remove(cx).await.unwrap_err();

        assert!(
            failed.to_string().contains("could not be deleted"),
            "{failed}"
        );
        assert_eq!(saved(cx).await, Ok(None), "{refused}");
        restart(cx);
        assert_eq!(saved(cx).await, Ok(None), "{refused}");
        assert_eq!(presence(cx), SecretState::NotRemoved);

        keychain.refuse_deletes(None);
        remove(cx).await.unwrap();
        assert_eq!(presence(cx), SecretState::NotSaved);
        assert_eq!(keychain.urls(), Vec::<String>::new(), "{refused}");
    }
}

#[gpui::test]
async fn the_note_names_the_agent_and_the_secret_and_nothing_else(cx: &mut TestAppContext) {
    MemoryKeychain::install(cx);
    save("_token=made-up-secret", cx).await.unwrap();

    let notes: Vec<(String, String)> = cx.update(|cx| {
        db::kvp::KeyValueStore::global(cx)
            .select::<(String, String)>("SELECT key, value FROM kv_store")
            .unwrap()()
        .unwrap()
    });

    let [(key, note)] = notes.as_slice() else {
        panic!("one note: {}", notes.len());
    };
    assert_eq!(key, "agent-usage-secret/minimax/cookie");
    let note: serde_json::Value = serde_json::from_str(note).unwrap();
    let generation = note["current"]["generation"].as_str().unwrap();
    assert_eq!(generation.len(), 32, "a random name");
    assert_eq!(
        note,
        serde_json::json!({"current": {"generation": generation, "count": 1}, "stale": []}),
        "no value, and nothing made from one"
    );
}

/// The write that swaps the new value in is the one that fails here.
#[gpui::test]
async fn a_swap_that_cannot_be_noted_leaves_nothing_of_the_new_value(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    cx.update(|cx| {
        let store = db::kvp::KeyValueStore::global(cx);
        smol::block_on(store.write(|connection| {
            connection
                .exec(
                    "CREATE TRIGGER refuse_swaps BEFORE INSERT ON kv_store \
                     WHEN NEW.value LIKE '%\"current\":{%' \
                     BEGIN SELECT RAISE(ABORT, 'no notes'); END",
                )
                .unwrap()()
            .unwrap()
        }));
    });

    assert!(save("_token=made-up", cx).await.is_err());

    assert_eq!(keychain.urls(), Vec::<String>::new());
    assert_eq!(saved(cx).await, Ok(None));
}

#[gpui::test]
async fn a_note_that_cannot_be_written_fails_the_save_and_leaves_nothing(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    cx.update(|cx| {
        let store = db::kvp::KeyValueStore::global(cx);
        smol::block_on(store.write(|connection| {
            connection
                .exec(
                    "CREATE TRIGGER refuse_notes BEFORE INSERT ON kv_store \
                     BEGIN SELECT RAISE(ABORT, 'no notes'); END",
                )
                .unwrap()()
            .unwrap()
        }));
    });

    assert!(save("_token=made-up", cx).await.is_err());

    assert_eq!(keychain.urls(), Vec::<String>::new());
    assert_eq!(saved(cx).await, Ok(None));
}

#[gpui::test]
async fn a_test_that_gave_no_store_reaches_none(cx: &mut TestAppContext) {
    let cx = cx.to_async();

    assert!(read("deepseek", API_KEY, &cx).await.unwrap().is_none());
    assert!(write("deepseek", API_KEY, "sk-made-up", &cx).await.is_err());
    delete("deepseek", API_KEY, &cx).await.unwrap();
}

/// macOS answers a cancelled prompt as if there were no entry. A delete that
/// learnt the parts' names from the store would leave them all behind.
#[gpui::test]
async fn a_delete_needs_no_read_so_a_cancelled_prompt_leaves_nothing(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    save(&cookie('a', 5000), cx).await.unwrap();
    restart(cx);
    keychain
        .unanswered
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let reads = keychain.reads();

    remove(cx).await.unwrap();

    assert_eq!(keychain.urls(), Vec::<String>::new());
    assert_eq!(keychain.reads(), reads);
    assert_eq!(presence(cx), SecretState::NotSaved);
}

/// Saves `value` and cuts the run off at `point`, as closing Zode there would.
async fn save_cut_off(
    keychain: &MemoryKeychain,
    value: String,
    point: Hang,
    ending: &str,
    cx: &mut TestAppContext,
) {
    keychain.hang_at(point, ending);
    let saving: Task<Result<()>> =
        cx.spawn(|cx| async move { write("minimax", COOKIE, &value, &cx).await });
    cx.run_until_parked();
    assert!(keychain.hung(), "{point:?} {ending} was not reached");
    restart(cx);
    drop(saving);
    cx.run_until_parked();
}

#[gpui::test]
async fn a_save_cut_off_at_any_step_leaves_a_whole_value_and_nothing_nobody_can_delete(
    cx: &mut TestAppContext,
) {
    let old = cookie('a', 5000);
    let new = cookie('b', 5000);
    for (point, ending, takes) in [
        (Hang::BeforeWrite, "/1", false),
        (Hang::AfterWrite, "/1", false),
        (Hang::BeforeWrite, HEAD, false),
        (Hang::AfterWrite, HEAD, false),
        // The new one is in use by then, and the old one still to go.
        (Hang::BeforeDelete, "/1", true),
        (Hang::AfterDelete, HEAD, true),
    ] {
        for first in [true, false] {
            // A first save has nothing old to delete.
            if first && matches!(point, Hang::BeforeDelete | Hang::AfterDelete) {
                continue;
            }
            let case = format!("{point:?} {ending}, first save: {first}");
            let keychain = MemoryKeychain::install(cx);
            if !first {
                save(&old, cx).await.unwrap();
            }

            save_cut_off(&keychain, new.clone(), point, ending, cx).await;

            let expected = if takes {
                Some(new.clone())
            } else {
                (!first).then(|| old.clone())
            };
            assert_eq!(saved(cx).await, Ok(expected), "{case}");
            remove(cx).await.unwrap();
            assert_eq!(keychain.urls(), Vec::<String>::new(), "{case}");
            assert_eq!(presence(cx), SecretState::NotSaved, "{case}");
        }
    }
}

/// The next save clears what a cut-off one left.
#[gpui::test]
async fn a_later_save_deletes_what_a_cut_off_one_left(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    save_cut_off(&keychain, cookie('a', 5000), Hang::BeforeWrite, HEAD, cx).await;
    assert_eq!(presence(cx), SecretState::NotRemoved);

    save("_token=short", cx).await.unwrap();

    assert_eq!(keychain.urls().len(), 2, "one part and what checks it");
    assert_eq!(presence(cx), SecretState::Saved);
}

#[gpui::test]
async fn a_delete_cut_off_at_any_step_uses_nothing_and_can_be_done_again(cx: &mut TestAppContext) {
    for (point, ending) in [
        (Hang::BeforeDelete, "/1"),
        (Hang::AfterDelete, "/1"),
        (Hang::BeforeDelete, HEAD),
        (Hang::AfterDelete, HEAD),
    ] {
        let keychain = MemoryKeychain::install(cx);
        save(&cookie('a', 5000), cx).await.unwrap();
        keychain.hang_at(point, ending);
        let deleting: Task<Result<()>> =
            cx.spawn(|cx| async move { delete("minimax", COOKIE, &cx).await });
        cx.run_until_parked();
        assert!(keychain.hung(), "{point:?} {ending}");
        restart(cx);
        drop(deleting);

        assert_eq!(saved(cx).await, Ok(None), "{point:?} {ending}");
        assert_eq!(presence(cx), SecretState::NotRemoved, "{point:?} {ending}");
        remove(cx).await.unwrap();
        assert_eq!(keychain.urls(), Vec::<String>::new(), "{point:?} {ending}");
        assert_eq!(presence(cx), SecretState::NotSaved, "{point:?} {ending}");
    }
}

#[gpui::test]
async fn a_replaced_secret_that_will_not_go_is_told_and_deleted_later(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    save(&cookie('a', 5000), cx).await.unwrap();
    keychain.refuse_deletes(Some("/1"));

    save("_token=new", cx).await.unwrap();

    assert_eq!(saved(cx).await, Ok(Some("_token=new".into())));
    assert_eq!(presence(cx), SecretState::SavedOldKept);
    let refused = remove(cx).await.unwrap_err();
    assert!(
        refused.to_string().contains("could not be deleted"),
        "{refused}"
    );
    assert_eq!(presence(cx), SecretState::NotRemoved);

    keychain.refuse_deletes(None);
    remove(cx).await.unwrap();
    assert_eq!(keychain.urls(), Vec::<String>::new());
    assert_eq!(presence(cx), SecretState::NotSaved);
}

/// Stable and Preview share the system's credential store, and each has its
/// own notes.
#[gpui::test]
async fn two_release_channels_side_by_side_keep_their_own_entries(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    let mut other = db::AppDatabase::test_new();
    let mut change_channel = move |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let running = cx.remove_global::<db::AppDatabase>();
            cx.set_global(std::mem::replace(&mut other, running));
        });
        restart(cx);
    };
    save("_token=stable", cx).await.unwrap();

    change_channel(cx);
    assert_eq!(saved(cx).await, Ok(None));
    save("_token=preview", cx).await.unwrap();

    change_channel(cx);
    assert_eq!(saved(cx).await, Ok(Some("_token=stable".into())));
    remove(cx).await.unwrap();

    change_channel(cx);
    assert_eq!(saved(cx).await, Ok(Some("_token=preview".into())));
    remove(cx).await.unwrap();
    assert_eq!(keychain.urls(), Vec::<String>::new());
}

/// Two processes of one channel share the notes, and each holds its own copy.
#[gpui::test]
async fn a_value_saved_by_another_process_is_read_anew(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    save("_token=first", cx).await.unwrap();
    let mine = cx.update(crate::usage_secret_slots::take_held);

    save("_token=second", cx).await.unwrap();
    cx.update(|cx| cx.set_global(mine));

    assert_eq!(saved(cx).await, Ok(Some("_token=second".into())));
    remove(cx).await.unwrap();
    assert_eq!(keychain.urls(), Vec::<String>::new());
}

/// With no database file, the note would be gone as Zode closes, and what it
/// named would lie in the credential store with nothing knowing of it.
#[gpui::test]
async fn nothing_is_saved_where_the_note_would_not_outlive_zode(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    cx.update(|cx| cx.set_global(NoDatabaseFile));

    let refused = save(&cookie('a', 20), cx)
        .await
        .map_err(|error| error.to_string());

    assert_eq!(
        refused,
        Err("Zode has no database file to note it in, so nothing was saved".to_string())
    );
    assert_eq!(keychain.urls(), Vec::<String>::new());
    assert_eq!(presence(cx), SecretState::NotSaved);
}

/// A later version may write its note another way.
#[gpui::test]
async fn a_save_replaces_a_note_that_cannot_be_made_out(cx: &mut TestAppContext) {
    let _keychain = MemoryKeychain::install(cx);
    let notes = cx.update(|cx| KeyValueStore::from_app_db(cx.global::<db::AppDatabase>()));
    notes
        .write_kvp(
            "agent-usage-secret/minimax/cookie".to_string(),
            "in another form".to_string(),
        )
        .await
        .unwrap();
    assert!(remove(cx).await.is_err(), "what was saved is unknown");

    let written = cookie('b', 20);
    save(&written, cx)
        .await
        .map_err(|error| format!("{error:#}"))
        .unwrap();

    assert_eq!(saved(cx).await, Ok(Some(written)));
    assert_eq!(presence(cx), SecretState::Saved);
}

/// Starts a save of five thousand bytes of `filler` and leaves it at the store,
/// half written, as while the store asks the user.
fn save_left_half_way(
    keychain: &MemoryKeychain,
    filler: char,
    cx: &mut TestAppContext,
) -> (Task<Result<()>>, futures::channel::oneshot::Sender<()>) {
    let release = keychain.pause_write("/2");
    let value = cookie(filler, 5000);
    let saving = cx.spawn(|cx| async move { write("minimax", COOKIE, &value, &cx).await });
    cx.run_until_parked();
    (saving, release)
}

/// The file the processes of one channel lock to change the note.
fn note_lock(cx: &mut TestAppContext) -> std::path::PathBuf {
    cx.update(|cx| crate::usage_secret_changes::Locks::of_the_channel(cx))
        .note_file()
        .expect("a test has a lock of its own")
}

#[gpui::test]
async fn a_save_in_another_process_leaves_the_entries_of_one_under_way(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    let (first, release) = save_left_half_way(&keychain, 'a', cx);
    assert!(
        agent_toolkit::store::try_lock(&note_lock(cx))
            .unwrap()
            .is_some(),
        "the note is held while the store is asked"
    );
    let mine = cx.update(crate::usage_secret_slots::take_held);

    save("_token=other", cx).await.unwrap();
    cx.update(|cx| cx.set_global(mine));
    release.send(()).ok();
    first.await.unwrap();

    restart(cx);
    assert_eq!(saved(cx).await, Ok(Some(cookie('a', 5000))));
    assert_eq!(keychain.urls().len(), 4, "three parts and what checks them");
    assert_eq!(presence(cx), SecretState::Saved);
}

#[gpui::test]
async fn a_delete_in_another_process_leaves_the_entries_of_a_save_under_way(
    cx: &mut TestAppContext,
) {
    let keychain = MemoryKeychain::install(cx);
    save("_token=old", cx).await.unwrap();
    let (saving, release) = save_left_half_way(&keychain, 'a', cx);
    let mine = cx.update(crate::usage_secret_slots::take_held);

    remove(cx).await.unwrap();
    assert_eq!(
        saved(cx).await,
        Ok(None),
        "the old one is not used meanwhile"
    );
    cx.update(|cx| cx.set_global(mine));
    release.send(()).ok();
    saving.await.unwrap();

    restart(cx);
    assert_eq!(saved(cx).await, Ok(Some(cookie('a', 5000))));
    assert_eq!(keychain.urls().len(), 4, "three parts and what checks them");
    assert_eq!(presence(cx), SecretState::Saved);
}

#[gpui::test]
async fn a_save_refused_beside_another_takes_only_its_own_entries_along(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    let (first, release) = save_left_half_way(&keychain, 'a', cx);
    let mine = cx.update(crate::usage_secret_slots::take_held);

    keychain.refuse_writes(Some(HEAD));
    assert!(save("_token=other", cx).await.is_err());
    keychain.refuse_writes(None);
    assert_eq!(
        keychain.urls().len(),
        1,
        "the first part of the one under way"
    );
    cx.update(|cx| cx.set_global(mine));
    release.send(()).ok();
    first.await.unwrap();

    restart(cx);
    assert_eq!(saved(cx).await, Ok(Some(cookie('a', 5000))));
    assert_eq!(keychain.urls().len(), 4, "three parts and what checks them");
}

/// Another process is changing the note: nothing is read of it until then.
#[gpui::test]
async fn a_save_waits_while_another_process_changes_the_note(cx: &mut TestAppContext) {
    let keychain = MemoryKeychain::install(cx);
    let held = agent_toolkit::store::lock(&note_lock(cx)).unwrap();
    let (done, is_done) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let waited_for = is_done
            .recv_timeout(std::time::Duration::from_secs(5))
            .is_err();
        drop(held);
        waited_for
    });

    save("_token=made-up", cx).await.unwrap();
    done.send(()).ok();

    assert!(holder.join().expect("the thread ends"), "it did not wait");
    assert_eq!(keychain.urls().len(), 2);
}
