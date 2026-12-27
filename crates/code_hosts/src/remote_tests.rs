use crate::connection::{Connection, HostKind};
use crate::remote::{ProjectPath, guess_host, match_remote, remote_host, typed_project};
use crate::test_support::connection;

fn at(kind: HostKind, site: &str) -> Connection {
    Connection {
        site: site.to_string(),
        ..connection(kind)
    }
}

fn found(remote: &str, connection: &Connection) -> Option<String> {
    match_remote(remote, connection).map(|project| project.to_string())
}

#[test]
fn a_gitlab_remote_matches_by_origin_or_by_host_over_ssh() {
    let public = connection(HostKind::GitLab);
    for remote in [
        "https://gitlab.com/group/sub/project.git",
        "https://dana@gitlab.com/group/sub/project",
        "git@gitlab.com:group/sub/project.git",
        "gitlab.com:group/sub/project",
        "ssh://git@GitLab.com:22/group/sub/project.git",
        "ssh://git@altssh.gitlab.com:443/group/sub/project.git",
    ] {
        assert_eq!(
            found(remote, &public).as_deref(),
            Some("group/sub/project"),
            "{remote}"
        );
    }
    let own = at(HostKind::GitLab, "https://code.acme.test:8443/gitlab");
    assert_eq!(
        found("https://code.acme.test:8443/gitlab/team/app.git", &own).as_deref(),
        Some("team/app")
    );
    assert_eq!(
        found("git@code.acme.test:team/app.git", &own).as_deref(),
        Some("team/app")
    );
}

#[test]
fn look_alike_remotes_match_nothing() {
    let public = connection(HostKind::GitLab);
    for remote in [
        "https://gitlab.com.evil.test/group/project.git",
        "https://gitlab.com@evil.test/group/project.git",
        "git@evilgitlab.com:group/project.git",
        "git@gitlab.com.evil.test:group/project.git",
        "http://gitlab.com/group/project.git",
        "https://gitlab.com:8443/group/project.git",
        "https://gitlab.com/group",
        "https://gitlab.com/group/../project",
        "/Users/dana/gitlab.com/group/project",
        "C:\\code\\project",
        "file:///gitlab.com/group/project",
        "",
    ] {
        assert_eq!(found(remote, &public), None, "{remote}");
    }
    let own = at(HostKind::GitLab, "https://code.acme.test/gitlab");
    assert_eq!(found("https://code.acme.test/other/team/app", &own), None);
}

#[test]
fn a_gitea_remote_is_an_owner_and_a_repository() {
    let own = connection(HostKind::Gitea);
    for remote in [
        "https://git.acme.test/gitea/dana/app.git",
        "git@git.acme.test:dana/app.git",
        "ssh://git@git.acme.test:2222/gitea/dana/app.git",
    ] {
        assert_eq!(found(remote, &own).as_deref(), Some("dana/app"), "{remote}");
    }
    assert_eq!(found("https://git.acme.test/dana/app.git", &own), None);
    assert_eq!(found("https://git.acme.test/gitea/a/b/c.git", &own), None);
}

#[test]
fn a_bitbucket_remote_matches_the_public_site_only() {
    let cloud = connection(HostKind::Bitbucket);
    for remote in [
        "https://dana@bitbucket.org/acme/app.git",
        "git@bitbucket.org:acme/app.git",
        "ssh://git@altssh.bitbucket.org:443/acme/app.git",
    ] {
        assert_eq!(
            found(remote, &cloud).as_deref(),
            Some("acme/app"),
            "{remote}"
        );
    }
    assert_eq!(found("git@bitbucket.acme.test:acme/app.git", &cloud), None);
    assert_eq!(
        found("https://bitbucket.org.evil.test/acme/app", &cloud),
        None
    );
}

