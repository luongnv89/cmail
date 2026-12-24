#!/usr/bin/env bash
# ============================================================================
# cmail installer: user-local, no sudo. Never runs setup or changes DNS.
# Usage: curl -fsSL https://raw.githubusercontent.com/luongnv89/cmail/main/install.sh | bash
# ============================================================================
set -euo pipefail
umask 022
# Bash parses this whole group before running any of it, so a download cut
# short during `curl ... | bash` fails to parse instead of running partially.
{
TOOL_NAME="cmail"
REPO_OWNER="luongnv89"
REPO_NAME="cmail"
REPO_URL="https://github.com/$REPO_OWNER/$REPO_NAME"
MARKER="free custom-domain email with Cloudflare Email Routing"
LEGACY_LAUNCHER="# cmail managed launcher v1"
APP_NAME="cmail-app"
APP_MARKER="Usage: cmail-app "
# Ubuntu packages for the libraries the app loads when its window opens (desktop/README.md).
APP_LINUX_PACKAGES="libx11-6 libx11-xcb1 libxcursor1 libxi6 libxkbcommon-x11-0 libgl1 libegl1"

if [ -t 1 ] && [ -z "${NO_COLOR:-}" ]; then
  RED=$'\033[0;31m' GREEN=$'\033[0;32m' YELLOW=$'\033[1;33m' BLUE=$'\033[0;34m' NC=$'\033[0m'
else
  RED='' GREEN='' YELLOW='' BLUE='' NC=''
fi
info() { printf '%s[INFO]%s  %s\n' "$BLUE" "$NC" "$*"; }
ok()   { printf '%s[ OK ]%s  %s\n' "$GREEN" "$NC" "$*"; }
warn() { printf '%s[WARN]%s  %s\n' "$YELLOW" "$NC" "$*" >&2; }
err()  { printf '%s[ERR ]%s  %s\n' "$RED" "$NC" "$*" >&2; }
die()  { err "$@"; exit 1; }

usage() {
  cat <<'EOF'
Install the cmail command and the cmail-app desktop app for the current user
(no sudo).

Usage:
  curl -fsSL https://raw.githubusercontent.com/luongnv89/cmail/main/install.sh | bash
  bash install.sh [--version vX.Y.Z] [--from-source] [--cli-only]
  bash install.sh --local          # build and install this reviewed checkout (needs cargo)

Options:
  --version TAG   Install a specific release (default: latest; or CMAIL_VERSION)
  --cli-only      Install only the cmail command, not the desktop app
  --from-source   Build the release's cmail with cargo instead of downloading a
                  binary (the desktop app is not built this way)
  --local         Build both programs from the checkout containing this script
  -h, --help      Show this help

Environment:
  CMAIL_BIN_DIR   Install directory (default: ~/.local/bin)
  CMAIL_VERSION   Release tag, e.g. v0.4.0 (default: latest)

Downloads are verified against the release's SHA256SUMS before anything is
installed. The desktop app is optional: a release without it, or an app that
fails to download, verify or run, leaves the cmail command installed.
Configuration (~/.config/cmail/.env) is never created or changed.
EOF
}

detect_os() {
  local os
  os="$(uname -s | tr '[:upper:]' '[:lower:]')"
  case "$os" in
    linux*) echo linux ;;
    darwin*) echo macos ;;
    mingw*|msys*|cygwin*) die "Windows is not supported; use WSL and run this installer inside it" ;;
    *) die "Unsupported operating system: $os" ;;
  esac
}

detect_arch() {
  local arch
  arch="$(uname -m)"
  case "$arch" in
    x86_64|amd64) echo x86_64 ;;
    aarch64|arm64) echo aarch64 ;;
    *) echo "unsupported:$arch" ;;
  esac
}

# Release target triple, or empty when no prebuilt binary exists.
release_target() {
  local os="$1" arch="$2"
  # An x86_64 shell under Rosetta on Apple silicon should still get the native binary.
  if [ "$os" = macos ] && [ "$arch" = x86_64 ] \
    && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = 1 ]; then
    arch=aarch64
  fi
  case "$os:$arch" in
    linux:x86_64) echo x86_64-unknown-linux-musl ;;
    linux:aarch64) echo aarch64-unknown-linux-musl ;;
    macos:x86_64) echo x86_64-apple-darwin ;;
    macos:aarch64) echo aarch64-apple-darwin ;;
    *) echo "" ;;
  esac
}

# The app's triple: Linux builds use glibc (it loads graphics libraries), macOS the CLI's.
app_target() {
  case "$1" in
    *-unknown-linux-musl) echo "${1%-musl}-gnu" ;;
    *) echo "$1" ;;
  esac
}

