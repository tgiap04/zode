//! Links to `localhost` printed by a remote project point at the remote machine.
//! Before such a link opens, its port is forwarded to this machine and the link
//! is rewritten to the port it has here.

use crate::InIdeBrowser;
use anyhow::{Context as _, Result};
use gpui::{App, Entity, Global};
use remote::{RemoteClient, RemoteConnectionOptions};
use url::{Host, Url};

/// The port a link targets when its host is the loopback of the machine that
/// printed it, or `None` for any other link.
pub fn loopback_port(url: &str) -> Option<u16> {
    let url = Url::parse(url).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let is_loopback = match url.host()? {
        Host::Domain(domain) => domain.eq_ignore_ascii_case("localhost"),
        Host::Ipv4(address) => address.is_loopback() || address.is_unspecified(),
        Host::Ipv6(address) => address.is_loopback() || address.is_unspecified(),
    };
    if !is_loopback {
        return None;
    }
    url.port_or_known_default()
}

/// The remote port a link to forward names, or `None` when the link needs no
/// forward: it is not a loopback link, forwarding is switched off, or the
/// connection is not over SSH.
pub(crate) fn remote_port_to_forward(
    url: &str,
    remote_client: &RemoteClient,
    cx: &App,
) -> Option<u16> {
    let enabled = cx
        .try_global::<InIdeBrowser>()
        .copied()
        .unwrap_or_default()
        .forward_remote_localhost;
    if !enabled
        || !matches!(
            remote_client.connection_options(),
            RemoteConnectionOptions::Ssh(_)
        )
    {
        return None;
    }
    loopback_port(url)
}

/// The link with its authority replaced by `127.0.0.1:<local_port>`, keeping
/// the scheme, path, query and fragment.
pub fn rewrite_to_local_port(url: &str, local_port: u16) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let tail = &rest[authority_end..];
    Some(format!("{scheme}://127.0.0.1:{local_port}{tail}"))
}

/// Brings a port of a remote project's machine to this one and returns the port
/// it has here. Set by `execution_host`, which this crate cannot depend on.
pub struct RemotePortForwarder(pub fn(&Entity<RemoteClient>, u16, &mut App) -> Result<u16>);

impl Global for RemotePortForwarder {}

pub(crate) fn forward_remote_port(
    remote_client: &Entity<RemoteClient>,
    remote_port: u16,
    cx: &mut App,
) -> Result<u16> {
    let forward = cx
        .try_global::<RemotePortForwarder>()
        .context("ports of this connection cannot be forwarded")?
        .0;
    forward(remote_client, remote_port, cx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_links_report_their_port() {
        assert_eq!(loopback_port("http://localhost:3000/app"), Some(3000));
        assert_eq!(loopback_port("http://127.0.0.1:8080"), Some(8080));
        assert_eq!(loopback_port("http://0.0.0.0:5173/?a=1"), Some(5173));
        assert_eq!(loopback_port("http://[::1]:4000/x"), Some(4000));
        assert_eq!(loopback_port("HTTP://LOCALHOST:9000"), Some(9000));
    }

    #[test]
    fn a_missing_port_means_the_scheme_default() {
        assert_eq!(loopback_port("http://localhost/"), Some(80));
        assert_eq!(loopback_port("https://localhost"), Some(443));
    }

    #[test]
    fn other_links_are_not_forwarded() {
        assert_eq!(loopback_port("https://example.com:3000"), None);
        assert_eq!(loopback_port("http://192.168.1.2:3000"), None);
        assert_eq!(loopback_port("http://localhost.example.com:3000"), None);
        assert_eq!(loopback_port("ftp://localhost:21"), None);
        assert_eq!(loopback_port("localhost:3000"), None);
        assert_eq!(loopback_port("http://localhost:notaport"), None);
    }

    #[test]
    fn a_user_info_prefix_cannot_disguise_the_host() {
        assert_eq!(loopback_port("http://localhost@evil.test:3000"), None);
        assert_eq!(loopback_port("http://user@localhost:3000"), Some(3000));
    }

    #[test]
    fn hosts_that_only_look_like_loopback_are_not_forwarded() {
        for url in [
            "http://127.evil.example:3000",
            "http://127.0.0.1.nip.io:3000",
            "http://127.0.0.1.evil.com/",
            "http://evil.com\\@localhost:3000",
            "http://localhost.evil.com:3000",
            "http://[::2]:3000",
        ] {
            assert_eq!(loopback_port(url), None, "{url}");
        }
    }

    #[test]
    fn every_loopback_address_is_forwarded() {
        assert_eq!(loopback_port("http://127.0.0.2:3000"), Some(3000));
        assert_eq!(loopback_port("http://127.1:3000"), Some(3000));
        assert_eq!(loopback_port("http://[::]:3000"), Some(3000));
    }

    #[test]
    fn rewriting_keeps_everything_but_the_authority() {
        assert_eq!(
            rewrite_to_local_port("http://localhost:3000/a/b?c=1#d", 49152),
            Some("http://127.0.0.1:49152/a/b?c=1#d".to_string())
        );
        assert_eq!(
            rewrite_to_local_port("https://[::1]:8443", 8443),
            Some("https://127.0.0.1:8443".to_string())
        );
        assert_eq!(
            rewrite_to_local_port("http://0.0.0.0:5173?x", 5173),
            Some("http://127.0.0.1:5173?x".to_string())
        );
    }
}
