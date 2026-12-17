use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use remote_relay_protocol::{Control, error_code};
use tempfile::TempDir;

use crate::{
    file_upload::{MAX_UPLOAD_BYTES, UPLOAD_IDLE_LIMIT, UploadData, UploadRequest, Uploads},
    file_upload_storage::{
        MAX_ROOT_BYTES, MAX_UPLOAD_FOLDERS, STALE_AFTER, SWEEP_INTERVAL, SweepGate, remove_stale,
    },
};

fn now() -> Instant {
    Instant::now()
}

/// A temp folder only this user can open, as the upload root must be.
fn private_temp_dir() -> TempDir {
    let dir = TempDir::new().expect("a temp dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("private");
    }
    dir
}

fn request(request_id: u32, name: &str, size: u64, stream_id: u32) -> UploadRequest {
    UploadRequest {
        request_id,
        name: name.to_string(),
        size,
        stream_id,
    }
}

fn error_code_of(control: &Control) -> (&str, Option<u32>) {
    match control {
        Control::Error {
            code, request_id, ..
        } => (code, *request_id),
        other => panic!("not an error: {other:?}"),
    }
}

fn reply_of(outcome: UploadData) -> Option<Control> {
    match outcome {
        UploadData::Taken(reply) => reply,
        UploadData::Ended(finished) => Some(finished.complete()),
        UploadData::NotAnUpload => panic!("the stream was not taken as an upload"),
    }
}

/// The folders under `root` that hold an upload, each with its files.
fn upload_dirs(root: &Path) -> Vec<(PathBuf, Vec<PathBuf>)> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    entries
        .map(|entry| {
            let dir = entry.expect("an entry").path();
            let files = std::fs::read_dir(&dir)
                .expect("a folder")
                .map(|file| file.expect("a file").path())
                .collect();
            (dir, files)
        })
        .collect()
}

fn uploaded_path(reply: Option<Control>, request_id: u32) -> PathBuf {
    match reply {
        Some(Control::FileUploaded {
            request_id: replied,
            path,
        }) if replied == request_id => PathBuf::from(path),
        other => panic!("not file_uploaded for {request_id}: {other:?}"),
    }
}

#[test]
fn an_upload_writes_exactly_what_was_sent_and_answers_with_its_absolute_path() {
    let root = private_temp_dir();
    let root = root.path().join("zode-uploads");
    let mut uploads = Uploads::default();
    assert!(
        uploads
            .begin_in(now(), &root, request(1, "my photo.png", 5, 7), false)
            .is_none()
    );
    assert!(uploads.uses_stream(7));
    assert!(reply_of(uploads.on_data(now(), 7, b"he")).is_none());
    assert!(reply_of(uploads.on_data(now(), 7, b"llo")).is_none());
    let path = uploaded_path(reply_of(uploads.on_data(now(), 7, b"")), 1);

    assert!(path.is_absolute(), "{path:?}");
    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some("my-photo.png")
    );
    let dir = path.parent().expect("a folder");
    assert_eq!(dir.parent(), Some(root.as_path()));
    let dir_name = dir
        .file_name()
        .and_then(|name| name.to_str())
        .expect("utf-8");
    assert_eq!(dir_name.len(), 16);
    assert!(
        dir_name
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );
    assert_eq!(std::fs::read(&path).expect("written"), b"hello");
    assert!(!uploads.uses_stream(7), "the stream is free once it ended");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &Path| {
            std::fs::metadata(path)
                .expect("exists")
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(dir), 0o700);
    }

    // What was finished stays when the uploads go.
    drop(uploads);
    assert_eq!(std::fs::read(&path).expect("kept"), b"hello");
}

#[test]
fn each_upload_gets_a_folder_of_its_own() {
    let root = private_temp_dir();
    let mut uploads = Uploads::default();
    assert!(
        uploads
            .begin_in(now(), root.path(), request(1, "a.txt", 1, 3), false)
            .is_none()
    );
    assert!(
        uploads
            .begin_in(now(), root.path(), request(2, "a.txt", 1, 5), false)
            .is_none()
    );
    uploads.on_data(now(), 3, b"1");
    uploads.on_data(now(), 5, b"2");
    let first = uploaded_path(reply_of(uploads.on_data(now(), 3, b"")), 1);
    let second = uploaded_path(reply_of(uploads.on_data(now(), 5, b"")), 2);
    assert_ne!(first.parent(), second.parent());
    assert_eq!(std::fs::read(&first).expect("written"), b"1");
    assert_eq!(std::fs::read(&second).expect("written"), b"2");
}

