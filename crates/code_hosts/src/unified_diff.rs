//! Unified diffs: splitting a whole review's diff into its files, and making
//! one where a host sends none.

use imara_diff::intern::InternedInput;
use imara_diff::{Algorithm, UnifiedDiffBuilder, diff, sources};

use crate::model::{ChangedFile, FileChange, FileDiff};

/// The hunks that turn `old` into `new`, as `github::parse_patch` reads them.
pub(crate) fn local_patch(old: &str, new: &str) -> String {
    let input = InternedInput::new(sources::lines(old), sources::lines(new));
    diff(
        Algorithm::Histogram,
        &input,
        UnifiedDiffBuilder::new(&input),
    )
}

/// The files of `git diff` output.
pub(crate) fn split_diff(diff: &str) -> Vec<ChangedFile> {
    let mut files = Vec::new();
    let mut section: Option<Section> = None;
    for line in diff.split_inclusive('\n') {
        // A line of a hunk starts with a space, `+`, `-` or `\`, so this can
        // only be the next file.
        if let Some(names) = line.strip_prefix("diff --git ") {
            files.extend(section.take().map(Section::finish));
            section = Some(Section::new(names.trim_end_matches(['\n', '\r'])));
        } else if let Some(section) = &mut section {
            section.line(line);
        }
    }
    files.extend(section.map(Section::finish));
    files
}

#[derive(Default)]
struct Section {
    /// From the `diff --git` line, for a file no other line names.
    named: Option<String>,
    old: Option<String>,
    new: Option<String>,
    renamed_from: Option<String>,
    added: bool,
    removed: bool,
    binary: bool,
    hunks: String,
}

impl Section {
    fn new(names: &str) -> Self {
        Self {
            named: name_of_both(names),
            ..Self::default()
        }
    }

    fn line(&mut self, line: &str) {
        if !self.hunks.is_empty() || line.starts_with("@@") {
            self.hunks.push_str(line);
            return;
        }
        let line = line.trim_end_matches(['\n', '\r']);
        if line.starts_with("new file mode") {
            self.added = true;
        } else if line.starts_with("deleted file mode") {
            self.removed = true;
        } else if let Some(name) = line.strip_prefix("rename from ") {
            self.renamed_from = Some(unquote(name));
        } else if let Some(name) = line.strip_prefix("rename to ") {
            self.new = Some(unquote(name));
        } else if let Some(name) = line.strip_prefix("--- ") {
            self.old = side(name, "a/");
        } else if let Some(name) = line.strip_prefix("+++ ") {
            self.new = side(name, "b/");
        } else if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
            self.binary = true;
        }
    }

    fn finish(self) -> ChangedFile {
        let change = if self.added {
            FileChange::Added
        } else if self.removed {
            FileChange::Removed
        } else if self.renamed_from.is_some() {
            FileChange::Renamed
        } else {
            FileChange::Modified
        };
        let path = self.new.or(self.old).or(self.named).unwrap_or_default();
        let diff = if self.binary {
            FileDiff::Binary
        } else if self.hunks.is_empty() {
            FileDiff::NoText
        } else {
            FileDiff::Patch(self.hunks)
        };
        ChangedFile {
            path,
            previous_path: self.renamed_from,
            change,
            diff,
        }
    }
}

/// The path of a `---` or `+++` line, `None` for the side that is not there.
fn side(name: &str, prefix: &str) -> Option<String> {
    // git ends a name that holds spaces with a tab.
    let name = unquote(name.trim_end_matches('\t'));
    if name == "/dev/null" {
        return None;
    }
    Some(
        name.strip_prefix(prefix)
            .map(str::to_string)
            .unwrap_or(name),
    )
}

/// The one name of `a/x b/x`, which is all a binary file or a change of mode
/// has.
fn name_of_both(names: &str) -> Option<String> {
    if names.starts_with('"') {
        let (first, _) = names.split_once("\" \"")?;
        let first = unquote(&format!("{first}\""));
        return first.strip_prefix("a/").map(str::to_string);
    }
    // Both halves are as long as each other when the name did not change.
    let half = names.len().checked_sub(1)? / 2;
    let first = names.get(..half)?.strip_prefix("a/")?;
    let second = names.get(half + 1..)?.strip_prefix("b/")?;
    (first == second).then(|| first.to_string())
}

/// git writes a name with unusual characters between quotes, in C's escapes,
/// the bytes of other scripts as octal numbers.
fn unquote(name: &str) -> String {
    let Some(quoted) = name
        .strip_prefix('"')
        .and_then(|name| name.strip_suffix('"'))
    else {
        return name.to_string();
    };
    let mut bytes = Vec::with_capacity(quoted.len());
    let mut rest = quoted.bytes();
    while let Some(byte) = rest.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        match rest.next() {
            Some(b'n') => bytes.push(b'\n'),
            Some(b't') => bytes.push(b'\t'),
            Some(first @ b'0'..=b'7') => {
                let mut value = u32::from(first - b'0');
                for digit in rest.by_ref().take(2) {
                    value = value * 8 + u32::from(digit.saturating_sub(b'0'));
                }
                bytes.push(value as u8);
            }
            Some(other) => bytes.push(other),
            None => {}
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}
