use crate::commit::parse_git_diff_name_status;
use crate::stash::GitStash;
use crate::status::{DiffTreeType, GitStatus, StatusCode, TreeDiff};
use crate::worktree_files::{self, CarriedFiles};
use crate::{Oid, RunHook, SHORT_SHA_LENGTH};
use anyhow::{Context as _, Result, anyhow, bail};
use collections::HashMap;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use futures::io::BufWriter;
use futures::{AsyncWriteExt, FutureExt as _, select_biased};
use git2::{BranchType, ErrorCode};
use gpui::{AppContext as _, AsyncApp, BackgroundExecutor, SharedString, Task};
use i18n::{mark, tr_message};
use parking_lot::Mutex;
use rope::Rope;
use schemars::JsonSchema;
use serde::Deserialize;
use smallvec::SmallVec;
use smol::channel::Sender;
use smol::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use text::LineEnding;

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::sync::atomic::AtomicBool;

use std::process::ExitStatus;
use std::str::FromStr;
use std::{
    cmp::Ordering,
    future,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use sum_tree::MapSeekTarget;
use thiserror::Error;
use util::command::{Stdio, new_command};
use util::paths::PathStyle;
use util::rel_path::RelPath;
use util::{ResultExt, paths};
use uuid::Uuid;

pub use askpass::{AskPassDelegate, AskPassResult, AskPassSession};

pub const REMOTE_CANCELLED_BY_USER: &str = "Operation cancelled by user";

/// Format string used in graph log to get initial data for the git graph
/// %H - Full commit hash
/// %P - Parent hashes
/// %D - Ref names
/// %x00 - Null byte separator, used to split up commit data
static GRAPH_COMMIT_FORMAT: &str = "--format=%H%x00%P%x00%D";

/// Used to get commits that match with a search
/// %H - Full commit hash
static SEARCH_COMMIT_FORMAT: &str = "--format=%H";

/// Number of commits to load per chunk for the git graph.
pub const GRAPH_CHUNK_SIZE: usize = 1000;

/// Default value for the `git.worktree_directory` setting.
pub const DEFAULT_WORKTREE_DIRECTORY: &str = "../worktrees";

/// Determine the original (main) repository's working directory.
///
/// For linked worktrees, `common_dir` differs from `repository_dir` and
/// points to the main repo's `.git` directory, so we can derive the main
/// repo's working directory from it. For normal repos and submodules,
/// `common_dir` equals `repository_dir`, and the original repo is simply
/// `work_directory` itself.
pub fn original_repo_path(
    work_directory: &Path,
    common_dir: &Path,
    repository_dir: &Path,
) -> PathBuf {
    if common_dir != repository_dir {
        original_repo_path_from_common_dir(common_dir)
            .unwrap_or_else(|| work_directory.to_path_buf())
    } else {
        work_directory.to_path_buf()
    }
}

/// Given the git common directory (from `commondir()`), derive the original
/// repository's working directory.
///
/// For a standard checkout, `common_dir` is `<work_dir>/.git`, so the parent
/// is the working directory. For a git worktree, `common_dir` is the **main**
/// repo's `.git` directory, so the parent is the original repo's working directory.
///
/// Returns `None` if `common_dir` doesn't end with `.git` (e.g. bare repos),
/// because there is no working-tree root to resolve to in that case.
pub fn original_repo_path_from_common_dir(common_dir: &Path) -> Option<PathBuf> {
    if common_dir.file_name() == Some(OsStr::new(".git")) {
        common_dir.parent().map(|p| p.to_path_buf())
    } else {
        None
    }
}

/// Commit data needed for the git graph visualization.
#[derive(Debug, Clone)]
pub struct GraphCommitData {
    pub sha: Oid,
    /// Most commits have a single parent, so we use a SmallVec to avoid allocations.
    pub parents: SmallVec<[Oid; 1]>,
    pub author_name: SharedString,
    pub author_email: SharedString,
    pub commit_timestamp: i64,
    pub subject: SharedString,
}

#[derive(Debug)]
pub struct InitialGraphCommitData {
    pub sha: Oid,
    pub parents: SmallVec<[Oid; 1]>,
    pub ref_names: Vec<SharedString>,
}

struct CommitDataRequest {
    sha: Oid,
    response_tx: oneshot::Sender<Result<GraphCommitData>>,
}

pub struct CommitDataReader {
    request_tx: smol::channel::Sender<CommitDataRequest>,
    _task: Task<()>,
}

impl CommitDataReader {
    pub async fn read(&self, sha: Oid) -> Result<GraphCommitData> {
        let (response_tx, response_rx) = oneshot::channel();
        self.request_tx
            .send(CommitDataRequest { sha, response_tx })
            .await
            .map_err(|_| anyhow!("commit data reader task closed"))?;
        response_rx
            .await
            .map_err(|_| anyhow!("commit data reader task dropped response"))?
    }

    /// A reader that answers from the given commits instead of running git.
    #[cfg(any(test, feature = "test-support"))]
    pub fn from_commits(
        commits: HashMap<Oid, GraphCommitData>,
        executor: BackgroundExecutor,
    ) -> Self {
        let (request_tx, request_rx) = smol::channel::unbounded::<CommitDataRequest>();
        let task = executor.spawn(async move {
            while let Ok(request) = request_rx.recv().await {
                let result = commits
                    .get(&request.sha)
                    .cloned()
                    .ok_or_else(|| anyhow!("commit {} not found", request.sha));
                request.response_tx.send(result).ok();
            }
        });
        Self {
            request_tx,
            _task: task,
        }
    }
}

fn parse_cat_file_commit(sha: Oid, content: &str) -> Option<GraphCommitData> {
    let mut parents = SmallVec::new();
    let mut author_name = SharedString::default();
    let mut author_email = SharedString::default();
    let mut commit_timestamp = 0i64;
    let mut in_headers = true;
    let mut subject = None;

    for line in content.lines() {
        if in_headers {
            if line.is_empty() {
                in_headers = false;
                continue;
            }

            if let Some(parent_sha) = line.strip_prefix("parent ") {
                if let Ok(oid) = Oid::from_str(parent_sha.trim()) {
                    parents.push(oid);
                }
            } else if let Some(author_line) = line.strip_prefix("author ") {
                if let Some((name_email, _timestamp_tz)) = author_line.rsplit_once(' ') {
                    if let Some((name_email, timestamp_str)) = name_email.rsplit_once(' ') {
                        if let Ok(ts) = timestamp_str.parse::<i64>() {
                            commit_timestamp = ts;
                        }
                        if let Some((name, email)) = name_email.rsplit_once(" <") {
                            author_name = SharedString::from(name.to_string());
                            author_email =
                                SharedString::from(email.trim_end_matches('>').to_string());
                        }
                    }
                }
            }
        } else if subject.is_none() {
            subject = Some(SharedString::from(line.to_string()));
        }
    }

    Some(GraphCommitData {
        sha,
        parents,
        author_name,
        author_email,
        commit_timestamp,
        subject: subject.unwrap_or_default(),
    })
}

/// A git tag, as the branch panel needs it: enough to list, identify and check
/// out. Deliberately thinner than [`Branch`] -- a tag has no upstream, no
/// tracking status and no head flag, and inventing those fields would only
/// invite code that pretends otherwise.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct Tag {
    pub name: SharedString,
    pub sha: SharedString,
    /// An annotated tag is its own object with a message; a lightweight tag is
    /// just a ref pointing at a commit.
    pub is_annotated: bool,
    pub message: Option<SharedString>,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct Branch {
    pub is_head: bool,
    pub ref_name: SharedString,
    pub upstream: Option<Upstream>,
    pub most_recent_commit: Option<CommitSummary>,
}

impl Branch {
    pub fn name(&self) -> &str {
        self.ref_name
            .as_ref()
            .strip_prefix("refs/heads/")
            .or_else(|| self.ref_name.as_ref().strip_prefix("refs/remotes/"))
            .unwrap_or(self.ref_name.as_ref())
    }

    pub fn is_remote(&self) -> bool {
        self.ref_name.starts_with("refs/remotes/")
    }

    pub fn remote_name(&self) -> Option<&str> {
        self.ref_name
            .strip_prefix("refs/remotes/")
            .and_then(|stripped| stripped.split("/").next())
    }

    pub fn tracking_status(&self) -> Option<UpstreamTrackingStatus> {
        self.upstream
            .as_ref()
            .and_then(|upstream| upstream.tracking.status())
    }

    pub fn priority_key(&self) -> (bool, Option<i64>) {
        (
            self.is_head,
            self.most_recent_commit
                .as_ref()
                .map(|commit| commit.commit_timestamp),
        )
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    pub ref_name: Option<SharedString>,
    // todo(git_worktree) This type should be a Oid
    pub sha: SharedString,
    pub is_main: bool,
    pub is_bare: bool,
    /// The checkout directory is gone, so `git worktree prune` would drop the entry.
    pub is_prunable: bool,
}

/// The largest file [`GitRepository::load_file_bytes`] hands over.
pub const MAX_LOADED_FILE_BYTES: u64 = 20 * 1024 * 1024;

/// The tree with nothing in it, which every file of a commit is new against.
pub const EMPTY_TREE_OID: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Which copy of a file is meant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileVersion {
    /// The one in a commit, named the way `git rev-parse` takes it.
    Revision(String),
    Object(Oid),
    /// The one in the working directory.
    Worktree,
}

/// A file as it is in one place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileBytes {
    pub size: u64,
    /// `None` when the file is over the limit asked for.
    pub content: Option<Vec<u8>>,
}

/// Describes how a new worktree should choose or create its checked-out HEAD.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub enum CreateWorktreeTarget {
    /// Check out an existing local branch in the new worktree.
    ExistingBranch {
        /// The existing local branch to check out.
        branch_name: String,
    },
    /// Create a new local branch for the new worktree.
    NewBranch {
        /// The new local branch to create and check out.
        branch_name: String,
        /// The commit or ref to create the branch from. Uses `HEAD` when `None`.
        base_sha: Option<String>,
    },
    /// Check out a commit or ref in detached HEAD state.
    Detached {
        /// The commit or ref to check out. Uses `HEAD` when `None`.
        base_sha: Option<String>,
    },
}

impl CreateWorktreeTarget {
    pub fn branch_name(&self) -> Option<&str> {
        match self {
            Self::ExistingBranch { branch_name } | Self::NewBranch { branch_name, .. } => {
                Some(branch_name)
            }
            Self::Detached { .. } => None,
        }
    }
}

impl Worktree {
    /// Returns the branch name if the worktree is attached to a branch.
    pub fn branch_name(&self) -> Option<&str> {
        self.ref_name.as_ref().map(|ref_name| {
            ref_name
                .strip_prefix("refs/heads/")
                .or_else(|| ref_name.strip_prefix("refs/remotes/"))
                .unwrap_or(ref_name)
        })
    }

    /// Returns a display name for the worktree, suitable for use in the UI.
    ///
    /// If the worktree is attached to a branch, returns the branch name.
    /// Otherwise, returns the short SHA of the worktree's HEAD commit.
    pub fn display_name(&self) -> &str {
        self.branch_name()
            .unwrap_or(&self.sha[..self.sha.len().min(SHORT_SHA_LENGTH)])
    }

    pub fn directory_name(&self, main_worktree_path: Option<&Path>) -> String {
        if self.is_main {
            return "main worktree".to_string();
        }

        let dir_name = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(self.display_name());

        if let Some(main_path) = main_worktree_path {
            let main_dir = main_path.file_name().and_then(|n| n.to_str());
            if main_dir == Some(dir_name) {
                if let Some(parent_name) = self
                    .path
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                {
                    return parent_name.to_string();
                }
            }
        }

        dir_name.to_string()
    }
}

pub fn parse_worktrees_from_str<T: AsRef<str>>(raw_worktrees: T) -> Vec<Worktree> {
    let mut worktrees = Vec::new();
    let mut is_first = true;
    let normalized = raw_worktrees.as_ref().replace("\r\n", "\n");
    let entries = normalized.split("\n\n");
    for entry in entries {
        let mut path = None;
        let mut sha = None;
        let mut ref_name = None;

        let mut is_bare = false;
        let mut is_prunable = false;

        for line in entry.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix("worktree ") {
                path = Some(rest.to_string());
            } else if let Some(rest) = line.strip_prefix("HEAD ") {
                sha = Some(rest.to_string());
            } else if let Some(rest) = line.strip_prefix("branch ") {
                ref_name = Some(rest.to_string());
            } else if line == "bare" {
                is_bare = true;
            } else if line == "prunable" || line.starts_with("prunable ") {
                is_prunable = true;
            }
            // Ignore other lines: detached, locked, etc.
        }

        if let (Some(path), Some(sha)) = (path, sha) {
            worktrees.push(Worktree {
                path: PathBuf::from(path),
                ref_name: ref_name.map(Into::into),
                sha: sha.into(),
                is_main: is_first,
                is_bare,
                is_prunable,
            });
            is_first = false;
        }
    }

    worktrees
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct Upstream {
    pub ref_name: SharedString,
    pub tracking: UpstreamTracking,
}

impl Upstream {
    pub fn is_remote(&self) -> bool {
        self.remote_name().is_some()
    }

    pub fn remote_name(&self) -> Option<&str> {
        self.ref_name
            .strip_prefix("refs/remotes/")
            .and_then(|stripped| stripped.split("/").next())
    }

    pub fn stripped_ref_name(&self) -> Option<&str> {
        self.ref_name.strip_prefix("refs/remotes/")
    }

    pub fn branch_name(&self) -> Option<&str> {
        self.ref_name
            .strip_prefix("refs/remotes/")
            .and_then(|stripped| stripped.split_once('/').map(|(_, name)| name))
    }
}

#[derive(Clone, Copy, Default)]
pub struct CommitOptions {
    pub amend: bool,
    pub signoff: bool,
    pub allow_empty: bool,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum UpstreamTracking {
    /// Remote ref not present in local repository.
    Gone,
    /// Remote ref present in local repository (fetched from remote).
    Tracked(UpstreamTrackingStatus),
}

impl From<UpstreamTrackingStatus> for UpstreamTracking {
    fn from(status: UpstreamTrackingStatus) -> Self {
        UpstreamTracking::Tracked(status)
    }
}

impl UpstreamTracking {
    pub fn is_gone(&self) -> bool {
        matches!(self, UpstreamTracking::Gone)
    }

    pub fn status(&self) -> Option<UpstreamTrackingStatus> {
        match self {
            UpstreamTracking::Gone => None,
            UpstreamTracking::Tracked(status) => Some(*status),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteCommandOutput {
    pub stdout: String,
    pub stderr: String,
    /// `None` when the command was killed by a signal, or when the peer that ran it predates the
    /// field.
    pub exit_status: Option<i32>,
    /// How long the command ran. `None` when the peer that ran it predates the field.
    pub duration: Option<Duration>,
}

impl RemoteCommandOutput {
    pub fn is_empty(&self) -> bool {
        self.stdout.is_empty() && self.stderr.is_empty()
    }

    /// The run's exit status and duration in the shape the remote protocol carries them.
    pub fn run_to_proto(&self) -> (Option<i32>, Option<u64>) {
        let duration_ms = self
            .duration
            .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX));
        (self.exit_status, duration_ms)
    }

    /// Rebuilds an output from a protocol response. Fields an older peer did not send stay
    /// `None`.
    pub fn from_proto(
        stdout: String,
        stderr: String,
        exit_status: Option<i32>,
        duration_ms: Option<u64>,
    ) -> Self {
        Self {
            stdout,
            stderr,
            exit_status,
            duration: duration_ms.map(Duration::from_millis),
        }
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct UpstreamTrackingStatus {
    pub ahead: u32,
    pub behind: u32,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct CommitSummary {
    pub sha: SharedString,
    pub subject: SharedString,
    /// This is a unix timestamp
    pub commit_timestamp: i64,
    pub author_name: SharedString,
    pub has_parent: bool,
}

#[derive(Clone, Debug, Default, Hash, PartialEq, Eq)]
pub struct CommitDetails {
    pub sha: SharedString,
    pub message: SharedString,
    pub commit_timestamp: i64,
    pub author_email: SharedString,
    pub author_name: SharedString,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct FileHistoryEntry {
    pub sha: SharedString,
    pub subject: SharedString,
    pub message: SharedString,
    pub commit_timestamp: i64,
    pub author_name: SharedString,
    pub author_email: SharedString,
}

#[derive(Debug, Clone)]
pub struct FileHistory {
    pub entries: Vec<FileHistoryEntry>,
    pub path: RepoPath,
}

#[derive(Debug)]
pub struct CommitDiff {
    pub files: Vec<CommitFile>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CommitFileStatus {
    Added,
    Modified,
    Deleted,
}

#[derive(Debug)]
pub struct CommitFile {
    pub path: RepoPath,
    pub old_text: Option<String>,
    pub new_text: Option<String>,
    pub is_binary: bool,
}

impl CommitFile {
    pub fn status(&self) -> CommitFileStatus {
        match (&self.old_text, &self.new_text) {
            (None, Some(_)) => CommitFileStatus::Added,
            (Some(_), None) => CommitFileStatus::Deleted,
            _ => CommitFileStatus::Modified,
        }
    }
}

impl CommitDetails {
    pub fn short_sha(&self) -> SharedString {
        self.sha[..SHORT_SHA_LENGTH].to_string().into()
    }
}

/// Detects if content is binary by checking for NUL bytes in the first 8000 bytes.
/// This matches git's binary detection heuristic.
pub fn is_binary_content(content: &[u8]) -> bool {
    let check_len = content.len().min(8000);
    content[..check_len].contains(&0)
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub struct Remote {
    pub name: SharedString,
}

pub enum ResetMode {
    /// Reset the branch pointer, leave index and worktree unchanged (this will make it look like things that were
    /// committed are now staged).
    Soft,
    /// Reset the branch pointer and index, leave worktree unchanged (this makes it look as though things that were
    /// committed are now unstaged).
    Mixed,
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub enum FetchOptions {
    All,
    Remote(Remote),
    /// One ref of `remote`, such as a pull request's `refs/pull/<n>/head`,
    /// stored as `destination`. The destination is always replaced, as a
    /// remote-tracking branch is, and must stay under
    /// `refs/remotes/<remote>/` so a fetch never moves a local branch.
    Refspec {
        remote: Remote,
        source: SharedString,
        destination: SharedString,
    },
}

impl FetchOptions {
    pub fn to_proto(&self) -> Option<String> {
        match self {
            FetchOptions::All => None,
            FetchOptions::Remote(remote) | FetchOptions::Refspec { remote, .. } => {
                Some(remote.clone().name.into())
            }
        }
    }

    /// `source:destination`, as `proto::Fetch` carries it.
    pub fn refspec_to_proto(&self) -> Option<String> {
        match self {
            FetchOptions::Refspec {
                source,
                destination,
                ..
            } => Some(format!("{source}:{destination}")),
            FetchOptions::All | FetchOptions::Remote(_) => None,
        }
    }

    /// A peer that predates refspecs sends none and gets what it asked for
    /// before. A refspec is checked here, before any git runs.
    pub fn from_proto(remote_name: Option<String>, refspec: Option<String>) -> Result<Self> {
        match (remote_name, refspec) {
            (Some(name), Some(refspec)) => {
                let (source, destination) = refspec
                    .split_once(':')
                    .with_context(|| format!("refspec {refspec:?} has no destination"))?;
                let options = FetchOptions::Refspec {
                    remote: Remote { name: name.into() },
                    source: source.to_string().into(),
                    destination: destination.to_string().into(),
                };
                options.validate()?;
                Ok(options)
            }
            (None, Some(refspec)) => bail!("refspec {refspec:?} sent without a remote"),
            (Some(name), None) => {
                let options = FetchOptions::Remote(Remote { name: name.into() });
                options.validate()?;
                Ok(options)
            }
            (None, None) => Ok(FetchOptions::All),
        }
    }

    pub fn name(&self) -> SharedString {
        match self {
            Self::All => "Fetch all remotes".into(),
            Self::Remote(remote) | Self::Refspec { remote, .. } => remote.name.clone(),
        }
    }

    /// The remote a fetch names, if it names one.
    pub fn remote_name(&self) -> Option<&str> {
        match self {
            FetchOptions::All => None,
            FetchOptions::Remote(remote) | FetchOptions::Refspec { remote, .. } => {
                Some(remote.name.as_ref())
            }
        }
    }

    /// Refuses a remote name that git could read as an option or that is not
    /// a valid ref component, and a refspec that is anything but one pull
    /// request's `refs/pull/<n>/head` into `refs/remotes/<remote>/pull/<n>/head`.
    /// A peer chooses these, so every kind is checked; the narrow shape keeps
    /// it from repointing `refs/remotes/<remote>/HEAD` or a tracked branch.
    pub fn validate(&self) -> Result<()> {
        let remote = match self {
            FetchOptions::All => return Ok(()),
            FetchOptions::Remote(remote) | FetchOptions::Refspec { remote, .. } => remote,
        };
        // A slash inside a name is fine for git (`team/fork`).
        if let Some(problem) = ref_name_problem(&remote.name) {
            bail!("unsafe remote name {:?}: {problem}", remote.name);
        }
        let FetchOptions::Refspec {
            source,
            destination,
            ..
        } = self
        else {
            return Ok(());
        };
        let number = source
            .strip_prefix("refs/pull/")
            .and_then(|rest| rest.strip_suffix("/head"))
            .filter(|number| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
            .with_context(|| format!("unsafe source ref {source:?}: not refs/pull/<n>/head"))?;
        let expected = format!("refs/remotes/{}/pull/{number}/head", remote.name);
        if destination.as_ref() != expected {
            bail!("destination {destination:?} is not {expected}");
        }
        Ok(())
    }

    /// What follows `git fetch` on the command line. Positional arguments
    /// come after `--` so git never reads them as options; `--` rather than
    /// `--end-of-options` because the fetch runs the system git, whose
    /// version is not known (`--end-of-options` needs 2.24).
    fn command_args(&self) -> Result<Vec<String>> {
        self.validate()?;
        Ok(match self {
            FetchOptions::All => vec!["--all".to_string()],
            FetchOptions::Remote(remote) => vec!["--".to_string(), remote.name.to_string()],
            FetchOptions::Refspec {
                remote,
                source,
                destination,
            } => vec![
                "--".to_string(),
                remote.name.to_string(),
                format!("+{source}:{destination}"),
            ],
        })
    }
}

impl std::fmt::Display for FetchOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FetchOptions::All => write!(f, "--all"),
            FetchOptions::Remote(remote) => write!(f, "{}", remote.name),
            FetchOptions::Refspec {
                remote,
                source,
                destination,
            } => write!(f, "{} {source}:{destination}", remote.name),
        }
    }
}

/// Why git would refuse a name as a branch or as a part of a ref
/// (`git check-ref-format`'s rules, less the ones about a whole ref's
/// `refs/` prefix). One list, so a branch name checked for the user and a
/// remote name checked for a peer cannot drift apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefNameProblem {
    Empty,
    StartsWithDash,
    Reserved,
    Control(char),
    Forbidden(char),
    ForbiddenSequence,
    SlashOrDotAtEdge,
    BadComponent,
}

impl std::fmt::Display for RefNameProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "The name is empty."),
            Self::StartsWithDash => write!(f, "A name cannot start with “-”."),
            Self::Reserved => write!(f, "“HEAD” and “@” are not branch names."),
            Self::Control(character) => write!(
                f,
                "The name holds a control character (U+{:04X}).",
                u32::from(*character)
            ),
            Self::Forbidden(character) => {
                write!(f, "A name cannot contain “{character}”.")
            }
            Self::ForbiddenSequence => write!(f, "A name cannot contain “..”, “@{{” or “//”."),
            Self::SlashOrDotAtEdge => {
                write!(f, "A name cannot start with “/” or end with “/” or “.”.")
            }
            Self::BadComponent => write!(
                f,
                "No part of a name can start with “.” or end with “.lock”."
            ),
        }
    }
}

/// The first rule `name` breaks, or `None` when git takes it as a branch name
/// (and as one component of a remote-tracking ref).
pub fn ref_name_problem(name: &str) -> Option<RefNameProblem> {
    if name.is_empty() {
        return Some(RefNameProblem::Empty);
    }
    if name.starts_with('-') {
        return Some(RefNameProblem::StartsWithDash);
    }
    if name == "HEAD" || name == "@" {
        return Some(RefNameProblem::Reserved);
    }
    if let Some(character) = name.chars().find(|character| character.is_control()) {
        return Some(RefNameProblem::Control(character));
    }
    if let Some(character) = name
        .chars()
        .find(|character| character.is_whitespace() || "~^:?*[\\".contains(*character))
    {
        return Some(RefNameProblem::Forbidden(character));
    }
    if name.contains("..") || name.contains("@{") || name.contains("//") {
        return Some(RefNameProblem::ForbiddenSequence);
    }
    if name.starts_with('/') || name.ends_with('/') || name.ends_with('.') {
        return Some(RefNameProblem::SlashOrDotAtEdge);
    }
    name.split('/')
        .any(|component| component.starts_with('.') || component.ends_with(".lock"))
        .then_some(RefNameProblem::BadComponent)
}

/// Modifies .git/info/exclude temporarily
pub struct GitExcludeOverride {
    git_exclude_path: PathBuf,
    original_excludes: Option<String>,
    added_excludes: Option<String>,
}

impl GitExcludeOverride {
    const START_BLOCK_MARKER: &str = "\n\n#  ====== Auto-added by Zode: =======\n";
    const END_BLOCK_MARKER: &str = "\n#  ====== End of auto-added by Zode =======\n";

    /// The markers this fork wrote before it stopped calling itself Zed.
    ///
    /// Still swept on cleanup: these went into real `.git/info/exclude` files,
    /// and a block whose marker no longer matches is one nothing will ever
    /// remove again — left behind in the user's repository for good.
    const LEGACY_MARKERS: (&str, &str) = (
        "\n\n#  ====== Auto-added by Zed: =======\n",
        "\n#  ====== End of auto-added by Zed =======\n",
    );

    pub async fn new(git_exclude_path: PathBuf) -> Result<Self> {
        let original_excludes =
            smol::fs::read_to_string(&git_exclude_path)
                .await
                .ok()
                .map(|content| {
                    // Auto-generated lines are normally cleaned up in
                    // `restore_original()` or `drop()`, but may stuck in rare cases.
                    // Make sure to remove them.
                    Self::remove_auto_generated_block(&content)
                });

        Ok(GitExcludeOverride {
            git_exclude_path,
            original_excludes,
            added_excludes: None,
        })
    }

    pub async fn add_excludes(&mut self, excludes: &str) -> Result<()> {
        self.added_excludes = Some(if let Some(ref already_added) = self.added_excludes {
            format!("{already_added}\n{excludes}")
        } else {
            excludes.to_string()
        });

        let mut content = self.original_excludes.clone().unwrap_or_default();

        content.push_str(Self::START_BLOCK_MARKER);
        content.push_str(self.added_excludes.as_ref().unwrap());
        content.push_str(Self::END_BLOCK_MARKER);

        smol::fs::write(&self.git_exclude_path, content).await?;
        Ok(())
    }

    pub async fn restore_original(&mut self) -> Result<()> {
        if let Some(ref original) = self.original_excludes {
            smol::fs::write(&self.git_exclude_path, original).await?;
        } else if self.git_exclude_path.exists() {
            smol::fs::remove_file(&self.git_exclude_path).await?;
        }

        self.added_excludes = None;

        Ok(())
    }

    fn remove_auto_generated_block(content: &str) -> String {
        let mut content = content.to_string();

        for (start_marker, end_marker) in [
            (Self::START_BLOCK_MARKER, Self::END_BLOCK_MARKER),
            Self::LEGACY_MARKERS,
        ] {
            let start_index = content.find(start_marker);
            let end_index = content.rfind(end_marker);

            if let (Some(start), Some(end)) = (start_index, end_index)
                && end > start
            {
                content.replace_range(start..end + end_marker.len(), "");
            }

            // Older versions didn't have end-of-block markers, so it is
            // impossible to determine auto-generated lines. Conservatively
            // remove the standard list of excludes.
            let standard_excludes =
                format!("{}{}", start_marker, include_str!("./checkpoint.gitignore"));
            content = content.replace(&standard_excludes, "");
        }

        content
    }
}

impl Drop for GitExcludeOverride {
    fn drop(&mut self) {
        if self.added_excludes.is_some() {
            let git_exclude_path = self.git_exclude_path.clone();
            let original_excludes = self.original_excludes.clone();
            smol::spawn(async move {
                if let Some(original) = original_excludes {
                    smol::fs::write(&git_exclude_path, original).await
                } else {
                    smol::fs::remove_file(&git_exclude_path).await
                }
            })
            .detach();
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Copy)]
pub enum LogOrder {
    #[default]
    DateOrder,
    TopoOrder,
    AuthorDateOrder,
    ReverseChronological,
}

impl LogOrder {
    pub fn as_arg(&self) -> &'static str {
        match self {
            LogOrder::DateOrder => "--date-order",
            LogOrder::TopoOrder => "--topo-order",
            LogOrder::AuthorDateOrder => "--author-date-order",
            LogOrder::ReverseChronological => "--reverse",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum LogSource {
    #[default]
    All,
    Branch(SharedString),
    Sha(Oid),
}

impl LogSource {
    /// The arguments that pick the commits to walk, which have to come after every option of the
    /// command. A remote client chooses the branch, and one starting with a dash would be read as
    /// an option such as `--output=<file>`, so it is refused rather than escaped with
    /// `--end-of-options`, which git only understands from 2.24. A sha is its hex name and never
    /// starts with a dash.
    fn revision_args(&self) -> Result<Vec<String>> {
        match self {
            LogSource::All => Ok(vec!["--all".to_string()]),
            LogSource::Branch(branch) => {
                if branch.starts_with('-') {
                    bail!(tr_message!(
                        "refusing a branch name that reads as an option: {branch}",
                        branch
                    ));
                }
                Ok(vec![branch.to_string()])
            }
            LogSource::Sha(oid) => Ok(vec![oid.to_string()]),
        }
    }
}

pub struct SearchCommitArgs {
    pub query: SharedString,
    pub case_sensitive: bool,
}

/// A Git command that stops part way and waits to be continued or aborted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitOperation {
    Merge,
    Rebase,
    CherryPick,
    Revert,
}

impl GitOperation {
    /// The subcommand that started it and that takes it on or back.
    pub fn command(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Rebase => "rebase",
            Self::CherryPick => "cherry-pick",
            Self::Revert => "revert",
        }
    }