#[test]
fn an_empty_file_is_an_upload_too() {
    let root = private_temp_dir();
    let mut uploads = Uploads::default();
    assert!(
        uploads
            .begin_in(now(), root.path(), request(1, "empty", 0, 3), false)
            .is_none()
    );
    let path = uploaded_path(reply_of(uploads.on_data(now(), 3, b"")), 1);
    assert_eq!(std::fs::read(&path).expect("written"), b"");
}

#[test]
fn a_declared_size_over_the_limit_is_refused_and_its_bytes_are_dropped() {
    let root = private_temp_dir();
    let mut uploads = Uploads::default();
    let refusal = uploads
        .begin_in(
            now(),
            root.path(),
            request(4, "big.bin", MAX_UPLOAD_BYTES + 1, 9),
            false,
        )
        .expect("refused");
    assert_eq!(error_code_of(&refusal), (error_code::TOO_LARGE, Some(4)));
    assert!(reply_of(uploads.on_data(now(), 9, b"already on the wire")).is_none());
    assert!(reply_of(uploads.on_data(now(), 9, b"")).is_none());
    assert!(upload_dirs(root.path()).is_empty());
    // Its end frees the stream.
    assert!(matches!(
        uploads.on_data(now(), 9, b"x"),
        UploadData::NotAnUpload
    ));
}

#[test]
fn the_limit_itself_is_allowed() {
    let root = private_temp_dir();
    let mut uploads = Uploads::default();
    assert!(
        uploads
            .begin_in(
                now(),
                root.path(),
                request(4, "max.bin", MAX_UPLOAD_BYTES, 9),
                false
            )
            .is_none()
    );
}

#[test]
fn more_bytes_than_the_limit_are_too_large_and_the_partial_file_is_deleted() {
    let root = private_temp_dir();
    let mut uploads = Uploads::default();
    assert!(
        uploads
            .begin_in(
                now(),
                root.path(),
                request(4, "max.bin", MAX_UPLOAD_BYTES, 9),
                false
            )
            .is_none()
    );
    let chunk = vec![0u8; 1024 * 1024];
    for _ in 0..20 {
        assert!(reply_of(uploads.on_data(now(), 9, &chunk)).is_none());
    }
    let refusal = reply_of(uploads.on_data(now(), 9, b"!")).expect("refused");
    assert_eq!(error_code_of(&refusal), (error_code::TOO_LARGE, Some(4)));
    assert!(
        upload_dirs(root.path()).is_empty(),
        "the partial file is gone"
    );
    assert!(reply_of(uploads.on_data(now(), 9, b"more")).is_none());
    assert!(
        reply_of(uploads.on_data(now(), 9, b"")).is_none(),
        "said once"
    );
}

#[test]
fn more_bytes_than_declared_are_malformed_at_once() {
    let root = private_temp_dir();
    let mut uploads = Uploads::default();
    assert!(
        uploads
            .begin_in(now(), root.path(), request(4, "a.txt", 3, 9), false)
            .is_none()
    );
    let refusal = reply_of(uploads.on_data(now(), 9, b"four")).expect("refused");
    assert_eq!(error_code_of(&refusal), (error_code::MALFORMED, Some(4)));
    assert!(upload_dirs(root.path()).is_empty());
    assert!(reply_of(uploads.on_data(now(), 9, b"")).is_none());
}

#[test]
fn fewer_bytes_than_declared_are_malformed_at_the_end() {
    let root = private_temp_dir();
    let mut uploads = Uploads::default();
    assert!(
        uploads
            .begin_in(now(), root.path(), request(4, "a.txt", 3, 9), false)
            .is_none()
    );
    assert!(reply_of(uploads.on_data(now(), 9, b"ab")).is_none());
    let refusal = reply_of(uploads.on_data(now(), 9, b"")).expect("refused");
    assert_eq!(error_code_of(&refusal), (error_code::MALFORMED, Some(4)));
    assert!(upload_dirs(root.path()).is_empty());
    assert!(!uploads.uses_stream(9));
}

