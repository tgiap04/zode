//! Which projects the workspace's repositories are, going by their remotes.

use code_hosts::{Connection, HostKind, ProjectPath, guess_host, match_remote, remote_host};
use gpui::{App, Entity};
use project::Project;
use project::git_store::Repository;

/// The workspace's repositories, the active one first.
fn repositories(project: &Entity<Project>, cx: &App) -> Vec<Entity<Repository>> {
    let project = project.read(cx);
    let active = project.active_repository(cx);
    let mut repositories: Vec<Entity<Repository>> =
        project.repositories(cx).values().cloned().collect();
    repositories.sort_by_cached_key(|repository| {
        (
            Some(repository) != active.as_ref(),
            repository.read(cx).work_directory_abs_path.clone(),
        )
    });
    repositories
}

/// A repository's remotes. `upstream` first: a fork's reviews are in the
/// repository it was made from.
fn remotes_of(repository: &Repository) -> impl Iterator<Item = &str> {
    [
        &repository.remote_upstream_url,
        &repository.remote_origin_url,
    ]
    .into_iter()
    .filter_map(|url| url.as_deref())
}

pub(crate) fn remotes(project: &Entity<Project>, cx: &App) -> Vec<String> {
    repositories(project, cx)
        .iter()
        .flat_map(|repository| remotes_of(repository.read(cx)).map(str::to_string))
        .collect()
}

/// The projects of `remotes` on `connection`, each once.
pub(crate) fn detected(remotes: &[String], connection: &Connection) -> Vec<ProjectPath> {
    let mut projects: Vec<ProjectPath> = Vec::new();
    for remote in remotes {
        if let Some(project) = match_remote(remote, connection)
            && !projects.contains(&project)
        {
            projects.push(project);
        }
    }
    projects
}

/// The hosts that remotes point at and no connection reaches.
pub(crate) fn unconnected(
    remotes: &[String],
    connections: &[Connection],
) -> Vec<(Option<HostKind>, String)> {
    let mut offers = Vec::new();
    for remote in remotes {
        let reached = connections
            .iter()
            .any(|connection| match_remote(remote, connection).is_some());
        // A server whose name does not tell its kind is offered all the same,
        // for the user to say which it is.
        let offer = || {
            guess_host(remote)
                .map(|(kind, site)| (Some(kind), site))
                .or_else(|| Some((None, remote_host(remote)?)))
        };
        if !reached
            && let Some(offer) = offer()
            && !offers.contains(&offer)
        {
            offers.push(offer);
        }
    }
    offers
}

/// The repository whose remote is `target` on `connection`.
pub(crate) fn checkout_of(
    project: &Entity<Project>,
    connection: &Connection,
    target: &ProjectPath,
    cx: &App,
) -> Option<Entity<Repository>> {
    repositories(project, cx).into_iter().find(|repository| {
        remotes_of(repository.read(cx))
            .any(|remote| match_remote(remote, connection).as_ref() == Some(target))
    })
}
