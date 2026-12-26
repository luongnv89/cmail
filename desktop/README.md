# cmail desktop trial

A small [egui](https://github.com/emilk/egui) window, `cmail-app`, with eight screens.
**Addresses** shows what `cmail list` reports for every domain
`cmail domains list` shows: each address, where it forwards and whether it is enabled.
Each domain has a section with its name as the heading, which shows as soon as that
domain has loaded. One that cannot be loaded says why in its section, and the others
still work. With a domain selected in the sidebar, the screen shows only that one, and
Reload reads only that one again. A click on an address opens a dialog that shows
every inbox registered in the domain's Cloudflare account, with the one it forwards to
now picked. Pick another, or type one, and **Forward to this inbox** changes it with the
settings and token of the address's own domain, as `cmail forward --destination` does.
Saving inboxes to switch between is for a terminal only. **Inboxes** shows the
destination inboxes of every domain `cmail domains list` shows, grouped by the
Cloudflare account that owns the domain (one verification covers every domain in
that account), with each inbox's state and the addresses that forward to it. With a
domain selected in the sidebar, it shows only the account of that domain: every inbox
there, with the addresses of that domain only. When the token of a domain cannot list
the inboxes of its account, the token of another configured domain there is used.
**Domains** lists every file `cmail domains list` shows with its setup state, its
zone status and its Email Routing, in the words of `cmail status`, and what needs
attention. A domain that cannot be read says why in its own row, and the others
still show.
The **domain selector** in the sidebar, above the screens, is for Addresses, Inboxes and
the screens about one domain: Health, Settings, Sending and Send as. It offers All domains and each configured
one, and reads them from the configuration files, not from Cloudflare. With one domain it
is only its name. With All domains selected, Settings, Sending and Send as ask for a
domain and load nothing, and Health checks the default one. Addresses and Inboxes show
the selected domain or all of them. Domains lists every domain, whichever is selected.
**Health** runs the checks of `cmail doctor` on the selected domain and shows each result
with its next step; with **Offline** on, it asks nothing of Cloudflare or GoDaddy, as
`cmail doctor --offline` does. **Settings** shows every setting and changes one with
the checks of `cmail config set`. A token shows only as set or not set: **Replace**
opens an empty masked field, which is emptied when you save, so a token is never
shown or read back. **Import** copies existing `.env-*` files, given by their full
paths, as `cmail domains import` does, into `domains/` beside your config. Each
change asks first, and No changes nothing. **Setup** sets up receiving for a domain
at any registrar in the nine steps of `cmail setup`, without a terminal; see
[The Setup screen](#the-setup-screen).
**Sending** first shows the read-only plan
of `cmail sending enable --dry-run`: the DNS records Cloudflare adds and what happens
to DMARC, for the DMARC choice picked there (`auto`, `none` or `reject`, as
`--dmarc` offers them). **Enable sending** then onboards the domain as
`cmail sending enable` does, asking the same questions, each dialog showing what the
core printed since the previous one. It needs
`CF_SENDING_TOKEN` set on the Settings screen first; `cmail sending enable` in a
terminal can also create one. **Send test message** sends a message as `cmail notify`
does, and then shows the crontab command that sends it again, with **Copy cron
command**. That command names `cmail` by its full path when the app finds it on its
`PATH`, always names the configuration file, and escapes `%`, because cron runs with
a short `PATH`, no `XDG_CONFIG_HOME`, and turns `%` into a line break. A message that
cannot be scheduled as typed — a line break in it, or a backslash right before a `%` —
gets no command, and the screen says why and what to change.
**Send as** shows the steps of `cmail send-as` as a checklist to tick, for sending from
your custom address in Gmail, with the pages to open and what to do when a step is
blocked. Above them it shows Google's notice that it will remove third-party "Send as"
starting January 2027. The steps come from the core, so they are the ones
`cmail send-as` prints, and the screen changes nothing.

The app links the cmail core (the `cmail` library crate) and loads every screen in its
own process. It uses only its configuration files, the one given and the domain
files in `domains/` beside it: settings exported in the
environment, such as `DOMAIN`, `CLOUDFLARE_API_TOKEN`, `CMAIL_CONFIG` or
`ENV_FILE`, are ignored. The sidebar shows the app's version, names the file and
says which tokens it sets, never their values. Every core operation runs on a worker thread; when it asks
something, the window shows a dialog with what the change replaces and the question,
and No, Escape or closing the window answers no. A closing window waits for a
change that was approved. An inbox Cloudflare does not know is registered only after a yes,
which sends Cloudflare's verification email; the dialog then says to click its link
and try again. An inbox that is registered but not verified changes nothing, and the
dialog says how to verify it. The catch-all is shown but not changed. The crate has its own
`Cargo.lock` and is not part of the CLI crate; the CLI's dependencies, minimum Rust
version and static Linux builds do not change.

## How it looks

The window follows the cmail website: black text on white, one gray for what is
secondary, and green only beside the screen shown. A sidebar groups the eight screens
by task (Receive mail, Your domains, Send mail, This app); each screen opens with a
serif heading, its status and **Reload** on the right, above a black line. In the
tables a status that failed or is blocked is red, one waiting on you or on Cloudflare
amber, and one that is off or not set gray; the word says the same, so colour is never
the only cue. Addresses and setting names are in monospace, and each screen's main
action (Start setup, Enable sending, Send test message, Save, Yes) is the one black
button; while setup runs, its nine steps also show as a strip of segments. Headings
use Source Serif 4 Display, the rest IBM Plex Sans, and commands and records IBM Plex
Mono. All three are under the SIL Open Font License and built into the app
([`assets/fonts`](assets/fonts)), so it looks the same on every system; they add
0.9 MB to it. The colours, type and spacing are in [`src/theme.rs`](src/theme.rs). The app icon is
drawn from [`assets/icon`](assets/icon) and [`assets/logo`](../assets/logo); the macOS bundles use
[`cmail.icns`](../src/commands/cmail.icns), made from the same files. The
window opens at 1040×680 and can be made as small as 720×420: under 900 points wide
the sidebar narrows.

## Run it

Needs Rust 1.95 or later. From the repository root:

```bash
cargo run --manifest-path desktop/Cargo.toml
```

This uses your default config file. Loading makes read-only Cloudflare requests; the
Addresses screen writes only after you answer yes, and the Settings screen changes the
file only after you answer Yes, as does the banner that
[moves the files of cmail 0.8.0](#moving-the-files-of-cmail-080). The Sending screen reads public DNS for the
domain's `_dmarc` record, onboards it only after you answer yes, and sends a test
message when you press its button. Add
`--config FILE` for another file, and `--domain DOMAIN` to open with that configured
domain selected; without it the app opens on the only one, or on all of them. A domain
that is not configured opens no window (exit 3). `cmail-app --version` prints the same version
as `cmail --version` and opens no window. With `cmail-app` installed next to
`cmail` or on `PATH`, `cmail app` opens it too.

## The Setup screen

Enter the domain, the inbox that receives the mail, the addresses to create
(`hello` unless you change it) and a Cloudflare API token, typed into a masked field.
The token stays in memory until setup has checked it with Cloudflare and saved it.
When the domain's file holds no token and other domains' files do, the form also
offers **Use the token saved for** those domains (#92): one choice for each
different token, named by the domains that share it. **Enter a new token** stays
the default, as a token for each domain is safer. The other files are read to list
the choices; the chosen token is read again when you press Preview or Start, is
never shown, and is saved for the new domain once Cloudflare has checked it. It
must also reach the new domain: a token made for specific zones passes that check,
then may fail at the zone step, where setup finds or adds the zone. Type a new
token then and continue.
The screen uses the file `cmail setup --domain` would use, relative to the app's
file (that file itself, or `domains/<domain>.env` beside it), and names it above the
form.

- **Preview** runs setup's read-only plan, as `cmail setup --dry-run` does: it
  creates no file, sends only reads and lists what setup would do.
- **Start setup** asks first, then runs the nine steps. The screen shows the step it
  is at and every line as it comes, such as the nameservers to set at your
  registrar while it waits for Cloudflare to activate the zone, then the addresses
  it set up.
- **Cancel setup** stops the run before its next step, or at once while it waits;
  what earlier steps saved is kept, and the screen says where it stopped.
- **Continue setup** replaces Start for a domain whose file exists, also after the
  app was closed: setup runs again on that file, with the inbox and addresses saved
  there, and skips every step that is already done. A token typed here is checked
  and saved in place of the saved one; when the file holds no token, one must be
  typed.

A new domain is at any registrar, whose nameservers you change yourself
(`REGISTRAR=manual`, the default), or at GoDaddy (`REGISTRAR=godaddy`), through
the `gddy` CLI:

- **Choose GoDaddy domain** signs in to GoDaddy (gddy opens the browser, and what
  it prints is shown on the screen), then lists the account's domains. Pick one, or take **Another name, to register**: the app
  checks it, asks before it gets a quote, shows the price and the agreements, and
  buys it only once you type its name exactly. The name then goes in the Domain
  field; choosing writes no file. While the choice runs, the form says it is off
  until the domain choice ends, and the stop button reads **Cancel choosing the
  domain**, not Cancel setup. `GDDY_ENV` and `GDDY_PAT` come from the app's
  own file (`GDDY_ENV` defaults to `prod`). If they change before you press
  **Start setup**, the app asks you to choose the domain again.
- **Start setup** then runs the nine steps with GoDaddy as the registrar. Before
  it changes the nameservers, it shows the current ones and Cloudflare's, and
  asks; **No** changes nothing at GoDaddy.

A domain whose file exists keeps the registrar saved there. The app looks for
`gddy` on its `PATH`, then in `~/.local/bin`, `/opt/homebrew/bin` and
`/usr/local/bin`, so it is found when the app is opened from Finder, whose
`PATH` has none of them. Error messages that point to setup point to this screen.

## When a pending domain becomes active

Nameserver changes can take 24–48 hours, longer than setup waits. While the app is
open, whichever screen is shown, it lists the configured domains every minute and
reads Cloudflare again for each zone that is pending, initializing or not read yet;
a zone that is active, or that needs attention, is not read again until setup runs
in the app. Each read is a GET. When a zone seen pending becomes active, a banner
above every screen says so, and a screen reader reads it out. **Continue setup
for** the domain puts it in the Setup screen's form and shows that screen, without
starting anything; **Open Domains** shows the Domains screen, whose row already
has the new status, and **Dismiss** clears the banner. What the app has seen is
kept in memory only, so a domain that became active while the app was closed
shows as active, without a banner.

## Moving the files of cmail 0.8.0

cmail 0.8.0 kept each domain in a file of its own. While the default files are still like
that, a banner above every screen offers what `cmail config migrate` does: one
`domains.json` with the settings of every domain, and the tokens in the `.env` beside it.

- **Show the plan** shows the plan that command prints and asks below it. No, Escape or
  closing the window changes nothing. If no file says which domain is the default one,
  that is asked first. It is off while a setup or another change runs.
- After Yes, the files are the ones `cmail config migrate` would write. Every screen
  reads its domains again, the same domain stays selected, and the banner says where the
  old files are: that backup holds your tokens.
- A run that stopped says why, and the banner stays to finish it. After a restart the app
  no longer offers that once `domains.json` is in use; `cmail config migrate` finishes it.
- **Not now** hides the banner until the app starts again.

As the command does, it moves only the default files, so with `--config` on a file
elsewhere there is no banner. The command also prints how to go back to 0.8.0, only in
the run that moves the files, and the app does not: to have that, use the command instead.

## Check it offline

```bash
cargo build
(cd desktop && cargo test && cargo build)
python3 desktop/tests/window_check.py                                    # macOS
xvfb-run -a dbus-run-session -- python3 desktop/tests/window_check.py    # Linux
```

`cargo test` includes the parity tests in [`src/parity.rs`](src/parity.rs) (#90). Each
takes one action through the app's own code and through the `cmail` built at the
repository root, each against its own loopback Cloudflare with a copy of the same
configuration file: changing where an address forwards, saving a setting, the Setup screen's Preview against
`cmail setup --dry-run` (only reads, and the file is left as it was), and its setup
run against `cmail setup` on a file that holds the token (the same rule created).
Both must send the same writes, with the same bodies and in the same order, ask the
same questions and leave the same file. The one difference allowed: the app asks
before it saves an inbox or a setting, or starts setup, and `cmail` does not. The Sending screen's actions have their own cases in `sending_cases()`
(#94): enabling sending with each DMARC choice, public DNS answered by the same
loopback server, and sending a test message with the arguments of the cron command
the screen copies. Another test checks that the screen's DMARC choices are the ones
`cmail sending enable --help` lists. Two more share one file: an inbox `cmail forward --save` saves shows in the
app when it loads again, and a setting and an inbox the app saves show in
`cmail config show`. An app task that adds an action adds its case to `cases()` there.
Moving the files of cmail 0.8.0 is compared with `cmail config migrate` over the whole
directory: the plan, the questions, and each file with its mode, the backup included.

The parity tests run `target/debug/cmail`, or the binary `CMAIL_BIN` names, and fail
when it is missing or older than `src/`, so run `cargo build` first; `make test-app`
does both. They need `python3`: [`tests/tty_answer.py`](tests/tty_answer.py) gives
`cmail` the terminal it asks at. CI runs the desktop tests, parity tests included, on
Linux for every pull request that changes the app or the core
([`desktop.yml`](../.github/workflows/desktop.yml)), and on macOS after a push to
`main`, or when started by hand
([`desktop-macos.yml`](../.github/workflows/desktop-macos.yml)).

`window_check.py` needs the CLI built (`cargo build`) only to compare versions. It
first checks `cmail-app --version` without a display, then opens the real window
against the loopback Cloudflare fixture with a temporary config, an empty `HOME`
and other values exported for `DOMAIN`, `CLOUDFLARE_API_TOKEN`, `CMAIL_CONFIG`
and `ENV_FILE`. It checks that the window opens,
loads, saves a picture of itself and exits, then reads the operating system's
accessibility tree while the window is open. With a second domain it also checks the
domain selector's name and value, and `--domain`. `--screenshot FILE` and
`--tree FILE` keep the results. `cmail-app --screenshot FILE --screen NAME` saves
another screen in the same way (`addresses`, `inboxes`, `domains`, `health`,
`settings`, `setup`, `sending` or `send-as`), to look at each one. On macOS the terminal needs the Accessibility
permission, and the window must stay on screen until the check ends. CI runs the
same check on Linux only; the packages it needs are in
[`.github/workflows/desktop.yml`](../.github/workflows/desktop.yml).

## Where it was opened (2026-12-16)

| System | Result |
|---|---|
| macOS 27.3, Apple silicon (launched by hand on one Mac, not in CI) | Opens, loads and exits; 1440×840 pixel window |
| Debian 13 arm64 container, Xvfb, Mesa software OpenGL | Opens, loads and exits; 720×420 pixel window |
| Ubuntu 22.04 and 24.04 arm64 containers, headless Wayland (Weston) | Opens, loads and exits |

Not tried: a Linux desktop session with a real screen, a Wayland desktop, an
Intel Mac, a graphics card on Linux.

## Screen reader support (checked 2026-12-17)

egui describes its widgets through [AccessKit](https://accesskit.dev), the
`accesskit` feature of `eframe`. No one has listened to the app with a screen
reader yet: the results below are what the operating system hands to one.
`window_check.py` checks the name, heading and table rows on both systems; CI runs
it on Linux.

| Check | Method | macOS 27.3 | Linux (Debian 13, Xvfb) |
|---|---|---|---|
| The window is in the accessibility tree | `ax_tree.swift` (AXUIElement), `atspi_tree.py` (AT-SPI) | Yes | Yes |
| Every address, destination and status is readable text | Same | Yes, `AXStaticText` | Yes, `label` |
| Reload is a named button | Same | Yes, `AXButton` | Yes, `button` |
| The window has a name | Same | Yes, `cmail` | Yes, a `frame` named `cmail` |
| The domain, or `Addresses` with several domains, is a heading | Same | Yes, role `Heading`, the name AccessKit gives it | Yes, `heading` |
| With several domains, each one is a heading and has a table of its own (#279) | Same | Not run yet | `heading`, and `table` `Addresses of DOMAIN`. Checked in CI |
| The domain selector has a name and a value (#277) | Same | Not run yet: `AXPopUpButton` with a title and a value, by AccessKit's source | `combo box` with a name; AT-SPI has no value for it, so the value is its description. Checked in CI |
| The addresses are a table with rows and columns | Same | Yes, `AXTable` `Addresses` of `AXRow` and `AXCell` | Yes, `table` `Addresses` of `table row`, `column header` and `table cell` |
| A finished or failed load is announced | The heading and the count or error are polite live regions that keep their place (`cargo test`) | Set; AccessKit turns a change into an announcement | Set; same |
| VoiceOver or Orca reads the window well | A person listening | **Not verified** | **Not verified** |

The macOS tree is built when something first asks for it, so the first read can
miss the content; a second read a second later had all of it. macOS lists no
window for the app while the window is off screen.

What this means for the decision on egui (#76): `egui::Grid`, used here, adds no
table information, so the window adds the table, row and cell roles and the
heading, live regions and window name itself (#106). A full app would do the
same. The domain selector is the first keyboard stop: Space or Return opens it, Up and Down
move through the domains, Return selects one and Escape closes it, and the selector gets
the focus back. Reload and each address are keyboard stops: Space or Return on an address opens
its dialog, and the address gets the focus back when the dialog closes. Reload keeps the focus through a reload started from the keyboard. Page Up, Page Down, Home and
End scroll the list; Left and Right scroll it sideways when the window is too
narrow or zoomed in for every column, except while a field is being typed in.

To finish the check, turn on VoiceOver (Command-F5) or Orca, open the window, move
through it and press Reload, then replace the "Not verified" cells.

## Homebrew trial (checked 2026-12-16)

[`packaging/homebrew/cmail-trial.rb`](../packaging/homebrew/cmail-trial.rb) builds
and installs the CLI and this window together. It is never published, and it is
keg-only, so an installed `cmail` stays as it is. The released formula,
[`packaging/homebrew/cmail.rb`](../packaging/homebrew/cmail.rb), now installs both
programs the same way (#97), with the bundle named `cmail-app.app`. From the
repository root:

```bash
# Install
brew tap-new --no-git cmail-trial/local
cp packaging/homebrew/cmail-trial.rb "$(brew --repository cmail-trial/local)/Formula/"
brew install cmail-trial/local/cmail-trial

# Open: uses your own config; it writes only after you approve a change
open "$(brew --prefix cmail-trial)/cmail trial.app"    # macOS
"$(brew --prefix cmail-trial)/bin/cmail-app"           # Linux

# Remove
HOMEBREW_NO_AUTOREMOVE=1 brew uninstall cmail-trial
brew untap cmail-trial/local
```

Without `HOMEBREW_NO_AUTOREMOVE=1`, `brew uninstall` also removes every formula on
the machine that was installed as a dependency and is no longer needed. That includes
a Rust that came with the trial.

Both programs were installed this way on macOS 27.3 (Apple silicon, by hand on one
Mac, not in CI) and in Ubuntu 22.04 and 24.04 arm64 containers. On all three
`brew test` passed, and the window opened and loaded the offline fixture. Not tried:
x86_64. There the linker leaves programs unsigned, so the formula signs `cmail` before
the bundle (#110). That was checked with unsigned x86_64 programs on Apple silicon,
not on an Intel Mac.

### Install time

| Machine | Rust already installed | Homebrew installs Rust too |
|---|---|---|
| MacBook, M1 Max, macOS 27.3, busy with other work (load 25 to 63 on 10 cores) | 73 and 81 s; 62 and 72 s with the crates already downloaded | **Not measured**: Rust was in use there. Downloading (581 MB) and unpacking (2.2 GB) Rust and its dependencies alone took 24 s |
| Ubuntu 24.04 container on the same Mac (10 CPUs, 8 GB), new Homebrew | 154 s, without the graphics libraries | 245 s in one command, graphics libraries included; 816 MB downloaded, 3.7 GB more on disk |
| Ubuntu 22.04 container, same limits | 123 s, without the graphics libraries; 122 s with them in place and the crates downloaded | 219 s in two steps, without the graphics libraries (about 40 s more) |

The connection was fast, about 34 MB/s. The window is about half of the build on
macOS (28 to 35 s, the CLI 31 to 34 s) and two thirds on Linux (76 to 99 s, the CLI
42 to 51 s). Homebrew provides Rust 1.100.1; the window needs 1.95.

### What takes the space

Not the app: the window was 7.7 MB before its fonts were built in, which add 0.9 MB,
and the CLI is 3 MB. The 3.7 GB above is what Homebrew
installs to build and run them. These are the installed sizes Homebrew publishes for
its arm64 Linux packages (2026-12-17); they add up to the measured total:

| Homebrew packages on Linux | Installed | After the build |
|---|---|---|
| `llvm` | 2.8 GB | **Stays**: `mesa` needs it to run, and `rust` to build |
| `mesa` and the other graphics libraries | 0.45 GB | Stays |
| `rust` and what only it needs | 0.5 GB | Can be removed |

- **On Linux about 3.2 GB stays** for as long as the app is installed, because the
  formula depends on Homebrew's `mesa`. A prebuilt app would save only the Rust part;
  saving the rest means not depending on that `mesa`.
- **On macOS** there are no graphics libraries to install. `rust` and `llvm` (2.2 GB
  with their dependencies) are used only for the build and can be removed. A prebuilt
  app would not need them at all.
- The released `cmail` formula also builds with `rust`, so the CLI alone already
  brings in `rust` and `llvm` on a machine without them.
- This comes from building with Homebrew, not from egui: Slint is written in Rust too.

### Does macOS warn about or block it?

No. It opened without a warning every time, from the terminal and with `open`.

| Check | Result |
|---|---|
| Quarantine attribute (`xattr -lr`) | None. macOS marks downloads with it, not programs built on the Mac |
| Signature (`codesign`) | Ad hoc, no developer named; valid, because the formula signs `cmail` and then the bundle, and `brew test` checks it. Unsigned, the bundle fails `codesign --verify` but opened all the same |
| Gatekeeper (`spctl --assess`) | Rejected: the app is not notarized. This did not stop it from opening |
| Started from the terminal, and with `open` | Opens; with `open`, the window list was also checked and had no system dialog |
| Double-clicked in Finder by a person | **Not verified**. `open -R` instead of `open` above shows it in Finder |

`open` and Finder start a bare program in a terminal, so the formula also makes a
small app bundle. A prebuilt app downloaded with a browser would carry the quarantine
attribute; that was not tried.

### Linux libraries

The build needs a C compiler and no extra libraries. The window loads these when it
starts; they were found by adding them one at a time to containers without any:

| Library | Ubuntu 24.04 package | Homebrew formula |
|---|---|---|
| `libX11`, `libX11-xcb` | `libx11-6`, `libx11-xcb1` | `libx11` |
| `libXcursor` | `libxcursor1` | `libxcursor` |
| `libXi` | `libxi6` | `libxi` |
| `libxkbcommon`, `libxkbcommon-x11` | `libxkbcommon-x11-0` | `libxkbcommon` |
| `libGL` on X11, `libEGL` on Wayland | `libgl1`, `libegl1` | `mesa` |
| `libwayland-client`, `libwayland-egl`, on Wayland only | `libwayland-client0`, `libwayland-egl1` | `wayland` |

- **The formula must depend on the Homebrew ones.** On Ubuntu 22.04 Homebrew installs
  its own glibc, and the window then searches Homebrew's directories only: with every
  Ubuntu package installed it still did not open. On 24.04 either column works.
- The Wayland rows are a minimum: they come from headless Weston, which has no keyboard
  or pointer. A Wayland desktop may need more, such as `libxkbcommon`.
- Without them the CLI still works. The window prints an error that names the missing
  library and exits 1.
- All of this used software OpenGL. Homebrew's `mesa` with a real graphics card was
  not tried.

### To decide: egui or Slint (#76)

Open; Luong decides. What there is to judge by:

- **Look:** the window on macOS, with made-up addresses.
  ![The window: a sidebar of screens beside a table of the addresses of example.com in black on white](trial-window.png)
- **Install:** [time](#install-time), [disk space](#what-takes-the-space), [macOS](#does-macos-warn-about-or-block-it) and
  [Linux libraries](#linux-libraries) above.
- **Screen readers:** [the text, a heading, a table and announcements are exposed](#screen-reader-support-checked-2026-12-17),
  and nobody has listened to it yet.