#[test]
fn a_blank_name_is_malformed() {
    let root = private_temp_dir();
    let mut uploads = Uploads::default();
    for name in ["", "   "] {
        let refusal = uploads
            .begin_in(now(), root.path(), request(4, name, 1, 9), false)
            .expect("refused");
        assert_eq!(
            error_code_of(&refusal),
            (error_code::MALFORMED, Some(4)),
            "{name:?}"
        );
        uploads.on_data(now(), 9, b"");
    }
}

#[test]
fn a_third_upload_at_once_is_rate_limited_until_one_finishes() {
    let root = private_temp_dir();
    let mut uploads = Uploads::default();
    assert!(
        uploads
            .begin_in(now(), root.path(), request(1, "a", 1, 3), false)
            .is_none()
    );
    assert!(
        uploads
            .begin_in(now(), root.path(), request(2, "b", 1, 5), false)
            .is_none()
    );
    let refusal = uploads
        .begin_in(now(), root.path(), request(3, "c", 1, 7), false)
        .expect("refused");
    assert_eq!(error_code_of(&refusal), (error_code::RATE_LIMITED, Some(3)));
    assert!(
        reply_of(uploads.on_data(now(), 7, b"c")).is_none(),
        "dropped"
    );
    assert!(reply_of(uploads.on_data(now(), 7, b"")).is_none());

    uploads.on_data(now(), 3, b"a");
    uploaded_path(reply_of(uploads.on_data(now(), 3, b"")), 1);
    assert!(
        uploads
            .begin_in(now(), root.path(), request(4, "d", 1, 7), false)
            .is_none()
    );
}

#[test]
fn a_stream_already_in_use_is_malformed_and_the_upload_on_it_carries_on() {
    let root = private_temp_dir();
    let mut uploads = Uploads::default();
    assert!(
        uploads
            .begin_in(now(), root.path(), request(1, "a.txt", 2, 3), false)
            .is_none()
    );
    let refusal = uploads
        .begin_in(now(), root.path(), request(2, "b.txt", 2, 3), false)
        .expect("refused");
    assert_eq!(error_code_of(&refusal), (error_code::MALFORMED, Some(2)));
    uploads.on_data(now(), 3, b"ok");
    let path = uploaded_path(reply_of(uploads.on_data(now(), 3, b"")), 1);
    assert_eq!(std::fs::read(path).expect("written"), b"ok");
}

#[test]
fn a_stream_a_terminal_or_the_project_uses_is_refused_and_left_to_them() {
    let root = private_temp_dir();
    let mut uploads = Uploads::default();
    let refusal = uploads
        .begin_in(now(), root.path(), request(2, "b.txt", 2, 3), true)
        .expect("refused");
    assert_eq!(error_code_of(&refusal), (error_code::MALFORMED, Some(2)));
    assert!(matches!(
        uploads.on_data(now(), 3, b"input"),
        UploadData::NotAnUpload
    ));
}

#[test]
fn a_folder_that_cannot_be_made_is_an_internal_error() {
    let root = private_temp_dir();
    let blocked = root.path().join("a-file");
    std::fs::write(&blocked, b"not a folder").expect("written");
    let mut uploads = Uploads::default();
    let refusal = uploads
        .begin_in(now(), &blocked, request(2, "b.txt", 2, 3), false)
        .expect("refused");
    assert_eq!(error_code_of(&refusal), (error_code::INTERNAL, Some(2)));
    assert!(reply_of(uploads.on_data(now(), 3, b"ab")).is_none());
    assert!(reply_of(uploads.on_data(now(), 3, b"")).is_none());
}

#[test]
fn ending_the_session_mid_upload_deletes_what_was_written() {
    let root = private_temp_dir();
    let mut uploads = Uploads::default();
    assert!(
        uploads
            .begin_in(now(), root.path(), request(1, "a.txt", 10, 3), false)
            .is_none()
    );
    uploads.on_data(now(), 3, b"part");
    assert_eq!(upload_dirs(root.path()).len(), 1);
    drop(uploads);
    assert!(upload_dirs(root.path()).is_empty());
}

#[test]
fn refused_streams_kept_to_drop_their_bytes_are_bounded() {
    let root = private_temp_dir();
    let mut uploads = Uploads::default();
    for stream_id in 1..=1000 {
        uploads.begin_in(
            now(),
            root.path(),
            request(stream_id, "", 1, stream_id),
            false,
        );
    }
    assert!(
        uploads.tracked_streams() <= 16,
        "{}",
        uploads.tracked_streams()
    );
}

