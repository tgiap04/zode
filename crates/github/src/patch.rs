//! The hunks of one file's unified diff, with the line numbers of both sides.

use i18n::t;

/// Longer diffs are not drawn: a page of this many rows is already slow to
/// lay out and no longer something to review in a side tab.
pub const MAX_PATCH_LINES: usize = 1_500;

/// The same limit for a diff of few but enormous lines, such as minified code.
pub const MAX_PATCH_BYTES: usize = 200_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchLineKind {
    /// `@@ -1,3 +1,4 @@`, which starts a hunk.
    Header,
    Context,
    Removed,
    Added,
    /// `\ No newline at end of file`, about the line above it.
    NoNewline,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchLine {
    pub kind: PatchLineKind,
    /// Its number in the file before the change.
    pub old_line: Option<u64>,
    /// Its number in the file after the change.
    pub new_line: Option<u64>,
    /// Which hunk it is in, counted from zero.
    pub hunk: usize,
    /// Without the `+`, `-` or space in front.
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PatchError {
    #[error("{}", t("This diff is too long to show here."))]
    TooLong,
    #[error("{}", t("Zode could not read this diff."))]
    Unreadable,
}

/// The lines of a patch as GitHub's file list sends it: hunks only, with no
/// `diff --git` or `+++` header in front.
pub fn parse_patch(patch: &str) -> Result<Vec<PatchLine>, PatchError> {
    if patch.len() > MAX_PATCH_BYTES {
        return Err(PatchError::TooLong);
    }
    let mut lines = Vec::new();
    let mut hunk: Option<Hunk> = None;
    let mut hunks = 0;
    for source in patch.lines() {
        if lines.len() == MAX_PATCH_LINES {
            return Err(PatchError::TooLong);
        }
        if source.starts_with("@@") {
            hunk = Some(Hunk::open(source, hunks).ok_or(PatchError::Unreadable)?);
            hunks += 1;
            lines.push(PatchLine {
                kind: PatchLineKind::Header,
                old_line: None,
                new_line: None,
                hunk: hunks - 1,
                text: source.to_string(),
            });
            continue;
        }
        let hunk = hunk.as_mut().ok_or(PatchError::Unreadable)?;
        lines.push(hunk.line(source).ok_or(PatchError::Unreadable)?);
    }
    Ok(lines)
}

/// The next number on one side of a hunk and how many are left.
struct Side {
    next: u64,
    left: u64,
}

impl Side {
    /// `12,3`, or `12` for one line.
    fn parse(range: &str) -> Option<Self> {
        let (start, count) = match range.split_once(',') {
            Some((start, count)) => (start, count.parse().ok()?),
            None => (range, 1),
        };
        let next: u64 = start.parse().ok()?;
        next.checked_add(count)?;
        Some(Self { next, left: count })
    }

    fn take(&mut self) -> Option<u64> {
        self.left = self.left.checked_sub(1)?;
        let number = self.next;
        self.next = self.next.checked_add(1)?;
        Some(number)
    }
}

struct Hunk {
    index: usize,
    old: Side,
    new: Side,
}

impl Hunk {
    /// `@@ -old +new @@`, then whatever git says the hunk is inside.
    fn open(header: &str, index: usize) -> Option<Self> {
        let (ranges, _) = header.strip_prefix("@@ -")?.split_once(" @@")?;
        let (old, new) = ranges.split_once(" +")?;
        Some(Self {
            index,
            old: Side::parse(old)?,
            new: Side::parse(new)?,
        })
    }

    /// `None` for a line the hunk cannot hold.
    fn line(&mut self, source: &str) -> Option<PatchLine> {
        let mut characters = source.chars();
        let marker = characters.next();
        let text = characters.as_str().to_string();
        let (kind, old_line, new_line) = match marker {
            // An editor that strips trailing spaces leaves a blank context
            // line with nothing at all.
            Some(' ') | None => (
                PatchLineKind::Context,
                Some(self.old.take()?),
                Some(self.new.take()?),
            ),
            Some('-') => (PatchLineKind::Removed, Some(self.old.take()?), None),
            Some('+') => (PatchLineKind::Added, None, Some(self.new.take()?)),
            Some('\\') => (PatchLineKind::NoNewline, None, None),
            Some(_) => return None,
        };
        let text = if kind == PatchLineKind::NoNewline {
            text.trim().to_string()
        } else {
            text
        };
        Some(PatchLine {
            kind,
            old_line,
            new_line,
            hunk: self.index,
            text,
        })
    }
}
