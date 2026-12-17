//! The cmail core: everything the command line and the desktop app share.
//!
//! Code here never touches a terminal. It asks, waits and reports through [`prompt::Prompts`],
//! which each program implements. Every run has its own [`context::Context`], so one process can
//! run several at once. `forward`, `setup` and `send_as` are commands; the others are still in the
//! `cmail` binary.

pub mod cloudflare;
pub mod config;
pub mod context;
pub mod error;
pub mod forward;
pub mod godaddy;
pub mod output;
pub mod prompt;
pub mod send_as;
pub mod setup;
pub mod style;

use std::path::PathBuf;

/// First executable named `tool` on PATH (the old `type -P`).
pub fn find_in_path(tool: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).filter(|dir| !dir.as_os_str().is_empty()).map(|dir| dir.join(tool)).find(|candidate| {
        std::fs::metadata(candidate).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}
