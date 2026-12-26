# cmail CLI guide (0.8.0)

Set up custom-domain receiving, inspect forwarding, and diagnose problems. Incoming mail is forwarded by Cloudflare to an inbox you already own. Sending is optional: a manual Gmail guide (`cmail send-as`), or Cloudflare Email Sending (`cmail sending enable`) so `cmail notify` can email your own inbox.

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/luongnv89/cmail/main/install.sh | bash
export PATH="$HOME/.local/bin:$PATH"   # only if the installer says it is not on PATH
cmail --version
cmail config init
cmail setup
```

The one-line command downloads the prebuilt cmail binary for your OS and architecture (macOS or Linux, x86_64 or arm64) from the GitHub release, verifies its SHA-256 checksum, and installs it to `~/.local/bin/cmail` without a clone or sudo. When the release includes the `cmail-app` desktop app, it installs that next to `cmail` as well; `--cli-only` skips it, and on Linux the installer names any graphics libraries the app is missing. Set `CMAIL_BIN_DIR` to install elsewhere, and put that directory on PATH. The installer never runs setup, contacts no email provider, and does not edit shell profiles.

With Homebrew, which also installs the `cmail-app` desktop app and shell completions:

```bash
brew install luongnv89/tap/cmail
```

To build a reviewed checkout instead (needs Rust and cargo), run this inside it:

```bash
bash install.sh --local      # or: cargo install --path .
```

`--local` builds this checkout, the CLI and the desktop app, and installs both to the same place, without provider access or configuration changes. Rerun the installer, `brew upgrade cmail`, or `--local` after pulling to update; existing configuration is preserved.

cmail does not use proxy settings (`HTTPS_PROXY`, `ALL_PROXY`) yet. It connects directly to `api.cloudflare.com` over HTTPS, so it needs direct internet access. The installer's download does follow your proxy settings.

Runtime requirements: none beyond the binary itself; cmail does not need Bash, curl or jq to run. gddy is needed only for opt-in GoDaddy automation (`REGISTRAR=godaddy`). The optional Google sending guide requires browser/account eligibility and separate delivery checks.

Configuration defaults to `~/.config/cmail/.env` (`$XDG_CONFIG_HOME/cmail/.env` when `XDG_CONFIG_HOME` is set); `cmail config path` prints the selected path. Earlier versions run from a checkout defaulted to the checkout's `.env`: pass `--config ./.env` or move that file to the default path.

## Commands

| Command | What it does |
|---|---|
| `cmail setup` | Guided receiving setup in a terminal |
| `cmail setup --domain DOMAIN` | Set up a further domain in a configuration file of its own |
| `cmail setup --dry-run` | Read-only provider inspection and plan with blockers |
| `cmail status` | Zone, routing, destinations, and rules report |
| `cmail` | With no command: same as `cmail list` for the configured domain; help until `DOMAIN` and the token are set |
| `cmail list [--domain DOMAIN]` | Every address on a domain, where it forwards, and the catch-all rule |
| `cmail forward ADDRESS --destination EMAIL` | Change where an existing address forwards, in a terminal |
| `cmail forward ADDRESS --save EMAIL` | Save an inbox for an address, together with its current one; changes no rule |
| `cmail forward ADDRESS` | Show an address's saved inboxes and switch to another, in a terminal |
| `cmail doctor` | Read-only dependency/config/authentication checks |
| `cmail doctor --offline` | Local checks without provider requests |
| `cmail send-as` | Optional manual Gmail sending guide |
| `cmail sending enable [--dmarc auto\|none\|reject]` | Onboard the domain to Cloudflare Email Sending with a separate sending-only token (`CF_SENDING_TOKEN`), in a terminal; never edits DNS |
| `cmail sending enable --dry-run` | Read-only Email Sending and DMARC plan |
| `cmail notify [MESSAGE] [--stdin] [--subject TEXT] [--to EMAIL] [--from LOCAL]` | Send a plain-text message to your own verified inbox with `CF_SENDING_TOKEN`; never prompts, so cron can run it |
| `cmail config init` | Create mode-600 configuration; preserve existing files |
| `cmail config show` | Effective settings, with secrets redacted |
| `cmail config check` | Validate settings and report readiness |
| `cmail config set KEY VALUE` | Atomically update a public setting |
| `cmail config set KEY --stdin` | Read one setting from stdin; required for secrets |
| `cmail config path` | Print the resolved configuration path |
| `cmail domains list` | Every domain's configuration file and whether it is ready |
| `cmail domains add DOMAIN` | Create a mode-600 configuration file for a domain; preserve an existing one |
| `cmail domains import FILE...` | Copy existing configuration files, each to the file for its `DOMAIN` |
| `cmail domains remove DOMAIN [--yes]` | Delete a domain's local configuration file; changes nothing at Cloudflare |
| `cmail app [--domain DOMAIN] [--install-launcher]` | Open the desktop app, `cmail-app`, when it is installed next to `cmail` or on `PATH`; `--domain` opens it with that domain selected; `--install-launcher` (macOS) creates a launcher app in `~/Applications` |
| `cmail completion bash\|zsh\|fish` | Print shell completions |
| `cmail help config set` | Help for any command path |

Every command accepts `--help`. `--version` prints the binary's version. Invalid extra arguments and unknown flags are errors. Long options accept `--option=value` or `--option value`; `--` ends option parsing. Short flags are individual arguments, such as `-v -c /path/config`.

## Configure and inspect

```bash
cmail config set DOMAIN example.com
cmail config set DEST_EMAIL owner@example.net
cmail config set ADDRESSES hello,contact
cmail config check
cmail setup --domain example.com --destination owner@example.net --addresses hello,contact
```

## Change where an address forwards

`cmail forward` moves an existing address to a new inbox. The address and its Cloudflare rule stay; only the destination changes. Run it in a terminal:

```bash
cmail forward hello --destination new@example.org
cmail forward hello@example.org --destination new@example.org --domain example.org
```

ADDRESS is a local part (`hello`) or `LOCAL@DOMAIN`. The domain is `DOMAIN` from the configuration unless you pass `--domain`. cmail reads the address's rule, shows `hello@example.com: old@example.net -> new@example.org` and asks before writing. It then updates the rule in place, keeping its name, matcher, priority and enabled state, and reads it back. After that, mail to the address goes to the new inbox and no longer to the old one. Test it from a different mailbox than the new destination.

Cloudflare forwards only to verified destination addresses, so the new inbox must be verified first. Nothing about the address changes until it is:

- **New inbox not registered yet:** cmail offers to register it, which sends Cloudflare's verification email, then stops. Click the link in that inbox (check Spam), then rerun the same `cmail forward` command. Until then the address keeps forwarding to the old inbox.
- **Registered but not verified:** cmail stops with the same next step and sends nothing. A missing or expired link can be resent from Cloudflare > Email > Email Routing > Destination addresses.

`DEST_EMAIL` in the configuration is updated only when the change is on the configured domain and every address in `ADDRESSES` then forwards to the new inbox. Otherwise cmail keeps `DEST_EMAIL` and names the addresses that still forward elsewhere. `cmail setup` checks every address against one `DEST_EMAIL`, so it reports those addresses as conflicting until they all forward to one inbox. Move each of them with `cmail forward`.

The configuration cannot hold some inboxes that Cloudflare accepts, such as `o'brien@example.net`. Forwarding to one works, but `DEST_EMAIL` keeps its old value, so `cmail setup` stops until the configured addresses forward to an inbox the configuration can hold.

