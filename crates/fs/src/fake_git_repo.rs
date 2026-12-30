use std::path::Path;

use crate::{FakeFs, FakeFsEntry, Fs, RemoveOptions, RenameOptions};
use anyhow::{Context as _, Result, bail};
use collections::{HashMap, HashSet};
use futures::future::{self, BoxFuture, join_all};
use git::repository::GitCommitTemplate;
use git::worktree_files::{CarriedFiles, SkipReason, SkippedPath};
use git::{
    Oid, RunHook,
    blame::Blame,
    repository::{
        AskPassDelegate, Branch, CommitDataReader, CommitDetails, CommitOptions,
        CreateWorktreeTarget, EMPTY_TREE_OID, FetchOptions, FileBytes, FileVersion,
        GRAPH_CHUNK_SIZE, GitOperation, GitRepository, GitRepositoryCheckpoint, GraphCommitData,
        InitialGraphCommitData, LogOrder, LogSource, OperationOutcome, OperationStep, PushOptions,
        PushSettings, RefEdit, Remote, RepoPath, ResetMode, SearchCommitArgs, Worktree,
    },
    stash::GitStash,
    status::{
        DiffTreeType, FileStatus, GitStatus, StatusCode, TrackedStatus, TreeDiff, TreeDiffStatus,
        UnmergedStatus,
    },
};
use gpui::{AsyncApp, BackgroundExecutor, SharedString, Task};
use ignore::gitignore::GitignoreBuilder;
use parking_lot::Mutex;
use rope::Rope;
use smol::{channel::Sender, future::FutureExt as _};
use std::{path::PathBuf, sync::Arc, sync::atomic::AtomicBool};
use text::LineEnding;
use util::{paths::PathStyle, rel_path::RelPath};

#[derive(Clone)]
pub struct FakeGitRepository {
    pub(crate) fs: Arc<FakeFs>,
    pub(crate) checkpoints: Arc<Mutex<HashMap<Oid, FakeFsEntry>>>,
    pub(crate) executor: BackgroundExecutor,
    pub(crate) dot_git_path: PathBuf,
    pub(crate) repository_dir_path: PathBuf,
    pub(crate) common_dir_path: PathBuf,
    pub(crate) is_trusted: Arc<AtomicBool>,
}

#[derive(Debug, Clone)]
pub struct FakeCommitSnapshot {
    pub head_contents: HashMap<RepoPath, String>,
    pub index_contents: HashMap<RepoPath, String>,
    pub sha: String,
}

#[derive(Debug, Clone)]
pub struct FakeGitRepositoryState {
    pub commit_history: Vec<FakeCommitSnapshot>,
    pub event_emitter: smol::channel::Sender<PathBuf>,
    pub unmerged_paths: HashMap<RepoPath, UnmergedStatus>,
    pub head_contents: HashMap<RepoPath, String>,
    pub index_contents: HashMap<RepoPath, String>,
    // everything in commit contents is in oids
    pub merge_base_contents: HashMap<RepoPath, Oid>,
    pub oids: HashMap<Oid, String>,
    pub blames: HashMap<RepoPath, Blame>,
    pub current_branch_name: Option<String>,
    pub branches: HashSet<String>,
    /// List of remotes, keys are names and values are URLs
    pub remotes: HashMap<String, String>,
    /// What each remote holds, by remote name then ref name, for a fetch
    /// of one refspec to copy from.
    pub remote_refs: HashMap<String, HashMap<String, String>>,
    pub simulated_index_write_error_message: Option<String>,
    pub simulated_create_worktree_error: Option<String>,
    pub simulated_push_error: Option<String>,
    pub simulated_commit_error: Option<String>,
    pub push_settings: PushSettings,
    /// Which worktrees ignored files were asked to be brought to, and with
    /// what shared directories.
    pub carried_ignored_files: Vec<(PathBuf, Vec<String>)>,
    /// What bringing them there leaves out, as too large.
    pub simulated_ignored_files_left_out: Vec<String>,
    /// Fails the graph's log after it has streamed `graph_commits`, as a log that dies partway does.
    pub simulated_graph_error: Option<String>,
    /// Fails opening a commit data reader, as a repository git cannot read does.
    pub simulated_commit_data_error: Option<String>,
    /// How many graph logs have been started.
    pub graph_fetch_count: usize,
    /// Makes a scoped diff never finish, as a repository on a stalled disk would.
    pub simulated_scoped_diff_hangs: bool,
    /// Makes `create_branch` start from HEAD whatever base it is given, as a
    /// host older than the base field does.
    pub simulated_create_branch_drops_base: bool,
    pub refs: HashMap<String, String>,
    /// The bytes of files, keyed by `<revision>:<path>` or by object id.
    pub file_versions: HashMap<String, Vec<u8>>,
    /// The worktrees made with only some folders, and which.
    pub sparse_worktrees: Vec<(PathBuf, Vec<String>)>,
    pub graph_commits: Vec<Arc<InitialGraphCommitData>>,
    pub graph_commit_details: HashMap<Oid, GraphCommitData>,
    pub stash_entries: GitStash,
    /// What each stash entry took out of the working tree, by the entry's oid:
    /// the file's content, or `None` for a file that was deleted. Entries a
    /// test put in `stash_entries` by hand have nothing here, and pop as empty.
    pub stashed_files: HashMap<Oid, Vec<(RepoPath, Option<String>)>>,
    /// What each stash entry took out of the index, by the entry's oid, as
    /// `stashed_files` does for the working tree.
    pub stashed_index: HashMap<Oid, Vec<(RepoPath, Option<String>)>>,
    /// Makes the next stash apply fail on these paths with git's conflict
    /// output, leaving the entry in the stash.
    pub simulated_stash_apply_conflicts: Vec<RepoPath>,
    /// Counts stashes made, so each gets an oid of its own.
    pub stash_serial: u64,
    /// What `recent_commit_subjects` answers, newest first.
    pub recent_commit_subjects: Vec<String>,
    /// The remote ref each local branch tracks, by branch name, and how far
    /// apart the two are.
    pub upstreams: HashMap<String, (String, git::repository::UpstreamTrackingStatus)>,
    /// The merge, rebase, cherry-pick or revert that is paused.
    pub operation: Option<GitOperation>,
    /// The commands run on paused operations and on commits, oldest first.
    pub operation_commands: Vec<String>,
    /// Makes the next cherry-pick or revert stop on these paths.
    pub simulated_operation_conflicts: Vec<RepoPath>,
    /// Makes operation steps, cherry-picks, reverts and checkouts of a commit
    /// fail with this as git's output.
    pub simulated_operation_error: Option<String>,
    /// What a checkout of a commit would leave behind on a detached HEAD.
    pub commits_left_behind: usize,
    /// Git's reasons to refuse the removal of a worktree, by its path.
    pub worktree_removal_refusals: HashMap<PathBuf, String>,
    /// Fails the check for such reasons, as a host that does not know it does.
    pub simulated_removal_check_error: Option<String>,
}

impl FakeGitRepositoryState {
    pub fn new(event_emitter: smol::channel::Sender<PathBuf>) -> Self {
        FakeGitRepositoryState {
            event_emitter,
            head_contents: Default::default(),
            index_contents: Default::default(),
            unmerged_paths: Default::default(),
            blames: Default::default(),
            current_branch_name: Default::default(),
            branches: Default::default(),
            simulated_index_write_error_message: Default::default(),
            simulated_create_worktree_error: Default::default(),
            simulated_push_error: None,
            simulated_commit_error: None,
            push_settings: PushSettings::default(),
            carried_ignored_files: Vec::new(),
            simulated_ignored_files_left_out: Vec::new(),
            simulated_graph_error: None,
            simulated_commit_data_error: None,
            graph_fetch_count: 0,
            simulated_scoped_diff_hangs: false,
            simulated_create_branch_drops_base: false,
            refs: HashMap::from_iter([("HEAD".into(), "abc".into())]),
            merge_base_contents: Default::default(),
            oids: Default::default(),
            remotes: HashMap::default(),
            remote_refs: HashMap::default(),
            upstreams: HashMap::default(),
            file_versions: Default::default(),
            sparse_worktrees: Vec::new(),
            graph_commits: Vec::new(),
            graph_commit_details: HashMap::default(),
            commit_history: Vec::new(),
            stash_entries: Default::default(),
            stashed_files: Default::default(),
            stashed_index: Default::default(),
            simulated_stash_apply_conflicts: Vec::new(),
            stash_serial: 0,
            recent_commit_subjects: Vec::new(),
            operation: None,
            operation_commands: Vec::new(),
            simulated_operation_conflicts: Vec::new(),
            simulated_operation_error: None,
            commits_left_behind: 0,
            worktree_removal_refusals: HashMap::default(),
            simulated_removal_check_error: None,
        }
    }

    /// Records `command`, which fails when a test asked for that.
    fn run_operation_command(&mut self, command: String) -> Result<()> {
        self.operation_commands.push(command);
        if let Some(error) = &self.simulated_operation_error {
            bail!("{error}");
        }
        Ok(())
    }