    /// Whether it goes commit by commit, so that one can be left out.
    pub fn can_skip(self) -> bool {
        !matches!(self, Self::Merge)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationStep {
    Continue,
    Skip,
    Abort,
}

impl OperationStep {
    pub fn flag(self) -> &'static str {
        match self {
            Self::Continue => "--continue",
            Self::Skip => "--skip",
            Self::Abort => "--abort",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationOutcome {
    Finished,
    /// Git left the operation paused, with files to resolve.
    StoppedOnConflicts,
}

pub trait GitRepository: Send + Sync {
    fn reload_index(&self);

    /// Returns the contents of an entry in the repository's index, or None if there is no entry for the given path.
    ///
    /// Also returns `None` for symlinks.
    fn load_index_text(&self, path: RepoPath) -> BoxFuture<'_, Option<String>>;

    /// Returns the contents of an entry in the repository's HEAD, or None if HEAD does not exist or has no entry for the given path.
    ///
    /// Also returns `None` for symlinks.
    fn load_committed_text(&self, path: RepoPath) -> BoxFuture<'_, Option<String>>;
    fn load_blob_content(&self, oid: Oid) -> BoxFuture<'_, Result<String>>;

    fn set_index_text(
        &self,
        path: RepoPath,
        content: Option<String>,
        env: Arc<HashMap<String, String>>,
        is_executable: bool,
    ) -> BoxFuture<'_, anyhow::Result<()>>;

    /// Returns the URL of the remote with the given name.
    fn remote_url(&self, name: &str) -> BoxFuture<'_, Option<String>>;

    /// Resolve a list of refs to SHAs.
    fn revparse_batch(&self, revs: Vec<String>) -> BoxFuture<'_, Result<Vec<Option<String>>>>;

    fn head_sha(&self) -> BoxFuture<'_, Option<String>> {
        async move {
            self.revparse_batch(vec!["HEAD".into()])
                .await
                .unwrap_or_default()
                .into_iter()
                .next()
                .flatten()
        }
        .boxed()
    }

    fn merge_message(&self) -> BoxFuture<'_, Option<String>>;

    fn status(&self, path_prefixes: &[RepoPath]) -> Task<Result<GitStatus>>;
    fn diff_tree(&self, request: DiffTreeType) -> BoxFuture<'_, Result<TreeDiff>>;

    fn stash_entries(&self) -> BoxFuture<'_, Result<GitStash>>;

    fn branches(&self) -> BoxFuture<'_, Result<Vec<Branch>>>;

    /// Every tag in the repository, most recently created first.
    fn tags(&self) -> BoxFuture<'_, Result<Vec<Tag>>>;

    /// Checks out a tag, which leaves the repository in detached HEAD. Callers
    /// are expected to have said so before getting here.
    fn checkout_tag(&self, name: String) -> BoxFuture<'_, Result<()>>;

    fn change_branch(&self, name: String) -> BoxFuture<'_, Result<()>>;
    fn create_branch(&self, name: String, base_branch: Option<String>)
    -> BoxFuture<'_, Result<()>>;
    /// As [`Self::create_branch`], with the new branch tracking the remote
    /// branch `base_branch`: for work that goes on there.
    fn create_tracking_branch(
        &self,
        name: String,
        base_branch: String,
    ) -> BoxFuture<'_, Result<()>>;
    fn rename_branch(&self, branch: String, new_name: String) -> BoxFuture<'_, Result<()>>;

    fn delete_branch(&self, is_remote: bool, name: String) -> BoxFuture<'_, Result<()>>;

    /// Deletes a local branch even when nothing has merged it (`git branch
    /// -D`). Only for a branch the caller has just made itself. A backend
    /// with no notion of merged branches can keep this default.
    fn force_delete_local_branch(&self, name: String) -> BoxFuture<'_, Result<()>> {
        self.delete_branch(false, name)
    }

    fn worktrees(&self) -> BoxFuture<'_, Result<Vec<Worktree>>>;

    fn create_worktree(
        &self,
        target: CreateWorktreeTarget,
        path: PathBuf,
    ) -> BoxFuture<'_, Result<()>>;

    /// A worktree with only `directories`, and the files at the root, checked
    /// out (a cone-mode sparse checkout). Nothing of it is left when any step
    /// fails, a branch made for it included.
    fn create_sparse_worktree(
        &self,
        target: CreateWorktreeTarget,
        path: PathBuf,
        directories: Vec<String>,
    ) -> BoxFuture<'_, Result<()>>;

    /// The bytes of `path` as `version` has it, or `None` when it has none
    /// there. A symbolic link counts as none.
    fn load_file_bytes(
        &self,
        path: RepoPath,
        version: FileVersion,
        limit: u64,
    ) -> BoxFuture<'_, Result<Option<FileBytes>>>;

    /// Brings into `worktree`, just made, the ignored files that the checkout
    /// at `main` lists in its `.worktreeinclude`, and links the ignored
    /// directories in `shared`. A backend without files of its own can keep
    /// this default.
    fn carry_ignored_files(
        &self,
        _main: PathBuf,
        _worktree: PathBuf,
        _shared: Vec<String>,
    ) -> BoxFuture<'_, Result<CarriedFiles>> {
        async { Ok(CarriedFiles::default()) }.boxed()
    }

    fn checkout_branch_in_worktree(
        &self,
        branch_name: String,
        worktree_path: PathBuf,
        create: bool,
    ) -> BoxFuture<'_, Result<()>>;

    /// Git's reason to refuse `remove_worktree` without `force`, if it has one.
    /// Removes nothing. An error means that it could not be found out.
    fn check_worktree_removal(&self, path: PathBuf) -> BoxFuture<'_, Result<Option<String>>>;

    fn remove_worktree(&self, path: PathBuf, force: bool) -> BoxFuture<'_, Result<()>>;

    fn rename_worktree(&self, old_path: PathBuf, new_path: PathBuf) -> BoxFuture<'_, Result<()>>;

    /// The operation this checkout is in the middle of, if any.
    fn operation_in_progress(&self) -> BoxFuture<'_, Result<Option<GitOperation>>>;

    /// Continues, skips a commit of, or aborts the paused `operation`. Refused
    /// when the checkout is no longer in the middle of that operation.
    fn step_operation(
        &self,
        operation: GitOperation,
        step: OperationStep,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>>;

    fn cherry_pick(
        &self,
        commit: Oid,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>>;

    fn revert(
        &self,
        commit: Oid,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>>;

    /// How many commits checking out `target` would leave that only a detached
    /// HEAD holds: no branch, tag or other ref reaches them. None while a
    /// branch is checked out.
    fn commits_left_behind(&self, target: Oid) -> BoxFuture<'_, Result<usize>>;

    /// Checks `commit` out with HEAD detached. Never forced: Git refuses when
    /// local changes would be overwritten.
    fn checkout_commit(
        &self,
        commit: Oid,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>>;

    fn reset(
        &self,
        commit: String,
        mode: ResetMode,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>>;

    fn checkout_files(
        &self,
        commit: String,
        paths: Vec<RepoPath>,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>>;

    fn show(&self, commit: String) -> BoxFuture<'_, Result<CommitDetails>>;

    /// The subject lines of the last `count` commits on HEAD, newest first.
    /// Empty for a repository with no commits yet.
    fn recent_commit_subjects(&self, count: usize) -> BoxFuture<'_, Result<Vec<String>>>;

    fn load_commit(&self, commit: String, cx: AsyncApp) -> BoxFuture<'_, Result<CommitDiff>>;
    fn blame(
        &self,
        path: RepoPath,
        content: Rope,
        line_ending: LineEnding,
    ) -> BoxFuture<'_, Result<crate::blame::Blame>>;
    fn file_history(&self, path: RepoPath) -> BoxFuture<'_, Result<FileHistory>>;
    fn file_history_paginated(
        &self,
        path: RepoPath,
        skip: usize,
        limit: Option<usize>,
    ) -> BoxFuture<'_, Result<FileHistory>>;

    /// Returns the absolute path to the repository. For worktrees, this will be the path to the
    /// worktree's gitdir within the main repository (typically `.git/worktrees/<name>`).
    fn path(&self) -> PathBuf;

    fn main_repository_path(&self) -> PathBuf;

    /// Updates the index to match the worktree at the given paths.
    ///
    /// If any of the paths have been deleted from the worktree, they will be removed from the index if found there.
    fn stage_paths(
        &self,
        paths: Vec<RepoPath>,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>>;
    /// Updates the index to match HEAD at the given paths.
    ///
    /// If any of the paths were previously staged but do not exist in HEAD, they will be removed from the index.
    fn unstage_paths(
        &self,
        paths: Vec<RepoPath>,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>>;

    fn run_hook(
        &self,
        hook: RunHook,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>>;

    fn commit(
        &self,
        message: SharedString,
        name_and_email: Option<(SharedString, SharedString)>,
        options: CommitOptions,
        askpass: AskPassDelegate,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>>;

    /// Stashes `paths` (all changes when empty), under `message` when given.
    fn stash_paths(
        &self,
        paths: Vec<RepoPath>,
        message: Option<String>,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>>;

    /// `git stash apply --index stash@{index}`: the entry comes back with what
    /// was staged staged again, and stays in the stash for the caller to drop.
    /// Falls back to a plain apply only when git refuses the index part
    /// before touching anything.
    fn stash_apply_restoring_index(
        &self,
        index: usize,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>>;

    fn stash_pop(
        &self,
        index: Option<usize>,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>>;

    fn stash_apply(
        &self,
        index: Option<usize>,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>>;

    fn stash_drop(
        &self,
        index: Option<usize>,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>>;

    fn push(
        &self,
        branch_name: String,
        remote_branch_name: String,
        upstream_name: String,
        options: Option<PushOptions>,
        askpass: AskPassDelegate,
        env: Arc<HashMap<String, String>>,
        // This method takes an AsyncApp to ensure it's invoked on the main thread,
        // otherwise git-credentials-manager won't work.
        cx: AsyncApp,
    ) -> BoxFuture<'_, Result<RemoteCommandOutput>>;

    fn pull(
        &self,
        branch_name: Option<String>,
        upstream_name: String,
        rebase: bool,
        askpass: AskPassDelegate,
        env: Arc<HashMap<String, String>>,
        // This method takes an AsyncApp to ensure it's invoked on the main thread,
        // otherwise git-credentials-manager won't work.
        cx: AsyncApp,
    ) -> BoxFuture<'_, Result<RemoteCommandOutput>>;

    fn fetch(
        &self,
        fetch_options: FetchOptions,
        askpass: AskPassDelegate,
        env: Arc<HashMap<String, String>>,
        // This method takes an AsyncApp to ensure it's invoked on the main thread,
        // otherwise git-credentials-manager won't work.
        cx: AsyncApp,
    ) -> BoxFuture<'_, Result<RemoteCommandOutput>>;

    fn get_push_remote(&self, branch: String) -> BoxFuture<'_, Result<Option<Remote>>>;

    fn get_branch_remote(&self, branch: String) -> BoxFuture<'_, Result<Option<Remote>>>;

    /// What the configuration says of a push of `branch` to `remote`.
    fn push_settings(&self, branch: String, remote: String) -> BoxFuture<'_, Result<PushSettings>>;

    fn get_all_remotes(&self) -> BoxFuture<'_, Result<Vec<Remote>>>;

    fn remove_remote(&self, name: String) -> BoxFuture<'_, Result<()>>;

    fn create_remote(&self, name: String, url: String) -> BoxFuture<'_, Result<()>>;

    /// returns a list of remote branches that contain HEAD
    fn check_for_pushed_commit(&self) -> BoxFuture<'_, Result<Vec<SharedString>>>;

    /// Run git diff
    fn diff(&self, diff: DiffType) -> BoxFuture<'_, Result<String>>;

    /// The working tree against `HEAD`, staged changes included, limited to a
    /// folder and to the paths the request keeps, and never more than the
    /// request's byte limit. `None` when there is no commit yet.
    fn diff_head_to_worktree_scoped(
        &self,
        request: crate::bounded_diff::ScopedDiff,
    ) -> BoxFuture<'_, Result<Option<crate::bounded_diff::BoundedDiff>>>;

    fn diff_stat(
        &self,
        path_prefixes: &[RepoPath],
    ) -> BoxFuture<'_, Result<crate::status::GitDiffStat>>;

    /// Creates a checkpoint for the repository.
    fn checkpoint(&self) -> BoxFuture<'static, Result<GitRepositoryCheckpoint>>;

    /// Resets to a previously-created checkpoint.
    fn restore_checkpoint(&self, checkpoint: GitRepositoryCheckpoint) -> BoxFuture<'_, Result<()>>;

    /// Creates two detached commits capturing the current staged and unstaged
    /// state without moving any branch. Returns (staged_sha, unstaged_sha).
    fn create_archive_checkpoint(&self) -> BoxFuture<'_, Result<(String, String)>>;

    /// Restores the working directory and index from archive checkpoint SHAs.
    /// Assumes HEAD is already at the correct commit (original_commit_hash).
    /// Restores the index to match staged_sha's tree, and the working
    /// directory to match unstaged_sha's tree.
    fn restore_archive_checkpoint(
        &self,
        staged_sha: String,
        unstaged_sha: String,
    ) -> BoxFuture<'_, Result<()>>;

    /// Compares two checkpoints, returning true if they are equal
    fn compare_checkpoints(
        &self,
        left: GitRepositoryCheckpoint,
        right: GitRepositoryCheckpoint,
    ) -> BoxFuture<'_, Result<bool>>;

    /// Computes a diff between two checkpoints.
    fn diff_checkpoints(
        &self,
        base_checkpoint: GitRepositoryCheckpoint,
        target_checkpoint: GitRepositoryCheckpoint,
    ) -> BoxFuture<'_, Result<String>>;

    fn load_commit_template(&self) -> BoxFuture<'_, Result<Option<GitCommitTemplate>>>;

    fn default_branch(
        &self,
        include_remote_name: bool,
    ) -> BoxFuture<'_, Result<Option<SharedString>>>;

    /// Runs `git rev-list --parents` to get the commit graph structure.
    /// Returns commit SHAs and their parent SHAs for building the graph visualization.
    fn initial_graph_data(
        &self,
        log_source: LogSource,
        log_order: LogOrder,
        request_tx: Sender<Vec<Arc<InitialGraphCommitData>>>,
    ) -> BoxFuture<'_, Result<()>>;

    fn search_commits(
        &self,
        log_source: LogSource,
        search_args: SearchCommitArgs,
        request_tx: Sender<Oid>,
    ) -> BoxFuture<'_, Result<()>>;

    fn commit_data_reader(&self) -> Result<CommitDataReader>;

    fn update_ref(&self, ref_name: String, commit: String) -> BoxFuture<'_, Result<()>>;

    /// Moves `ref_name` to `commit` only if it still points at
    /// `expected_old`, as `git update-ref <ref> <new> <old>` does.
    fn update_ref_from(
        &self,
        ref_name: String,
        commit: String,
        expected_old: String,
    ) -> BoxFuture<'_, Result<()>>;

    fn delete_ref(&self, ref_name: String) -> BoxFuture<'_, Result<()>>;

    fn repair_worktrees(&self) -> BoxFuture<'_, Result<()>>;

    fn set_trusted(&self, trusted: bool);
    fn is_trusted(&self) -> bool;
}

pub enum DiffType {
    HeadToIndex,
    HeadToWorktree,
    /// What is committed since the branch left `base_ref`.
    MergeBase {
        base_ref: SharedString,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PushSettings {
    /// Where the branch is to be pushed, whatever it tracks:
    /// `branch.<name>.pushRemote`, or `remote.pushDefault`.
    pub remote: Option<String>,
    /// Every address a push to the remote goes to.
    pub urls: Vec<String>,
    /// What `<branch>@{push}` stands for, in full: where a push that names no
    /// destination goes. `None` when Git would refuse to choose, or a remote
    /// host does not say.
    pub push_ref: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
pub enum PushOptions {
    SetUpstream,
    Force,
}

impl std::fmt::Debug for dyn GitRepository {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("dyn GitRepository<...>").finish()
    }
}

pub struct RealGitRepository {
    pub repository: Arc<Mutex<git2::Repository>>,
    pub system_git_binary_path: Option<PathBuf>,
    pub any_git_binary_path: PathBuf,
    any_git_binary_help_output: Arc<Mutex<Option<SharedString>>>,
    executor: BackgroundExecutor,
    is_trusted: Arc<AtomicBool>,
}

#[derive(Debug)]
pub enum RefEdit {
    Update {
        ref_name: String,
        commit: String,
        expected_old: Option<String>,
    },
    Delete {
        ref_name: String,
    },
}

impl RefEdit {
    fn into_args(self) -> Vec<OsString> {
        match self {
            Self::Update {
                ref_name,
                commit,
                expected_old,
            } => {
                let mut args: Vec<OsString> =
                    vec!["update-ref".into(), ref_name.into(), commit.into()];
                args.extend(expected_old.map(OsString::from));
                args
            }
            Self::Delete { ref_name } => {
                vec!["update-ref".into(), "-d".into(), ref_name.into()]
            }
        }
    }
}

impl RealGitRepository {
    pub fn new(
        dotgit_path: &Path,
        bundled_git_binary_path: Option<PathBuf>,
        system_git_binary_path: Option<PathBuf>,
        executor: BackgroundExecutor,
    ) -> Result<Self> {
        let any_git_binary_path = system_git_binary_path
            .clone()
            .or(bundled_git_binary_path)
            .context("no git binary available")?;
        log::info!(
            "opening git repository at {dotgit_path:?} using git binary {any_git_binary_path:?}"
        );
        let workdir_root = dotgit_path.parent().context(".git has no parent")?;
        let repository =
            git2::Repository::open(workdir_root).context("creating libgit2 repository")?;
        Ok(Self {
            repository: Arc::new(Mutex::new(repository)),
            system_git_binary_path,
            any_git_binary_path,
            executor,
            any_git_binary_help_output: Arc::new(Mutex::new(None)),
            is_trusted: Arc::new(AtomicBool::new(false)),
        })
    }

    fn working_directory(&self) -> Result<PathBuf> {
        self.repository
            .lock()
            .workdir()
            .context("failed to read git work directory")
            .map(Path::to_path_buf)
    }

    fn git_binary(&self) -> Result<GitBinary> {
        Ok(GitBinary::new(
            self.any_git_binary_path.clone(),
            self.working_directory()
                .with_context(|| "Can't run git commands without a working directory")?,
            self.path(),
            self.executor.clone(),
            self.is_trusted(),
        ))
    }

    fn edit_ref(&self, edit: RefEdit) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let args = edit.into_args();
                git_binary?.run(&args).await?;
                Ok(())
            })
            .boxed()
    }

    async fn any_git_binary_help_output(&self) -> SharedString {
        if let Some(output) = self.any_git_binary_help_output.lock().clone() {
            return output;
        }
        let git_binary = self.git_binary();
        let output: SharedString = self
            .executor
            .spawn(async move { git_binary?.run(&["help", "-a"]).await })
            .await
            .unwrap_or_default()
            .into();
        *self.any_git_binary_help_output.lock() = Some(output.clone());
        output
    }
}

#[derive(Clone, Debug)]
pub struct GitRepositoryCheckpoint {
    pub commit_sha: Oid,
}

#[derive(Debug)]
pub struct GitCommitter {
    pub name: Option<String>,
    pub email: Option<String>,
}

#[derive(Clone, Debug)]
pub struct GitCommitTemplate {
    pub template: String,
}

pub async fn get_git_committer(cx: &AsyncApp) -> GitCommitter {
    if cfg!(any(feature = "test-support", test)) {
        return GitCommitter {
            name: None,
            email: None,
        };
    }

    let git_binary_path =
        if cfg!(target_os = "macos") && option_env!("ZODE_BUNDLE").as_deref() == Some("true") {
            cx.update(|cx| {
                cx.path_for_auxiliary_executable("git")
                    .context(mark("could not find git binary path"))
                    .log_err()
            })
        } else {
            None
        };

    let git = GitBinary::new(
        git_binary_path.unwrap_or(PathBuf::from("git")),
        paths::home_dir().clone(),
        paths::home_dir().join(".git"),
        cx.background_executor().clone(),
        true,
    );

    cx.background_spawn(async move {
        let name = git
            .run(&["config", "--global", "user.name"])
            .await
            .log_err();
        let email = git
            .run(&["config", "--global", "user.email"])
            .await
            .log_err();
        GitCommitter { name, email }
    })
    .await
}

impl RealGitRepository {
    fn switch_to_new_branch(
        &self,
        name: String,
        base_branch: Option<String>,
        track: Option<&'static str>,
    ) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();

        self.executor
            .spawn(async move {
                let mut args = vec!["switch"];
                args.extend(track);
                args.extend(["-c", &name]);
                if let Some(base) = &base_branch {
                    // The base can come from a peer over the network; one that
                    // reads as an option (`--discard-changes`) must not reach git.
                    anyhow::ensure!(!base.starts_with('-'), "invalid base branch {base:?}");
                    args.push(base);
                }

                git_binary?.run(&args).await?;
                anyhow::Ok(())
            })
            .boxed()
    }
}

impl GitRepository for RealGitRepository {
    fn reload_index(&self) {
        if let Ok(mut index) = self.repository.lock().index() {
            _ = index.read(false);
        }
    }

    fn path(&self) -> PathBuf {
        let repo = self.repository.lock();
        repo.path().into()
    }

    fn main_repository_path(&self) -> PathBuf {
        let repo = self.repository.lock();
        repo.commondir().into()
    }

    fn recent_commit_subjects(&self, count: usize) -> BoxFuture<'_, Result<Vec<String>>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let output = git
                    .build_command(&["log", &format!("-n{count}"), "--format=%s", "HEAD"])
                    .output()
                    .await?;
                if !output.status.success() {
                    // `git log` fails on a repository with no commits, which
                    // has no subjects to give rather than an error to report.
                    let has_head = git
                        .build_command(&["rev-parse", "--verify", "--quiet", "HEAD"])
                        .output()
                        .await?
                        .status
                        .success();
                    if has_head {
                        bail!(tr_message!(
                            "git log failed: {stderr}",
                            stderr = String::from_utf8_lossy(&output.stderr).trim()
                        ));
                    }
                    return Ok(Vec::new());
                }
                Ok(String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .map(str::to_string)
                    .collect())
            })
            .boxed()
    }

    fn show(&self, commit: String) -> BoxFuture<'_, Result<CommitDetails>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let output = git
                    .build_command(&[
                        "show",
                        "--no-patch",
                        "--format=%H%x00%B%x00%at%x00%ae%x00%an%x00",
                        // Without it a name from elsewhere such as `--output=x`
                        // is an option, and writes a file.
                        "--end-of-options",
                        &commit,
                    ])
                    .output()
                    .await?;
                let output = std::str::from_utf8(&output.stdout)?;
                let fields = output.split('\0').collect::<Vec<_>>();
                if fields.len() != 6 {
                    bail!("unexpected git-show output for {commit:?}: {output:?}")
                }
                let sha = fields[0].to_string().into();
                let message = fields[1].to_string().into();
                let commit_timestamp = fields[2].parse()?;
                let author_email = fields[3].to_string().into();
                let author_name = fields[4].to_string().into();
                Ok(CommitDetails {
                    sha,
                    message,
                    commit_timestamp,
                    author_email,
                    author_name,
                })
            })
            .boxed()
    }

    fn load_commit(&self, commit: String, cx: AsyncApp) -> BoxFuture<'_, Result<CommitDiff>> {
        if self.repository.lock().workdir().is_none() {
            return future::ready(Err(anyhow!("no working directory"))).boxed();
        }
        let git_binary = self.git_binary();
        cx.background_spawn(async move {
            let git = git_binary?;
            let show_output = git
                .build_command(&[
                    "show",
                    "--format=",
                    "-z",
                    "--no-renames",
                    "--name-status",
                    "--first-parent",
                ])
                .arg(&commit)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .await
                .context("starting git show process")?;

            let show_stdout = String::from_utf8_lossy(&show_output.stdout);
            let changes = parse_git_diff_name_status(&show_stdout);
            let parent_sha = format!("{}^", commit);

            let mut cat_file_process = git
                .build_command(&["cat-file", "--batch=%(objectsize)"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .context("starting git cat-file process")?;

            let mut files = Vec::<CommitFile>::new();
            let mut stdin = BufWriter::with_capacity(512, cat_file_process.stdin.take().unwrap());
            let mut stdout = BufReader::new(cat_file_process.stdout.take().unwrap());
            let mut info_line = String::new();
            let mut newline = [b'\0'];
            for (path, status_code) in changes {
                // git-show outputs `/`-delimited paths even on Windows.
                let Some(rel_path) = RelPath::unix(path).log_err() else {
                    continue;
                };

                match status_code {
                    StatusCode::Modified => {
                        stdin.write_all(commit.as_bytes()).await?;
                        stdin.write_all(b":").await?;
                        stdin.write_all(path.as_bytes()).await?;
                        stdin.write_all(b"\n").await?;
                        stdin.write_all(parent_sha.as_bytes()).await?;
                        stdin.write_all(b":").await?;
                        stdin.write_all(path.as_bytes()).await?;
                        stdin.write_all(b"\n").await?;
                    }
                    StatusCode::Added => {
                        stdin.write_all(commit.as_bytes()).await?;
                        stdin.write_all(b":").await?;
                        stdin.write_all(path.as_bytes()).await?;
                        stdin.write_all(b"\n").await?;
                    }
                    StatusCode::Deleted => {
                        stdin.write_all(parent_sha.as_bytes()).await?;
                        stdin.write_all(b":").await?;
                        stdin.write_all(path.as_bytes()).await?;
                        stdin.write_all(b"\n").await?;
                    }
                    _ => continue,
                }
                stdin.flush().await?;

                info_line.clear();
                stdout.read_line(&mut info_line).await?;

                let len = info_line.trim_end().parse().with_context(|| {
                    format!("invalid object size output from cat-file {info_line}")
                })?;
                let mut text_bytes = vec![0; len];
                stdout.read_exact(&mut text_bytes).await?;
                stdout.read_exact(&mut newline).await?;

                let mut old_text = None;
                let mut new_text = None;
                let mut is_binary = is_binary_content(&text_bytes);
                let text = if is_binary {
                    String::new()
                } else {
                    String::from_utf8_lossy(&text_bytes).to_string()
                };

                match status_code {
                    StatusCode::Modified => {
                        info_line.clear();
                        stdout.read_line(&mut info_line).await?;
                        let len = info_line.trim_end().parse().with_context(|| {
                            format!("invalid object size output from cat-file {}", info_line)
                        })?;
                        let mut parent_bytes = vec![0; len];
                        stdout.read_exact(&mut parent_bytes).await?;
                        stdout.read_exact(&mut newline).await?;
                        is_binary = is_binary || is_binary_content(&parent_bytes);
                        if is_binary {
                            old_text = Some(String::new());
                            new_text = Some(String::new());
                        } else {
                            old_text = Some(String::from_utf8_lossy(&parent_bytes).to_string());
                            new_text = Some(text);
                        }
                    }
                    StatusCode::Added => new_text = Some(text),
                    StatusCode::Deleted => old_text = Some(text),
                    _ => continue,
                }

                files.push(CommitFile {
                    path: RepoPath(Arc::from(rel_path)),
                    old_text,
                    new_text,
                    is_binary,
                })
            }

            Ok(CommitDiff { files })
        })
        .boxed()
    }

    fn operation_in_progress(&self) -> BoxFuture<'_, Result<Option<GitOperation>>> {
        let git_directory = self.path();
        self.executor
            .spawn(async move { operation_in_directory(&git_directory) })
            .boxed()
    }

    fn step_operation(
        &self,
        operation: GitOperation,
        step: OperationStep,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        let git_directory = self.path();
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                anyhow::ensure!(
                    operation_in_directory(&git_directory)? == Some(operation),
                    tr_message!(
                        "This checkout is no longer in the middle of a {command}.",
                        command = operation.command()
                    )
                );
                anyhow::ensure!(
                    step != OperationStep::Skip || operation.can_skip(),
                    mark("A merge has no commit to skip.")
                );
                run_operation(
                    &git,
                    &git_directory,
                    &[operation.command(), step.flag()],
                    &env,
                )
                .await
            })
            .boxed()
    }

    fn cherry_pick(
        &self,
        commit: Oid,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        let git_directory = self.path();
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                ensure_nothing_paused(&git_directory)?;
                let commit = commit.to_string();
                run_operation(&git, &git_directory, &["cherry-pick", &commit], &env).await
            })
            .boxed()
    }

    fn revert(
        &self,
        commit: Oid,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        let git_directory = self.path();
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                ensure_nothing_paused(&git_directory)?;
                let commit = commit.to_string();
                run_operation(
                    &git,
                    &git_directory,
                    &["revert", "--no-edit", &commit],
                    &env,
                )
                .await
            })
            .boxed()
    }

    fn commits_left_behind(&self, target: Oid) -> BoxFuture<'_, Result<usize>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let attached = git
                    .build_command(&["symbolic-ref", "--quiet", "HEAD"])
                    .output()
                    .await?;
                if attached.status.success() {
                    return Ok(0);
                }
                // A stash made here has HEAD for a parent, and holds it only
                // until it is popped.
                let count = git
                    .run(&[
                        "rev-list",
                        "--count",
                        "HEAD",
                        "--not",
                        &target.to_string(),
                        "--exclude=refs/stash",
                        "--glob=refs/*",
                    ])
                    .await?;
                count.trim().parse().context("the number of commits")
            })
            .boxed()
    }

    fn checkout_commit(
        &self,
        commit: Oid,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        let git_directory = self.path();
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                // Git drops the state of a merge, cherry-pick or revert on
                // checkout, even one that succeeds.
                ensure_nothing_paused(&git_directory)?;
                // Git replaces ignored files without a word unless told not to.
                let commit = commit.to_string();
                let output = git
                    .build_command(&["checkout", "--no-overwrite-ignore", "--detach", &commit])
                    .envs(env.iter())
                    .output()
                    .await?;
                anyhow::ensure!(output.status.success(), "{}", command_output(&output));
                Ok(())
            })
            .boxed()
    }

    fn reset(
        &self,
        commit: String,
        mode: ResetMode,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();
        async move {
            let mode_flag = match mode {
                ResetMode::Mixed => "--mixed",
                ResetMode::Soft => "--soft",
            };

            let git = git_binary?;
            let output = git
                .build_command(&["reset", mode_flag, &commit])
                .envs(env.iter())
                .output()
                .await?;
            anyhow::ensure!(
                output.status.success(),
                tr_message!(
                    "Failed to reset:\n{stderr}",
                    stderr = String::from_utf8_lossy(&output.stderr)
                )
            );
            Ok(())
        }
        .boxed()
    }

    fn checkout_files(
        &self,
        commit: String,
        paths: Vec<RepoPath>,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();
        async move {
            if paths.is_empty() {
                return Ok(());
            }

            let git = git_binary?;
            let output = git
                .build_command(&["--literal-pathspecs", "checkout", &commit, "--"])
                .envs(env.iter())
                .args(paths.iter().map(|path| path.as_unix_str()))
                .output()
                .await?;
            anyhow::ensure!(
                output.status.success(),
                tr_message!(
                    "Failed to checkout files:\n{stderr}",
                    stderr = String::from_utf8_lossy(&output.stderr)
                )
            );
            Ok(())
        }
        .boxed()
    }

    fn load_index_text(&self, path: RepoPath) -> BoxFuture<'_, Option<String>> {
        // https://git-scm.com/book/en/v2/Git-Internals-Git-Objects
        const GIT_MODE_SYMLINK: u32 = 0o120000;

