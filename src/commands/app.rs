//! `cmail app`: open the desktop app.
//!
//! cmail only starts cmail-app; the app links the same core and reads its configuration file
//! itself. cmail passes on the file only when the user named it with --config, and the domain only when
//! it was given with --domain: CMAIL_CONFIG, ENV_FILE and DOMAIN are exported settings, and the app never
//! uses those.
//!
//! `--install-launcher` (macOS) also writes a launcher app in ~/Applications that opens cmail.

use crate::error::{die, Error, Problem, Result};
use crate::find_in_path;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};

const PROGRAM: &str = "cmail-app";

/// The launcher executable inside the bundle, and the bundle's own name.
const LAUNCHER: &str = "cmail-launcher";
const BUNDLE: &str = "cmail.app";

/// The bundle's icon, which Finder and the Dock show. The Homebrew formula copies the same file;
/// it is in src/ because the published crate holds nothing else.
const ICON: &str = "cmail.icns";
const ICON_BYTES: &[u8] = include_bytes!("cmail.icns");

/// The launcher script. It resolves cmail when it runs — on PATH, then in the Homebrew prefixes and
/// last where install.sh puts it, which a GUI session's PATH may not carry — and stores no versioned install path, so a
/// brew upgrade never invalidates the bundle, and an old copy of install.sh does not hide a newer one of Homebrew. It opens cmail through `cmail app`, so how the
/// app starts stays defined in one place.
const LAUNCHER_SCRIPT: &str = r#"#!/bin/sh
# Written by cmail app --install-launcher. Resolves cmail when it runs, so a brew
# upgrade never invalidates this bundle; it stores no versioned install path.
for cmail in "$(command -v cmail 2>/dev/null)" /opt/homebrew/bin/cmail /usr/local/bin/cmail "$HOME/.local/bin/cmail"; do
    if [ -n "$cmail" ] && [ -x "$cmail" ]; then
        exec "$cmail" app "$@"
    fi
done
echo "cmail was not found on PATH, in /opt/homebrew/bin, /usr/local/bin or ~/.local/bin — install it with: brew install luongnv89/tap/cmail" >&2
exit 1
"#;

/// The bundle's property list, after the cmail-trial.rb formula's.
const INFO_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key><string>cmail-launcher</string>
  <key>CFBundleIdentifier</key><string>io.github.luongnv89.cmail</string>
  <key>CFBundleIconFile</key><string>cmail.icns</string>
  <key>CFBundleName</key><string>cmail</string>
  <key>CFBundlePackageType</key><string>APPL</string>
</dict>
</plist>
"#;

/// Replace this process with cmail-app; returns only when it cannot start.
pub fn launch(config: Option<&str>, domain: Option<&str>) -> Result<()> {
    let Some(program) = app_program() else {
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
    if let Some(domain) = domain {
        command.arg("--domain").arg(domain);
    }
    let error = command.exec();
    die(format!("could not start {}: {error}", program.display()))
}

/// Create the launcher app in ~/Applications. macOS only: a .app bundle opens there and nowhere
/// else. Re-running refreshes the bundle.
pub fn install_launcher() -> Result<()> {
    if !cfg!(target_os = "macos") {
        return die(Problem::new("--install-launcher creates a macOS app bundle")
            .next(" — ", "this platform has no ~/Applications; the other cmail commands work as before"));
    }
    let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()).map(PathBuf::from) else {
        return die(Problem::new("HOME is not set, so ~/Applications has no home")
            .next(" — ", "set HOME and run the command again"));
    };
    let bundle = write_launcher_bundle(&home.join("Applications"))?;
    // The linker signs programs, not bundles; without a signature codesign calls a bundle
    // invalid, as the cmail-trial.rb formula found. A script bundle still opens unsigned, so a
    // signing failure is warned about, not fatal. The output is captured: a refresh re-signs
    // silently, and a failure's reason reaches the warning.
    match std::process::Command::new("codesign").args(["--force", "--sign", "-"]).arg(&bundle).output() {
        Ok(output) if output.status.success() => {}
        Ok(output) => eprintln!(
            "warning: could not ad-hoc sign {} — the bundle still opens ({})",
            bundle.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ),
        Err(error) => {
            eprintln!("warning: could not ad-hoc sign {} — the bundle still opens ({error})", bundle.display())
        }
    }
    if app_program().is_none() {
        eprintln!("warning: {PROGRAM} was not found next to cmail or on PATH, so the launcher opens nothing until it is installed");
    }
    println!("Created {} — open it to start cmail.", bundle.display());
    println!("It resolves cmail when it runs, so it keeps working across brew upgrades; run this command again to refresh it.");
    Ok(())
}

