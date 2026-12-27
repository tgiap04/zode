//! Which project a remote, or what was typed, names on a connection.
//!
//! Requests always go to the connection's own address, never to the remote's:
//! matching only decides which project is asked about.

use i18n::t;
use std::fmt;

use url::Url;

use crate::connection::{Connection, HostKind};
use crate::error::{HostResult, invalid};

/// The names that lead to a project on its host: a group path on GitLab, an
/// owner and a repository elsewhere, a project and a repository on Azure
/// DevOps.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProjectPath {
    segments: Vec<String>,
}

impl ProjectPath {
    pub fn new(kind: HostKind, path: &str) -> HostResult<Self> {
        Self::from_segments(kind, path.split('/').map(str::to_string).collect())
    }

    fn from_segments(kind: HostKind, segments: Vec<String>) -> HostResult<Self> {
        let enough = match kind {
            HostKind::GitLab => segments.len() >= 2,
            HostKind::Bitbucket | HostKind::AzureDevOps | HostKind::Gitea => segments.len() == 2,
        };
        let safe = segments.iter().all(|segment| {
            !matches!(segment.as_str(), "" | "." | "..") && !segment.chars().any(char::is_control)
        });
        if !enough || !safe {
            return Err(invalid(example(kind)));
        }
        Ok(Self { segments })
    }

    pub fn segments(&self) -> impl Iterator<Item = &str> {
        self.segments.iter().map(String::as_str)
    }
}

impl fmt::Display for ProjectPath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.segments.join("/"))
    }
}

fn example(kind: HostKind) -> &'static str {
    match kind {
        HostKind::GitLab => t("Name the project as group/project."),
        HostKind::Bitbucket => t("Name the repository as workspace/repository."),
        HostKind::AzureDevOps => t("Name the repository as project/repository."),
        HostKind::Gitea => t("Name the repository as owner/repository."),
    }
}

struct Remote {
    /// `None` for SSH and git, whose port says nothing about the website.
    web: Option<Url>,
    /// In lowercase.
    host: String,
    /// Decoded, without the `.git` at the end.
    segments: Vec<String>,
}

fn parse_remote(remote: &str) -> Option<Remote> {
    let remote = remote.trim();
    if let Some((scheme, rest)) = remote.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        if !matches!(
            scheme.as_str(),
            "http" | "https" | "ssh" | "git+ssh" | "git"
        ) {
            return None;
        }
        // The url crate resolves `..`, which would turn a remote that names
        // nothing into another project.
        if rest.split('/').any(|segment| matches!(segment, "." | "..")) {
            return None;
        }
        let url = Url::parse(remote).ok()?;
        let host = url.host_str()?.to_ascii_lowercase();
        let segments = segments(url.path())?;
        let web = matches!(scheme.as_str(), "http" | "https").then_some(url);
        return Some(Remote {
            web,
            host,
            segments,
        });
    }
    // `[user@]host:path`. One letter before the colon is a Windows drive.
    let (authority, path) = remote.split_once(':')?;
    if authority.len() < 2 || authority.contains(['/', '\\']) {
        return None;
    }
    let host = authority.rsplit('@').next()?.to_ascii_lowercase();
    Some(Remote {
        web: None,
        host,
        segments: segments(path)?,
    })
}

/// The parts of a remote's path. `None` when one of them would lead elsewhere.
fn segments(path: &str) -> Option<Vec<String>> {
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    path.split('/')
        .filter(|segment| !segment.is_empty())
        .map(|segment| {
            let segment = urlencoding::decode(segment).ok()?.into_owned();
            (!matches!(segment.as_str(), "." | "..") && !segment.contains('/')).then_some(segment)
        })
        .collect()
}

/// The project `remote` names on `connection`: by origin for a web remote, by
/// host name over SSH.
pub fn match_remote(remote: &str, connection: &Connection) -> Option<ProjectPath> {
    let remote = parse_remote(remote)?;
    let site = Url::parse(&connection.site).ok()?;
    let base: Vec<String> = segments(site.path())?;
    let segments = match connection.kind {
        HostKind::GitLab => {
            let same_server = match &remote.web {
                Some(web) => web.origin() == site.origin(),
                None => {
                    let host = match remote.host.as_str() {
                        "altssh.gitlab.com" => "gitlab.com",
                        host => host,
                    };
                    site.host_str() == Some(host)
                }
            };
            if !same_server {
                return None;
            }
            match remote.segments.strip_prefix(base.as_slice()) {
                Some(rest) => rest.to_vec(),
                // SSH paths leave out the folder a server is installed under.
                None if remote.web.is_none() => remote.segments,
                None => return None,
            }
        }
        HostKind::Gitea => match &remote.web {
            Some(web) if web.origin() == site.origin() => {
                remote.segments.strip_prefix(base.as_slice())?.to_vec()
            }
            None if site.host_str() == Some(remote.host.as_str()) => {
                let keep = remote.segments.len().saturating_sub(2);
                remote.segments.into_iter().skip(keep).collect()
            }
            _ => return None,
        },
        HostKind::Bitbucket => {
            let public = match &remote.web {
                Some(web) => web.scheme() == "https" && remote.host == "bitbucket.org",
                None => matches!(
                    remote.host.as_str(),
                    "bitbucket.org" | "altssh.bitbucket.org"
                ),
            };
            if !public {
                return None;
            }
            remote.segments
        }
        HostKind::AzureDevOps => azure_segments(&remote, &site, &base)?,
    };
    ProjectPath::from_segments(connection.kind, segments).ok()
}