#[test]
fn only_folders_older_than_a_day_are_swept() {
    let root = private_temp_dir();
    let mut uploads = Uploads::default();
    assert!(
        uploads
            .begin_in(now(), root.path(), request(1, "a", 1, 3), false)
            .is_none()
    );
    uploads.on_data(now(), 3, b"a");
    uploaded_path(reply_of(uploads.on_data(now(), 3, b"")), 1);
    assert_eq!(upload_dirs(root.path()).len(), 1);

    remove_stale(
        root.path(),
        &HashSet::new(),
        SystemTime::now() + STALE_AFTER - Duration::from_secs(60),
    );
    assert_eq!(upload_dirs(root.path()).len(), 1, "a fresh one stays");

    remove_stale(
        root.path(),
        &HashSet::new(),
        SystemTime::now() + STALE_AFTER + Duration::from_secs(60),
    );
    assert!(upload_dirs(root.path()).is_empty(), "an old one goes");

    // A missing root is nothing to sweep.
    remove_stale(
        &root.path().join("missing"),
        &HashSet::new(),
        SystemTime::now(),
    );
}

#[test]
fn an_upload_with_no_data_for_a_minute_is_refused_removed_and_its_place_freed() {
    let root = private_temp_dir();
    let start = now();
    let mut uploads = Uploads::default();
    assert!(
        uploads
            .begin_in(start, root.path(), request(1, "a", 10, 3), false)
            .is_none()
    );
    assert!(
        uploads
            .begin_in(start, root.path(), request(2, "b", 10, 5), false)
            .is_none()
    );
    uploads.on_data(start + Duration::from_secs(30), 3, b"abc");
    uploads.on_data(start + Duration::from_secs(30), 5, b"abc");

    assert!(
        uploads
            .expire(start + Duration::from_secs(30) + UPLOAD_IDLE_LIMIT - Duration::from_secs(1))
            .is_empty(),
        "data a moment ago keeps it"
    );
    uploads.on_data(start + Duration::from_secs(80), 5, b"de");
    let refusals = uploads.expire(start + Duration::from_secs(30) + UPLOAD_IDLE_LIMIT);
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    assert_eq!(error_code_of(&refusals[0]), (error_code::INTERNAL, Some(1)));
    assert_eq!(
        upload_dirs(root.path()).len(),
        1,
        "only the live one is left"
    );
    assert!(
        uploads
            .expire(start + Duration::from_secs(30) + UPLOAD_IDLE_LIMIT)
            .is_empty(),
        "said once"
    );

    // Its place is free, and what still arrives on it is dropped.
    let later = start + Duration::from_secs(95);
    assert!(
        uploads
            .begin_in(later, root.path(), request(3, "c", 1, 7), false)
            .is_none()
    );
    assert!(reply_of(uploads.on_data(later, 3, b"late")).is_none());
    assert!(reply_of(uploads.on_data(later, 3, b"")).is_none());
}

#[test]
fn a_root_holding_more_than_two_hundred_mebibytes_takes_no_more() {
    let root = private_temp_dir();
    let old = root.path().join("0123456789abcdef");
    std::fs::create_dir(&old).expect("made");
    let file = std::fs::File::create(old.join("big.bin")).expect("made");
    file.set_len(MAX_ROOT_BYTES - 1).expect("sized");

    let mut uploads = Uploads::default();
    assert!(
        uploads
            .begin_in(now(), root.path(), request(1, "a", 1, 3), false)
            .is_none(),
        "reaching the cap itself is allowed"
    );
    uploads.on_data(now(), 3, b"a");
    uploaded_path(reply_of(uploads.on_data(now(), 3, b"")), 1);

    let refusal = uploads
        .begin_in(now(), root.path(), request(2, "b", 1, 5), false)
        .expect("refused");
    assert_eq!(error_code_of(&refusal), (error_code::TOO_LARGE, Some(2)));
    assert!(
        reply_of(uploads.on_data(now(), 5, b"b")).is_none(),
        "dropped"
    );
}

const MIB: u64 = 1024 * 1024;