An EMAIL that is not an email address, or that is the address itself, is refused (exit 2) before cmail contacts Cloudflare.

cmail refuses, without changing anything, when the address has no rule (create it with `cmail setup`). It also refuses when the address has more than one rule, a custom matcher, a Worker-managed rule, or an action other than a single forward. Change those in Cloudflare > Email > Email Routing > Routing rules. A disabled rule stays disabled, with a warning. If the address already forwards to the new inbox, nothing is written. `forward` has no `--dry-run` or JSON output; `cmail list` shows the current destinations.

### Switch between saved inboxes

When an address should go sometimes to one inbox and sometimes to another, save both once and then switch without typing them:

```bash
cmail forward hello --save work@example.org   # saves work@example.org and the current inbox
cmail forward hello                           # shows the saved inboxes and switches
```

If the rule is disabled, cmail shows its configured destination instead of marking it active. Switching changes that destination without enabling delivery.

`--save` changes no rule and asks nothing. Repeat it to save more inboxes. Even if the requested inbox is already saved, cmail adds the current inbox if it is missing. An unverified inbox can be saved. If cmail cannot store the current inbox because its name has characters such as `'`, it saves only the new one and prints the `--destination` command that returns to the current one.

`cmail forward hello` lists the saved inboxes as `verified`, `unverified` or `unregistered`, and marks the active one, read from the Cloudflare rule:

