//! What a new worktree gets beside what Git checks out: files the repository
//! ignores, copied or linked from its main checkout.
//!
//! `.worktreeinclude` at the root of the main checkout names the files to copy,
//! in the syntax of `.gitignore`. The directories to link are a setting.

use std::{
    collections::BTreeSet,
    fs::{File, Permissions},
    io::{self, Write as _},
    path::{Path, PathBuf},
    pin::pin,
    time::Duration,
};

use anyhow::{Context as _, Result};
use collections::HashSet;
use futures::{
    AsyncReadExt as _, AsyncWriteExt as _,
    future::{Either, select},
};
use i18n::{Message, mark, tr_message};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use util::{ResultExt as _, command::Stdio, paths::SanitizedPath};

use crate::repository::GitBinary;

pub const INCLUDE_FILE: &str = ".worktreeinclude";

const MAX_INCLUDE_FILE_BYTES: u64 = 256 * 1024;
const MAX_SHARED_DIRECTORIES: usize = 100;
/// How long the history may be searched for what is about to be shared.
const HISTORY_DEADLINE: Duration = Duration::from_secs(30);

/// What was brought into a new worktree. Paths are relative to its root, with
/// forward slashes.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CarriedFiles {
    pub copied: Vec<String>,
    pub linked: Vec<String>,
    pub skipped: Vec<SkippedPath>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SkippedPath {
    pub path: String,
    pub reason: SkipReason,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SkipReason {
    /// Copying it would take longer than a new worktree may.
    TooLarge,
    /// It does not name a directory inside the repository.
    NotInside,
    /// Some commit has files in it. Git on Windows takes a junction for a
    /// directory, and checking that commit out in the worktree would write
    /// over what is in the main checkout.
    TrackedElsewhere,
    Failed(String),
}

impl CarriedFiles {
    fn skip(&mut self, path: &str, reason: SkipReason) {
        self.skipped.push(SkippedPath {
            path: path.to_string(),
            reason,
        });
    }

    /// What to tell the user of the paths left out, if any were.
    pub fn problem(&self) -> Option<Message> {
        const NAMED: usize = 3;
        let first = self.skipped.first()?;
        let names: Vec<&str> = self
            .skipped
            .iter()
            .take(NAMED)
            .map(|skipped| skipped.path.as_str())
            .collect();
        let more = self.skipped.len().saturating_sub(NAMED);
        let reason = match &first.reason {
            SkipReason::TooLarge => {
                mark("too large to copy; share the directory instead of copying it").into()
            }
            SkipReason::NotInside => mark("not a directory inside the repository").into(),
            SkipReason::TrackedElsewhere => mark(
                "some commit has files in it, and checking that out would change the main \
                     checkout's",
            )
            .into(),
            SkipReason::Failed(error) => error.clone(),
        };
        let names = names.join(", ");
        Some(if more > 0 {
            tr_message!(
                "The new worktree was made without {names}, {more} more: {reason}",
                names,
                more,
                reason
            )
        } else {
            tr_message!(
                "The new worktree was made without {names}: {reason}",
                names,
                reason
            )
        })
    }
}

/// How much one worktree may copy. A repository that includes its whole
/// dependency tree would otherwise hold every new worktree up for minutes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Budget {
    bytes: u64,
    entries: u64,
    /// How many entries may be looked at to find out the size of what is then
    /// left out.
    looks: u64,
    /// Windows makes one in a tenth of a second, and a dependency tree can be
    /// made of thousands.
    links: u64,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            bytes: 2 * 1024 * 1024 * 1024,
            entries: 50_000,
            looks: 250_000,
            links: if cfg!(windows) { 200 } else { 50_000 },
        }
    }
}

impl Budget {
    /// Takes the size of `source` off, unless it is more than is left.
    fn admits(&mut self, source: &Path) -> io::Result<bool> {
        let mut bytes = 0;
        let mut entries = 0;
        let mut links = 0;
        let mut pending = vec![source.to_path_buf()];
        while let Some(path) = pending.pop() {
            let metadata = std::fs::symlink_metadata(&path)?;
            entries += 1;
            self.looks = self.looks.saturating_sub(1);
            if metadata.is_file() {
                bytes += metadata.len();
            } else if metadata.is_symlink() {
                links += 1;
            }
            let fits = bytes <= self.bytes && entries <= self.entries && links <= self.links;
            if !fits || self.looks == 0 {
                return Ok(false);
            }
            if metadata.is_dir() {
                for entry in std::fs::read_dir(&path)? {
                    pending.push(entry?.path());
                }
            }
        }
        self.bytes -= bytes;
        self.entries -= entries;
        self.links -= links;
        Ok(true)
    }
}

/// Copies and links into `worktree`, just made and empty but for what Git put
/// there, what `main_git`'s checkout has and ignores.
///
/// What is already in the worktree is kept, and nothing is written outside it.
pub(crate) async fn carry(
    main_git: GitBinary,
    worktree_git: GitBinary,
    shared: Vec<String>,
    budget: Budget,
) -> Result<CarriedFiles> {
    let main = main_git.working_directory().to_path_buf();
    let worktree = worktree_git.working_directory().to_path_buf();
    let mut carried = CarriedFiles::default();
    // A bare repository has no files of its own to bring.
    if main == worktree || !main.join(".git").exists() {
        return Ok(carried);
    }

    let mut directories = BTreeSet::new();
    for path in shared.iter().take(MAX_SHARED_DIRECTORIES) {
        match relative_path(path) {
            Some(path) if below(&main, &path).is_dir() => {
                directories.insert(path);
            }
            Some(_) => {}
            None => carried.skip(path, SkipReason::NotInside),
        }
    }
    let ignored = ignored_of(&main_git, directories.iter()).await?;
    // Not told: the setting is for every repository, and this one may well
    // track a directory that another ignores.
    directories.retain(|path| ignored.contains(path));
    if cfg!(windows) {
        for (path, reason) in in_some_commit(&main_git, &directories).await {
            directories.remove(&path);
            carried.skip(&path, reason);
        }
    }

    let included = match included_paths(&main_git, &main).await {
        Ok(included) => included,
        Err(error) => {
            carried.skip(
                "the files .worktreeinclude names",
                SkipReason::Failed(format!("{error:#}")),
            );
            BTreeSet::new()
        }
    };

    let mut carried = smol::unblock(move || {
        let included: Vec<String> = included
            .iter()
            .flat_map(|path| beside_shared(&main, path, &directories))
            .collect();
        link_and_copy(&main, &worktree, &directories, &included, budget, carried)
    })
    .await;

    if let Err(error) = keep_ignored(&worktree_git, &carried.linked).await {
        log::warn!("the shared directories of a new worktree may show as untracked: {error:#}");
    }
    carried.copied.sort();
    Ok(carried)
}