        let repo = self.repository.clone();
        self.executor
            .spawn(async move {
                fn logic(repo: &git2::Repository, path: &RepoPath) -> Result<Option<String>> {
                    let mut index = repo.index()?;
                    index.read(false)?;

                    const STAGE_NORMAL: i32 = 0;
                    // git2 unwraps internally on empty paths or `.`
                    if path.is_empty() {
                        bail!("empty path has no index text");
                    }
                    let Some(entry) = index.get_path(path.as_std_path(), STAGE_NORMAL) else {
                        return Ok(None);
                    };
                    if entry.mode == GIT_MODE_SYMLINK {
                        return Ok(None);
                    }

                    let content = repo.find_blob(entry.id)?.content().to_owned();
                    Ok(String::from_utf8(content).ok())
                }

                logic(&repo.lock(), &path)
                    .context("loading index text")
                    .log_err()
                    .flatten()
            })
            .boxed()
    }

    fn load_committed_text(&self, path: RepoPath) -> BoxFuture<'_, Option<String>> {
        let repo = self.repository.clone();
        self.executor
            .spawn(async move {
                fn logic(repo: &git2::Repository, path: &RepoPath) -> Result<Option<String>> {
                    let head = repo.head()?.peel_to_tree()?;
                    // git2 unwraps internally on empty paths or `.`
                    if path.is_empty() {
                        return Err(anyhow!("empty path has no committed text"));
                    }
                    let Some(entry) = head.get_path(path.as_std_path()).ok() else {
                        return Ok(None);
                    };
                    if entry.filemode() == i32::from(git2::FileMode::Link) {
                        return Ok(None);
                    }
                    let content = repo.find_blob(entry.id())?.content().to_owned();
                    Ok(String::from_utf8(content).ok())
                }

                logic(&repo.lock(), &path)
                    .context("loading committed text")
                    .log_err()
                    .flatten()
            })
            .boxed()
    }

    fn load_blob_content(&self, oid: Oid) -> BoxFuture<'_, Result<String>> {
        let repo = self.repository.clone();
        self.executor
            .spawn(async move {
                let repo = repo.lock();
                let content = repo.find_blob(oid.0)?.content().to_owned();
                Ok(String::from_utf8(content)?)
            })
            .boxed()
    }

    fn load_commit_template(&self) -> BoxFuture<'_, Result<Option<GitCommitTemplate>>> {
        let working_directory_and_git_binary = self.working_directory().map(|working_directory| {
            (
                working_directory.clone(),
                GitBinary::new(
                    self.any_git_binary_path.clone(),
                    working_directory,
                    self.path(),
                    self.executor.clone(),
                    self.is_trusted(),
                ),
            )
        });

        self.executor
            .spawn(async move {
                let (working_directory, git_binary) = working_directory_and_git_binary?;

                let output = git_binary
                    .build_command(&["config", "--get", "commit.template"])
                    .output()
                    .await
                    .context("failed to run git config --get commit.template")?;

                let raw_path = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if !output.status.success() || raw_path.is_empty() {
                    return Ok(None);
                }

                let path = PathBuf::from(&raw_path);
                let path = if let Some(path) = raw_path.strip_prefix("~/") {
                    paths::home_dir().join(path)
                } else if path.is_relative() {
                    working_directory.join(path)
                } else {
                    path
                };

                let template = match std::fs::read_to_string(&path) {
                    Ok(s) if !s.trim().is_empty() => Some(s),
                    Err(err) => {
                        log::warn!("failed to read commit template {}: {}", path.display(), err);
                        None
                    }
                    _ => None,
                };

                Ok(template.map(|template| GitCommitTemplate { template }))
            })
            .boxed()
    }

    fn set_index_text(
        &self,
        path: RepoPath,
        content: Option<String>,
        env: Arc<HashMap<String, String>>,
        is_executable: bool,
    ) -> BoxFuture<'_, anyhow::Result<()>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let mode = if is_executable { "100755" } else { "100644" };

                if let Some(content) = content {
                    let mut child = git
                        .build_command(&["hash-object", "-w", "--stdin"])
                        .envs(env.iter())
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .spawn()?;
                    let mut stdin = child.stdin.take().unwrap();
                    stdin.write_all(content.as_bytes()).await?;
                    stdin.flush().await?;
                    drop(stdin);
                    let output = child.output().await?.stdout;
                    let sha = str::from_utf8(&output)?.trim();

                    log::debug!("indexing SHA: {sha}, path {path:?}");

                    let output = git
                        .build_command(&["update-index", "--add", "--cacheinfo", mode, sha])
                        .envs(env.iter())
                        .arg(path.as_unix_str())
                        .output()
                        .await?;

                    anyhow::ensure!(
                        output.status.success(),
                        tr_message!(
                            "Failed to stage:\n{stderr}",
                            stderr = String::from_utf8_lossy(&output.stderr)
                        )
                    );
                } else {
                    log::debug!("removing path {path:?} from the index");
                    let output = git
                        .build_command(&["update-index", "--force-remove", "--"])
                        .envs(env.iter())
                        .arg(path.as_unix_str())
                        .output()
                        .await?;
                    anyhow::ensure!(
                        output.status.success(),
                        tr_message!(
                            "Failed to unstage:\n{stderr}",
                            stderr = String::from_utf8_lossy(&output.stderr)
                        )
                    );
                }

                Ok(())
            })
            .boxed()
    }

    fn remote_url(&self, name: &str) -> BoxFuture<'_, Option<String>> {
        let repo = self.repository.clone();
        let name = name.to_owned();
        self.executor
            .spawn(async move {
                let repo = repo.lock();
                let remote = repo.find_remote(&name).ok()?;
                remote.url().map(|url| url.to_string())
            })
            .boxed()
    }

    fn revparse_batch(&self, revs: Vec<String>) -> BoxFuture<'_, Result<Vec<Option<String>>>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let mut process = git
                    .build_command(&["cat-file", "--batch-check=%(objectname)"])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()?;

                let stdin = process
                    .stdin
                    .take()
                    .context("no stdin for git cat-file subprocess")?;
                let mut stdin = BufWriter::new(stdin);
                for rev in &revs {
                    stdin.write_all(rev.as_bytes()).await?;
                    stdin.write_all(b"\n").await?;
                }
                stdin.flush().await?;
                drop(stdin);

                let output = process.output().await?;
                let output = std::str::from_utf8(&output.stdout)?;
                let shas = output
                    .lines()
                    .map(|line| {
                        if line.ends_with("missing") {
                            None
                        } else {
                            Some(line.to_string())
                        }
                    })
                    .collect::<Vec<_>>();

                if shas.len() != revs.len() {
                    // In an octopus merge, git cat-file still only outputs the first sha from MERGE_HEAD.
                    bail!("unexpected number of shas")
                }

                Ok(shas)
            })
            .boxed()
    }

    fn merge_message(&self) -> BoxFuture<'_, Option<String>> {
        let path = self.path().join("MERGE_MSG");
        self.executor
            .spawn(async move { std::fs::read_to_string(&path).ok() })
            .boxed()
    }

    fn status(&self, path_prefixes: &[RepoPath]) -> Task<Result<GitStatus>> {
        let git = match self.git_binary() {
            Ok(git) => git,
            Err(e) => return Task::ready(Err(e)),
        };
        let args = git_status_args(path_prefixes);
        log::debug!("Checking for git status in {path_prefixes:?}");
        self.executor.spawn(async move {
            let output = git.build_command(&args).output().await?;
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                stdout.parse()
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr);
                anyhow::bail!(tr_message!("git status failed: {stderr}", stderr));
            }
        })
    }

    fn diff_tree(&self, request: DiffTreeType) -> BoxFuture<'_, Result<TreeDiff>> {
        let git = match self.git_binary() {
            Ok(git) => git,
            Err(e) => return Task::ready(Err(e)).boxed(),
        };

        let mut args = vec![
            OsString::from("diff-tree"),
            OsString::from("-r"),
            OsString::from("-z"),
            OsString::from("--no-renames"),
        ];
        match request {
            DiffTreeType::MergeBase { base, head } => {
                args.push("--merge-base".into());
                args.push("--end-of-options".into());
                args.push(OsString::from(base.as_str()));
                args.push(OsString::from(head.as_str()));
            }
            DiffTreeType::Since { base, head } => {
                args.push("--end-of-options".into());
                args.push(OsString::from(base.as_str()));
                args.push(OsString::from(head.as_str()));
            }
        }

        self.executor
            .spawn(async move {
                let output = git.build_command(&args).output().await?;
                if output.status.success() {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    stdout.parse()
                } else {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    anyhow::bail!(tr_message!("git status failed: {stderr}", stderr));
                }
            })
            .boxed()
    }

    fn stash_entries(&self) -> BoxFuture<'_, Result<GitStash>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let output = git
                    .build_command(&["stash", "list", "--pretty=format:%gd%x00%H%x00%ct%x00%s"])
                    .output()
                    .await?;
                if output.status.success() {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    stdout.parse()
                } else {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    anyhow::bail!(tr_message!("git status failed: {stderr}", stderr));
                }
            })
            .boxed()
    }

    fn branches(&self) -> BoxFuture<'_, Result<Vec<Branch>>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let fields = [
                    "%(HEAD)",
                    "%(objectname)",
                    "%(parent)",
                    "%(refname)",
                    "%(upstream)",
                    "%(upstream:track)",
                    "%(committerdate:unix)",
                    "%(authorname)",
                    "%(contents:subject)",
                ]
                .join("%00");
                let args = vec![
                    "for-each-ref",
                    "refs/heads/**/*",
                    "refs/remotes/**/*",
                    "--format",
                    &fields,
                ];
                let git = git_binary?;
                let output = git.build_command(&args).output().await?;

                anyhow::ensure!(
                    output.status.success(),
                    tr_message!(
                        "Failed to git git branches:\n{stderr}",
                        stderr = String::from_utf8_lossy(&output.stderr)
                    )
                );

                let input = String::from_utf8_lossy(&output.stdout);

                let mut branches = parse_branch_input(&input)?;
                if branches.is_empty() {
                    let args = vec!["symbolic-ref", "--quiet", "HEAD"];

                    let output = git.build_command(&args).output().await?;

                    // git symbolic-ref returns a non-0 exit code if HEAD points
                    // to something other than a branch
                    if output.status.success() {
                        let name = String::from_utf8_lossy(&output.stdout).trim().to_string();

                        branches.push(Branch {
                            ref_name: name.into(),
                            is_head: true,
                            upstream: None,
                            most_recent_commit: None,
                        });
                    }
                }

                Ok(branches)
            })
            .boxed()
    }

    /// One `for-each-ref` pass, not one command per tag: a repository with a
    /// thousand release tags must not mean a thousand processes.
    ///
    /// `%00` separates the fields because a NUL can never appear inside a ref
    /// name, message or sha -- a space or a tab could.
    fn tags(&self) -> BoxFuture<'_, Result<Vec<Tag>>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let fields = [
                    "%(refname:short)",
                    "%(objectname)",
                    "%(objecttype)",
                    "%(contents:subject)",
                    "%(creatordate:unix)",
                ]
                .join("%00");
                let git = git_binary?;
                let output = git
                    .build_command(&["for-each-ref", "refs/tags/**", "--format", &fields])
                    .output()
                    .await?;

                anyhow::ensure!(
                    output.status.success(),
                    tr_message!(
                        "Failed to list git tags:\n{stderr}",
                        stderr = String::from_utf8_lossy(&output.stderr)
                    )
                );

                Ok(parse_tag_input(&String::from_utf8_lossy(&output.stdout)))
            })
            .boxed()
    }

    fn checkout_tag(&self, name: String) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let output = git
                    .build_command(&["checkout", &format!("tags/{name}")])
                    .output()
                    .await?;

                anyhow::ensure!(
                    output.status.success(),
                    tr_message!(
                        "Failed to checkout tag:\n{stderr}",
                        stderr = String::from_utf8_lossy(&output.stderr)
                    )
                );
                Ok(())
            })
            .boxed()
    }

    fn worktrees(&self) -> BoxFuture<'_, Result<Vec<Worktree>>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let output = git
                    .build_command(&["worktree", "list", "--porcelain"])
                    .output()
                    .await?;
                if output.status.success() {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    Ok(parse_worktrees_from_str(&stdout))
                } else {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    anyhow::bail!(tr_message!("git worktree list failed: {stderr}", stderr));
                }
            })
            .boxed()
    }

    fn create_worktree(
        &self,
        target: CreateWorktreeTarget,
        path: PathBuf,
    ) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();
        let args = worktree_add_args(&target, &path);

        self.executor
            .spawn(async move {
                let parent = path.parent().unwrap_or(&path);
                let made = missing_ancestors(parent);
                std::fs::create_dir_all(parent)?;
                let outcome = async { run_worktree_add(&git_binary?, &args).await }.await;
                if outcome.is_err() {
                    remove_empty_directories(&made);
                }
                outcome
            })
            .boxed()
    }

    fn create_sparse_worktree(
        &self,
        target: CreateWorktreeTarget,
        path: PathBuf,
        directories: Vec<String>,
    ) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();
        let directories = sparse_directories(directories);
        let mut args = worktree_add_args(&target, &path);
        args.insert(2, "--no-checkout".into());
        let made_branch = match target {
            CreateWorktreeTarget::NewBranch { branch_name, .. } => Some(branch_name),
            CreateWorktreeTarget::ExistingBranch { .. } | CreateWorktreeTarget::Detached { .. } => {
                None
            }
        };

        self.executor
            .spawn(async move {
                let directories = directories?;
                let git = git_binary?;
                let parent = path.parent().unwrap_or(&path);
                let made = missing_ancestors(parent);
                std::fs::create_dir_all(parent)?;
                if let Err(error) = run_worktree_add(&git, &args).await {
                    remove_empty_directories(&made);
                    return Err(error);
                }
                let Err(error) = check_out_directories(&git, &path, &directories).await else {
                    return Ok(());
                };
                let left = take_back_worktree(&git, &path, made_branch.as_deref()).await;
                remove_empty_directories(&made);
                match left {
                    Ok(()) => Err(error),
                    Err(left) => Err(error.context(tr_message!(
                        "The half-made worktree at {path} could not be removed: {left}",
                        path = path.display(),
                        left = format_args!("{:#}", left)
                    ))),
                }
            })
            .boxed()
    }

    fn load_file_bytes(
        &self,
        path: RepoPath,
        version: FileVersion,
        limit: u64,
    ) -> BoxFuture<'_, Result<Option<FileBytes>>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let spec = match version {
                    FileVersion::Worktree => {
                        return working_file_bytes(
                            git.working_directory(),
                            path.as_std_path(),
                            limit,
                        );
                    }
                    FileVersion::Revision(revision) => {
                        format!("{revision}:{}", path.as_unix_str())
                    }
                    FileVersion::Object(oid) => oid.to_string(),
                };
                blob_bytes(&git, &spec, limit).await
            })
            .boxed()
    }

    fn carry_ignored_files(
        &self,
        main: PathBuf,
        worktree: PathBuf,
        shared: Vec<String>,
    ) -> BoxFuture<'_, Result<CarriedFiles>> {
        let git_in = |directory| {
            GitBinary::new(
                self.any_git_binary_path.clone(),
                directory,
                self.path(),
                self.executor.clone(),
                self.is_trusted(),
            )
        };
        let (main, worktree) = (git_in(main), git_in(worktree));
        self.executor
            .spawn(worktree_files::carry(
                main,
                worktree,
                shared,
                Default::default(),
            ))
            .boxed()
    }

    fn check_worktree_removal(&self, path: PathBuf) -> BoxFuture<'_, Result<Option<String>>> {
        let git = GitBinary::new(
            self.any_git_binary_path.clone(),
            path.clone(),
            self.path(),
            self.executor.clone(),
            self.is_trusted(),
        );
        self.executor
            .spawn(async move {
                if smol::fs::metadata(&path).await.is_err() {
                    return Ok(None);
                }
                removal_refusal(&git, &path).await
            })
            .boxed()
    }

    fn remove_worktree(&self, path: PathBuf, force: bool) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();

        self.executor
            .spawn(async move {
                let mut args: Vec<OsString> = vec!["worktree".into(), "remove".into()];
                if force {
                    args.push("--force".into());
                }
                args.push("--".into());
                args.push(path.as_os_str().into());
                let git_binary = git_binary?;
                #[cfg(windows)]
                let removed = remove_without_junctions(&git_binary, &args, &path, force).await;
                #[cfg(not(windows))]
                let removed = git_binary.run(&args).await.map(drop);
                removed?;
                if path.is_dir() {
                    smol::unblock(move || worktree_files::remove_left_links(&path))
                        .await
                        .context("clearing up after git worktree remove")
                        .log_err();
                }
                anyhow::Ok(())
            })
            .boxed()
    }

    fn rename_worktree(&self, old_path: PathBuf, new_path: PathBuf) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();

        self.executor
            .spawn(async move {
                let args: Vec<OsString> = vec![
                    "worktree".into(),
                    "move".into(),
                    "--".into(),
                    old_path.as_os_str().into(),
                    new_path.as_os_str().into(),
                ];
                git_binary?.run(&args).await?;
                anyhow::Ok(())
            })
            .boxed()
    }

    fn checkout_branch_in_worktree(
        &self,
        branch_name: String,
        worktree_path: PathBuf,
        create: bool,
    ) -> BoxFuture<'_, Result<()>> {
        let git_binary = GitBinary::new(
            self.any_git_binary_path.clone(),
            worktree_path,
            self.path(),
            self.executor.clone(),
            self.is_trusted(),
        );

        self.executor
            .spawn(async move {
                if create {
                    git_binary.run(&["checkout", "-b", &branch_name]).await?;
                } else {
                    git_binary.run(&["checkout", &branch_name]).await?;
                }
                anyhow::Ok(())
            })
            .boxed()
    }

    fn change_branch(&self, name: String) -> BoxFuture<'_, Result<()>> {
        let repo = self.repository.clone();
        let git_binary = self.git_binary();
        let branch = self.executor.spawn(async move {
            let repo = repo.lock();
            let branch = if let Ok(branch) = repo.find_branch(&name, BranchType::Local) {
                branch
            } else if let Ok(revision) = repo.find_branch(&name, BranchType::Remote) {
                let (_, branch_name) = name.split_once("/").context("Unexpected branch format")?;

                let revision = revision.get();
                let branch_commit = revision.peel_to_commit()?;
                let mut branch = match repo.branch(&branch_name, &branch_commit, false) {
                    Ok(branch) => branch,
                    Err(err) if err.code() == ErrorCode::Exists => {
                        repo.find_branch(&branch_name, BranchType::Local)?
                    }
                    Err(err) => {
                        return Err(err.into());
                    }
                };

                branch.set_upstream(Some(&name))?;
                branch
            } else {
                anyhow::bail!(tr_message!("Branch '{name}' not found", name));
            };

            Ok(branch
                .name()?
                .context(mark("cannot checkout anonymous branch"))?
                .to_string())
        });

        self.executor
            .spawn(async move {
                let branch = branch.await?;
                git_binary?.run(&["checkout", &branch]).await?;
                anyhow::Ok(())
            })
            .boxed()
    }

    fn create_branch(
        &self,
        name: String,
        base_branch: Option<String>,
    ) -> BoxFuture<'_, Result<()>> {
        let track = (!takes_name_of_base(&name, base_branch.as_deref())).then_some("--no-track");
        self.switch_to_new_branch(name, base_branch, track)
    }

    fn create_tracking_branch(
        &self,
        name: String,
        base_branch: String,
    ) -> BoxFuture<'_, Result<()>> {
        self.switch_to_new_branch(name, Some(base_branch), Some("--track"))
    }

    fn rename_branch(&self, branch: String, new_name: String) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();

        self.executor
            .spawn(async move {
                git_binary?
                    .run(&["branch", "-m", &branch, &new_name])
                    .await?;
                anyhow::Ok(())
            })
            .boxed()
    }

    fn delete_branch(&self, is_remote: bool, name: String) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary().map(|mut git| {
            // Its own checkout may be what was just removed. Git cannot run in
            // there any more, or takes the repository around it.
            if !git.working_directory.join(".git").exists() {
                git.working_directory = self.main_repository_path();
            }
            git
        });

        self.executor
            .spawn(async move {
                anyhow::ensure!(
                    !name.starts_with('-'),
                    tr_message!("`{name}` reads as an option, not a branch", name)
                );
                git_binary?
                    .run(&["branch", if is_remote { "-dr" } else { "-d" }, &name])
                    .await?;
                anyhow::Ok(())
            })
            .boxed()
    }

    fn force_delete_local_branch(&self, name: String) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();

        self.executor
            .spawn(async move {
                anyhow::ensure!(
                    !name.starts_with('-'),
                    tr_message!("`{name}` reads as an option, not a branch", name)
                );
                git_binary?.run(&["branch", "-D", &name]).await?;
                anyhow::Ok(())
            })
            .boxed()
    }

    fn blame(
        &self,
        path: RepoPath,
        content: Rope,
        line_ending: LineEnding,
    ) -> BoxFuture<'_, Result<crate::blame::Blame>> {
        let git = self.git_binary();

        self.executor
            .spawn(async move {
                crate::blame::Blame::for_path(&git?, &path, &content, line_ending).await
            })
            .boxed()
    }

    fn file_history(&self, path: RepoPath) -> BoxFuture<'_, Result<FileHistory>> {
        self.file_history_paginated(path, 0, None)
    }

    fn file_history_paginated(
        &self,
        path: RepoPath,
        skip: usize,
        limit: Option<usize>,
    ) -> BoxFuture<'_, Result<FileHistory>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                // Use a unique delimiter with a hardcoded UUID to separate commits
                // This essentially eliminates any chance of encountering the delimiter in actual commit data
                let commit_delimiter =
                    concat!("<<COMMIT_END-", "3f8a9c2e-7d4b-4e1a-9f6c-8b5d2a1e4c3f>>",);

                let format_string = format!(
                    "--pretty=format:%H%x00%s%x00%B%x00%at%x00%an%x00%ae{}",
                    commit_delimiter
                );

                let mut args = vec!["--literal-pathspecs", "log", "--follow", &format_string];

                let skip_str;
                let limit_str;
                if skip > 0 {
                    skip_str = skip.to_string();
                    args.push("--skip");
                    args.push(&skip_str);
                }
                if let Some(n) = limit {
                    limit_str = n.to_string();
                    args.push("-n");
                    args.push(&limit_str);
                }

                args.push("--");

                let output = git
                    .build_command(&args)
                    .arg(path.as_unix_str())
                    .output()
                    .await?;

                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    bail!(tr_message!("git log failed: {stderr}", stderr));
                }

                let stdout = std::str::from_utf8(&output.stdout)?;
                let mut entries = Vec::new();

                for commit_block in stdout.split(commit_delimiter) {
                    let commit_block = commit_block.trim();
                    if commit_block.is_empty() {
                        continue;
                    }

                    let fields: Vec<&str> = commit_block.split('\0').collect();
                    if fields.len() >= 6 {
                        let sha = fields[0].trim().to_string().into();
                        let subject = fields[1].trim().to_string().into();
                        let message = fields[2].trim().to_string().into();
                        let commit_timestamp = fields[3].trim().parse().unwrap_or(0);
                        let author_name = fields[4].trim().to_string().into();
                        let author_email = fields[5].trim().to_string().into();

                        entries.push(FileHistoryEntry {
                            sha,
                            subject,
                            message,
                            commit_timestamp,
                            author_name,
                            author_email,
                        });
                    }
                }

                Ok(FileHistory { entries, path })
            })
            .boxed()
    }

    fn diff(&self, diff: DiffType) -> BoxFuture<'_, Result<String>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let output = match diff {
                    DiffType::HeadToIndex => {
                        git.build_command(&["diff", "--staged"]).output().await?
                    }
                    DiffType::HeadToWorktree => git.build_command(&["diff"]).output().await?,
                    DiffType::MergeBase { base_ref } => {
                        git.build_command(&["diff", "--merge-base", base_ref.as_ref(), "HEAD"])
                            .output()
                            .await?
                    }
                };

                anyhow::ensure!(
                    output.status.success(),
                    tr_message!(
                        "Failed to run git diff:\n{stderr}",
                        stderr = String::from_utf8_lossy(&output.stderr)
                    )
                );
                Ok(String::from_utf8_lossy(&output.stdout).to_string())
            })
            .boxed()
    }

    fn diff_head_to_worktree_scoped(
        &self,
        request: crate::bounded_diff::ScopedDiff,
    ) -> BoxFuture<'_, Result<Option<crate::bounded_diff::BoundedDiff>>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                crate::bounded_diff::diff_head_to_worktree(&git_binary?, request).await
            })
            .boxed()
    }

    fn diff_stat(
        &self,
        path_prefixes: &[RepoPath],
    ) -> BoxFuture<'_, Result<crate::status::GitDiffStat>> {
        let path_prefixes = path_prefixes.to_vec();
        let git_binary = self.git_binary();

        self.executor
            .spawn(async move {
                let git_binary = git_binary?;
                let mut args: Vec<String> = vec![
                    "--literal-pathspecs".into(),
                    "diff".into(),
                    "--numstat".into(),
                    "--no-renames".into(),
                    "HEAD".into(),
                ];
                if !path_prefixes.is_empty() {
                    args.push("--".into());
                    args.extend(
                        path_prefixes
                            .iter()
                            .map(|p| p.as_std_path().to_string_lossy().into_owned()),
                    );
                }
                let output = git_binary.run(&args).await?;
                Ok(crate::status::parse_numstat(&output))
            })
            .boxed()
    }

    fn stage_paths(
        &self,
        paths: Vec<RepoPath>,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                if !paths.is_empty() {
                    let git = git_binary?;
                    let output = git
                        .build_command(&["update-index", "--add", "--remove", "--"])
                        .envs(env.iter())
                        .args(paths.iter().map(|p| p.as_unix_str()))
                        .output()
                        .await?;
                    anyhow::ensure!(
                        output.status.success(),
                        tr_message!(
                            "Failed to stage paths:\n{stderr}",
                            stderr = String::from_utf8_lossy(&output.stderr)
                        )
                    );
                }
                Ok(())
            })
            .boxed()
    }

    fn unstage_paths(
        &self,
        paths: Vec<RepoPath>,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();

        self.executor
            .spawn(async move {
                if !paths.is_empty() {
                    let git = git_binary?;
                    let output = git
                        .build_command(&["--literal-pathspecs", "reset", "--quiet", "--"])
                        .envs(env.iter())
                        .args(paths.iter().map(|p| p.as_std_path()))
                        .output()
                        .await?;

                    anyhow::ensure!(
                        output.status.success(),
                        tr_message!(
                            "Failed to unstage:\n{stderr}",
                            stderr = String::from_utf8_lossy(&output.stderr)
                        )
                    );
                }
                Ok(())
            })
            .boxed()
    }

    fn stash_paths(
        &self,
        paths: Vec<RepoPath>,
        message: Option<String>,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let mut command = git.build_command(&[
                    "--literal-pathspecs",
                    "stash",
                    "push",
                    "--quiet",
                    "--include-untracked",
                ]);
                command.envs(env.iter());
                if let Some(message) = &message {
                    command.arg("-m").arg(message);
                }
                let output = if paths.is_empty() {
                    command.output().await?
                } else {
                    // Read from stdin rather than argv: a checkout with
                    // thousands of changed files would exceed ARG_MAX.
                    let mut child = command
                        .args(["--pathspec-from-file=-", "--pathspec-file-nul"])
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .spawn()?;
                    let mut stdin = child.stdin.take().context(mark("no stdin for git stash"))?;
                    for path in &paths {
                        stdin.write_all(path.as_unix_str().as_bytes()).await?;
                        stdin.write_all(b"\0").await?;
                    }
                    stdin.flush().await?;
                    drop(stdin);
                    child.output().await?
                };

                anyhow::ensure!(
                    output.status.success(),
                    tr_message!(
                        "Failed to stash:\n{stderr}",
                        stderr = String::from_utf8_lossy(&output.stderr)
                    )
                );
                Ok(())
            })
            .boxed()
    }

    fn stash_pop(
        &self,
        index: Option<usize>,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let mut args = vec!["stash".to_string(), "pop".to_string()];
                if let Some(index) = index {
                    args.push(format!("stash@{{{}}}", index));
                }
                let output = git.build_command(&args).envs(env.iter()).output().await?;

                anyhow::ensure!(
                    output.status.success(),
                    tr_message!(
                        "Failed to stash pop:\n{stderr}",
                        stderr = String::from_utf8_lossy(&output.stderr)
                    )
                );
                Ok(())
            })
            .boxed()
    }

    fn stash_apply_restoring_index(
        &self,
        index: usize,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let entry = format!("stash@{{{index}}}");
                let output = git
                    .build_command(&["stash", "apply", "--index", &entry])
                    .envs(env.iter())
                    .output()
                    .await?;
                if output.status.success() {
                    return Ok(());
                }
                let stderr = String::from_utf8_lossy(&output.stderr);
                // git says this only when the staged part cannot be put back,
                // and says it before the working tree is touched, so a plain
                // apply starts from the same state.
                let output = if stderr.contains("without --index") {
                    git.build_command(&["stash", "apply", &entry])
                        .envs(env.iter())
                        .output()
                        .await?
                } else {
                    output
                };
                anyhow::ensure!(
                    output.status.success(),
                    tr_message!(
                        "Failed to apply stash:\n{stderr}{stdout}",
                        stderr = String::from_utf8_lossy(&output.stderr),
                        stdout = // The CONFLICT lines naming each path go to stdout.
                    String::from_utf8_lossy(&output.stdout)
                    )
                );
                Ok(())
            })
            .boxed()
    }

    fn stash_apply(
        &self,
        index: Option<usize>,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let mut args = vec!["stash".to_string(), "apply".to_string()];
                if let Some(index) = index {
                    args.push(format!("stash@{{{}}}", index));
                }
                let output = git.build_command(&args).envs(env.iter()).output().await?;

                anyhow::ensure!(
                    output.status.success(),
                    tr_message!(
                        "Failed to apply stash:\n{stderr}",
                        stderr = String::from_utf8_lossy(&output.stderr)
                    )
                );
                Ok(())
            })
            .boxed()
    }

    fn stash_drop(
        &self,
        index: Option<usize>,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let mut args = vec!["stash".to_string(), "drop".to_string()];
                if let Some(index) = index {
                    args.push(format!("stash@{{{}}}", index));
                }
                let output = git.build_command(&args).envs(env.iter()).output().await?;

                anyhow::ensure!(
                    output.status.success(),
                    tr_message!(
                        "Failed to stash drop:\n{stderr}",
                        stderr = String::from_utf8_lossy(&output.stderr)
                    )
                );
                Ok(())
            })
            .boxed()
    }

    fn commit(
        &self,
        message: SharedString,
        name_and_email: Option<(SharedString, SharedString)>,
        options: CommitOptions,
        ask_pass: AskPassDelegate,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();
        let executor = self.executor.clone();
        // Note: Do not spawn this command on the background thread, it might pop open the credential helper
        // which we want to block on.
        async move {
            let git = git_binary?;
            let mut cmd = git.build_command(&["commit", "--quiet", "-m"]);
            cmd.envs(env.iter())
                .arg(&message.to_string())
                .arg("--cleanup=strip")
                .arg("--no-verify")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            if options.amend {
                cmd.arg("--amend");
            }

            if options.signoff {
                cmd.arg("--signoff");
            }

            if options.allow_empty {
                cmd.arg("--allow-empty");
            }

            if let Some((name, email)) = name_and_email {
                cmd.arg("--author").arg(&format!("{name} <{email}>"));
            }

            run_git_command(env, ask_pass, cmd, executor).await?;

            Ok(())
        }
        .boxed()
    }

    fn update_ref(&self, ref_name: String, commit: String) -> BoxFuture<'_, Result<()>> {
        self.edit_ref(RefEdit::Update {
            ref_name,
            commit,
            expected_old: None,
        })
    }

    fn update_ref_from(
        &self,
        ref_name: String,
        commit: String,
        expected_old: String,
    ) -> BoxFuture<'_, Result<()>> {
        self.edit_ref(RefEdit::Update {
            ref_name,
            commit,
            expected_old: Some(expected_old),
        })
    }

    fn delete_ref(&self, ref_name: String) -> BoxFuture<'_, Result<()>> {
        self.edit_ref(RefEdit::Delete { ref_name })
    }

    fn repair_worktrees(&self) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let args: Vec<OsString> = vec!["worktree".into(), "repair".into()];
                git_binary?.run(&args).await?;
                Ok(())
            })
            .boxed()
    }

    fn push(
        &self,
        branch_name: String,
        remote_branch_name: String,
        remote_name: String,
        options: Option<PushOptions>,
        ask_pass: AskPassDelegate,
        env: Arc<HashMap<String, String>>,
        cx: AsyncApp,
    ) -> BoxFuture<'_, Result<RemoteCommandOutput>> {
        let working_directory = self.working_directory();
        let git_directory = self.path();
        let executor = cx.background_executor().clone();
        let git_binary_path = self.system_git_binary_path.clone();
        let is_trusted = self.is_trusted();
        // Note: Do not spawn this command on the background thread, it might pop open the credential helper
        // which we want to block on.
        async move {
            let git_binary_path =
                git_binary_path.context(mark("git not found on $PATH, can't push"))?;
            let working_directory = working_directory?;
            anyhow::ensure!(
                !remote_name.starts_with('-'),
                tr_message!(
                    "`{name}` reads as an option, not a remote",
                    name = remote_name
                )
            );
            let git = GitBinary::new(
                git_binary_path,
                working_directory,
                git_directory,
                executor.clone(),
                is_trusted,
            );
            let mut command = git.build_command(&["push"]);
            command
                .envs(env.iter())
                .args(options.map(|option| match option {
                    PushOptions::SetUpstream => "--set-upstream",
                    PushOptions::Force => "--force-with-lease",
                }))
                .arg(remote_name)
                // In full, or a branch named `+x` reads as "by force", and no name as "delete".
                .arg(format!(
                    "refs/heads/{branch_name}:refs/heads/{remote_branch_name}"
                ))
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            run_git_command(env, ask_pass, command, executor).await
        }
        .boxed()
    }

    fn pull(
        &self,
        branch_name: Option<String>,
        remote_name: String,
        rebase: bool,
        ask_pass: AskPassDelegate,
        env: Arc<HashMap<String, String>>,
        cx: AsyncApp,
    ) -> BoxFuture<'_, Result<RemoteCommandOutput>> {
        let working_directory = self.working_directory();
        let git_directory = self.path();
        let executor = cx.background_executor().clone();
        let git_binary_path = self.system_git_binary_path.clone();
        let is_trusted = self.is_trusted();
        // Note: Do not spawn this command on the background thread, it might pop open the credential helper
        // which we want to block on.
        async move {
            let git_binary_path =
                git_binary_path.context(mark("git not found on $PATH, can't pull"))?;
            let working_directory = working_directory?;
            anyhow::ensure!(
                !remote_name.starts_with('-'),
                tr_message!(
                    "`{name}` reads as an option, not a remote",
                    name = remote_name
                )
            );
            // After a `:`, Git reads a local branch to write. No branch name holds one.
            if let Some(name) = &branch_name {
                anyhow::ensure!(
                    !name.contains(':'),
                    tr_message!("`{name}` is not a branch name", name)
                );
            }
            let git = GitBinary::new(
                git_binary_path,
                working_directory,
                git_directory,
                executor.clone(),
                is_trusted,
            );
            let mut command = git.build_command(&["pull"]);
            command.envs(env.iter());

            if rebase {
                command.arg("--rebase");
            }

            command
                .arg(remote_name)
                // In full, or a branch named `+x` is read as `x`, by force.
                .args(branch_name.map(|name| format!("refs/heads/{name}")))
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            run_git_command(env, ask_pass, command, executor).await
        }
        .boxed()
    }

    fn fetch(
        &self,
        fetch_options: FetchOptions,
        ask_pass: AskPassDelegate,
        env: Arc<HashMap<String, String>>,
        cx: AsyncApp,
    ) -> BoxFuture<'_, Result<RemoteCommandOutput>> {
        let working_directory = self.working_directory();
        let git_directory = self.path();
        let fetch_args = fetch_options.command_args();
        // `git fetch -- <name>` takes a directory or a URL as readily as a
        // remote's name; the name is only ever meant to be a remote's.
        let named_remote = fetch_options.remote_name().map(str::to_string);
        let configured_remotes = named_remote.as_ref().map(|_| self.get_all_remotes());
        let git_binary_path = self.system_git_binary_path.clone();
        let executor = cx.background_executor().clone();
        let is_trusted = self.is_trusted();
        // Note: Do not spawn this command on the background thread, it might pop open the credential helper
        // which we want to block on.
        async move {
            let git_binary_path =
                git_binary_path.context(mark("git not found on $PATH, can't fetch"))?;
            let working_directory = working_directory?;
            let fetch_args = fetch_args?;
            if let (Some(name), Some(configured)) = (named_remote, configured_remotes) {
                anyhow::ensure!(
                    configured.await?.iter().any(|remote| remote.name == name),
                    tr_message!(
                        "{name} is not a configured remote",
                        name = format_args!("{:?}", name)
                    )
                );
            }
            let git = GitBinary::new(
                git_binary_path,
                working_directory,
                git_directory,
                executor.clone(),
                is_trusted,
            );
            let mut command = git.build_command(&["fetch"]);
            command
                .args(fetch_args)
                .envs(env.iter())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            run_git_command(env, ask_pass, command, executor).await
        }
        .boxed()
    }

    fn get_push_remote(&self, branch: String) -> BoxFuture<'_, Result<Option<Remote>>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let output = git
                    .build_command(&["rev-parse", "--abbrev-ref"])
                    .arg(format!("{branch}@{{push}}"))
                    .output()
                    .await?;
                if !output.status.success() {
                    return Ok(None);
                }
                let remote_name = String::from_utf8_lossy(&output.stdout)
                    .split('/')
                    .next()
                    .map(|name| Remote {
                        name: name.trim().to_string().into(),
                    });

                Ok(remote_name)
            })
            .boxed()
    }

    fn push_settings(&self, branch: String, remote: String) -> BoxFuture<'_, Result<PushSettings>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let read = async |key: String| {
                    let output = git
                        .build_command(&["config", "--get", &key])
                        .output()
                        .await?;
                    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
                    anyhow::Ok(Some(value).filter(|value| !value.is_empty()))
                };
                let mut remote_setting = read(format!("branch.{branch}.pushRemote")).await?;
                if remote_setting.is_none() {
                    remote_setting = read("remote.pushDefault".to_string()).await?;
                }
                // With `pushInsteadOf` worked in, which the configuration has
                // elsewhere.
                let urls = git
                    .build_command(&["remote", "get-url", "--push", "--all", &remote])
                    .output()
                    .await?;
                // Empty when Git refuses to choose, as it does for a branch
                // that tracks one of another name.
                let push_ref = git
                    .run(&[
                        "for-each-ref",
                        "--format=%(push)",
                        &format!("refs/heads/{branch}"),
                    ])
                    .await?;
                let settings = PushSettings {
                    push_ref: push_ref
                        .lines()
                        .next()
                        .map(str::to_string)
                        .filter(|name| !name.is_empty()),
                    remote: remote_setting,
                    urls: String::from_utf8_lossy(&urls.stdout)
                        .lines()
                        .map(str::to_string)
                        .collect(),
                };
                Ok(settings)
            })
            .boxed()
    }

    fn get_branch_remote(&self, branch: String) -> BoxFuture<'_, Result<Option<Remote>>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let output = git
                    .build_command(&["config", "--get"])
                    .arg(format!("branch.{branch}.remote"))
                    .output()
                    .await?;
                if !output.status.success() {
                    return Ok(None);
                }

                let remote_name = String::from_utf8_lossy(&output.stdout);
                return Ok(Some(Remote {
                    name: remote_name.trim().to_string().into(),
                }));
            })
            .boxed()
    }

    fn get_all_remotes(&self) -> BoxFuture<'_, Result<Vec<Remote>>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let output = git.build_command(&["remote", "-v"]).output().await?;

                anyhow::ensure!(
                    output.status.success(),
                    tr_message!(
                        "Failed to get all remotes:\n{stderr}",
                        stderr = String::from_utf8_lossy(&output.stderr)
                    )
                );
                let remote_names: HashSet<Remote> = String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .filter(|line| !line.is_empty())
                    .filter_map(|line| {
                        let mut split_line = line.split_whitespace();
                        let remote_name = split_line.next()?;

                        Some(Remote {
                            name: remote_name.trim().to_string().into(),
                        })
                    })
                    .collect();

                Ok(remote_names.into_iter().collect())
            })
            .boxed()
    }

    fn remove_remote(&self, name: String) -> BoxFuture<'_, Result<()>> {
        let repo = self.repository.clone();
        self.executor
            .spawn(async move {
                let repo = repo.lock();
                repo.remote_delete(&name)?;

                Ok(())
            })
            .boxed()
    }

    fn create_remote(&self, name: String, url: String) -> BoxFuture<'_, Result<()>> {
        let repo = self.repository.clone();
        self.executor
            .spawn(async move {
                let repo = repo.lock();
                repo.remote(&name, url.as_ref())?;
                Ok(())
            })
            .boxed()
    }

    fn check_for_pushed_commit(&self) -> BoxFuture<'_, Result<Vec<SharedString>>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let git_cmd = async |args: &[&str]| -> Result<String> {
                    let output = git.build_command(args).output().await?;
                    anyhow::ensure!(
                        output.status.success(),
                        String::from_utf8_lossy(&output.stderr).to_string()
                    );
                    Ok(String::from_utf8(output.stdout)?)
                };

                let head = git_cmd(&["rev-parse", "HEAD"])
                    .await
                    .context(mark("Failed to get HEAD"))?
                    .trim()
                    .to_owned();

                let mut remote_branches = vec![];
                let mut add_if_matching = async |remote_head: &str| {
                    if let Ok(merge_base) = git_cmd(&["merge-base", &head, remote_head]).await
                        && merge_base.trim() == head
                        && let Some(s) = remote_head.strip_prefix("refs/remotes/")
                    {
                        remote_branches.push(s.to_owned().into());
                    }
                };

                // check the main branch of each remote
                let remotes = git_cmd(&["remote"])
                    .await
                    .context(mark("Failed to get remotes"))?;
                for remote in remotes.lines() {
                    if let Ok(remote_head) =
                        git_cmd(&["symbolic-ref", &format!("refs/remotes/{remote}/HEAD")]).await
                    {
                        add_if_matching(remote_head.trim()).await;
                    }
                }

                // ... and the remote branch that the checked-out one is tracking
                if let Ok(remote_head) =
                    git_cmd(&["rev-parse", "--symbolic-full-name", "@{u}"]).await
                {
                    add_if_matching(remote_head.trim()).await;
                }

                Ok(remote_branches)
            })
            .boxed()
    }

    fn checkpoint(&self) -> BoxFuture<'static, Result<GitRepositoryCheckpoint>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let mut git = git_binary?.envs(checkpoint_author_envs());
                git.with_temp_index(async |git| {
                    let head_sha = git.run(&["rev-parse", "HEAD"]).await.ok();
                    let mut excludes = exclude_files(git).await?;

                    git.run(&["add", "--all"]).await?;
                    let tree = git.run(&["write-tree"]).await?;
                    let checkpoint_sha = if let Some(head_sha) = head_sha.as_deref() {
                        git.run(&["commit-tree", &tree, "-p", head_sha, "-m", "Checkpoint"])
                            .await?
                    } else {
                        git.run(&["commit-tree", &tree, "-m", "Checkpoint"]).await?
                    };

                    excludes.restore_original().await?;

                    Ok(GitRepositoryCheckpoint {
                        commit_sha: checkpoint_sha.parse()?,
                    })
                })
                .await
            })
            .boxed()
    }

    fn restore_checkpoint(&self, checkpoint: GitRepositoryCheckpoint) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                git.run(&[
                    "restore",
                    "--source",
                    &checkpoint.commit_sha.to_string(),
                    "--worktree",
                    ".",
                ])
                .await?;

                // TODO: We don't track binary and large files anymore,
                //       so the following call would delete them.
                //       Implement an alternative way to track files added by agent.
                //
                // git.with_temp_index(async move |git| {
                //     git.run(&["read-tree", &checkpoint.commit_sha.to_string()])
                //         .await?;
                //     git.run(&["clean", "-d", "--force"]).await
                // })
                // .await?;

                Ok(())
            })
            .boxed()
    }

    fn create_archive_checkpoint(&self) -> BoxFuture<'_, Result<(String, String)>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let mut git = git_binary?.envs(checkpoint_author_envs());

                let head_sha = git
                    .run(&["rev-parse", "HEAD"])
                    .await
                    .context("failed to read HEAD")?;

                // Capture the staged state: write-tree reads the current index
                let staged_tree = git
                    .run(&["write-tree"])
                    .await
                    .context("failed to write staged tree")?;
                let staged_sha = git
                    .run(&[
                        "commit-tree",
                        &staged_tree,
                        "-p",
                        &head_sha,
                        "-m",
                        "WIP staged",
                    ])
                    .await
                    .context("failed to create staged commit")?;

                // Capture the full state (staged + unstaged + untracked) using
                // a temporary index so we don't disturb the real one.
                let unstaged_sha = git
                    .with_temp_index(async |git| {
                        git.run(&["add", "--all"]).await?;
                        let full_tree = git.run(&["write-tree"]).await?;
                        let sha = git
                            .run(&[
                                "commit-tree",
                                &full_tree,
                                "-p",
                                &staged_sha,
                                "-m",
                                "WIP unstaged",
                            ])
                            .await?;
                        Ok(sha)
                    })
                    .await
                    .context("failed to create unstaged commit")?;

                Ok((staged_sha, unstaged_sha))
            })
            .boxed()
    }

    fn restore_archive_checkpoint(
        &self,
        staged_sha: String,
        unstaged_sha: String,
    ) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;

                // First, set the index AND working tree to match the unstaged
                // tree. --reset -u computes a tree-level diff between the
                // current index and unstaged_sha's tree and applies additions,
                // modifications, and deletions to the working directory.
                git.run(&["read-tree", "--reset", "-u", &unstaged_sha])
                    .await
                    .context("failed to restore working directory from unstaged commit")?;

                // Then replace just the index with the staged tree. Without -u
                // this doesn't touch the working directory, so the result is:
                // working tree = unstaged state, index = staged state.
                git.run(&["read-tree", &staged_sha])
                    .await
                    .context("failed to restore index from staged commit")?;

                Ok(())
            })
            .boxed()
    }

    fn compare_checkpoints(
        &self,
        left: GitRepositoryCheckpoint,
        right: GitRepositoryCheckpoint,
    ) -> BoxFuture<'_, Result<bool>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                let result = git
                    .run(&[
                        "diff-tree",
                        "--quiet",
                        &left.commit_sha.to_string(),
                        &right.commit_sha.to_string(),
                    ])
                    .await;
                match result {
                    Ok(_) => Ok(true),
                    Err(error) => {
                        if let Some(GitBinaryCommandError { status, .. }) =
                            error.downcast_ref::<GitBinaryCommandError>()
                            && status.code() == Some(1)
                        {
                            return Ok(false);
                        }

                        Err(error)
                    }
                }
            })
            .boxed()
    }

    fn diff_checkpoints(
        &self,
        base_checkpoint: GitRepositoryCheckpoint,
        target_checkpoint: GitRepositoryCheckpoint,
    ) -> BoxFuture<'_, Result<String>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;
                git.run(&[
                    "diff",
                    "--find-renames",
                    "--patch",
                    &base_checkpoint.commit_sha.to_string(),
                    &target_checkpoint.commit_sha.to_string(),
                ])
                .await
            })
            .boxed()
    }

    fn default_branch(
        &self,
        include_remote_name: bool,
    ) -> BoxFuture<'_, Result<Option<SharedString>>> {
        let git_binary = self.git_binary();
        self.executor
            .spawn(async move {
                let git = git_binary?;

                let strip_prefix = if include_remote_name {
                    "refs/remotes/"
                } else {
                    "refs/remotes/upstream/"
                };

                if let Ok(output) = git
                    .run(&["symbolic-ref", "refs/remotes/upstream/HEAD"])
                    .await
                {
                    let output = output
                        .strip_prefix(strip_prefix)
                        .map(|s| SharedString::from(s.to_owned()));
                    return Ok(output);
                }

                let strip_prefix = if include_remote_name {
                    "refs/remotes/"
                } else {
                    "refs/remotes/origin/"
                };

                if let Ok(output) = git.run(&["symbolic-ref", "refs/remotes/origin/HEAD"]).await {
                    return Ok(output
                        .strip_prefix(strip_prefix)
                        .map(|s| SharedString::from(s.to_owned())));
                }

                if let Ok(default_branch) = git.run(&["config", "init.defaultBranch"]).await {
                    if git.run(&["rev-parse", &default_branch]).await.is_ok() {
                        return Ok(Some(default_branch.into()));
                    }
                }

                if git.run(&["rev-parse", "master"]).await.is_ok() {
                    return Ok(Some("master".into()));
                }

                Ok(None)
            })
            .boxed()
    }

    fn run_hook(
        &self,
        hook: RunHook,
        env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();
        let repository = self.repository.clone();
        let help_output = self.any_git_binary_help_output();

        // Note: Do not spawn these commands on the background thread, as this causes some git hooks to hang.
        async move {
            let git_binary = git_binary?;

            let working_directory = git_binary.working_directory.clone();
            if !help_output
                .await
                .lines()
                .any(|line| line.trim().starts_with("hook "))
            {
                let hook_abs_path = repository.lock().path().join("hooks").join(hook.as_str());
                if hook_abs_path.is_file() && git_binary.is_trusted {
                    #[allow(clippy::disallowed_methods)]
                    let output = new_command(&hook_abs_path)
                        .envs(env.iter())
                        .current_dir(&working_directory)
                        .output()
                        .await?;

                    if !output.status.success() {
                        return Err(GitBinaryCommandError {
                            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                            status: output.status,
                        }
                        .into());
                    }
                }

                return Ok(());
            }

            if git_binary.is_trusted {
                let git_binary = git_binary.envs(HashMap::clone(&env));
                git_binary
                    .run(&["hook", "run", "--ignore-missing", hook.as_str()])
                    .await?;
            }
            Ok(())
        }
        .boxed()
    }

    fn initial_graph_data(
        &self,
        log_source: LogSource,
        log_order: LogOrder,
        request_tx: Sender<Vec<Arc<InitialGraphCommitData>>>,
    ) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();

        async move {
            let git = git_binary?;

            let mut args = vec![
                "log".to_string(),
                GRAPH_COMMIT_FORMAT.to_string(),
                log_order.as_arg().to_string(),
            ];
            args.extend(log_source.revision_args()?);
            let mut command = git.build_command(&args);
            command.stdout(Stdio::piped());
            command.stderr(Stdio::piped());

            let mut child = command.spawn()?;
            let stdout = child.stdout.take().context("failed to get stdout")?;
            let stderr = child.stderr.take().context("failed to get stderr")?;
            let mut reader = BufReader::new(stdout);

            let mut line_buffer = String::new();
            let mut lines: Vec<String> = Vec::with_capacity(GRAPH_CHUNK_SIZE);

            loop {
                line_buffer.clear();
                let bytes_read = reader.read_line(&mut line_buffer).await?;

                if bytes_read == 0 {
                    if !lines.is_empty() {
                        let commits = parse_initial_graph_output(lines.iter().map(|s| s.as_str()));
                        if request_tx.send(commits).await.is_err() {
                            log::warn!(
                                "initial_graph_data: receiver dropped while sending commits"
                            );
                        }
                    }
                    break;
                }

                let line = line_buffer.trim_end_matches('\n').to_string();
                lines.push(line);

                if lines.len() >= GRAPH_CHUNK_SIZE {
                    let commits = parse_initial_graph_output(lines.iter().map(|s| s.as_str()));
                    if request_tx.send(commits).await.is_err() {
                        log::warn!("initial_graph_data: receiver dropped while streaming commits");
                        break;
                    }
                    lines.clear();
                }
            }

            let status = child.status().await?;
            if !status.success() {
                let mut stderr_output = String::new();
                BufReader::new(stderr)
                    .read_to_string(&mut stderr_output)
                    .await
                    .log_err();

                if stderr_output.is_empty() {
                    anyhow::bail!(tr_message!("git log command failed with {status}", status));
                } else {
                    anyhow::bail!(tr_message!(
                        "git log command failed with {status}: {stderr_output}",
                        status,
                        stderr_output
                    ));
                }
            }
            Ok(())
        }
        .boxed()
    }

    fn search_commits(
        &self,
        log_source: LogSource,
        search_args: SearchCommitArgs,
        request_tx: Sender<Oid>,
    ) -> BoxFuture<'_, Result<()>> {
        let git_binary = self.git_binary();

        async move {
            let git = git_binary?;

            let mut args = vec![
                "log".to_string(),
                SEARCH_COMMIT_FORMAT.to_string(),
                "--fixed-strings".to_string(),
            ];

            if !search_args.case_sensitive {
                args.push("--regexp-ignore-case".to_string());
            }

            args.push("--grep".to_string());
            args.push(search_args.query.to_string());
            args.extend(log_source.revision_args()?);

            let mut command = git.build_command(&args);
            command.stdout(Stdio::piped());
            command.stderr(Stdio::null());

            let mut child = command.spawn()?;
            let stdout = child.stdout.take().context("failed to get stdout")?;
            let mut reader = BufReader::new(stdout);

            let mut line_buffer = String::new();

            loop {
                line_buffer.clear();
                let bytes_read = reader.read_line(&mut line_buffer).await?;

                if bytes_read == 0 {
                    break;
                }

                let sha = line_buffer.trim_end_matches('\n');

                if let Ok(oid) = Oid::from_str(sha)
                    && request_tx.send(oid).await.is_err()
                {
                    break;
                }
            }

            child.status().await?;
            Ok(())
        }
        .boxed()
    }

    fn commit_data_reader(&self) -> Result<CommitDataReader> {
        let git_binary = self.git_binary()?;

        let (request_tx, request_rx) = smol::channel::bounded::<CommitDataRequest>(64);

        let task = self.executor.spawn(async move {
            if let Err(error) = run_commit_data_reader(git_binary, request_rx).await {
                log::error!("commit data reader failed: {error:?}");
            }
        });

        Ok(CommitDataReader {
            request_tx,
            _task: task,
        })
    }

    fn set_trusted(&self, trusted: bool) {
        self.is_trusted
            .store(trusted, std::sync::atomic::Ordering::Release);
    }

    fn is_trusted(&self) -> bool {
        self.is_trusted.load(std::sync::atomic::Ordering::Acquire)
    }
}