/// An upload folder under `root` holding a file of `size` bytes that takes no
/// room on disk.
fn folder_holding(root: &Path, name: &str, size: u64) -> PathBuf {
    let folder = root.join(name);
    std::fs::create_dir(&folder).expect("made");
    let file = std::fs::File::create(folder.join("big.bin")).expect("made");
    file.set_len(size).expect("sized");
    folder
}

#[test]
fn the_cap_counts_the_size_the_upload_declares() {
    let root = private_temp_dir();
    folder_holding(root.path(), "0000000000000001", 190 * MIB);
    let mut uploads = Uploads::default();
    let refusal = uploads
        .begin_in(now(), root.path(), request(1, "a", 10 * MIB + 1, 3), false)
        .expect("refused");
    assert_eq!(error_code_of(&refusal), (error_code::TOO_LARGE, Some(1)));
    assert!(
        uploads
            .begin_in(now(), root.path(), request(2, "b", 10 * MIB, 5), false)
            .is_none(),
        "exactly the cap is allowed"
    );
}

#[test]
fn uploads_being_received_count_by_what_they_declared() {
    let root = private_temp_dir();
    folder_holding(root.path(), "0000000000000001", 180 * MIB);
    let mut uploads = Uploads::default();
    assert!(
        uploads
            .begin_in(now(), root.path(), request(1, "a", 15 * MIB, 3), false)
            .is_none()
    );
    uploads.on_data(now(), 3, b"only a little written so far");
    let refusal = uploads
        .begin_in(now(), root.path(), request(2, "b", 6 * MIB, 5), false)
        .expect("refused");
    assert_eq!(error_code_of(&refusal), (error_code::TOO_LARGE, Some(2)));
}

#[test]
fn a_root_with_as_many_upload_folders_as_allowed_takes_no_more() {
    let root = private_temp_dir();
    for index in 0..MAX_UPLOAD_FOLDERS {
        std::fs::create_dir(root.path().join(format!("{index:016x}"))).expect("made");
    }
    let mut uploads = Uploads::default();
    let refusal = uploads
        .begin_in(now(), root.path(), request(1, "empty", 0, 3), false)
        .expect("refused");
    assert_eq!(error_code_of(&refusal), (error_code::TOO_LARGE, Some(1)));

    std::fs::remove_dir(root.path().join(format!("{:016x}", 0))).expect("removed");
    assert!(
        uploads
            .begin_in(now(), root.path(), request(2, "empty", 0, 5), false)
            .is_none()
    );
}

#[test]
fn the_sweep_leaves_the_folders_of_uploads_being_received() {
    let root = private_temp_dir();
    let mut uploads = Uploads::default();
    assert!(
        uploads
            .begin_in(now(), root.path(), request(1, "a", 10, 3), false)
            .is_none()
    );
    uploads.on_data(now(), 3, b"part");
    let live: HashSet<PathBuf> = uploads
        .reservations()
        .map(|(dir, _)| dir.to_path_buf())
        .collect();
    assert_eq!(live.len(), 1);

    let a_day_on = SystemTime::now() + STALE_AFTER + Duration::from_secs(60);
    remove_stale(root.path(), &live, a_day_on);
    assert_eq!(upload_dirs(root.path()).len(), 1, "the live one stays");

    remove_stale(root.path(), &HashSet::new(), a_day_on);
    assert!(upload_dirs(root.path()).is_empty());
}

#[test]
fn a_sweep_runs_at_most_once_a_minute() {
    let mut gate = SweepGate::default();
    let start = now();
    assert!(gate.try_start(start), "the first sweep runs");
    assert!(
        !gate.try_start(start + SWEEP_INTERVAL - Duration::from_secs(1)),
        "not again within the minute"
    );
    assert!(gate.try_start(start + SWEEP_INTERVAL));
}