    fn apply_commit(&mut self, operation: GitOperation, commit: Oid) -> Result<OperationOutcome> {
        if let Some(paused) = self.operation {
            bail!(
                "A {} is already in progress. Continue or abort it first.",
                paused.command()
            );
        }
        self.run_operation_command(format!("{} {commit}", operation.command()))?;
        let conflicts = std::mem::take(&mut self.simulated_operation_conflicts);
        if conflicts.is_empty() {
            return Ok(OperationOutcome::Finished);
        }
        self.operation = Some(operation);
        for path in conflicts {
            self.unmerged_paths.insert(
                path,
                UnmergedStatus {
                    first_head: git::status::UnmergedStatusCode::Updated,
                    second_head: git::status::UnmergedStatusCode::Updated,
                },
            );
        }
        Ok(OperationOutcome::StoppedOnConflicts)
    }
}

impl FakeGitRepository {
    /// Writes `files` into the working tree, removing those given as `None`.
    async fn write_working_files(
        &self,
        workdir: &Path,
        files: Vec<(RepoPath, Option<String>)>,
    ) -> Result<()> {
        for (path, content) in files {
            let abs_path = workdir.join(path.as_std_path());
            match content {
                Some(content) => self.fs.insert_file(abs_path, content.into_bytes()).await,
                None => {
                    self.fs
                        .remove_file(
                            &abs_path,
                            RemoveOptions {
                                ignore_if_not_exists: true,
                                ..Default::default()
                            },
                        )
                        .await?
                }
            }
        }
        Ok(())
    }

    fn with_state_async<F, T>(&self, write: bool, f: F) -> BoxFuture<'static, Result<T>>
    where
        F: 'static + Send + FnOnce(&mut FakeGitRepositoryState) -> Result<T>,
        T: Send,
    {
        let fs = self.fs.clone();
        let executor = self.executor.clone();
        let dot_git_path = self.dot_git_path.clone();
        async move {
            executor.simulate_random_delay().await;
            fs.with_git_state(&dot_git_path, write, f)?
        }
        .boxed()
    }

    fn edit_ref(&self, edit: RefEdit) -> BoxFuture<'_, Result<()>> {
        self.with_state_async(true, move |state| {
            match edit {
                RefEdit::Update {
                    ref_name,
                    commit,
                    expected_old,
                } => {
                    if let Some(expected_old) = expected_old {
                        // As Git reads it, zeros alone stand for "no ref of that name".
                        let holds = if expected_old.bytes().all(|byte| byte == b'0') {
                            !state.refs.contains_key(&ref_name)
                        } else {
                            state.refs.get(&ref_name) == Some(&expected_old)
                        };
                        if !holds {
                            bail!("cannot lock ref '{ref_name}': is not '{expected_old}'");
                        }
                    }
                    state.refs.insert(ref_name, commit);
                }
                RefEdit::Delete { ref_name } => {
                    state.refs.remove(&ref_name);
                }
            }
            Ok(())
        })
    }

    /// Scans `.git/worktrees/*/gitdir` to find the admin entry directory for a
    /// worktree at the given checkout path. Used when the working tree directory
    /// has already been deleted and we can't read its `.git` pointer file.
    async fn find_worktree_entry_dir_by_path(&self, path: &Path) -> Option<PathBuf> {
        use futures::StreamExt;

        let worktrees_dir = self.common_dir_path.join("worktrees");
        let mut entries = self.fs.read_dir(&worktrees_dir).await.ok()?;
        while let Some(Ok(entry_path)) = entries.next().await {
            if let Ok(gitdir_content) = self.fs.load(&entry_path.join("gitdir")).await {
                let worktree_path = PathBuf::from(gitdir_content.trim())
                    .parent()
                    .map(PathBuf::from)
                    .unwrap_or_default();
                if worktree_path == path {
                    return Some(entry_path);
                }
            }
        }
        None
    }
}

impl GitRepository for FakeGitRepository {
    fn reload_index(&self) {}