```text
Saved inboxes for hello@example.com:
  *  owner@example.net (verified), active
     work@example.org (verified)
hello@example.com: owner@example.net -> work@example.org
 ? Change where hello@example.com forwards? [y/N]
```

With several other inboxes it asks for a number first. An empty or invalid answer, or `n`, changes nothing and exits 1. With no other saved inbox it exits 2 and prints the `--save` command. Run the same command again to switch back. Choosing an inbox that is not verified follows the steps above, and the address keeps forwarding to the current inbox.

Switching affects `DEST_EMAIL` as described above. With one configured address, `DEST_EMAIL` follows each switch, and so does the default recipient of `cmail notify`. With several, `DEST_EMAIL` stays, and `cmail setup` stops on the switched address until you switch it back.

The inboxes are kept in `SAVED_INBOXES`, as `address:inbox,inbox` entries separated by one space. To remove an inbox, set the value without it; this replaces the whole value, so include every entry you want to keep (`cmail config show` prints the current one). An empty value removes them all:

```bash
cmail config set SAVED_INBOXES 'hello@example.com:owner@example.net,work@example.org sales@example.com:owner@example.net'
cmail config set SAVED_INBOXES ''
```

`--save` needs a configuration file and is refused (exit 3) while `SAVED_INBOXES` is set in the environment, even if empty. cmail 0.6.0 and older refuse a configuration file that contains this key, even with an empty value: delete the `SAVED_INBOXES` line before going back to one.

## Email Sending and notifications

`cmail sending enable` onboards DOMAIN to Cloudflare Email Sending. Run it in a terminal after `cmail setup`: it needs `DOMAIN` and `CF_ZONE_ID`. It uses a separate sending-only token, `CF_SENDING_TOKEN`, with one permission (Email Sending · Edit; Account Resources: the account that owns the domain; Zone Resources: the domain). If the token is not set, cmail lists the steps and reads it with hidden input; `cmail config set CF_SENDING_TOKEN --stdin` works too. It must not be `CLOUDFLARE_API_TOKEN`, which keeps its four permissions and is never sent to Email Sending. cmail shows the DNS records Cloudflare adds and the DMARC outcome, then asks before writing.

cmail never edits DNS. When `_dmarc.DOMAIN` has no record, Cloudflare adds `v=DMARC1; p=reject;`, and mail sent as @DOMAIN through other services (such as Gmail Send-as) then bounces. `--dmarc` chooses what happens:

- `auto` (default): asks whether you send as @DOMAIN from Gmail or another service.
- `none`: you add `v=DMARC1; p=none;` by hand; cmail waits for it in public DNS (up to `--wait-timeout`, default 1200 seconds) and never onboards while it is missing.
- `reject`: lets Cloudflare add `p=reject`.

`cmail sending enable --dry-run` (or `DRY_RUN=1`) prints the plan without writing, prompting or opening a browser.

`cmail notify` sends a plain-text message from `LOCAL@DOMAIN` to your own verified destination inbox, using only `CF_SENDING_TOKEN`. It never prompts, so cron can run it:

```bash
cmail notify "Backup finished"
df -h | cmail notify --stdin --subject "disk report"
cmail notify --to second@example.net --from alerts "Deploy done"
cmail notify --format json "ping"    # data: {message_id, delivered, queued}
```

