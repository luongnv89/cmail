# Changelog

## Unreleased

- cmail has a logo: an @ sign whose letter a is an envelope. It is the icon of the
  app's window, of the `cmail.app` launcher and of the Homebrew app bundle, and it
  heads the README and every page of the website, which also has a favicon. Run `cmail app --install-launcher` again to give an existing
  launcher the icon.
- The app's Addresses screen lists the addresses of every configured domain, not only
  those of the default file's domain, and changes each one with the settings of its own
  domain. Each domain has a section, which shows as soon as that domain has loaded; one
  that cannot be loaded says why in its section. With a domain selected in the sidebar,
  the screen shows only that one, and Reload reads only that one again (#279).
- The Addresses tables take the whole width of the window. A click on an address, or
  Space or Return on it, opens a dialog to change where it forwards, in place of the
  panel that was always beside the table. The dialog lists every inbox registered in
  the domain's Cloudflare account to pick from, with one button, in place of typing an
  inbox and choosing between Change, Save and Switch. Saved inboxes stay in
  `cmail forward`. A change no longer warns that DEST_EMAIL stays because other
  addresses forward elsewhere; `cmail forward` still does.
- The app's sidebar shows the logo before the name, and below the screens the version
  that is running.
- The app works with `domains.json`. Health, Settings, Send as and Sending are about one
  domain, which the selector below chooses, and no longer say that the configuration is
  incomplete. A change is made for the domain on screen, also when another program has
  changed the default one since, and the cron command names the domain. On Settings, the question about a token
  says which domains use it. Setup continues a domain that is in `domains.json`,
  and on a fresh start it creates `.env` and `domains.json`, as `cmail setup` does. A
  problem of a domain that Settings does not edit names the domain beside the file
  (#275).
- The app keeps what each screen has read, and what is typed on it, apart for each
  domain. An answer that comes late is kept for the domain it was asked for, and a
  question names its domain. After a change, only the domains it affects are read
  again: its own, the ones that use a token that was replaced, and on Addresses the
  ones that share the account of an inbox that was not verified there. Domains are
  read at the same time, at most four at once. Continue setup in the banner no longer
  keeps the inbox, addresses and token typed for another domain (#276).
- The app's sidebar has a domain selector above the screens: All domains, or one of
  them. With one domain it is only its name. The app opens on all of them, on the only
  one, or on the one given with `--domain`, which `cmail app` and `cmail-app` now take.
  With all of them selected, Settings, Sending and Send as ask for a domain and load
  nothing, and Health checks the default one and says so. Domains lists every domain,
  whichever is selected (#277).
- With a domain selected in the sidebar, the app's Inboxes screen shows only the Cloudflare
  account of that domain, with every inbox there and only that domain's own addresses
  under Used by, and Reload reads again only the domains of that account and those that
  could not be loaded. With all of them selected it is as before. A domain whose token
  cannot list the inboxes of its account now shows those that the token of another domain
  in the account can list; it was not loaded before (#280).
- In the app, a screen, or a domain on it, opens at its top the first time, also when the
  one shown before was scrolled down. One you go back to is where you left it (#280).
- The app offers to move v0.8.0 files to `domains.json`, in a banner above every screen.
  **Show the plan** shows what `cmail config migrate` prints and then asks; No changes
  nothing, and Yes writes the same files as the command, the backup included. Then every
  screen reads its domains again, and the same domain stays selected. **Not now** hides
  the banner until the app starts again. As the command does, it moves only the files at
  the default location (#278).
- In the app's dialogs, Page Up, Page Down, Home and End scroll a long text above a
  question that is answered with buttons (#278).
- In the app, a control that Tab reaches outside the visible part of a screen scrolls
  into view (#278). One that is clicked does not, so a click in a field cut off by the
  window edge no longer selects its text (#279).

## v0.9.0-beta.1 — 2026-12-24

- This is a pre-release of v0.9.0, for testing one Cloudflare token with many
  domains from the command line. The app's screens are not yet adapted to
  `domains.json` or to several domains, and the README, guides, website and
  cmail-setup skill still describe v0.8.0 (#258).

- cmail can keep the settings of every domain in one file, `domains.json`, with
  the tokens apart in the `.env` beside it. One shared token serves every
  domain, and a domain that needs its own names one, such as
  `CLOUDFLARE_API_TOKEN__CLIENT`; if that token is missing, cmail stops instead
  of using the shared one. Without `domains.json`, cmail reads the v0.8.0 files
  as before (#259, #260, #261, #262).

- `cmail config migrate` moves a v0.8.0 configuration to `domains.json`. It
  shows the plan and asks first; `--dry-run` only shows it, and without a
  terminal it needs `--yes`. The old files are copied to a private
  `backup-DATE-TIME` directory beside them, with their tokens, and cmail prints
  the command that brings them back. Every domain keeps its settings and
  tokens, except `DRY_RUN=1`, which the plan names. A run that was stopped is
  finished by running it again. Nothing migrates by itself: at a terminal, other
  commands only mention the command (#268).

- A `--config`, `CMAIL_CONFIG` or `ENV_FILE` path to `domains/<domain>.env`
  keeps working after the migration, so cron lines need no change. Once the
  domain is removed, commands that need it fail and name it (#269).

- With `domains.json`, a command without `--domain` uses the exported `DOMAIN`,
  else the default domain, else the only one; with several and no default it
  exits 3 and lists them. In both layouts, an exported `CF_ZONE_ID` is no longer
  used for a `--domain` that is not the exported `DOMAIN` (#264).

- `cmail domains default [DOMAIN]` prints or changes the default domain. With
  `domains.json`, `cmail domains add` needs no token, `list` names the token
  each domain uses, and `remove` deletes no token but names those that no domain
  uses any more (#266).

- With `domains.json`, `cmail domains import` adds each file's settings there
  and compares its tokens with the shared ones: the first of a kind becomes the
  shared one, and a different one is saved for its domain only. Import on the
  app's Settings screen does the same (#267).

- `cmail config init` creates `.env` and `domains.json` on a fresh start in the
  default location. With `domains.json`, `cmail config set` on a token changes
  the shared one and says which domains use it; `--name NAME` changes a named
  one, and with `--domain` that domain uses it from then on. `cmail config show`
  says which token a domain uses, and `cmail config path --format json` gives
  both paths (#265).

- `cmail setup` saves the inbox, addresses and registrar together with the
  domain, so stopping before the domain is known saves none of them, and setting
  up a second domain leaves the first one alone. On a fresh start the first
  domain creates `domains.json` and becomes the default. Without
  `domains.json`, setup for an exported `DOMAIN` no longer writes its inbox,
  addresses or registrar over those of the file's domain (#270).

- With `domains.json`, setup reuses the shared Cloudflare token and checks that
  it can see the domain. If not, it asks whether to add the domain to
  Cloudflare, check again, or use another token for this domain, and creates
  nothing before the answer. A new token replaces one in use only after a
  question that says how many domains use it. When Cloudflare refuses a request
  during setup, the error names the token, in both layouts (#271).

- With `domains.json`, `cmail sending enable` offers a choice when Cloudflare
  refuses the sending token for a domain: check again once the token has access,
  or use another token for that domain only. A pasted token is saved only after
  Cloudflare accepts it (#272).

- With `domains.json`, a setup run in the app no longer clears or replaces the
  shared GoDaddy token. If the GoDaddy environment or token changes after a
  domain was chosen, the app asks to choose the domain again (#273).

- Setup, `cmail sending enable` and the configuration templates give the same
  token advice: one Zone Resources row for each domain that uses the token, and
  a new row when a domain is added. All zones of one account is simpler but
  wider; All accounts and All zones are still advised against (#274).

- Commands that cmail suggests act on the file and domain of the run that
  printed them: they name `--config FILE` or `--domain NAME` where plain
  `cmail` would act on another one. Without `--domain`, the text for the default
  file is unchanged (#263).

- For a domain with its own configuration file, the commands on the Setup and
  Send as screens name that file, as on the Sending screen:
  `cmail --config FILE setup`. Before, they were plain `cmail` commands, which
  act on the default file when pasted. The text for the default file is
  unchanged (#305).

## v0.8.0 — 2026-12-21

- `install.sh` installs both programs: `cmail` and, next to it, the
  `cmail-app` desktop app, so `cmail app` works after a one-line install.
  `--cli-only` installs only the CLI. The app is optional: a release without
  an app archive in `SHA256SUMS` (such as 0.7.0), a failed download or
  checksum, or an app that does not run installs the CLI only, with a note.
  On Linux the installer names the graphics libraries the app is missing and
  the Ubuntu packages that provide them. `--local` builds both programs
  (#99).

- Each release publishes the desktop app beside the CLI:
  `cmail-app-<target>.tar.gz` for Intel and ARM on macOS and Linux, listed in
  `SHA256SUMS`. The Linux app is built with glibc, because the static musl
  build of the CLI cannot load the graphics libraries the app needs. A failed
  build of either program publishes nothing (#98).

- `brew install luongnv89/tap/cmail` installs both programs: the `cmail` CLI
  and the `cmail-app` desktop app, so `cmail app` works after a Homebrew
  install. On macOS the formula also makes a signed `cmail-app.app` bundle in
  its prefix; on Linux it depends on Homebrew's X11, Wayland and `mesa`
  libraries, which the app loads. `brew test cmail` checks both programs, and
  `brew upgrade cmail` from 0.7.0 adds the app (#97).

- A follow-on question opens in its final place immediately, and its buttons
  accept a click without waiting for the dialog to settle: each question now
  has its own modal instead of inheriting the previous question's position
  (#189).

- The Sending screen shows the DNS record to add while Enable sending waits
  for a missing _dmarc record: the DMARC preview and the add-this-record
  instructions stay on screen during the wait, where before they came only
  with the next question or the result (#172).

- The app drops a domain's activation notice when its setup finishes in the
  app, instead of leaving a banner that still asks the user to continue a
  setup that is done, and it does not announce the domain again when its zone
  became active while that setup was running (#182).

- The app keeps every question on screen until the user answers it: when a
  second operation asks while one question is open, its question waits its
  turn instead of replacing the open one, which was then lost and counted as
  no (#167).

- The app words the lines `cmail forward` reports while saving, switching and
  syncing the default inbox instead of showing the command line's commands:
  "Switch with: Switch to a saved inbox on the Addresses screen" where the CLI
  prints "Switch with: cmail forward hello@example.com". The lines travel as
  typed next steps, so each program names them where it shows progress; CLI
  output is unchanged (#156).

- The app says "press" for a next step that names one of its own buttons — the
  Addresses panel's Change, Save and Switch and the Sending screen's Enable
  sending — instead of the command line's "run" or "rerun": "To save one, press
  Save this inbox on the Addresses screen". A next step that names a screen, a
  field or a terminal command keeps the command line's verb, and CLI wording is
  unchanged (#155).

- The Addresses and Inboxes screens name the Settings screen when DOMAIN or
  CLOUDFLARE_API_TOKEN is missing, where both can be set, instead of saying they
  are in the configuration file (#149). A message about another domain's file
  keeps naming that file.

- The Domains and Inboxes screens show the token-permission hint next to a
  domain whose Cloudflare read is refused (HTTP 401/403), as the CLI prints
  it, instead of dropping it; the other domains on the screen still load
  (#145).

- The Inboxes screen points errors about another domain's configuration file to
  that file instead of the Settings screen (#148). Errors about the app's own
  file keep the Settings screen next step.

- The Domains screen points errors about another domain's configuration file to
  that file instead of the Settings screen (#161). Errors about the app's own
  file keep the Settings screen next step.

- The desktop app announces each reload once to a screen reader (#136). A
  screen's heading is no longer a live region, so a load that starts, finishes
  or fails is read out once, through the status under the heading, instead of
  the heading being read out again alongside it.

- The Addresses screen no longer offers a change the core would refuse (#157).
  An address whose rule is not one `cmail forward` would edit — a Worker-managed
  rule, more than one rule or destination, or an action other than one forward —
  is marked not changeable in the panel's address list; choosing it says why and
  keeps the Change, Save and Switch buttons off, naming the Cloudflare dashboard
  as the place to change the rule. `cmail list --format json` carries the same
  verdict as `changeable` on each address.

- The README, setup guide, website and cmail-setup skill now cover both
  programs and several domains: the `cmail` CLI and the `cmail-app` desktop
  app in development for v0.8.0, and one configuration file per domain with
  `cmail domains` and `--domain`. The skill's `cargo install --git` command
  now names `cmail` (#101).

- `cmail app --install-launcher` (macOS) creates a launcher app in
  `~/Applications` that opens cmail. The launcher resolves cmail when it runs —
  on `PATH`, then in `/opt/homebrew/bin` and `/usr/local/bin` — and stores no
  versioned install path, so it keeps working across `brew upgrade`; running the
  flag again refreshes the bundle. Off macOS the flag exits 1 and says the
  bundle is macOS only. (#100).

- The Setup screen words its stopped advice for the app (#166). Where the app has a screen,
  field or button for the next step — the form, the Settings screen, Choose GoDaddy domain —
  the advice names it instead of the terminal command, so a stop can be followed without a
  terminal; `cmail setup` at a terminal keeps its current recovery text.

- The Sending screen explains itself when a test message gets no crontab command
  (#170). A message with a line break in it, or with a backslash right before a `%`,
  is not offered a command cron could cut short: the screen says the message cannot
  be scheduled as typed, why, and what to change.

- On the Setup screen, choosing a GoDaddy domain no longer reads as a setup run
  (#187). While the choice runs, the form used to say it was off until setup
  ended and the stop button said Cancel setup; the form now says it is off until
  the domain choice ends, and the button says Cancel choosing the domain.
  Preview and setup runs keep their current words.

- On the Setup screen, a saved token chosen for another domain is now kept
  while the domain name is being edited (#179). Editing the domain used to
  clear the choice silently whenever the name was briefly invalid mid-edit,
  switching back to "Enter a new token" without a word; the choice now stays
  until the domain is valid again, and when it has to be dropped — the saved
  token is no longer offered for the domain — the screen says why. A token
  typed before a saved one is chosen is cleared, so it is not used instead of
  the chosen one.

- A GoDaddy domain chosen on the Setup screen is now set up in the same
  environment and with the same token it was chosen in (#186). Choosing reads
  them from the app's file, and Start setup used to read them from the domain's
  own file instead, so the two could disagree: a domain chosen in `ote` was set
  up in `prod`, and a still-valid sign-in did not count, asking for a second
  one. The run now carries the app's file's `GDDY_ENV` and `GDDY_PAT` and saves
  them into the domain's file, so later runs agree too.

- When `cmail forward --save` has to wait for another program that is saving
  the configuration, cmail now says so before it waits (#133). The test of that
  save no longer depends on how fast the machine is.

- The Send as screen shows Google's January 2027 notice in every state (#177).
  When the guide cannot load — a missing or incomplete configuration file — the
  screen still shows the notice that Google removes third-party "Send as"
  starting January 2027, under the load error, instead of hiding it; when the
  guide loads, the notice still sits above the first step.

- The desktop app has a new look, the website's: black text on white, one gray
  for what is secondary, and green only beside the screen shown. A sidebar groups
  the eight screens by task and names the configuration file and which tokens it
  sets; each screen opens with its heading, its status and Reload on the right.
  Statuses are coloured by what they need (red failed, amber waiting, gray off),
  the main action of a screen is the one black button, and setup's nine steps show
  as a strip while it runs. Commands in the Sending plan's next steps are set in
  mono, and each box on the Send as checklist sits beside the first line of its
  step.
  Headings use Source Serif 4 Display and the rest IBM Plex Sans and Mono, built
  into the app under the SIL Open Font License (0.9 MB). The window opens at
  1040×680 and still works at 720×420. `CMAIL_CF_API=http://127.0.0.1:PORT
  cmail-app --config FILE --screenshot FILE --screen NAME` saves any screen,
  for checks; --config and the loopback CMAIL_CF_API are required, so a check
  never reaches your real config or Cloudflare.

- The desktop app's Setup screen sets up domains at GoDaddy (#96). Pick
  GoDaddy as the registrar, then **Choose GoDaddy domain**: the app signs in
  with `gddy`, shows the sign-in output on the screen, and lists the account's
  domains. Pick one, or type another name: the app shows its quote and buys it
  only once you type the name exactly. The name goes in the form, and Start
  setup runs the nine steps with GoDaddy as the registrar, showing the current
  and new nameservers before it asks to change them. A file that uses GoDaddy is
  no longer refused. The app finds `gddy` in `~/.local/bin`,
  `/opt/homebrew/bin` and `/usr/local/bin` when it is not on its `PATH`, as
  when the app is opened from Finder. `cmail setup` and `cmail doctor` still
  look on `PATH` only, and print what they printed before.

- The Setup screen can use a Cloudflare API token already saved for another
  domain (#92). When the domain has no token of its own, it offers one choice for
  each different token in the other domains' files, named by those domains, beside
  entering a new token, which stays the default. The token is never shown; setup
  checks it with Cloudflare before saving it for the new domain. A token made for
  specific zones may still fail at the zone step, where setup finds or adds the
  new zone; a token typed then replaces it.

- The desktop app has a Send as screen (#95). It shows the steps of
  `cmail send-as` as a checklist to tick, for sending from your custom address
  in Gmail, with the pages to open, what to do when a step is blocked and how
  to check that sending works. Above them it shows Google's notice that it will
  remove third-party "Send as" starting January 2027. The app and `cmail
  send-as` take the steps from the same place in the core, and `cmail send-as`
  prints exactly what it printed before. The screen changes nothing.

- The desktop app has a Sending screen (#94). It first shows the read-only plan
  of `cmail sending enable --dry-run`: the DNS records Cloudflare adds and what
  happens to DMARC, for the DMARC choice picked there (`auto`, `none` or
  `reject`, as `--dmarc` offers them). Nothing is written before that plan is
  shown. **Enable sending** onboards the domain as `cmail sending enable` does,
  with the same questions, each dialog showing what the core printed since the
  previous one. It needs `CF_SENDING_TOKEN` set on the
  Settings screen first. **Send test message** sends as `cmail notify` does, then
  offers the crontab command that sends the same message, with cmail's full path
  when the app finds it on its `PATH`, the configuration file and `%` escaped for
  cron. A next step to enable sending
  again now names the Sending screen. Parity tests check that the app and
  `cmail` send the same requests for each DMARC choice and for the test message.

- The desktop app rechecks pending domains while it is open (#93). Every minute,
  whichever screen is shown, it reads Cloudflare again for each zone that is
  pending, initializing or not read yet, with reads only. When a pending zone
  becomes active, a banner says so, read out by screen readers, with Continue
  setup for that domain, which opens the Setup screen with it filled in. The
  Domains screen shows the new status without loading again. `cmail setup` and
  the app now share one rule for what a zone status means.

- The desktop app has a Setup screen (#91). It sets up receiving for a domain at
  any registrar in the nine steps of `cmail setup`, without a terminal. Preview
  shows what setup would do and changes nothing. Start asks first, then shows each
  step and what it reports as it comes, including the nameservers to set while it
  waits for Cloudflare. Cancel stops before the next step, keeping what was saved,
  and Continue goes on with a domain's saved file, also after the app was closed,
  skipping what is done. The token stays in memory until Cloudflare accepts it.
  Domains at GoDaddy are set up there too (#96). Messages in the app
  that said to run `cmail setup` in a terminal now point to the Setup screen.

- Tests check that the desktop app and `cmail` do the same thing (#90). Each
  action, such as changing where an address forwards or saving a setting, is
  taken by the app and by `cmail` against a loopback Cloudflare; both must send
  the same requests and leave the same configuration file, and a change one
  makes shows in the other when it reads the file again. `make test-app` runs
  them with the other desktop tests. CI runs the desktop tests on Linux for
  every pull request that changes the app or the core, and now also on macOS
  after a merge to `main` or `next`.

- The desktop app's Addresses screen can change where an address forwards
  (#87). A panel beside the list shows where the chosen address forwards,
  whether each inbox is verified, and the inboxes saved for it. It changes the
  address to a typed inbox, saves an inbox, or switches to a saved one, as
  `cmail forward` does, and keeps the result in view. An inbox Cloudflare does
  not know is registered only after a yes, which sends Cloudflare's
  verification email; the panel then says to click its link. Saving an inbox
  asks first, so a closing app waits for a save that was approved (#142). The
  catch-all is shown but not changed.

- The desktop app has a Domains screen (#86). It lists every configured domain
  with its setup state (`ready`, `incomplete`, `invalid` or `unused`, as
  `cmail domains list` says), its zone status and its Email Routing, in the
  words of `cmail status`, and what needs attention. A domain whose file cannot
  be used or whose Cloudflare data cannot be read says why in its own row, and
  the others still show. An unused file is listed but needs nothing. The screen
  changes nothing.

- The desktop app has Health and Settings screens (#89). Health shows each check
  of `cmail doctor` with its result and next step, and an Offline switch leaves
  out Cloudflare and GoDaddy. Settings shows every setting and changes one with
  the checks of `cmail config set`. Tokens show only as set or not set; a new one
  is typed into an empty masked field and never shown. Settings also imports
  existing `.env-*` files, as `cmail domains import` does. Each change asks
  first, and No changes nothing. Next steps in the app's errors now name the
  Settings screen instead of the configuration file. `cmail doctor` and
  `cmail config set` are unchanged.

- The desktop app has an Inboxes screen (#88). It shows the destination inboxes of
  every configured domain, grouped by the Cloudflare account that owns the
  domain, because one verification covers every domain in that account. Each
  inbox shows whether it is verified and which addresses forward to it. A domain
  whose file cannot be used or whose Cloudflare data cannot be read is named
  with the reason, and the others still show. The screen changes nothing.
- Added `cmail app`, which opens the desktop app, `cmail-app`, from next to
  `cmail` or from `PATH` (#85). On Linux without a display it says so and exits 1;
  the other commands still work. The app now links the cmail core instead of
  running `cmail list`, reads only its configuration file and never exported
  settings such as `DOMAIN`, shows tokens only as set or not set, and asks in a
  dialog that shows what a change replaces. `cmail-app --version` prints the
  same version as `cmail --version`; its `--cmail` option is gone.
- Added a trial desktop window in `desktop/` that shows the addresses of the
  configured domain, as `cmail list` reports them (#75). It is a separate crate
  for trying out egui and is not part of any release; the CLI is unchanged.
- Added a trial Homebrew formula, `packaging/homebrew/cmail-trial.rb`, that
  installs the CLI and the trial window together (#76). It is not published;
  `desktop/README.md` has the install times, macOS behaviour and Linux libraries.
- The trial formula signs `cmail` inside the app bundle before the bundle itself,
  so the install no longer stops at its `codesign` step on Intel Macs, where the
  linker leaves programs unsigned (#110). `brew test` now checks the signature.
- The trial window works better with a keyboard and a screen reader (#106).
  Reload keeps the focus through a reload, Left and Right scroll the list
  sideways when the window is too narrow, a finished or failed load is
  announced, the domain is a heading, the addresses are a table, and the window
  has a name on Linux.
- Each further domain can have a configuration file of its own,
  `~/.config/cmail/domains/<domain>.env`, in the same format as the default one
  (#82). An existing `.env` stays the default and needs no change.
- Every command that works on a domain accepts `--domain` and uses that domain's
  file (#84). Before, only `setup`, `list` and `forward` did. cmail names exported
  variables that replace a value in a domain's file.
- **Changed:** `cmail setup --domain` for a further domain creates a file for it
  instead of replacing the domain in the default file (#84). To replace it, pass
  that file with `--config`. The first domain still goes to the default file.
- Added `cmail domains list|add|import|remove` to manage these files, each with
  `--format json` (#83). `import` copies existing files such as
  `.env-example.org`, also when their mode is not 600; the copy is private and
  the original is unchanged. `remove` deletes only the local file, after asking
  (or with `--yes`), and changes nothing at Cloudflare.
- `cmail setup` checks that it can save the configuration before it contacts
  Cloudflare or GoDaddy, and stops at step 2 with exit 1 when it cannot (#120).
  Before, a complete configuration in a directory cmail could not write could
  get as far as creating the Cloudflare zone and then fail to save its ID.
- When the `DEST_EMAIL` update after `cmail forward` has to wait for another
  program that is saving the configuration, cmail now says so before it waits
  (#118). The test of that update no longer depends on how fast the machine is.
- Programs that change the same configuration file at the same time no longer
  lose each other's changes (#82). For example, two `cmail forward --save` runs
  could lose an inbox. The cmail-setup skill's `set_config.py` waits in the same
  way; cmail 0.7.0 and older do not.
- With `--domain` for a domain that has its own file, the hints `notify` and
  `sending enable` print after a Cloudflare error, and in the `sending enable`
  plan, name that file: `cmail --config FILE config set CF_SENDING_TOKEN --stdin`
  and `cmail --config FILE sending enable` (#124). Before, they printed a bare
  `cmail ...` command that changed the default file, which belongs to another
  domain. Without `--domain` the hints are unchanged.
- In the desktop app, Cancel now stops a GoDaddy sign-in that is still waiting
  (#185): `gddy auth login` is ended within seconds instead of running until it
  finishes or times out, and no further `gddy` call is made. A call that changes
  something, such as a domain purchase, still runs to its end.
- `cmail app` skips a `cmail-app` next to `cmail` that it cannot run — a file
  without the executable bit — and starts the one on `PATH` instead, so a broken
  neighbor no longer hides a working app (#139). When none can start, it exits 1
  naming the program.

- In the desktop app, a focused black button keeps its whole focus ring in view
  (#194): the ring is painted through a clip rect grown to fit it, so a button at
  the left edge of a scrolling screen shows the ring on all four sides.

- In the desktop app, the screens that show inboxes refresh themselves after a
  change made from the Addresses panel (#152). Changing, switching or registering
  an inbox used to leave an Inboxes screen opened earlier showing the old inboxes
  until Reload was pressed, and a registration left the Addresses table showing
  the inbox as unregistered; both now show the new state the next time they are
  opened, without Reload.

## v0.7.0 — 2026-12-16

- `cmail forward` can switch an address back and forth between saved inboxes
  (#56). `cmail forward ADDRESS --save EMAIL` saves an inbox together with
  the current one, without changing the rule; `cmail forward ADDRESS` then
  lists the saved inboxes, marks the active one and switches after you
  confirm. `--destination` works as before. The inboxes are stored in the
  new optional key `SAVED_INBOXES`. cmail 0.6.0 and older, and older copies
  of the cmail-setup skill, refuse a config that contains this key.
- `cmail forward ADDRESS --destination EMAIL` refuses a value that is not an
  email address (exit 2) before it contacts Cloudflare (#59). Inboxes cmail
  cannot save, such as `o'brien@example.net`, still work.
- `cmail forward --destination` now reads an inbox's verified state the way
  `cmail list` does: if Cloudflare lists the inbox twice, the last entry
  counts (#61).
- The command `cmail forward --destination` tells you to rerun now quotes the
  inbox, so it can be pasted into a shell for every inbox the option accepts,
  such as `o'brien@example.net` (#66).
- With `--config FILE`, the commands `cmail forward --destination` prints (to
  rerun it, or to set `DEST_EMAIL` after a failed save) now name that file, so
  they no longer act on the default configuration when pasted (#68).
- With `--config FILE`, `cmail forward` messages that tell you to run
  `cmail setup` or another `cmail forward`, or to check `cmail config`, now
  name that file, including the Cloudflare "zone not uniquely found" and
  rate-limit errors (#70).
- When `cmail forward` moves the last configured address to an inbox the
  configuration cannot hold, cmail now says so and what it means for
  `cmail setup`, instead of suggesting a `cmail config set` command that
  refuses the same inbox (#65).
- The cmail-setup skill's `check_config.py` (and `set_config.py`, which
  reuses it) now refuses a trailing dot (`a.`) or consecutive dots (`a..b`)
  in `ADDRESSES`, `NOTIFY_FROM` and the local part of `DEST_EMAIL`, and a
  tab next to an `ADDRESSES` item, so it agrees with `cmail config check`
  instead of passing a config the binary refuses (#54).
- `install.sh` now stops with its "download failed" message when a release
  file is missing and curl still exits 0, as Apple curl 8.14.1 on macOS 27.3
  does. Before, it went on and stopped with an unrelated `awk` error; nothing
  was installed either way. The message for a missing `SHA256SUMS` now names
  its URL (#58).
- On the CLI docs page, setting names in the Configuration table stay on
  one line from tablet width up, and inline code in small grey text is
  darker, so it meets the WCAG AA contrast minimum (#60).

## v0.6.0 — 2026-12-14

- The README's `cmail notify` row now says the unverified-recipient
  refusal before sending needs `CLOUDFLARE_API_TOKEN`; without it, cmail
  warns and sends, and Cloudflare's Workers Free plan refuses an
  unverified recipient (HTTP 403, error code 10208) (#50).
- Local parts (`ADDRESSES`, `NOTIFY_FROM`, the local part of
  `DEST_EMAIL`, `cmail notify --from` / `--to` and `cmail forward`) must
  now be RFC 5321 dot-atoms: a trailing dot (`a.`) or consecutive dots
  (`a..b`) are refused with the existing validation messages, as a leading
  dot already was (#49). `cmail notify --to a.@example.net` now fails
  argument validation (exit 2) instead of the recipient pre-check (exit 3),
  and a saved value with misplaced dots now fails config validation.
- Terminal output redesign (plain, piped and `--format json` output are
  unchanged). `cmail list` no longer hides each address's enabled/disabled
  state behind `…` when destinations are long. Tables in `status` and
  `list` have header rows and a bar of verified or enabled counts; a long
  destination list wraps at commas. Below 60 columns every box stacks one
  record per block instead of cutting values, and below 30 columns it drops
  the frame. Check lists (`doctor`, `config check`, `setup --dry-run`,
  `sending enable --dry-run`) keep every message and `next:` hint at 40
  columns and count each state in the footer. `config show` marks required
  settings `●` set or `✗ missing` and keeps the file name when the path is
  long. Setup steps are numbered (`step 3/9`), errors wrap to the terminal,
  and long waits show one redrawn progress line on a terminal instead of a
  note every 15–20 seconds.
- New `cmail sending enable [--dmarc auto|none|reject] [--dry-run]` onboards
  the domain to free Cloudflare Email Sending (#43). It uses a separate,
  sending-only token in the new secret `CF_SENDING_TOKEN` (one permission:
  Email Sending · Edit); `CLOUDFLARE_API_TOKEN` keeps its four permissions
  and is never sent to Email Sending. It shows the `cf-bounce` records and
  the DMARC outcome before asking, reads `_dmarc` over public DNS and never
  edits DNS. With `--dmarc none` it waits for a `p=none` record you add by
  hand and never onboards while `_dmarc` is missing.
- New `cmail notify [MESSAGE] [--stdin] [--subject TEXT] [--to EMAIL]
  [--from LOCAL]` sends a plain-text message through Cloudflare Email Sending
  to your own verified destination address, which is free on every plan
  (#44). It never prompts, so cron can run it; `--format json` returns
  `{message_id, delivered, queued}`. The default subject is
  `cmail notification`, `--to` defaults to `DEST_EMAIL`, and `--from`
  defaults to the new optional `NOTIFY_FROM` setting or the first
  `ADDRESSES` entry. With `CLOUDFLARE_API_TOKEN` set, an unregistered or
  unverified recipient is refused before anything is sent; only
  `CF_SENDING_TOKEN` is sent to Email Sending.

## v0.5.0 — 2026-11-02

- Running `cmail` with no command now lists the configured domain's
  addresses, the same as `cmail list` (#37). Until `DOMAIN` and
  `CLOUDFLARE_API_TOKEN` are set it still shows the help with its "Start
  here" steps. `cmail --format json` returns `list`'s JSON (or its
  configuration error, exit 3).
- Ask for a smaller Cloudflare API token (#36). The guide now asks for four
  permissions instead of five: DNS Edit is gone, because cmail never edits DNS
  records itself, and Zone is Read unless cmail has to add the domain to
  Cloudflare. Account Resources is the one account that owns the domain, and
  Zone Resources is that one domain, or all zones from that account only when
  cmail adds the domain. The setup prompt, recovery hints, setup guides,
  README, `.env.example` and the cmail-setup skill all say the same thing,
  and the skill again refuses an All accounts token. Step 4 of the setup
  guide also shows how to add the domain with Cloudflare's `cf` CLI
  (`cf zones create`), so the token can stay at Zone Read.
- Say during install and in the docs that cmail does not use proxy settings
  (`HTTPS_PROXY`, `ALL_PROXY`) yet and needs direct HTTPS access to
  `api.cloudflare.com`. The installer warns when those variables are set.
- Update the bundled cmail-setup skill to 3.1.0 (#40): a shorter description
  that fits the `/skills` listing, its MIT `LICENSE`, and an optional step that
  proposes one edit only with your approval. The setup workflow is unchanged.

## v0.4.0 — 2026-10-13

- Rewrite cmail in Rust as one self-contained binary (version 0.4.0). It needs no
  Bash, curl or jq at runtime; `gddy` is still needed only for
  `--registrar godaddy`. Commands, options, JSON output, exit codes, safety
  prompts and setup steps are unchanged. The Bash runtime (`cmail` script and
  `lib/`) is removed.
- Run it as `cmail` everywhere: help, recovery hints and docs no longer say
  `./cmail`.
- Install a prebuilt binary with the one-line installer (SHA-256 verified), with
  Homebrew (`brew install luongnv89/tap/cmail`), or from a checkout with
  `bash install.sh --local` / `cargo install --path .`.
- Configuration defaults to `${XDG_CONFIG_HOME:-~/.config}/cmail/.env` (the path
  the installer already used). **Action needed** if you ran cmail from a
  checkout with `<checkout>/.env`: move that file there or pass `--config ./.env`.
- Terminal output uses a btop-inspired style: boxed reports with status marks
  for `status`, `list`, `doctor`, `config show/check` and `setup --dry-run`, and
  colored progress. **Changed:** when stdout is piped, these commands print
  tab-separated records (one per line, no header) instead of the old aligned
  text; `--format json` is unchanged and remains the scripting contract.
  `NO_COLOR`/`--no-color` disable color, `FORCE_COLOR=1` forces styling.
- `doctor` no longer checks for bash, curl and jq, which cmail no longer uses.
- Shell completions are generated from the command tree
  (`cmail completion bash|zsh|fish`), so they always match the commands.
- License the project under MIT.
- Add `cmail forward ADDRESS --destination EMAIL` to change where an existing
  address forwards without deleting or recreating it (#31). It shows the old
  and new destination and asks before writing. The Cloudflare rule is updated
  in place, keeping its name, matcher, priority and enabled state, and read
  back. If the new inbox is not verified yet, nothing changes: cmail offers to
  send Cloudflare's verification email and tells you to rerun the command after
  clicking the link. `DEST_EMAIL` is updated only when every configured address
  then forwards to the new inbox; otherwise cmail names the addresses that still
  forward elsewhere.

## v0.3.0 — 2026-10-11

- Move the installer's default pinned runtime from the v0.1.0 release commit to
  the v0.2.0 release commit (`21b3a08`), so unflagged `bash install.sh` installs
  the 0.2.0 CLI. Docs, skill guidance and offline regressions now describe the
  new pin.
- Rewrite the documentation site for the 0.2.0 CLI: a concise 8-step setup
  guide with a sticky progress stepper, an illustrative replay of a `cmail setup`
  session built from real CLI output, a token-permission mock, a nameserver swap
  diagram and per-step "Done when" checks. Add CLI docs, changelog and privacy
  pages. Checklist progress moves to the `cmail:setup-progress:v2` key (older
  14-step progress is not carried over). The site no longer documents the old
  pinned source snapshot; the README keeps that history.
- Setup guide: move "add your domain to Cloudflare" before `cmail setup` (now
  step 4, setup is step 5) and mark it as needed only when the domain is not on
  Cloudflare yet. The step now points to Cloudflare's own "Add a domain" flow
  and nameserver instructions. Saved checklist progress is keyed by step ID, so
  existing ticks still load (#26).
- Setup guide: show a congratulations card asking for a GitHub star once all 8
  steps are checked. It hides again when a step is unchecked or progress is
  reset, and its state is restored on reload (#27).
- Install with one command, without cloning:
  `curl -fsSL https://raw.githubusercontent.com/luongnv89/cmail/main/install.sh | bash`.
  The installer no longer fails when piped (it previously stopped with
  `BASH_SOURCE[0]: unbound variable`), runs nothing if the download is cut
  short, and says whether `~/.local/bin` is already on PATH or prints the
  `export PATH` line to add. It still downloads the pinned v0.2.0 runtime;
  `bash install.sh` and `bash install.sh --local` from a checkout keep working.
  The README, setup guide and CLI docs now lead with the one-line command (#25).

**Full Changelog**: https://github.com/luongnv89/cmail/compare/v0.2.0...v0.3.0

## v0.2.0 — 2026-10-10

- Fix plain-text `cmail status` failing with "could not format routing state"
  when a rule has no forward destinations (drop, worker, catch-all, or no
  action). Rules now show `drop`, `worker NAME`, `no action`, and `catch-all`;
  JSON output is unchanged. Adds an offline regression.
- Add read-only `cmail list [--domain DOMAIN]`: every address on a domain, sorted,
  with its forward destinations (marked verified, unverified or unregistered),
  drop/worker actions, disabled rules, and the catch-all rule. Text and
  `--format json` output, completions, and offline regressions. `--domain` is now
  accepted by `setup` and `list` only.
- Make GoDaddy automation optional (#20). **Behavior change:** setup now defaults
  to `REGISTRAR=manual` and no longer requires `gddy` or GoDaddy authentication.
  It accepts an existing domain at any registrar. An already-active Cloudflare
  zone skips nameserver steps; a pending zone gets the exact assigned nameservers,
  DNS-record/DNSSEC migration warnings, and bounded activation polling. cmail
  never changes delegation in this mode. GoDaddy automation (domain picker,
  nameserver replacement, and the only path to a domain purchase) now requires
  `REGISTRAR=godaddy` or `cmail setup --registrar godaddy`. `doctor` checks gddy
  and GoDaddy authentication only in that mode, and `setup --dry-run` reports
  `registrar` and skips GoDaddy reads and blockers in manual mode. New
  `REGISTRAR` config key, `--registrar` option, completions, recovery guidance,
  and offline regressions.
- Add the 0.2.0 CLI: strict arguments, command-level help/version, text/JSON
  reports, read-only doctor/status, full setup previews, literal configuration
  with environment precedence, private atomic config commands, secret stdin
  input, bash/zsh/fish completions, and complete local-checkout installation.
- Show actual elapsed setup time on success/failure and in preview JSON; include
  user input and provider verification waits. Bound provider requests/polling,
  require terminal stdin for guided commands, preserve provider confirmations,
  paginate rule inspection/reuse, and use GoDaddy's quote-token purchase flow
  with displayed prices, fees, and agreement titles/links before confirmation.
  Any charge requires the domain typed at an interactive terminal; piped input,
  flags, and environment variables can never approve a purchase.
- Add subprocess, configuration, terminal, timing, and installation regressions,
  `make test`/`make lint`, and macOS/Linux CLI CI. Document the current CLI and
  distinguish it from historical snapshot/legacy automation recipes. No live
  DNS/email verification is included.

- Fix the runtime mismatch in receive-only/optional-send quickstarts (#17).
  README, landing page and both setup guides now select the immutable reviewed
  development source snapshot `cda65f0554a870ed8079e93741a331918118acec`, check
  `./cmail help` for `send-as` before setup, and consistently use source `./cmail`
  and checkout `.env`. The unchanged installer still pins legacy v0.1.0, whose
  setup includes the Gmail guide and has no `send-as`. The mirrored setup skill
  accepts either current receiving summary + exit 0 or the trusted legacy
  post-receiving Gmail pause at gate 8; both require every requested rule enabled
  exactly once to the intended destination. Add offline prose-contract regressions;
  no new release, installer pin change or live verification is claimed.

- Receiving no longer requires Gmail or a Google account. `cmail setup` now
  forwards to any inbox you own and ends after the forwarding rules with a
  `Receiving is set up` summary (exit 0, no final Enter prompt). Gmail
  "Send mail as" moved to the optional `cmail send-as` command, which is not run
  by default. The DEST_EMAIL prompt, `.env.example`, destination-verification
  hints, README, site guides and the cmail-setup skill (2.1.0) now describe
  receiving as the default and sending as opt-in. The skill's pass 2 pipes only
  `y`, and it runs `send-as` only when the user asks to send. The README, landing
  page and setup guides lead with "custom-domain email in a few simple steps"
  (review source, `./cmail setup`, send a test), and the CLI help and setup banner
  state that sending is optional and only on request. The landing page adds a
  "Do I need Gmail or a Google account?" FAQ.

- cmail-setup skill 2.0.0 runs setup autonomously. The agent installs cmail and
  missing tools, writes non-secret config with a new `set_config.py` helper, reads
  config through `check_config.py --summary` (non-secret values only), runs a
  read-only preflight and then executes `cmail setup` itself with stdin closed.
  Stops are classified from setup's `Setup stopped at:` line and repaired from a
  step-keyed troubleshooting table. The agent asks only for missing values,
  hands-on steps (token entry, browser approvals, Gmail), nameserver replacement,
  existing MX/DNSSEC records, purchases, sudo or repeated failure; approval input
  is piped only for the nameserver confirmation after a closed-stdin pass.

- cmail-setup skill 1.1.0 opens with read-only context discovery (OS, source
  checkout, installed launcher, config presence, tools, request cues) instead of
  asking about setup mode, OS/access or installation status. Undetectable facts,
  such as browser access, stay unknown until a gate needs them. Discovery never
  executes cmail, reads `.env` or changes anything; consent and secret rules are
  unchanged.

- Add a framework-free cmail landing page and ordered first-time setup guides,
  with enabled native checkboxes, boolean-only browser progress, reset and
  resilient storage/no-JS handling. Document actual installer/skill paths,
  Cloudflare scopes, GoDaddy authentication/environment behavior, DNS safeguards,
  Gmail restrictions/confirmation and independent inbound/outbound checks.
  Flag Google's announced January 2027 third-party Send as removal. Include
  offline checklist/docs tests and optional real-browser regressions; no hosting,
  provider writes or live delivery verification is claimed.

- Add a portable cmail-setup agent skill with fail-closed verification gates,
  local-only credential guidance, consented staged provider setup and targeted
  failure/recheck instructions. Include a non-executing private config checker,
  offline tests and realistic evaluation cases; no live setup or skill publication.

- Add a user-local one-command installer for the complete pinned runtime with a
  generated launcher, private external config, staged validation and offline
  installer regressions. Installation does not run setup/doctor or provider calls.
- Document installation/verification/upgrades and the chosen upstream GitHub
  route, Homebrew prerequisites and actual distribution status. Homebrew
  submission remains pending; no license is selected.

### Other Changes
- Add a GitHub Pages workflow that validates the documentation, checklist and staged site artifact, then deploys the six allowlisted site files after relevant changes land on `main`; pull requests validate without deploying ([PR #10](https://github.com/luongnv89/cmail/pull/10)). @luongnv89
- Mirror the cmail-setup skill under `.agents/skills` for local agent discovery, link `.claude/skills/cmail-setup` to it, and mark `install.sh` executable ([PR #12](https://github.com/luongnv89/cmail/pull/12)). @luongnv89

**Full Changelog**: https://github.com/luongnv89/cmail/compare/v0.1.0...v0.2.0

## v0.1.0 — 2026-10-07

First release of **cmail**, a Bash CLI for custom-domain email using Cloudflare Email Routing to receive mail in Gmail and guided Gmail “Send mail as” configuration for outbound mail.

### Features
- `./cmail setup`: guide dependency installation, GoDaddy browser OAuth or optional PAT authentication, domain selection or explicitly confirmed purchase, Cloudflare token and zone setup, confirmed nameserver replacement, zone activation, destination verification, and forwarding-rule creation. Save configuration for subsequent runs and finish with manual Gmail send-as instructions. @luongnv89
- `./cmail status`: report Cloudflare zone status, Email Routing state, destination verification, and forwarding rules using the saved zone ID or domain lookup. @luongnv89
- `./cmail doctor`: check required tools, GoDaddy auth status, and Cloudflare token activity; display configuration excluding lines containing `TOKEN`, `PAT`, or `SECRET`. This command can install missing dependencies and create or secure the local configuration file. @luongnv89

### Bug Fixes
The setup reliability and recovery repair is included once via squash commit `3064c8a` ([PR #1](https://github.com/luongnv89/cmail/pull/1), closing [issue #2](https://github.com/luongnv89/cmail/issues/2)). All fixes below are by @luongnv89.

- Read and normalize current GoDaddy nameservers, skip equivalent sets, require confirmation for real replacements, and stop on failed or malformed lookups.
- Correct Cloudflare Email Routing activation and forwarding-rule JSON; reuse enabled routing and reject disabled or conflicting rules rather than overwriting them or reporting them ready.
- Use the zone’s owning account for destination APIs, paginate destination lists, and reuse verified or pending destinations instead of registering duplicates.
- Support explicit `CF_ACCOUNT_ID` selection and refuse ambiguous account discovery; preserve HTTP/transport diagnostics and distinguish API failures from pending DNS propagation.
- Harden configuration permissions, loading, and saving; add step-specific recovery actions, uncertain-write warnings, and a reminder that DNS changes are not rolled back automatically.

### Documentation
- Document `CF_ZONE_ID` and `DRY_RUN`; the latter previews only the nameserver change, not the whole setup. @luongnv89
- Expand token permission/resource-scope instructions, stopped-setup recovery, DNS migration warnings, and Gmail App Password and manual mailbox verification guidance ([PR #1](https://github.com/luongnv89/cmail/pull/1)). @luongnv89

### Other Changes
- Rename the initial `s-mail` project and command to `cmail`. @luongnv89
- Add six offline regression suites with mocked GoDaddy and Cloudflare calls ([PR #1](https://github.com/luongnv89/cmail/pull/1)). @luongnv89

### New Contributors
- @luongnv89 authored the initial implementation and subsequent changes.

### Important Notes
- Domain registration costs money. Nameserver replacement can disrupt existing websites or mail; migrate DNS records first.
- Cloudflare forwards mail rather than providing a mailbox. Cloudflare destination verification and Gmail alias confirmation require user action; Gmail send-as and end-to-end delivery are not automatically verified.
- `status` can create or secure the local configuration file. Neither `status` nor `doctor` should be described as strictly read-only locally.

**First-release history**: https://github.com/luongnv89/cmail/commits/3064c8ad09f3f10dc3a67766a3c80e481e561366
