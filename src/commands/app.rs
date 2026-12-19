//! `cmail app`: open the desktop app.
//!
//! cmail only starts cmail-app; the app links the same core and reads its configuration file
//! itself. cmail passes on the file only when the user named it with --config: CMAIL_CONFIG and
//! ENV_FILE are exported settings, and the app never uses those.

use crate::error::{die, Problem, Result};
use crate::find_in_path;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;

const PROGRAM: &str = "cmail-app";

/// Replace this process with cmail-app; returns only when it cannot start.
pub fn launch(config: Option<&str>) -> Result<()> {
    let Some(program) = beside_cmail().or_else(|| find_in_path(PROGRAM)) else {
        return die(Problem::new(format!("{PROGRAM} was not found next to cmail or on PATH"))
            .next(" — ", format!("install {PROGRAM} next to cmail; the other commands work without it")));
    };
    if cfg!(target_os = "linux") && !has_display() {
        return die(Problem::new("no display: cmail app needs a graphical session")
            .next(" — ", "the other cmail commands work without one"));
    }
    let mut command = std::process::Command::new(&program);
    if let Some(config) = config {
        command.arg("--config").arg(config);
    }
    let error = command.exec();
    die(format!("could not start {}: {error}", program.display()))
}

/// The cmail-app installed beside this cmail, which belongs to it.
fn beside_cmail() -> Option<PathBuf> {
    let path = std::env::current_exe().ok()?.with_file_name(PROGRAM);
    runnable(&path).then_some(path)
}

/// Whether `path` is a file this process can run; `find_in_path` asks the same of every PATH entry.
fn runnable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Whether an X11 or Wayland session is there to open a window in.
fn has_display() -> bool {
    ["DISPLAY", "WAYLAND_DISPLAY"].iter().any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}
