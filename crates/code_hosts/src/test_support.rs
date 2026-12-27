//! What the tests of every host share. No test reaches a real server.

use std::sync::Arc;

use gpui::TestAppContext;
use issue_trackers::Secret;
pub use issue_trackers::test_http::{Keychain, Reply, SECRET, Sent, Server};

use crate::connection::{BITBUCKET_API, Connection, HostKind};
use crate::host::CodeHost;
use crate::remote::ProjectPath;

pub fn connection(kind: HostKind) -> Connection {
    Connection {
        id: "one".to_string(),
        name: "Work".to_string(),
        kind,
        site: match kind {
            HostKind::GitLab => "https://gitlab.com".to_string(),
            HostKind::Bitbucket => BITBUCKET_API.to_string(),
            HostKind::AzureDevOps => "https://dev.azure.com/acme".to_string(),
            HostKind::Gitea => "https://git.acme.test/gitea".to_string(),
        },
        email: (kind == HostKind::Bitbucket).then(|| "me@acme.test".to_string()),
        account: "Dana".to_string(),
    }
}

pub fn host(kind: HostKind, server: &Server, cx: &mut TestAppContext) -> Arc<dyn CodeHost> {
    let secret = Secret::new(SECRET).expect("a secret");
    crate::http_host(&connection(kind), secret, server.client(), cx.executor()).expect("a host")
}

pub fn project(kind: HostKind, path: &str) -> ProjectPath {
    ProjectPath::new(kind, path).expect("a project")
}

/// Where a request went, without the server's address.
pub fn route(sent: &Sent) -> String {
    let url = url::Url::parse(&sent.url).expect("a sent address");
    match url.query() {
        Some(query) => format!("{} {}?{query}", sent.method, url.path()),
        None => format!("{} {}", sent.method, url.path()),
    }
}

pub fn routes(server: &Server) -> Vec<String> {
    server.sent().iter().map(route).collect()
}

/// The secret is in no error, in neither of its printed forms, nor in the
/// `Debug` form of the secret.
pub fn assert_hidden(error: &crate::HostError) {
    let secret = Secret::new(SECRET).expect("a secret");
    for text in [
        error.to_string(),
        format!("{error:?}"),
        format!("{secret:?}"),
    ] {
        assert!(!text.contains(SECRET), "the secret is in {text}");
    }
}

pub fn header<'a>(sent: &'a Sent, name: &str) -> Option<&'a str> {
    sent.headers
        .iter()
        .find(|(header, _)| header == name)
        .map(|(_, value)| value.as_str())
}
