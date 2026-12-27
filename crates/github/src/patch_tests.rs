use crate::patch::{
    MAX_PATCH_BYTES, MAX_PATCH_LINES, PatchError, PatchLine, PatchLineKind, parse_patch,
};

/// Each line as `kind old new hunk text`, the header's text included.
fn rows(patch: &str) -> Vec<(PatchLineKind, Option<u64>, Option<u64>, usize, String)> {
    parse_patch(patch)
        .expect("parses")
        .into_iter()
        .map(
            |PatchLine {
                 kind,
                 old_line,
                 new_line,
                 hunk,
                 text,
             }| (kind, old_line, new_line, hunk, text),
        )
        .collect()
}

#[test]
fn both_sides_are_numbered_across_hunks() {
    use PatchLineKind::{Added, Context, Header, Removed};
    let patch = "@@ -10,3 +10,4 @@ fn main() {\n a\n-b\n+c\n+d\n e\n@@ -40 +41 @@\n-old\n+new";
    assert_eq!(
        rows(patch),
        vec![
            (
                Header,
                None,
                None,
                0,
                "@@ -10,3 +10,4 @@ fn main() {".into()
            ),
            (Context, Some(10), Some(10), 0, "a".into()),
            (Removed, Some(11), None, 0, "b".into()),
            (Added, None, Some(11), 0, "c".into()),
            (Added, None, Some(12), 0, "d".into()),
            (Context, Some(12), Some(13), 0, "e".into()),
            (Header, None, None, 1, "@@ -40 +41 @@".into()),
            (Removed, Some(40), None, 1, "old".into()),
            (Added, None, Some(41), 1, "new".into()),
        ]
    );
}

#[test]
fn a_new_file_and_a_deleted_one_number_only_their_side() {
    use PatchLineKind::{Added, Removed};
    let added = rows("@@ -0,0 +1,2 @@\n+one\n+two\n");
    assert_eq!(added.len(), 3);
    assert_eq!(added[1], (Added, None, Some(1), 0, "one".into()));
    assert_eq!(added[2], (Added, None, Some(2), 0, "two".into()));
    let removed = rows("@@ -1 +0,0 @@\n-gone");
    assert_eq!(removed[1], (Removed, Some(1), None, 0, "gone".into()));
}

#[test]
fn a_missing_newline_at_the_end_is_a_note_without_a_number() {
    use PatchLineKind::{Added, NoNewline, Removed};
    let patch = "@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+a\n\\ No newline at end of file";
    let rows = rows(patch);
    assert_eq!(rows[1], (Removed, Some(1), None, 0, "a".into()));
    assert_eq!(rows[2].0, NoNewline);
    assert_eq!((rows[2].1, rows[2].2), (None, None));
    assert_eq!(rows[3], (Added, None, Some(1), 0, "a".into()));
    assert_eq!(rows[4].0, NoNewline);
}

#[test]
fn a_blank_context_line_that_lost_its_space_still_counts() {
    let rows = rows("@@ -1,2 +1,2 @@\n\n x");
    assert_eq!(
        rows[1],
        (PatchLineKind::Context, Some(1), Some(1), 0, "".into())
    );
    assert_eq!(rows[2].1, Some(2));
}

#[test]
fn a_line_that_looks_like_a_file_header_is_a_line_of_the_file() {
    let rows = rows("@@ -1 +1 @@\n--- a comment\n+++ another");
    assert_eq!(rows[1].4, "-- a comment");
    assert_eq!(rows[2].4, "++ another");
}

#[test]
fn an_empty_patch_has_no_lines() {
    assert_eq!(parse_patch(""), Ok(Vec::new()));
}

#[test]
fn a_very_large_patch_is_not_read() {
    let lines = "+x\n".repeat(MAX_PATCH_LINES + 1);
    let long = format!("@@ -0,0 +1,{} @@\n{lines}", MAX_PATCH_LINES + 1);
    assert_eq!(parse_patch(&long), Err(PatchError::TooLong));
    let wide = format!("@@ -0,0 +1 @@\n+{}", "x".repeat(MAX_PATCH_BYTES));
    assert_eq!(parse_patch(&wide), Err(PatchError::TooLong));
    let most = format!(
        "@@ -0,0 +1,{} @@\n{}",
        MAX_PATCH_LINES - 1,
        "+x\n".repeat(MAX_PATCH_LINES - 1)
    );
    assert_eq!(
        parse_patch(&most).map(|lines| lines.len()),
        Ok(MAX_PATCH_LINES)
    );
}

#[test]
fn what_is_not_a_hunk_is_refused() {
    for patch in [
        "+before any hunk",
        "@@ nonsense @@\n+a",
        "@@ -1 +1 @@\n*a",
        "@@ -1 +1 @@\n-a\n-more than the hunk holds",
        "@@ -18446744073709551615,2 +1,2 @@\n a\n b",
    ] {
        assert_eq!(parse_patch(patch), Err(PatchError::Unreadable), "{patch:?}");
    }
}