async fn run_commit_data_reader(
    git: GitBinary,
    request_rx: smol::channel::Receiver<CommitDataRequest>,
) -> Result<()> {
    let mut process = git
        .build_command(&["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting git cat-file --batch process")?;

    let mut stdin = BufWriter::new(process.stdin.take().context("no stdin")?);
    let mut stdout = BufReader::new(process.stdout.take().context("no stdout")?);

    const MAX_BATCH_SIZE: usize = 64;

    while let Ok(first_request) = request_rx.recv().await {
        let mut pending_requests = vec![first_request];

        while pending_requests.len() < MAX_BATCH_SIZE {
            match request_rx.try_recv() {
                Ok(request) => pending_requests.push(request),
                Err(_) => break,
            }
        }

        for request in &pending_requests {
            stdin.write_all(request.sha.to_string().as_bytes()).await?;
            stdin.write_all(b"\n").await?;
        }
        stdin.flush().await?;

        for request in pending_requests {
            let result = read_single_commit_response(&mut stdout, &request.sha).await;
            request.response_tx.send(result).ok();
        }
    }

    drop(stdin);
    process.kill().ok();

    Ok(())
}

async fn read_single_commit_response<R: smol::io::AsyncBufRead + Unpin>(
    stdout: &mut R,
    sha: &Oid,
) -> Result<GraphCommitData> {
    let mut header_bytes = Vec::new();
    stdout.read_until(b'\n', &mut header_bytes).await?;
    let header_line = String::from_utf8_lossy(&header_bytes);

    let parts: Vec<&str> = header_line.trim().split(' ').collect();
    // `<sha> missing` is two words with no body after it, so it has to be
    // recognized before the length check that a full header must pass.
    if parts.get(1) == Some(&"missing") {
        return Err(MissingObject { sha: *sha }.into());
    }
    if parts.len() < 3 {
        bail!("invalid cat-file header: {header_line}");
    }

    let object_type = parts[1];
    let size: usize = parts[2]
        .parse()
        .with_context(|| format!("invalid object size: {}", parts[2]))?;

    // The body still has to be consumed: bailing before it leaves it in the
    // pipe and every later reply in the batch is misread. A blob can be large,
    // so it is drained rather than buffered.
    if object_type != "commit" {
        let body_and_newline = size as u64 + 1;
        let drained =
            smol::io::copy((&mut *stdout).take(body_and_newline), smol::io::sink()).await?;
        if drained != body_and_newline {
            bail!("cat-file reply for {sha} ended inside its {object_type} body");
        }
        bail!("expected commit object, got {object_type}");
    }

    let mut content = vec![0u8; size];
    stdout.read_exact(&mut content).await?;

    let mut newline = [0u8; 1];
    stdout.read_exact(&mut newline).await?;

    let content_str = String::from_utf8_lossy(&content);
    parse_cat_file_commit(*sha, &content_str)
        .ok_or_else(|| anyhow!("failed to parse commit {}", sha))
}

fn parse_initial_graph_output<'a>(
    lines: impl Iterator<Item = &'a str>,
) -> Vec<Arc<InitialGraphCommitData>> {
    lines
        .filter(|line| !line.is_empty())
        .filter_map(|line| {
            // Format: "SHA\x00PARENT1 PARENT2...\x00REF1, REF2, ..."
            let mut parts = line.split('\x00');

            let sha = Oid::from_str(parts.next()?).ok()?;
            let parents_str = parts.next()?;
            let parents = parents_str
                .split_whitespace()
                .filter_map(|p| Oid::from_str(p).ok())
                .collect();

            let ref_names_str = parts.next().unwrap_or("");
            let ref_names = if ref_names_str.is_empty() {
                Vec::new()
            } else {
                ref_names_str
                    .split(", ")
                    .map(|s| SharedString::from(s.to_string()))
                    .collect()
            };

            Some(Arc::new(InitialGraphCommitData {
                sha,
                parents,
                ref_names,
            }))
        })
        .collect()
}

/// The remote branch that `branch` is a checkout of, if it has the name that
/// checking out a pull request gives it, `pr-<number>-<remote branch>`.
pub fn pull_request_branch(branch: &str) -> Option<&str> {
    let (number, remote_branch) = branch.strip_prefix("pr-")?.split_once('-')?;
    let is_number = !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit());
    (is_number && !remote_branch.is_empty()).then_some(remote_branch)
}

fn git_status_args(path_prefixes: &[RepoPath]) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--literal-pathspecs"),
        OsString::from("status"),
        OsString::from("--porcelain=v1"),
        OsString::from("--untracked-files=all"),
        OsString::from("--no-renames"),
        OsString::from("-z"),
        OsString::from("--"),
    ];
    args.extend(path_prefixes.iter().map(|path_prefix| {
        if path_prefix.is_empty() {
            Path::new(".").into()
        } else {
            path_prefix.as_std_path().into()
        }
    }));
    args
}

/// Temporarily git-ignore commonly ignored files and files over 2MB
async fn exclude_files(git: &GitBinary) -> Result<GitExcludeOverride> {
    const MAX_SIZE: u64 = 2 * 1024 * 1024; // 2 MB
    let mut excludes = git.with_exclude_overrides().await?;
    excludes
        .add_excludes(include_str!("./checkpoint.gitignore"))
        .await?;

    let working_directory = git.working_directory.clone();
    let untracked_files = git.list_untracked_files().await?;
    let excluded_paths = untracked_files.into_iter().map(|path| {
        let working_directory = working_directory.clone();
        smol::spawn(async move {
            let full_path = working_directory.join(path.clone());
            match smol::fs::metadata(&full_path).await {
                Ok(metadata) if metadata.is_file() && metadata.len() >= MAX_SIZE => {
                    Some(PathBuf::from("/").join(path.clone()))
                }
                _ => None,
            }
        })
    });

    let excluded_paths = futures::future::join_all(excluded_paths).await;
    let excluded_paths = excluded_paths.into_iter().flatten().collect::<Vec<_>>();

    if !excluded_paths.is_empty() {
        let exclude_patterns = excluded_paths
            .into_iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        excludes.add_excludes(&exclude_patterns).await?;
    }

    Ok(excludes)
}

/// Whether a branch called `name` made from `base` is that remote branch, taken
/// up here. Git has a new branch track any remote branch it starts from, and a
/// push of one that tracks its base puts the commits on the base.
fn takes_name_of_base(name: &str, base: Option<&str>) -> bool {
    base.map(|base| base.strip_prefix("refs/remotes/").unwrap_or(base))
        .and_then(|base| base.split_once('/'))
        .is_some_and(|(_remote, branch)| branch == name)
}

fn worktree_add_args(target: &CreateWorktreeTarget, path: &Path) -> Vec<OsString> {
    let mut args = vec![OsString::from("worktree"), OsString::from("add")];

    match target {
        CreateWorktreeTarget::ExistingBranch { branch_name } => {
            args.push(OsString::from("--"));
            args.push(OsString::from(path.as_os_str()));
            args.push(OsString::from(branch_name));
        }
        CreateWorktreeTarget::NewBranch {
            branch_name,
            base_sha: start_point,
        } => {
            if !takes_name_of_base(branch_name, start_point.as_deref()) {
                args.push(OsString::from("--no-track"));
            }
            args.push(OsString::from("-b"));
            args.push(OsString::from(branch_name));
            args.push(OsString::from("--"));
            args.push(OsString::from(path.as_os_str()));
            args.push(OsString::from(start_point.as_deref().unwrap_or("HEAD")));
        }
        CreateWorktreeTarget::Detached {
            base_sha: start_point,
        } => {
            args.push(OsString::from("--detach"));
            args.push(OsString::from("--"));
            args.push(OsString::from(path.as_os_str()));
            args.push(OsString::from(start_point.as_deref().unwrap_or("HEAD")));
        }
    }
    args
}

async fn run_worktree_add(git: &GitBinary, args: &[OsString]) -> Result<()> {
    let output = git.build_command(args).output().await?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!(tr_message!("git worktree add failed: {stderr}", stderr));
    }
}

/// The folders as cone-mode `git sparse-checkout` takes them, one a line.
fn sparse_directories(directories: Vec<String>) -> Result<Vec<String>> {
    anyhow::ensure!(
        !directories.is_empty(),
        mark("No folders were chosen to check out")
    );
    directories
        .into_iter()
        .map(|directory| {
            let trimmed = directory.trim_end_matches('/');
            // A leading quote would have Git read the line as a quoted string.
            let is_folder = !trimmed.starts_with('"')
                && !trimmed.chars().any(char::is_control)
                && trimmed
                    .split('/')
                    .all(|part| !matches!(part, "" | "." | ".."));
            anyhow::ensure!(
                is_folder,
                tr_message!(
                    "{directory} is not a folder of the repository",
                    directory = format_args!("{:?}", directory)
                )
            );
            Ok(trimmed.to_string())
        })
        .collect()
}

