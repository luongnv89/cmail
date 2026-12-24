#!/usr/bin/env bash
# shellcheck disable=SC2016  # fake uname/sysctl scripts expand their own $1
# Installer contracts against a loopback fake release; installs only into temp dirs.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SHELL_UNDER_TEST="${INSTALL_TEST_BASH:-bash}"
BIN="${CMAIL_BIN:-$ROOT/target/debug/cmail}"
[ -x "$BIN" ] || { printf 'build cmail first (cargo build)\n' >&2; exit 1; }
TMP="$(mktemp -d)"
SERVER_PID=''
cleanup() { [ -z "$SERVER_PID" ] || kill "$SERVER_PID" 2>/dev/null || true; rm -rf "$TMP"; }
trap cleanup EXIT

case "$(uname -s):$(uname -m)" in
  Linux:x86_64) NATIVE=x86_64-unknown-linux-musl APP_NATIVE=x86_64-unknown-linux-gnu ;;
  Linux:aarch64) NATIVE=aarch64-unknown-linux-musl APP_NATIVE=aarch64-unknown-linux-gnu ;;
  Darwin:x86_64) NATIVE=x86_64-apple-darwin APP_NATIVE=x86_64-apple-darwin ;;
  Darwin:arm64) NATIVE=aarch64-apple-darwin APP_NATIVE=aarch64-apple-darwin ;;
  *) printf 'SKIP: no release target for this machine\n'; exit 0 ;;
esac

# Fake release: CLI and app tarballs for the native target, a remapped macOS one
# and Linux x86_64 (faked with uname below), plus SHA256SUMS. The app is a stub
# carrying the usage line the installer recognises.
RELEASE="$TMP/release"
mkdir -p "$RELEASE/stage"
cp "$BIN" "$RELEASE/stage/cmail"
cat > "$RELEASE/stage/cmail-app" <<'EOF'
#!/bin/sh
# Usage: cmail-app [--config FILE]
case "$1" in --version|-V) echo "cmail-app 0.0.0-test" ;; esac
EOF
chmod 755 "$RELEASE/stage/cmail-app"
sum() { if command -v sha256sum >/dev/null; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi; }
for target in "$NATIVE" aarch64-apple-darwin x86_64-unknown-linux-musl; do
  tar -czf "$RELEASE/cmail-$target.tar.gz" -C "$RELEASE/stage" cmail
done
for target in "$APP_NATIVE" aarch64-apple-darwin x86_64-unknown-linux-gnu; do
  tar -czf "$RELEASE/cmail-app-$target.tar.gz" -C "$RELEASE/stage" cmail-app
done
: > "$RELEASE/SHA256SUMS"
for file in "$RELEASE"/*.tar.gz; do printf '%s  %s\n' "$(sum "$file")" "${file##*/}" >> "$RELEASE/SHA256SUMS"; done

PORT_FILE="$TMP/port"
# A plain socketserver skips HTTPServer.server_bind's getfqdn() reverse lookup,
# which can stall for many seconds on macOS runners; the port file is renamed in.
python3 - "$RELEASE" "$PORT_FILE" <<'EOF' &
import functools, http.server, os, socketserver, sys
class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass
class Server(socketserver.ThreadingTCPServer):
    daemon_threads = True
handler = functools.partial(Quiet, directory=sys.argv[1])
server = Server(('127.0.0.1', 0), handler)
with open(sys.argv[2] + '.tmp', 'w') as port_file:
    port_file.write(str(server.server_address[1]))
os.replace(sys.argv[2] + '.tmp', sys.argv[2])
server.serve_forever()
EOF
SERVER_PID=$!
for _ in $(seq 300); do [ -s "$PORT_FILE" ] && break; sleep 0.1; done
[ -s "$PORT_FILE" ] || { printf 'FAIL: loopback release server did not start within 30s\n' >&2; exit 1; }
URL="http://127.0.0.1:$(cat "$PORT_FILE")"