# HTTPS only; plain HTTP is accepted solely for a loopback test server.
check_url() {
  case "$1" in
    https://*|http://127.0.0.1:*|http://localhost:*) ;;
    *) die "refusing non-HTTPS download URL: $1" ;;
  esac
}

download() {
  local url="$1" out="$2" progress=(--silent --show-error)
  check_url "$url"
  if command -v curl >/dev/null 2>&1; then
    [ ! -t 2 ] || progress=(--progress-bar)
    # A transfer under 1000 bytes/s for 15 s has stalled: with the retries it is
    # given up after about a minute.
    # Apple curl 8.14.1 exits 0 on an HTTP 404 when --fail and --retry are
    # combined, so a missing output file also counts as a failed download.
    curl --fail "${progress[@]}" --location --proto '=https,http' --proto-redir '=https' \
      --connect-timeout 15 --speed-limit 1000 --speed-time 15 --max-time 300 --retry 2 -o "$out" "$url" \
      && [ -f "$out" ]
  elif command -v wget >/dev/null 2>&1; then
    wget --quiet --https-only --tries=3 --timeout=15 -O "$out" "$url" 2>/dev/null \
      || wget --quiet --tries=3 --timeout=15 -O "$out" "$url"
  else
    die "curl or wget is required to download cmail"
  fi
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | cut -d' ' -f1
  else
    die "sha256sum or shasum is required to verify the download"
  fi
}

# A binary we may replace: ours (it embeds the help tagline) or the 0.3 Bash launcher.
is_cmail() {
  local file="$1" second=''
  [ -f "$file" ] || return 1
  { IFS= read -r _ && IFS= read -r second; } < "$file" 2>/dev/null || true
  [ "$second" = "$LEGACY_LAUNCHER" ] && return 0
  grep -qF "$MARKER" "$file" 2>/dev/null
}

# An app we may replace: ours embeds its usage line.
is_cmail_app() {
  [ -f "$1" ] && grep -qF "$APP_MARKER" "$1" 2>/dev/null
}

# Like check_destination, but a warning: the app is optional, the CLI is not.
app_destination_ok() {
  local target="$1"
  if [ -L "$target" ]; then
    warn "$target is a symlink (another package manager?); the desktop app was not installed"
    return 1
  fi
  if [ -e "$target" ] && ! is_cmail_app "$target"; then
    warn "$target exists and is not cmail-app; the desktop app was not installed"
    return 1
  fi
}

check_destination() {
  local target="$1"
  [ ! -L "$target" ] || die "$target is a symlink (another package manager?); remove it or set CMAIL_BIN_DIR"
  if [ -e "$target" ] && ! is_cmail "$target"; then
    die "$target exists and is not cmail; remove it or set CMAIL_BIN_DIR"
  fi
}

release_base() {
  if [ -n "${CMAIL_RELEASE_URL:-}" ]; then
    echo "${CMAIL_RELEASE_URL%/}"
  elif [ -n "$VERSION" ]; then
    echo "$REPO_URL/releases/download/$VERSION"
  else
    echo "$REPO_URL/releases/latest/download"
  fi
}

# SHA256SUMS line for an asset, or empty.
expected_sum() {
  awk -v name="$1" '$2 == name || $2 == "*" name { print $1; exit }' "$2"
}

fetch_release() {
  local target="$1" work="$2" asset base expected actual retry
  asset="cmail-$target.tar.gz"
  base="$(release_base)"
  retry="check your connection and run the installer again"
  [ -z "$VERSION" ] || retry="check that $VERSION is listed at $REPO_URL/releases and that you are online, then run the installer again"
  info "Downloading $asset (${VERSION:-latest release})"
  download "$base/$asset" "$work/$asset" || die "download failed: $base/$asset (nothing was installed); $retry"
  download "$base/SHA256SUMS" "$work/SHA256SUMS" || die "checksum download failed: $base/SHA256SUMS (nothing was installed); $retry"
  expected="$(expected_sum "$asset" "$work/SHA256SUMS")"
  [ -n "$expected" ] || die "SHA256SUMS has no entry for $asset (nothing was installed)"
  actual="$(sha256_of "$work/$asset")"
  [ "$actual" = "$expected" ] || die "checksum mismatch for $asset (expected $expected, got $actual); nothing was installed. Run the installer again; if it repeats, report it at $REPO_URL/issues"
  ok "Checksum verified ($asset)"
  mkdir "$work/unpacked"
  tar -xzf "$work/$asset" -C "$work/unpacked" cmail 2>/dev/null \
    || die "release archive does not contain a cmail binary (nothing was installed)"
  if [ ! -f "$work/unpacked/cmail" ] || [ -L "$work/unpacked/cmail" ]; then
    die "release archive's cmail is not a regular file (nothing was installed)"
  fi
  BUILT="$work/unpacked/cmail"
}