/// Fills a worktree made with `--no-checkout`, with `directories` alone.
async fn check_out_directories(
    git: &GitBinary,
    worktree: &Path,
    directories: &[String],
) -> Result<()> {
    let git = GitBinary::new(
        git.git_binary_path.clone(),
        worktree.to_path_buf(),
        git.git_directory.clone(),
        git.executor.clone(),
        git.is_trusted,
    );
    let mut process = git
        .build_command(&["sparse-checkout", "set", "--cone", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting git sparse-checkout")?;
    let mut stdin = process
        .stdin
        .take()
        .context("no stdin for git sparse-checkout")?;
    let mut lines = directories.join("\n");
    lines.push('\n');
    stdin.write_all(lines.as_bytes()).await?;
    stdin.flush().await?;
    drop(stdin);
    let output = process.output().await?;
    anyhow::ensure!(
        output.status.success(),
        tr_message!(
            "git sparse-checkout failed: {output}",
            output = command_output(&output)
        )
    );
    let output = git.build_command(&["checkout"]).output().await?;
    anyhow::ensure!(
        output.status.success(),
        tr_message!(
            "git checkout failed: {output}",
            output = command_output(&output)
        )
    );
    Ok(())
}

/// Removes a worktree this process has just made, and the branch made for it.
async fn take_back_worktree(git: &GitBinary, path: &Path, branch: Option<&str>) -> Result<()> {
    let remove: [&OsStr; 5] = [
        "worktree".as_ref(),
        "remove".as_ref(),
        "--force".as_ref(),
        "--".as_ref(),
        path.as_os_str(),
    ];
    git.run(&remove).await?;
    if let Some(branch) = branch {
        git.run(&["branch", "-D", "--", branch]).await?;
    }
    Ok(())
}

async fn blob_bytes(git: &GitBinary, spec: &str, limit: u64) -> Result<Option<FileBytes>> {
    anyhow::ensure!(
        !spec.contains(['\n', '\r', '\0']),
        mark("a file name with a line break cannot be read")
    );
    let mut process = git
        .build_command(&[
            "cat-file",
            "--batch-check=%(objecttype) %(objectsize) %(objectname)",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting git cat-file")?;
    let mut stdin = process.stdin.take().context("no stdin for git cat-file")?;
    stdin.write_all(format!("{spec}\n").as_bytes()).await?;
    stdin.flush().await?;
    drop(stdin);
    let output = process.output().await?;
    anyhow::ensure!(
        output.status.success(),
        "git cat-file failed: {}",
        command_output(&output)
    );
    let answer = String::from_utf8_lossy(&output.stdout);
    // "<spec> missing" when there is no such object.
    let mut fields = answer.trim_end().split(' ');
    let (Some("blob"), Some(size), Some(object)) = (fields.next(), fields.next(), fields.next())
    else {
        return Ok(None);
    };
    let size: u64 = size.parse().context("the size of a git object")?;
    if size > limit {
        return Ok(Some(FileBytes {
            size,
            content: None,
        }));
    }
    let output = git
        .build_command(&["cat-file", "blob", object])
        .output()
        .await?;
    anyhow::ensure!(
        output.status.success(),
        "git cat-file failed: {}",
        command_output(&output)
    );
    Ok(Some(FileBytes {
        size,
        content: Some(output.stdout),
    }))
}

/// A file of the working directory. Never through a symbolic link, which may
/// lead out of the repository.
fn working_file_bytes(
    work_directory: &Path,
    relative: &Path,
    limit: u64,
) -> Result<Option<FileBytes>> {
    let file = work_directory.join(relative);
    let metadata = match std::fs::symlink_metadata(&file) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("reading {}", file.display())),
    };
    if !metadata.is_file() {
        return Ok(None);
    }
    let parent = file.parent().unwrap_or(work_directory);
    if !parent
        .canonicalize()?
        .starts_with(work_directory.canonicalize()?)
    {
        return Ok(None);
    }
    let size = metadata.len();
    if size > limit {
        return Ok(Some(FileBytes {
            size,
            content: None,
        }));
    }
    let mut content = Vec::new();
    // One more than the limit, so that a file still growing is noticed.
    std::io::Read::read_to_end(
        &mut std::io::Read::take(std::fs::File::open(&file)?, limit.saturating_add(1)),
        &mut content,
    )?;
    let size = content.len() as u64;
    Ok(Some(FileBytes {
        size,
        content: (size <= limit).then_some(content),
    }))
}

/// What `git worktree remove` checks before it touches the worktree at `path`,
/// in its order and with its words: it has no dry run. `git` runs in there.
async fn removal_refusal(git: &GitBinary, path: &Path) -> Result<Option<String>> {
    // Run in what is left there, Git would find a repository around it.
    let dot_git = path.join(".git");
    if !dot_git.exists() {
        return Ok(Some(format!(
            "validation failed, cannot remove working tree: '{}' does not exist",
            dot_git.display()
        )));
    }
    let git_directory = git.run(&["rev-parse", "--absolute-git-dir"]).await?;
    let git_directory = PathBuf::from(git_directory);
    if let Some(reason) = read_if_present(&git_directory.join("locked"))? {
        let reason = match reason.trim() {
            "" => ";".to_string(),
            reason => format!(", lock reason: {reason}"),
        };
        return Ok(Some(format!("cannot remove a locked working tree{reason}")));
    }
    let has_submodule = git_directory.join("modules").is_dir()
        || git
            .run_raw(&["ls-files", "--stage", "-z"])
            .await?
            .split('\0')
            .filter(|entry| entry.starts_with("160000 "))
            .filter_map(|entry| entry.split_once('\t'))
            .any(|(_, name)| path.join(name).join(".git").exists());
    if has_submodule {
        return Ok(Some(
            "working trees containing submodules cannot be moved or removed".to_string(),
        ));
    }
    let changes = git
        .run_raw(&["status", "--porcelain", "--ignore-submodules=none"])
        .await?;
    Ok((!changes.is_empty()).then(|| {
        format!(
            "'{}' contains modified or untracked files, use --force to delete it",
            path.display()
        )
    }))
}

/// Removes the worktree at `path` with the junctions that lead out of it taken
/// off: a Git that takes one for a directory would delete what is in there.
#[cfg(windows)]
async fn remove_without_junctions(
    git: &GitBinary,
    remove: &[OsString],
    path: &Path,
    force: bool,
) -> Result<()> {
    let mut status: Vec<OsString> = vec!["-C".into(), path.as_os_str().into()];
    status.extend(["status", "--porcelain", "--ignore-submodules=none"].map(OsString::from));
    // Git refuses one with changes, and what runs in there would be without its
    // directories meanwhile.
    let refuses = !force
        && git
            .run(&status)
            .await
            .is_ok_and(|status| !status.is_empty());
    if refuses {
        // Git is not run to say so: a tree committed or cleaned since would be
        // removed with the junctions still on it.
        anyhow::bail!(
            "'{}' contains modified or untracked files, use --force to delete it",
            path.display()
        );
    }
    if !path.is_dir() {
        return git.run(remove).await.map(drop);
    }
    let had_checkout = path.join(".git").exists();
    let detached = smol::unblock({
        let path = path.to_path_buf();
        move || worktree_files::detach_junctions(&path)
    })
    .await
    .context("taking the worktree's shared directories off it")?;
    let Err(error) = git.run(remove).await else {
        return Ok(());
    };
    // Git has dropped its record by then, and stopped at what a program still
    // has open: often the `git status` that these very changes had run.
    if !path.join(".git").exists() {
        let path = path.to_path_buf();
        let is_emptied =
            had_checkout && smol::unblock(move || worktree_files::clear_emptied(&path)).await;
        return if is_emptied { Ok(()) } else { Err(error) };
    }
    let lost = smol::unblock(move || worktree_files::attach_junctions(&detached)).await;
    if lost.is_empty() {
        return Err(error);
    }
    let folders = lost
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Err(error.context(tr_message!("The worktree was not removed, and these shared directories could not be linked again: {folders}", folders)))
}

/// Read from the files Git keeps between steps: `REBASE_HEAD` and the like are
/// absent at some stops of a sequence. Each worktree has its own git directory.
fn operation_in_directory(git_directory: &Path) -> Result<Option<GitOperation>> {
    let exists = |name: &str| {
        git_directory
            .join(name)
            .try_exists()
            .with_context(|| format!("looking for {name} in the git directory"))
    };
    // A rebase first: it stops with a merge or a picked commit of its own.
    // `git am` uses `rebase-apply` too and marks it with `applying`.
    let operation = if exists("rebase-merge")?
        || (exists("rebase-apply")? && !exists("rebase-apply/applying")?)
    {
        Some(GitOperation::Rebase)
    } else if exists("MERGE_HEAD")? {
        Some(GitOperation::Merge)
    } else if exists("CHERRY_PICK_HEAD")? {
        Some(GitOperation::CherryPick)
    } else if exists("REVERT_HEAD")? {
        Some(GitOperation::Revert)
    } else {
        // A sequence whose stopped commit was made by hand has only this left.
        let todo = read_if_present(&git_directory.join("sequencer/todo"))?;
        match todo
            .as_deref()
            .and_then(|todo| todo.split_whitespace().next())
        {
            Some("pick" | "p") => Some(GitOperation::CherryPick),
            Some("revert") => Some(GitOperation::Revert),
            _ => None,
        }
    };
    Ok(operation)
}

fn read_if_present(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(content) => Ok(Some(content)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

/// Which commit a paused operation is waiting on, to tell a new stop from a
/// command that failed where it already was.
fn stop_point(git_directory: &Path) -> Result<[Option<String>; 4]> {
    let read = |name: &str| read_if_present(&git_directory.join(name));
    Ok([
        read("CHERRY_PICK_HEAD")?,
        read("REVERT_HEAD")?,
        read("rebase-merge/msgnum")?,
        read("rebase-apply/next")?,
    ])
}

fn ensure_nothing_paused(git_directory: &Path) -> Result<()> {
    if let Some(operation) = operation_in_directory(git_directory)? {
        bail!(tr_message!(
            "A {command} is already in progress. Continue or abort it first.",
            command = operation.command()
        ));
    }
    Ok(())
}

fn command_output(output: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    format!("{}\n{}", stderr.trim(), stdout.trim())
        .trim()
        .to_string()
}

/// Runs a command that may stop part way. It is never given an editor: the
/// message Git has prepared is kept.
async fn run_operation(
    git: &GitBinary,
    git_directory: &Path,
    args: &[&str],
    env: &HashMap<String, String>,
) -> Result<OperationOutcome> {
    let stopped_before = stop_point(git_directory)?;
    let output = git
        .build_command(args)
        .envs(env.iter())
        .env("GIT_EDITOR", "true")
        .output()
        .await?;
    if output.status.success() {
        return Ok(OperationOutcome::Finished);
    }
    if stop_point(git_directory)? != stopped_before
        && !git.run_raw(&["ls-files", "--unmerged"]).await?.is_empty()
    {
        return Ok(OperationOutcome::StoppedOnConflicts);
    }
    bail!("{}", command_output(&output));
}

pub(crate) struct GitBinary {
    git_binary_path: PathBuf,
    working_directory: PathBuf,
    git_directory: PathBuf,
    executor: BackgroundExecutor,
    index_file_path: Option<PathBuf>,
    envs: HashMap<String, String>,
    is_trusted: bool,
}

impl GitBinary {
    pub(crate) fn new(
        git_binary_path: PathBuf,
        working_directory: PathBuf,
        git_directory: PathBuf,
        executor: BackgroundExecutor,
        is_trusted: bool,
    ) -> Self {
        Self {
            git_binary_path,
            working_directory,
            git_directory,
            executor,
            index_file_path: None,
            envs: HashMap::default(),
            is_trusted,
        }
    }

    pub(crate) fn working_directory(&self) -> &Path {
        &self.working_directory
    }

    pub(crate) fn executor(&self) -> &BackgroundExecutor {
        &self.executor
    }

    async fn list_untracked_files(&self) -> Result<Vec<PathBuf>> {
        let status_output = self
            .run(&["status", "--porcelain=v1", "--untracked-files=all", "-z"])
            .await?;

        let paths = status_output
            .split('\0')
            .filter(|entry| entry.len() >= 3 && entry.starts_with("?? "))
            .map(|entry| PathBuf::from(&entry[3..]))
            .collect::<Vec<_>>();
        Ok(paths)
    }

    fn envs(mut self, envs: HashMap<String, String>) -> Self {
        self.envs = envs;
        self
    }

    pub async fn with_temp_index<R>(
        &mut self,
        f: impl AsyncFnOnce(&Self) -> Result<R>,
    ) -> Result<R> {
        let index_file_path = self.path_for_index_id(Uuid::new_v4());

        let delete_temp_index = util::defer({
            let index_file_path = index_file_path.clone();
            let executor = self.executor.clone();
            move || {
                executor
                    .spawn(async move {
                        smol::fs::remove_file(index_file_path).await.log_err();
                    })
                    .detach();
            }
        });

        // Copy the default index file so that Git doesn't have to rebuild the
        // whole index from scratch. This might fail if this is an empty repository.
        smol::fs::copy(self.git_directory.join("index"), &index_file_path)
            .await
            .ok();

        self.index_file_path = Some(index_file_path.clone());
        let result = f(self).await;
        self.index_file_path = None;
        let result = result?;

        smol::fs::remove_file(index_file_path).await.ok();
        delete_temp_index.abort();

        Ok(result)
    }

    pub async fn with_exclude_overrides(&self) -> Result<GitExcludeOverride> {
        let path = self.git_directory.join("info").join("exclude");

        GitExcludeOverride::new(path).await
    }

    fn path_for_index_id(&self, id: Uuid) -> PathBuf {
        self.git_directory.join(format!("index-{}.tmp", id))
    }

    pub async fn run<S>(&self, args: &[S]) -> Result<String>
    where
        S: AsRef<OsStr>,
    {
        let mut stdout = self.run_raw(args).await?;
        if stdout.chars().last() == Some('\n') {
            stdout.pop();
        }
        Ok(stdout)
    }

    /// Returns the result of the command without trimming the trailing newline.
    pub async fn run_raw<S>(&self, args: &[S]) -> Result<String>
    where
        S: AsRef<OsStr>,
    {
        let mut command = self.build_command(args);
        let output = command.output().await?;
        anyhow::ensure!(
            output.status.success(),
            GitBinaryCommandError {
                stdout: String::from_utf8_lossy(&output.stdout).to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).to_string(),
                status: output.status,
            }
        );
        Ok(String::from_utf8(output.stdout)?)
    }

    #[allow(clippy::disallowed_methods)]
    pub(crate) fn build_command<S>(&self, args: &[S]) -> util::command::Command
    where
        S: AsRef<OsStr>,
    {
        let mut command = new_command(&self.git_binary_path);
        command.current_dir(&self.working_directory);
        command.args(["-c", "core.fsmonitor=false"]);
        command.arg("--no-optional-locks");
        command.arg("--no-pager");

        if !self.is_trusted {
            command.args(["-c", "core.hooksPath=/dev/null"]);
            command.args(["-c", "core.sshCommand=ssh"]);
            command.args(["-c", "credential.helper="]);
            command.args(["-c", "protocol.ext.allow=never"]);
            command.args(["-c", "diff.external="]);
        }
        command.args(args);

        // If the `diff` command is being used, we'll want to add the
        // `--no-ext-diff` flag when working on an untrusted repository,
        // preventing any external diff programs from being invoked.
        if !self.is_trusted && args.iter().any(|arg| arg.as_ref() == "diff") {
            command.arg("--no-ext-diff");
        }

        if let Some(index_file_path) = self.index_file_path.as_ref() {
            command.env("GIT_INDEX_FILE", index_file_path);
        }
        command.envs(&self.envs);
        command
    }
}

/// `git cat-file --batch` has no object by this name: a shallow or partial
/// clone, or a commit that was garbage-collected. Expected, not a failure of
/// the reader.
#[derive(Error, Debug, Clone, Copy, PartialEq, Eq)]
#[error("object {sha} is missing from the repository")]
pub struct MissingObject {
    pub sha: Oid,
}

#[derive(Error, Debug)]
#[error("Git command failed:\n{stdout}{stderr}\n")]
struct GitBinaryCommandError {
    stdout: String,
    stderr: String,
    status: ExitStatus,
}

async fn run_git_command(
    env: Arc<HashMap<String, String>>,
    ask_pass: AskPassDelegate,
    mut command: util::command::Command,
    executor: BackgroundExecutor,
) -> Result<RemoteCommandOutput> {
    let started = Instant::now();
    if env.contains_key("GIT_ASKPASS") {
        let git_process = command.spawn()?;
        let output = git_process.output().await?;
        anyhow::ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(RemoteCommandOutput {
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            exit_status: output.status.code(),
            duration: Some(started.elapsed()),
        })
    } else {
        let ask_pass = AskPassSession::new(executor, ask_pass).await?;
        command
            .env("GIT_ASKPASS", ask_pass.script_path())
            .env("SSH_ASKPASS", ask_pass.script_path())
            .env("SSH_ASKPASS_REQUIRE", "force");
        let git_process = command.spawn()?;

        run_askpass_command(ask_pass, git_process, started).await
    }
}

async fn run_askpass_command(
    mut ask_pass: AskPassSession,
    git_process: util::command::Child,
    started: Instant,
) -> anyhow::Result<RemoteCommandOutput> {
    select_biased! {
        result = ask_pass.run().fuse() => {
            match result {
                AskPassResult::CancelledByUser => {
                    Err(anyhow!(REMOTE_CANCELLED_BY_USER))?
                }
                AskPassResult::Timedout => {
                    Err(anyhow!(mark("Connecting to host timed out")))?
                }
            }
        }
        output = git_process.output().fuse() => {
            let output = output?;
            anyhow::ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            Ok(RemoteCommandOutput {
                stdout: String::from_utf8_lossy(&output.stdout).to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).to_string(),
                exit_status: output.status.code(),
                duration: Some(started.elapsed()),
            })
        }
    }
}

#[derive(Clone, Ord, Hash, PartialOrd, Eq, PartialEq)]
pub struct RepoPath(Arc<RelPath>);

impl std::fmt::Debug for RepoPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl RepoPath {
    pub fn new<S: AsRef<str> + ?Sized>(s: &S) -> Result<Self> {
        let rel_path = RelPath::unix(s.as_ref())?;
        Ok(Self::from_rel_path(rel_path))
    }

    pub fn from_std_path(path: &Path, path_style: PathStyle) -> Result<Self> {
        let rel_path = RelPath::new(path, path_style)?;
        Ok(Self::from_rel_path(&rel_path))
    }

    pub fn from_proto(proto: &str) -> Result<Self> {
        let rel_path = RelPath::from_proto(proto)?;
        Ok(Self(rel_path))
    }

    pub fn from_rel_path(path: &RelPath) -> RepoPath {
        Self(Arc::from(path))
    }

    pub fn as_std_path(&self) -> &Path {
        // git2 does not like empty paths and our RelPath infra turns `.` into ``
        // so undo that here
        if self.is_empty() {
            Path::new(".")
        } else {
            self.0.as_std_path()
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn repo_path<S: AsRef<str> + ?Sized>(s: &S) -> RepoPath {
    RepoPath(RelPath::unix(s.as_ref()).unwrap().into())
}

impl AsRef<Arc<RelPath>> for RepoPath {
    fn as_ref(&self) -> &Arc<RelPath> {
        &self.0
    }
}

impl std::ops::Deref for RepoPath {
    type Target = RelPath;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[derive(Debug)]
pub struct RepoPathDescendants<'a>(pub &'a RepoPath);

impl MapSeekTarget<RepoPath> for RepoPathDescendants<'_> {
    fn cmp_cursor(&self, key: &RepoPath) -> Ordering {
        if key.starts_with(self.0) {
            Ordering::Greater
        } else {
            self.0.cmp(key)
        }
    }
}

/// Parses the `for-each-ref` output produced by [`GitRepository::tags`].
///
/// Sorting happens here rather than via `--sort` so the ordering is testable
/// without a git binary, and so a tag with no creator date still lands
/// somewhere sensible instead of being dropped by git's own sort.
fn parse_tag_input(input: &str) -> Vec<Tag> {
    let mut tags: Vec<(i64, Tag)> = input
        .split('\n')
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| {
            let mut fields = line.split('\0');
            let name = fields.next()?.trim();
            if name.is_empty() {
                return None;
            }
            let sha = fields.next().unwrap_or_default().trim();
            let object_type = fields.next().unwrap_or_default().trim();
            let subject = fields.next().unwrap_or_default().trim();
            let timestamp = fields
                .next()
                .and_then(|field| field.trim().parse::<i64>().ok())
                .unwrap_or(0);

            let is_annotated = object_type == "tag";
            Some((
                timestamp,
                Tag {
                    name: name.to_string().into(),
                    sha: sha.to_string().into(),
                    is_annotated,
                    message: (is_annotated && !subject.is_empty())
                        .then(|| subject.to_string().into()),
                },
            ))
        })
        .collect();

    // Newest first: a release tag list is read from the top.
    tags.sort_by(|(a, _), (b, _)| b.cmp(a));
    tags.into_iter().map(|(_, tag)| tag).collect()
}

fn parse_branch_input(input: &str) -> Result<Vec<Branch>> {
    let mut branches = Vec::new();
    for line in input.split('\n') {
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split('\x00');
        let Some(head) = fields.next() else {
            continue;
        };
        let Some(head_sha) = fields.next().map(|f| f.to_string().into()) else {
            continue;
        };
        let Some(parent_sha) = fields.next().map(|f| f.to_string()) else {
            continue;
        };
        let Some(ref_name) = fields.next().map(|f| f.to_string().into()) else {
            continue;
        };
        let Some(upstream_name) = fields.next().map(|f| f.to_string()) else {
            continue;
        };
        let Some(upstream_tracking) = fields.next().and_then(|f| parse_upstream_track(f).ok())
        else {
            continue;
        };
        let Some(commiterdate) = fields.next().and_then(|f| f.parse::<i64>().ok()) else {
            continue;
        };
        let Some(author_name) = fields.next().map(|f| f.to_string().into()) else {
            continue;
        };
        let Some(subject) = fields.next().map(|f| f.to_string().into()) else {
            continue;
        };

        branches.push(Branch {
            is_head: head == "*",
            ref_name,
            most_recent_commit: Some(CommitSummary {
                sha: head_sha,
                subject,
                commit_timestamp: commiterdate,
                author_name: author_name,
                has_parent: !parent_sha.is_empty(),
            }),
            upstream: if upstream_name.is_empty() {
                None
            } else {
                Some(Upstream {
                    ref_name: upstream_name.into(),
                    tracking: upstream_tracking,
                })
            },
        })
    }

    Ok(branches)
}

fn parse_upstream_track(upstream_track: &str) -> Result<UpstreamTracking> {
    if upstream_track.is_empty() {
        return Ok(UpstreamTracking::Tracked(UpstreamTrackingStatus {
            ahead: 0,
            behind: 0,
        }));
    }

    let upstream_track = upstream_track.strip_prefix("[").context("missing [")?;
    let upstream_track = upstream_track.strip_suffix("]").context("missing [")?;
    let mut ahead: u32 = 0;
    let mut behind: u32 = 0;
    for component in upstream_track.split(", ") {
        if component == "gone" {
            return Ok(UpstreamTracking::Gone);
        }
        if let Some(ahead_num) = component.strip_prefix("ahead ") {
            ahead = ahead_num.parse::<u32>()?;
        }
        if let Some(behind_num) = component.strip_prefix("behind ") {
            behind = behind_num.parse::<u32>()?;
        }
    }
    Ok(UpstreamTracking::Tracked(UpstreamTrackingStatus {
        ahead,
        behind,
    }))
}

/// Who a checkpoint commit is attributed to.
///
/// The address is deliberately unroutable rather than upstream's: a checkpoint
/// this fork writes is not Zed's work, and stamping someone else's contact
/// address onto a user's git history is worse than having none.
fn checkpoint_author_envs() -> HashMap<String, String> {
    HashMap::from_iter([
        ("GIT_AUTHOR_NAME".to_string(), "Zode".to_string()),
        ("GIT_AUTHOR_EMAIL".to_string(), "zode@localhost".to_string()),
        ("GIT_COMMITTER_NAME".to_string(), "Zode".to_string()),
        (
            "GIT_COMMITTER_EMAIL".to_string(),
            "zode@localhost".to_string(),
        ),
    ])
}

/// The directories `create_dir_all(path)` would have to make, deepest first.
fn missing_ancestors(path: &Path) -> Vec<PathBuf> {
    path.ancestors()
        .take_while(|ancestor| !ancestor.as_os_str().is_empty() && !ancestor.exists())
        .map(Path::to_path_buf)
        .collect()
}

/// Takes back the directories a failed worktree creation made for itself.
///
/// `remove_dir` rather than a recursive delete, deepest first: a directory
/// that is not empty is one something else has put a file in since, and that
/// is never this code's to remove -- the first refusal stops the walk.
fn remove_empty_directories(made: &[PathBuf]) {
    for directory in made {
        if let Err(error) = std::fs::remove_dir(directory) {
            // Already gone says nothing about its parent, which may still be
            // ours and empty.
            if error.kind() == std::io::ErrorKind::NotFound {
                continue;
            }
            log::debug!(
                "kept {} after a failed worktree creation: {error}",
                directory.display()
            );
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use gpui::TestAppContext;

    /// `git cat-file --batch` answers an absent object with the two-word line
    /// `<sha> missing` and nothing after it, so the reader has to report that
    /// object as missing and go straight on to the next header.
    #[test]
    fn a_missing_object_is_reported_as_missing_and_the_stream_stays_aligned() {
        let missing = Oid::from_bytes(&[1; 20]).expect("20 bytes");
        let present = Oid::from_bytes(&[2; 20]).expect("20 bytes");
        let content = "tree 0000000000000000000000000000000000000000\n\
                       author Dev <dev@example.com> 1700000000 +0000\n\
                       \n\
                       The subject\n";
        let stream = format!(
            "{missing} missing\n{present} commit {}\n{content}\n",
            content.len()
        );
        let mut stdout = smol::io::BufReader::new(stream.as_bytes());

        smol::block_on(async {
            let error = read_single_commit_response(&mut stdout, &missing)
                .await
                .expect_err("a missing object has no commit data");
            assert_eq!(
                error.downcast_ref::<MissingObject>(),
                Some(&MissingObject { sha: missing }),
                "got {error:?}"
            );

            let commit = read_single_commit_response(&mut stdout, &present)
                .await
                .expect("the next response is still read from its own header");
            assert_eq!(commit.sha, present);
            assert_eq!(commit.subject.as_ref(), "The subject");
            assert_eq!(commit.author_email.as_ref(), "dev@example.com");
        });
    }

    /// A sha that names a tree or blob still gets its full body back from
    /// `git cat-file --batch`; the reader must consume it before failing, or the
    /// next reply in the batch is parsed from the middle of that body.
    #[test]
    fn a_non_commit_object_is_rejected_and_the_stream_stays_aligned() {
        let tree = Oid::from_bytes(&[3; 20]).expect("20 bytes");
        let blob = Oid::from_bytes(&[4; 20]).expect("20 bytes");
        let present = Oid::from_bytes(&[5; 20]).expect("20 bytes");
        let tree_body = "100644 a.txt\0aaaaaaaaaaaaaaaaaaaa";
        let blob_body = "line one\nline two\n";
        let content = "tree 0000000000000000000000000000000000000000\n\
                       author Dev <dev@example.com> 1700000000 +0000\n\
                       \n\
                       The subject\n";
        let stream = format!(
            "{tree} tree {}\n{tree_body}\n{blob} blob {}\n{blob_body}\n{present} commit {}\n{content}\n",
            tree_body.len(),
            blob_body.len(),
            content.len()
        );
        let mut stdout = smol::io::BufReader::new(stream.as_bytes());

        smol::block_on(async {
            let error = read_single_commit_response(&mut stdout, &tree)
                .await
                .expect_err("a tree has no commit data");
            assert!(
                error
                    .to_string()
                    .contains("expected commit object, got tree"),
                "got {error:?}"
            );

            let error = read_single_commit_response(&mut stdout, &blob)
                .await
                .expect_err("a blob has no commit data");
            assert!(
                error
                    .to_string()
                    .contains("expected commit object, got blob"),
                "got {error:?}"
            );

            let commit = read_single_commit_response(&mut stdout, &present)
                .await
                .expect("the commit after them is still read from its own header");
            assert_eq!(commit.sha, present);
            assert_eq!(commit.subject.as_ref(), "The subject");
        });
    }

    #[test]
    fn a_command_run_survives_the_trip_through_the_protocol_fields() {
        let output = RemoteCommandOutput {
            stdout: "out".into(),
            stderr: "err".into(),
            exit_status: Some(0),
            duration: Some(Duration::from_millis(1_800)),
        };

        let (exit_status, duration_ms) = output.run_to_proto();
        let rebuilt = RemoteCommandOutput::from_proto(
            output.stdout.clone(),
            output.stderr.clone(),
            exit_status,
            duration_ms,
        );

        assert_eq!(rebuilt, output);
    }

    #[test]
    fn a_response_from_an_older_peer_carries_no_run_details() {
        let output = RemoteCommandOutput::from_proto("out".into(), "err".into(), None, None);

        assert_eq!(output.exit_status, None);
        assert_eq!(output.duration, None);
        assert_eq!(output.run_to_proto(), (None, None));
    }

    #[test]
    fn an_endless_duration_saturates_instead_of_wrapping() {
        let output = RemoteCommandOutput {
            duration: Some(Duration::MAX),
            ..Default::default()
        };

        assert_eq!(output.run_to_proto().1, Some(u64::MAX));
    }

    /// A tag list is read newest-first, like a release page. Sorting by name
    /// would put v10 before v9 and bury the latest release in the middle.
    #[test]
    fn tags_are_parsed_newest_first() {
        let input = "v1.0.0\0aaa\0commit\0\x00100\nv2.0.0\0bbb\0commit\0\x00300\nv1.5.0\0ccc\0commit\0\x00200\n";
        let tags = parse_tag_input(input);
        let names: Vec<_> = tags.iter().map(|tag| tag.name.to_string()).collect();
        assert_eq!(names, vec!["v2.0.0", "v1.5.0", "v1.0.0"]);
    }

    /// An annotated tag carries its own message; a lightweight one is just a
    /// pointer and must not be given a phantom message.
    #[test]
    fn only_annotated_tags_carry_a_message() {
        let input = "annotated\0aaa\0tag\0Ship it\x00100\nlightweight\0bbb\0commit\0\x00100\n";
        let tags = parse_tag_input(input);

        let annotated = tags.iter().find(|tag| tag.name == "annotated").unwrap();
        assert!(annotated.is_annotated);
        assert_eq!(
            annotated.message.as_ref().map(|m| m.as_ref()),
            Some("Ship it")
        );

        let lightweight = tags.iter().find(|tag| tag.name == "lightweight").unwrap();
        assert!(!lightweight.is_annotated);
        assert_eq!(lightweight.message, None);
    }

    /// A repository with no tags is an ordinary state, not an error.
    #[test]
    fn no_tags_parses_to_an_empty_list() {
        assert!(parse_tag_input("").is_empty());
        assert!(parse_tag_input("\n\n").is_empty());
    }

    /// Tag names legally contain slashes and dots. The NUL separator is what
    /// makes that safe -- a space-separated format would split `release/1.0`
    /// down the middle if anything ever put a space in a name.
    #[test]
    fn tag_names_with_slashes_and_dots_survive() {
        let input = "release/2024.11.1\0aaa\0commit\0\x00100\n";
        let tags = parse_tag_input(input);
        assert_eq!(tags[0].name, "release/2024.11.1");
    }

    /// A tag whose creator date git could not produce still appears, at the
    /// bottom, rather than vanishing from the list.
    #[test]
    fn a_tag_without_a_date_is_kept() {
        let input = "dated\0aaa\0commit\0\x00100\nundated\0bbb\0commit\0\0\n";
        let tags = parse_tag_input(input);
        let names: Vec<_> = tags.iter().map(|tag| tag.name.to_string()).collect();
        assert_eq!(names, vec!["dated", "undated"]);
    }

    /// `update-ref` with an old value moves the ref only from that value: a
    /// commit made on the branch since it was read is never overwritten.
    #[gpui::test]
    async fn test_update_ref_from_refuses_a_ref_that_moved(cx: &mut TestAppContext) {
        let (repo_dir, repo, first) = repository_with_one_commit(cx).await;
        let git = git2::Repository::open(repo_dir.path()).unwrap();
        let first = git2::Oid::from_str(&first.to_string()).unwrap();
        let signature = git2::Signature::now("Author", "author@example.com").unwrap();
        let tree = git.find_commit(first).unwrap().tree().unwrap();
        let parent = git.find_commit(first).unwrap();
        let second = git
            .commit(None, &signature, &signature, "Second", &tree, &[&parent])
            .unwrap();
        let third = git
            .commit(None, &signature, &signature, "Third", &tree, &[&parent])
            .unwrap();
        git.reference("refs/heads/topic", second, true, "moved meanwhile")
            .unwrap();

        repo.update_ref_from(
            "refs/heads/topic".into(),
            third.to_string(),
            first.to_string(),
        )
        .await
        .expect_err("the ref is no longer at the old value");
        assert_eq!(git.refname_to_id("refs/heads/topic").ok(), Some(second));

        repo.update_ref_from(
            "refs/heads/topic".into(),
            third.to_string(),
            second.to_string(),
        )
        .await
        .unwrap();
        assert_eq!(git.refname_to_id("refs/heads/topic").ok(), Some(third));
    }

    /// Paths go to `git stash push` on stdin, under the message given, and
    /// only those paths are stashed.
    #[gpui::test]
    async fn test_stash_paths_reads_paths_from_stdin_under_a_message(cx: &mut TestAppContext) {
        let (repo_dir, repo, _) = repository_with_one_commit(cx).await;
        smol::fs::write(repo_dir.path().join("file"), "changed")
            .await
            .unwrap();
        smol::fs::write(repo_dir.path().join("other file"), "untracked")
            .await
            .unwrap();
        repo.stash_paths(
            vec![repo_path("file")],
            Some("zode: switched away from main".into()),
            Arc::new(HashMap::default()),
        )
        .await
        .unwrap();

        let stash = repo.stash_entries().await.unwrap();
        assert_eq!(stash.entries.len(), 1);
        assert_eq!(stash.entries[0].message, "zode: switched away from main");
        assert_eq!(
            smol::fs::read_to_string(repo_dir.path().join("file"))
                .await
                .unwrap(),
            "content"
        );
        assert_eq!(
            smol::fs::read_to_string(repo_dir.path().join("other file"))
                .await
                .unwrap(),
            "untracked",
            "a path not named stays"
        );
    }

    /// What was staged comes back staged, and the entry stays for the caller
    /// to drop.
    #[gpui::test]
    async fn test_stash_apply_restoring_index_keeps_staged_changes_staged(cx: &mut TestAppContext) {
        let (repo_dir, repo, _) = repository_with_one_commit(cx).await;
        smol::fs::write(repo_dir.path().join("file"), "staged")
            .await
            .unwrap();
        repo.stage_paths(vec![repo_path("file")], Arc::new(HashMap::default()))
            .await
            .unwrap();
        repo.stash_paths(vec![repo_path("file")], None, Arc::new(HashMap::default()))
            .await
            .unwrap();

        repo.stash_apply_restoring_index(0, Arc::new(HashMap::default()))
            .await
            .unwrap();

        let git = git2::Repository::open(repo_dir.path()).unwrap();
        let status = git.status_file(Path::new("file")).unwrap();
        assert!(status.contains(git2::Status::INDEX_MODIFIED), "{status:?}");
        assert_eq!(repo.stash_entries().await.unwrap().entries.len(), 1);
    }

    #[gpui::test]
    async fn test_delete_branch_refuses_an_option_shaped_name(cx: &mut TestAppContext) {
        let (_repo_dir, repo, _) = repository_with_one_commit(cx).await;
        let error = repo
            .delete_branch(false, "--all".into())
            .await
            .expect_err("an option is not a branch");
        assert!(error.to_string().contains("reads as an option"), "{error}");
    }

    /// What is left of the worktree's directory is no checkout: Git would take
    /// the repository around it instead.
    #[gpui::test]
    async fn test_delete_branch_of_the_worktree_that_was_removed(cx: &mut TestAppContext) {
        let (around, around_repo, _) = repository_with_one_commit(cx).await;
        let (_main, repo, _) = repository_with_one_commit(cx).await;
        around_repo.create_branch("fix".into(), None).await.unwrap();
        let worktree = around.path().join("made");
        repo.create_worktree(
            CreateWorktreeTarget::NewBranch {
                branch_name: "fix".into(),
                base_sha: None,
            },
            worktree.clone(),
        )
        .await
        .unwrap();
        let own = RealGitRepository::new(
            &worktree.join(".git"),
            None,
            Some("git".into()),
            cx.executor(),
        )
        .unwrap();
        own.remove_worktree(worktree.clone(), false).await.unwrap();
        smol::fs::create_dir_all(&worktree).await.unwrap();

        own.delete_branch(false, "fix".into()).await.unwrap();

        let has_fix = |branches: Vec<Branch>| branches.iter().any(|branch| branch.name() == "fix");
        assert!(!has_fix(repo.branches().await.unwrap()));
        assert!(has_fix(around_repo.branches().await.unwrap()));
    }

    #[allow(clippy::disallowed_methods, reason = "a test may block")]
    fn git_in_directory(directory: &Path, args: &[&str]) -> String {
        let output = util::command::new_std_command("git")
            .current_dir(directory)
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn repository_with_folders(
        cx: &mut TestAppContext,
    ) -> (tempfile::TempDir, PathBuf, RealGitRepository) {
        disable_git_global_config();
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().expect("a temporary directory");
        let main = directory.path().join("main");
        for file in ["app/src/a", "docs/b", "with space/c", "-dash/d", "root"] {
            let file = main.join(file);
            std::fs::create_dir_all(file.parent().expect("a parent")).expect("a folder");
            std::fs::write(file, "content").expect("a file");
        }
        git_in_directory(&main, &["init", "-q", "-b", "main"]);
        git_in_directory(&main, &["add", "-A"]);
        git_in_directory(&main, &["commit", "-q", "-m", "first"]);
        let repository =
            RealGitRepository::new(&main.join(".git"), None, Some("git".into()), cx.executor())
                .expect("the repository opens");
        (directory, main, repository)
    }

    fn new_branch(name: &str) -> CreateWorktreeTarget {
        CreateWorktreeTarget::NewBranch {
            branch_name: name.to_string(),
            base_sha: None,
        }
    }

    #[gpui::test]
    async fn test_a_sparse_worktree_holds_only_the_folders_asked_for(cx: &mut TestAppContext) {
        let (directory, main, repository) = repository_with_folders(cx);
        let worktree = directory.path().join("made/sparse");

        repository
            .create_sparse_worktree(
                new_branch("sparse"),
                worktree.clone(),
                vec!["app/src".into(), "with space".into(), "-dash".into()],
            )
            .await
            .expect("the worktree is made");

        for present in ["app/src/a", "with space/c", "-dash/d", "root"] {
            assert!(worktree.join(present).is_file(), "{present}");
        }
        assert!(!worktree.join("docs").exists(), "not asked for");
        assert_eq!(git_in_directory(&worktree, &["status", "--porcelain"]), "");
        assert!(main.join("docs/b").is_file(), "the main checkout is whole");
        assert!(
            repository.branches().await.expect("branches").len() == 2,
            "the repository still opens and lists both"
        );
    }

    #[gpui::test]
    async fn test_a_sparse_worktree_that_fails_half_way_leaves_nothing(cx: &mut TestAppContext) {
        let (directory, main, repository) = repository_with_folders(cx);
        // Git refuses a checkout whose lock is held, which is after the
        // worktree and its branch are made.
        let hooks = main.join(".git/hooks");
        std::fs::create_dir_all(&hooks).expect("hooks");
        let hook = hooks.join("post-checkout");
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").expect("a hook");
        #[cfg(unix)]
        std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("the hook runs");
        repository.set_trusted(true);
        let worktree = directory.path().join("made/half");

        #[cfg_attr(not(unix), allow(unused_variables))]
        let result = repository
            .create_sparse_worktree(new_branch("half"), worktree.clone(), vec!["docs".into()])
            .await;

        #[cfg(unix)]
        {
            assert!(result.is_err());
            assert!(!worktree.exists());
            assert!(!directory.path().join("made").exists());
            assert_eq!(
                git_in_directory(&main, &["branch", "--format=%(refname:short)"]),
                "main\n"
            );
            assert_eq!(repository.worktrees().await.expect("worktrees").len(), 1);
        }
    }

    #[gpui::test]
    async fn test_sparse_folders_that_leave_the_checkout_are_refused(cx: &mut TestAppContext) {
        let (directory, _main, repository) = repository_with_folders(cx);
        let worktree = directory.path().join("made/refused");
        for unusable in [
            "",
            "/etc",
            "../outside",
            "a/../../b",
            "two\nlines",
            "\"quoted",
        ] {
            let result = repository
                .create_sparse_worktree(
                    new_branch("refused"),
                    worktree.clone(),
                    vec![unusable.into()],
                )
                .await;
            assert!(result.is_err(), "{unusable:?}");
            assert!(!worktree.exists(), "{unusable:?}");
        }
        assert!(
            repository
                .create_sparse_worktree(new_branch("refused"), worktree.clone(), Vec::new())
                .await
                .is_err()
        );
    }

    /// What the folders of a new worktree are offered from.
    #[gpui::test]
    async fn test_every_file_is_new_since_the_empty_tree(cx: &mut TestAppContext) {
        let (_directory, _main, repository) = repository_with_folders(cx);
        let diff = repository
            .diff_tree(crate::status::DiffTreeType::Since {
                base: EMPTY_TREE_OID.into(),
                head: "HEAD".into(),
            })
            .await
            .expect("git compares with the empty tree");
        let mut files = diff
            .entries
            .keys()
            .map(|path| path.as_unix_str().to_string())
            .collect::<Vec<_>>();
        files.sort();
        assert_eq!(
            files,
            ["-dash/d", "app/src/a", "docs/b", "root", "with space/c"]
        );
    }

    #[gpui::test]
    async fn test_a_worktree_takes_a_tag_or_a_commit_as_its_base(cx: &mut TestAppContext) {
        let (directory, main, repository) = repository_with_folders(cx);
        git_in_directory(&main, &["tag", "-a", "v1", "-m", "one"]);
        let first = git_in_directory(&main, &["rev-parse", "HEAD"]);
        std::fs::write(main.join("root"), "second").expect("a change");
        git_in_directory(&main, &["commit", "-q", "-am", "second"]);

        for (index, base) in ["refs/tags/v1".to_string(), first.trim().to_string()]
            .into_iter()
            .enumerate()
        {
            let sha = repository
                .show(format!("{base}^{{commit}}"))
                .await
                .expect("the base resolves")
                .sha;
            assert_eq!(sha.as_ref(), first.trim());
            let worktree = directory.path().join(format!("made/{index}"));
            repository
                .create_worktree(
                    CreateWorktreeTarget::NewBranch {
                        branch_name: format!("from-{index}"),
                        base_sha: Some(sha.to_string()),
                    },
                    worktree.clone(),
                )
                .await
                .expect("the worktree is made");
            assert_eq!(
                std::fs::read_to_string(worktree.join("root")).expect("the file"),
                "content"
            );
        }
        for unknown in ["nothing-here", "--output=pwned"] {
            assert!(
                repository
                    .show(format!("{unknown}^{{commit}}"))
                    .await
                    .is_err(),
                "{unknown}"
            );
        }
        assert!(!main.join("pwned^{commit}").exists());
    }

    #[gpui::test]
    async fn test_the_bytes_of_each_version_of_a_file(cx: &mut TestAppContext) {
        let (_directory, main, repository) = repository_with_folders(cx);
        let old = vec![0u8, 1, 2, 255];
        std::fs::write(main.join("image.png"), &old).expect("an image");
        git_in_directory(&main, &["add", "-A"]);
        git_in_directory(&main, &["commit", "-q", "-m", "image"]);
        std::fs::write(main.join("image.png"), [9u8; 10]).expect("a change");
        let oid = git_in_directory(&main, &["rev-parse", "HEAD:image.png"]);
        let path = repo_path("image.png");
        let load = |version, limit| repository.load_file_bytes(path.clone(), version, limit);

        let committed = Some(FileBytes {
            size: 4,
            content: Some(old),
        });
        let head = FileVersion::Revision("HEAD".into());
        assert_eq!(load(head.clone(), 100).await.expect("loads"), committed);
        let object = FileVersion::Object(oid.trim().parse().expect("an object id"));
        assert_eq!(load(object, 100).await.expect("loads"), committed);
        assert_eq!(
            load(FileVersion::Worktree, 100).await.expect("loads"),
            Some(FileBytes {
                size: 10,
                content: Some(vec![9; 10]),
            })
        );
        for version in [head, FileVersion::Worktree] {
            let over = load(version, 3).await.expect("loads").expect("it is there");
            assert_eq!(over.content, None, "over the limit, only its size");
            assert!(over.size > 3);
        }
        assert_eq!(
            load(FileVersion::Revision("HEAD^".into()), 100)
                .await
                .expect("loads"),
            None
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc/hosts", main.join("link.png")).expect("a link");
            assert_eq!(
                repository
                    .load_file_bytes(repo_path("link.png"), FileVersion::Worktree, 100_000)
                    .await
                    .expect("loads"),
                None,
                "a link may lead anywhere"
            );
        }
    }

    fn disable_git_global_config() {
        unsafe {
            std::env::set_var("GIT_CONFIG_GLOBAL", "");
            std::env::set_var("GIT_CONFIG_SYSTEM", "");
        }
    }

    /// Twenty bytes that spell a `git log` option, so the sha built from them is one a remote
    /// client can send and that becomes an option if its raw bytes reach the command line.
    const OPTION_SHAPED_SHA_BYTES: &[u8; 20] = b"--output=pwned_sha_1";

    #[test]
    fn test_log_source_sha_is_its_hex_name() {
        let oid = Oid::from_bytes(OPTION_SHAPED_SHA_BYTES).unwrap();
        let hex = oid.to_string();
        assert_eq!(hex.len(), 40);
        assert_eq!(
            LogSource::Sha(oid).revision_args().unwrap(),
            vec![hex],
            "the sha must reach git as its 40-character hex name"
        );
        assert!(
            LogSource::Branch("--output=x".into())
                .revision_args()
                .is_err(),
            "a branch that reads as an option must be refused"
        );
        assert_eq!(
            LogSource::Branch("main".into()).revision_args().unwrap(),
            vec!["main".to_string()]
        );
        assert_eq!(
            LogSource::All.revision_args().unwrap(),
            vec!["--all".to_string()]
        );
    }

    async fn repository_with_one_commit(
        cx: &mut TestAppContext,
    ) -> (tempfile::TempDir, RealGitRepository, Oid) {
        disable_git_global_config();
        cx.executor().allow_parking();

        let repo_dir = tempfile::tempdir().unwrap();
        git2::Repository::init(repo_dir.path()).unwrap();
        smol::fs::write(repo_dir.path().join("file"), "content")
            .await
            .unwrap();
        let repo = RealGitRepository::new(
            &repo_dir.path().join(".git"),
            None,
            Some("git".into()),
            cx.executor(),
        )
        .unwrap();
        repo.stage_paths(vec![repo_path("file")], Arc::new(HashMap::default()))
            .await
            .unwrap();
        repo.commit(
            "Initial commit".into(),
            None,
            CommitOptions::default(),
            AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {}),
            Arc::new(checkpoint_author_envs()),
        )
        .await
        .unwrap();
        let head = Oid::from_str(&repo.head_sha().await.unwrap()).unwrap();
        (repo_dir, repo, head)
    }

    async fn run_in(repo: &RealGitRepository, args: &[&str]) -> std::process::Output {
        repo.git_binary()
            .unwrap()
            .build_command(args)
            .envs(checkpoint_author_envs())
            .env("GIT_EDITOR", "true")
            .output()
            .await
            .unwrap()
    }

    async fn git_in(repo: &RealGitRepository, args: &[&str]) -> String {
        let output = run_in(repo, args).await;
        assert!(
            output.status.success(),
            "git {args:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    /// An editor that fails, so a step that would open one is noticed.
    fn step_env() -> Arc<HashMap<String, String>> {
        let mut env = checkpoint_author_envs();
        env.insert("GIT_EDITOR".into(), "false".into());
        Arc::new(env)
    }

    async fn commit_file(
        repo: &RealGitRepository,
        name: &str,
        content: &str,
        subject: &str,
    ) -> Oid {
        let path = repo.working_directory().unwrap().join(name);
        smol::fs::write(path, content).await.unwrap();
        git_in(repo, &["add", name]).await;
        git_in(repo, &["commit", "-m", subject]).await;
        Oid::from_str(&git_in(repo, &["rev-parse", "HEAD"]).await).unwrap()
    }

    async fn read_file(repo: &RealGitRepository, name: &str) -> String {
        let path = repo.working_directory().unwrap().join(name);
        smol::fs::read_to_string(path).await.unwrap()
    }

    async fn head(repo: &RealGitRepository) -> String {
        git_in(repo, &["rev-parse", "HEAD"]).await
    }

    async fn paused(repo: &RealGitRepository) -> Option<GitOperation> {
        repo.operation_in_progress().await.unwrap()
    }

    /// `main` and `side` each change `file` their own way; `main` is checked
    /// out. The commit returned is the one on `side`.
    async fn diverged(cx: &mut TestAppContext) -> (tempfile::TempDir, RealGitRepository, Oid) {
        let (dir, repo, _) = repository_with_one_commit(cx).await;
        git_in(&repo, &["branch", "-M", "main"]).await;
        git_in(&repo, &["checkout", "-b", "side"]).await;
        let side = commit_file(&repo, "file", "side\n", "side change").await;
        git_in(&repo, &["checkout", "main"]).await;
        commit_file(&repo, "file", "main\n", "main change").await;
        (dir, repo, side)
    }

    async fn resolve(repo: &RealGitRepository, content: &str) {
        let path = repo.working_directory().unwrap().join("file");
        smol::fs::write(path, content).await.unwrap();
        git_in(repo, &["add", "file"]).await;
    }

    /// Files whose names Git would read as patterns that match the others too.
    #[cfg(not(windows))]
    async fn repository_with_pattern_names(
        cx: &mut TestAppContext,
    ) -> (tempfile::TempDir, RealGitRepository) {
        let (dir, repo, _) = repository_with_one_commit(cx).await;
        for name in ["*", "[id]", "i"] {
            smol::fs::write(dir.path().join(name), "committed\n")
                .await
                .unwrap();
        }
        git_in(&repo, &["add", "--all"]).await;
        git_in(&repo, &["commit", "-m", "names"]).await;
        for name in ["*", "[id]", "i", "file"] {
            smol::fs::write(dir.path().join(name), "edited\n")
                .await
                .unwrap();
        }
        (dir, repo)
    }

    #[cfg(not(windows))]
    async fn edited(repo: &RealGitRepository) -> String {
        git_in(repo, &["diff", "--name-only"]).await
    }

    #[cfg(not(windows))]
    #[gpui::test]
    async fn test_discarding_a_file_leaves_those_its_name_matches(cx: &mut TestAppContext) {
        let (_dir, repo) = repository_with_pattern_names(cx).await;
        let discard = async |name: &str| {
            repo.checkout_files("HEAD".into(), vec![repo_path(name)], step_env())
                .await
                .unwrap()
        };
        discard("[id]").await;
        assert_eq!(edited(&repo).await, "*\nfile\ni");
        discard("*").await;
        assert_eq!(edited(&repo).await, "file\ni");
    }

    #[cfg(not(windows))]
    #[gpui::test]
    async fn test_a_path_is_never_a_pattern(cx: &mut TestAppContext) {
        let (dir, repo) = repository_with_pattern_names(cx).await;
        let everything = ["*", "[id]", "i", "file"];

        let stat = repo.diff_stat(&[repo_path("[id]")]).await.unwrap();
        assert_eq!(
            stat.entries
                .iter()
                .map(|(path, _)| path.as_unix_str().to_string())
                .collect::<Vec<_>>(),
            ["[id]"]
        );
        let status = repo.status(&[repo_path("*")]).await.unwrap();
        assert_eq!(
            status
                .entries
                .iter()
                .map(|(path, _)| path.as_unix_str().to_string())
                .collect::<Vec<_>>(),
            ["*"]
        );
        let whole = repo.status(&[repo_path("")]).await.unwrap();
        assert_eq!(whole.entries.len(), everything.len());

        repo.stage_paths(everything.map(repo_path).to_vec(), step_env())
            .await
            .unwrap();
        repo.unstage_paths(vec![repo_path("*")], step_env())
            .await
            .unwrap();
        assert_eq!(edited(&repo).await, "*");
        repo.unstage_paths(everything.map(repo_path).to_vec(), step_env())
            .await
            .unwrap();

        smol::fs::write(dir.path().join("n*"), "untracked\n")
            .await
            .unwrap();
        smol::fs::write(dir.path().join("new"), "untracked\n")
            .await
            .unwrap();
        repo.stash_paths(vec![repo_path("[id]"), repo_path("n*")], None, step_env())
            .await
            .unwrap();
        assert_eq!(edited(&repo).await, "*\nfile\ni");
        assert!(dir.path().join("new").exists());
        assert!(!dir.path().join("n*").exists());

        commit_file(&repo, "i", "again\n", "only i").await;
        let history = repo.file_history(repo_path("[id]")).await.unwrap();
        let subjects: Vec<_> = history
            .entries
            .iter()
            .map(|entry| entry.subject.to_string())
            .collect();
        assert_eq!(subjects, ["names"]);
    }

    #[gpui::test]
    async fn test_commits_only_a_detached_head_holds_are_counted(cx: &mut TestAppContext) {
        let (_dir, repo, side) = diverged(cx).await;
        let main = Oid::from_str(&head(&repo).await).unwrap();
        let left_behind = async |target| repo.commits_left_behind(target).await.unwrap();

        assert_eq!(left_behind(side).await, 0, "main holds them");
        git_in(&repo, &["checkout", "--detach"]).await;
        assert_eq!(left_behind(side).await, 0, "main still does");

        let first = commit_file(&repo, "file", "one\n", "one").await;
        let second = commit_file(&repo, "file", "two\n", "two").await;
        assert_eq!(left_behind(side).await, 2);
        assert_eq!(left_behind(main).await, 2);
        assert_eq!(left_behind(first).await, 1, "the target holds its own past");
        assert_eq!(left_behind(second).await, 0);

        git_in(&repo, &["tag", "kept", &first.to_string()]).await;
        assert_eq!(left_behind(side).await, 1);
        git_in(&repo, &["update-ref", "refs/remotes/origin/kept", "HEAD"]).await;
        assert_eq!(left_behind(side).await, 0);
    }

    /// The check says what `git worktree remove` would, and removes nothing.
    #[gpui::test]
    async fn test_the_removal_check_refuses_what_git_refuses(cx: &mut TestAppContext) {
        let (_dir, repo, _) = repository_with_one_commit(cx).await;
        let trees = tempfile::tempdir().unwrap();
        let tree = trees.path().join("tree");
        let add = async || {
            let address = tree.to_string_lossy().into_owned();
            git_in(&repo, &["worktree", "add", "--detach", &address]).await
        };
        let check = async || repo.check_worktree_removal(tree.clone()).await.unwrap();
        let refused_alike = async |words: &str| {
            let checked = check().await.expect("it is refused");
            assert!(checked.contains(words), "{checked}");
            let removed = repo
                .remove_worktree(tree.clone(), false)
                .await
                .expect_err("Git refuses it too")
                .to_string();
            assert!(removed.contains(words), "{removed}");
            assert!(tree.join("file").exists());
        };
        add().await;
        assert_eq!(check().await, None, "a clean one may go");
        assert!(tree.join("file").exists(), "only asked");

        smol::fs::write(tree.join("new"), "untracked")
            .await
            .unwrap();
        refused_alike("contains modified or untracked files").await;
        smol::fs::remove_file(tree.join("new")).await.unwrap();

        smol::fs::write(tree.join("file"), "edited").await.unwrap();
        refused_alike("contains modified or untracked files").await;
        smol::fs::write(tree.join("file"), "content").await.unwrap();

        let address = tree.to_string_lossy().into_owned();
        git_in(
            &repo,
            &["worktree", "lock", "--reason", "on a USB drive", &address],
        )
        .await;
        refused_alike("on a USB drive").await;
        git_in(&repo, &["worktree", "unlock", &address]).await;
        git_in(&repo, &["worktree", "lock", &address]).await;
        refused_alike("cannot remove a locked working tree").await;
        git_in(&repo, &["worktree", "unlock", &address]).await;

        let (dot_git, aside) = (tree.join(".git"), trees.path().join("aside"));
        smol::fs::rename(&dot_git, &aside).await.unwrap();
        refused_alike("does not exist").await;
        smol::fs::rename(&aside, &dot_git).await.unwrap();

        assert_eq!(check().await, None, "nothing is left in the way");
        repo.remove_worktree(tree.clone(), false).await.unwrap();
        assert_eq!(check().await, None, "there is nothing to protect");
    }

    #[gpui::test]
    async fn test_the_removal_check_refuses_a_worktree_with_a_submodule(cx: &mut TestAppContext) {
        let (dir, repo, _) = repository_with_one_commit(cx).await;
        let (module, _module_repo, _) = repository_with_one_commit(cx).await;
        let module = module.path().to_string_lossy().into_owned();
        let trees = tempfile::tempdir().unwrap();
        let tree = trees.path().join("tree");
        let address = tree.to_string_lossy().into_owned();
        let run = async |directory: &Path, args: &[&str]| {
            let directory = directory.to_string_lossy();
            let mut in_directory = vec!["-C", &directory, "-c", "protocol.file.allow=always"];
            in_directory.extend(args);
            git_in(&repo, &in_directory).await;
        };
        run(
            dir.path(),
            &["submodule", "--quiet", "add", &module, "module"],
        )
        .await;
        run(dir.path(), &["commit", "-q", "-m", "module"]).await;
        run(dir.path(), &["worktree", "add", "-q", "--detach", &address]).await;
        assert_eq!(
            repo.check_worktree_removal(tree.clone()).await.unwrap(),
            None,
            "the submodule is not checked out here"
        );

        run(&tree, &["submodule", "--quiet", "update", "--init"]).await;
        let checked = repo.check_worktree_removal(tree.clone()).await.unwrap();
        let checked = checked.expect("it is refused");
        let removed = repo.remove_worktree(tree.clone(), false).await;
        let removed = removed.expect_err("Git refuses it too").to_string();
        for words in [checked, removed] {
            assert!(words.contains("containing submodules"), "{words}");
        }
    }

    /// Git is not run with the junctions still on a worktree it was seen to
    /// refuse: what made it dirty can be committed in between.
    #[cfg(windows)]
    #[gpui::test]
    async fn test_a_worktree_seen_to_be_dirty_is_not_handed_to_git(cx: &mut TestAppContext) {
        let (directory, repo, _) = repository_with_one_commit(cx).await;
        let main = directory.path().to_path_buf();
        smol::fs::write(main.join(".gitignore"), "/target/\n")
            .await
            .unwrap();
        git_in(&repo, &["add", ".gitignore"]).await;
        git_in(&repo, &["commit", "-q", "-m", "ignores target"]).await;
        smol::fs::create_dir(main.join("target")).await.unwrap();
        smol::fs::write(main.join("target/built"), "shared")
            .await
            .unwrap();
        let trees = tempfile::tempdir().unwrap();
        let tree = trees.path().join("tree");
        let address = tree.to_string_lossy().into_owned();
        git_in(&repo, &["worktree", "add", "-q", "--detach", &address]).await;
        let carried = repo
            .carry_ignored_files(main.clone(), tree.clone(), vec!["target".to_string()])
            .await
            .unwrap();
        assert_eq!(carried.linked, ["target"]);
        smol::fs::write(tree.join("new"), "untracked")
            .await
            .unwrap();

        // `--force` stands for a tree that came clean after the check, which
        // Git would remove with the junction still on it.
        let remove: Vec<OsString> = ["worktree", "remove", "--force", "--", address.as_str()]
            .map(OsString::from)
            .into();
        let git = repo.git_binary().unwrap();
        let refusal = remove_without_junctions(&git, &remove, &tree, false)
            .await
            .expect_err("the refusal is what the caller gets")
            .to_string();

        assert!(
            refusal.contains("contains modified or untracked files"),
            "{refusal}"
        );
        assert!(tree.join("file").exists());
        assert_eq!(
            std::fs::read_to_string(tree.join("target/built")).unwrap(),
            "shared",
            "the junction is still there"
        );
        assert_eq!(
            std::fs::read_to_string(main.join("target/built")).unwrap(),
            "shared"
        );
    }

    /// `main` pushed to a bare remote, with `topic` there as well and not here.
    async fn repository_with_a_remote(
        cx: &mut TestAppContext,
    ) -> (tempfile::TempDir, tempfile::TempDir, RealGitRepository) {
        let (dir, repo, _) = repository_with_one_commit(cx).await;
        let remote = tempfile::tempdir().unwrap();
        let address = remote.path().to_string_lossy().into_owned();
        git_in(&repo, &["init", "-q", "--bare", &address]).await;
        git_in(&repo, &["branch", "-M", "main"]).await;
        git_in(&repo, &["remote", "add", "origin", &address]).await;
        git_in(&repo, &["push", "-q", "origin", "main", "main:topic"]).await;
        git_in(&repo, &["push", "-q", "origin", "main:release/hotfix"]).await;
        git_in(&repo, &["fetch", "-q", "origin"]).await;
        (dir, remote, repo)
    }

    async fn upstream_of(repo: &RealGitRepository, branch: &str) -> String {
        let name = format!("refs/heads/{branch}");
        git_in(repo, &["rev-parse", "--verify", &name]).await;
        git_in(repo, &["for-each-ref", "--format=%(upstream)", &name]).await
    }

    async fn push_to_origin(
        repo: &RealGitRepository,
        branch: &str,
        remote_branch: &str,
        options: Option<PushOptions>,
        cx: &mut TestAppContext,
    ) -> Result<RemoteCommandOutput> {
        let mut env = checkpoint_author_envs();
        // Set, so that no askpass session is started for a remote on disk.
        env.insert("GIT_ASKPASS".into(), "false".into());
        repo.push(
            branch.into(),
            remote_branch.into(),
            "origin".into(),
            options,
            AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {}),
            Arc::new(env),
            cx.to_async(),
        )
        .await
    }

    async fn tip_on_origin(repo: &RealGitRepository, branch: &str) -> String {
        let name = format!("refs/heads/{branch}");
        let listed = git_in(repo, &["ls-remote", "origin", &name]).await;
        listed
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_string()
    }

    /// In a short refspec a leading `+` reads as "by force", and nothing before
    /// the `:` as "delete".
    #[gpui::test]
    async fn test_a_branch_name_cannot_force_or_delete_in_a_push(cx: &mut TestAppContext) {
        let (_dir, _remote, repo) = repository_with_a_remote(cx).await;
        let behind = git_in(&repo, &["rev-parse", "main"]).await;
        git_in(&repo, &["branch", "+x", &behind]).await;
        // What `+x` forces out when it is not named in full.
        git_in(&repo, &["branch", "x", &behind]).await;
        let ahead = commit_file(&repo, "file", "ahead", "ahead")
            .await
            .to_string();
        git_in(&repo, &["push", "-q", "origin", "main:x-remote"]).await;

        let pushed = push_to_origin(&repo, "+x", "x-remote", None, cx).await;
        assert_eq!(tip_on_origin(&repo, "x-remote").await, ahead);
        let error = pushed.expect_err("+x is behind x-remote").to_string();
        assert!(error.contains("rejected"), "{error}");

        let pushed = push_to_origin(&repo, "", "x-remote", None, cx).await;
        assert_eq!(tip_on_origin(&repo, "x-remote").await, ahead);
        assert!(pushed.is_err(), "there is no branch to push");

        push_to_origin(&repo, "+x", "x-remote", Some(PushOptions::Force), cx)
            .await
            .expect("the user asked for it to be forced");
        assert_eq!(tip_on_origin(&repo, "x-remote").await, behind);

        push_to_origin(&repo, "+x", "+x", Some(PushOptions::SetUpstream), cx)
            .await
            .expect("a new branch is published");
        assert_eq!(tip_on_origin(&repo, "+x").await, behind);
        assert_eq!(upstream_of(&repo, "+x").await, "refs/remotes/origin/+x");
    }

    async fn pull_from_origin(
        repo: &RealGitRepository,
        branch: &str,
        rebase: bool,
        cx: &mut TestAppContext,
    ) -> Result<RemoteCommandOutput> {
        let mut env = checkpoint_author_envs();
        // Set, so that no askpass session is started for a remote on disk.
        env.insert("GIT_ASKPASS".into(), "false".into());
        repo.pull(
            Some(branch.into()),
            "origin".into(),
            rebase,
            AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {}),
            Arc::new(env),
            cx.to_async(),
        )
        .await
    }

    #[gpui::test]
    async fn test_a_remote_name_is_not_read_as_an_option(cx: &mut TestAppContext) {
        let (_dir, _remote, repo) = repository_with_a_remote(cx).await;
        let mut env = checkpoint_author_envs();
        // Set, so that no askpass session is started for a remote on disk.
        env.insert("GIT_ASKPASS".into(), "false".into());
        let env = Arc::new(env);

        let pushed = repo
            .push(
                "main".into(),
                "main".into(),
                "--dry-run".into(),
                None,
                AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {}),
                env.clone(),
                cx.to_async(),
            )
            .await;
        let refusal = pushed.err().expect("an option is no remote").to_string();
        assert!(refusal.contains("reads as an option"), "{refusal}");

        let pulled = repo
            .pull(
                Some("main".into()),
                "--rebase".into(),
                false,
                AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {}),
                env,
                cx.to_async(),
            )
            .await;
        let refusal = pulled.err().expect("an option is no remote").to_string();
        assert!(refusal.contains("reads as an option"), "{refusal}");
    }

    #[gpui::test]
    async fn test_a_branch_name_cannot_point_a_pull_at_another_ref(cx: &mut TestAppContext) {
        let (_dir, _remote, repo) = repository_with_a_remote(cx).await;
        git_in(&repo, &["config", "pull.rebase", "false"]).await;
        let base = git_in(&repo, &["rev-parse", "main"]).await;
        git_in(&repo, &["checkout", "-q", "-b", "x"]).await;
        commit_file(&repo, "of-x", "x", "on x").await;
        git_in(&repo, &["push", "-q", "origin", "refs/heads/x"]).await;
        git_in(&repo, &["checkout", "-q", "-b", "+x", &base]).await;
        let theirs = commit_file(&repo, "of-plus-x", "+x", "on +x")
            .await
            .to_string();
        git_in(
            &repo,
            &["push", "-q", "origin", "refs/heads/+x:refs/heads/+x"],
        )
        .await;
        git_in(&repo, &["reset", "-q", "--hard", &base]).await;
        git_in(&repo, &["update-ref", "-d", "refs/remotes/origin/+x"]).await;

        pull_from_origin(&repo, "+x", false, cx)
            .await
            .expect("+x is ahead");
        assert_eq!(head(&repo).await, theirs);
        assert_eq!(
            git_in(&repo, &["rev-parse", "refs/remotes/origin/+x"]).await,
            theirs
        );

        // A short name is looked for among the tags first.
        git_in(
            &repo,
            &["push", "-q", "origin", "refs/heads/x:refs/tags/+x"],
        )
        .await;
        pull_from_origin(&repo, "+x", false, cx)
            .await
            .expect("there is nothing new on the branch");
        assert_eq!(head(&repo).await, theirs);

        // After a `:`, Git reads a local branch to write.
        let pulled = pull_from_origin(&repo, "main:other", false, cx).await;
        assert_eq!(git_in(&repo, &["branch", "--list", "other"]).await, "");
        assert!(pulled.is_err(), "no branch name holds a `:`");
    }

    #[gpui::test]
    async fn test_a_pull_merges_or_rebases_and_follows_the_remote_branch(cx: &mut TestAppContext) {
        for rebase in [false, true] {
            let (_dir, _remote, repo) = repository_with_a_remote(cx).await;
            git_in(&repo, &["config", "pull.rebase", "false"]).await;
            let base = git_in(&repo, &["rev-parse", "main"]).await;
            let theirs = commit_file(&repo, "theirs", "theirs", "theirs")
                .await
                .to_string();
            git_in(&repo, &["push", "-q", "origin", "main"]).await;
            git_in(&repo, &["reset", "-q", "--hard", &base]).await;
            git_in(&repo, &["update-ref", "refs/remotes/origin/main", &base]).await;
            let ours = commit_file(&repo, "ours", "ours", "ours").await.to_string();

            pull_from_origin(&repo, "main", rebase, cx)
                .await
                .expect("the two do not conflict");

            assert_eq!(
                git_in(&repo, &["rev-parse", "refs/remotes/origin/main"]).await,
                theirs
            );
            let parents = git_in(&repo, &["log", "-1", "--format=%P"]).await;
            let subject = git_in(&repo, &["log", "-1", "--format=%s"]).await;
            if rebase {
                assert_eq!(parents, theirs);
                assert_eq!(subject, "ours");
            } else {
                assert_eq!(parents, format!("{ours} {theirs}"));
                assert!(subject.starts_with("Merge branch 'main' of "), "{subject}");
            }
        }
    }

    /// A push goes where a branch tracks: one that tracked its base would put
    /// its commits there.
    #[gpui::test]
    async fn test_a_branch_made_from_a_remote_base_does_not_track_it(cx: &mut TestAppContext) {
        let (_dir, _remote, repo) = repository_with_a_remote(cx).await;
        let trees = tempfile::tempdir().unwrap();

        for (index, base) in ["refs/remotes/origin/main", "origin/main"]
            .into_iter()
            .enumerate()
        {
            let worktree = format!("worktree-{index}");
            repo.create_worktree(
                CreateWorktreeTarget::NewBranch {
                    branch_name: worktree.clone(),
                    base_sha: Some(base.into()),
                },
                trees.path().join(&worktree),
            )
            .await
            .unwrap();
            assert_eq!(upstream_of(&repo, &worktree).await, "", "{base}");

            let sparse = format!("sparse-{index}");
            repo.create_sparse_worktree(
                CreateWorktreeTarget::NewBranch {
                    branch_name: sparse.clone(),
                    base_sha: Some(base.into()),
                },
                trees.path().join(&sparse),
                vec!["docs".into()],
            )
            .await
            .unwrap();
            assert_eq!(upstream_of(&repo, &sparse).await, "", "{base}");

            let branch = format!("branch-{index}");
            repo.create_branch(branch.clone(), Some(base.into()))
                .await
                .unwrap();
            assert_eq!(upstream_of(&repo, &branch).await, "", "{base}");
        }

        repo.create_branch("hotfix".into(), Some("origin/release/hotfix".into()))
            .await
            .unwrap();
        assert_eq!(
            upstream_of(&repo, "hotfix").await,
            "",
            "the last part of a name is not the name"
        );
    }

    #[gpui::test]
    async fn test_a_branch_made_to_go_on_with_a_remote_one_tracks_it(cx: &mut TestAppContext) {
        let (_dir, _remote, repo) = repository_with_a_remote(cx).await;
        git_in(&repo, &["config", "branch.autoSetupMerge", "false"]).await;

        repo.create_tracking_branch("pr-7-topic".into(), "refs/remotes/origin/topic".into())
            .await
            .unwrap();
        assert_eq!(
            upstream_of(&repo, "pr-7-topic").await,
            "refs/remotes/origin/topic"
        );
        git_in(&repo, &["pull", "-q", "--ff-only"]).await;
        assert!(
            repo.create_tracking_branch("other".into(), "--discard-changes".into())
                .await
                .is_err()
        );
    }

    #[gpui::test]
    async fn test_a_remote_branch_under_its_own_name_is_tracked(cx: &mut TestAppContext) {
        let (_dir, _remote, repo) = repository_with_a_remote(cx).await;
        let trees = tempfile::tempdir().unwrap();

        repo.create_branch("topic".into(), Some("origin/topic".into()))
            .await
            .unwrap();
        assert_eq!(
            upstream_of(&repo, "topic").await,
            "refs/remotes/origin/topic"
        );
        repo.create_worktree(
            CreateWorktreeTarget::NewBranch {
                branch_name: "release/hotfix".into(),
                base_sha: Some("refs/remotes/origin/release/hotfix".into()),
            },
            trees.path().join("hotfix"),
        )
        .await
        .unwrap();
        assert_eq!(
            upstream_of(&repo, "release/hotfix").await,
            "refs/remotes/origin/release/hotfix"
        );
    }

    #[gpui::test]
    async fn test_push_settings_name_the_ref_a_plain_push_goes_to(cx: &mut TestAppContext) {
        let (_dir, _remote, repo) = repository_with_a_remote(cx).await;
        git_in(&repo, &["switch", "-c", "fix", "--track", "origin/main"]).await;
        let push_ref = async || {
            repo.push_settings("fix".into(), "origin".into())
                .await
                .unwrap()
                .push_ref
        };

        assert_eq!(push_ref().await, None, "Git itself refuses to choose");
        git_in(&repo, &["config", "push.default", "upstream"]).await;
        assert_eq!(
            push_ref().await.as_deref(),
            Some("refs/remotes/origin/main")
        );
        git_in(&repo, &["config", "push.default", "current"]).await;
        assert_eq!(push_ref().await.as_deref(), Some("refs/remotes/origin/fix"));
    }

    #[gpui::test]
    async fn test_a_conflicting_cherry_pick_stays_paused_until_aborted(cx: &mut TestAppContext) {
        let (_dir, repo, side) = diverged(cx).await;
        let before = head(&repo).await;
        assert_eq!(paused(&repo).await, None);

        let outcome = repo.cherry_pick(side, step_env()).await.unwrap();
        assert_eq!(outcome, OperationOutcome::StoppedOnConflicts);
        assert_eq!(paused(&repo).await, Some(GitOperation::CherryPick));

        let again = repo.cherry_pick(side, step_env()).await;
        assert!(again.is_err(), "one is already paused: {again:?}");

        let outcome = repo
            .step_operation(GitOperation::CherryPick, OperationStep::Abort, step_env())
            .await
            .unwrap();
        assert_eq!(outcome, OperationOutcome::Finished);
        assert_eq!(paused(&repo).await, None);
        assert_eq!(head(&repo).await, before);
        assert_eq!(read_file(&repo, "file").await, "main\n");
    }

    #[gpui::test]
    async fn test_continue_keeps_the_message_and_opens_no_editor(cx: &mut TestAppContext) {
        let (_dir, repo, side) = diverged(cx).await;
        repo.cherry_pick(side, step_env()).await.unwrap();

        let error = repo
            .step_operation(
                GitOperation::CherryPick,
                OperationStep::Continue,
                step_env(),
            )
            .await
            .expect_err("the file is still unresolved");
        assert!(
            error.to_string().contains("file"),
            "git's output: {error:#}"
        );
        assert_eq!(paused(&repo).await, Some(GitOperation::CherryPick));

        resolve(&repo, "both\n").await;
        let outcome = repo
            .step_operation(
                GitOperation::CherryPick,
                OperationStep::Continue,
                step_env(),
            )
            .await
            .unwrap();
        assert_eq!(outcome, OperationOutcome::Finished);
        assert_eq!(paused(&repo).await, None);
        assert_eq!(
            git_in(&repo, &["log", "-1", "--format=%s"]).await,
            "side change"
        );
    }

    #[gpui::test]
    async fn test_a_merge_is_continued_but_never_skipped(cx: &mut TestAppContext) {
        let (_dir, repo, _) = diverged(cx).await;
        assert!(!run_in(&repo, &["merge", "side"]).await.status.success());
        assert_eq!(paused(&repo).await, Some(GitOperation::Merge));
        resolve(&repo, "both\n").await;

        for (operation, step) in [
            (GitOperation::Merge, OperationStep::Skip),
            (GitOperation::Rebase, OperationStep::Abort),
            (GitOperation::CherryPick, OperationStep::Abort),
        ] {
            let result = repo.step_operation(operation, step, step_env()).await;
            assert!(result.is_err(), "{operation:?} {step:?}: {result:?}");
            assert_eq!(paused(&repo).await, Some(GitOperation::Merge));
            assert_eq!(read_file(&repo, "file").await, "both\n");
        }

        repo.step_operation(GitOperation::Merge, OperationStep::Continue, step_env())
            .await
            .unwrap();
        assert_eq!(paused(&repo).await, None);
        assert_eq!(
            git_in(&repo, &["log", "-1", "--format=%s"]).await,
            "Merge branch 'side'"
        );
    }

    /// The panel asks for these to tell whether an operation is still stopped
    /// where it was, so they have to answer while one is and fail otherwise.
    #[gpui::test]
    async fn test_the_commit_a_rebase_is_stopped_on_can_be_asked_for(cx: &mut TestAppContext) {
        let (_dir, repo, side) = diverged(cx).await;
        let stopped_on = || repo.show("REBASE_HEAD^{commit}".into());
        assert!(stopped_on().await.is_err(), "nothing is stopped");

        git_in(&repo, &["checkout", "side"]).await;
        assert!(!run_in(&repo, &["rebase", "main"]).await.status.success());
        let commit = stopped_on().await.unwrap();
        assert_eq!(commit.sha.as_ref(), side.to_string());
        assert_eq!(commit.message.lines().next(), Some("side change"));
        let onto = repo.show("HEAD^{commit}".into()).await.unwrap();
        assert_eq!(onto.sha.as_ref(), head(&repo).await);
    }

    #[gpui::test]
    async fn test_a_rebase_stops_again_on_its_next_conflict(cx: &mut TestAppContext) {
        let (_dir, repo, _) = diverged(cx).await;
        git_in(&repo, &["checkout", "side"]).await;
        commit_file(&repo, "file", "side again\n", "second side change").await;
        assert!(!run_in(&repo, &["rebase", "main"]).await.status.success());
        assert_eq!(paused(&repo).await, Some(GitOperation::Rebase));

        resolve(&repo, "first\n").await;
        let outcome = repo
            .step_operation(GitOperation::Rebase, OperationStep::Continue, step_env())
            .await
            .unwrap();
        assert_eq!(outcome, OperationOutcome::StoppedOnConflicts);
        assert_eq!(paused(&repo).await, Some(GitOperation::Rebase));

        let outcome = repo
            .step_operation(GitOperation::Rebase, OperationStep::Skip, step_env())
            .await
            .unwrap();
        assert_eq!(outcome, OperationOutcome::Finished);
        assert_eq!(paused(&repo).await, None);
        assert_eq!(read_file(&repo, "file").await, "first\n");
    }

    #[gpui::test]
    async fn test_a_revert_sequence_is_found_between_its_steps(cx: &mut TestAppContext) {
        let (_dir, repo, _) = repository_with_one_commit(cx).await;
        let first = commit_file(&repo, "file", "one\n", "one").await;
        let other = commit_file(&repo, "other", "other\n", "other").await;
        commit_file(&repo, "file", "two\n", "two").await;

        let outcome = repo.revert(first, step_env()).await.unwrap();
        assert_eq!(outcome, OperationOutcome::StoppedOnConflicts);
        assert_eq!(paused(&repo).await, Some(GitOperation::Revert));
        repo.step_operation(GitOperation::Revert, OperationStep::Abort, step_env())
            .await
            .unwrap();

        let (first, other) = (first.to_string(), other.to_string());
        let stopped = run_in(&repo, &["revert", "--no-edit", &first, &other]).await;
        assert!(!stopped.status.success());
        resolve(&repo, "resolved\n").await;
        git_in(&repo, &["commit", "-m", "by hand"]).await;
        assert_eq!(
            paused(&repo).await,
            Some(GitOperation::Revert),
            "one revert is still to be made"
        );
    }

    #[gpui::test]
    async fn test_mailbox_patches_are_not_a_rebase(cx: &mut TestAppContext) {
        let (dir, repo, _) = repository_with_one_commit(cx).await;
        let patches = dir.path().join(".git/rebase-apply");
        smol::fs::create_dir_all(&patches).await.unwrap();
        assert_eq!(paused(&repo).await, Some(GitOperation::Rebase));
        smol::fs::write(patches.join("applying"), "").await.unwrap();
        assert_eq!(paused(&repo).await, None);
    }

    #[gpui::test]
    async fn test_a_linked_worktree_has_its_own_paused_operation(cx: &mut TestAppContext) {
        let (_dir, repo, side) = diverged(cx).await;
        let elsewhere = tempfile::tempdir().unwrap();
        let worktree = elsewhere.path().join("linked");
        git_in(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "linked",
                worktree.to_str().unwrap(),
            ],
        )
        .await;
        let linked = RealGitRepository::new(
            &worktree.join(".git"),
            None,
            Some("git".into()),
            cx.executor(),
        )
        .unwrap();

        let outcome = linked.cherry_pick(side, step_env()).await.unwrap();
        assert_eq!(outcome, OperationOutcome::StoppedOnConflicts);
        assert_eq!(paused(&linked).await, Some(GitOperation::CherryPick));
        assert_eq!(paused(&repo).await, None);
    }

    #[gpui::test]
    async fn test_checking_out_a_commit_never_overwrites_work(cx: &mut TestAppContext) {
        let (dir, repo, side) = diverged(cx).await;
        let before = head(&repo).await;
        let file = dir.path().join("file");

        smol::fs::write(&file, "unsaved\n").await.unwrap();
        let error = repo
            .checkout_commit(side, step_env())
            .await
            .expect_err("the change would be overwritten");
        assert!(error.to_string().contains("overwritten"), "{error:#}");
        assert_eq!(head(&repo).await, before);
        assert_eq!(read_file(&repo, "file").await, "unsaved\n");

        git_in(&repo, &["checkout", "--", "file"]).await;
        repo.checkout_commit(side, step_env()).await.unwrap();
        assert_eq!(head(&repo).await, side.to_string());
        assert_eq!(git_in(&repo, &["branch", "--show-current"]).await, "");
    }

    #[gpui::test]
    async fn test_checking_out_a_commit_keeps_an_ignored_file(cx: &mut TestAppContext) {
        let (dir, repo, _) = repository_with_one_commit(cx).await;
        let tracked = commit_file(&repo, "local.env", "committed\n", "add it").await;
        git_in(&repo, &["rm", "local.env"]).await;
        commit_file(&repo, ".gitignore", "local.env\n", "ignore it").await;
        smol::fs::write(dir.path().join("local.env"), "mine\n")
            .await
            .unwrap();

        let result = repo.checkout_commit(tracked, step_env()).await;
        assert!(result.is_err(), "{result:?}");
        assert_eq!(read_file(&repo, "local.env").await, "mine\n");
    }

    #[gpui::test]
    async fn test_a_paused_operation_is_not_dropped_by_a_checkout(cx: &mut TestAppContext) {
        let (_dir, repo, side) = diverged(cx).await;
        assert!(!run_in(&repo, &["merge", "side"]).await.status.success());
        resolve(&repo, "both\n").await;

        let result = repo.checkout_commit(side, step_env()).await;
        assert!(result.is_err(), "{result:?}");
        assert_eq!(paused(&repo).await, Some(GitOperation::Merge));
    }

    #[gpui::test]
    async fn test_a_dirty_tree_refuses_a_cherry_pick_and_leaves_nothing_paused(
        cx: &mut TestAppContext,
    ) {
        let (dir, repo, side) = diverged(cx).await;
        smol::fs::write(dir.path().join("file"), "unsaved\n")
            .await
            .unwrap();
        let error = repo
            .cherry_pick(side, step_env())
            .await
            .expect_err("the change would be overwritten");
        assert!(error.to_string().contains("overwritten"), "{error:#}");
        assert_eq!(paused(&repo).await, None);
        assert_eq!(read_file(&repo, "file").await, "unsaved\n");
    }

    fn pull_request_refspec() -> FetchOptions {
        FetchOptions::Refspec {
            remote: Remote {
                name: "upstream".into(),
            },
            source: "refs/pull/7/head".into(),
            destination: "refs/remotes/upstream/pull/7/head".into(),
        }
    }

    #[test]
    fn test_every_fetch_kind_checks_its_remote_name_and_ends_the_options() {
        for name in [
            "--upload-pack=touch pwned",
            "-q",
            "/lead",
            "trail/",
            "a//b",
            "has space",
            "bell\u{7}",
            "",
        ] {
            assert!(
                FetchOptions::from_proto(Some(name.to_string()), None).is_err(),
                "{name:?} must be refused over proto"
            );
            let options = FetchOptions::Remote(Remote {
                name: name.to_string().into(),
            });
            assert!(options.validate().is_err(), "{name:?} must be refused");
            assert!(
                options.command_args().is_err(),
                "{name:?} never reaches argv"
            );
        }
        // Git allows a slash inside a remote name; refusing it would stop the
        // Git panel from fetching such a remote.
        let nested = FetchOptions::Remote(Remote {
            name: "team/fork".into(),
        });
        assert_eq!(
            nested.command_args().unwrap(),
            vec!["--".to_string(), "team/fork".to_string()]
        );
        assert!(FetchOptions::from_proto(Some("team/fork".to_string()), None).is_ok());
        let remote = FetchOptions::Remote(Remote {
            name: "upstream".into(),
        });
        assert_eq!(
            remote.command_args().unwrap(),
            vec!["--".to_string(), "upstream".to_string()]
        );
        assert_eq!(
            pull_request_refspec().command_args().unwrap(),
            vec![
                "--".to_string(),
                "upstream".to_string(),
                "+refs/pull/7/head:refs/remotes/upstream/pull/7/head".to_string()
            ]
        );
        assert_eq!(
            FetchOptions::All.command_args().unwrap(),
            vec!["--all".to_string()]
        );
    }

    #[test]
    fn test_ref_name_problem_follows_check_ref_format() {
        for name in [
            "", "-x", "HEAD", "@", "a b", "a\tb", "a~b", "a^b", "a:b", "a?b", "a*b", "a[b", "a\\b",
            "a..b", "a@{b", "a//b", "/a", "a/", "a.", "a.lock", "a/b.lock", "a/.b", ".a",
        ] {
            assert!(ref_name_problem(name).is_some(), "{name:?} must be refused");
        }
        for name in [
            "main",
            "team/fork",
            "pr-7-feature/login",
            "fix-ü",
            "a.b",
            "v1.0",
        ] {
            assert_eq!(ref_name_problem(name), None, "{name:?} is a fine name");
        }
    }

    /// The destination is checked, not only its prefix: a peer must not be able
    /// to repoint `refs/remotes/<remote>/HEAD` or a branch the user tracks.
    #[test]
    fn test_a_refspec_may_only_fetch_a_pull_request_into_its_own_ref() {
        let refspec = |remote: &str, source: &str, destination: &str| FetchOptions::Refspec {
            remote: Remote {
                name: remote.to_string().into(),
            },
            source: source.to_string().into(),
            destination: destination.to_string().into(),
        };
        for (remote, source, destination) in [
            ("upstream", "refs/heads/x", "refs/remotes/upstream/HEAD"),
            ("upstream", "refs/heads/x", "refs/remotes/upstream/main"),
            (
                "upstream",
                "refs/pull/7/head",
                "refs/remotes/upstream/pull/8/head",
            ),
            (
                "upstream",
                "refs/pull/7/head",
                "refs/remotes/upstream/pull/7/merge",
            ),
            (
                "upstream",
                "refs/pull/x/head",
                "refs/remotes/upstream/pull/x/head",
            ),
            (
                "upstream",
                "refs/heads/main",
                "refs/remotes/upstream/pull/7/head",
            ),
            (
                "upstream",
                "refs/pull/7/head",
                "refs/remotes/upstream/pull/7/head.lock",
            ),
            (
                "team/fork",
                "refs/pull/7/head",
                "refs/remotes/team/fork/HEAD",
            ),
            (
                "up.lock",
                "refs/pull/7/head",
                "refs/remotes/up.lock/pull/7/head",
            ),
            (
                "upstream.",
                "refs/pull/7/head",
                "refs/remotes/upstream./pull/7/head",
            ),
            (
                "up/.hidden",
                "refs/pull/7/head",
                "refs/remotes/up/.hidden/pull/7/head",
            ),
        ] {
            let options = refspec(remote, source, destination);
            assert!(
                options.validate().is_err(),
                "{remote} {source}:{destination} must be refused"
            );
            assert!(
                FetchOptions::from_proto(options.to_proto(), options.refspec_to_proto()).is_err(),
                "{remote} {source}:{destination} must be refused over proto"
            );
        }
        for (remote, number) in [("upstream", 7), ("team/fork", 12345)] {
            let options = refspec(
                remote,
                &format!("refs/pull/{number}/head"),
                &format!("refs/remotes/{remote}/pull/{number}/head"),
            );
            assert!(options.validate().is_ok(), "{remote} #{number}");
        }
    }

    /// `git fetch -- <name>` takes a path or a URL as readily as a remote's
    /// name, so a peer's "remote name" is held to the configured remotes.
    #[gpui::test]
    async fn test_a_fetch_names_a_configured_remote_not_a_path(cx: &mut TestAppContext) {
        let (upstream_dir, _upstream, _) = repository_with_one_commit(cx).await;
        let (local_dir, local, _) = repository_with_one_commit(cx).await;
        git2::Repository::open(local_dir.path())
            .unwrap()
            .remote("upstream", upstream_dir.path().to_str().unwrap())
            .unwrap();
        let fetch = |options: FetchOptions, cx: &mut TestAppContext| {
            local.fetch(
                options,
                AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {}),
                Arc::new(HashMap::default()),
                cx.to_async(),
            )
        };
        let configured = fetch(
            FetchOptions::Remote(Remote {
                name: "upstream".into(),
            }),
            cx,
        )
        .await;
        assert!(configured.is_ok(), "{configured:?}");

        // A directory beside the working tree: git reads its name as a path.
        let sibling = local_dir.path().join("vendored");
        let sibling_git = git2::Repository::init(&sibling).unwrap();
        let signature = git2::Signature::now("Author", "author@example.com").unwrap();
        let tree = sibling_git
            .find_tree(sibling_git.treebuilder(None).unwrap().write().unwrap())
            .unwrap();
        let commit = sibling_git
            .commit(Some("HEAD"), &signature, &signature, "Vendored", &tree, &[])
            .unwrap();
        sibling_git
            .reference("refs/pull/7/head", commit, true, "pull request")
            .unwrap();

        let by_path = fetch(
            FetchOptions::Remote(Remote {
                name: "vendored".into(),
            }),
            cx,
        )
        .await;
        let error = by_path.expect_err("a path is not a configured remote");
        assert!(
            error.to_string().contains("not a configured remote"),
            "{error:#}"
        );
        let refspec_by_path = fetch(
            FetchOptions::Refspec {
                remote: Remote {
                    name: "vendored".into(),
                },
                source: "refs/pull/7/head".into(),
                destination: "refs/remotes/vendored/pull/7/head".into(),
            },
            cx,
        )
        .await;
        let error = refspec_by_path.expect_err("a path is not a configured remote");
        assert!(
            error.to_string().contains("not a configured remote"),
            "{error:#}"
        );
        assert!(
            git2::Repository::open(local_dir.path())
                .unwrap()
                .refname_to_id("refs/remotes/vendored/pull/7/head")
                .is_err(),
            "nothing was fetched from the directory"
        );
    }

    /// A remote name that reads as an option would have git run it as the
    /// upload-pack command against the default remote.
    #[gpui::test]
    async fn test_a_remote_name_that_reads_as_an_option_never_runs(cx: &mut TestAppContext) {
        let (upstream_dir, _upstream, _) = repository_with_one_commit(cx).await;
        let (local_dir, local, _) = repository_with_one_commit(cx).await;
        git2::Repository::open(local_dir.path())
            .unwrap()
            .remote("origin", upstream_dir.path().to_str().unwrap())
            .unwrap();
        let marker = local_dir.path().join("pwned");
        let options = FetchOptions::Remote(Remote {
            name: format!("--upload-pack=touch {}", marker.display()).into(),
        });
        let result = local
            .fetch(
                options,
                AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {}),
                Arc::new(HashMap::default()),
                cx.to_async(),
            )
            .await;
        assert!(!marker.exists(), "git ran the remote name as a command");
        let error = result.expect_err("the fetch is refused");
        assert!(
            error.to_string().contains("unsafe remote name"),
            "{error:#}"
        );
    }

    #[test]
    fn test_refspec_round_trips_through_proto_and_unsafe_ones_are_refused() {
        let options = pull_request_refspec();
        assert_eq!(
            FetchOptions::from_proto(options.to_proto(), options.refspec_to_proto()).unwrap(),
            options
        );
        assert_eq!(
            FetchOptions::from_proto(Some("upstream".into()), None).unwrap(),
            FetchOptions::Remote(Remote {
                name: "upstream".into()
            }),
            "a peer that sends no refspec fetches the whole remote, as before"
        );
        for refspec in [
            "refs/pull/7/head:refs/heads/main",
            "refs/pull/7/head:refs/remotes/origin/pull/7/head",
            "refs/pull/7/head:refs/remotes/upstream/",
            "--upload-pack=x:refs/remotes/upstream/pull/7/head",
            "refs/pull/*/head:refs/remotes/upstream/pull/*/head",
            "refs/pull/7/head:refs/remotes/upstream/../../heads/main",
            "refs/pull/7/head",
        ] {
            assert!(
                FetchOptions::from_proto(Some("upstream".into()), Some(refspec.into())).is_err(),
                "{refspec} must be refused"
            );
        }
        assert!(
            FetchOptions::from_proto(None, Some("refs/pull/7/head:refs/remotes/x/pr/7".into()))
                .is_err()
        );
        assert!(
            FetchOptions::from_proto(
                Some("-oops".into()),
                Some("refs/pull/7/head:refs/remotes/-oops/pr/7".into())
            )
            .is_err()
        );
    }

    /// A fork's pull request is read from the base repository's
    /// `refs/pull/<n>/head` into `refs/remotes/<remote>/pull/<n>/head`, follows the
    /// author when they rewrite it, and a branch can start from it.
    #[gpui::test]
    async fn test_fetch_refspec_stores_the_pull_request_under_the_remote(cx: &mut TestAppContext) {
        let (upstream_dir, _upstream, first) = repository_with_one_commit(cx).await;
        let (local_dir, local, _) = repository_with_one_commit(cx).await;
        let upstream_git = git2::Repository::open(upstream_dir.path()).unwrap();
        let first = git2::Oid::from_str(&first.to_string()).unwrap();
        upstream_git
            .reference("refs/pull/7/head", first, true, "pull request")
            .unwrap();
        let local_git = git2::Repository::open(local_dir.path()).unwrap();
        local_git
            .remote("upstream", upstream_dir.path().to_str().unwrap())
            .unwrap();

        let fetch = |cx: &mut TestAppContext| {
            local.fetch(
                pull_request_refspec(),
                AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {}),
                Arc::new(HashMap::default()),
                cx.to_async(),
            )
        };
        fetch(cx).await.unwrap();
        assert_eq!(
            local_git
                .refname_to_id("refs/remotes/upstream/pull/7/head")
                .ok(),
            Some(first),
            "the pull request lands under the remote"
        );
        let fetched: Vec<String> = local_git
            .references_glob("refs/remotes/upstream/*")
            .unwrap()
            .filter_map(|reference| Some(reference.ok()?.name()?.to_string()))
            .collect();
        assert_eq!(
            fetched,
            vec!["refs/remotes/upstream/pull/7/head".to_string()],
            "only the pull request's ref is fetched"
        );

        let signature = git2::Signature::now("Author", "author@example.com").unwrap();
        let tree = upstream_git.find_commit(first).unwrap().tree().unwrap();
        let rewritten = upstream_git
            .commit(None, &signature, &signature, "Rewritten", &tree, &[])
            .unwrap();
        upstream_git
            .reference("refs/pull/7/head", rewritten, true, "force-pushed")
            .unwrap();
        fetch(cx).await.unwrap();
        assert_eq!(
            local_git
                .refname_to_id("refs/remotes/upstream/pull/7/head")
                .ok(),
            Some(rewritten),
            "a rewritten pull request replaces the fetched ref"
        );

        local
            .create_branch(
                "pr-7".to_string(),
                Some("refs/remotes/upstream/pull/7/head".to_string()),
            )
            .await
            .unwrap();
        assert_eq!(
            local_git.refname_to_id("refs/heads/pr-7").ok(),
            Some(rewritten)
        );
        assert!(
            local
                .create_branch("other".to_string(), Some("--discard-changes".to_string()))
                .await
                .is_err(),
            "a base that reads as an option is refused"
        );
        assert!(local_git.refname_to_id("refs/heads/other").is_err());
    }

    #[gpui::test]
    async fn test_force_delete_removes_a_branch_nothing_merged(cx: &mut TestAppContext) {
        let (repo_dir, repo, _) = repository_with_one_commit(cx).await;
        let git = git2::Repository::open(repo_dir.path()).unwrap();
        let head = git.head().unwrap().peel_to_commit().unwrap();
        let signature = git2::Signature::now("Author", "author@example.com").unwrap();
        let unmerged = git
            .commit(
                None,
                &signature,
                &signature,
                "Not merged anywhere",
                &head.tree().unwrap(),
                &[&head],
            )
            .unwrap();
        git.branch("pr-7", &git.find_commit(unmerged).unwrap(), false)
            .unwrap();

        assert!(
            repo.delete_branch(false, "pr-7".to_string()).await.is_err(),
            "a plain delete keeps an unmerged branch"
        );
        let forced = repo.force_delete_local_branch("pr-7".to_string()).await;
        assert!(forced.is_ok(), "{forced:?}");
        assert!(
            git.find_branch("pr-7", git2::BranchType::Local).is_err(),
            "the branch is gone"
        );
        assert!(
            repo.force_delete_local_branch("-D".to_string())
                .await
                .is_err(),
            "a name that reads as an option is refused"
        );
    }

    #[gpui::test]
    async fn test_recent_commit_subjects_are_newest_first_and_capped(cx: &mut TestAppContext) {
        let (repo_dir, repo, _) = repository_with_one_commit(cx).await;
        let git = git2::Repository::open(repo_dir.path()).unwrap();
        let signature = git2::Signature::now("Author", "author@example.com").unwrap();
        for subject in ["Second commit\n\nWith a body", "Third commit"] {
            let head = git.head().unwrap().peel_to_commit().unwrap();
            git.commit(
                Some("HEAD"),
                &signature,
                &signature,
                subject,
                &head.tree().unwrap(),
                &[&head],
            )
            .unwrap();
        }

        assert_eq!(
            repo.recent_commit_subjects(10).await.unwrap(),
            ["Third commit", "Second commit", "Initial commit"],
            "subjects only, newest first"
        );
        assert_eq!(
            repo.recent_commit_subjects(2).await.unwrap(),
            ["Third commit", "Second commit"]
        );
    }

    #[gpui::test]
    async fn test_a_repository_without_commits_has_no_recent_subjects(cx: &mut TestAppContext) {
        disable_git_global_config();
        cx.executor().allow_parking();
        let repo_dir = tempfile::tempdir().unwrap();
        git2::Repository::init(repo_dir.path()).unwrap();
        let repo = RealGitRepository::new(
            &repo_dir.path().join(".git"),
            None,
            Some("git".into()),
            cx.executor(),
        )
        .unwrap();

        assert_eq!(
            repo.recent_commit_subjects(10).await.unwrap(),
            Vec::<String>::new()
        );
    }

    async fn graph_shas(repo: &RealGitRepository, log_source: LogSource) -> Result<Vec<Oid>> {
        let (request_tx, request_rx) = smol::channel::unbounded();
        let result = repo
            .initial_graph_data(log_source, LogOrder::default(), request_tx)
            .await;
        let mut shas = Vec::new();
        while let Ok(commits) = request_rx.try_recv() {
            shas.extend(commits.iter().map(|commit| commit.sha));
        }
        result.map(|()| shas)
    }

    #[gpui::test]
    async fn test_graph_of_a_sha_walks_that_commit(cx: &mut TestAppContext) {
        let (_repo_dir, repo, head) = repository_with_one_commit(cx).await;
        assert_eq!(
            graph_shas(&repo, LogSource::Sha(head)).await.unwrap(),
            vec![head]
        );
        assert_eq!(
            graph_shas(&repo, LogSource::Branch("HEAD".into()))
                .await
                .unwrap(),
            vec![head]
        );
        assert_eq!(graph_shas(&repo, LogSource::All).await.unwrap(), vec![head]);
    }

    /// The log source of a graph or search request can come from a remote client, so neither a
    /// sha nor a branch may ever reach `git log` as an option — `--output=` alone writes a file.
    #[gpui::test]
    async fn test_log_source_never_reaches_git_as_an_option(cx: &mut TestAppContext) {
        let (repo_dir, repo, _head) = repository_with_one_commit(cx).await;

        let sha = Oid::from_bytes(OPTION_SHAPED_SHA_BYTES).unwrap();
        graph_shas(&repo, LogSource::Sha(sha)).await.ok();
        graph_shas(&repo, LogSource::Branch("--output=pwned_branch".into()))
            .await
            .ok();
        let (request_tx, _request_rx) = smol::channel::unbounded();
        repo.search_commits(
            LogSource::Branch("--output=pwned_search".into()),
            SearchCommitArgs {
                query: "Initial".into(),
                case_sensitive: false,
            },
            request_tx,
        )
        .await
        .ok();

        for written in ["pwned_sha_1", "pwned_branch", "pwned_search"] {
            assert!(
                !repo_dir.path().join(written).exists(),
                "git read the log source as `--output={written}` and wrote that file"
            );
        }
    }

    #[gpui::test]
    async fn test_search_commits_finds_a_match_on_a_branch(cx: &mut TestAppContext) {
        let (_repo_dir, repo, head) = repository_with_one_commit(cx).await;
        let (request_tx, request_rx) = smol::channel::unbounded();
        repo.search_commits(
            LogSource::Branch("HEAD".into()),
            SearchCommitArgs {
                query: "initial".into(),
                case_sensitive: false,
            },
            request_tx,
        )
        .await
        .unwrap();
        let mut found = Vec::new();
        while let Ok(sha) = request_rx.try_recv() {
            found.push(sha);
        }
        assert_eq!(found, vec![head]);
    }

    #[gpui::test]
    async fn test_build_command_untrusted_includes_both_safety_args(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let git = GitBinary::new(
            PathBuf::from("git"),
            dir.path().to_path_buf(),
            dir.path().join(".git"),
            cx.executor(),
            false,
        );
        let output = git
            .build_command(&["version"])
            .output()
            .await
            .expect("git version should succeed");
        assert!(output.status.success());

        let git = GitBinary::new(
            PathBuf::from("git"),
            dir.path().to_path_buf(),
            dir.path().join(".git"),
            cx.executor(),
            false,
        );
        let output = git
            .build_command(&["config", "--get", "core.fsmonitor"])
            .output()
            .await
            .expect("git config should run");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            stdout.trim(),
            "false",
            "fsmonitor should be disabled for untrusted repos"
        );

        git2::Repository::init(dir.path()).unwrap();
        let git = GitBinary::new(
            PathBuf::from("git"),
            dir.path().to_path_buf(),
            dir.path().join(".git"),
            cx.executor(),
            false,
        );
        let output = git
            .build_command(&["config", "--get", "core.hooksPath"])
            .output()
            .await
            .expect("git config should run");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            stdout.trim(),
            "/dev/null",
            "hooksPath should be /dev/null for untrusted repos"
        );
    }

    #[gpui::test]
    async fn test_build_command_trusted_only_disables_fsmonitor(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        git2::Repository::init(dir.path()).unwrap();

        let git = GitBinary::new(
            PathBuf::from("git"),
            dir.path().to_path_buf(),
            dir.path().join(".git"),
            cx.executor(),
            true,
        );
        let output = git
            .build_command(&["config", "--get", "core.fsmonitor"])
            .output()
            .await
            .expect("git config should run");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            stdout.trim(),
            "false",
            "fsmonitor should be disabled even for trusted repos"
        );

        let git = GitBinary::new(
            PathBuf::from("git"),
            dir.path().to_path_buf(),
            dir.path().join(".git"),
            cx.executor(),
            true,
        );
        let output = git
            .build_command(&["config", "--get", "core.hooksPath"])
            .output()
            .await
            .expect("git config should run");
        assert!(
            !output.status.success(),
            "hooksPath should NOT be overridden for trusted repos"
        );
    }

    #[gpui::test]
    async fn test_path_for_index_id_uses_real_git_directory(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let working_directory = PathBuf::from("/code/worktree");
        let git_directory = PathBuf::from("/code/repo/.git/modules/worktree");
        let git = GitBinary::new(
            PathBuf::from("git"),
            working_directory,
            git_directory.clone(),
            cx.executor(),
            false,
        );

        let path = git.path_for_index_id(Uuid::nil());

        assert_eq!(
            path,
            git_directory.join(format!("index-{}.tmp", Uuid::nil()))
        );
    }

    #[gpui::test]
    async fn test_checkpoint_basic(cx: &mut TestAppContext) {
        disable_git_global_config();

        cx.executor().allow_parking();

        let repo_dir = tempfile::tempdir().unwrap();

        git2::Repository::init(repo_dir.path()).unwrap();
        let file_path = repo_dir.path().join("file");
        smol::fs::write(&file_path, "initial").await.unwrap();

        let repo = RealGitRepository::new(
            &repo_dir.path().join(".git"),
            None,
            Some("git".into()),
            cx.executor(),
        )
        .unwrap();

        repo.stage_paths(vec![repo_path("file")], Arc::new(HashMap::default()))
            .await
            .unwrap();
        repo.commit(
            "Initial commit".into(),
            None,
            CommitOptions::default(),
            AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {}),
            Arc::new(checkpoint_author_envs()),
        )
        .await
        .unwrap();

        smol::fs::write(&file_path, "modified before checkpoint")
            .await
            .unwrap();
        smol::fs::write(repo_dir.path().join("new_file_before_checkpoint"), "1")
            .await
            .unwrap();
        let checkpoint = repo.checkpoint().await.unwrap();

        // Ensure the user can't see any branches after creating a checkpoint.
        assert_eq!(repo.branches().await.unwrap().len(), 1);

        smol::fs::write(&file_path, "modified after checkpoint")
            .await
            .unwrap();
        repo.stage_paths(vec![repo_path("file")], Arc::new(HashMap::default()))
            .await
            .unwrap();
        repo.commit(
            "Commit after checkpoint".into(),
            None,
            CommitOptions::default(),
            AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {}),
            Arc::new(checkpoint_author_envs()),
        )
        .await
        .unwrap();

        smol::fs::remove_file(repo_dir.path().join("new_file_before_checkpoint"))
            .await
            .unwrap();
        smol::fs::write(repo_dir.path().join("new_file_after_checkpoint"), "2")
            .await
            .unwrap();

        // Ensure checkpoint stays alive even after a Git GC.
        repo.gc().await.unwrap();
        repo.restore_checkpoint(checkpoint.clone()).await.unwrap();

        assert_eq!(
            smol::fs::read_to_string(&file_path).await.unwrap(),
            "modified before checkpoint"
        );
        assert_eq!(
            smol::fs::read_to_string(repo_dir.path().join("new_file_before_checkpoint"))
                .await
                .unwrap(),
            "1"
        );
        // See TODO above
        // assert_eq!(
        //     smol::fs::read_to_string(repo_dir.path().join("new_file_after_checkpoint"))
        //         .await
        //         .ok(),
        //     None
        // );
    }

    #[gpui::test]
    async fn test_checkpoint_empty_repo(cx: &mut TestAppContext) {
        disable_git_global_config();

        cx.executor().allow_parking();

        let repo_dir = tempfile::tempdir().unwrap();
        git2::Repository::init(repo_dir.path()).unwrap();
        let repo = RealGitRepository::new(
            &repo_dir.path().join(".git"),
            None,
            Some("git".into()),
            cx.executor(),
        )
        .unwrap();

        smol::fs::write(repo_dir.path().join("foo"), "foo")
            .await
            .unwrap();
        let checkpoint_sha = repo.checkpoint().await.unwrap();

        // Ensure the user can't see any branches after creating a checkpoint.
        assert_eq!(repo.branches().await.unwrap().len(), 1);

        smol::fs::write(repo_dir.path().join("foo"), "bar")
            .await
            .unwrap();
        smol::fs::write(repo_dir.path().join("baz"), "qux")
            .await
            .unwrap();
        repo.restore_checkpoint(checkpoint_sha).await.unwrap();
        assert_eq!(
            smol::fs::read_to_string(repo_dir.path().join("foo"))
                .await
                .unwrap(),
            "foo"
        );
        // See TODOs above
        // assert_eq!(
        //     smol::fs::read_to_string(repo_dir.path().join("baz"))
        //         .await
        //         .ok(),
        //     None
        // );
    }

    #[gpui::test]
    async fn test_compare_checkpoints(cx: &mut TestAppContext) {
        disable_git_global_config();

        cx.executor().allow_parking();

        let repo_dir = tempfile::tempdir().unwrap();
        git2::Repository::init(repo_dir.path()).unwrap();
        let repo = RealGitRepository::new(
            &repo_dir.path().join(".git"),
            None,
            Some("git".into()),
            cx.executor(),
        )
        .unwrap();

        smol::fs::write(repo_dir.path().join("file1"), "content1")
            .await
            .unwrap();
        let checkpoint1 = repo.checkpoint().await.unwrap();

        smol::fs::write(repo_dir.path().join("file2"), "content2")
            .await
            .unwrap();
        let checkpoint2 = repo.checkpoint().await.unwrap();

        assert!(
            !repo
                .compare_checkpoints(checkpoint1, checkpoint2.clone())
                .await
                .unwrap()
        );

        let checkpoint3 = repo.checkpoint().await.unwrap();
        assert!(
            repo.compare_checkpoints(checkpoint2, checkpoint3)
                .await
                .unwrap()
        );
    }

    #[gpui::test]
    async fn test_checkpoint_exclude_binary_files(cx: &mut TestAppContext) {
        disable_git_global_config();

        cx.executor().allow_parking();

        let repo_dir = tempfile::tempdir().unwrap();
        let text_path = repo_dir.path().join("main.rs");
        let bin_path = repo_dir.path().join("binary.o");

        git2::Repository::init(repo_dir.path()).unwrap();

        smol::fs::write(&text_path, "fn main() {}").await.unwrap();

        smol::fs::write(&bin_path, "some binary file here")
            .await
            .unwrap();

        let repo = RealGitRepository::new(
            &repo_dir.path().join(".git"),
            None,
            Some("git".into()),
            cx.executor(),
        )
        .unwrap();

        // initial commit
        repo.stage_paths(vec![repo_path("main.rs")], Arc::new(HashMap::default()))
            .await
            .unwrap();
        repo.commit(
            "Initial commit".into(),
            None,
            CommitOptions::default(),
            AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {}),
            Arc::new(checkpoint_author_envs()),
        )
        .await
        .unwrap();

        let checkpoint = repo.checkpoint().await.unwrap();

        smol::fs::write(&text_path, "fn main() { println!(\"Modified\"); }")
            .await
            .unwrap();
        smol::fs::write(&bin_path, "Modified binary file")
            .await
            .unwrap();

        repo.restore_checkpoint(checkpoint).await.unwrap();

        // Text files should be restored to checkpoint state,
        // but binaries should not (they aren't tracked)
        assert_eq!(
            smol::fs::read_to_string(&text_path).await.unwrap(),
            "fn main() {}"
        );

        assert_eq!(
            smol::fs::read_to_string(&bin_path).await.unwrap(),
            "Modified binary file"
        );
    }

    #[test]
    fn test_branches_parsing() {
        // suppress "help: octal escapes are not supported, `\0` is always null"
        #[allow(clippy::octal_escapes)]
        let input = "*\0060964da10574cd9bf06463a53bf6e0769c5c45e\0\0refs/heads/zed-patches\0refs/remotes/origin/zed-patches\0\01733187470\0John Doe\0generated protobuf\n";
        assert_eq!(
            parse_branch_input(input).unwrap(),
            vec![Branch {
                is_head: true,
                ref_name: "refs/heads/zed-patches".into(),
                upstream: Some(Upstream {
                    ref_name: "refs/remotes/origin/zed-patches".into(),
                    tracking: UpstreamTracking::Tracked(UpstreamTrackingStatus {
                        ahead: 0,
                        behind: 0
                    })
                }),
                most_recent_commit: Some(CommitSummary {
                    sha: "060964da10574cd9bf06463a53bf6e0769c5c45e".into(),
                    subject: "generated protobuf".into(),
                    commit_timestamp: 1733187470,
                    author_name: SharedString::new_static("John Doe"),
                    has_parent: false,
                })
            }]
        )
    }

    #[test]
    fn test_branches_parsing_containing_refs_with_missing_fields() {
        #[allow(clippy::octal_escapes)]
        let input = " \090012116c03db04344ab10d50348553aa94f1ea0\0refs/heads/broken\n \0eb0cae33272689bd11030822939dd2701c52f81e\0895951d681e5561478c0acdd6905e8aacdfd2249\0refs/heads/dev\0\0\01762948725\0Zed\0Add feature\n*\0895951d681e5561478c0acdd6905e8aacdfd2249\0\0refs/heads/main\0\0\01762948695\0Zed\0Initial commit\n";

        let branches = parse_branch_input(input).unwrap();
        assert_eq!(branches.len(), 2);
        assert_eq!(
            branches,
            vec![
                Branch {
                    is_head: false,
                    ref_name: "refs/heads/dev".into(),
                    upstream: None,
                    most_recent_commit: Some(CommitSummary {
                        sha: "eb0cae33272689bd11030822939dd2701c52f81e".into(),
                        subject: "Add feature".into(),
                        commit_timestamp: 1762948725,
                        author_name: SharedString::new_static("Zed"),
                        has_parent: true,
                    })
                },
                Branch {
                    is_head: true,
                    ref_name: "refs/heads/main".into(),
                    upstream: None,
                    most_recent_commit: Some(CommitSummary {
                        sha: "895951d681e5561478c0acdd6905e8aacdfd2249".into(),
                        subject: "Initial commit".into(),
                        commit_timestamp: 1762948695,
                        author_name: SharedString::new_static("Zed"),
                        has_parent: false,
                    })
                }
            ]
        )
    }

    #[test]
    fn test_upstream_branch_name() {
        let upstream = Upstream {
            ref_name: "refs/remotes/origin/feature/branch".into(),
            tracking: UpstreamTracking::Tracked(UpstreamTrackingStatus {
                ahead: 0,
                behind: 0,
            }),
        };
        assert_eq!(upstream.branch_name(), Some("feature/branch"));

        let upstream = Upstream {
            ref_name: "refs/remotes/upstream/main".into(),
            tracking: UpstreamTracking::Tracked(UpstreamTrackingStatus {
                ahead: 0,
                behind: 0,
            }),
        };
        assert_eq!(upstream.branch_name(), Some("main"));

        let upstream = Upstream {
            ref_name: "refs/heads/local".into(),
            tracking: UpstreamTracking::Tracked(UpstreamTrackingStatus {
                ahead: 0,
                behind: 0,
            }),
        };
        assert_eq!(upstream.branch_name(), None);

        // Test case where upstream branch name differs from what might be the local branch name
        let upstream = Upstream {
            ref_name: "refs/remotes/origin/feature/git-pull-request".into(),
            tracking: UpstreamTracking::Tracked(UpstreamTrackingStatus {
                ahead: 0,
                behind: 0,
            }),
        };
        assert_eq!(upstream.branch_name(), Some("feature/git-pull-request"));
    }

    #[test]
    fn test_parse_worktrees_from_str() {
        // Empty input
        let result = parse_worktrees_from_str("");
        assert!(result.is_empty());

        // Single worktree (main)
        let input = "worktree /home/user/project\nHEAD abc123def\nbranch refs/heads/main\n\n";
        let result = parse_worktrees_from_str(input);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].path, PathBuf::from("/home/user/project"));
        assert_eq!(result[0].sha.as_ref(), "abc123def");
        assert_eq!(result[0].ref_name, Some("refs/heads/main".into()));
        assert!(result[0].is_main);
        assert!(!result[0].is_bare);

        // Multiple worktrees
        let input = "worktree /home/user/project\nHEAD abc123\nbranch refs/heads/main\n\n\
                      worktree /home/user/project-wt\nHEAD def456\nbranch refs/heads/feature\n\n";
        let result = parse_worktrees_from_str(input);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].path, PathBuf::from("/home/user/project"));
        assert_eq!(result[0].ref_name, Some("refs/heads/main".into()));
        assert!(result[0].is_main);
        assert!(!result[0].is_bare);
        assert_eq!(result[1].path, PathBuf::from("/home/user/project-wt"));
        assert_eq!(result[1].ref_name, Some("refs/heads/feature".into()));
        assert!(!result[1].is_main);
        assert!(!result[1].is_bare);

        // Detached HEAD entry (included with ref_name: None)
        let input = "worktree /home/user/project\nHEAD abc123\nbranch refs/heads/main\n\n\
                      worktree /home/user/detached\nHEAD def456\ndetached\n\n";
        let result = parse_worktrees_from_str(input);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].path, PathBuf::from("/home/user/project"));
        assert_eq!(result[0].ref_name, Some("refs/heads/main".into()));
        assert!(result[0].is_main);
        assert_eq!(result[1].path, PathBuf::from("/home/user/detached"));
        assert_eq!(result[1].ref_name, None);
        assert_eq!(result[1].sha.as_ref(), "def456");
        assert!(!result[1].is_main);
        assert!(!result[1].is_bare);

        // Bare repo entry (included with ref_name: None)
        let input = "worktree /home/user/bare.git\nHEAD abc123\nbare\n\n\
                      worktree /home/user/project\nHEAD def456\nbranch refs/heads/main\n\n";
        let result = parse_worktrees_from_str(input);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].path, PathBuf::from("/home/user/bare.git"));
        assert_eq!(result[0].ref_name, None);
        assert!(result[0].is_main);
        assert!(result[0].is_bare);
        assert_eq!(result[1].path, PathBuf::from("/home/user/project"));
        assert_eq!(result[1].ref_name, Some("refs/heads/main".into()));
        assert!(!result[1].is_main);
        assert!(!result[1].is_bare);

        // Extra porcelain lines (locked, prunable) should be ignored
        let input = "worktree /home/user/project\nHEAD abc123\nbranch refs/heads/main\n\n\
                      worktree /home/user/locked-wt\nHEAD def456\nbranch refs/heads/locked-branch\nlocked\n\n\
                      worktree /home/user/prunable-wt\nHEAD 789aaa\nbranch refs/heads/prunable-branch\nprunable\n\n";
        let result = parse_worktrees_from_str(input);
        assert_eq!(result.len(), 3);
        assert_eq!(result[0].path, PathBuf::from("/home/user/project"));
        assert_eq!(result[0].ref_name, Some("refs/heads/main".into()));
        assert!(result[0].is_main);
        assert_eq!(result[1].path, PathBuf::from("/home/user/locked-wt"));
        assert_eq!(result[1].ref_name, Some("refs/heads/locked-branch".into()));
        assert!(!result[1].is_main);
        assert_eq!(result[2].path, PathBuf::from("/home/user/prunable-wt"));
        assert_eq!(
            result[2].ref_name,
            Some("refs/heads/prunable-branch".into())
        );
        assert!(!result[2].is_main);
        assert!(!result[0].is_prunable);
        assert!(!result[1].is_prunable);
        assert!(result[2].is_prunable);

        // Newer git appends the reason to the `prunable` line.
        let input = "worktree /home/user/gone\nHEAD 789aaa\nbranch refs/heads/gone\n\
                     prunable gitdir file points to non-existent location\n\n";
        let result = parse_worktrees_from_str(input);
        assert_eq!(result.len(), 1);
        assert!(result[0].is_prunable);

        // Leading/trailing whitespace on lines should be tolerated
        let input =
            "  worktree /home/user/project  \n  HEAD abc123  \n  branch refs/heads/main  \n\n";
        let result = parse_worktrees_from_str(input);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].path, PathBuf::from("/home/user/project"));
        assert_eq!(result[0].sha.as_ref(), "abc123");
        assert_eq!(result[0].ref_name, Some("refs/heads/main".into()));
        assert!(result[0].is_main);

        // Windows-style line endings should be handled
        let input = "worktree /home/user/project\r\nHEAD abc123\r\nbranch refs/heads/main\r\n\r\n";
        let result = parse_worktrees_from_str(input);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].path, PathBuf::from("/home/user/project"));
        assert_eq!(result[0].sha.as_ref(), "abc123");
        assert_eq!(result[0].ref_name, Some("refs/heads/main".into()));
        assert!(result[0].is_main);
    }

    #[gpui::test]
    async fn test_create_and_list_worktrees(cx: &mut TestAppContext) {
        disable_git_global_config();
        cx.executor().allow_parking();

        let temp_dir = tempfile::tempdir().unwrap();
        let repo_dir = temp_dir.path().join("repo");
        let worktrees_dir = temp_dir.path().join("worktrees");

        fs::create_dir_all(&repo_dir).unwrap();
        fs::create_dir_all(&worktrees_dir).unwrap();

        git2::Repository::init(&repo_dir).unwrap();

        let repo = RealGitRepository::new(
            &repo_dir.join(".git"),
            None,
            Some("git".into()),
            cx.executor(),
        )
        .unwrap();

        // Create an initial commit (required for worktrees)
        smol::fs::write(repo_dir.join("file.txt"), "content")
            .await
            .unwrap();
        repo.stage_paths(vec![repo_path("file.txt")], Arc::new(HashMap::default()))
            .await
            .unwrap();
        repo.commit(
            "Initial commit".into(),
            None,
            CommitOptions::default(),
            AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {}),
            Arc::new(checkpoint_author_envs()),
        )
        .await
        .unwrap();

        // List worktrees — should have just the main one
        let worktrees = repo.worktrees().await.unwrap();
        assert_eq!(worktrees.len(), 1);
        assert_eq!(
            worktrees[0].path.canonicalize().unwrap(),
            repo_dir.canonicalize().unwrap()
        );

        let worktree_path = worktrees_dir.join("some-worktree");

        // Create a new worktree
        repo.create_worktree(
            CreateWorktreeTarget::NewBranch {
                branch_name: "test-branch".to_string(),
                base_sha: Some("HEAD".to_string()),
            },
            worktree_path.clone(),
        )
        .await
        .unwrap();

        // List worktrees — should have two
        let worktrees = repo.worktrees().await.unwrap();
        assert_eq!(worktrees.len(), 2);

        let new_worktree = worktrees
            .iter()
            .find(|w| w.display_name() == "test-branch")
            .expect("should find worktree with test-branch");
        assert_eq!(
            new_worktree.path.canonicalize().unwrap(),
            worktree_path.canonicalize().unwrap(),
        );
    }

    /// A creation git refuses leaves nothing on disk. The parent of the
    /// worktree path is made before git runs, and a refusal -- here a branch
    /// name already taken -- used to leave it behind as an empty folder in the
    /// worktrees directory, named after a worktree that never existed.
    #[gpui::test]
    async fn test_failed_create_worktree_leaves_no_empty_directory(cx: &mut TestAppContext) {
        disable_git_global_config();
        cx.executor().allow_parking();

        let temp_dir = tempfile::tempdir().unwrap();
        let repo_dir = temp_dir.path().join("repo");
        let worktrees_dir = temp_dir.path().join("worktrees");
        git2::Repository::init(&repo_dir).unwrap();
        let repo = RealGitRepository::new(
            &repo_dir.join(".git"),
            None,
            Some("git".into()),
            cx.executor(),
        )
        .unwrap();
        smol::fs::write(repo_dir.join("file.txt"), "content")
            .await
            .unwrap();
        repo.stage_paths(vec![repo_path("file.txt")], Arc::new(HashMap::default()))
            .await
            .unwrap();
        repo.commit(
            "Initial commit".into(),
            None,
            CommitOptions::default(),
            AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {}),
            Arc::new(checkpoint_author_envs()),
        )
        .await
        .unwrap();
        repo.create_branch("taken".to_string(), None).await.unwrap();

        // Laid out the way the worktree service lays it out: the name is a
        // folder of its own, and the checkout sits inside it.
        let worktree_path = worktrees_dir.join("taken").join("repo");
        let result = repo
            .create_worktree(
                CreateWorktreeTarget::NewBranch {
                    branch_name: "taken".to_string(),
                    base_sha: Some("HEAD".to_string()),
                },
                worktree_path.clone(),
            )
            .await;

        assert!(
            result.is_err(),
            "git must refuse a branch that already exists"
        );
        assert!(
            !worktrees_dir.exists(),
            "a refused creation must not leave the folders it made for itself"
        );
    }

    /// A folder that is already gone does not stop the walk up: its parent
    /// may still be one the failed creation made, and empty.
    #[test]
    fn test_cleanup_walks_past_a_folder_already_gone() {
        let temp_dir = tempfile::tempdir().unwrap();
        let outer = temp_dir.path().join("outer");
        let inner = outer.join("inner");
        std::fs::create_dir_all(&inner).unwrap();

        remove_empty_directories(&[inner.join("gone"), inner.clone(), outer.clone()]);

        assert!(!outer.exists(), "the empty folders above are removed too");
    }

    /// Only what the failed creation made is taken away: a worktrees folder
    /// that was already there, with something in it, stays exactly as it was.
    #[gpui::test]
    async fn test_failed_create_worktree_keeps_directories_it_did_not_make(
        cx: &mut TestAppContext,
    ) {
        disable_git_global_config();
        cx.executor().allow_parking();

        let temp_dir = tempfile::tempdir().unwrap();
        let repo_dir = temp_dir.path().join("repo");
        let worktrees_dir = temp_dir.path().join("worktrees");
        std::fs::create_dir_all(worktrees_dir.join("other")).unwrap();
        git2::Repository::init(&repo_dir).unwrap();
        let repo = RealGitRepository::new(
            &repo_dir.join(".git"),
            None,
            Some("git".into()),
            cx.executor(),
        )
        .unwrap();

        // No commit yet, so `HEAD` names nothing and git refuses.
        let result = repo
            .create_worktree(
                CreateWorktreeTarget::NewBranch {
                    branch_name: "feature".to_string(),
                    base_sha: Some("HEAD".to_string()),
                },
                worktrees_dir.join("feature").join("repo"),
            )
            .await;

        assert!(result.is_err());
        assert!(!worktrees_dir.join("feature").exists());
        assert!(
            worktrees_dir.join("other").is_dir(),
            "a folder this creation did not make must survive it"
        );
    }

    #[gpui::test]
    #[allow(clippy::disallowed_methods, reason = "a test may block")]
    async fn test_push_settings_and_the_committed_diff(cx: &mut TestAppContext) {
        disable_git_global_config();
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().expect("a temporary directory");
        let git = |args: &[&str]| {
            let status = util::command::new_std_command("git")
                .current_dir(directory.path())
                .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
                .args(args)
                .status()
                .expect("git runs");
            assert!(status.success(), "git {args:?}");
        };
        let write = |text: &str| {
            std::fs::write(directory.path().join("file"), text).expect("it is written")
        };
        git(&["init", "-q", "-b", "main"]);
        write("first\n");
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "first"]);
        git(&["checkout", "-q", "-b", "fix"]);
        write("committed\n");
        git(&["commit", "-q", "-a", "-m", "second"]);
        write("not committed\n");

        let repository = RealGitRepository::new(
            &directory.path().join(".git"),
            None,
            Some("git".into()),
            cx.executor(),
        )
        .expect("a repository");
        let diff = repository
            .diff(DiffType::MergeBase {
                base_ref: "main".into(),
            })
            .await
            .expect("a diff");
        assert!(diff.contains("+committed") && !diff.contains("not committed"));

        let settings = async || {
            repository
                .push_settings("fix".to_string(), "origin".to_string())
                .await
                .expect("they are read")
        };
        assert_eq!(settings().await, PushSettings::default());
        git(&["config", "remote.pushDefault", "fork"]);
        git(&["remote", "add", "origin", "https://github.com/octo/repo"]);
        git(&["config", "remote.origin.pushurl", "git@github.com:me/repo"]);
        assert_eq!(
            settings().await,
            PushSettings {
                remote: Some("fork".to_string()),
                urls: vec!["git@github.com:me/repo".to_string()],
                push_ref: None,
            }
        );
        git(&["config", "branch.fix.pushRemote", "mine"]);
        assert_eq!(settings().await.remote.as_deref(), Some("mine"));
    }

    #[gpui::test]
    async fn test_remove_worktree(cx: &mut TestAppContext) {
        disable_git_global_config();
        cx.executor().allow_parking();

        let temp_dir = tempfile::tempdir().unwrap();
        let repo_dir = temp_dir.path().join("repo");
        let worktrees_dir = temp_dir.path().join("worktrees");
        git2::Repository::init(&repo_dir).unwrap();

        let repo = RealGitRepository::new(
            &repo_dir.join(".git"),
            None,
            Some("git".into()),
            cx.executor(),
        )
        .unwrap();

        // Create an initial commit
        smol::fs::write(repo_dir.join("file.txt"), "content")
            .await
            .unwrap();
        repo.stage_paths(vec![repo_path("file.txt")], Arc::new(HashMap::default()))
            .await
            .unwrap();
        repo.commit(
            "Initial commit".into(),
            None,
            CommitOptions::default(),
            AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {}),
            Arc::new(checkpoint_author_envs()),
        )
        .await
        .unwrap();

        // Create a worktree
        let worktree_path = worktrees_dir.join("worktree-to-remove");
        repo.create_worktree(
            CreateWorktreeTarget::NewBranch {
                branch_name: "to-remove".to_string(),
                base_sha: Some("HEAD".to_string()),
            },
            worktree_path.clone(),
        )
        .await
        .unwrap();

        // Remove the worktree
        repo.remove_worktree(worktree_path.clone(), false)
            .await
            .unwrap();

        // Verify the directory is removed
        let worktrees = repo.worktrees().await.unwrap();
        assert_eq!(worktrees.len(), 1);
        assert!(
            worktrees.iter().all(|w| w.display_name() != "to-remove"),
            "removed worktree should not appear in list"
        );
        assert!(!worktree_path.exists());

        // Create a worktree
        let worktree_path = worktrees_dir.join("dirty-wt");
        repo.create_worktree(
            CreateWorktreeTarget::NewBranch {
                branch_name: "dirty-wt".to_string(),
                base_sha: Some("HEAD".to_string()),
            },
            worktree_path.clone(),
        )
        .await
        .unwrap();

        assert!(worktree_path.exists());

        // Add uncommitted changes in the worktree
        smol::fs::write(worktree_path.join("dirty-file.txt"), "uncommitted")
            .await
            .unwrap();

        // Non-force removal should fail with dirty worktree
        let result = repo.remove_worktree(worktree_path.clone(), false).await;
        assert!(
            result.is_err(),
            "non-force removal of dirty worktree should fail"
        );

        // Force removal should succeed
        repo.remove_worktree(worktree_path.clone(), true)
            .await
            .unwrap();

        let worktrees = repo.worktrees().await.unwrap();
        assert_eq!(worktrees.len(), 1);
        assert!(!worktree_path.exists());
    }

    #[gpui::test]
    async fn test_rename_worktree(cx: &mut TestAppContext) {
        disable_git_global_config();
        cx.executor().allow_parking();

        let temp_dir = tempfile::tempdir().unwrap();
        let repo_dir = temp_dir.path().join("repo");
        let worktrees_dir = temp_dir.path().join("worktrees");

        git2::Repository::init(&repo_dir).unwrap();

        let repo = RealGitRepository::new(
            &repo_dir.join(".git"),
            None,
            Some("git".into()),
            cx.executor(),
        )
        .unwrap();

        // Create an initial commit
        smol::fs::write(repo_dir.join("file.txt"), "content")
            .await
            .unwrap();
        repo.stage_paths(vec![repo_path("file.txt")], Arc::new(HashMap::default()))
            .await
            .unwrap();
        repo.commit(
            "Initial commit".into(),
            None,
            CommitOptions::default(),
            AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {}),
            Arc::new(checkpoint_author_envs()),
        )
        .await
        .unwrap();

        // Create a worktree
        let old_path = worktrees_dir.join("old-worktree-name");
        repo.create_worktree(
            CreateWorktreeTarget::NewBranch {
                branch_name: "old-name".to_string(),
                base_sha: Some("HEAD".to_string()),
            },
            old_path.clone(),
        )
        .await
        .unwrap();

        assert!(old_path.exists());

        // Move the worktree to a new path
        let new_path = worktrees_dir.join("new-worktree-name");
        repo.rename_worktree(old_path.clone(), new_path.clone())
            .await
            .unwrap();

        // Verify the old path is gone and new path exists
        assert!(!old_path.exists());
        assert!(new_path.exists());

        // Verify it shows up in worktree list at the new path
        let worktrees = repo.worktrees().await.unwrap();
        assert_eq!(worktrees.len(), 2);
        let moved_worktree = worktrees
            .iter()
            .find(|w| w.display_name() == "old-name")
            .expect("should find worktree by branch name");
        assert_eq!(
            moved_worktree.path.canonicalize().unwrap(),
            new_path.canonicalize().unwrap()
        );
    }

    #[test]
    fn test_original_repo_path_from_common_dir() {
        // Normal repo: common_dir is <work_dir>/.git
        assert_eq!(
            original_repo_path_from_common_dir(Path::new("/code/zed5/.git")),
            Some(PathBuf::from("/code/zed5"))
        );

        // Worktree: common_dir is the main repo's .git
        // (same result — that's the point, it always traces back to the original)
        assert_eq!(
            original_repo_path_from_common_dir(Path::new("/code/zed5/.git")),
            Some(PathBuf::from("/code/zed5"))
        );

        // Bare repo: no .git suffix, returns None (no working-tree root)
        assert_eq!(
            original_repo_path_from_common_dir(Path::new("/code/zed5.git")),
            None
        );

        // Root-level .git directory
        assert_eq!(
            original_repo_path_from_common_dir(Path::new("/.git")),
            Some(PathBuf::from("/"))
        );
    }

    impl RealGitRepository {
        /// Force a Git garbage collection on the repository.
        fn gc(&self) -> BoxFuture<'_, Result<()>> {
            let working_directory = self.working_directory();
            let git_directory = self.path();
            let git_binary_path = self.any_git_binary_path.clone();
            let executor = self.executor.clone();
            self.executor
                .spawn(async move {
                    let git_binary_path = git_binary_path.clone();
                    let working_directory = working_directory?;
                    let git = GitBinary::new(
                        git_binary_path,
                        working_directory,
                        git_directory,
                        executor,
                        true,
                    );
                    git.run(&["gc", "--prune"]).await?;
                    Ok(())
                })
                .boxed()
        }
    }
}