passed=0
fail() { printf 'FAIL: %s\n' "$1" >&2; [ ! -f "$TMP/out" ] || cat "$TMP/out" >&2; exit 1; }
pass() { passed=$((passed + 1)); printf 'PASS: %s\n' "$1"; }

# Run the installer with a fresh HOME; extra VAR=value words go to env.
fresh() { rm -rf "${TMP:?}/home"; mkdir -p "$TMP/home"; }
run() {
  env -i PATH="${TEST_PATH:-$PATH}" HOME="$TMP/home" CMAIL_RELEASE_URL="$URL" "$@" > "$TMP/out" 2>&1
}
installed="$TMP/home/.local/bin/cmail"
installed_app="$TMP/home/.local/bin/cmail-app"

fresh
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" || fail 'release install'
[ -x "$installed" ] || fail 'binary installed'
[ "$("$installed" --version)" = "$("$BIN" --version)" ] || fail 'installed version runs'
[ "$("$installed_app" --version)" = 'cmail-app 0.0.0-test' ] || fail 'app installed next to cmail'
[ "$(tail -n 1 "$TMP/out")" = '[ OK ]  Installation complete!' ] || fail 'last line'
grep -q 'Checksum verified' "$TMP/out" || fail 'checksum reported'
grep -q "Checksum verified (cmail-app-$APP_NATIVE.tar.gz)" "$TMP/out" || fail 'app checksum reported'
grep -q 'is not on your PATH' "$TMP/out" || fail 'PATH hint'
grep -q '^\[INFO\]  Proxy: cmail does not use HTTPS_PROXY' "$TMP/out" || fail 'proxy note'
[ ! -e "$TMP/home/.config/cmail" ] || fail 'config untouched'
pass 'release install verifies checksums, installs both programs and reports'

run env PATH="$TMP/home/.local/bin:$PATH" "$SHELL_UNDER_TEST" "$ROOT/install.sh" || fail 'reinstall'
grep -q 'already on your PATH' "$TMP/out" || fail 'PATH detected'
pass 'reinstall over an existing cmail'

# A trailing slash on the PATH entry or on CMAIL_BIN_DIR is the same directory.
run env PATH="$TMP/home/.local/bin/:$PATH" "$SHELL_UNDER_TEST" "$ROOT/install.sh" || fail 'PATH entry with a trailing slash'
grep -q 'already on your PATH' "$TMP/out" || fail 'PATH entry with a trailing slash detected'
if grep -q 'another cmail' "$TMP/out"; then fail 'trailing slash is not another cmail'; fi
run env PATH="$TMP/home/.local/bin:$PATH" CMAIL_BIN_DIR="$TMP/home/.local/bin/" "$SHELL_UNDER_TEST" "$ROOT/install.sh" \
  || fail 'CMAIL_BIN_DIR with a trailing slash'
grep -q 'already on your PATH' "$TMP/out" || fail 'CMAIL_BIN_DIR with a trailing slash detected'
if grep -q 'bin//cmail' "$TMP/out"; then fail 'doubled slash in the installed path'; fi
pass 'a trailing slash does not hide the install directory on PATH'

# The loopback release stays reachable because NO_PROXY exempts it.
run env HTTPS_PROXY=http://127.0.0.1:9 NO_PROXY=127.0.0.1 no_proxy=127.0.0.1 "$SHELL_UNDER_TEST" "$ROOT/install.sh" || fail 'install with proxy set'
grep -q '^\[WARN\]  Proxy: cmail does not use HTTPS_PROXY' "$TMP/out" || fail 'proxy warning'
pass 'proxy settings get a warning'

fresh
run "$SHELL_UNDER_TEST" -c "cat '$ROOT/install.sh' | $SHELL_UNDER_TEST" || fail 'piped install'
[ -x "$installed" ] || fail 'piped binary'
pass 'curl | bash style piped install'

