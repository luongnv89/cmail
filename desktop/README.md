# cmail desktop trial

A small [egui](https://github.com/emilk/egui) window that shows what `cmail list`
reports for the domain in your config: each address, where it forwards and
whether it is enabled. It is a trial for v0.8.0 (#73) and is not released.

The window runs `cmail list --format json` and shows the answer. The CLI reads
the config and calls Cloudflare; the app itself never reads the config or a token,
it only passes your environment on to the CLI. The crate has its
own `Cargo.lock` and is not part of the CLI crate; the CLI's dependencies,
minimum Rust version and static Linux builds do not change.

## Run it

Needs Rust 1.95 or later. From the repository root:

```bash
cargo build
cargo run --manifest-path desktop/Cargo.toml -- --cmail target/debug/cmail
```

This uses your own config and makes read-only Cloudflare requests. Add
`--config FILE` for another config. Without `--cmail`, the app uses the `cmail`
next to it, then the one on `PATH`.

## Check it offline

```bash
cargo build
(cd desktop && cargo test && cargo build)
python3 desktop/tests/window_check.py                                    # macOS
xvfb-run -a dbus-run-session -- python3 desktop/tests/window_check.py    # Linux
```

`window_check.py` opens the real window against the loopback Cloudflare fixture
with a temporary config and an empty `HOME`. It checks that the window opens,
loads, saves a picture of itself and exits, then reads the operating system's
accessibility tree while the window is open. `--screenshot FILE` and
`--tree FILE` keep the results. On macOS the terminal needs the Accessibility
permission, and the window must stay on screen until the check ends. CI runs the
same check on Linux only; the packages it needs are in
[`.github/workflows/desktop.yml`](../.github/workflows/desktop.yml).

## Where it was opened (2026-12-16)

| System | Result |
|---|---|
| macOS 27.3, Apple silicon (launched by hand on one Mac, not in CI) | Opens, loads and exits; 1440×840 pixel window |
| Debian 13 arm64 container, Xvfb, Mesa software OpenGL | Opens, loads and exits; 720×420 pixel window |

Not tried: a Linux desktop session with a real screen, Wayland, an Intel Mac.

## Screen reader support (checked 2026-12-16)

egui describes its widgets through [AccessKit](https://accesskit.dev), the
`accesskit` feature of `eframe`. No one has listened to the app with a screen
reader yet: the results below are what the operating system hands to one.

| Check | Method | macOS 27.3 | Linux (Debian 13, Xvfb) |
|---|---|---|---|
| The window is in the accessibility tree | `ax_tree.swift` (AXUIElement), `atspi_tree.py` (AT-SPI) | Yes | Yes |
| Every address, destination and status is readable text | Same | Yes, `AXStaticText` | Yes, `label` |
| Reload is a named button | Same | Yes, `AXButton` | Yes, `button` |
| The window has a name | Same | Yes, `cmail` | **No**, the `frame` has no name |
| The domain is a heading | Same | **No**, plain text | **No**, plain text |
| The addresses are a table with rows and columns | Same | **No**, a flat list of texts | **No**, a flat list of texts |
| VoiceOver or Orca reads the window well | A person listening | **Not verified** | **Not verified** |

The macOS tree is built when something first asks for it, so the first read can
miss the content; a second read a second later had all of it. macOS lists no
window for the app while the window is off screen.

What this means for the decision on egui (#76): a screen reader is given all the
text in reading order, row by row, but not which address a status belongs to, and
it cannot jump by heading or table cell. `egui::Grid`, used here, adds no table
information, so a full app would have to add those roles itself. The addresses
are not keyboard stops either; only Reload is a control. Page Up, Page Down, Home
and End scroll the list.

To finish the check, turn on VoiceOver (Command-F5) or Orca, open the window, move
through it and press Reload, then replace the "Not verified" cells.