/// `path`, or what is in it when some of that is shared: the shared part is a
/// link in the worktree, and the rest goes next to it.
fn beside_shared(main: &Path, path: &str, directories: &BTreeSet<String>) -> Vec<String> {
    if is_within_any(path, directories) {
        return Vec::new();
    }
    let inside = format!("{path}/");
    if !directories.iter().any(|shared| shared.starts_with(&inside)) {
        return vec![path.to_string()];
    }
    let Some(entries) = std::fs::read_dir(below(main, path)).log_err() else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.log_err()?.file_name().into_string().ok())
        // The mark of another worktree, which has one directory.
        .filter(|name| name != ".git")
        .flat_map(|name| beside_shared(main, &format!("{inside}{name}"), directories))
        .collect()
}

/// Takes the junctions out of `directory` that lead out of it, and gives them
/// back with where they led: a Git that takes a junction for a directory would
/// delete what is in there along with the worktree.
#[cfg(windows)]
pub(crate) fn detach_junctions(directory: &Path) -> io::Result<Vec<(PathBuf, PathBuf)>> {
    let mut detached = Vec::new();
    let result = detach_junctions_into(&mut detached, directory);
    if result.is_err() {
        attach_junctions(&detached);
    }
    result.map(|()| detached)
}

#[cfg(windows)]
fn detach_junctions_into(
    detached: &mut Vec<(PathBuf, PathBuf)>,
    directory: &Path,
) -> io::Result<()> {
    let mut pending = vec![directory.to_path_buf()];
    while let Some(parent) = pending.pop() {
        // Something still running in there may take away what was just listed.
        let Some(entries) = unless_gone(std::fs::read_dir(&parent))? else {
            continue;
        };
        for entry in entries {
            let entry = entry?;
            let Some(kind) = unless_gone(entry.file_type())? else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_symlink()
                && let Ok(points_to) = std::fs::read_link(&path)
                && points_to.is_absolute()
                && path.is_dir()
            {
                let points_to = SanitizedPath::new(&points_to).as_path().to_path_buf();
                if points_to.starts_with(directory) {
                    continue;
                }
                if unless_gone(std::fs::remove_dir(&path))?.is_some() {
                    detached.push((path, points_to));
                }
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn unless_gone<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Returns those that could not be put back.
#[cfg(windows)]
pub(crate) fn attach_junctions(detached: &[(PathBuf, PathBuf)]) -> Vec<PathBuf> {
    detached
        .iter()
        .filter(|(path, points_to)| link_directory(points_to, path).log_err().is_none())
        .map(|(path, _)| path.clone())
        .collect()
}

/// Takes away what `git worktree remove` leaves behind on Windows, where it
/// passes over a linked directory: the links, never what they lead to. A file
/// that Git could not delete stays, with the directories it is in.
///
/// Returns whether `directory` is gone.
pub(crate) fn remove_left_links(directory: &Path) -> io::Result<bool> {
    let mut is_empty = true;
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        is_empty &= if kind.is_symlink() {
            // Windows removes a link to a directory as one.
            std::fs::remove_dir(&path)
                .or_else(|_| std::fs::remove_file(&path))
                .is_ok()
        } else {
            kind.is_dir() && remove_left_links(&path)?
        };
    }
    if is_empty {
        std::fs::remove_dir(directory)?;
    }
    Ok(is_empty)
}

/// Deletes what is left at `directory` once the programs in there let go of it,
/// and gives up on that after two seconds. Returns whether no file is left: an
/// empty directory is in nobody's way, not even in that of a new worktree.
#[cfg(windows)]
pub(crate) fn clear_emptied(directory: &Path) -> bool {
    for _ in 0..20 {
        if !directory.exists() || remove_left_links(directory).unwrap_or(false) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    !holds_files(directory)
}

#[cfg(windows)]
fn holds_files(directory: &Path) -> bool {
    let Ok(mut entries) = std::fs::read_dir(directory) else {
        return directory.exists();
    };
    entries.any(|entry| {
        !entry.is_ok_and(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_dir()) && !holds_files(&entry.path())
        })
    })
}

fn link_and_copy(
    main: &Path,
    worktree: &Path,
    directories: &BTreeSet<String>,
    included: &[String],
    mut budget: Budget,
    mut carried: CarriedFiles,
) -> CarriedFiles {
    let resolved_worktree = std::fs::canonicalize(worktree).ok();
    // A worktree can be made inside an ignored directory of its own repository.
    let holds_worktree = |source: &Path| {
        std::fs::canonicalize(source)
            .ok()
            .zip(resolved_worktree.as_ref())
            .is_some_and(|(source, worktree)| worktree.starts_with(source))
    };

    for path in directories {
        let source = below(main, path);
        if holds_worktree(&source) {
            continue;
        }
        match place_for(worktree, path) {
            Ok(Some(target)) => match link_directory(&source, &target) {
                Ok(()) => carried.linked.push(path.clone()),
                Err(error) => carried.skip(path, SkipReason::Failed(error.to_string())),
            },
            Ok(None) => {}
            Err(error) => carried.skip(path, SkipReason::Failed(error.to_string())),
        }
    }
    let mut links = Vec::new();
    for path in included {
        let source = below(main, path);
        if holds_worktree(&source) {
            continue;
        }
        let copied = place_for(worktree, path).and_then(|target| {
            let Some(target) = target else {
                return Ok(None);
            };
            if !budget.admits(&source)? {
                return Ok(Some(false));
            }
            let links_before = links.len();
            copy(&source, &target, &mut links).inspect_err(|_| {
                links.truncate(links_before);
                // Half a directory reads as a whole one to the tools that use it.
                if target.is_dir() {
                    std::fs::remove_dir_all(&target).log_err();
                }
            })?;
            Ok(Some(true))
        });
        match copied {
            Ok(Some(true)) => carried.copied.push(path.clone()),
            Ok(Some(false)) => carried.skip(path, SkipReason::TooLarge),
            Ok(None) => {}
            Err(error) => carried.skip(path, SkipReason::Failed(error.to_string())),
        }
    }
    for (path, error) in copy_links(main, worktree, links) {
        carried.skip(&path, SkipReason::Failed(error.to_string()));
    }
    carried
}

/// `path` as a relative one with forward slashes, or `None` when it does not
/// stay inside the repository or reaches into `.git`.
fn relative_path(path: &str) -> Option<String> {
    let path = path.trim().replace('\\', "/");
    let path = path.strip_prefix("./").unwrap_or(&path);
    let path = path.trim_end_matches('/');
    let stays_inside = !path.is_empty()
        && path.split('/').all(|component| {
            !component.is_empty()
                && component != "."
                && component != ".."
                && !component.eq_ignore_ascii_case(".git")
                // A drive, or an alternate stream of a file.
                && !(cfg!(windows) && component.contains(':'))
        });
    stays_inside.then(|| path.to_string())
}

fn below(root: &Path, path: &str) -> PathBuf {
    let mut joined = root.to_path_buf();
    joined.extend(path.split('/'));
    joined
}

fn is_within_any(path: &str, directories: &BTreeSet<String>) -> bool {
    directories.contains(path)
        || path
            .match_indices('/')
            .any(|(end, _)| directories.contains(&path[..end]))
}

/// The ignored paths of the main checkout that its `.worktreeinclude` names,
/// without those inside a directory it names as a whole.
async fn included_paths(git: &GitBinary, main: &Path) -> Result<BTreeSet<String>> {
    let include_file = main.join(INCLUDE_FILE);
    let Ok(metadata) = std::fs::symlink_metadata(&include_file) else {
        return Ok(BTreeSet::new());
    };
    anyhow::ensure!(metadata.is_file(), mark("it is not a file"));
    anyhow::ensure!(
        metadata.len() <= MAX_INCLUDE_FILE_BYTES,
        mark("it is too large")
    );
    let text = std::fs::read_to_string(&include_file).context(mark("it could not be read"))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let patterns = patterns(main, text)?;

    // An ignored directory is listed as one entry, so that a pattern for
    // `.env` does not go looking for one in every dependency.
    let listed = list_files(git, &["--exclude-standard", "--directory"], &[]).await?;
    let mut ignored_directories = BTreeSet::new();
    let mut included = BTreeSet::new();
    for entry in &listed {
        let (path, is_directory) = match entry.strip_suffix('/') {
            Some(path) => (path, true),
            None => (entry.as_str(), false),
        };
        if patterns
            .matched_path_or_any_parents(path, is_directory)
            .is_ignore()
        {
            included.insert(path.to_string());
        } else if is_directory {
            ignored_directories.insert(path.to_string());
        }
    }

    // Unless a pattern says itself that it is about files in there.
    let reached_into: Vec<&str> = text
        .lines()
        .filter_map(literal_directory)
        .filter(|directory| relative_path(directory).as_deref() == Some(*directory))
        .filter(|directory| is_within_any(directory, &ignored_directories))
        .collect();
    if !reached_into.is_empty() {
        let exclude_from = format!("--exclude-from={INCLUDE_FILE}");
        included.extend(list_files(git, &[&exclude_from], &reached_into).await?);
    }

    // Before anything is left out for being in another: Git also lists a
    // directory that has nothing but ignored files, and does not ignore it.
    let ignored = ignored_of(git, included.iter()).await?;
    included.retain(|path| ignored.contains(path));
    let inside_another: Vec<String> = included
        .iter()
        .filter(|path| {
            path.match_indices('/')
                .any(|(end, _)| included.contains(&path[..end]))
        })
        .cloned()
        .collect();
    for path in inside_another {
        included.remove(&path);
    }
    included.retain(|path| relative_path(path).as_ref() == Some(path));
    Ok(included)
}

fn patterns(root: &Path, text: &str) -> Result<Gitignore> {
    let mut builder = GitignoreBuilder::new(root);
    for line in text.lines() {
        if let Err(error) = builder.add_line(None, line) {
            log::warn!("{INCLUDE_FILE}: leaving out {line:?}: {error}");
        }
    }
    Ok(builder.build()?)
}

/// The part of an anchored pattern that names a file or directory outright, to
/// look for its matches in.
fn literal_directory(line: &str) -> Option<&str> {
    let pattern = line.trim_end();
    if pattern.starts_with(['#', '!']) {
        return None;
    }
    let pattern = pattern.trim_matches('/');
    if !pattern.contains('/') {
        return None;
    }
    let literal_end = pattern
        .find(['*', '?', '[', '\\'])
        .map_or(pattern.len(), |at| {
            pattern[..at].rfind('/').unwrap_or_default()
        });
    Some(&pattern[..literal_end]).filter(|literal| !literal.is_empty())
}

async fn list_files(git: &GitBinary, options: &[&str], paths: &[&str]) -> Result<Vec<String>> {
    let mut args = vec![
        "--literal-pathspecs",
        "ls-files",
        "-z",
        "--others",
        "--ignored",
    ];
    args.extend(options);
    args.push("--");
    args.extend(paths);
    let output = git.build_command(&args).output().await?;
    anyhow::ensure!(
        output.status.success(),
        "git ls-files failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(nul_separated(&output.stdout))
}

/// A path that is not UTF-8 is left out: it could not be named to anyone.
fn nul_separated(output: &[u8]) -> Vec<String> {
    output
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .filter_map(|path| std::str::from_utf8(path).ok())
        .map(str::to_string)
        .collect()
}

/// Those of `paths` that Git ignores in `git`'s checkout. A tracked path is
/// not one of them, whatever the patterns say.
async fn ignored_of(
    git: &GitBinary,
    paths: impl Iterator<Item = &String>,
) -> Result<HashSet<String>> {
    let paths: Vec<&String> = paths.collect();
    let mut ignored = HashSet::default();
    let mut pending = vec![paths.as_slice()];
    while let Some(paths) = pending.pop() {
        match ask_ignored(git, paths).await {
            Ok(answer) => ignored.extend(answer),
            // Git answers nothing at all when one of them is in a submodule.
            Err(error) => match paths {
                [] => {}
                [path] => log::warn!("not known to be ignored: {path}: {error:#}"),
                _ => {
                    let (first, rest) = paths.split_at(paths.len() / 2);
                    pending.extend([first, rest]);
                }
            },
        }
    }
    Ok(ignored)
}

async fn ask_ignored(git: &GitBinary, paths: &[&String]) -> Result<HashSet<String>> {
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    if input.is_empty() {
        return Ok(HashSet::default());
    }
    let mut child = git
        .build_command(&["check-ignore", "-z", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().context("no standard input")?;
    let mut stdout = child.stdout.take().context("no standard output")?;
    let mut output = Vec::new();
    // Together: Git answers as it reads, and stops reading once its answers
    // fill the pipe.
    let (written, read) = futures::join!(
        async move {
            stdin.write_all(&input).await?;
            stdin.close().await
        },
        stdout.read_to_end(&mut output)
    );
    written?;
    read?;
    let status = child.status().await?;
    // 1 is its answer for "none of them".
    anyhow::ensure!(
        matches!(status.code(), Some(0 | 1)),
        "git check-ignore failed: {status}"
    );
    Ok(nul_separated(&output).into_iter().collect())
}

/// Those of `directories` that a commit has files in, and why each is not to be
/// shared.
async fn in_some_commit(
    git: &GitBinary,
    directories: &BTreeSet<String>,
) -> Vec<(String, SkipReason)> {
    let search = async {
        let all: Vec<&String> = directories.iter().collect();
        if all.is_empty() || !has_history(git, &all).await? {
            return Ok(Vec::new());
        }
        let mut found = Vec::new();
        for path in all {
            if has_history(git, &[path]).await? {
                found.push((path.clone(), SkipReason::TrackedElsewhere));
            }
        }
        anyhow::Ok(found)
    };
    let timer = git.executor().timer(HISTORY_DEADLINE);
    let reason = match select(pin!(search), pin!(timer)).await {
        Either::Left((Ok(found), _)) => return found,
        Either::Left((Err(error), _)) => format!("{error:#}"),
        Either::Right(((), _)) => {
            "looking for commits that have files in it took too long".to_string()
        }
    };
    directories
        .iter()
        .map(|path| (path.clone(), SkipReason::Failed(reason.clone())))
        .collect()
}

async fn has_history(git: &GitBinary, paths: &[&String]) -> Result<bool> {
    // In full: Git else passes over the commits of a merged branch that ended up
    // changing nothing in there.
    let mut args = ["log", "--all", "--full-history", "-1", "--format=%H", "--"]
        .map(str::to_string)
        .to_vec();
    // `Cache` is the same directory as `cache` here.
    args.extend(paths.iter().map(|path| format!(":(icase,literal){path}")));
    let output = git.build_command(&args).kill_on_drop(true).output().await?;
    anyhow::ensure!(
        output.status.success(),
        "git log failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(!output.stdout.is_empty())
}

/// Has Git ignore the links as it does the directories they stand for: a
/// pattern such as `target/` is not about a link of that name.
async fn keep_ignored(worktree_git: &GitBinary, linked: &[String]) -> Result<()> {
    if linked.is_empty() {
        return Ok(());
    }
    let exclude_file = worktree_git
        .run(&["rev-parse", "--git-path", "info/exclude"])
        .await?;
    let exclude_file = worktree_git.working_directory().join(exclude_file.trim());
    // Held until the new file is in place, so that worktrees made at once keep
    // each other's lines.
    let lock_path = exclude_file.with_file_name("exclude.zode-lock");
    let _lock = smol::unblock(move || lock(&lock_path))
        .await
        .context("locking the exclude file")?;
    let ignored = ignored_of(worktree_git, linked.iter()).await?;
    let shown: Vec<&String> = linked
        .iter()
        .filter(|path| !ignored.contains(*path))
        .collect();
    if shown.is_empty() {
        return Ok(());
    }
    let mut text = match std::fs::read_to_string(&exclude_file) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    // The file stays as the user writes it: its line endings, and no newline at
    // its end when it had none.
    let line_ending = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let ends_open = !text.is_empty() && !text.ends_with('\n');
    if ends_open {
        text.push_str(line_ending);
    }
    for path in shown {
        text.push('/');
        for character in path.chars() {
            if matches!(character, '*' | '?' | '[' | '\\' | ' ') {
                text.push('\\');
            }
            text.push(character);
        }
        text.push_str(line_ending);
    }
    if ends_open {
        text.truncate(text.len() - line_ending.len());
    }
    replace_file(&exclude_file, &text)?;
    Ok(())
}

/// The lock on the file at `path`, which the system lets go of when the file is
/// closed, after a crash too.
fn lock(path: &Path) -> io::Result<File> {
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory)?;
    }
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

/// Writes `text` beside the file and renames that into its place: whatever stops
/// the writing, the file holds the old content or the new.
fn replace_file(path: &Path, text: &str) -> io::Result<()> {
    // A link, into the user's dotfiles for one, stays a link.
    let path = match std::fs::canonicalize(path) {
        Ok(real) => real,
        Err(error) if error.kind() == io::ErrorKind::NotFound => path.to_path_buf(),
        Err(error) => return Err(error),
    };
    let permissions = match std::fs::metadata(&path) {
        Ok(metadata) => Some(metadata.permissions()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    // A rename would replace a file that is not to be written.
    if permissions.as_ref().is_some_and(Permissions::readonly) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".zode-new");
    let new = path.with_file_name(name);
    let written = (|| {
        let mut file = File::create(&new)?;
        file.write_all(text.as_bytes())?;
        if let Some(permissions) = permissions {
            file.set_permissions(permissions)?;
        }
        file.sync_all()?;
        drop(file);
        std::fs::rename(&new, &path)
    })();
    if written.is_err() {
        std::fs::remove_file(&new).log_err();
    }
    written
}

/// Where `path` goes below `worktree`, with the directories above it made.
/// `None` when something is there already.
///
/// The commit checked out may have a link where the main checkout has a
/// directory, and what is written through it lands wherever it points.
fn place_for(worktree: &Path, path: &str) -> io::Result<Option<PathBuf>> {
    let mut place = worktree.to_path_buf();
    let mut components = path.split('/').peekable();
    while let Some(component) = components.next() {
        place.push(component);
        let is_last = components.peek().is_none();
        match std::fs::symlink_metadata(&place) {
            Ok(_) if is_last => return Ok(None),
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(io::Error::other(format!(
                    "{} is not a directory in the new worktree",
                    place.display()
                )));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if !is_last {
                    std::fs::create_dir(&place)?;
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(Some(place))
}

/// A link to make once all there is to lead to has been copied.
struct PendingLink {
    source: PathBuf,
    target: PathBuf,
}

fn copy(source_root: &Path, target_root: &Path, links: &mut Vec<PendingLink>) -> io::Result<()> {
    let mut pending = vec![(source_root.to_path_buf(), target_root.to_path_buf())];
    while let Some((source, target)) = pending.pop() {
        let file_type = std::fs::symlink_metadata(&source)?.file_type();
        if file_type.is_symlink() {
            links.push(PendingLink { source, target });
        } else if file_type.is_dir() {
            std::fs::create_dir(&target)?;
            for entry in std::fs::read_dir(&source)? {
                let entry = entry?;
                // The mark of another worktree, which has one directory.
                if entry.file_name() == ".git" && entry.file_type()?.is_file() {
                    continue;
                }
                pending.push((entry.path(), target.join(entry.file_name())));
            }
        } else if file_type.is_file() {
            std::fs::copy(&source, &target)?;
        }
    }
    Ok(())
}

/// Makes `links` in `worktree`. One that leads to something in `main` leads to
/// the worktree's own when it has that, such as another package of the
/// repository: what is changed through it would else be changed in `main`.
fn copy_links(main: &Path, worktree: &Path, links: Vec<PendingLink>) -> Vec<(String, io::Error)> {
    let to_be_made: HashSet<PathBuf> = links.iter().map(|link| link.target.clone()).collect();
    let mut failed = Vec::new();
    for PendingLink { source, target } in links {
        let made = std::fs::read_link(&source).and_then(|points_to| {
            let points_to = SanitizedPath::new(&points_to).as_path();
            let in_worktree = points_to
                .strip_prefix(main)
                .ok()
                .map(|inside| worktree.join(inside))
                .filter(|own| {
                    own.exists() || own.ancestors().any(|above| to_be_made.contains(above))
                });
            copy_link(
                &source,
                in_worktree.as_deref().unwrap_or(points_to),
                &target,
            )
        });
        if let Err(error) = made {
            let path = target.strip_prefix(worktree).unwrap_or(&target);
            failed.push((path.to_string_lossy().replace('\\', "/"), error));
        }
    }
    failed
}

#[cfg(not(windows))]
fn copy_link(_source: &Path, points_to: &Path, target: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(points_to, target)
}

#[cfg(windows)]
fn copy_link(source: &Path, points_to: &Path, target: &Path) -> io::Result<()> {
    if source.is_dir() && points_to.is_absolute() {
        link_directory(points_to, target)
    } else if source.is_dir() {
        std::os::windows::fs::symlink_dir(points_to, target)
    } else {
        std::os::windows::fs::symlink_file(points_to, target)
    }
}

#[cfg(not(windows))]
fn link_directory(source: &Path, target: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(source, target)
}

/// A junction, since a symlink takes rights most users do not have.
#[cfg(windows)]
#[allow(clippy::disallowed_methods, reason = "called off the main thread")]
fn link_directory(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::process::CommandExt as _;

    let output = util::command::new_std_command("cmd")
        // Not as arguments, in which `cmd` would act on an `&` or a `%`.
        .env("ZODE_LINK", target)
        .env("ZODE_LINK_TO", source)
        .raw_arg(r#"/D /V:ON /S /C "mklink /J "!ZODE_LINK!" "!ZODE_LINK_TO!"""#)
        .stdin(std::process::Stdio::null())
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "making a junction failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::{GitRepository as _, RealGitRepository};
    use gpui::TestAppContext;

    struct Checkouts {
        _root: tempfile::TempDir,
        main: PathBuf,
        worktree: PathBuf,
    }

    fn write(root: &Path, path: &str, text: &str) {
        let path = below(root, path);
        std::fs::create_dir_all(path.parent().expect("a file has a directory")).expect("a dir");
        std::fs::write(path, text).expect("a file");
    }

    fn read(root: &Path, path: &str) -> Option<String> {
        std::fs::read_to_string(below(root, path)).ok()
    }

    #[allow(clippy::disallowed_methods, reason = "a test may block")]
    fn git(directory: &Path, args: &[&str]) -> String {
        let output = util::command::new_std_command("git")
            .current_dir(directory)
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
            .args(["-c", "core.excludesFile="])
            .args(args)
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// A repository whose main checkout has `files`, and a worktree of it.
    fn checkouts(ignore: &str, tracked: &[(&str, &str)], untracked: &[(&str, &str)]) -> Checkouts {
        let root = tempfile::tempdir().expect("a temporary directory");
        let main = root.path().join("main");
        std::fs::create_dir(&main).expect("a dir");
        git(&main, &["init", "-q"]);
        write(&main, ".gitignore", ignore);
        for (path, text) in tracked {
            write(&main, path, text);
        }
        git(&main, &["add", "-f", "."]);
        git(&main, &["commit", "-q", "-m", "first"]);
        for (path, text) in untracked {
            write(&main, path, text);
        }
        let worktree = root.path().join("work & tree %PATH%").join("made");
        let made = worktree.to_string_lossy().into_owned();
        git(&main, &["worktree", "add", "-q", "-b", "made", &made]);
        Checkouts {
            _root: root,
            main,
            worktree,
        }
    }

    impl Checkouts {
        async fn carry(
            &self,
            shared: &[&str],
            budget: Budget,
            cx: &mut TestAppContext,
        ) -> CarriedFiles {
            cx.executor().allow_parking();
            let git_in = |directory: &Path| {
                GitBinary::new(
                    "git".into(),
                    directory.to_path_buf(),
                    self.main.join(".git"),
                    cx.executor(),
                    true,
                )
            };
            carry(
                git_in(&self.main),
                git_in(&self.worktree),
                shared.iter().map(|path| path.to_string()).collect(),
                budget,
            )
            .await
            .expect("the files are carried")
        }

        fn untracked_in_worktree(&self) -> String {
            git(&self.worktree, &["status", "--porcelain"])
        }
    }

    #[gpui::test]
    async fn named_files_are_copied_and_no_others(cx: &mut TestAppContext) {
        let checkouts = checkouts(
            ".env*\n/cache/\n/.idea/\nnode_modules/\n",
            &[("src/main.rs", "fn main() {}")],
            &[
                (".env", "root"),
                (".env.local", "local"),
                ("packages/api/.env", "nested"),
                ("node_modules/dependency/.env", "not ours"),
                ("cache/data/index", "cached"),
                (".idea/workspace.xml", "layout"),
                (".idea/runConfigurations/app.xml", "run"),
                ("notes.txt", "untracked, not ignored"),
                (
                    INCLUDE_FILE,
                    "# secrets\r\n\r\n.env*\n!.env.local\ncache/\n.idea/runConfigurations/*.xml\nnotes.txt\n",
                ),
            ],
        );

        let carried = checkouts.carry(&[], Budget::default(), cx).await;

        assert_eq!(
            carried.copied,
            [
                ".env",
                ".idea/runConfigurations/app.xml",
                "cache",
                "packages/api/.env"
            ]
        );
        assert_eq!(carried.skipped, []);
        let worktree = &checkouts.worktree;
        assert_eq!(read(worktree, ".env").as_deref(), Some("root"));
        assert_eq!(
            read(worktree, "packages/api/.env").as_deref(),
            Some("nested")
        );
        assert_eq!(
            read(worktree, "cache/data/index").as_deref(),
            Some("cached")
        );
        assert_eq!(read(worktree, ".env.local"), None);
        assert_eq!(read(worktree, ".idea/workspace.xml"), None);
        assert!(!worktree.join("node_modules").exists());
        assert_eq!(
            read(worktree, "notes.txt"),
            None,
            "it would show as a change"
        );
        assert_eq!(checkouts.untracked_in_worktree(), "");
    }

    #[gpui::test]
    async fn a_directory_of_nothing_but_ignored_files_is_brought_file_by_file(
        cx: &mut TestAppContext,
    ) {
        let checkouts = checkouts(
            ".env*\n",
            &[("a", "")],
            &[
                (INCLUDE_FILE, "\u{feff}config/\n../outside/x\n"),
                ("config/.env", "one"),
                ("config/deep/.env.local", "two"),
            ],
        );
        let carried = checkouts.carry(&[], Budget::default(), cx).await;
        assert_eq!(carried.copied, ["config/.env", "config/deep/.env.local"]);
        assert_eq!(carried.skipped, []);
        assert_eq!(
            read(&checkouts.worktree, "config/deep/.env.local").as_deref(),
            Some("two")
        );
    }

    #[gpui::test]
    async fn an_include_file_that_cannot_be_read_is_told(cx: &mut TestAppContext) {
        let checkouts = checkouts(".env\n", &[("a", "")], &[(".env", "one")]);
        std::fs::write(checkouts.main.join(INCLUDE_FILE), [0xff, 0xfe, b'.']).expect("a file");
        let carried = checkouts.carry(&[], Budget::default(), cx).await;
        assert!(carried.copied.is_empty());
        let problem = carried.problem().expect("it is told");
        assert!(problem.contains(".worktreeinclude"), "{problem}");
    }

    #[gpui::test]
    async fn what_is_beside_a_shared_directory_is_still_copied(cx: &mut TestAppContext) {
        let checkouts = checkouts(
            "/vendor/\n",
            &[("a", "")],
            &[
                (INCLUDE_FILE, "/vendor/\n"),
                ("vendor/cache/big", "shared"),
                ("vendor/lib/x", "copied"),
            ],
        );
        let carried = checkouts
            .carry(&["vendor/cache"], Budget::default(), cx)
            .await;
        assert_eq!(carried.linked, ["vendor/cache"]);
        assert_eq!(carried.copied, ["vendor/lib"]);
        write(&checkouts.worktree, "vendor/cache/big", "changed");
        write(&checkouts.worktree, "vendor/lib/x", "changed");
        assert_eq!(
            read(&checkouts.main, "vendor/cache/big").as_deref(),
            Some("changed")
        );
        assert_eq!(
            read(&checkouts.main, "vendor/lib/x").as_deref(),
            Some("copied")
        );
    }

    #[gpui::test]
    async fn a_link_inside_a_copied_directory_leads_to_the_copy(cx: &mut TestAppContext) {
        let checkouts = checkouts(
            "/node_modules/\n",
            &[("a", "")],
            &[
                (INCLUDE_FILE, "/node_modules/\n"),
                ("node_modules/.store/left/index.js", "original"),
            ],
        );
        link_directory(
            &below(&checkouts.main, "node_modules/.store/left"),
            &below(&checkouts.main, "node_modules/left"),
        )
        .expect("a link");
        checkouts.carry(&[], Budget::default(), cx).await;
        write(&checkouts.worktree, "node_modules/left/index.js", "changed");
        assert_eq!(
            read(&checkouts.worktree, "node_modules/.store/left/index.js").as_deref(),
            Some("changed")
        );
        assert_eq!(
            read(&checkouts.main, "node_modules/.store/left/index.js").as_deref(),
            Some("original")
        );
    }

    #[cfg(windows)]
    #[gpui::test]
    async fn junctions_out_of_a_worktree_are_taken_off_and_put_back(cx: &mut TestAppContext) {
        let checkouts = checkouts("/target/\n", &[("a", "")], &[("target/x", "kept")]);
        checkouts.carry(&["target"], Budget::default(), cx).await;
        let link = checkouts.worktree.join("target");
        let detached = detach_junctions(&checkouts.worktree).expect("they are taken off");
        assert_eq!(detached.len(), 1);
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert_eq!(read(&checkouts.main, "target/x").as_deref(), Some("kept"));
        assert_eq!(attach_junctions(&detached), Vec::<PathBuf>::new());
        assert_eq!(
            read(&checkouts.worktree, "target/x").as_deref(),
            Some("kept")
        );
    }

    /// Checking `tracked` out in the worktree would write through a junction.
    #[cfg(windows)]
    #[gpui::test]
    async fn a_directory_some_commit_has_files_in_is_not_shared(cx: &mut TestAppContext) {
        let checkouts = checkouts("/Cache/\n/target/\n", &[("a", "")], &[]);
        git(&checkouts.main, &["checkout", "-q", "-b", "tracked"]);
        write(&checkouts.main, "Cache/keep", "the branch's");
        git(&checkouts.main, &["add", "-f", "Cache/keep"]);
        git(&checkouts.main, &["commit", "-q", "-m", "tracks it"]);
        let tracks_it = git(&checkouts.main, &["rev-parse", "HEAD"]);
        git(&checkouts.main, &["rm", "-q", "Cache/keep"]);
        git(&checkouts.main, &["commit", "-q", "-m", "no longer"]);
        git(&checkouts.main, &["checkout", "-q", "-"]);
        git(
            &checkouts.main,
            &["merge", "-q", "--no-ff", "-m", "merge", "tracked"],
        );
        git(&checkouts.main, &["branch", "-q", "-D", "tracked"]);
        write(&checkouts.main, "Cache/keep", "mine");
        write(&checkouts.main, "target/x", "built");

        let carried = checkouts
            .carry(&["cache", "target"], Budget::default(), cx)
            .await;
        assert_eq!(carried.linked, ["target"]);
        assert_eq!(
            carried.skipped,
            [SkippedPath {
                path: "cache".to_string(),
                reason: SkipReason::TrackedElsewhere
            }]
        );
        git(
            &checkouts.worktree,
            &["checkout", "-q", "--detach", tracks_it.trim()],
        );
        assert_eq!(read(&checkouts.main, "Cache/keep").as_deref(), Some("mine"));
    }

    #[gpui::test]
    async fn a_path_git_has_no_answer_for_keeps_nothing_else_back(cx: &mut TestAppContext) {
        let checkouts = checkouts(
            ".env\nnode_modules/\n",
            &[("a", "")],
            &[
                (INCLUDE_FILE, ".env\n"),
                (".env", "one"),
                ("node_modules/x", "package"),
            ],
        );
        let module = checkouts.main.join("module");
        std::fs::create_dir(&module).expect("a dir");
        git(&module, &["init", "-q"]);
        git(&module, &["commit", "-q", "--allow-empty", "-m", "first"]);
        git(&checkouts.main, &["add", "module"]);
        write(&module, "node_modules/x", "package");

        let carried = checkouts
            .carry(
                &["module/node_modules", "node_modules"],
                Budget::default(),
                cx,
            )
            .await;
        assert_eq!(carried.linked, ["node_modules"]);
        assert_eq!(carried.copied, [".env"]);
    }

    #[gpui::test]
    async fn a_link_to_another_package_leads_to_the_worktrees_own(cx: &mut TestAppContext) {
        let checkouts = checkouts(
            "node_modules/\n",
            &[("packages/b/index.js", "original")],
            &[
                (INCLUDE_FILE, "node_modules/\n"),
                ("packages/a/node_modules/x", ""),
                ("elsewhere/node_modules/x", ""),
            ],
        );
        for (from, to) in [
            ("packages/a/node_modules/b", "packages/b"),
            ("packages/a/node_modules/c", "elsewhere"),
        ] {
            link_directory(&below(&checkouts.main, to), &below(&checkouts.main, from))
                .expect("a link");
        }
        let carried = checkouts.carry(&[], Budget::default(), cx).await;
        assert_eq!(carried.skipped, []);
        write(
            &checkouts.worktree,
            "packages/a/node_modules/b/index.js",
            "changed",
        );
        assert_eq!(
            read(&checkouts.worktree, "packages/b/index.js").as_deref(),
            Some("changed")
        );
        assert_eq!(
            read(&checkouts.main, "packages/b/index.js").as_deref(),
            Some("original")
        );
        assert!(
            checkouts
                .worktree
                .join("packages/a/node_modules/c/node_modules/x")
                .exists()
        );
    }

    #[gpui::test]
    async fn a_tree_of_more_links_than_can_be_made_in_time_is_left_out(cx: &mut TestAppContext) {
        let checkouts = checkouts(
            "node_modules/\n",
            &[("b/index.js", "")],
            &[(INCLUDE_FILE, "node_modules/\n"), ("node_modules/x", "")],
        );
        link_directory(
            &checkouts.main.join("b"),
            &below(&checkouts.main, "node_modules/b"),
        )
        .expect("a link");
        let budget = Budget {
            links: 0,
            ..Budget::default()
        };
        let carried = checkouts.carry(&[], budget, cx).await;
        assert_eq!(
            carried.skipped,
            [SkippedPath {
                path: "node_modules".to_string(),
                reason: SkipReason::TooLarge
            }]
        );
        assert!(!checkouts.worktree.join("node_modules").exists());
    }

    #[gpui::test]
    async fn a_worktree_git_does_not_remove_keeps_its_shared_directories(cx: &mut TestAppContext) {
        let checkouts = checkouts("/target/\n", &[("a", "")], &[("target/x", "kept")]);
        checkouts.carry(&["target"], Budget::default(), cx).await;
        write(&checkouts.worktree, "a", "changed");
        let repository = RealGitRepository::new(
            &checkouts.main.join(".git"),
            None,
            Some("git".into()),
            cx.executor(),
        )
        .expect("a repository");
        repository
            .remove_worktree(checkouts.worktree.clone(), false)
            .await
            .expect_err("it has a change");
        assert_eq!(
            read(&checkouts.worktree, "target/x").as_deref(),
            Some("kept")
        );
    }

    /// On Windows that keeps its directory from being deleted, and what the
    /// removal changes in there has Zode itself run `git status` in it.
    #[gpui::test]
    async fn a_worktree_is_removed_while_a_program_runs_in_it(cx: &mut TestAppContext) {
        let checkouts = checkouts("/target/\n", &[("a", "")], &[("target/x", "kept")]);
        checkouts.carry(&["target"], Budget::default(), cx).await;
        let repository = RealGitRepository::new(
            &checkouts.main.join(".git"),
            None,
            Some("git".into()),
            cx.executor(),
        )
        .expect("a repository");
        let mut program = program_in(&checkouts.worktree);
        let removed = repository
            .remove_worktree(checkouts.worktree.clone(), false)
            .await;
        program.kill().expect("the program runs");
        program.wait().expect("the program ends");

        removed.expect("nothing but its directory is left");
        let listed = git(&checkouts.main, &["worktree", "list", "--porcelain"]);
        assert_eq!(listed.matches("worktree ").count(), 1, "{listed}");
        assert_eq!(read(&checkouts.main, "target/x").as_deref(), Some("kept"));
    }

    #[cfg(windows)]
    #[test]
    fn a_directory_with_a_file_left_is_not_an_emptied_one() {
        let root = tempfile::tempdir().expect("a temporary directory");
        write(root.path(), "gone/inner/x", "");
        write(root.path(), "left/inner/x", "");
        std::fs::remove_file(below(root.path(), "gone/inner/x")).expect("a file");
        assert!(clear_emptied(&root.path().join("gone")));
        assert!(!root.path().join("gone").exists());
        assert!(!clear_emptied(&root.path().join("left")));
        assert_eq!(read(root.path(), "left/inner/x").as_deref(), Some(""));
    }

    /// Waits for input that never comes.
    #[allow(clippy::disallowed_methods, reason = "a test may block")]
    fn program_in(directory: &Path) -> std::process::Child {
        util::command::new_std_command("git")
            .current_dir(directory)
            .args(["hash-object", "--stdin"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("git runs")
    }

    #[test]
    fn the_mark_of_a_nested_checkout_is_not_brought() {
        let root = tempfile::tempdir().expect("a temporary directory");
        for path in ["vendor/.git", "vendor/lib/x", "vendor/cache/x"] {
            write(root.path(), path, "");
        }
        let shared = BTreeSet::from(["vendor/cache".to_string()]);
        assert_eq!(
            beside_shared(root.path(), "vendor", &shared),
            ["vendor/lib"]
        );
    }

    #[gpui::test]
    async fn what_git_checked_out_is_kept(cx: &mut TestAppContext) {
        let checkouts = checkouts(
            "config/\n",
            &[("config/app.toml", "committed")],
            &[(INCLUDE_FILE, "config/\nconfig/local.toml\n")],
        );
        write(&checkouts.main, "config/app.toml", "edited");
        write(&checkouts.main, "config/local.toml", "mine");

        let carried = checkouts.carry(&["config"], Budget::default(), cx).await;

        assert_eq!(carried.linked, Vec::<String>::new());
        assert_eq!(
            read(&checkouts.worktree, "config/app.toml").as_deref(),
            Some("committed")
        );
        assert_eq!(carried.copied, ["config/local.toml"]);
    }

    #[gpui::test]
    async fn a_shared_directory_is_one_and_the_same_and_outlives_the_worktree(
        cx: &mut TestAppContext,
    ) {
        let checkouts = checkouts(
            "node_modules/\ntarget/\n",
            &[("src/main.rs", "")],
            &[
                ("node_modules/dependency/index.js", "code"),
                ("target/debug/app", "binary"),
                (INCLUDE_FILE, "node_modules/\n"),
            ],
        );

        let carried = checkouts
            .carry(
                &["node_modules/", "./target", "missing", "src"],
                Budget::default(),
                cx,
            )
            .await;

        assert_eq!(carried.linked, ["node_modules", "target"]);
        assert_eq!(carried.copied, Vec::<String>::new());
        assert_eq!(carried.skipped, []);
        write(&checkouts.worktree, "target/debug/new", "built there");
        assert_eq!(
            read(&checkouts.main, "target/debug/new").as_deref(),
            Some("built there")
        );
        assert_eq!(checkouts.untracked_in_worktree(), "");

        let repository = RealGitRepository::new(
            &checkouts.main.join(".git"),
            None,
            Some("git".into()),
            cx.executor(),
        )
        .expect("a repository");
        repository
            .remove_worktree(checkouts.worktree.clone(), false)
            .await
            .expect("the worktree is removed");
        assert!(!checkouts.worktree.exists());
        assert_eq!(
            read(&checkouts.main, "node_modules/dependency/index.js").as_deref(),
            Some("code"),
            "removing the worktree must not reach through its links"
        );
    }

    #[gpui::test]
    async fn deleting_the_worktree_outright_leaves_what_it_shares(cx: &mut TestAppContext) {
        let checkouts = checkouts("target/\n", &[], &[("target/app", "binary")]);
        let carried = checkouts.carry(&["target"], Budget::default(), cx).await;
        assert_eq!(carried.linked, ["target"]);

        std::fs::remove_dir_all(&checkouts.worktree).expect("the worktree is deleted");

        assert_eq!(
            read(&checkouts.main, "target/app").as_deref(),
            Some("binary")
        );
    }

    #[test]
    fn a_file_git_could_not_delete_is_left_where_it_is() {
        let root = tempfile::tempdir().expect("a temporary directory");
        write(root.path(), "tree/kept/open.log", "in use");
        std::fs::create_dir_all(root.path().join("tree/empty/deeper")).expect("a dir");
        let tree = root.path().join("tree");

        assert!(!remove_left_links(&tree).expect("the tree is read"));
        assert_eq!(read(&tree, "kept/open.log").as_deref(), Some("in use"));
        assert!(!tree.join("empty").exists());
    }

    fn git_in_worktree(checkouts: &Checkouts, worktree: &Path, cx: &TestAppContext) -> GitBinary {
        GitBinary::new(
            "git".into(),
            worktree.to_path_buf(),
            checkouts.main.join(".git"),
            cx.executor(),
            true,
        )
    }

    #[gpui::test]
    async fn the_users_exclude_file_keeps_its_lines_and_endings(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let checkouts = checkouts("", &[], &[]);
        let git = git_in_worktree(&checkouts, &checkouts.worktree, cx);
        for (before, after) in [
            ("", "/linked\n"),
            ("# mine\n*.log\n", "# mine\n*.log\n/linked\n"),
            ("# mine\n*.log", "# mine\n*.log\n/linked"),
            ("# mine\r\n*.log\r\n", "# mine\r\n*.log\r\n/linked\r\n"),
            ("# mine\r\n*.log", "# mine\r\n*.log\r\n/linked"),
        ] {
            write(&checkouts.main, ".git/info/exclude", before);
            keep_ignored(&git, &["linked".to_string()])
                .await
                .expect("the line is added");
            assert_eq!(
                read(&checkouts.main, ".git/info/exclude").as_deref(),
                Some(after),
                "{before:?}"
            );
        }
    }

    /// A file written in place is empty or cut short when the writing stops half
    /// way. A second name for the old file tells the two apart.
    #[gpui::test]
    async fn the_exclude_file_is_replaced_and_not_written_over(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let checkouts = checkouts("", &[], &[]);
        write(&checkouts.main, ".git/info/exclude", "# mine\n");
        let exclude = below(&checkouts.main, ".git/info/exclude");
        let old = checkouts.main.join("old-exclude");
        std::fs::hard_link(&exclude, &old).expect("a hard link");

        let git = git_in_worktree(&checkouts, &checkouts.worktree, cx);
        keep_ignored(&git, &["linked".to_string()])
            .await
            .expect("the line is added");

        assert_eq!(
            read(&checkouts.main, "old-exclude").as_deref(),
            Some("# mine\n")
        );
        assert_eq!(
            read(&checkouts.main, ".git/info/exclude").as_deref(),
            Some("# mine\n/linked\n")
        );
        assert_eq!(read(&checkouts.main, ".git/info/exclude.zode-new"), None);
    }

    #[gpui::test]
    async fn two_worktrees_made_at_once_add_a_line_once(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let checkouts = checkouts("", &[], &[]);
        let second = checkouts.main.with_file_name("second");
        git(
            &checkouts.main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "second",
                &second.to_string_lossy(),
            ],
        );
        write(&checkouts.main, ".git/info/exclude", "# mine\n");
        let first = git_in_worktree(&checkouts, &checkouts.worktree, cx);
        let second = git_in_worktree(&checkouts, &second, cx);
        let linked = ["linked".to_string()];

        let (first, second) = futures::join!(
            keep_ignored(&first, &linked),
            keep_ignored(&second, &linked)
        );
        first.expect("the first");
        second.expect("the second");

        assert_eq!(
            read(&checkouts.main, ".git/info/exclude").as_deref(),
            Some("# mine\n/linked\n")
        );
    }

    #[gpui::test]
    async fn worktrees_made_at_once_keep_each_others_lines(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let checkouts = checkouts("", &[], &[]);
        // Long enough that reading and writing it take a while.
        let mine = "# mine\n".repeat(200_000);
        write(&checkouts.main, ".git/info/exclude", &mine);
        let links: Vec<String> = (0..8).map(|index| format!("linked-{index}")).collect();

        std::thread::scope(|scope| {
            for link in &links {
                let git = git_in_worktree(&checkouts, &checkouts.worktree, cx);
                scope.spawn(move || {
                    smol::block_on(keep_ignored(&git, std::slice::from_ref(link)))
                        .expect("the line is added");
                });
            }
        });

        let text = read(&checkouts.main, ".git/info/exclude").expect("the file is there");
        let added = text.strip_prefix(&mine).expect("the user's lines are kept");
        let mut added: Vec<&str> = added.lines().collect();
        added.sort_unstable();
        let expected: Vec<String> = links.iter().map(|link| format!("/{link}")).collect();
        assert_eq!(added, expected);
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn an_exclude_file_that_is_a_link_stays_one(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let checkouts = checkouts("", &[], &[]);
        write(&checkouts.main, "dotfiles/exclude", "# mine\n");
        let exclude = below(&checkouts.main, ".git/info/exclude");
        std::fs::remove_file(&exclude).expect("git made one");
        std::os::unix::fs::symlink(checkouts.main.join("dotfiles/exclude"), &exclude)
            .expect("a link");

        let git = git_in_worktree(&checkouts, &checkouts.worktree, cx);
        keep_ignored(&git, &["linked".to_string()])
            .await
            .expect("the line is added");

        assert!(
            std::fs::symlink_metadata(&exclude)
                .expect("it is there")
                .is_symlink()
        );
        assert_eq!(
            read(&checkouts.main, "dotfiles/exclude").as_deref(),
            Some("# mine\n/linked\n")
        );
    }

    #[gpui::test]
    async fn a_shared_path_stays_inside_the_repository(cx: &mut TestAppContext) {
        let checkouts = checkouts("*\n", &[], &[]);
        write(&checkouts.main, "../outside/file", "not ours");
        let outside = checkouts.main.with_file_name("outside");
        let outside = outside.to_string_lossy();

        let carried = checkouts
            .carry(
                &["../outside", &outside, ".git", "a/../../outside", ""],
                Budget::default(),
                cx,
            )
            .await;

        assert_eq!(carried.linked, Vec::<String>::new());
        assert_eq!(carried.skipped.len(), 5);
        assert!(
            carried
                .skipped
                .iter()
                .all(|skipped| skipped.reason == SkipReason::NotInside)
        );
    }

    #[gpui::test]
    async fn nothing_is_written_through_a_link_of_the_checkout(cx: &mut TestAppContext) {
        let checkouts = checkouts(
            "config/secret\n",
            &[],
            &[("config/secret", "key"), (INCLUDE_FILE, "config/secret\n")],
        );
        let elsewhere = checkouts.main.with_file_name("elsewhere");
        std::fs::create_dir(&elsewhere).expect("a dir");
        link_directory(&elsewhere, &checkouts.worktree.join("config")).expect("a link");

        let carried = checkouts.carry(&[], Budget::default(), cx).await;

        assert_eq!(carried.copied, Vec::<String>::new());
        assert!(matches!(
            carried.skipped.as_slice(),
            [SkippedPath {
                reason: SkipReason::Failed(_),
                ..
            }]
        ));
        assert!(!elsewhere.join("secret").exists());
    }

    #[gpui::test]
    async fn what_is_too_large_is_left_out_and_the_rest_still_copied(cx: &mut TestAppContext) {
        let checkouts = checkouts(
            "big/\nsmall\n",
            &[],
            &[
                ("big/1", "x"),
                ("big/2", "x"),
                ("big/3", "x"),
                ("small", "x"),
                (INCLUDE_FILE, "big/\nsmall\n"),
            ],
        );
        let budget = Budget {
            entries: 3,
            ..Budget::default()
        };

        let carried = checkouts.carry(&[], budget, cx).await;

        assert_eq!(carried.copied, ["small"]);
        assert_eq!(
            carried.skipped,
            [SkippedPath {
                path: "big".to_string(),
                reason: SkipReason::TooLarge
            }]
        );
        assert!(!checkouts.worktree.join("big").exists());
        assert!(
            carried
                .problem()
                .is_some_and(|problem| problem.contains("without big: too large"))
        );
    }

    #[gpui::test]
    async fn a_worktree_inside_an_ignored_directory_is_not_copied_into_itself(
        cx: &mut TestAppContext,
    ) {
        let mut checkouts = checkouts("trees/\n", &[], &[(INCLUDE_FILE, "trees/\n")]);
        checkouts.worktree = checkouts.main.join("trees").join("inner");
        let made = checkouts.worktree.to_string_lossy().into_owned();
        git(
            &checkouts.main,
            &["worktree", "add", "-q", "-b", "inner", &made],
        );

        let carried = checkouts.carry(&["trees"], Budget::default(), cx).await;

        assert_eq!(carried, CarriedFiles::default());
    }
}
