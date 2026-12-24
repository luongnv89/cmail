# Distribution

cmail ships as one self-contained binary per platform, built from the Rust crate
in this repository and published on [GitHub Releases](https://github.com/luongnv89/cmail/releases).
Each release also carries the desktop app, `cmail-app`, for the same four
platforms.
There are three supported ways to install it; all put a `cmail` command on PATH
and none of them runs setup, creates configuration, or touches DNS. Homebrew also
installs the desktop app, `cmail-app`, beside it.

| Route | Command | What it trusts |
|---|---|---|
| One-line installer | `curl -fsSL https://raw.githubusercontent.com/luongnv89/cmail/main/install.sh \| bash` | `install.sh` on `main`, the release archives, and the release's `SHA256SUMS`; installs `cmail` and, when the release has it, `cmail-app` |
| Homebrew tap | `brew install luongnv89/tap/cmail` | the formula in the tap and the tag's source archive (pinned by SHA-256); builds `cmail` and `cmail-app` with Rust |
| Reviewed checkout | `bash install.sh --local` or `cargo install --path .` | the checkout you reviewed and crates.io (pinned by `Cargo.lock`) |

## Release binaries

[`release.yml`](https://github.com/luongnv89/cmail/blob/main/.github/workflows/release.yml)
runs when a `vX.Y.Z` tag is pushed. It checks the tag against `Cargo.toml` and
`VERSION`, builds these targets, smoke-tests each binary, and publishes the
archives plus `SHA256SUMS` on the tag's GitHub release:

| Target | Built on | Notes |
|---|---|---|
| `x86_64-unknown-linux-musl` | ubuntu-latest | static; runs on any x86_64 Linux |
| `aarch64-unknown-linux-musl` | ubuntu-24.04-arm | static; runs on any arm64 Linux |
| `x86_64-apple-darwin` | macos-latest | Intel Macs |
| `aarch64-apple-darwin` | macos-latest | Apple silicon |

Each archive is `cmail-<target>.tar.gz` and contains `cmail`, `LICENSE` and
`README.md`. TLS is built in (rustls with bundled root certificates), so the
binary needs no OpenSSL or system libraries.

The same workflow builds the desktop app from `desktop/` with its own
`Cargo.lock`, checks that `cmail-app --version` prints the tag's version, and
publishes one archive per platform:

| Target | Built on | Notes |
|---|---|---|
| `x86_64-unknown-linux-gnu` | ubuntu-latest | x86_64 Linux; built against glibc 2.39 (Ubuntu 24.04) |
| `aarch64-unknown-linux-gnu` | ubuntu-24.04-arm | arm64 Linux; built against glibc 2.39 (Ubuntu 24.04) |
| `x86_64-apple-darwin` | macos-latest | Intel Macs |
| `aarch64-apple-darwin` | macos-latest | Apple silicon |

Each app archive is `cmail-app-<target>.tar.gz` and contains `cmail-app`,
`LICENSE` and `README.md`. The app links the cmail core and needs no `cmail`
beside it. Its Linux builds use glibc rather than the CLI's static musl, because
the app loads the X11, Wayland and OpenGL libraries of the desktop when it
starts, which a static program cannot do; desktop/README.md lists them.
`SHA256SUMS` lists every archive of both programs. The release is published
only when all eight builds succeed, so a failure in either program publishes
nothing. A tag with a suffix, such as `v0.9.0-beta.1`, is published as a
pre-release: the installer keeps giving the latest stable release unless
`--version` names the beta, and the Homebrew formula stays on the stable one.

`--locked` builds the app against `desktop/Cargo.lock`, which records the cmail
version too. When you change the version in `Cargo.toml` and `VERSION`, also
run `cargo update -p cmail --offline` in `desktop/`; the workflow and
`tests/release_test.py` refuse a lock file that names another version.

## The installer

[`install.sh`](https://github.com/luongnv89/cmail/blob/main/install.sh) detects
the OS and CPU (an x86_64 shell under Rosetta still gets the Apple-silicon
binary), downloads the matching archive from the latest release (or
`--version vX.Y.Z` / `CMAIL_VERSION`), verifies it against `SHA256SUMS`, checks
the binary runs, and then renames it into `~/.local/bin/cmail`
(`CMAIL_BIN_DIR` overrides). Nothing is installed if any step fails, and a
previous `cmail` keeps working.

It then installs the desktop app the same way, as `cmail-app` next to
`cmail`, where `cmail app` finds it. The app is optional, so none of its
failures stop the install or touch the CLI:

- `--cli-only` skips it.
- A release without a `cmail-app-<target>.tar.gz` line in `SHA256SUMS` (every
  release before 0.8.0) installs the CLI only, without trying the download.
  The script is served live from `main`, so it has to keep working with them.
- A failed download or checksum, an app that does not run (the Linux app needs
  glibc 2.39 or later), or an unrelated file or symlink at
  `~/.local/bin/cmail-app` prints a warning and skips the app.
- On Linux it looks up the window libraries in `ldconfig -p`. When some are
  missing it names them and the Ubuntu packages to install (see
  [Linux libraries](https://github.com/luongnv89/cmail/blob/main/desktop/README.md#linux-libraries)); the app stays
  installed, and the CLI works without them.

Other installer details:

- HTTPS only, including redirects. No sudo, no package manager, no shell
  profile edits; it prints the `PATH` line to add when needed.
- It replaces only a previous cmail (binary or the 0.3 Bash launcher). It
  refuses symlinks and unrelated files at the destination.
- Platforms without a prebuilt binary fall back to `cargo install --git`
  (`--from-source` forces this). That builds the CLI only; it says so and
  points to a release install or `--local` for the app.
- `--local` builds the checkout that contains the script with
  `cargo build --release --locked`, then `desktop/` the same way, and
  installs both (a failed app build is a warning). It needs a clone, so it
  does not work through `curl | bash`.
- Bash parses the whole script before running it, so a download cut short
  runs nothing. It works with macOS's Bash 3.2.

Checksums come from the same release as the archive, so they detect corrupted
or truncated downloads and mismatched assets; they are not an independent
signature. To avoid trusting `main`, download `install.sh`, read it, then run
it, or install a reviewed checkout.

## Homebrew tap

The formula lives in this repository at
[`packaging/homebrew/cmail.rb`](https://github.com/luongnv89/cmail/blob/main/packaging/homebrew/cmail.rb)
and is copied into the existing [`luongnv89/homebrew-tap`](https://github.com/luongnv89/homebrew-tap)
repository (next to its other formulae, such as `mcc`), which makes
`brew install luongnv89/tap/cmail` work. It builds both programs from the
tagged source with Rust (`depends_on "rust" => :build`, 1.95 or later for the
app): the `cmail` CLI and the `cmail-app` desktop app, so `cmail app` finds
the app next to `cmail`. It installs bash, zsh and fish completions generated by
`cmail completion`. On macOS it also makes an ad hoc signed
`$(brew --prefix cmail)/cmail-app.app` bundle; `cmail app --install-launcher`
puts a launcher in `~/Applications`. On Linux it depends on Homebrew's X11,
Wayland and `mesa` libraries, which the app loads when it starts; that keeps
about 3.2 GB installed on a machine without them (desktop/README.md,
"What takes the space"). Its `brew test` runs `cmail --version`, `config path`,
an offline `doctor`, `cmail-app --version` and `cmail-app --help` without
network access or a display, and on macOS verifies the bundle's signature.

The formula keeps its name and class, so `brew upgrade cmail` from 0.7.0 (CLI
only) installs the app as well. It needs a tag that contains `desktop/`, so it
builds from v0.8.0 on.

Publishing a release to the tap:

1. Push the `vX.Y.Z` tag and wait for the release workflow to publish the
   binaries of both programs.
2. Run `scripts/update-formula.sh vX.Y.Z` to set the formula's `url` and
   `sha256` from the tag's source archive.
3. Copy `packaging/homebrew/cmail.rb` to `Formula/cmail.rb` in
   `luongnv89/homebrew-tap`, add cmail to the tap README's formula table, then
   check it with
   `brew audit --strict --online cmail` and `brew install --build-from-source cmail`
   followed by `brew test cmail`.
4. Commit and push the tap.

This is a maintainer tap, not Homebrew/core. A core submission is possible now
that the project is MIT-licensed and has checksummed releases, but it needs
Homebrew's own review and notability criteria; none has been made.

## Upgrading from 0.3 and earlier

Earlier releases installed a Bash launcher at `~/.local/bin/cmail` and runtimes
under `~/.local/share/cmail`. Running the installer again replaces the launcher
with the binary and points out that the old runtime store can be deleted. The
configuration at `~/.config/cmail/.env` is the default location for 0.4, so it
keeps working. A source checkout's `./.env` is no longer read automatically:
move it there or pass `--config ./.env`.