#[test]
fn every_form_of_an_azure_remote_names_the_same_organization() {
    let modern = connection(HostKind::AzureDevOps);
    let old = at(HostKind::AzureDevOps, "https://acme.visualstudio.com");
    for remote in [
        "https://acme@dev.azure.com/acme/Web%20App/_git/site",
        "https://acme.visualstudio.com/Web%20App/_git/site",
        "https://acme.visualstudio.com/DefaultCollection/Web%20App/_git/site",
        "git@ssh.dev.azure.com:v3/acme/Web%20App/site",
        "acme@vs-ssh.visualstudio.com:v3/acme/Web%20App/site",
    ] {
        for connection in [&modern, &old] {
            assert_eq!(
                found(remote, connection).as_deref(),
                Some("Web App/site"),
                "{remote} {}",
                connection.site
            );
        }
    }
    assert_eq!(
        found("https://acme.visualstudio.com/_git/site", &modern).as_deref(),
        Some("site/site")
    );
    for remote in [
        "https://dev.azure.com/other/app/_git/site",
        "git@ssh.dev.azure.com:v3/other/app/site",
        "https://dev.azure.com.evil.test/acme/app/_git/site",
        "git@ssh.dev.azure.com.evil.test:v3/acme/app/site",
    ] {
        assert_eq!(found(remote, &modern), None, "{remote}");
    }
    let server = at(
        HostKind::AzureDevOps,
        "https://tfs.acme.test/tfs/Collection",
    );
    assert_eq!(
        found(
            "https://tfs.acme.test/tfs/Collection/App/_git/site",
            &server
        )
        .as_deref(),
        Some("App/site")
    );
    assert_eq!(
        found("https://tfs.acme.test/tfs/Other/App/_git/site", &server),
        None
    );
}

#[test]
fn an_unmatched_remote_suggests_the_host_to_connect() {
    let guess = |remote| guess_host(remote);
    assert_eq!(
        guess("git@gitlab.com:a/b.git"),
        Some((HostKind::GitLab, "gitlab.com".to_string()))
    );
    assert_eq!(
        guess("https://gitlab.acme.test/a/b.git"),
        Some((HostKind::GitLab, "gitlab.acme.test".to_string()))
    );
    assert_eq!(
        guess("git@bitbucket.org:a/b.git"),
        Some((HostKind::Bitbucket, "bitbucket.org".to_string()))
    );
    assert_eq!(
        guess("git@ssh.dev.azure.com:v3/acme/app/site"),
        Some((HostKind::AzureDevOps, "dev.azure.com/acme".to_string()))
    );
    assert_eq!(
        guess("https://codeberg.org/a/b.git"),
        Some((HostKind::Gitea, "codeberg.org".to_string()))
    );
    assert_eq!(guess("git@github.com:a/b.git"), None);
    assert_eq!(guess("https://example.test/a/b.git"), None);
}

#[test]
fn a_server_of_unknown_kind_is_still_named() {
    for remote in [
        "git@Code.acme.test:a/b.git",
        "https://dana@code.acme.test/a/b",
    ] {
        assert_eq!(
            remote_host(remote),
            Some("code.acme.test".to_string()),
            "{remote}"
        );
    }
    for remote in [
        "git@github.com:a/b.git",
        "https://github.acme.test/a/b",
        "/home/dana/repo",
        "file:///tmp/repo",
        r"C:\repo",
    ] {
        assert_eq!(remote_host(remote), None, "{remote}");
    }
}

#[test]
fn a_project_can_be_typed_or_pasted() {
    let public = connection(HostKind::GitLab);
    for input in [
        "group/sub/project",
        " /group/sub/project.git/ ",
        "https://gitlab.com/group/sub/project",
        "git@gitlab.com:group/sub/project.git",
    ] {
        assert_eq!(
            typed_project(input, &public).expect(input).to_string(),
            "group/sub/project"
        );
    }
    for input in [
        "",
        "project",
        "group/../project",
        "https://evil.test/group/project",
    ] {
        assert!(typed_project(input, &public).is_err(), "{input}");
    }
    assert!(ProjectPath::new(HostKind::Gitea, "a/b/c").is_err());
}