# Sets BUILT_APP when the release has an app for this platform; never fails the
# install. Releases before 0.8.0 have no app, so SHA256SUMS decides whether to try.
fetch_app() {
  local target="$1" work="$2" asset base expected actual
  asset="cmail-app-$target.tar.gz"
  base="$(release_base)"
  expected="$(expected_sum "$asset" "$work/SHA256SUMS")"
  if [ -z "$expected" ]; then
    info "This release has no desktop app for this platform ($asset); installed the cmail command only"
    return 0
  fi
  info "Downloading $asset"
  if ! download "$base/$asset" "$work/$asset"; then
    warn "download failed: $base/$asset; the desktop app was not installed"
    return 0
  fi
  actual="$(sha256_of "$work/$asset")"
  if [ "$actual" != "$expected" ]; then
    warn "checksum mismatch for $asset (expected $expected, got $actual); the desktop app was not installed"
    return 0
  fi
  ok "Checksum verified ($asset)"
  mkdir "$work/unpacked-app"
  if ! tar -xzf "$work/$asset" -C "$work/unpacked-app" "$APP_NAME" 2>/dev/null \
    || [ ! -f "$work/unpacked-app/$APP_NAME" ] || [ -L "$work/unpacked-app/$APP_NAME" ]; then
    warn "$asset does not contain a cmail-app binary; the desktop app was not installed"
    return 0
  fi
  BUILT_APP="$work/unpacked-app/$APP_NAME"
}

build_source() {
  local work="$1" ref_args=()
  command -v cargo >/dev/null 2>&1 \
    || die "no prebuilt binary for this platform and cargo is missing; install Rust from https://rustup.rs and rerun"
  [ -z "$VERSION" ] || ref_args=(--tag "$VERSION")
  info "Building cmail from source with cargo (this can take a few minutes)"
  cargo install --git "$REPO_URL" ${ref_args[@]+"${ref_args[@]}"} --locked --root "$work/cargo" cmail \
    || die "cargo build failed (nothing was installed)"
  BUILT="$work/cargo/bin/cmail"
}

build_local() {
  local source_dir="$1"
  command -v cargo >/dev/null 2>&1 || die "--local needs cargo; install Rust from https://rustup.rs"
  [ -f "$source_dir/Cargo.toml" ] || die "--local must run from a cmail checkout (no Cargo.toml in $source_dir)"
  info "Building this checkout with cargo"
  # --target-dir overrides CARGO_TARGET_DIR and cargo's own configuration, so the
  # binary installed below is the one this build wrote.
  cargo build --release --locked --manifest-path "$source_dir/Cargo.toml" --target-dir "$source_dir/target" \
    || die "cargo build failed (nothing was installed)"
  BUILT="$source_dir/target/release/cmail"
  [ "$CLI_ONLY" = 0 ] || return 0
  if [ ! -f "$source_dir/desktop/Cargo.toml" ]; then
    warn "this checkout has no desktop/ app; installing the cmail command only"
    return 0
  fi
  info "Building the desktop app with cargo"
  if cargo build --release --locked --manifest-path "$source_dir/desktop/Cargo.toml" \
    --target-dir "$source_dir/desktop/target"; then
    BUILT_APP="$source_dir/desktop/target/release/$APP_NAME"
  else
    warn "the desktop app did not build; installing the cmail command only"
  fi
}

# Copy next to the destination, check it runs, then rename over the old one.
activate() {
  local built="$1" bin_dir="$2" target candidate version
  target="$bin_dir/$TOOL_NAME"
  version="$("$built" --version 2>/dev/null)" || die "the built binary does not run on this machine (nothing was installed)"
  case "$version" in "cmail "*) ;; *) die "unexpected binary (it printed '$version'); nothing was installed" ;; esac
  mkdir -p "$bin_dir"
  check_destination "$target"
  candidate="$bin_dir/.cmail.new.$$"
  cp "$built" "$candidate"
  chmod 755 "$candidate"
  "$candidate" --version >/dev/null 2>&1 || { rm -f "$candidate"; die "installed copy does not run (previous cmail unchanged)"; }
  mv -f "$candidate" "$target"
  ok "$version installed to $target"
}