    fn load_index_text(&self, path: RepoPath) -> BoxFuture<'_, Option<String>> {
        let fut = self.with_state_async(false, move |state| {
            state
                .index_contents
                .get(&path)
                .context("not present in index")
                .cloned()
        });
        self.executor.spawn(async move { fut.await.ok() }).boxed()
    }

    fn load_committed_text(&self, path: RepoPath) -> BoxFuture<'_, Option<String>> {
        let fut = self.with_state_async(false, move |state| {
            state
                .head_contents
                .get(&path)
                .context("not present in HEAD")
                .cloned()
        });
        self.executor.spawn(async move { fut.await.ok() }).boxed()
    }

    fn load_commit_template(&self) -> BoxFuture<'_, Result<Option<GitCommitTemplate>>> {
        async { Ok(None) }.boxed()
    }

    fn load_blob_content(&self, oid: git::Oid) -> BoxFuture<'_, Result<String>> {
        self.with_state_async(false, move |state| {
            state.oids.get(&oid).cloned().context("oid does not exist")
        })
        .boxed()
    }

    fn load_commit(
        &self,
        _commit: String,
        _cx: AsyncApp,
    ) -> BoxFuture<'_, Result<git::repository::CommitDiff>> {
        // The fake's commits carry no files, and views that show one still ask.
        async { Ok(git::repository::CommitDiff { files: Vec::new() }) }.boxed()
    }

    fn set_index_text(
        &self,
        path: RepoPath,
        content: Option<String>,
        _env: Arc<HashMap<String, String>>,
        _is_executable: bool,
    ) -> BoxFuture<'_, anyhow::Result<()>> {
        self.with_state_async(true, move |state| {
            if let Some(message) = &state.simulated_index_write_error_message {
                anyhow::bail!("{message}");
            } else if let Some(content) = content {
                state.index_contents.insert(path, content);
            } else {
                state.index_contents.remove(&path);
            }
            Ok(())
        })
    }

    fn remote_url(&self, name: &str) -> BoxFuture<'_, Option<String>> {
        let name = name.to_string();
        let fut = self.with_state_async(false, move |state| {
            state
                .remotes
                .get(&name)
                .context("remote not found")
                .cloned()
        });
        async move { fut.await.ok() }.boxed()
    }

    fn diff_tree(&self, request: DiffTreeType) -> BoxFuture<'_, Result<TreeDiff>> {
        let mut entries = HashMap::default();
        let lists_every_file = request.base().as_ref() == EMPTY_TREE_OID;
        self.with_state_async(false, move |state| {
            if lists_every_file {
                for path in state.head_contents.keys() {
                    entries.insert(path.clone(), TreeDiffStatus::Added);
                }
                return Ok(TreeDiff { entries });
            }
            for (path, content) in &state.head_contents {
                let status = if let Some((oid, original)) = state
                    .merge_base_contents
                    .get(path)
                    .map(|oid| (oid, &state.oids[oid]))
                {
                    if original == content {
                        continue;
                    }
                    TreeDiffStatus::Modified { old: *oid }
                } else {
                    TreeDiffStatus::Added
                };
                entries.insert(path.clone(), status);
            }
            for (path, oid) in &state.merge_base_contents {
                if !entries.contains_key(path) {
                    entries.insert(path.clone(), TreeDiffStatus::Deleted { old: *oid });
                }
            }
            Ok(TreeDiff { entries })
        })
        .boxed()
    }

    fn revparse_batch(&self, revs: Vec<String>) -> BoxFuture<'_, Result<Vec<Option<String>>>> {
        self.with_state_async(false, |state| {
            Ok(revs
                .into_iter()
                .map(|rev| state.refs.get(&rev).cloned())
                .collect())
        })
    }

    /// A ref the fake knows answers with its commit, as `git show` would;
    /// anything else is taken to be a commit already.
    fn recent_commit_subjects(&self, count: usize) -> BoxFuture<'_, Result<Vec<String>>> {
        let subjects = self.fs.with_git_state(&self.dot_git_path, false, |state| {
            state
                .recent_commit_subjects
                .iter()
                .take(count)
                .cloned()
                .collect()
        });
        future::ready(subjects).boxed()
    }

    fn show(&self, commit: String) -> BoxFuture<'_, Result<CommitDetails>> {
        // Answered at once, without the simulated delay the other calls take:
        // `show` runs while a repository loads, and a delay here reorders what
        // every test that opens one sees.
        let known = self.fs.with_git_state(&self.dot_git_path, false, |state| {
            // `<name>^{commit}` asks whether there is such a commit, so only a
            // name the repository holds answers.
            let Some(name) = commit.strip_suffix("^{commit}") else {
                return Ok(state.refs.get(&commit).cloned());
            };
            let full_names = [
                name.to_string(),
                format!("refs/heads/{name}"),
                format!("refs/remotes/{name}"),
                format!("refs/tags/{name}"),
            ];
            if let Some(sha) = full_names.iter().find_map(|name| state.refs.get(name)) {
                return Ok(Some(sha.clone()));
            }
            let branch = name.strip_prefix("refs/heads/").unwrap_or(name);
            if name == "HEAD" || state.branches.contains(branch) {
                return Ok(Some("fake-sha".to_string()));
            }
            Err(anyhow::anyhow!("unknown revision {name}"))
        });
        async move {
            let sha = known??.unwrap_or(commit);
            Ok(CommitDetails {
                sha: sha.into(),
                message: "initial commit".into(),
                ..Default::default()
            })
        }
        .boxed()
    }

    fn operation_in_progress(&self) -> BoxFuture<'_, Result<Option<GitOperation>>> {
        self.with_state_async(false, |state| Ok(state.operation))
    }

    fn step_operation(
        &self,
        operation: GitOperation,
        step: OperationStep,
        _env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.with_state_async(true, move |state| {
            if state.operation != Some(operation) {
                bail!(
                    "This checkout is no longer in the middle of a {}.",
                    operation.command()
                );
            }
            if step == OperationStep::Skip && !operation.can_skip() {
                bail!("A merge has no commit to skip.");
            }
            state.run_operation_command(format!("{} {}", operation.command(), step.flag()))?;
            if step == OperationStep::Continue && !state.unmerged_paths.is_empty() {
                bail!("you must resolve all merge conflicts first");
            }
            state.operation = None;
            state.unmerged_paths.clear();
            Ok(OperationOutcome::Finished)
        })
    }

    fn cherry_pick(
        &self,
        commit: Oid,
        _env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.with_state_async(true, move |state| {
            state.apply_commit(GitOperation::CherryPick, commit)
        })
    }

    fn revert(
        &self,
        commit: Oid,
        _env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<OperationOutcome>> {
        self.with_state_async(true, move |state| {
            state.apply_commit(GitOperation::Revert, commit)
        })
    }

    fn commits_left_behind(&self, _target: Oid) -> BoxFuture<'_, Result<usize>> {
        self.with_state_async(false, |state| {
            Ok(match state.current_branch_name {
                Some(_) => 0,
                None => state.commits_left_behind,
            })
        })
    }

    fn checkout_commit(
        &self,
        commit: Oid,
        _env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        self.with_state_async(true, move |state| {
            if let Some(paused) = state.operation {
                bail!(
                    "A {} is already in progress. Continue or abort it first.",
                    paused.command()
                );
            }
            state.run_operation_command(format!("checkout --detach {commit}"))?;
            state.current_branch_name = None;
            state.refs.insert("HEAD".into(), commit.to_string());
            Ok(())
        })
    }

    fn reset(
        &self,
        commit: String,
        mode: ResetMode,
        _env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        self.with_state_async(true, move |state| {
            let pop_count = if commit == "HEAD~" || commit == "HEAD^" {
                1
            } else if let Some(suffix) = commit.strip_prefix("HEAD~") {
                suffix
                    .parse::<usize>()
                    .with_context(|| format!("Invalid HEAD~ offset: {commit}"))?
            } else {
                match state
                    .commit_history
                    .iter()
                    .rposition(|entry| entry.sha == commit)
                {
                    Some(index) => state.commit_history.len() - index,
                    None => anyhow::bail!("Unknown commit ref: {commit}"),
                }
            };

            if pop_count == 0 || pop_count > state.commit_history.len() {
                anyhow::bail!(
                    "Cannot reset {pop_count} commit(s): only {} in history",
                    state.commit_history.len()
                );
            }

            let target_index = state.commit_history.len() - pop_count;
            let snapshot = state.commit_history[target_index].clone();
            state.commit_history.truncate(target_index);

            match mode {
                ResetMode::Soft => {
                    state.head_contents = snapshot.head_contents;
                }
                ResetMode::Mixed => {
                    state.head_contents = snapshot.head_contents;
                    state.index_contents = state.head_contents.clone();
                }
            }

            state.refs.insert("HEAD".into(), snapshot.sha);
            Ok(())
        })
    }

    fn checkout_files(
        &self,
        commit: String,
        paths: Vec<RepoPath>,
        _env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            anyhow::ensure!(
                commit == "HEAD",
                "the fake repository only keeps HEAD contents, cannot check out {commit}"
            );
            let restored = self
                .with_state_async(true, move |state| {
                    let mut restored = Vec::with_capacity(paths.len());
                    for path in paths {
                        let content = state
                            .head_contents
                            .get(&path)
                            .with_context(|| {
                                format!("pathspec '{}' is not in HEAD", path.as_unix_str())
                            })?
                            .clone();
                        state.index_contents.insert(path.clone(), content.clone());
                        restored.push((path, content));
                    }
                    Ok(restored)
                })
                .await?;
            let workdir = self
                .dot_git_path
                .parent()
                .context("the .git path has no parent")?
                .to_path_buf();
            for (path, content) in restored {
                self.fs
                    .insert_file(workdir.join(path.as_std_path()), content.into_bytes())
                    .await;
            }
            Ok(())
        })
    }

    fn path(&self) -> PathBuf {
        self.repository_dir_path.clone()
    }

    fn main_repository_path(&self) -> PathBuf {
        self.common_dir_path.clone()
    }

    fn merge_message(&self) -> BoxFuture<'_, Option<String>> {
        async move { None }.boxed()
    }

    fn status(&self, path_prefixes: &[RepoPath]) -> Task<Result<GitStatus>> {
        let workdir_path = self.dot_git_path.parent().unwrap();

        // Load gitignores
        let ignores = workdir_path
            .ancestors()
            .filter_map(|dir| {
                let ignore_path = dir.join(".gitignore");
                let content = self.fs.read_file_sync(ignore_path).ok()?;
                let content = String::from_utf8(content).ok()?;
                let mut builder = GitignoreBuilder::new(dir);
                for line in content.lines() {
                    builder.add_line(Some(dir.into()), line).ok()?;
                }
                builder.build().ok()
            })
            .collect::<Vec<_>>();

        // Load working copy files.
        let git_files: HashMap<RepoPath, (String, bool)> = self
            .fs
            .files()
            .iter()
            .filter_map(|path| {
                // TODO better simulate git status output in the case of submodules and worktrees
                let repo_path = crate::fake_relative_path(path, workdir_path)?;
                let mut is_ignored = repo_path.starts_with(".git");
                // Matched under the work directory, which is where the ignore
                // files were rooted; `path` may carry a drive they lack.
                let ignore_path = workdir_path.join(&repo_path);
                for ignore in &ignores {
                    match ignore.matched_path_or_any_parents(&ignore_path, false) {
                        ignore::Match::None => {}
                        ignore::Match::Ignore(_) => is_ignored = true,
                        ignore::Match::Whitelist(_) => break,
                    }
                }
                let content = self
                    .fs
                    .read_file_sync(path)
                    .ok()
                    .map(|content| String::from_utf8(content).unwrap())?;
                let repo_path = RelPath::new(&repo_path, PathStyle::local()).ok()?;
                Some((RepoPath::from_rel_path(&repo_path), (content, is_ignored)))
            })
            .collect();

        let result = self.fs.with_git_state(&self.dot_git_path, false, |state| {
            let mut entries = Vec::new();
            let paths = state
                .head_contents
                .keys()
                .chain(state.index_contents.keys())
                .chain(git_files.keys())
                .collect::<HashSet<_>>();
            for path in paths {
                if !path_prefixes.iter().any(|prefix| path.starts_with(prefix)) {
                    continue;
                }

                let head = state.head_contents.get(path);
                let index = state.index_contents.get(path);
                let unmerged = state.unmerged_paths.get(path);
                let fs = git_files.get(path);
                let status = match (unmerged, head, index, fs) {
                    (Some(unmerged), _, _, _) => FileStatus::Unmerged(*unmerged),
                    (_, Some(head), Some(index), Some((fs, _))) => {
                        FileStatus::Tracked(TrackedStatus {
                            index_status: if head == index {
                                StatusCode::Unmodified
                            } else {
                                StatusCode::Modified
                            },
                            worktree_status: if fs == index {
                                StatusCode::Unmodified
                            } else {
                                StatusCode::Modified
                            },
                        })
                    }
                    (_, Some(head), Some(index), None) => FileStatus::Tracked(TrackedStatus {
                        index_status: if head == index {
                            StatusCode::Unmodified
                        } else {
                            StatusCode::Modified
                        },
                        worktree_status: StatusCode::Deleted,
                    }),
                    (_, Some(_), None, Some(_)) => FileStatus::Tracked(TrackedStatus {
                        index_status: StatusCode::Deleted,
                        worktree_status: StatusCode::Added,
                    }),
                    (_, Some(_), None, None) => FileStatus::Tracked(TrackedStatus {
                        index_status: StatusCode::Deleted,
                        worktree_status: StatusCode::Deleted,
                    }),
                    (_, None, Some(index), Some((fs, _))) => FileStatus::Tracked(TrackedStatus {
                        index_status: StatusCode::Added,
                        worktree_status: if fs == index {
                            StatusCode::Unmodified
                        } else {
                            StatusCode::Modified
                        },
                    }),
                    (_, None, Some(_), None) => FileStatus::Tracked(TrackedStatus {
                        index_status: StatusCode::Added,
                        worktree_status: StatusCode::Deleted,
                    }),
                    (_, None, None, Some((_, is_ignored))) => {
                        if *is_ignored {
                            continue;
                        }
                        FileStatus::Untracked
                    }
                    (_, None, None, None) => {
                        unreachable!();
                    }
                };
                if status
                    != FileStatus::Tracked(TrackedStatus {
                        index_status: StatusCode::Unmodified,
                        worktree_status: StatusCode::Unmodified,
                    })
                {
                    entries.push((path.clone(), status));
                }
            }
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            anyhow::Ok(GitStatus {
                entries: entries.into(),
            })
        });
        Task::ready(match result {
            Ok(result) => result,
            Err(e) => Err(e),
        })
    }

    fn stash_entries(&self) -> BoxFuture<'_, Result<git::stash::GitStash>> {
        self.with_state_async(false, |state| Ok(state.stash_entries.clone()))
    }

    /// The fake repository has no tag store: tests that care about tags drive
    /// them through the panel's own fixtures, and an empty list is the honest
    /// answer for a repository nobody gave tags to.
    fn tags(&self) -> BoxFuture<'_, Result<Vec<git::repository::Tag>>> {
        let tags = self.fs.with_git_state(&self.dot_git_path, false, |state| {
            let mut tags: Vec<_> = state
                .refs
                .iter()
                .filter_map(|(name, sha)| {
                    Some(git::repository::Tag {
                        name: name.strip_prefix("refs/tags/")?.to_string().into(),
                        sha: sha.clone().into(),
                        is_annotated: false,
                        message: None,
                    })
                })
                .collect();
            tags.sort_by(|a, b| a.name.cmp(&b.name));
            tags
        });
        async move { tags }.boxed()
    }

    fn checkout_tag(&self, _name: String) -> BoxFuture<'_, Result<()>> {
        async move { Ok(()) }.boxed()
    }

    fn branches(&self) -> BoxFuture<'_, Result<Vec<Branch>>> {
        self.with_state_async(false, move |state| {
            let current_branch = &state.current_branch_name;
            let mut branches = state
                .branches
                .iter()
                .map(|branch_name| {
                    let ref_name = if branch_name.starts_with("refs/") {
                        branch_name.clone()
                    } else if branch_name.contains('/') {
                        format!("refs/remotes/{branch_name}")
                    } else {
                        format!("refs/heads/{branch_name}")
                    };
                    // A ref with a commit in `refs` reports it, as a fetched
                    // remote-tracking branch does.
                    let most_recent_commit =
                        state
                            .refs
                            .get(&ref_name)
                            .map(|sha| git::repository::CommitSummary {
                                sha: sha.clone().into(),
                                subject: Default::default(),
                                commit_timestamp: 0,
                                author_name: Default::default(),
                                has_parent: true,
                            });
                    let upstream = state
                        .upstreams
                        .get(branch_name)
                        .map(|(remote_ref, status)| git::repository::Upstream {
                            ref_name: remote_ref.clone().into(),
                            tracking: (*status).into(),
                        });
                    Branch {
                        is_head: Some(branch_name) == current_branch.as_ref(),
                        ref_name: ref_name.into(),
                        most_recent_commit,
                        upstream,
                    }
                })
                .collect::<Vec<_>>();
            // compute snapshot expects these to be sorted by ref_name
            // because that's what git itself does
            branches.sort_by(|a, b| a.ref_name.cmp(&b.ref_name));
            Ok(branches)
        })
    }

    fn worktrees(&self) -> BoxFuture<'_, Result<Vec<Worktree>>> {
        let fs = self.fs.clone();
        let common_dir_path = self.common_dir_path.clone();
        let executor = self.executor.clone();

        async move {
            executor.simulate_random_delay().await;

            let (main_worktree, refs) = fs.with_git_state(&common_dir_path, false, |state| {
                let work_dir = common_dir_path
                    .parent()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| common_dir_path.clone());
                let head_sha = state
                    .refs
                    .get("HEAD")
                    .cloned()
                    .unwrap_or_else(|| "0000000".to_string());
                let branch_ref = state
                    .current_branch_name
                    .as_ref()
                    .map(|name| format!("refs/heads/{name}"))
                    .unwrap_or_else(|| "refs/heads/main".to_string());
                let main_wt = Worktree {
                    path: work_dir,
                    ref_name: Some(branch_ref.into()),
                    sha: head_sha.into(),
                    is_main: true,
                    is_bare: false,
                    is_prunable: false,
                };
                (main_wt, state.refs.clone())
            })?;

            let mut all = vec![main_worktree];

            let worktrees_dir = common_dir_path.join("worktrees");
            if let Ok(mut entries) = fs.read_dir(&worktrees_dir).await {
                use futures::StreamExt;
                while let Some(Ok(entry_path)) = entries.next().await {
                    let head_content = match fs.load(&entry_path.join("HEAD")).await {
                        Ok(content) => content,
                        Err(_) => continue,
                    };
                    let gitdir_content = match fs.load(&entry_path.join("gitdir")).await {
                        Ok(content) => content,
                        Err(_) => continue,
                    };

                    let ref_name = head_content
                        .strip_prefix("ref: ")
                        .map(|s| s.trim().to_string());
                    let sha = ref_name
                        .as_ref()
                        .and_then(|r| refs.get(r))
                        .cloned()
                        .unwrap_or_else(|| head_content.trim().to_string());

                    let worktree_path = PathBuf::from(gitdir_content.trim())
                        .parent()
                        .map(PathBuf::from)
                        .unwrap_or_default();

                    // Real git marks an entry prunable when its checkout directory is gone.
                    let is_prunable = !fs.is_dir(&worktree_path).await;
                    all.push(Worktree {
                        path: worktree_path,
                        ref_name: ref_name.map(Into::into),
                        sha: sha.into(),
                        is_main: false,
                        is_bare: false,
                        is_prunable,
                    });
                }
            }

            Ok(all)
        }
        .boxed()
    }

    fn carry_ignored_files(
        &self,
        _main: PathBuf,
        worktree: PathBuf,
        shared: Vec<String>,
    ) -> BoxFuture<'_, Result<CarriedFiles>> {
        self.with_state_async(false, move |state| {
            state.carried_ignored_files.push((worktree, shared));
            let skipped = state.simulated_ignored_files_left_out.iter();
            Ok(CarriedFiles {
                skipped: skipped
                    .map(|path| SkippedPath {
                        path: path.clone(),
                        reason: SkipReason::TooLarge,
                    })
                    .collect(),
                ..CarriedFiles::default()
            })
        })
    }

    fn create_worktree(
        &self,
        target: CreateWorktreeTarget,
        path: PathBuf,
    ) -> BoxFuture<'_, Result<()>> {
        let fs = self.fs.clone();
        let executor = self.executor.clone();
        let dot_git_path = self.dot_git_path.clone();
        let common_dir_path = self.common_dir_path.clone();
        async move {
            executor.simulate_random_delay().await;

            let branch_name = target.branch_name().map(ToOwned::to_owned);
            let create_branch_ref = matches!(target, CreateWorktreeTarget::NewBranch { .. });

            // Check for simulated error and validate branch state before any side effects.
            fs.with_git_state(&dot_git_path, false, {
                let branch_name = branch_name.clone();
                move |state| {
                    if let Some(message) = &state.simulated_create_worktree_error {
                        anyhow::bail!("{message}");
                    }

                    match (create_branch_ref, branch_name.as_ref()) {
                        (true, Some(branch_name)) => {
                            if state.branches.contains(branch_name) {
                                bail!("a branch named '{}' already exists", branch_name);
                            }
                        }
                        (false, Some(branch_name)) => {
                            if !state.branches.contains(branch_name) {
                                bail!("no branch named '{}' exists", branch_name);
                            }
                        }
                        (false, None) => {}
                        (true, None) => bail!("branch name is required to create a branch"),
                    }

                    Ok(())
                }
            })??;

            let (branch_name, sha, create_branch_ref) = match target {
                CreateWorktreeTarget::ExistingBranch { branch_name } => {
                    let ref_name = format!("refs/heads/{branch_name}");
                    let sha = fs.with_git_state(&dot_git_path, false, {
                        move |state| {
                            Ok::<_, anyhow::Error>(
                                state
                                    .refs
                                    .get(&ref_name)
                                    .cloned()
                                    .unwrap_or_else(|| "fake-sha".to_string()),
                            )
                        }
                    })??;
                    (Some(branch_name), sha, false)
                }
                CreateWorktreeTarget::NewBranch {
                    branch_name,
                    base_sha: start_point,
                } => (
                    Some(branch_name),
                    start_point.unwrap_or_else(|| "fake-sha".to_string()),
                    true,
                ),
                CreateWorktreeTarget::Detached {
                    base_sha: start_point,
                } => (
                    None,
                    start_point.unwrap_or_else(|| "fake-sha".to_string()),
                    false,
                ),
            };

            // Create the worktree checkout directory.
            fs.create_dir(&path).await?;

            // Create .git/worktrees/<name>/ directory with HEAD, commondir, gitdir.
            let worktree_entry_name = branch_name.as_deref().unwrap_or_else(|| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("detached")
            });
            let worktrees_entry_dir = common_dir_path.join("worktrees").join(worktree_entry_name);
            fs.create_dir(&worktrees_entry_dir).await?;

            let head_content = if let Some(ref branch_name) = branch_name {
                let ref_name = format!("refs/heads/{branch_name}");
                format!("ref: {ref_name}")
            } else {
                sha.clone()
            };
            fs.write_file_internal(
                worktrees_entry_dir.join("HEAD"),
                head_content.into_bytes(),
                false,
            )?;
            fs.write_file_internal(
                worktrees_entry_dir.join("commondir"),
                common_dir_path.to_string_lossy().into_owned().into_bytes(),
                false,
            )?;
            let worktree_dot_git = path.join(".git");
            fs.write_file_internal(
                worktrees_entry_dir.join("gitdir"),
                worktree_dot_git.to_string_lossy().into_owned().into_bytes(),
                false,
            )?;

            // Create .git file in the worktree checkout.
            fs.write_file_internal(
                &worktree_dot_git,
                format!("gitdir: {}", worktrees_entry_dir.display()).into_bytes(),
                false,
            )?;

            // Update git state for newly created branches.
            if create_branch_ref {
                fs.with_git_state(&dot_git_path, true, {
                    let branch_name = branch_name.clone();
                    let sha = sha.clone();
                    move |state| {
                        if let Some(branch_name) = branch_name {
                            let ref_name = format!("refs/heads/{branch_name}");
                            state.refs.insert(ref_name, sha);
                            state.branches.insert(branch_name);
                        }
                        Ok::<(), anyhow::Error>(())
                    }
                })??;
            }

            Ok(())
        }
        .boxed()
    }

    fn create_sparse_worktree(
        &self,
        target: CreateWorktreeTarget,
        path: PathBuf,
        directories: Vec<String>,
    ) -> BoxFuture<'_, Result<()>> {
        let made = self.create_worktree(target, path.clone());
        async move {
            made.await?;
            self.fs
                .with_git_state(&self.dot_git_path, false, move |state| {
                    state.sparse_worktrees.push((path, directories));
                })
        }
        .boxed()
    }

    fn load_file_bytes(
        &self,
        path: RepoPath,
        version: FileVersion,
        limit: u64,
    ) -> BoxFuture<'_, Result<Option<FileBytes>>> {
        async move {
            let content = match version {
                FileVersion::Worktree => {
                    let work_directory = self
                        .dot_git_path
                        .parent()
                        .context("a repository without a working directory")?;
                    let file = work_directory.join(path.as_std_path());
                    self.fs.load_bytes(&file).await.ok()
                }
                FileVersion::Revision(revision) => {
                    self.fs.with_git_state(&self.dot_git_path, false, |state| {
                        let spec = format!("{revision}:{}", path.as_unix_str());
                        state.file_versions.get(&spec).cloned().or_else(|| {
                            let head = state.head_contents.get(&path)?;
                            (revision == "HEAD").then(|| head.clone().into_bytes())
                        })
                    })?
                }
                FileVersion::Object(oid) => {
                    self.fs.with_git_state(&self.dot_git_path, false, |state| {
                        state
                            .file_versions
                            .get(&oid.to_string())
                            .cloned()
                            .or_else(|| state.oids.get(&oid).map(|text| text.clone().into_bytes()))
                    })?
                }
            };
            Ok(content.map(|content| {
                let size = content.len() as u64;
                FileBytes {
                    size,
                    content: (size <= limit).then_some(content),
                }
            }))
        }
        .boxed()
    }

    fn check_worktree_removal(&self, path: PathBuf) -> BoxFuture<'_, Result<Option<String>>> {
        self.with_state_async(false, move |state| {
            if let Some(error) = &state.simulated_removal_check_error {
                bail!("{error}");
            }
            Ok(state.worktree_removal_refusals.get(&path).cloned())
        })
    }

    fn remove_worktree(&self, path: PathBuf, force: bool) -> BoxFuture<'_, Result<()>> {
        let fs = self.fs.clone();
        let executor = self.executor.clone();
        let common_dir_path = self.common_dir_path.clone();
        async move {
            executor.simulate_random_delay().await;

            if !force {
                let refusal = fs.with_git_state(&self.dot_git_path, false, |state| {
                    state.worktree_removal_refusals.get(&path).cloned()
                })?;
                anyhow::ensure!(refusal.is_none(), "{}", refusal.unwrap_or_default());
            }

            // Try to read the worktree's .git file to find its entry
            // directory. If the working tree is already gone (e.g. the
            // caller deleted it before asking git to clean up), fall back
            // to scanning `.git/worktrees/*/gitdir` for a matching path,
            // mirroring real git's behavior with `--force`.
            let dot_git_file = path.join(".git");
            let worktree_entry_dir = if let Ok(content) = fs.load(&dot_git_file).await {
                let gitdir = content
                    .strip_prefix("gitdir:")
                    .context("invalid .git file in worktree")?
                    .trim();
                PathBuf::from(gitdir)
            } else {
                self.find_worktree_entry_dir_by_path(&path)
                    .await
                    .with_context(|| format!("no worktree found at path: {}", path.display()))?
            };

            // Remove the worktree checkout directory if it still exists.
            fs.remove_dir(
                &path,
                RemoveOptions {
                    recursive: true,
                    ignore_if_not_exists: true,
                },
            )
            .await?;

            // Remove the .git/worktrees/<name>/ directory.
            fs.remove_dir(
                &worktree_entry_dir,
                RemoveOptions {
                    recursive: true,
                    ignore_if_not_exists: false,
                },
            )
            .await?;

            // Emit a git event on the main .git directory so the scanner
            // notices the change.
            fs.with_git_state(&common_dir_path, true, |_| {})?;

            Ok(())
        }
        .boxed()
    }

    fn rename_worktree(&self, old_path: PathBuf, new_path: PathBuf) -> BoxFuture<'_, Result<()>> {
        let fs = self.fs.clone();
        let executor = self.executor.clone();
        let common_dir_path = self.common_dir_path.clone();
        async move {
            executor.simulate_random_delay().await;

            // Read the worktree's .git file to find its entry directory.
            let dot_git_file = old_path.join(".git");
            let content = fs
                .load(&dot_git_file)
                .await
                .with_context(|| format!("no worktree found at path: {}", old_path.display()))?;
            let gitdir = content
                .strip_prefix("gitdir:")
                .context("invalid .git file in worktree")?
                .trim();
            let worktree_entry_dir = PathBuf::from(gitdir);

            // Move the worktree checkout directory.
            fs.rename(
                &old_path,
                &new_path,
                RenameOptions {
                    overwrite: false,
                    ignore_if_exists: false,
                    create_parents: true,
                },
            )
            .await?;

            // Update the gitdir file in .git/worktrees/<name>/ to point to the
            // new location.
            let new_dot_git = new_path.join(".git");
            fs.write_file_internal(
                worktree_entry_dir.join("gitdir"),
                new_dot_git.to_string_lossy().into_owned().into_bytes(),
                false,
            )?;

            // Update the .git file in the moved worktree checkout.
            fs.write_file_internal(
                &new_dot_git,
                format!("gitdir: {}", worktree_entry_dir.display()).into_bytes(),
                false,
            )?;

            // Emit a git event on the main .git directory so the scanner
            // notices the change.
            fs.with_git_state(&common_dir_path, true, |_| {})?;

            Ok(())
        }
        .boxed()
    }

    fn checkout_branch_in_worktree(
        &self,
        _branch_name: String,
        _worktree_path: PathBuf,
        _create: bool,
    ) -> BoxFuture<'_, Result<()>> {
        async { Ok(()) }.boxed()
    }

    fn change_branch(&self, name: String) -> BoxFuture<'_, Result<()>> {
        self.with_state_async(true, |state| {
            state.current_branch_name = Some(name);
            Ok(())
        })
    }

    /// As `git switch -c`: the new branch is checked out.
    fn create_branch(
        &self,
        name: String,
        base_branch: Option<String>,
    ) -> BoxFuture<'_, Result<()>> {
        self.with_state_async(true, move |state| {
            if let Some((remote, _)) = name.split_once('/')
                && !state.remotes.contains_key(remote)
            {
                state.remotes.insert(remote.to_owned(), "".to_owned());
            }
            let base_branch = base_branch.filter(|_| !state.simulated_create_branch_drops_base);
            // As git does: a base must name something, and no base means
            // HEAD. A base known only as a branch name has no commit here.
            let commit = match base_branch {
                None => state.refs.get("HEAD").cloned(),
                Some(base) => match state.refs.get(&base) {
                    Some(commit) => Some(commit.clone()),
                    None => {
                        let branch = base.strip_prefix("refs/heads/").unwrap_or(&base);
                        if !state.branches.contains(branch) {
                            bail!("invalid reference: {base}");
                        }
                        None
                    }
                },
            };
            if let Some(commit) = commit {
                state.refs.insert(format!("refs/heads/{name}"), commit);
            }
            state.branches.insert(name.clone());
            state.current_branch_name = Some(name);
            Ok(())
        })
    }

    fn create_tracking_branch(
        &self,
        name: String,
        base_branch: String,
    ) -> BoxFuture<'_, Result<()>> {
        async move {
            self.create_branch(name.clone(), Some(base_branch.clone()))
                .await?;
            self.with_state_async(true, move |state| {
                let in_step = git::repository::UpstreamTrackingStatus {
                    ahead: 0,
                    behind: 0,
                };
                state.upstreams.insert(name, (base_branch, in_step));
                Ok(())
            })
            .await
        }
        .boxed()
    }

    fn rename_branch(&self, branch: String, new_name: String) -> BoxFuture<'_, Result<()>> {
        self.with_state_async(true, move |state| {
            if !state.branches.remove(&branch) {
                bail!("no such branch: {branch}");
            }
            state.branches.insert(new_name.clone());
            if state.current_branch_name == Some(branch) {
                state.current_branch_name = Some(new_name);
            }
            Ok(())
        })
    }

    /// As git: the branch checked out cannot be deleted.
    fn delete_branch(&self, _is_remote: bool, name: String) -> BoxFuture<'_, Result<()>> {
        self.with_state_async(true, move |state| {
            if state.current_branch_name.as_deref() == Some(name.as_str()) {
                bail!("cannot delete branch '{name}' checked out");
            }
            if !state.branches.remove(&name) {
                bail!("no such branch: {name}");
            }
            state.refs.remove(&format!("refs/heads/{name}"));
            Ok(())
        })
    }

    fn blame(
        &self,
        path: RepoPath,
        _content: Rope,
        _line_ending: LineEnding,
    ) -> BoxFuture<'_, Result<git::blame::Blame>> {
        self.with_state_async(false, move |state| {
            state
                .blames
                .get(&path)
                .with_context(|| format!("failed to get blame for {:?}", path))
                .cloned()
        })
    }

    fn file_history(&self, path: RepoPath) -> BoxFuture<'_, Result<git::repository::FileHistory>> {
        self.file_history_paginated(path, 0, None)
    }

    fn file_history_paginated(
        &self,
        path: RepoPath,
        _skip: usize,
        _limit: Option<usize>,
    ) -> BoxFuture<'_, Result<git::repository::FileHistory>> {
        async move {
            Ok(git::repository::FileHistory {
                entries: Vec::new(),
                path,
            })
        }
        .boxed()
    }

    fn stage_paths(
        &self,
        paths: Vec<RepoPath>,
        _env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let contents = paths
                .into_iter()
                .map(|path| {
                    let abs_path = self
                        .dot_git_path
                        .parent()
                        .unwrap()
                        .join(&path.as_std_path());
                    Box::pin(async move { (path.clone(), self.fs.load(&abs_path).await.ok()) })
                })
                .collect::<Vec<_>>();
            let contents = join_all(contents).await;
            self.with_state_async(true, move |state| {
                for (path, content) in contents {
                    if let Some(content) = content {
                        state.index_contents.insert(path, content);
                    } else {
                        state.index_contents.remove(&path);
                    }
                }
                Ok(())
            })
            .await
        })
    }

    fn unstage_paths(
        &self,
        paths: Vec<RepoPath>,
        _env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        self.with_state_async(true, move |state| {
            for path in paths {
                match state.head_contents.get(&path) {
                    Some(content) => state.index_contents.insert(path, content.clone()),
                    None => state.index_contents.remove(&path),
                };
            }
            Ok(())
        })
    }

    /// As `git stash push --include-untracked [-m <message>] -- <paths>`: the
    /// paths' working tree and index contents go into a new `stash@{0}`, and
    /// the paths go back to what HEAD has -- or away, for a file HEAD does
    /// not have.
    fn stash_paths(
        &self,
        paths: Vec<RepoPath>,
        message: Option<String>,
        _env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            anyhow::ensure!(!paths.is_empty(), "No local changes to save");
            let workdir = self
                .dot_git_path
                .parent()
                .context("the .git path has no parent")?
                .to_path_buf();
            let mut saved = Vec::with_capacity(paths.len());
            for path in &paths {
                let content = self.fs.load(&workdir.join(path.as_std_path())).await.ok();
                saved.push((path.clone(), content));
            }
            let restored = self
                .with_state_async(true, move |state| {
                    // As git: paths that match HEAD leave nothing to save, and
                    // the push succeeds without making an entry.
                    let changed = saved
                        .iter()
                        .any(|(path, content)| content.as_ref() != state.head_contents.get(path));
                    if !changed {
                        return Ok(Vec::new());
                    }
                    state.stash_serial += 1;
                    let mut bytes = [0u8; 20];
                    bytes[12..].copy_from_slice(&state.stash_serial.to_be_bytes());
                    let oid = Oid::from_bytes(&bytes)?;
                    let branch = state.current_branch_name.clone();
                    // As `git stash list` reads back: a message given with
                    // `-m` is listed after the branch, as it was written.
                    let message = message.unwrap_or_else(|| {
                        format!("WIP on {}", branch.as_deref().unwrap_or("(no branch)"))
                    });
                    let entry = git::stash::StashEntry {
                        index: 0,
                        oid,
                        message,
                        branch,
                        timestamp: 0,
                    };
                    let entries = std::iter::once(entry)
                        .chain(
                            state
                                .stash_entries
                                .entries
                                .iter()
                                .cloned()
                                .map(|mut entry| {
                                    entry.index += 1;
                                    entry
                                }),
                        )
                        .collect::<Vec<_>>();
                    state.stash_entries = GitStash {
                        entries: entries.into(),
                    };
                    state.stashed_files.insert(oid, saved);
                    let staged = paths
                        .iter()
                        .map(|path| (path.clone(), state.index_contents.get(path).cloned()))
                        .collect();
                    state.stashed_index.insert(oid, staged);
                    let mut restored = Vec::with_capacity(paths.len());
                    for path in paths {
                        let content = state.head_contents.get(&path).cloned();
                        match &content {
                            Some(content) => {
                                state.index_contents.insert(path.clone(), content.clone());
                            }
                            None => {
                                state.index_contents.remove(&path);
                            }
                        }
                        restored.push((path, content));
                    }
                    Ok(restored)
                })
                .await?;
            self.write_working_files(&workdir, restored).await
        })
    }

    /// As `git stash pop`: the entry's files come back into the working tree
    /// and the entry goes.
    fn stash_pop(
        &self,
        index: Option<usize>,
        _env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let workdir = self
                .dot_git_path
                .parent()
                .context("the .git path has no parent")?
                .to_path_buf();
            let index = index.unwrap_or(0);
            let files = self
                .with_state_async(true, move |state| {
                    let entry = state
                        .stash_entries
                        .entries
                        .iter()
                        .find(|entry| entry.index == index)
                        .cloned()
                        .with_context(|| format!("stash@{{{index}}} does not exist"))?;
                    let entries = state
                        .stash_entries
                        .entries
                        .iter()
                        .filter(|other| other.index != index)
                        .cloned()
                        .map(|mut other| {
                            if other.index > index {
                                other.index -= 1;
                            }
                            other
                        })
                        .collect::<Vec<_>>();
                    state.stash_entries = GitStash {
                        entries: entries.into(),
                    };
                    state.stashed_index.remove(&entry.oid);
                    Ok(state.stashed_files.remove(&entry.oid).unwrap_or_default())
                })
                .await?;
            self.write_working_files(&workdir, files).await
        })
    }

    /// As `git stash apply --index`: the entry's files and staged contents
    /// come back, and the entry stays.
    fn stash_apply_restoring_index(
        &self,
        index: usize,
        _env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let workdir = self
                .dot_git_path
                .parent()
                .context("the .git path has no parent")?
                .to_path_buf();
            let files = self
                .with_state_async(true, move |state| {
                    let entry = state
                        .stash_entries
                        .entries
                        .iter()
                        .find(|entry| entry.index == index)
                        .cloned()
                        .with_context(|| format!("stash@{{{index}}} does not exist"))?;
                    let conflicts = std::mem::take(&mut state.simulated_stash_apply_conflicts);
                    if !conflicts.is_empty() {
                        let lines = conflicts
                            .iter()
                            .map(|path| {
                                format!(
                                    "CONFLICT (content): Merge conflict in {}",
                                    path.as_unix_str()
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        bail!("Failed to apply stash:\n{lines}");
                    }
                    for (path, content) in state
                        .stashed_index
                        .get(&entry.oid)
                        .cloned()
                        .unwrap_or_default()
                    {
                        match content {
                            Some(content) => {
                                state.index_contents.insert(path, content);
                            }
                            None => {
                                state.index_contents.remove(&path);
                            }
                        }
                    }
                    Ok(state
                        .stashed_files
                        .get(&entry.oid)
                        .cloned()
                        .unwrap_or_default())
                })
                .await?;
            self.write_working_files(&workdir, files).await
        })
    }

    fn stash_apply(
        &self,
        _index: Option<usize>,
        _env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        unimplemented!()
    }

    fn stash_drop(
        &self,
        index: Option<usize>,
        _env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        self.with_state_async(true, move |state| {
            let index = index.unwrap_or(0);
            let entry = state
                .stash_entries
                .entries
                .iter()
                .find(|entry| entry.index == index)
                .cloned()
                .with_context(|| format!("stash@{{{index}}} does not exist"))?;
            let entries = state
                .stash_entries
                .entries
                .iter()
                .filter(|other| other.index != index)
                .cloned()
                .map(|mut other| {
                    if other.index > index {
                        other.index -= 1;
                    }
                    other
                })
                .collect::<Vec<_>>();
            state.stash_entries = GitStash {
                entries: entries.into(),
            };
            state.stashed_files.remove(&entry.oid);
            state.stashed_index.remove(&entry.oid);
            Ok(())
        })
    }

    fn commit(
        &self,
        _message: gpui::SharedString,
        _name_and_email: Option<(gpui::SharedString, gpui::SharedString)>,
        options: CommitOptions,
        _askpass: AskPassDelegate,
        _env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        self.with_state_async(true, move |state| {
            if let Some(message) = &state.simulated_commit_error {
                anyhow::bail!("{message}");
            }
            if !options.allow_empty && !options.amend && state.index_contents == state.head_contents
            {
                anyhow::bail!("nothing to commit (use allow_empty to create an empty commit)");
            }

            let old_sha = state.refs.get("HEAD").cloned().unwrap_or_default();
            state.commit_history.push(FakeCommitSnapshot {
                head_contents: state.head_contents.clone(),
                index_contents: state.index_contents.clone(),
                sha: old_sha,
            });

            state.head_contents = state.index_contents.clone();

            let new_sha = format!("fake-commit-{}", state.commit_history.len());
            state.refs.insert("HEAD".into(), new_sha);

            Ok(())
        })
    }

    fn run_hook(
        &self,
        _hook: RunHook,
        _env: Arc<HashMap<String, String>>,
    ) -> BoxFuture<'_, Result<()>> {
        async { Ok(()) }.boxed()
    }

    fn push(
        &self,
        branch: String,
        remote_branch: String,
        remote: String,
        options: Option<PushOptions>,
        _askpass: AskPassDelegate,
        _env: Arc<HashMap<String, String>>,
        _cx: AsyncApp,
    ) -> BoxFuture<'_, Result<git::repository::RemoteCommandOutput>> {
        self.with_state_async(true, move |state| {
            if let Some(message) = &state.simulated_push_error {
                bail!("{message}");
            }
            if !state.remotes.contains_key(&remote) {
                bail!("'{remote}' does not appear to be a git repository");
            }
            let commit = state.refs.get("HEAD").cloned().unwrap_or_default();
            state
                .remote_refs
                .entry(remote.clone())
                .or_default()
                .insert(format!("refs/heads/{remote_branch}"), commit);
            let tracked = format!("refs/remotes/{remote}/{remote_branch}");
            let in_step = git::repository::UpstreamTrackingStatus {
                ahead: 0,
                behind: 0,
            };
            if matches!(options, Some(PushOptions::SetUpstream)) {
                state.upstreams.insert(branch, (tracked, in_step));
            } else if let Some((name, status)) = state.upstreams.get_mut(&branch)
                && *name == tracked
            {
                *status = in_step;
            }
            Ok(git::repository::RemoteCommandOutput::default())
        })
    }

    fn pull(
        &self,
        _branch: Option<String>,
        _remote: String,
        _rebase: bool,
        _askpass: AskPassDelegate,
        _env: Arc<HashMap<String, String>>,
        _cx: AsyncApp,
    ) -> BoxFuture<'_, Result<git::repository::RemoteCommandOutput>> {
        unimplemented!()
    }

    fn fetch(
        &self,
        fetch_options: FetchOptions,
        _askpass: AskPassDelegate,
        _env: Arc<HashMap<String, String>>,
        _cx: AsyncApp,
    ) -> BoxFuture<'_, Result<git::repository::RemoteCommandOutput>> {
        self.with_state_async(true, move |state| {
            fetch_options.validate()?;
            match &fetch_options {
                FetchOptions::All => {}
                FetchOptions::Remote(remote) => {
                    if !state.remotes.contains_key(remote.name.as_ref()) {
                        bail!("'{}' does not appear to be a git repository", remote.name);
                    }
                }
                FetchOptions::Refspec {
                    remote,
                    source,
                    destination,
                } => {
                    if !state.remotes.contains_key(remote.name.as_ref()) {
                        bail!("'{}' does not appear to be a git repository", remote.name);
                    }
                    let commit = state
                        .remote_refs
                        .get(remote.name.as_ref())
                        .and_then(|refs| refs.get(source.as_ref()))
                        .with_context(|| format!("couldn't find remote ref {source}"))?
                        .clone();
                    state.refs.insert(destination.to_string(), commit);
                }
            }
            Ok(git::repository::RemoteCommandOutput::default())
        })
    }

    fn get_all_remotes(&self) -> BoxFuture<'_, Result<Vec<Remote>>> {
        self.with_state_async(false, move |state| {
            let remotes = state
                .remotes
                .keys()
                .map(|r| Remote {
                    name: r.clone().into(),
                })
                .collect::<Vec<_>>();
            Ok(remotes)
        })
    }

    fn get_push_remote(&self, _branch: String) -> BoxFuture<'_, Result<Option<Remote>>> {
        self.with_state_async(false, |state| {
            Ok(state
                .push_settings
                .remote
                .clone()
                .map(|name| Remote { name: name.into() }))
        })
    }

    fn push_settings(
        &self,
        _branch: String,
        _remote: String,
    ) -> BoxFuture<'_, Result<PushSettings>> {
        self.with_state_async(false, |state| Ok(state.push_settings.clone()))
    }

    fn get_branch_remote(&self, _branch: String) -> BoxFuture<'_, Result<Option<Remote>>> {
        unimplemented!()
    }

    fn check_for_pushed_commit(&self) -> BoxFuture<'_, Result<Vec<gpui::SharedString>>> {
        future::ready(Ok(Vec::new())).boxed()
    }

    /// A diff of whole files: every line of the old side removed, every line of
    /// the new side added. Enough for a caller that reads which files changed and
    /// how, not for one that applies hunks.
    fn diff(&self, diff: git::repository::DiffType) -> BoxFuture<'_, Result<String>> {
        let worktree = match diff {
            git::repository::DiffType::HeadToIndex => None,
            git::repository::DiffType::HeadToWorktree => {
                let Some(workdir) = self.dot_git_path.parent() else {
                    return future::ready(Ok(String::new())).boxed();
                };
                let mut files = HashMap::default();
                for (path, content) in self.fs.files_with_contents(workdir) {
                    let Some(relative) = crate::fake_relative_path(&path, workdir) else {
                        continue;
                    };
                    if relative.starts_with(".git") {
                        continue;
                    }
                    let Ok(relative) = RelPath::new(&relative, util::paths::PathStyle::local())
                    else {
                        continue;
                    };
                    files.insert(
                        RepoPath::from_rel_path(&relative),
                        String::from_utf8_lossy(&content).into_owned(),
                    );
                }
                Some(files)
            }
            git::repository::DiffType::MergeBase { .. } => {
                return future::ready(Ok(String::new())).boxed();
            }
        };
        let result = self.fs.with_git_state(&self.dot_git_path, false, |state| {
            // As git: the staged diff is HEAD against the index, the unstaged
            // one the index against the files, untracked files left out.
            let (old_side, new_side, mut paths) = match &worktree {
                None => (
                    &state.head_contents,
                    &state.index_contents,
                    state
                        .head_contents
                        .keys()
                        .chain(state.index_contents.keys())
                        .collect::<Vec<&RepoPath>>(),
                ),
                Some(files) => (
                    &state.index_contents,
                    files,
                    state.index_contents.keys().collect(),
                ),
            };
            paths.sort();
            paths.dedup();
            let mut text = String::new();
            for path in paths {
                let old = old_side.get(path);
                let new = new_side.get(path);
                if old == new {
                    continue;
                }
                let name = path.as_unix_str();
                text.push_str(&format!(
                    "diff --git a/{name} b/{name}\n--- a/{name}\n+++ b/{name}\n"
                ));
                for line in old.map(|old| old.lines()).into_iter().flatten() {
                    text.push_str(&format!("-{line}\n"));
                }
                for line in new.map(|new| new.lines()).into_iter().flatten() {
                    text.push_str(&format!("+{line}\n"));
                }
            }
            text
        });
        future::ready(result).boxed()
    }

    fn diff_head_to_worktree_scoped(
        &self,
        _request: git::bounded_diff::ScopedDiff,
    ) -> BoxFuture<'_, Result<Option<git::bounded_diff::BoundedDiff>>> {
        let hangs = self.fs.with_git_state(&self.dot_git_path, false, |state| {
            state.simulated_scoped_diff_hangs
        });
        match hangs {
            Ok(true) => future::pending().boxed(),
            Ok(false) => future::ready(Ok(Some(git::bounded_diff::BoundedDiff {
                text: String::new(),
                truncated: false,
            })))
            .boxed(),
            Err(error) => future::ready(Err(error)).boxed(),
        }
    }

    fn diff_stat(
        &self,
        path_prefixes: &[RepoPath],
    ) -> BoxFuture<'_, Result<git::status::GitDiffStat>> {
        fn count_lines(s: &str) -> u32 {
            if s.is_empty() {
                0
            } else {
                s.lines().count() as u32
            }
        }

        fn matches_prefixes(path: &RepoPath, prefixes: &[RepoPath]) -> bool {
            if prefixes.is_empty() {
                return true;
            }
            prefixes.iter().any(|prefix| {
                let prefix_str = prefix.as_unix_str();
                if prefix_str == "." {
                    return true;
                }
                path == prefix || path.starts_with(&prefix)
            })
        }

        let path_prefixes = path_prefixes.to_vec();

        let workdir_path = self.dot_git_path.parent().unwrap().to_path_buf();
        let worktree_files: HashMap<RepoPath, String> = self
            .fs
            .files()
            .iter()
            .filter_map(|path| {
                let repo_path = crate::fake_relative_path(path, &workdir_path)?;
                if repo_path.starts_with(".git") {
                    return None;
                }
                let content = self
                    .fs
                    .read_file_sync(path)
                    .ok()
                    .and_then(|bytes| String::from_utf8(bytes).ok())?;
                let repo_path = RelPath::new(&repo_path, PathStyle::local()).ok()?;
                Some((RepoPath::from_rel_path(&repo_path), content))
            })
            .collect();

        self.with_state_async(false, move |state| {
            let mut entries = Vec::new();
            let all_paths: HashSet<&RepoPath> = state
                .head_contents
                .keys()
                .chain(
                    worktree_files
                        .keys()
                        .filter(|p| state.index_contents.contains_key(*p)),
                )
                .collect();
            for path in all_paths {
                if !matches_prefixes(path, &path_prefixes) {
                    continue;
                }
                let head = state.head_contents.get(path);
                let worktree = worktree_files.get(path);
                match (head, worktree) {
                    (Some(old), Some(new)) if old != new => {
                        entries.push((
                            path.clone(),
                            git::status::DiffStat {
                                added: count_lines(new),
                                deleted: count_lines(old),
                            },
                        ));
                    }
                    (Some(old), None) => {
                        entries.push((
                            path.clone(),
                            git::status::DiffStat {
                                added: 0,
                                deleted: count_lines(old),
                            },
                        ));
                    }
                    (None, Some(new)) => {
                        entries.push((
                            path.clone(),
                            git::status::DiffStat {
                                added: count_lines(new),
                                deleted: 0,
                            },
                        ));
                    }
                    _ => {}
                }
            }
            entries.sort_by(|(a, _), (b, _)| a.cmp(b));
            Ok(git::status::GitDiffStat {
                entries: entries.into(),
            })
        })
        .boxed()
    }

    fn checkpoint(&self) -> BoxFuture<'static, Result<GitRepositoryCheckpoint>> {
        let executor = self.executor.clone();
        let fs = self.fs.clone();
        let checkpoints = self.checkpoints.clone();
        let repository_dir_path = self.repository_dir_path.parent().unwrap().to_path_buf();
        async move {
            executor.simulate_random_delay().await;
            let oid = git::Oid::random(&mut *executor.rng().lock());
            let entry = fs.entry(&repository_dir_path)?;
            checkpoints.lock().insert(oid, entry);
            Ok(GitRepositoryCheckpoint { commit_sha: oid })
        }
        .boxed()
    }

    fn restore_checkpoint(&self, checkpoint: GitRepositoryCheckpoint) -> BoxFuture<'_, Result<()>> {
        let executor = self.executor.clone();
        let fs = self.fs.clone();
        let checkpoints = self.checkpoints.clone();
        let repository_dir_path = self.repository_dir_path.parent().unwrap().to_path_buf();
        async move {
            executor.simulate_random_delay().await;
            let checkpoints = checkpoints.lock();
            let entry = checkpoints
                .get(&checkpoint.commit_sha)
                .context(format!("invalid checkpoint: {}", checkpoint.commit_sha))?;
            fs.insert_entry(&repository_dir_path, entry.clone())?;
            Ok(())
        }
        .boxed()
    }

    fn create_archive_checkpoint(&self) -> BoxFuture<'_, Result<(String, String)>> {
        let executor = self.executor.clone();
        let fs = self.fs.clone();
        let checkpoints = self.checkpoints.clone();
        let repository_dir_path = self.repository_dir_path.parent().unwrap().to_path_buf();
        async move {
            executor.simulate_random_delay().await;
            let staged_oid = git::Oid::random(&mut *executor.rng().lock());
            let unstaged_oid = git::Oid::random(&mut *executor.rng().lock());
            let entry = fs.entry(&repository_dir_path)?;
            checkpoints.lock().insert(staged_oid, entry.clone());
            checkpoints.lock().insert(unstaged_oid, entry);
            Ok((staged_oid.to_string(), unstaged_oid.to_string()))
        }
        .boxed()
    }

    fn restore_archive_checkpoint(
        &self,
        // The fake filesystem doesn't model a separate index, so only the
        // unstaged (full working directory) snapshot is restored.
        _staged_sha: String,
        unstaged_sha: String,
    ) -> BoxFuture<'_, Result<()>> {
        match unstaged_sha.parse() {
            Ok(commit_sha) => self.restore_checkpoint(GitRepositoryCheckpoint { commit_sha }),
            Err(error) => async move {
                Err(anyhow::anyhow!(error).context("failed to parse unstaged SHA as Oid"))
            }
            .boxed(),
        }
    }

    fn compare_checkpoints(
        &self,
        left: GitRepositoryCheckpoint,
        right: GitRepositoryCheckpoint,
    ) -> BoxFuture<'_, Result<bool>> {
        let executor = self.executor.clone();
        let checkpoints = self.checkpoints.clone();
        async move {
            executor.simulate_random_delay().await;
            let checkpoints = checkpoints.lock();
            let left = checkpoints
                .get(&left.commit_sha)
                .context(format!("invalid left checkpoint: {}", left.commit_sha))?;
            let right = checkpoints
                .get(&right.commit_sha)
                .context(format!("invalid right checkpoint: {}", right.commit_sha))?;

            Ok(left == right)
        }
        .boxed()
    }

    fn diff_checkpoints(
        &self,
        base_checkpoint: GitRepositoryCheckpoint,
        target_checkpoint: GitRepositoryCheckpoint,
    ) -> BoxFuture<'_, Result<String>> {
        let executor = self.executor.clone();
        let checkpoints = self.checkpoints.clone();
        async move {
            executor.simulate_random_delay().await;
            let checkpoints = checkpoints.lock();
            let base = checkpoints
                .get(&base_checkpoint.commit_sha)
                .context(format!(
                    "invalid base checkpoint: {}",
                    base_checkpoint.commit_sha
                ))?;
            let target = checkpoints
                .get(&target_checkpoint.commit_sha)
                .context(format!(
                    "invalid target checkpoint: {}",
                    target_checkpoint.commit_sha
                ))?;

            fn collect_files(
                entry: &FakeFsEntry,
                prefix: String,
                out: &mut std::collections::BTreeMap<String, String>,
            ) {
                match entry {
                    FakeFsEntry::File { content, .. } => {
                        out.insert(prefix, String::from_utf8_lossy(content).into_owned());
                    }
                    FakeFsEntry::Dir { entries, .. } => {
                        for (name, child) in entries {
                            let path = if prefix.is_empty() {
                                name.clone()
                            } else {
                                format!("{prefix}/{name}")
                            };
                            collect_files(child, path, out);
                        }
                    }
                    FakeFsEntry::Symlink { .. } => {}
                }
            }

            let mut base_files = std::collections::BTreeMap::new();
            let mut target_files = std::collections::BTreeMap::new();
            collect_files(base, String::new(), &mut base_files);
            collect_files(target, String::new(), &mut target_files);

            let all_paths: std::collections::BTreeSet<&String> =
                base_files.keys().chain(target_files.keys()).collect();

            let mut diff = String::new();
            for path in all_paths {
                match (base_files.get(path), target_files.get(path)) {
                    (Some(base_content), Some(target_content))
                        if base_content != target_content =>
                    {
                        diff.push_str(&format!("diff --git a/{path} b/{path}\n"));
                        diff.push_str(&format!("--- a/{path}\n"));
                        diff.push_str(&format!("+++ b/{path}\n"));
                        for line in base_content.lines() {
                            diff.push_str(&format!("-{line}\n"));
                        }
                        for line in target_content.lines() {
                            diff.push_str(&format!("+{line}\n"));
                        }
                    }
                    (Some(_), None) => {
                        diff.push_str(&format!("diff --git a/{path} /dev/null\n"));
                        diff.push_str("deleted file\n");
                    }
                    (None, Some(_)) => {
                        diff.push_str(&format!("diff --git /dev/null b/{path}\n"));
                        diff.push_str("new file\n");
                    }
                    _ => {}
                }
            }
            Ok(diff)
        }
        .boxed()
    }

    fn default_branch(
        &self,
        include_remote_name: bool,
    ) -> BoxFuture<'_, Result<Option<SharedString>>> {
        async move {
            Ok(Some(if include_remote_name {
                "origin/main".into()
            } else {
                "main".into()
            }))
        }
        .boxed()
    }

    fn create_remote(&self, name: String, url: String) -> BoxFuture<'_, Result<()>> {
        self.with_state_async(true, move |state| {
            state.remotes.insert(name, url);
            Ok(())
        })
    }

    fn remove_remote(&self, name: String) -> BoxFuture<'_, Result<()>> {
        self.with_state_async(true, move |state| {
            state.branches.retain(|branch| {
                branch
                    .split_once('/')
                    .is_none_or(|(remote, _)| remote != name)
            });
            state.remotes.remove(&name);
            Ok(())
        })
    }

    fn initial_graph_data(
        &self,
        _log_source: LogSource,
        _log_order: LogOrder,
        request_tx: Sender<Vec<Arc<InitialGraphCommitData>>>,
    ) -> BoxFuture<'_, Result<()>> {
        let fs = self.fs.clone();
        let dot_git_path = self.dot_git_path.clone();
        async move {
            let (graph_commits, simulated_error) =
                fs.with_git_state(&dot_git_path, false, |state| {
                    state.graph_fetch_count += 1;
                    (
                        state.graph_commits.clone(),
                        state.simulated_graph_error.clone(),
                    )
                })?;

            for chunk in graph_commits.chunks(GRAPH_CHUNK_SIZE) {
                request_tx.send(chunk.to_vec()).await.ok();
            }
            if let Some(error) = simulated_error {
                anyhow::bail!("{}", error);
            }
            Ok(())
        }
        .boxed()
    }

    fn search_commits(
        &self,
        _log_source: LogSource,
        _search_args: SearchCommitArgs,
        _request_tx: Sender<Oid>,
    ) -> BoxFuture<'_, Result<()>> {
        async { bail!("search_commits not supported for FakeGitRepository") }.boxed()
    }

    fn commit_data_reader(&self) -> Result<CommitDataReader> {
        let (details, simulated_error) =
            self.fs.with_git_state(&self.dot_git_path, false, |state| {
                (
                    state.graph_commit_details.clone(),
                    state.simulated_commit_data_error.clone(),
                )
            })?;
        if let Some(error) = simulated_error {
            anyhow::bail!("{}", error);
        }
        Ok(CommitDataReader::from_commits(
            details,
            self.executor.clone(),
        ))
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
        async { Ok(()) }.boxed()
    }

    fn set_trusted(&self, trusted: bool) {
        self.is_trusted
            .store(trusted, std::sync::atomic::Ordering::Release);
    }

    fn is_trusted(&self) -> bool {
        self.is_trusted.load(std::sync::atomic::Ordering::Acquire)
    }
}