/// An Azure DevOps organization in the cloud, which answers at two addresses
/// and over SSH, and the parts of the path after it.
fn azure_organization(remote: &Remote) -> Option<(String, Vec<String>)> {
    let parts = &remote.segments;
    match remote.host.as_str() {
        "ssh.dev.azure.com" | "vs-ssh.visualstudio.com" if remote.web.is_none() => {
            let [version, organization, rest @ ..] = parts.as_slice() else {
                return None;
            };
            (version == "v3").then(|| (organization.to_lowercase(), rest.to_vec()))
        }
        "dev.azure.com" => {
            let [organization, rest @ ..] = parts.as_slice() else {
                return None;
            };
            Some((organization.to_lowercase(), rest.to_vec()))
        }
        host => {
            let organization = host.strip_suffix(".visualstudio.com")?;
            let rest = match parts.first() {
                Some(first) if first.eq_ignore_ascii_case("DefaultCollection") => &parts[1..],
                _ => parts.as_slice(),
            };
            Some((organization.to_string(), rest.to_vec()))
        }
    }
}

fn azure_segments(remote: &Remote, site: &Url, base: &[String]) -> Option<Vec<String>> {
    let site_host = site.host_str()?;
    let cloud = if site_host == "dev.azure.com" {
        base.first().map(|organization| organization.to_lowercase())
    } else {
        site_host
            .strip_suffix(".visualstudio.com")
            .map(str::to_string)
    };
    let rest = match cloud {
        Some(cloud) => {
            let (organization, rest) = azure_organization(remote)?;
            if organization != cloud {
                return None;
            }
            rest
        }
        // An own server: its web address, or its host over SSH.
        None => {
            let same_server = match &remote.web {
                Some(web) => web.origin() == site.origin(),
                None => remote.host == site_host,
            };
            if !same_server {
                return None;
            }
            remote.segments.strip_prefix(base)?.to_vec()
        }
    };
    match rest.as_slice() {
        // Over SSH the cloud names the project and the repository alone.
        [project, repository] if remote.web.is_none() && project != "_git" => {
            Some(vec![project.clone(), repository.clone()])
        }
        [project, git, repository] if git == "_git" => {
            Some(vec![project.clone(), repository.clone()])
        }
        // The repository named after its project.
        [git, repository] if git == "_git" => Some(vec![repository.clone(), repository.clone()]),
        _ => None,
    }
}

/// The host to offer connecting for a remote that no connection matches, and
/// what to put in the address field. Only hosts that can be told by their
/// name.
pub fn guess_host(remote: &str) -> Option<(HostKind, String)> {
    let remote = parse_remote(remote)?;
    match remote.host.as_str() {
        "github.com" => None,
        "bitbucket.org" | "altssh.bitbucket.org" => {
            Some((HostKind::Bitbucket, "bitbucket.org".to_string()))
        }
        "gitlab.com" | "altssh.gitlab.com" => Some((HostKind::GitLab, "gitlab.com".to_string())),
        "codeberg.org" | "gitea.com" => Some((HostKind::Gitea, remote.host.clone())),
        _ => {
            if let Some((organization, _)) = azure_organization(&remote) {
                return Some((
                    HostKind::AzureDevOps,
                    format!("dev.azure.com/{organization}"),
                ));
            }
            let kind = if remote.host.contains("gitlab") {
                HostKind::GitLab
            } else if remote.host.contains("gitea") || remote.host.contains("forgejo") {
                HostKind::Gitea
            } else {
                return None;
            };
            Some((kind, remote.host))
        }
    }
}

/// Whether `site`, as [`guess_host`] gives it, is a service known by its whole
/// name. A repository's remote can name any other server something alike.
pub fn is_public_host(site: &str) -> bool {
    matches!(
        site,
        "bitbucket.org" | "gitlab.com" | "codeberg.org" | "gitea.com"
    ) || site.starts_with("dev.azure.com/")
}

/// The server a remote points at, for offering a connection when its kind
/// cannot be told from its name. `None` for GitHub, which has its own tab.
pub fn remote_host(remote: &str) -> Option<String> {
    let host = parse_remote(remote)?.host;
    (!host.contains("github")).then_some(host)
}

/// What was typed for another project: its path, or an address of it on the
/// connection's server.
pub fn typed_project(input: &str, connection: &Connection) -> HostResult<ProjectPath> {
    let input = input.trim();
    if input.contains("://") || input.contains(':') {
        return match_remote(input, connection).ok_or_else(|| {
            invalid(format!(
                "That address is not a project on {}.",
                connection.site
            ))
        });
    }
    let path = input.trim_matches('/');
    ProjectPath::new(connection.kind, path.strip_suffix(".git").unwrap_or(path))
}
