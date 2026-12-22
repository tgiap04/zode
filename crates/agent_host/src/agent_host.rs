//! Keeps agents running while no Zode window is open.
//!
//! A pty dies with the process that owns it, so agents that are to outlive the
//! app are run by a second, windowless `zode` process. It holds each agent's
//! pty and the latest of its output; Zode shows an agent by connecting to a
//! socket only this user can reach, and lets go of it by disconnecting. The
//! host ends by itself once it has no agent left.
//!
//! Everything here blocks, on threads: the host has no executor, and the app
//! must not tie one of its own up in a socket read.

mod client;
mod host;
mod protocol;
mod replay;
#[cfg(test)]
mod tests;

pub use client::{Attached, FromHost, ToHost, attach, kill, list, set_note, start};
pub use host::serve;
pub use protocol::{Hosted, Launch, Size};

use std::path::{Path, PathBuf};

/// The argument that makes `zode` a host rather than an app.
pub const HOST_ARGUMENT: &str = "--agent-host";

/// Named by version: a Zode that speaks a newer protocol starts a host of its
/// own beside the one still running the older one's agents.
pub(crate) fn socket_path(directory: &Path) -> PathBuf {
    directory.join(format!("v{}.sock", protocol::VERSION))
}

pub(crate) fn lock_path(directory: &Path) -> PathBuf {
    directory.join(format!("v{}.lock", protocol::VERSION))
}