fresh
run "$SHELL_UNDER_TEST" -c "head -c 2000 '$ROOT/install.sh' | $SHELL_UNDER_TEST" && fail 'truncated script must fail'
[ ! -e "$installed" ] || fail 'truncated script installed something'
pass 'truncated download runs nothing'

fresh
cp "$RELEASE/SHA256SUMS" "$TMP/sums"
# Change each hash's first digit (0 becomes 1, anything else 0) so it always differs.
sed -e 's/^0/1/' -e t -e 's/^[0-9a-f]/0/' "$TMP/sums" > "$RELEASE/SHA256SUMS"
if cmp -s "$TMP/sums" "$RELEASE/SHA256SUMS"; then fail 'checksums corrupted'; fi
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" && fail 'checksum mismatch must fail'
cp "$TMP/sums" "$RELEASE/SHA256SUMS"
grep -q 'checksum mismatch' "$TMP/out" || fail 'mismatch message'
grep -q 'Run the installer again; if it repeats, report it' "$TMP/out" || fail 'mismatch next step'
[ ! -e "$installed" ] || fail 'mismatch installed something'
pass 'checksum mismatch installs nothing'

fresh
run env CMAIL_RELEASE_URL="$URL/missing" "$SHELL_UNDER_TEST" "$ROOT/install.sh" && fail 'missing asset must fail'
grep -q "download failed: $URL/missing/cmail-.*nothing was installed" "$TMP/out" || fail 'download failure message'
grep -q 'check your connection' "$TMP/out" || fail 'download failure next step'
run env CMAIL_RELEASE_URL="$URL/missing" "$SHELL_UNDER_TEST" "$ROOT/install.sh" --version v9.9.9 && fail 'missing tag must fail'
grep -q 'check that v9.9.9 is listed at https://github.com/luongnv89/cmail/releases' "$TMP/out" || fail 'missing tag next step'
[ ! -e "$installed" ] || fail 'missing asset installed something'
pass 'missing release asset fails cleanly'

fresh
mv "$RELEASE/SHA256SUMS" "$TMP/sums"
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" && fail 'missing checksums must fail'
mv "$TMP/sums" "$RELEASE/SHA256SUMS"
grep -q "checksum download failed: $URL/SHA256SUMS (nothing was installed)" "$TMP/out" || fail 'checksum download failure message'
[ ! -e "$installed" ] || fail 'missing checksums installed something'
pass 'missing SHA256SUMS fails cleanly'

# Some curl builds exit 0 on an HTTP error without writing the file (#58).
fresh
mkdir -p "$TMP/silent-curl"
printf '#!/bin/sh\nexit 0\n' > "$TMP/silent-curl/curl"
chmod 755 "$TMP/silent-curl/curl"
TEST_PATH="$TMP/silent-curl:$PATH" run "$SHELL_UNDER_TEST" "$ROOT/install.sh" && fail 'curl without output must fail'
grep -q "download failed: $URL/cmail-.*nothing was installed" "$TMP/out" || fail 'curl without output message'
[ ! -e "$installed" ] || fail 'curl without output installed something'
pass 'curl exiting 0 without a file is a failed download'

fresh
run env CMAIL_RELEASE_URL="http://example.com/release" "$SHELL_UNDER_TEST" "$ROOT/install.sh" && fail 'plain http must fail'
grep -q 'refusing non-HTTPS' "$TMP/out" || fail 'https message'
pass 'non-HTTPS release URL refused'

fresh
mkdir -p "$TMP/home/.local/bin"
printf '#!/bin/sh\necho other tool\n' > "$installed"; chmod 755 "$installed"
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" && fail 'unmanaged file must be kept'
grep -q 'is not cmail' "$TMP/out" || fail 'unmanaged message'
grep -q 'other tool' "$installed" || fail 'unmanaged file changed'
rm -f "$installed"; ln -s /bin/sh "$installed"
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" && fail 'symlink must be kept'
grep -q 'symlink' "$TMP/out" || fail 'symlink message'
pass 'unmanaged files and symlinks are never replaced'

