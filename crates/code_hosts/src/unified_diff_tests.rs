use github::{MAX_PATCH_LINES, PatchError, PatchLineKind, parse_patch};

use crate::model::{FileChange, FileDiff};
use crate::unified_diff::{local_patch, split_diff};

const DIFF: &str = r#"diff --git a/src/a.rs b/src/a.rs
index 111..222 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,2 +1,2 @@
 keep
-diff --git old
+diff --git new
diff --git a/with space.txt b/with space.txt
new file mode 100644
--- /dev/null
+++ b/with space.txt	
@@ -0,0 +1 @@
+hello
diff --git a/gone.rs b/gone.rs
deleted file mode 100644
--- a/gone.rs
+++ /dev/null
@@ -1 +0,0 @@
-bye
diff --git a/old name.rs b/new name.rs
similarity index 100%
rename from old name.rs
rename to new name.rs
diff --git "a/caf\303\251.png" "b/caf\303\251.png"
index 111..222 100644
Binary files "a/caf\303\251.png" and "b/caf\303\251.png" differ
diff --git a/mode.sh b/mode.sh
old mode 100644
new mode 100755
"#;

#[test]
fn a_whole_diff_is_split_into_its_files() {
    let files = split_diff(DIFF);
    let summary: Vec<_> = files
        .iter()
        .map(|file| {
            (
                file.path.as_str(),
                file.previous_path.as_deref(),
                file.change,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("src/a.rs", None, FileChange::Modified),
            ("with space.txt", None, FileChange::Added),
            ("gone.rs", None, FileChange::Removed),
            ("new name.rs", Some("old name.rs"), FileChange::Renamed),
            ("café.png", None, FileChange::Modified),
            ("mode.sh", None, FileChange::Modified),
        ]
    );
    assert_eq!(
        files[0].diff,
        FileDiff::Patch("@@ -1,2 +1,2 @@\n keep\n-diff --git old\n+diff --git new\n".to_string())
    );
    assert_eq!(files[3].diff, FileDiff::NoText);
    assert_eq!(files[4].diff, FileDiff::Binary);
    assert_eq!(files[5].diff, FileDiff::NoText);
    for file in &files {
        if let FileDiff::Patch(patch) = &file.diff {
            parse_patch(patch).expect("readable hunks");
        }
    }
    assert!(split_diff("").is_empty());
    assert!(split_diff("<html>not a diff</html>").is_empty());
}

#[test]
fn a_diff_is_made_from_two_versions() {
    let old = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n";
    let new = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nNINE\nten\n";
    let lines = parse_patch(&local_patch(old, new)).expect("readable");
    let changed: Vec<_> = lines
        .iter()
        .filter(|line| matches!(line.kind, PatchLineKind::Added | PatchLineKind::Removed))
        .map(|line| (line.text.as_str(), line.old_line, line.new_line))
        .collect();
    assert_eq!(changed, [("nine", Some(9), None), ("NINE", None, Some(9))]);

    for (old, new, count) in [
        ("", "a\nb\n", 2),
        ("a\nb\n", "", 2),
        ("same\n", "same\n", 0),
    ] {
        let lines = parse_patch(&local_patch(old, new)).expect("readable");
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.kind != PatchLineKind::Header)
                .count(),
            count,
            "{old:?} to {new:?}"
        );
    }

    let long = "line\n".repeat(MAX_PATCH_LINES + 1);
    assert_eq!(
        parse_patch(&local_patch("", &long)),
        Err(PatchError::TooLong)
    );
}