/// Write the launcher bundle under `applications`, creating what is missing; re-running
/// overwrites the launcher, the icon and the property list. Platform-neutral — the macOS gate and the
/// signing live in [`install_launcher`] — so this is unit-tested on every platform.
fn write_launcher_bundle(applications: &Path) -> Result<PathBuf> {
    let bundle = applications.join(BUNDLE);
    let contents = bundle.join("Contents");
    let macos = contents.join("MacOS");
    fs::create_dir_all(&macos).map_err(|error| io_failure("create", &macos, error))?;
    let launcher = macos.join(LAUNCHER);
    fs::write(&launcher, LAUNCHER_SCRIPT).map_err(|error| io_failure("write", &launcher, error))?;
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755))
        .map_err(|error| io_failure("make executable", &launcher, error))?;
    let resources = contents.join("Resources");
    fs::create_dir_all(&resources).map_err(|error| io_failure("create", &resources, error))?;
    let icon = resources.join(ICON);
    fs::write(&icon, ICON_BYTES).map_err(|error| io_failure("write", &icon, error))?;
    let plist = contents.join("Info.plist");
    fs::write(&plist, INFO_PLIST).map_err(|error| io_failure("write", &plist, error))?;
    Ok(bundle)
}

/// A runtime failure that names the path that could not be written and why.
fn io_failure(action: &str, path: &Path, error: std::io::Error) -> Error {
    Error::Fail(Problem::new(format!("could not {action} {}: {error}", path.display())))
}

/// The cmail-app that cmail opens: the one beside it, else the one on PATH.
fn app_program() -> Option<PathBuf> {
    beside_cmail().or_else(|| find_in_path(PROGRAM))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bundle_holds_an_executable_launcher_and_a_property_list() {
        let temp = tempfile::tempdir().unwrap();
        let bundle = write_launcher_bundle(&temp.path().join("Applications")).unwrap();
        let launcher = bundle.join("Contents").join("MacOS").join(LAUNCHER);
        assert!(launcher.is_file());
        let mode = fs::metadata(&launcher).unwrap().permissions().mode();
        assert_ne!(mode & 0o111, 0, "the launcher must be executable");
        let plist = fs::read_to_string(bundle.join("Contents").join("Info.plist")).unwrap();
        assert!(plist.contains("<key>CFBundleExecutable</key><string>cmail-launcher</string>"));
        assert!(plist.contains("<key>CFBundleIdentifier</key><string>io.github.luongnv89.cmail</string>"));
        assert!(plist.contains("<key>CFBundlePackageType</key><string>APPL</string>"));
        assert!(plist.contains(&format!("<key>CFBundleIconFile</key><string>{ICON}</string>")));
        let icon = fs::read(bundle.join("Contents").join("Resources").join(ICON)).unwrap();
        assert!(icon.starts_with(b"icns"), "the icon the property list names is in the bundle");
    }

    #[test]
    fn the_launcher_resolves_cmail_when_it_runs_and_stores_no_versioned_path() {
        assert!(LAUNCHER_SCRIPT.contains("command -v cmail"), "PATH lookup");
        assert!(LAUNCHER_SCRIPT.contains("/opt/homebrew/bin/cmail"));
        assert!(LAUNCHER_SCRIPT.contains("/usr/local/bin/cmail"));
        assert!(LAUNCHER_SCRIPT.contains("exec \"$cmail\" app"), "it opens cmail through cmail app");
        assert!(!LAUNCHER_SCRIPT.contains("Cellar"), "a versioned path would break on brew upgrade");
    }

    #[test]
    fn re_running_refreshes_the_bundle() {
        let temp = tempfile::tempdir().unwrap();
        let applications = temp.path().join("Applications");
        let first = write_launcher_bundle(&applications).unwrap();
        fs::write(first.join("Contents").join("MacOS").join(LAUNCHER), "edited").unwrap();
        let second = write_launcher_bundle(&applications).unwrap();
        assert_eq!(first, second);
        let launcher = second.join("Contents").join("MacOS").join(LAUNCHER);
        assert_eq!(fs::read_to_string(launcher).unwrap(), LAUNCHER_SCRIPT);
    }
}