fresh
mkdir -p "$TMP/home/.local/bin" "$TMP/home/.local/share/cmail"
printf '#!/usr/bin/env bash\n# cmail managed launcher v1\nexec bash /old/cmail "$@"\n' > "$installed"
touch "$TMP/home/.local/share/cmail/.cmail-install"
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" || fail 'legacy upgrade'
"$installed" --version >/dev/null || fail 'legacy replaced by binary'
grep -q 'no longer used' "$TMP/out" || fail 'legacy store note'
pass 'upgrade replaces the 0.3 Bash launcher'

fresh
run env CMAIL_BIN_DIR="$TMP/custom bin" "$SHELL_UNDER_TEST" "$ROOT/install.sh" --version 0.4.0 || fail 'custom dir + version'
[ -x "$TMP/custom bin/cmail" ] || fail 'custom dir install'
run env CMAIL_BIN_DIR=relative "$SHELL_UNDER_TEST" "$ROOT/install.sh" && fail 'relative dir must fail'
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" --version latest && fail 'bad tag must fail'
grep -q 'invalid release tag' "$TMP/out" || fail 'bad tag message'
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" --version '' && fail 'empty tag must fail'
grep -q -- '--version needs a release tag' "$TMP/out" || fail 'empty tag message'
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" --version= && fail 'empty --version= must fail'
grep -q -- '--version needs a release tag' "$TMP/out" || fail 'empty --version= message'
pass 'CMAIL_BIN_DIR, --version and validation'

# An install directory that cannot be written stops before the download. Root can write anywhere.
if [ "$(id -u)" != 0 ]; then
  for dir in .local/bin .local; do
    fresh
    mkdir -p "$TMP/home/$dir"; chmod 555 "$TMP/home/$dir"
    status=0
    run "$SHELL_UNDER_TEST" "$ROOT/install.sh" || status=$?
    chmod 755 "$TMP/home/$dir"
    [ "$status" = 1 ] || fail "read-only $dir must fail"
    grep -q "cannot write to $TMP/home/$dir; set CMAIL_BIN_DIR.*nothing was installed" "$TMP/out" || fail "read-only $dir message"
    if grep -q 'Downloading' "$TMP/out"; then fail "read-only $dir downloaded first"; fi
  done
  pass 'an install directory that cannot be written stops before the download'
fi

# A symlinked install directory names the real one, and following that advice
# finds it on PATH through the symlink.
fresh
mkdir -p "$TMP/home/dotfiles/bin" "$TMP/home/.local"
ln -s ../dotfiles/bin "$TMP/home/.local/bin"
real_bin="$(cd "$TMP/home/dotfiles/bin" && pwd -P)"
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" && fail 'symlinked install directory must fail'
grep -qF "set CMAIL_BIN_DIR to $real_bin (nothing was installed)" "$TMP/out" || fail 'symlinked install directory next step'
run env PATH="$TMP/home/.local/bin:$PATH" CMAIL_BIN_DIR="$real_bin" "$SHELL_UNDER_TEST" "$ROOT/install.sh" || fail 'real directory installs'
grep -q 'already on your PATH' "$TMP/out" || fail 'PATH entry through a symlink detected'
pass 'a symlinked install directory names the real one'