# Same steps as activate, but every failure is a warning and keeps the CLI.
activate_app() {
  local built="$1" bin_dir="$2" target candidate version
  target="$bin_dir/$APP_NAME"
  if ! version="$("$built" --version 2>/dev/null)"; then
    warn "the desktop app does not run on this machine (on Linux it needs glibc 2.39 or later); it was not installed"
    return 0
  fi
  case "$version" in
    "cmail-app "*) ;;
    *) warn "unexpected desktop app binary (it printed '$version'); it was not installed"; return 0 ;;
  esac
  app_destination_ok "$target" || return 0
  candidate="$bin_dir/.cmail-app.new.$$"
  if ! cp "$built" "$candidate" || ! chmod 755 "$candidate" \
    || ! "$candidate" --version >/dev/null 2>&1; then
    rm -f "$candidate"
    warn "installed copy of the desktop app does not run (previous cmail-app unchanged)"
    return 0
  fi
  mv -f "$candidate" "$target"
  ok "$version installed to $target; open it with: cmail app"
  APP_INSTALLED=1
}

# When this run installed no app, one from an earlier install stays: say so if its
# version is not cmail's.
warn_kept_app() {
  local bin_dir="$1" app="$1/$APP_NAME" version app_version
  if [ -L "$app" ] || ! is_cmail_app "$app"; then return 0; fi
  version="$("$bin_dir/$TOOL_NAME" --version 2>/dev/null)" || return 0
  app_version="$("$app" --version 2>/dev/null)" || app_version="$APP_NAME (unknown version)"
  [ "${app_version#"$APP_NAME "}" != "${version#"$TOOL_NAME "}" ] || return 0
  warn "$app_version was kept at $app and does not match $version; to update it, install a release that has the desktop app, without --cli-only; to remove it, delete that file"
}

