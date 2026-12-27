//! Keeps agents running while no Zode window is open.
//!
//! A pty dies with the process that owns it, so agents that are to outlive the
//! app are run by a second, windowless `zode` process. It holds each agent's
//! pty and the latest of its output; Zode shows an agent by connecting to a
//! socket only this user can reach, and lets go of it by disconnecting. The
//! host ends by itself once it has no agent left. It runs ordinary terminals the
//! same way, for a user who asked for that.
//!
//! Everything here blocks, on threads: the host has no executor, and the app
//! must not tie one of its own up in a socket read.

mod client;
mod host;
mod protocol;
mod replay;
#[cfg(all(test, unix))]
mod terminal_tests;
#[cfg(test)]
mod tests;

pub use client::{
    Attached, AttachedTerminal, FoundTerminal, FromHost, Replayed, ToHost, attach, attach_terminal,
    kill, list, list_terminals, record, set_note, start, start_terminal,
};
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