# Platform mapping: a macOS arm64 machine downloads the aarch64-apple-darwin asset.
fresh
mkdir -p "$TMP/fake"
printf '#!/bin/sh\ncase "$1" in -s) echo Darwin ;; -m) echo arm64 ;; esac\n' > "$TMP/fake/uname"
printf '#!/bin/sh\necho 0\n' > "$TMP/fake/sysctl"
chmod 755 "$TMP/fake/uname" "$TMP/fake/sysctl"
TEST_PATH="$TMP/fake:$PATH" run "$SHELL_UNDER_TEST" "$ROOT/install.sh" || fail 'macos arm64 mapping'
grep -q 'cmail-aarch64-apple-darwin.tar.gz' "$TMP/out" || fail 'aarch64-apple-darwin asset'
grep -q 'cmail-app-aarch64-apple-darwin.tar.gz' "$TMP/out" || fail 'aarch64-apple-darwin app asset'
printf '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo riscv64 ;; esac\n' > "$TMP/fake/uname"
mkdir -p "$TMP/nocargo"
for tool in bash sh env cat tr cut awk grep mktemp rm mkdir dirname tail head; do
  ln -sf "$(command -v "$tool")" "$TMP/nocargo/$tool"
done
TEST_PATH="$TMP/fake:$TMP/nocargo" run "$SHELL_UNDER_TEST" "$ROOT/install.sh" && fail 'unsupported arch without cargo'
grep -q 'no prebuilt binary for this platform and cargo is missing' "$TMP/out" || fail 'unsupported arch message'
pass 'platform detection and unsupported-platform guidance'

fresh
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" --cli-only || fail 'cli-only install'
[ -x "$installed" ] || fail 'cli-only installs cmail'
[ ! -e "$installed_app" ] || fail 'cli-only installed the app'
grep -q 'cli-only: the desktop app was not installed' "$TMP/out" || fail 'cli-only message'
if grep -q 'cmail-app-' "$TMP/out"; then fail 'cli-only downloaded the app'; fi
pass '--cli-only installs only the CLI'

# The stub app's version (0.0.0-test) never matches the cmail under test.
fresh
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" || fail 'install before cli-only'
if grep -q 'was kept at' "$TMP/out"; then fail 'a new app is not a kept one'; fi
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" --cli-only || fail 'cli-only over an existing app'
grep -q "cmail-app 0.0.0-test was kept at $installed_app and does not match $("$BIN" --version);" "$TMP/out" || fail 'kept app warning'
[ -x "$installed_app" ] || fail 'cli-only removed the app'
[ "$(tail -n 1 "$TMP/out")" = '[ OK ]  Installation complete!' ] || fail 'kept app last line'
pass 'an app left from an earlier install at another version gets a warning'

# Releases before 0.8.0 have no app: SHA256SUMS without an app line.
fresh
cp "$RELEASE/SHA256SUMS" "$TMP/sums"
grep -v 'cmail-app-' "$TMP/sums" > "$RELEASE/SHA256SUMS"
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" || { cp "$TMP/sums" "$RELEASE/SHA256SUMS"; fail 'release without app'; }
cp "$TMP/sums" "$RELEASE/SHA256SUMS"
[ -x "$installed" ] || fail 'release without app installs cmail'
[ ! -e "$installed_app" ] || fail 'release without app installed an app'
grep -q 'This release has no desktop app' "$TMP/out" || fail 'no-app message'
[ "$(tail -n 1 "$TMP/out")" = '[ OK ]  Installation complete!' ] || fail 'no-app last line'
pass 'a release without an app file installs only the CLI'

fresh
cp "$RELEASE/SHA256SUMS" "$TMP/sums"
# Corrupt only the app lines; the CLI's checksum stays right.
awk '/cmail-app-/ { $1 = (substr($1, 1, 1) == "0" ? "1" : "0") substr($1, 2) } { print }' "$TMP/sums" > "$RELEASE/SHA256SUMS"
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" || { cp "$TMP/sums" "$RELEASE/SHA256SUMS"; fail 'app checksum mismatch keeps the CLI'; }
cp "$TMP/sums" "$RELEASE/SHA256SUMS"
grep -q 'checksum mismatch for cmail-app-.*desktop app was not installed' "$TMP/out" || fail 'app mismatch message'
[ -x "$installed" ] || fail 'app mismatch installs cmail'
[ ! -e "$installed_app" ] || fail 'app mismatch installed the app'
pass 'an app checksum mismatch skips the app and keeps the CLI'

