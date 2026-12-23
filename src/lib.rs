//! The cmail core: everything the command line and the desktop app share.
//!
//! Code here never touches a terminal. It asks, waits and reports through [`prompt::Prompts`],
//! which each program implements. Every run has its own [`context::Context`], so one process can
//! run several at once. An [`error::Error`] carries the next step, which each program puts in its own
//! [`error::Words`]. `forward`, `setup`, `send_as`, `sending`, `notify`, `domains` and `doctor`
//! are commands; the others ask nothing and are still in the `cmail` binary.

pub mod cloudflare;
pub mod config;
pub mod context;
pub mod doctor;
pub mod domains;
pub mod error;
pub mod forward;
pub mod godaddy;
pub mod migrate;
pub mod notify;
pub mod output;
pub mod program;
pub mod prompt;
pub mod send_as;
pub mod sending;
pub mod setup;
pub mod store;
pub mod style;

// The test helpers are shared with the binary and the integration tests, which call this crate `cmail`.
#[cfg(test)]
extern crate self as cmail;
#[cfg(test)]
#[path = "../tests/support/probe.rs"]
mod probe;
#[cfg(test)]
#[allow(dead_code)] // the unit tests need only part of it
#[path = "../tests/support/mod.rs"]
mod support;

use std::path::PathBuf;

/// The version `cmail --version` and `cmail-app --version` both print.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// First executable named `tool` on PATH (the old `type -P`).
pub fn find_in_path(tool: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    find_in(std::env::split_paths(&path), tool)
}

/// First executable named `tool` on PATH, then in the run's [`context::Context::tool_dirs`].
pub fn find_tool(ctx: &context::Context<'_>, tool: &str) -> Option<PathBuf> {
    find_in_path(tool).or_else(|| find_in(ctx.tool_dirs.iter().cloned(), tool))
}

fn find_in(dirs: impl IntoIterator<Item = PathBuf>, tool: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    dirs.into_iter().filter(|dir| !dir.as_os_str().is_empty()).map(|dir| dir.join(tool)).find(|candidate| {
        std::fs::metadata(candidate).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}