#[cfg(unix)]
mod private_root {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    use super::*;
    use crate::file_upload_storage::default_root;

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path)
            .expect("exists")
            .permissions()
            .mode()
            & 0o777
    }

    #[test]
    fn the_default_root_is_this_users_own() {
        let probe = TempDir::new().expect("a temp dir");
        let uid = std::fs::metadata(probe.path()).expect("exists").uid();
        assert_eq!(
            default_root(),
            std::env::temp_dir().join(format!("zode-uploads-{uid}"))
        );
    }

    #[test]
    fn a_missing_root_is_made_readable_only_by_this_user() {
        let parent = TempDir::new().expect("a temp dir");
        let root = parent.path().join("zode-uploads-test");
        let mut uploads = Uploads::default();
        assert!(
            uploads
                .begin_in(now(), &root, request(1, "a", 1, 3), false)
                .is_none()
        );
        assert_eq!(mode(&root), 0o700);
    }

    #[test]
    fn a_link_in_place_of_the_root_is_refused() {
        let parent = TempDir::new().expect("a temp dir");
        let elsewhere = parent.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).expect("made");
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o700))
            .expect("private");
        let root = parent.path().join("zode-uploads-test");
        std::os::unix::fs::symlink(&elsewhere, &root).expect("linked");

        let mut uploads = Uploads::default();
        let refusal = uploads
            .begin_in(now(), &root, request(1, "a", 1, 3), false)
            .expect("refused");
        assert_eq!(error_code_of(&refusal), (error_code::INTERNAL, Some(1)));
        assert_eq!(
            std::fs::read_dir(&elsewhere).expect("a folder").count(),
            0,
            "nothing is written through the link"
        );
    }

    #[test]
    fn a_root_others_can_open_is_refused() {
        let parent = TempDir::new().expect("a temp dir");
        let root = parent.path().join("zode-uploads-test");
        std::fs::create_dir(&root).expect("made");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o777)).expect("open");

        let mut uploads = Uploads::default();
        let refusal = uploads
            .begin_in(now(), &root, request(1, "a", 1, 3), false)
            .expect("refused");
        assert_eq!(error_code_of(&refusal), (error_code::INTERNAL, Some(1)));
        assert_eq!(std::fs::read_dir(&root).expect("a folder").count(), 0);
        assert_eq!(mode(&root), 0o777, "someone else's folder is left as it is");
    }

    #[test]
    fn the_sweep_does_not_follow_a_link_inside_the_root() {
        let root = private_temp_dir();
        let elsewhere = private_temp_dir();
        let kept = elsewhere.path().join("kept");
        std::fs::create_dir(&kept).expect("made");
        std::os::unix::fs::symlink(&kept, root.path().join("0123456789abcdef")).expect("linked");

        let a_day_on = SystemTime::now() + STALE_AFTER + Duration::from_secs(60);
        remove_stale(root.path(), &HashSet::new(), a_day_on);
        assert!(kept.exists(), "what the link points at is not touched");
    }

    #[test]
    fn a_link_inside_the_root_does_not_count_toward_the_cap() {
        let root = private_temp_dir();
        let elsewhere = private_temp_dir();
        let big = elsewhere.path().join("big");
        std::fs::create_dir(&big).expect("made");
        let file = std::fs::File::create(big.join("big.bin")).expect("made");
        file.set_len(MAX_ROOT_BYTES + 1).expect("sized");
        std::os::unix::fs::symlink(&big, root.path().join("0123456789abcdef")).expect("linked");

        let mut uploads = Uploads::default();
        assert!(
            uploads
                .begin_in(now(), root.path(), request(1, "a", 1, 3), false)
                .is_none()
        );
    }

    /// Dates `path` `age` back.
    fn date_back(path: &Path, age: Duration) {
        std::fs::File::open(path)
            .expect("opens")
            .set_modified(SystemTime::now() - age)
            .expect("dated");
    }

    #[test]
    fn old_uploads_over_the_cap_are_swept_before_the_cap_is_judged() {
        let root = private_temp_dir();
        let old = folder_holding(root.path(), "0000000000000001", MAX_ROOT_BYTES + 1);
        date_back(&old.join("big.bin"), STALE_AFTER + Duration::from_secs(60));
        date_back(&old, STALE_AFTER + Duration::from_secs(60));

        let mut uploads = Uploads::default();
        assert!(
            uploads
                .begin_in(now(), root.path(), request(1, "a", 1, 3), false)
                .is_none(),
            "what is old enough to sweep does not keep uploads out"
        );
        assert!(!old.exists());
    }

    #[test]
    fn a_folder_whose_file_was_written_lately_is_not_old() {
        let root = private_temp_dir();
        let folder = folder_holding(root.path(), "0000000000000001", 1);
        date_back(&folder, STALE_AFTER + Duration::from_secs(60));

        remove_stale(root.path(), &HashSet::new(), SystemTime::now());
        assert!(folder.exists(), "its file is new, so the upload is");
    }
}