fresh
mkdir -p "$TMP/home/.local/bin"
printf '#!/bin/sh\necho other tool\n' > "$installed_app"; chmod 755 "$installed_app"
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" || fail 'unrelated cmail-app keeps the CLI'
grep -q 'is not cmail-app' "$TMP/out" || fail 'unrelated app message'
grep -q 'other tool' "$installed_app" || fail 'unrelated cmail-app changed'
[ -x "$installed" ] || fail 'unrelated cmail-app still installs cmail'
pass 'an unrelated cmail-app is never replaced'

# Linux without the app's graphics libraries: both install, and the script names them.
fresh
printf '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo x86_64 ;; esac\n' > "$TMP/fake/uname"
cat > "$TMP/fake/ldconfig" <<'EOF'
#!/bin/sh
printf '2 libs found in cache\n'
printf '\tlibX11.so.6 (libc6,x86-64) => /usr/lib/libX11.so.6\n'
printf '\tlibEGL.so.1 (libc6,x86-64) => /usr/lib/libEGL.so.1\n'
EOF
chmod 755 "$TMP/fake/ldconfig"
TEST_PATH="$TMP/fake:$PATH" run "$SHELL_UNDER_TEST" "$ROOT/install.sh" || fail 'linux install without libraries'
grep -q 'cmail-app-x86_64-unknown-linux-gnu.tar.gz' "$TMP/out" || fail 'linux app uses the glibc target'
"$installed" --version >/dev/null || fail 'linux CLI installed'
grep -q 'needs libraries this system lacks: libX11-xcb.so.1 libXcursor.so.1 libXi.so.6 libxkbcommon-x11.so.0$' "$TMP/out" \
  || fail 'missing libraries named'
grep -q 'sudo apt install libx11-6 libx11-xcb1' "$TMP/out" || fail 'packages named'
[ "$(tail -n 1 "$TMP/out")" = '[ OK ]  Installation complete!' ] || fail 'linux last line'
cat > "$TMP/fake/ldconfig" <<'EOF'
#!/bin/sh
for lib in libX11.so.6 libX11-xcb.so.1 libXcursor.so.1 libXi.so.6 libxkbcommon-x11.so.0 libGL.so.1; do
  printf '\t%s (libc6,x86-64) => /usr/lib/%s\n' "$lib" "$lib"
done
EOF
TEST_PATH="$TMP/fake:$PATH" run "$SHELL_UNDER_TEST" "$ROOT/install.sh" || fail 'linux install with libraries'
if grep -q 'lacks' "$TMP/out"; then fail 'no warning when libraries exist'; fi
rm -f "$TMP/fake/ldconfig"
pass 'missing Linux libraries keep the CLI and name what the app needs'

# Warning branches of the app steps: each keeps the CLI and installs no app.
cp "$RELEASE/cmail-app-$APP_NATIVE.tar.gz" "$TMP/app.tar.gz"
cp "$RELEASE/SHA256SUMS" "$TMP/app-sums"
# Serve $1 as the native app archive, packed under the name $2, with a matching SHA256SUMS line.
serve_app() {
  rm -rf "$TMP/bad-app"; mkdir -p "$TMP/bad-app"
  cp "$1" "$TMP/bad-app/$2"; chmod 755 "$TMP/bad-app/$2"
  tar -czf "$RELEASE/cmail-app-$APP_NATIVE.tar.gz" -C "$TMP/bad-app" "$2"
  awk -v name="cmail-app-$APP_NATIVE.tar.gz" -v hash="$(sum "$RELEASE/cmail-app-$APP_NATIVE.tar.gz")" \
    '$2 == name { $1 = hash } { print }' "$TMP/app-sums" > "$RELEASE/SHA256SUMS"
}
restore_app() { cp "$TMP/app.tar.gz" "$RELEASE/cmail-app-$APP_NATIVE.tar.gz"; cp "$TMP/app-sums" "$RELEASE/SHA256SUMS"; }
# $1: case name, $2: extended regex the warning must match.
app_skipped() {
  [ -x "$installed" ] || fail "$1: cmail installed"
  [ ! -e "$installed_app" ] || fail "$1: app installed"
  grep -Eq "$2" "$TMP/out" || fail "$1: message"
  [ "$(tail -n 1 "$TMP/out")" = '[ OK ]  Installation complete!' ] || fail "$1: last line"
}

