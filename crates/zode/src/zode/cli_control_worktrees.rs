//! Git worktrees of the open projects, as `zode worktree` sees them.

use std::path::Path;

use anyhow::{Context as _, Result, anyhow, ensure};
use fs::Fs;
use git::repository::CreateWorktreeTarget;
use git_ui::worktree_names::{validate_base, validate_worktree_name};
use gpui::{AsyncApp, Entity};
use project::{Project, git_store::Repository, project_settings::ProjectSettings};
use serde_json::{Value, json};
use settings::Settings as _;

use super::{Answer, Holders, line, open_workspaces};

/// The repository a folder is in: the one with the deepest checkout holding it.
async fn repository_for(
    directory: &Path,
    cx: &mut AsyncApp,
) -> Result<(Entity<Project>, Entity<Repository>)> {
    let (holders, fs) = cx.update(|cx| {
        let mut holders = Holders::new();
        for (_, workspace) in open_workspaces(cx) {
            let project = workspace.read(cx).project();
            let is_local = project.read(cx).is_local();
            for repository in project.read(cx).repositories(cx).values() {
                let snapshot = repository.read(cx);
                let depth = snapshot
                    .linked_worktrees()
                    .iter()
                    .map(|worktree| worktree.path.as_path())
                    .chain([snapshot.work_directory_abs_path.as_ref()])
                    .filter(|checkout| directory.starts_with(checkout))
                    .map(|checkout| checkout.components().count())
                    .max();
                if let Some(depth) = depth {
                    holders.add(is_local, depth, (project.clone(), repository.clone()));
                }
            }
        }
        (holders, <dyn Fs>::global(cx))
    });
    holders.choose(fs.is_dir(directory).await).with_context(|| {
        format!(
            "No repository of a project open in Zode holds {directory:?}; open the project first"
        )
    })
}

pub(super) async fn list(directory: &Path, cx: &mut AsyncApp) -> Result<Answer> {
    let (_, repository) = repository_for(directory, cx).await?;
    let listing = repository.update(cx, |repository, _| repository.worktrees());
    let mut json = Vec::new();
    let mut text = Vec::new();
    for worktree in listing
        .await??
        .into_iter()
        .filter(|worktree| !worktree.is_bare)
    {
        let branch = worktree
            .ref_name
            .as_ref()
            .map(|name| name.strip_prefix("refs/heads/").unwrap_or(name).to_string());
        text.push(line(&[
            &worktree.path.to_string_lossy(),
            branch.as_deref().unwrap_or("(detached)"),
            worktree.sha.get(..8).unwrap_or(&worktree.sha),
        ]));
        json.push(json!({
            "path": worktree.path,
            "branch": branch,
            "head": worktree.sha.as_ref(),
            "is_main": worktree.is_main,
            "is_missing": worktree.is_prunable,
        }));
    }
    Ok(Answer::new(Value::Array(json), text.join("\n")))
}

pub(super) async fn create(
    directory: &Path,
    branch: String,
    base: Option<String>,
    cx: &mut AsyncApp,
) -> Result<Answer> {
    validate_worktree_name(&branch).map_err(|why| anyhow!(why))?;
    ensure!(
        !branch.starts_with('-'),
        "a branch name cannot start with a dash"
    );
    if let Some(base) = &base {
        validate_base(base).map_err(|why| anyhow!(why))?;
    }
    let (project, repository) = repository_for(directory, cx).await?;
    ensure!(
        !project.read_with(cx, |project, _| project.is_via_collab()),
        "Worktrees cannot be made in a project someone else shares with you"
    );

    let base_sha = match &base {
        Some(base) => {
            let commit = format!("{base}^{{commit}}");
            let shown = repository.update(cx, |repository, _| repository.show(commit));
            let details = shown
                .await?
                .map_err(|_| anyhow!("There is no commit {base:?} in this repository"))?;
            Some(details.sha.to_string())
        }
        None => None,
    };
    let (path, made) = cx.update(|cx| -> Result<_> {
        let directory_setting = &ProjectSettings::get_global(cx).git.worktree_directory;
        let path = repository
            .read(cx)
            .path_for_new_linked_worktree(&branch, directory_setting)?;
        let target = CreateWorktreeTarget::NewBranch {
            branch_name: branch.clone(),
            base_sha,
        };
        let made = repository.update(cx, |repository, cx| {
            repository.create_worktree(target, path.clone(), cx)
        });
        Ok((path, made))
    })?;
    made.await??;
    let text = path.to_string_lossy().into_owned();
    Ok(Answer::new(json!({ "path": path, "branch": branch }), text))
}