The subject defaults to `cmail notification`, `--to` to `DEST_EMAIL`, and `--from` to `NOTIFY_FROM` or else the first `ADDRESSES` entry. On the Workers Free plan Cloudflare sends only to verified destination addresses, so with `CLOUDFLARE_API_TOKEN` set cmail refuses an unverified or unregistered recipient before sending. Without it, cmail warns and sends, and Cloudflare refuses an unverified recipient (HTTP 403, error code 10208).

## Registrar: manual (default) or GoDaddy (opt-in)

`REGISTRAR` (or `setup --registrar manual|godaddy`) selects how DNS delegation reaches Cloudflare. An explicit `--registrar` is saved like `--domain`.

- `manual` (default): bring a domain you already own at any registrar. Setup never runs gddy, never asks for GoDaddy authentication, and never buys a domain. It asks for DOMAIN if unset, verifies the Cloudflare token, and reuses the zone or creates it (zone creation needs Zone: Edit on the account's zones). Then it runs the `Registrar nameservers` step:
  - Zone already **active** on Cloudflare: no registrar or nameserver change is needed, and setup continues.
  - Zone **pending**: setup prints the exact Cloudflare-assigned nameservers and the migration warnings: copy web, MX, TXT, and other records into Cloudflare, and turn off DNSSEC/DS records at the registrar before switching. It then polls activation (bounded by `--wait-timeout`) while you replace **all** nameservers at your registrar. If the wait ends first, rerun `cmail setup`; completed steps are skipped. cmail itself never changes delegation in this mode.
- `godaddy`: opt-in automation through the [GoDaddy CLI](https://developer.godaddy.com/en/docs/api-users/cli/set-up) (`gddy`). Setup requires gddy, authenticates (browser OAuth or `GDDY_PAT`), picks a GoDaddy domain, and compares the current nameservers. It replaces them only after confirmation. This is the only mode that can offer a domain registration, and any charge still requires the exact domain typed at a terminal.

`cmail doctor` checks gddy and GoDaddy authentication only when `REGISTRAR=godaddy`. Without it, a missing gddy never fails doctor.

```bash
cmail setup --domain example.com                 # any registrar, manual nameservers
cmail setup --registrar godaddy                  # opt in to GoDaddy automation
cmail config set REGISTRAR godaddy               # make the opt-in persistent
```

## Configuration files

Configuration contains documented literal `KEY=value` assignments. Single/double quotes and literal backslash escapes are supported; shell commands and expansions are rejected. Files must be user-owned regular files with mode 600. Read-only commands do not repair permissions or create missing files. Use `config init` to create one; fix an existing file's permissions locally when instructed. Local parts (`ADDRESSES` entries, `NOTIFY_FROM`, the part of `DEST_EMAIL` and of each `SAVED_INBOXES` email before `@`, and the addresses given to `forward` and `notify --from`/`--to`) start with a letter or digit, use letters, digits and `. _ + -`, are at most 64 characters, and have dots only between other characters: `first.last` works, while `.hello`, `hello.` and `first..last` are refused. A saved value with misplaced dots fails `config check`.

Precedence: explicit command options → environment values → configuration file → defaults. An explicit empty environment value overrides a saved value. Operational environment names are `DOMAIN`, `DEST_EMAIL`, `ADDRESSES`, `NOTIFY_FROM`, `SAVED_INBOXES`, `REGISTRAR`, `GDDY_ENV`, `GDDY_PAT`, `CLOUDFLARE_API_TOKEN`, `CF_SENDING_TOKEN`, `CF_ACCOUNT_ID`, `CF_ZONE_ID`, and `DRY_RUN`.

Select a config with `--config PATH`; otherwise `CMAIL_CONFIG`, legacy `ENV_FILE`, and `${XDG_CONFIG_HOME:-~/.config}/cmail/.env` are tried in order. Global environment settings are `CMAIL_FORMAT`, `CMAIL_TIMEOUT`, `CMAIL_VERBOSE`, and `CMAIL_QUIET` (boolean settings use 0 or 1). Explicit global flags override those settings.

A domain can have a file of its own, `domains/<domain>.env` in the directory of the default file (normally `~/.config/cmail/domains/example.org.env`, with the domain in lowercase). It has the same format and the same safety checks. Every command that works on a domain takes `--domain example.org` and then uses that file, unless you chose a file with `--config`, `CMAIL_CONFIG` or `ENV_FILE`, or the default file has that `DOMAIN`. `--domain` also goes before an exported `DOMAIN`. The commands that error messages suggest for a domain's own file include `--config` with its path.

If the domain has no file of its own:

- `setup` creates it, unless the default file is missing or has no `DOMAIN` yet: then the domain goes there. The other files are not changed, and setup asks for the inbox and the token again. Before this version, setup replaced the domain in the default file; `cmail setup --config ~/.config/cmail/.env --domain example.org` still does. A preview creates nothing and uses the settings in the default file.
- `status`, `list` and `forward` use the default file, so they also work for another zone its token can read.
- `config init` creates it with `DOMAIN` set, and so does `domains add`. `config path` prints where it would be, and `doctor` reports it as missing.
- The other commands stop with exit 3 and say how to create it.

`config set` refuses to change a file that is for another domain than `--domain`. If the file has no `DOMAIN` yet, it also saves this one. `domains` and `completion` do not accept the option.

Environment values go before a domain's file as before any other, so a variable exported for one domain also applies to the next. When one replaces a value in a domain's file, cmail names the variable on stderr, never its value. It does not warn for the default file used without `--domain`.

`cmail domains` manages these files. It never contacts a provider and works on the default location, whatever `CMAIL_CONFIG` or `ENV_FILE` says; `--config` is refused (exit 2).

- `domains list` shows the default file and every file in `domains/`, as saved: exported variables are not counted. The state is `ready`; `incomplete`, when a required setting is empty; `invalid`, when commands would refuse the file or its `DOMAIN` is not the one in its name; or `unused`, when the default file is for the same domain. Piped, each record holds the domain, the state, `default` or `own`, the path and the reason. It exits 0 whatever the states are.
- `domains add DOMAIN` creates the file from the template with `DOMAIN` set. If the domain is already configured, it changes nothing and exits 0 (`"created": false` in JSON).
- `domains import FILE...` copies existing files, such as `.env-example.org` from a checkout. The domain comes from `DOMAIN` in the file, not from its name. The file must be a regular file you own with valid settings, but it can have any mode: the copy has mode 600, and cmail warns if other users may be able to read the original. The original is not changed. Every file is checked first, and nothing is imported if one is refused, for example because its domain is already configured.
- `domains remove DOMAIN` deletes only the domain's own local file, including the tokens in it. Nothing changes at Cloudflare, so mail is still forwarded. It asks first; without terminal input it needs `--yes`. It never deletes the default file.

Several programs can change one file at the same time, such as two terminals or the cmail-setup skill: each change waits for the one before it, so none is lost. `cmail forward --save` and the `DEST_EMAIL` update after `cmail forward` say when they start to wait. If another program keeps the file locked for 10 seconds, the change stops with exit 1 and saves nothing. The exception is the `DEST_EMAIL` update after `cmail forward`: the rule at Cloudflare has already changed, so forward only warns `could not save DEST_EMAIL=…`, saves nothing and still exits 0. Set it later with `cmail config set DEST_EMAIL`. This needs a file system that supports locks, and every program must be this version or newer: cmail 0.7.0 and older do not wait.

Explicit public setup options are saved after validation. Environment-only overrides remain temporary. Changing DOMAIN clears its saved CF_ZONE_ID so another domain's zone cannot be reused. IDs discovered by setup are saved for subsequent runs.

For secret input, use a private source without a value in the command arguments:

```bash
cmail config set CLOUDFLARE_API_TOKEN --stdin < /path/to/private/token
```

Stdin accepts one value, at most 4096 bytes, optionally followed by one newline. Multiline data and NUL are rejected. Empty values clear a setting. For hidden terminal token entry, use `cmail setup`. `config show` displays only secret presence and masks opaque values that may be misplaced credentials. The portable agent checker intentionally accepts a narrower literal subset.

## Preview and automation

```bash
cmail setup --dry-run --format json
cmail status --format json | jq '.data.rules'
cmail doctor --offline --format json
cmail --config ~/.config/cmail/work.env config check
```

Both `setup --dry-run` and legacy `DRY_RUN=1` preview the entire workflow in this version: no provider changes, purchases, configuration writes, browser launches, installations, or authentication flows. The preview needs valid existing Cloudflare credentials and reports the selected `registrar` in its JSON data. In manual mode it never runs gddy and has no GoDaddy blocker. Its `nameservers` action is `ready` when the zone is already active. It is `manual` and lists the assigned nameservers when the zone is pending, and `manual` with a note that setup prints them when no zone exists yet. With `REGISTRAR=godaddy` it uses a supplied `GDDY_PAT` for the GoDaddy delegation read. Without a PAT it reports that check as a blocker, since gddy can automatically start OAuth during a read. Guided setup supports browser OAuth. Read access does not establish every write permission.

A successfully generated preview exits 0 even when its `data.blockers` array is nonempty. Inspect blockers before setup. Actual setup, forward, send-as and sending enable require terminal stdin; running them with closed or piped stdin fails before writes. Agent runners must use a pseudo-terminal and relay prompts. GoDaddy nameserver replacement retains explicit confirmation. Any charge, such as a domain purchase (offered only with `REGISTRAR=godaddy`), always requires the exact domain name typed at an interactive terminal; no flag, environment variable, or piped input can approve it. Existing DNS/service records require migration review before delegation changes.

## Output and timing

Results go to stdout. Progress, prompts, warnings, and errors go to stderr. `--quiet` retains results and errors; `--verbose` adds redacted request context. They are mutually exclusive. On a terminal, status, list, doctor, domains list, config show/check, setup previews and `sending enable --dry-run` draw boxes with status marks (`●` ok, `▲` attention, `✗` failed). Boxes fit the terminal width: tables get a header row and a bar that counts ok, attention and failed items (for example `4/5 enabled`), and below 60 columns, such as a phone in portrait, each record stacks onto its own lines so no field is cut; below 30 columns the frame is dropped. Check lists (doctor, config check and both previews) keep every message and `next:` hint and count each state in the footer; `config show` marks required settings `●` set or `✗ missing`. Setup steps are numbered (`step 3/9`). Long setup waits (zone activation, destination verification, the `_dmarc` record) show one progress line with elapsed time against `--wait-timeout` when stderr is a terminal, and the usual notes otherwise. When stdout is piped, they print plain tab-separated records, one per line with no header, so they work with `cut`, `grep` and `awk`. `--format json` remains the stable scripting contract. A non-empty `NO_COLOR` or `--no-color` disables color; `FORCE_COLOR=1` styles output that is not a terminal (never JSON). Outside a UTF-8 locale, boxes use ASCII characters. `--no-browser` prints manual links; with `REGISTRAR=godaddy`, setup also requires an existing PAT in this mode to prevent automatic GoDaddy OAuth.

JSON is available for status, list, doctor, notify, domains, config show/check, setup previews, and `sending enable --dry-run`:

```json
{"schema_version":1,"command":"status","data":{"zone":{},"routing":{},"destinations":[],"rules":[]}}
```

`cmail list` answers "which addresses exist and where does each one forward?" for the configured domain, or with `--domain` for a domain that has its own configuration file or any other zone the token can read. Each forward destination is marked `verified`, `unverified` (Cloudflare will not deliver until the verification link is clicked) or `unregistered`. Each rule is shown as enabled or disabled, and the catch-all rule is listed separately:

```text
╭─┐example.com addresses┌───────────────────────────────────────╮
│ ●●●●●●●●●●✗✗✗✗✗✗✗✗✗✗  1/2 enabled                             │
│ address              forwards to                   state      │
│ contact@example.com  owner@example.net (verified)  ✗ disabled │
│ hello@example.com    owner@example.net (verified)  ● enabled  │
├───────────────────────────────────────────────────────────────┤
│ catch-all  drop  ✗ disabled                                   │
╰─┘2 addresses · 1 enabled└─────────────────────────────────────╯
```

On a terminal, a warning below the box says when no mail is forwarded because the domain is not active at Cloudflare or Email Routing is disabled.

Piped, the same command prints one record per address (address, destinations, state) and a final `catch-all` record:

```text
contact@example.com	owner@example.net (verified)	disabled
hello@example.com	owner@example.net (verified)	enabled
catch-all	drop	disabled
```

With `--format json`, `data.addresses[]` holds `address`, `rule_id`, `name`, `enabled`, `priority`, `matchers`, `actions` and `changeable` — whether the rule is one `cmail forward` would edit; forward actions also carry `destinations[]` with `email` and `state`. `data.catch_all` is `null` when the zone has no catch-all rule.

Status and list emit a complete result after all reads succeed. Doctor/config checks also emit their diagnostic report when checks fail, alongside a nonzero exit code. Help, version, completions, guided setup, and the sending guide use text output.

A successful setup prints addresses and actual elapsed wall time:

```text
Receiving is set up
  hello@example.com -> owner@example.net
  contact@example.com -> owner@example.net

Elapsed time: 2m 14s (134 seconds)
```

This is an illustrative example, not a measured live setup. The timer starts when setup begins and includes user prompts, provider requests, DNS activation, and verification waits. Failed/interrupted setup prints elapsed time on stderr. Preview JSON includes `data.elapsed_seconds`. Timing measures configuration, not delivery: send from another mailbox and confirm receipt independently.

`--timeout SECONDS` defaults to 30 for provider commands/HTTP requests. `setup --wait-timeout SECONDS` defaults to 1200 for each activation or verification polling stage and the interactive OAuth command. Polls use the remaining deadline for requests/sleeps; user input itself has no automatic deadline. Failed writes report uncertain outcomes so users can inspect provider state before retrying.

| Exit code | Meaning |
|---|---|
| 0 | Success / report generated |
| 1 | Runtime or diagnostic check failure |
| 2 | Invalid invocation or unavailable required terminal |
| 3 | Invalid/incomplete input or configuration |
| 130 | Interrupted with Ctrl+C |
| 143 | Terminated (SIGTERM) |

## Desktop app

`cmail app` starts `cmail-app`: the one next to `cmail` that cmail can run, else the one on `PATH`. Without one, `cmail app` exits 1 and says so. On Linux it needs a graphical session (`DISPLAY` or `WAYLAND_DISPLAY`); without one it exits 1, and the other commands work as before. `cmail --config FILE app` opens that file; otherwise the app uses the default file. The selector above the screens chooses a domain for the screens about one domain, or all of them; with one domain it is only its name. The app opens on the only domain, or on all of them; `cmail app --domain DOMAIN` opens it with that one selected, and exits 3 if it is not configured. With all domains selected, the Settings, Sending and Send as screens ask for one and load nothing, and the Health screen checks the default one. The app uses only its configuration files, never exported settings such as `DOMAIN`, `CLOUDFLARE_API_TOKEN`, `CMAIL_CONFIG` or `ENV_FILE`, and shows tokens only as set or not set. The Addresses screen shows the selected domain, or every configured one in a section of its own, each as `cmail list` does; a domain that cannot be loaded says why in its section. A panel beside the list changes where an address forwards, as `cmail forward` does on that file: to a typed inbox, to an inbox saved for the address, or it saves an inbox to switch to later. Each change is shown and asked first. An inbox Cloudflare does not know is registered only after a yes, which sends Cloudflare's verification email; the panel then says to click its link and try again. An inbox that is registered but not verified changes nothing, and the panel says how to verify it. Unlike `cmail forward --save`, saving an inbox asks first. The catch-all is shown but not changed. An address whose rule `cmail forward` would refuse is marked `(not changeable)` in the panel's address list; choosing it says why and keeps the Change, Save and Switch buttons off, naming the Cloudflare dashboard as the place to change the rule. The Inboxes screen shows the destination inboxes of every domain that `cmail domains list` shows, grouped by the Cloudflare account that owns the domain, because one verification covers every domain in that account. With a domain selected, it shows only the account of that domain: every inbox there, with the addresses of that domain only. Each inbox is `verified`, `unverified` or `unregistered`, and lists the addresses that forward to it, the catch-all included. When the token of a domain cannot list the inboxes of its account, the token of another configured domain in the same account is used. A domain that cannot be loaded is named with the reason. The screen only reads; it registers and verifies nothing. The Domains screen lists every file that `cmail domains list` shows with its setup state, its zone status and whether Email Routing is enabled, as `cmail status` reports them, and what needs attention: a file that is not ready, a zone that is not active, disabled routing, or a read that failed. A domain that cannot be read says why in its own row, and the others still show. That screen only reads too. The Health screen runs the checks of `cmail doctor` on the domain and shows each result with its next step; with Offline on, Cloudflare and GoDaddy are not asked, as with `cmail doctor --offline`. The Settings screen shows every setting and changes one with the checks of `cmail config set`. A token shows only as set or not set; a new one is typed into an empty masked field and is never shown. The Settings screen also imports existing `.env-*` files, given by their full paths, as `cmail domains import` does, into `domains/` beside the file. Each change asks first; No changes nothing. While the default files are those of v0.8.0, a banner above every screen offers what `cmail config migrate` does: it shows the same plan, asks, and writes the same files; Not now hides it until the app starts again. The Sending screen first shows the read-only plan of `cmail sending enable --dry-run` for the DMARC choice picked there (`auto`, `none` or `reject`, as `--dmarc` offers them): the DNS records Cloudflare adds and what happens to DMARC. Enable sending then onboards the domain as `cmail sending enable` does, with the same questions, each dialog showing what the core printed since the previous one; it needs `CF_SENDING_TOKEN` set on the Settings screen first. Send test message sends as `cmail notify` does, then offers the crontab command that sends the same message, with cmail's full path when the app finds it on its `PATH`, the file and `%` escaped for cron. A message that cannot be scheduled as typed — a line break in it, or a backslash right before a `%` — gets no command, and the screen says why and what to change. `--format json` is refused (exit 2), and so is `--domain` with `--install-launcher`. `cmail-app --version` prints the same version as `cmail --version`. `cmail app --install-launcher` (macOS) creates `~/Applications/cmail.app`, a launcher app that opens cmail: opening it runs `cmail app`. The launcher resolves cmail when it runs — on `PATH`, then in `/opt/homebrew/bin`, `/usr/local/bin` and `~/.local/bin` — and stores no versioned install path, so it keeps working across `brew upgrade`; running the flag again refreshes the bundle. Off macOS the flag exits 1 and says the bundle is macOS only.

## Shell completions

Homebrew installs completions automatically. The scripts are generated from the command tree, so they always match the installed version.

Bash, for the current shell (save/source the file from your shell profile to persist):

```bash
cmail completion bash > ~/.cmail-completion.bash
source ~/.cmail-completion.bash
```

Zsh: create `~/.zfunc`, save `cmail completion zsh > ~/.zfunc/_cmail`, then put `fpath=(~/.zfunc $fpath)` before `autoload -Uz compinit; compinit` in `.zshrc`.

Fish: create `~/.config/fish/completions`, then run `cmail completion fish > ~/.config/fish/completions/cmail.fish`. Completions never read private configuration or credentials.

## Development checks

```bash
make test    # cargo test, then the Python/Node suites against the built binary
make lint    # cargo fmt --check, cargo clippy -D warnings, shellcheck install.sh scripts/*.sh
make build   # release binary in target/release/cmail
```

Offline tests use a loopback Cloudflare API fixture, a fake gddy, temporary configuration, and temporary installation paths; they never contact providers. They require Rust/cargo, Python 3 and Node; lint also requires ShellCheck. CI runs macOS/Linux checks. See [distribution status](distribution.md) for publication decisions and the [GoDaddy CLI reference](https://developer.godaddy.com/en/docs/api-users/cli/reference) for provider command behavior.