fresh
rm -f "$RELEASE/cmail-app-$APP_NATIVE.tar.gz"
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" || fail 'app download failure keeps the CLI'
restore_app
app_skipped 'app download failure' "download failed: $URL/cmail-app-$APP_NATIVE.tar.gz; the desktop app was not installed"
pass 'an app listed in SHA256SUMS but not served keeps the CLI'

fresh
printf '#!/bin/sh\necho unrelated\n' > "$TMP/other"
serve_app "$TMP/other" other
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" || fail 'archive without cmail-app keeps the CLI'
restore_app
app_skipped 'archive without cmail-app' "cmail-app-$APP_NATIVE.tar.gz does not contain a cmail-app binary"
pass 'an app archive without cmail-app keeps the CLI'

fresh
printf '#!/bin/sh\n# Usage: cmail-app [--config FILE]\nexit 1\n' > "$TMP/broken-app"
serve_app "$TMP/broken-app" cmail-app
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" || fail 'app that does not run keeps the CLI'
app_skipped 'app that does not run' 'the desktop app does not run on this machine'
printf '#!/bin/sh\n# Usage: cmail-app [--config FILE]\necho other 1.0\n' > "$TMP/broken-app"
serve_app "$TMP/broken-app" cmail-app
fresh
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" || fail 'unexpected app keeps the CLI'
restore_app
app_skipped 'unexpected app' "unexpected desktop app binary \(it printed 'other 1.0'\)"
pass 'an app whose --version fails or is wrong keeps the CLI'

fresh
mkdir -p "$TMP/home/.local/bin"
ln -s /bin/sh "$installed_app"
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" || fail 'cmail-app symlink keeps the CLI'
[ -L "$installed_app" ] && [ "$(readlink "$installed_app")" = /bin/sh ] || fail 'cmail-app symlink changed'
[ -x "$installed" ] || fail 'cmail-app symlink still installs cmail'
grep -q "$installed_app is a symlink (another package manager?); the desktop app was not installed" "$TMP/out" \
  || fail 'cmail-app symlink message'
pass 'a symlink at cmail-app is never replaced'

# Linux without ldconfig: the installer cannot check and lists the packages.
# install.sh also looks in /sbin and /usr/sbin, so this needs a host without them.
if [ -z "$(PATH="$TMP/fake:$PATH" command -v ldconfig 2>/dev/null || true)" ] \
  && [ ! -x /sbin/ldconfig ] && [ ! -x /usr/sbin/ldconfig ]; then
  fresh
  printf '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo x86_64 ;; esac\n' > "$TMP/fake/uname"
  TEST_PATH="$TMP/fake:$PATH" run "$SHELL_UNDER_TEST" "$ROOT/install.sh" || fail 'linux install without ldconfig'
  "$installed" --version >/dev/null || fail 'linux CLI installed without ldconfig'
  grep -q "Could not check the desktop app's graphics libraries; on Ubuntu or Debian it needs: libx11-6 libx11-xcb1" "$TMP/out" \
    || fail 'could-not-check note names the packages'
  [ "$(tail -n 1 "$TMP/out")" = '[ OK ]  Installation complete!' ] || fail 'no-ldconfig last line'
  pass 'Linux without ldconfig says it could not check and names the packages'