# True when a PATH entry is this directory, also through a symlink or with a trailing slash.
on_path() {
  local dir rest="${PATH:-}:"
  while [ -n "$rest" ]; do
    dir="${rest%%:*}" rest="${rest#*:}"
    case "$dir" in /*) [ ! "$dir" -ef "$1" ] || return 0 ;; esac
  done
  return 1
}

# The app loads its window libraries only when it opens, so --version cannot
# find missing ones; ask the dynamic linker's cache instead.
check_app_libraries() {
  local ldconfig='' cache lib missing='' candidate
  for candidate in "$(command -v ldconfig 2>/dev/null || true)" /sbin/ldconfig /usr/sbin/ldconfig; do
    if [ -n "$candidate" ] && [ -x "$candidate" ]; then ldconfig="$candidate"; break; fi
  done
  if [ -z "$ldconfig" ] || ! cache="$("$ldconfig" -p 2>/dev/null)"; then
    info "Could not check the desktop app's graphics libraries; on Ubuntu or Debian it needs: $APP_LINUX_PACKAGES"
    return 0
  fi
  for lib in libX11.so.6 libX11-xcb.so.1 libXcursor.so.1 libXi.so.6 libxkbcommon-x11.so.0; do
    grep -qF "$lib " <<<"$cache" || missing="$missing $lib"
  done
  if ! grep -qF "libGL.so.1 " <<<"$cache" && ! grep -qF "libEGL.so.1 " <<<"$cache"; then
    missing="$missing libGL.so.1"
  fi
  if [ -n "$missing" ]; then
    warn "The desktop app needs libraries this system lacks:$missing"
    warn "On Ubuntu or Debian install them with: sudo apt install $APP_LINUX_PACKAGES"
    warn "The cmail command works without them."
  fi
}

main() {
  local mode=release arg bin_dir real writable os arch target script_path source_dir
  VERSION="${CMAIL_VERSION:-}"
  CLI_ONLY=0
  while [ "$#" -gt 0 ]; do
    arg="$1"; shift
    case "$arg" in
      -h|--help) usage; exit 0 ;;
      --local) mode=local ;;
      --from-source) mode=source ;;
      --cli-only) CLI_ONLY=1 ;;
      --version)
        [ -n "${1:-}" ] || die "--version needs a release tag such as v0.4.0"
        VERSION="$1"; shift ;;
      --version=*)
        VERSION="${arg#*=}"
        [ -n "$VERSION" ] || die "--version needs a release tag such as v0.4.0" ;;
      *) die "unknown argument: $arg (see --help)" ;;
    esac
  done
  if [ -n "$VERSION" ]; then
    case "$VERSION" in v*) ;; *) VERSION="v$VERSION" ;; esac
    grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$' <<<"$VERSION" \
      || die "invalid release tag: $VERSION (expected vX.Y.Z)"
  fi
  [ -n "${HOME:-}" ] || die "HOME must be set"
  bin_dir="${CMAIL_BIN_DIR:-$HOME/.local/bin}"
  case "$bin_dir" in /*) ;; *) die "CMAIL_BIN_DIR must be an absolute path" ;; esac
  while [ "$bin_dir" != / ] && [ "${bin_dir%/}" != "$bin_dir" ]; do bin_dir="${bin_dir%/}"; done
  if [ -L "$bin_dir" ]; then
    real="$(cd "$bin_dir" 2>/dev/null && pwd -P)" || real="a directory that is not a symlink"
    die "refusing symlinked install directory: $bin_dir; set CMAIL_BIN_DIR to $real (nothing was installed)"
  fi
  [ ! -e "$bin_dir" ] || [ -d "$bin_dir" ] || die "not a directory: $bin_dir"
  # Find out before a download or a build that the directory, or the nearest
  # existing one it would be created in, cannot be written.
  writable="$bin_dir"
  while [ ! -e "$writable" ]; do writable="$(dirname "$writable")"; done
  if [ ! -d "$writable" ] || [ ! -w "$writable" ] || [ ! -x "$writable" ]; then
    die "cannot write to $writable; set CMAIL_BIN_DIR to a directory you own (nothing was installed)"
  fi
  check_destination "$bin_dir/$TOOL_NAME"

  info "Installing $TOOL_NAME"
  os="$(detect_os)"
  arch="$(detect_arch)"
  target="$(release_target "$os" "$arch")"
  info "OS: $os | Arch: ${arch#unsupported:} | Target: ${target:-none (build from source)}"

  WORK="$(mktemp -d)"
  trap 'rm -rf "${WORK:-}"' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  BUILT=''
  BUILT_APP=''
  APP_INSTALLED=0
  if [ "$mode" = local ]; then
    [ -z "$VERSION" ] || die "--version applies to release installs; omit it with --local"
    # A piped script has no file path, so there is no checkout to build.
    script_path="${BASH_SOURCE[0]:-}"
    if [ -z "$script_path" ] || [ ! -f "$script_path" ]; then
      die "--local needs a cloned checkout: run bash install.sh --local inside it"
    fi
    source_dir="$(cd "$(dirname "$script_path")" && pwd)"
    build_local "$source_dir"
  elif [ "$mode" = source ] || [ -z "$target" ]; then
    [ -n "$target" ] || warn "No prebuilt binary for $os/${arch#unsupported:}; building from source"
    build_source "$WORK"
    [ "$CLI_ONLY" = 1 ] || info "The desktop app is not built from source; use a release install or bash install.sh --local for it"
  else
    for tool in tar awk; do
      command -v "$tool" >/dev/null 2>&1 || die "$tool is required to install cmail"
    done
    fetch_release "$target" "$WORK"
  fi
  activate "$BUILT" "$bin_dir"
  if [ "$CLI_ONLY" = 1 ]; then
    info "--cli-only: the desktop app was not installed"
  else
    [ "$mode" != release ] || [ -z "$target" ] || fetch_app "$(app_target "$target")" "$WORK"
    [ -z "$BUILT_APP" ] || activate_app "$BUILT_APP" "$bin_dir"
    if [ "$APP_INSTALLED" = 1 ] && [ "$os" = linux ]; then
      check_app_libraries
    fi
  fi
  [ "$APP_INSTALLED" = 1 ] || warn_kept_app "$bin_dir"

  if [ -d "$HOME/.local/share/cmail" ] && [ -f "$HOME/.local/share/cmail/.cmail-install" ]; then
    info "The old 0.3 runtime store $HOME/.local/share/cmail is no longer used; you may delete it"
  fi
  if on_path "$bin_dir"; then
    found="$(command -v cmail 2>/dev/null || true)"
    if [ -n "$found" ] && ! [ "$found" -ef "$bin_dir/cmail" ]; then
      warn "another cmail comes first on PATH: $found"
    fi
    info "PATH: $bin_dir is already on your PATH; run: cmail --version"
  else
    warn "$bin_dir is not on your PATH. Add this to ~/.zshrc or ~/.bashrc:"
    # Print a command for the user's shell without expanding this process's PATH.
    # shellcheck disable=SC2016
    printf '  export PATH=%q:"$PATH"\n' "$bin_dir"
  fi
  proxy_note="Proxy: cmail does not use HTTPS_PROXY or ALL_PROXY yet; it needs direct HTTPS access to api.cloudflare.com"
  if [ -n "${HTTPS_PROXY:-}${https_proxy:-}${ALL_PROXY:-}${all_proxy:-}" ]; then
    warn "$proxy_note"
  else
    info "$proxy_note"
  fi
  info "Installation did not run setup or change DNS. Next: cmail config init, then cmail setup"
  ok "Installation complete!"
}

main "$@"
exit
}