else
  printf 'SKIP: an ldconfig is on this host, so the no-ldconfig case cannot run\n'
fi

fresh
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" --help || fail 'help'
grep -q 'bash install.sh --local' "$TMP/out" || fail 'help mentions --local'
grep -q -- '--cli-only' "$TMP/out" || fail 'help mentions --cli-only'
run "$SHELL_UNDER_TEST" "$ROOT/install.sh" --bogus && fail 'unknown argument'
run "$SHELL_UNDER_TEST" -c "cat '$ROOT/install.sh' | $SHELL_UNDER_TEST -s -- --local" && fail 'piped --local must fail'
grep -q 'needs a cloned checkout' "$TMP/out" || fail 'piped --local message'
pass 'help, argument errors and piped --local'

# --local installs what this build wrote, not an older binary left in target/,
# when CARGO_TARGET_DIR points elsewhere. A fake cargo stands in for the builds.
fresh
CHECKOUT="$TMP/checkout"
mkdir -p "$TMP/fake-cargo" "$CHECKOUT/desktop/target/release" "$CHECKOUT/target/release"
cp "$ROOT/install.sh" "$CHECKOUT/install.sh"
touch "$CHECKOUT/Cargo.toml" "$CHECKOUT/desktop/Cargo.toml"
printf '#!/bin/sh\necho cmail 0.0.0-old\n' > "$CHECKOUT/target/release/cmail"
printf '#!/bin/sh\necho cmail-app 0.0.0-old\n' > "$CHECKOUT/desktop/target/release/cmail-app"
cat > "$TMP/fake-cargo/cargo" <<'EOF'
#!/bin/sh
out="$CARGO_TARGET_DIR" name=cmail
while [ "$#" -gt 0 ]; do
  case "$1" in
    --target-dir) out="$2"; shift ;;
    */desktop/Cargo.toml) name=cmail-app ;;
  esac
  shift
done
mkdir -p "$out/release"
printf '#!/bin/sh\necho %s 0.0.0-new\n' "$name" > "$out/release/$name"
chmod 755 "$out/release/$name"
EOF
chmod 755 "$TMP/fake-cargo/cargo" "$CHECKOUT/target/release/cmail" "$CHECKOUT/desktop/target/release/cmail-app"
TEST_PATH="$TMP/fake-cargo:$PATH" run env CARGO_TARGET_DIR="$TMP/shared-target" \
  "$SHELL_UNDER_TEST" "$CHECKOUT/install.sh" --local || fail 'local install with CARGO_TARGET_DIR'
[ "$("$installed" --version)" = 'cmail 0.0.0-new' ] || fail 'CARGO_TARGET_DIR: old cmail installed'
[ "$("$installed_app" --version)" = 'cmail-app 0.0.0-new' ] || fail 'CARGO_TARGET_DIR: old app installed'
pass '--local installs the new build when CARGO_TARGET_DIR is set'

if [ "${INSTALL_TEST_LOCAL:-1}" = 1 ] && command -v cargo >/dev/null; then
  fresh
  run env PATH="$PATH" CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" \
    "$SHELL_UNDER_TEST" "$ROOT/install.sh" --local || fail 'local build install'
  "$installed" --version >/dev/null || fail 'local binary runs'
  "$installed_app" --version | grep -q '^cmail-app ' || fail 'local app runs'
  # A second run replaces the real app binary, which must be recognised as ours.
  run env PATH="$PATH" CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" \
    "$SHELL_UNDER_TEST" "$ROOT/install.sh" --local || fail 'local reinstall'
  if grep -q 'is not cmail-app' "$TMP/out"; then fail 'real app recognised on reinstall'; fi
  grep -q 'cmail-app .* installed to' "$TMP/out" || fail 'local app reinstalled'
  pass '--local builds and installs both programs from the checkout'
fi

printf 'PASS: %s installer checks (%s)\n' "$passed" "$SHELL_UNDER_TEST"
