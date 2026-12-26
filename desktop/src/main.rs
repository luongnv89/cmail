//! cmail's desktop app: for now, the addresses of every configured domain, as `cmail list` reports them,
//! the inboxes of every configured domain by Cloudflare account, an overview of every configured
//! domain, the checks of `cmail doctor`, the settings, which it changes as `cmail config set`
//! does, setup of a domain, as `cmail setup` does it, Cloudflare Email Sending, which it enables
//! and tests as `cmail sending enable` and `cmail notify` do, and the steps of `cmail send-as` as a
//! checklist.
//!
//! It can also move the files of cmail 0.8.0 to `domains.json`, as `cmail config migrate` does.
//!
//! It links the cmail core and uses only its configuration files: [`site`] says which domain a screen is for and where
//! the settings of that domain are. Every core operation runs through [`runner`], whose dialogs show what a change
//! does and ask first.

mod addresses;
mod domains;
mod godaddy;
mod health;
mod inboxes;
mod kept;
mod list;
mod migrate;
#[cfg(test)]
mod parity;
mod recheck;
mod runner;
mod selector;
mod send_as;
mod sending;
mod settings;
mod setup;
mod site;
mod startup;
mod theme;

use cmail::config;
use domains::{Overview, Row};
use eframe::egui;
use egui::accesskit::{Live, Role};
use health::Health;
use inboxes::Inboxes;
use kept::{Every, Kept, Stamps};
use list::{Listing, Listings};
use runner::{Answer, Kind, Message, Operation, Question, Workers};
use selector::Domains;
use settings::Settings;
use site::{Home, Site};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const USAGE: &str = "Usage: cmail-app [--config FILE] [--domain DOMAIN] [--screenshot FILE [--screen NAME]]

Shows the addresses of every configured domain: the one in your cmail
configuration file and those beside it. Also shows the inboxes
of every configured domain by Cloudflare account, every configured domain with
its setup, zone and Email Routing, the checks of cmail doctor, and the settings,
which you can change there. The Setup screen sets up receiving for a domain at
any registrar, as cmail setup does. The Sending screen enables Cloudflare Email
Sending and sends a test message, as cmail sending enable and cmail notify do.
The Send as screen shows the steps of cmail send-as as a checklist. Settings
exported in the environment, such as DOMAIN, are ignored: only the files count.

  --config FILE      configuration file (default: ~/.config/cmail/.env)
  --domain DOMAIN    configured domain to select (default: the only one, else all)
  --screenshot FILE  for checks: save this window as a PNG once loaded, then exit;
                     needs --config and CMAIL_CF_API=http://127.0.0.1:PORT,
                     so a check never reaches your real config or Cloudflare
  --screen NAME      with --screenshot: the screen to save, one of addresses,
                     inboxes, domains, health, settings, setup, sending, send-as
  -V, --version      print the version and exit
  -h, --help         print this help and exit";

#[derive(Debug, Default, PartialEq)]
struct Args {
    config: Option<PathBuf>,
    domain: Option<String>,
    screenshot: Option<PathBuf>,
    /// With --screenshot: the screen shown and saved instead of Addresses.
    screen: Option<Screen>,
    help: bool,
    version: bool,
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let mut parsed = Args::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let slot = match arg.as_str() {
            "--config" => &mut parsed.config,
            "--screenshot" => &mut parsed.screenshot,
            "--screen" => {
                let name = args.next().unwrap_or_default();
                let screen =
                    Screen::named(&name).ok_or(format!("--screen needs one of {}", Screen::NAMES.join(", ")))?;
                parsed.screen = Some(screen);
                continue;
            }
            "--domain" => {
                let domain = args.next().filter(|domain| config::domain_valid(domain));
                parsed.domain = Some(domain.ok_or("--domain needs a domain name such as example.com")?);
                continue;
            }
            "-h" | "--help" => {
                parsed.help = true;
                continue;
            }
            "-V" | "--version" => {
                parsed.version = true;
                continue;
            }
            _ => return Err(format!("unknown argument {arg}")),
        };
        *slot = Some(args.next().filter(|value| !value.is_empty()).ok_or(format!("{arg} needs a value"))?.into());
    }
    if parsed.screenshot.is_some() && parsed.config.is_none() {
        return Err("--screenshot needs --config".into());
    }
    if parsed.screen.is_some() && parsed.screenshot.is_none() {
        return Err("--screen needs --screenshot".into());
    }
    Ok(parsed)
}

/// Settings the environment could hold. The CLI lets them win over the file; the app ignores them,
/// so what it shows and changes is always what the file says.
fn drop_exported_settings() {
    for key in config::KEYS.into_iter().chain(["CMAIL_CONFIG", "ENV_FILE"]) {
        std::env::remove_var(key);
    }
}

/// Where the app looks for a tool such as gddy after PATH, for the user whose home is `home`. Opened
/// from Finder, the app gets the system's PATH, not the one a shell sets up.
fn tool_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let local = home.map(|home| home.join(".local/bin"));
    local.into_iter().chain(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from)).collect()
}

/// The API a check may use: this machine only, never the CLI's live default.
fn loopback(api: Option<String>) -> Result<String, String> {
    api.filter(|url| {
        let rest = url.strip_prefix("http://127.0.0.1:").unwrap_or_default();
        rest.split('/').next().is_some_and(|port| port.parse::<u16>().is_ok())
    })
    .ok_or("--screenshot needs CMAIL_CF_API=http://127.0.0.1:PORT".into())
}

/// What a screen shows: the addresses, unless said otherwise.
enum State<T = Listings> {
    Loading,
    Loaded(T),
    Failed(String),
}

/// The screens, which the sidebar on the left of the window chooses between.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Screen {
    Addresses,
    Inboxes,
    Domains,
    Health,
    Settings,
    Setup,
    Sending,
    SendAs,
}

impl Screen {
    /// Its name in the sidebar, and its heading while it asks for a domain.
    fn title(self) -> &'static str {
        match self {
            Screen::Addresses => "Addresses",
            Screen::Inboxes => "Inboxes",
            Screen::Domains => "Domains",
            Screen::Health => "Health",
            Screen::Settings => "Settings",
            Screen::Setup => "Setup",
            Screen::Sending => "Sending",
            Screen::SendAs => "Send as",
        }
    }

    /// The names --screen takes, in the order of [`Screen::named`].
    const NAMES: [&'static str; 8] =
        ["addresses", "inboxes", "domains", "health", "settings", "setup", "sending", "send-as"];

    fn named(name: &str) -> Option<Screen> {
        let screens = [
            Screen::Addresses,
            Screen::Inboxes,
            Screen::Domains,
            Screen::Health,
            Screen::Settings,
            Screen::Setup,
            Screen::Sending,
            Screen::SendAs,
        ];
        Screen::NAMES.iter().position(|known| *known == name).map(|index| screens[index])
    }
}

/// How a --screenshot run ended; None until it has.
type Outcome = Arc<Mutex<Option<Result<String, String>>>>;

/// The questions waiting for an answer, oldest first: the front one is on screen, and one that
/// arrives while another is open waits its turn instead of replacing it, so no question is lost
/// and counted as no. Each holds what has been typed into it.
pub type Dialogs = VecDeque<(Question, String)>;

struct App {
    /// What the app was opened on, with every configured domain, and the one selected.
    home: Home,
    /// The domains that the selector offers.
    choices: Domains,
    /// The domain that the screens about one domain show: the one selected. With all of them selected it is the default
    /// one, for the Health screen, as the others ask for one. Its name is empty while there is none to choose.
    shown: Site,
    /// What those screens hold for each domain they have shown. A change or a load ends here for the domain it was
    /// started for, also when another one is shown by then.
    kept: HashMap<Site, Kept>,
    /// The settings each domain had when a change last ended.
    stamps: Stamps,
    header: Header,
    screen: Screen,
    addresses: Every<list::Read>,
    inboxes: Every<inboxes::Read>,
    domains: Every<Row>,
    /// Changing where an address forwards, in a dialog on the Addresses screen.
    panel: addresses::Panel,
    /// The Health screen leaves out the checks that ask Cloudflare and GoDaddy, for every domain.
    offline: health::Offline,
    /// The Setup screen's form and the setup in progress.
    setup: setup::Wizard,
    /// Pending domains read again in the background, and the banner of those that became active.
    recheck: recheck::Recheck,
    /// The banner that offers to move the files of cmail 0.8.0 to `domains.json`.
    migrate: migrate::Offer,
    /// The questions waiting for an answer; the front one is on screen.
    dialog: Dialogs,
    workers: Workers,
    /// Taken when the screenshot is requested.
    screenshot: Option<PathBuf>,
    outcome: Outcome,
    /// Reload had the keyboard focus when pressed: give it back once Reload is drawn again.
    refocus: bool,
}

impl App {
    fn new(ctx: &egui::Context, home: Home, workers: Workers, screenshot: Option<PathBuf>, outcome: Outcome) -> App {
        theme::install(ctx);
        let mut app = App {
            header: Header::read(&home),
            stamps: Stamps::new(&home),
            shown: home.site_if_any(),
            home,
            choices: Domains::default(), // read with the first load, below
            kept: HashMap::new(),
            screen: Screen::Addresses,
            addresses: Every::default(),
            inboxes: Every::default(),
            domains: Every::default(),
            panel: addresses::Panel::default(),
            offline: health::Offline::default(),
            setup: setup::Wizard::default(),
            recheck: recheck::Recheck::new(),
            migrate: migrate::Offer::default(),
            dialog: Dialogs::new(),
            workers,
            screenshot,
            outcome,
            refocus: false,
        };
        app.load(ctx);
        app
    }

    /// Select `domain` for the screens about one domain, or all of them. What the screens hold for the one shown before
    /// stays.
    fn select(&mut self, domain: Option<String>) {
        self.home.select(domain);
        self.header = Header::read(&self.home);
        self.shown = self.home.site_if_any();
    }

    /// Read the sidebar again, with the domains to choose from. The one selected stays, also under the new name that a
    /// change gave it, until it is no longer configured.
    fn refresh(&mut self) {
        let mut selected = self.home.selected().map(str::to_string);
        // A list that cannot be read changes nothing here: the screens about every domain say why.
        if let Ok(choices) = Domains::read(&self.home) {
            if selected.is_some() {
                let now = self.home.after_change(&self.shown).domain().to_string();
                selected = selected.into_iter().chain([now]).find(|domain| choices.has(domain));
            }
            selected = selected.or_else(|| choices.only().map(str::to_string));
            self.choices = choices;
        }
        self.select(selected);
        self.migrate.look(&self.home);
    }

    /// Read the sidebar again before a load of a screen about one domain: the domain to load. An error when there is none.
    fn look(&mut self) -> cmail::error::Result<Site> {
        self.refresh();
        self.home.site()
    }

    /// Whether `screen` is about one domain and none is selected: it asks for one, and loads nothing.
    fn asks(&self, screen: Screen) -> bool {
        if self.home.selected().is_some() || !self.choices.is_choice() {
            return false;
        }
        match screen {
            Screen::Addresses | Screen::Inboxes | Screen::Domains | Screen::Setup => false,
            Screen::Sending | Screen::SendAs => true,
            // The settings of a file without a domain can only be corrected here.
            Screen::Settings => !self.choices.has_nameless(),
            Screen::Health => !self.choices.has_nameless() && self.shown.domain().is_empty(),
        }
    }

    /// What the screens about one domain hold for the one shown.
    fn kept(&mut self) -> &mut Kept {
        self.kept.entry(self.shown.clone()).or_default()
    }

    /// Load the domains that have not been read, in the background, so the window stays responsive while Cloudflare
    /// answers.
    fn load(&mut self, ctx: &egui::Context) {
        self.refresh();
        let workers = &self.workers;
        self.addresses.load(list::entries(&self.home), |entry| {
            Operation::load(workers, ctx, move |run| Ok(list::read(run, &entry)))
        });
    }

    fn load_inboxes(&mut self, ctx: &egui::Context) {
        self.refresh();
        let (workers, accounts) = (&self.workers, inboxes::Accounts::default());
        self.inboxes.load(list::entries(&self.home), |entry| {
            let accounts = accounts.clone();
            Operation::load(workers, ctx, move |run| Ok(inboxes::read(run, &entry, &accounts)))
        });
    }

    fn load_domains(&mut self, ctx: &egui::Context) {
        self.refresh();
        let workers = &self.workers;
        self.domains.load(domains::entries(&self.home), |entry| {
            Operation::load(workers, ctx, move |run| Ok(domains::row(run, &entry)))
        });
    }

    fn load_health(&mut self, ctx: &egui::Context) {
        let (site, offline) = (self.look(), self.offline.on);
        // The switch is for every domain: checks of another one that were started the other way run again.
        for kept in self.kept.values_mut().filter(|kept| kept.offline != offline) {
            kept.health.forget();
        }
        let load = Operation::load(&self.workers, ctx, move |run| health::load(run, &site?, offline));
        let kept = self.kept();
        kept.offline = offline;
        kept.health.start(load);
    }

    fn load_settings(&mut self, ctx: &egui::Context) {
        let _ = self.look();
        let site = self.shown.clone();
        let load = Operation::start(&self.workers, ctx, move |_| settings::load(site)); // asks nobody, so it need not wait
        self.kept().settings.start(load);
    }

    fn load_sending(&mut self, ctx: &egui::Context) {
        let site = self.look();
        let sending = &mut self.kept.entry(self.shown.clone()).or_default().sending;
        sending.load(&self.workers, ctx, site, false);
    }

    fn load_send_as(&mut self, ctx: &egui::Context) {
        let site = self.look();
        let load = Operation::start(&self.workers, ctx, move |_| send_as::load(&site?)); // as for the settings
        self.kept().send_as.start(load);
    }

    /// Start the change the Settings screen asked for, unless the screen is being read or changed. It asks first, and the
    /// screen keeps showing the settings until it ends. A setting is saved for the domain whose settings are on screen.
    fn change_settings(&mut self, ctx: &egui::Context, action: settings::Action) {
        let kept = self.kept.entry(self.shown.clone()).or_default();
        let Some(State::Loaded(settings)) = &kept.settings.state else { return };
        if kept.changing.is_some() {
            return;
        }
        let (site, home) = (settings.site.clone(), self.home.clone());
        kept.importing = matches!(action, settings::Action::Import(_));
        kept.changing = Some(match action {
            settings::Action::Save { key, value } => {
                Operation::start(&self.workers, ctx, move |run| settings::save(run, site, key, value))
            }
            settings::Action::Import(sources) => {
                Operation::start(&self.workers, ctx, move |run| settings::import(run, &home, &site, sources))
            }
        });
    }

    /// Take what has ended on the screens about one domain, for each domain. A question that an operation asks says which
    /// domain it is about.
    fn finish_kept(&mut self, ctx: &egui::Context) {
        let (mut enabled, mut changed) = (Vec::new(), Vec::new());
        for (site, kept) in &mut self.kept {
            let dialog = &mut self.dialog;
            kept.health.finished(dialog);
            kept.settings.finished(dialog);
            kept.send_as.finished(dialog);
            if about(dialog, site.domain(), |dialog| kept.sending.finished(dialog)) {
                enabled.push(site.clone());
            }
            let domain = if kept.importing { "" } else { site.domain() };
            if let Some(answer) = about(dialog, domain, |dialog| finished(&mut kept.changing, dialog)) {
                changed.push((site.clone(), answer));
            }
        }
        for site in enabled {
            self.after_enable(ctx, &site);
        }
        for (site, answer) in changed {
            self.after_settings(ctx, site, answer);
        }
    }

    /// Enable sending ended for `site`. It can have saved a token.
    fn after_enable(&mut self, ctx: &egui::Context, site: &Site) {
        let mut affected = self.stamps.renew(&self.home);
        if affected.remove(site) {
            self.forget_lists(site);
            self.kept.entry(site.clone()).or_default().forget_but_sending();
        } else if affected.is_empty() {
            return;
        }
        affected.iter().for_each(|site| self.forget(site));
        self.load(ctx);
    }

    /// A change on the Settings screen of `site` ended with `answer`.
    fn after_settings(&mut self, ctx: &egui::Context, site: Site, answer: Result<Settings, String>) {
        let kept = self.kept.entry(site.clone()).or_default();
        let is_shown = self.shown == site;
        let settings = match answer {
            Ok(settings) => settings,
            Err(error) => {
                kept.settings.state = Some(State::Failed(error));
                return;
            }
        };
        kept.form.finished(&settings);
        // A new DOMAIN in the app's own file, or the first domain there is: the screen goes on with that one.
        let now = if settings.changed() { self.home.after_change(&site) } else { site.clone() };
        let form = std::mem::take(&mut kept.form);
        if settings.changed() && is_shown && !now.domain().is_empty() {
            self.home.select(Some(now.domain().to_string()));
        }
        if settings.changed() {
            // The domains that an import is about are those whose settings are not the same now.
            let named = (!settings.import).then(|| site.clone());
            let affected: HashSet<Site> = self.stamps.renew(&self.home).into_iter().chain(named).collect();
            affected.iter().for_each(|site| self.forget(site));
        }
        let kept = self.kept.entry(now.clone()).or_default();
        kept.form = form;
        let settings = Settings { site: now, ..settings };
        let changed = settings.changed();
        kept.settings = kept::Load { state: Some(State::Loaded(settings)), running: None };
        if changed {
            self.load(ctx);
        }
    }

    /// A change has affected `site`: each screen reads it again when next shown.
    fn forget(&mut self, site: &Site) {
        self.forget_lists(site);
        if let Some(kept) = self.kept.get_mut(site) {
            kept.forget();
        }
    }

    /// [`App::forget`] on the screens about every domain.
    fn forget_lists(&mut self, site: &Site) {
        self.addresses.forget(site);
        self.inboxes.forget(site);
        self.domains.forget(site);
    }

    /// Forget the addresses of the other domains in `account` that `inbox` is not known to be verified for: a change to it
    /// can have registered it there, and they show its state too. Without an `account`, it can be that of any domain.
    fn forget_inbox(&mut self, account: Option<&str>, inbox: &str) {
        let is_same = |of: &str| account.is_none_or(|account| of == account);
        let shares = |listing: &Listing| is_same(&listing.account) && !listing.has_verified(inbox);
        let parts = self.addresses.parts().iter();
        let sharing = parts.filter(|(_, part)| part.as_ref().is_ok_and(shares)).map(|(site, _)| site);
        // One that is being read can have read the inboxes before the change.
        let in_account = |site: &&Site| {
            let saved = site.config().map(|config| config.get("CF_ACCOUNT_ID").to_string()).unwrap_or_default();
            saved.is_empty() || is_same(&saved)
        };
        let reading = self.addresses.running.iter().map(|(site, _)| site).filter(in_account);
        for site in sharing.chain(reading).cloned().collect::<Vec<_>>() {
            self.addresses.forget(&site);
        }
    }

    /// Setup ran for a domain, and changed its settings and Cloudflare: its addresses load again now, and the other screens
    /// read it again when next shown, with every other domain whose settings changed. A domain whose setup finished no
    /// longer needs the banner's notice telling the user to continue its setup, and its activation is not announced
    /// again.
    fn after_setup(&mut self, ctx: &egui::Context) {
        let mut affected = self.stamps.renew(&self.home);
        let domain = self.setup.domain();
        if !domain.is_empty() {
            let site = self.home.site_of(domain);
            if let Ok(config) = site.config() {
                // Setup does not save the account, and a new domain has not been read yet.
                let read = self.addresses.parts().get(&site).and_then(|part| part.as_ref().ok());
                let account = read.map(|listing| listing.account.clone());
                // Setup saves the inbox before it registers it: without one here, none was registered.
                let inbox = config.get("DEST_EMAIL");
                if !inbox.is_empty() {
                    self.forget_inbox(account.as_deref(), inbox);
                }
            }
            affected.insert(site);
        }
        affected.iter().for_each(|site| self.forget(site));
        self.load(ctx);
        // A domain set up here was announced by the setup itself: the banner drops its notice and
        // does not announce its activation again.
        if let Some(domain) = self.setup.finished_domain() {
            self.recheck.setup_finished(domain);
        }
        self.recheck.due();
    }

    /// Take the Addresses panel's change, once one has ended. The addresses read again after it replace those of its
    /// domain; when it wrote something but none came back — a registration waits for its
    /// verification email, or the reload after a made change failed — they load again
    /// now. The other screens read the domain again when next shown.
    fn panel_change(&mut self, ctx: &egui::Context) {
        let ended = self.panel.finished(&mut self.dialog);
        let Some(addresses::Ended { site, inbox, listing, changed: true }) = ended else { return };
        let before = self.addresses.parts().get(&site).and_then(|part| part.as_ref().ok());
        let account = listing.as_ref().or(before).map(|listing| listing.account.clone());
        self.forget_inbox(account.as_deref(), &inbox);
        let affected: HashSet<Site> = self.stamps.renew(&self.home).into_iter().chain([site.clone()]).collect();
        affected.iter().for_each(|site| self.forget(site));
        if let Some(listing) = listing {
            self.addresses.put(site, Ok(listing));
        }
        self.load(ctx);
    }

    /// Whether a change is in progress that saves settings, or can: the files must not move under it.
    fn changing(&self) -> bool {
        let changes = |kept: &Kept| kept.changing.is_some() || kept.sending.writing();
        self.setup.busy() || self.panel.busy() || self.kept.values().any(changes)
    }

    /// The files of the old layout were moved, or some of them. Every domain has its settings in another place then,
    /// so each screen reads all of them again when next shown, and the one on show now. The same domain stays
    /// selected, and what was typed for a domain goes with it.
    fn after_migration(&mut self, ctx: &egui::Context) {
        if self.stamps.renew(&self.home).is_empty() {
            self.refresh(); // nothing that a screen shows has changed
            return;
        }
        self.addresses.clear();
        self.inboxes.clear();
        self.domains.clear();
        for (site, mut kept) in std::mem::take(&mut self.kept) {
            kept.forget();
            let domain = site.domain();
            let now = if domain.is_empty() { self.home.shared() } else { self.home.site_of(domain) };
            self.kept.insert(now, kept);
        }
        self.load(ctx);
        self.recheck.stop(); // it reads the old files
        self.recheck.due();
    }

    /// Read pending domains again when due, whichever screen is shown; the Domains screen
    /// shows what was read.
    fn recheck_domains(&mut self, ctx: &egui::Context) {
        let fresh = self.recheck.update(&self.workers, ctx, &self.home);
        if !fresh.is_empty() {
            self.domains.merge(&fresh);
        }
    }

    /// Whether the screen on show is loading.
    fn busy(&self) -> bool {
        if self.asks(self.screen) {
            return false;
        }
        let kept = self.kept.get(&self.shown);
        match self.screen {
            // The domains that the screen does not show can still be loading.
            Screen::Addresses => self.addresses.is_reading(self.choices.chosen(&self.home)) || self.panel.busy(),
            Screen::Inboxes => self.inboxes.busy(),
            Screen::Domains => self.domains.busy(),
            Screen::Health => kept.is_some_and(|kept| kept.health.busy()),
            Screen::Settings => kept.is_some_and(|kept| kept.settings.busy() || kept.changing.is_some()),
            Screen::Setup => self.setup.busy(),
            Screen::Sending => kept.is_some_and(|kept| kept.sending.busy()),
            Screen::SendAs => kept.is_some_and(|kept| kept.send_as.busy()),
        }
    }

    /// Whether the screen on show has yet to be read, or to be read again after a change.
    fn unread(&self) -> bool {
        if self.asks(self.screen) {
            return false;
        }
        let kept = self.kept.get(&self.shown);
        match self.screen {
            // One that another program has added can be selected before the addresses are listed again.
            Screen::Addresses => self.addresses.unread() || self.addresses.misses(self.choices.chosen(&self.home)),
            Screen::Inboxes => self.inboxes.unread() || self.inboxes.misses(self.choices.chosen(&self.home)),
            Screen::Domains => self.domains.unread(),
            Screen::Health => kept.is_none_or(|kept| kept.health.unread()),
            Screen::Settings => kept.is_none_or(|kept| kept.settings.unread()),
            Screen::Setup => false, // nothing to read
            Screen::Sending => kept.is_none_or(|kept| kept.sending.unread()),
            Screen::SendAs => kept.is_none_or(|kept| kept.send_as.unread()),
        }
    }

    /// What the screen on show is waiting for.
    fn waiting(&self) -> Option<String> {
        if self.asks(self.screen) {
            return None;
        }
        let kept = self.kept.get(&self.shown);
        match self.screen {
            Screen::Addresses => self.addresses.waiting(), // a change says it in its dialog
            Screen::Inboxes => self.inboxes.waiting(),
            Screen::Domains => self.domains.waiting(),
            Screen::Health => kept?.health.waiting(),
            Screen::Settings => {
                let kept = kept?;
                kept.settings.waiting().or_else(|| kept.changing.as_ref()?.waiting())
            }
            Screen::Setup => None, // shown beside its own Cancel setup
            Screen::Sending => kept?.sending.waiting(),
            Screen::SendAs => kept?.send_as.waiting(),
        }
    }

    fn stop_waiting(&self) {
        match self.screen {
            Screen::Addresses => self.addresses.stop_waiting(),
            Screen::Inboxes => self.inboxes.stop_waiting(),
            Screen::Domains => self.domains.stop_waiting(),
            Screen::Setup => self.setup.stop_waiting(),
            Screen::Health | Screen::Settings | Screen::Sending | Screen::SendAs => {
                let Some(kept) = self.kept.get(&self.shown) else { return };
                match self.screen {
                    Screen::Health => kept.health.stop_waiting(),
                    Screen::Sending => kept.sending.stop_waiting(),
                    Screen::SendAs => kept.send_as.stop_waiting(),
                    _ => {
                        kept.settings.stop_waiting();
                        kept.changing.iter().for_each(Operation::stop_waiting);
                    }
                }
            }
        }
    }

    /// Load the screen on show: what has not been read, or with `reload` all it shows.
    fn load_shown(&mut self, ctx: &egui::Context, reload: bool) {
        match self.screen {
            Screen::Addresses => {
                if reload {
                    match self.choices.chosen(&self.home) {
                        Some(domain) => self.addresses.forget(&self.home.site_of(domain)),
                        None => self.addresses.clear(),
                    }
                }
                self.load(ctx);
            }
            Screen::Inboxes => {
                if reload {
                    match self.choices.chosen(&self.home).map(|domain| self.home.site_of(domain)) {
                        Some(site) => inboxes::sharing(self.inboxes.parts(), &site)
                            .iter()
                            .for_each(|site| self.inboxes.forget(site)),
                        None => self.inboxes.clear(),
                    }
                }
                self.load_inboxes(ctx);
            }
            Screen::Domains => {
                if reload {
                    self.domains.clear();
                }
                self.load_domains(ctx);
            }
            Screen::Health => self.load_health(ctx),
            Screen::Settings => self.load_settings(ctx),
            Screen::Setup => {}
            Screen::Sending => self.load_sending(ctx),
            Screen::SendAs => self.load_send_as(ctx),
        }
    }
}

/// Take what an operation asks with `take`, and have each question it adds to `dialog` say that it is about `domain`; an
/// empty one is not known.
fn about<R>(dialog: &mut Dialogs, domain: &str, take: impl FnOnce(&mut Dialogs) -> R) -> R {
    let before = dialog.len();
    let taken = take(dialog);
    if !domain.is_empty() {
        dialog.iter_mut().skip(before).for_each(|(question, _)| question.about(domain));
    }
    taken
}

/// How `operation` ended, once it has: its value, or the error and the lines it reported. A question
/// it asks joins the dialogs waiting.
fn finished<T>(operation: &mut Option<Operation<T>>, dialog: &mut Dialogs) -> Option<Result<T, String>> {
    let (answer, lines) = ended(operation, dialog)?;
    Some(answer.map_err(|error| std::iter::once(runner::describe(&error)).chain(lines).collect::<Vec<_>>().join("\n")))
}

/// How `operation` ended, once it has, and the lines it reported after its last question, kept
/// whether it failed or not. A question it asks joins the dialogs waiting.
fn ended<T>(
    operation: &mut Option<Operation<T>>,
    dialog: &mut Dialogs,
) -> Option<(cmail::error::Result<T>, Vec<String>)> {
    let ended = match operation.as_ref().and_then(Operation::poll)? {
        Message::Ask(question) => {
            dialog.push_back((question, String::new()));
            return None;
        }
        Message::Done(answer, lines) => (answer, lines),
    };
    *operation = None;
    Some(ended)
}

impl App {
    /// For --screenshot: once the addresses and the screen shown have loaded, save the window and
    /// close it. The summary printed is always the addresses', which the checks compare.
    fn take_screenshot(&mut self, ctx: &egui::Context) {
        if self.screenshot.is_none() {
            return;
        }
        if self.addresses.busy() || self.unread() || self.busy() {
            return;
        }
        let summary = match list::shown(self.addresses.shown(), None) {
            State::Loading => return,
            State::Loaded(every) => every.failure().map_or_else(|| Ok(every.summary()), Err),
            State::Failed(error) => Err(error),
        };
        let Some(path) = self.screenshot.take() else { return };
        let (outcome, window) = (self.outcome.clone(), ctx.clone());
        ctx.request_screenshot(move |image| {
            let saved = save_png(&path, &image).map_err(|error| format!("could not save {}: {error}", path.display()));
            *outcome.lock().unwrap() = Some(saved.and(summary));
            window.send_viewport_cmd(egui::ViewportCommand::Close);
            window.request_repaint();
        });
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.addresses.finished();
        self.inboxes.finished();
        self.domains.finished();
        self.panel_change(ctx);
        let domain = self.setup.domain().to_string();
        if about(&mut self.dialog, &domain, |dialog| self.setup.finished(dialog)) {
            self.after_setup(ctx);
        }
        self.finish_kept(ctx);
        if self.migrate.finished(&mut self.dialog) {
            self.after_migration(ctx);
        }
        self.recheck_domains(ctx);
        self.take_screenshot(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let waiting = self.waiting();
        let mut screen = self.screen;
        let (mut change, mut choice) = (None, None);
        let navigation = egui::Frame::NONE.fill(theme::SURFACE).inner_margin(egui::Margin {
            left: 20,
            right: 16,
            top: 24,
            bottom: 20,
        });
        // A window under 900 points wide keeps more of its width for the screen itself.
        let narrow = ui.available_width() < 900.0;
        egui::Panel::left("navigation")
            .resizable(false)
            .exact_size(if narrow { 172.0 } else { 208.0 })
            .frame(navigation)
            .show(ui, |ui| {
                // A short window scrolls the sidebar rather than cutting off its last screens.
                egui::ScrollArea::vertical().id_salt("navigation").show(ui, |ui| {
                    let selected = self.home.selected();
                    choice = sidebar(ui, &mut screen, &self.header, &self.choices, selected);
                });
            });
        if let Some(domain) = choice {
            self.select(domain);
        }
        let mut margin = egui::Margin::symmetric(if narrow { 20 } else { 32 }, 24);
        if waiting.is_some() {
            // The screen scrolls in all the height it gets, so the line and the button below it, two rows
            // of 26 points, need room of their own to stay in the window.
            margin.bottom += 2 * 26;
        }
        let page = egui::Frame::NONE.fill(theme::SURFACE).inner_margin(margin);
        let changing = self.changing();
        let (reload, stop) = egui::CentralPanel::default()
            .frame(page)
            .show(ui, |ui| {
                recheck::banner(ui, &mut self.recheck, &mut screen, &mut self.setup);
                if migrate::banner(ui, &mut self.migrate, changing) {
                    self.migrate.start(&self.workers, ui.ctx());
                }
                if self.migrate.busy() {
                    ui.disable(); // no change starts while the files move
                }
                if self.asks(screen) {
                    let above = |ui: &mut egui::Ui| {
                        if screen == Screen::SendAs {
                            send_as_notice(ui); // it shows in every state
                        }
                    };
                    if let Some((domain, by_keyboard)) = selector::ask(ui, screen.title(), &self.choices, above) {
                        self.select(Some(domain));
                        self.refocus = by_keyboard; // its button is gone, so the screen's own takes the focus
                    }
                    return (false, false);
                }
                let default = self.home.selected().is_none().then(|| self.shown.domain().to_string());
                let default = default.filter(|domain| !domain.is_empty() && self.choices.is_choice());
                let refocus = &mut self.refocus;
                let shown = &self.shown;
                let kept = self.kept.entry(shown.clone()).or_default();
                let reload = match screen {
                    Screen::Addresses => {
                        let (state, selected) = (self.addresses.shown(), self.choices.chosen(&self.home));
                        let (reload, change) = addresses::screen(ui, state, selected, refocus, &mut self.panel);
                        if let Some(change) = change {
                            self.panel.start(&self.workers, ui.ctx(), &self.home, change);
                        }
                        reload
                    }
                    Screen::Inboxes => inboxes_view(ui, self.inboxes.shown(), self.choices.chosen(&self.home), refocus),
                    Screen::Domains => domains_view(ui, self.domains.shown(), refocus),
                    Screen::Setup => {
                        if let Some(action) = setup::view(ui, &mut self.setup, &self.home) {
                            self.setup.start(&self.workers, ui.ctx(), action);
                        }
                        false // nothing to reload
                    }
                    // Each domain has its own ids, so undo in a field does not bring back what was typed for another one.
                    Screen::Health => {
                        let (health, offline) = (kept.health.shown(), &mut self.offline);
                        ui.push_id(shown, |ui| health_view(ui, health, refocus, offline, default.as_deref())).inner
                    }
                    Screen::Settings => {
                        let view =
                            |ui: &mut egui::Ui| settings_view(ui, kept.settings.shown(), refocus, &mut kept.form);
                        let (reload, asked) = ui.push_id(shown, view).inner;
                        change = asked;
                        reload
                    }
                    Screen::Sending => ui.push_id(shown, |ui| kept.sending.view(ui, refocus, &self.workers)).inner,
                    Screen::SendAs => {
                        let view = |ui: &mut egui::Ui| send_as_view(ui, kept.send_as.shown(), refocus, &mut kept.ticks);
                        ui.push_id(shown, view).inner
                    }
                };
                let stop = waiting.is_some_and(|text| {
                    ui.label(text);
                    ui.button("Stop waiting").clicked()
                });
                (reload, stop)
            })
            .inner;
        if stop {
            self.stop_waiting();
        }
        self.screen = screen;
        let reload = reload && !self.busy();
        if reload || self.unread() {
            self.load_shown(ui.ctx(), reload);
        }
        if let Some(action) = change {
            self.change_settings(ui.ctx(), action);
        }
        let answer = match self.dialog.front_mut() {
            Some((question, typed)) => dialog(ui.ctx(), question, typed),
            None => None,
        };
        if let Some(answer) = answer {
            if let Some((question, _)) = self.dialog.pop_front() {
                question.answer(answer);
            }
        }
    }

    /// Answer every open question no and stop the waits, before `main` waits for approved writes.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.dialog.clear();
        self.addresses = Every::default();
        self.inboxes = Every::default();
        self.domains = Every::default();
        self.panel = addresses::Panel::default();
        self.setup = setup::Wizard::default();
        self.migrate = migrate::Offer::default();
        self.kept.clear();
        self.recheck.stop();
    }
}

/// The configuration file and which tokens the screens for one domain use, never their values.
struct Header {
    config: PathBuf,
    /// Each secret setting by its name in the window, and whether it is set, as the Settings screen shows it.
    tokens: Vec<(&'static str, bool)>,
}

impl Header {
    /// The app's file and the tokens of the domain selected, or those in the app's file while all of them are. A file
    /// that cannot be read sets no token; the load then says why.
    fn read(home: &Home) -> Header {
        let site = if home.selected().is_some() { home.site_if_any() } else { home.shared() };
        let saved = site.config().ok();
        let tokens = config::KEYS
            .into_iter()
            .filter(|key| config::is_secret(key))
            .map(|key| (token_name(key), saved.as_ref().is_some_and(|saved| !saved.get(key).is_empty())))
            .collect();
        Header { config: home.file().to_path_buf(), tokens }
    }
}

fn token_name(key: &'static str) -> &'static str {
    match key {
        "CLOUDFLARE_API_TOKEN" => "Cloudflare token",
        "CF_SENDING_TOKEN" => "Sending token",
        "GDDY_PAT" => "GoDaddy token",
        other => other,
    }
}

/// The modal a question is drawn in, keyed by the question's own id: every question is a fresh
/// modal, so a follow-on one opens where its content puts it rather than where the last one stood.
fn modal_id(question: &Question) -> egui::Id {
    egui::Id::unique("question").with(question.id)
}

/// Draw a question as a modal dialog over the window; the answer once the user gives one.
/// Escape, a click beside the dialog, No and Cancel all answer no. The modal is the question's
/// own, by its id: a follow-on question opens as a fresh dialog at its final position, instead of
/// inheriting the previous one's place and shifting as the content height changes.
fn dialog(ctx: &egui::Context, question: &Question, typed: &mut String) -> Option<Answer> {
    let (shown, kind) = (&question.shown, &question.kind);
    let modal = egui::Modal::new(modal_id(question)).show(ctx, |ui| {
        ui.set_max_width(520.0);
        // What led to the question can be long, such as setup's token instructions: it scrolls, so
        // the question and its buttons stay in the window. A yes approves what was reported last, such as
        // the nameservers a change replaces, so a yes/no question opens at the end of a long text.
        let room = ui.ctx().content_rect().height() * 0.5;
        let at_end = matches!(kind, Kind::Confirm(_));
        egui::ScrollArea::vertical().max_height(room).stick_to_bottom(at_end).show(ui, |ui| {
            for line in shown {
                ui.label(line);
            }
            if matches!(kind, Kind::Confirm(_) | Kind::Choose { .. } | Kind::Pause) {
                scroll_by_page(ui); // no field here needs the keys
            }
        });
        let mut answer = None;
        let (question, field) = match kind {
            Kind::Confirm(question) => (question.as_str(), None),
            Kind::TypePhrase { question, phrase } => {
                (question.as_str(), Some((format!("Type {phrase} to continue"), false)))
            }
            Kind::Choose { question, .. } => (question.as_str(), None),
            Kind::Ask { question, secret } => (question.as_str(), Some((String::new(), *secret))),
            Kind::Pause => ("Continue when you are ready.", None),
        };
        ui.add_space(4.0);
        let question = ui.label(theme::strong(question)).id;
        if let Some((hint, secret)) = field {
            if !hint.is_empty() {
                ui.label(hint);
            }
            let edit = ui.add(egui::TextEdit::singleline(typed).password(secret)).labelled_by(question);
            // Return takes the focus out of the field: read that before the field takes it back. A typed
            // phrase approves a charge, so it needs OK: Return alone never sends it.
            let entered = edit.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if entered && matches!(kind, Kind::Ask { .. }) {
                answer = Some(Answer::Text(typed.clone()));
            }
            if ui.memory(|memory| memory.focused().is_none()) {
                edit.request_focus();
            }
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| match kind {
            Kind::Confirm(_) | Kind::Pause => {
                let (no, yes) = if matches!(kind, Kind::Pause) { ("Cancel", "Continue") } else { ("No", "Yes") };
                let no = ui.button(no);
                if ui.memory(|memory| memory.focused().is_none()) {
                    no.request_focus();
                }
                if no.clicked() {
                    answer = Some(Answer::No);
                }
                if theme::primary(ui, yes).clicked() {
                    answer = Some(Answer::Yes);
                }
            }
            Kind::Choose { options, .. } => {
                ui.vertical(|ui| {
                    // One option per line, in a list that scrolls, so a long one such as the
                    // domains of a GoDaddy account keeps Cancel in the window.
                    let room = ui.ctx().content_rect().height() * 0.25;
                    let mut first = None;
                    // The row this list is in is one button high: without a minimum the list takes its height
                    // from that. The margin keeps the focus ring of the first and the last option whole.
                    let list =
                        egui::ScrollArea::vertical().id_salt("options").max_height(room).min_scrolled_height(room);
                    list.content_margin(egui::Margin::symmetric(0, 2)).show(ui, |ui| {
                        for (index, option) in options.iter().enumerate() {
                            let button = ui.button(option);
                            if button.clicked() {
                                answer = Some(Answer::Pick(index));
                            }
                            first.get_or_insert(button);
                        }
                    });
                    let cancel = ui.button("Cancel");
                    // The first option takes the focus, as No does above, so the question is read
                    // out and the keyboard starts on an option.
                    if ui.memory(|memory| memory.focused().is_none()) {
                        first.as_ref().unwrap_or(&cancel).request_focus();
                    }
                    if cancel.clicked() {
                        answer = Some(Answer::No);
                    }
                });
            }
            Kind::TypePhrase { .. } | Kind::Ask { .. } => {
                if theme::primary(ui, "OK").clicked() {
                    answer = Some(Answer::Text(typed.clone()));
                }
                if ui.button("Cancel").clicked() {
                    answer = Some(Answer::No);
                }
            }
        });
        answer
    });
    let closed = modal.should_close();
    modal.inner.or(closed.then_some(Answer::No))
}

/// The window's name. The OS title alone leaves the window unnamed for AT-SPI on Linux.
const TITLE: &str = "cmail";

/// The logo's mark, assets/logo/logo-mark.svg at 128 pixels. It is decoded once and kept in the
/// context; the mipmaps keep it smooth at the size it is drawn.
fn logo_mark(ctx: &egui::Context) -> egui::TextureHandle {
    let id = egui::Id::unique("logo-mark");
    if let Some(texture) = ctx.data(|data| data.get_temp(id)) {
        return texture;
    }
    let png = include_bytes!("../assets/icon/logo-mark.png");
    let mark = eframe::icon_data::from_png_bytes(png).expect("the built-in logo is a valid PNG");
    let image = egui::ColorImage::from_rgba_unmultiplied([mark.width as usize, mark.height as usize], &mark.rgba);
    let smooth = egui::TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear));
    let texture = ctx.load_texture("logo-mark", image, smooth);
    ctx.data_mut(|data| data.insert_temp(id, texture.clone()));
    texture
}

/// The column on the left of every screen: the logo and the app's name, the domain selector, the screens, then the
/// version, the file the app reads and which tokens it sets, never their values. The new choice of the selector,
/// once there is one.
fn sidebar(
    ui: &mut egui::Ui,
    screen: &mut Screen,
    header: &Header,
    choices: &Domains,
    selected: Option<&str>,
) -> Option<Option<String>> {
    ui.horizontal(|ui| {
        // Decorative: the name beside it says the same to a screen reader. It is drawn once the
        // name's place is known, centred on it, with the image's clear edge left of the column.
        let (size, edge) = (30.0, 2.5);
        let left = ui.cursor().left() - edge;
        ui.add_space(size - 2.0 * edge + theme::GAP);
        let name = ui.label(egui::RichText::new(TITLE).font(theme::display(28.0))).rect;
        let place =
            egui::Rect::from_center_size(egui::pos2(left + size / 2.0, name.center().y), egui::Vec2::splat(size));
        let whole = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
        ui.painter().image(logo_mark(ui.ctx()).id(), place, whole, egui::Color32::WHITE);
    });
    let choice = selector::view(ui, choices, selected);
    ui.add_space(theme::GAP);
    switcher(ui, screen);
    ui.add_space(theme::GAP * 2.0);
    let line = ui.cursor().top();
    ui.painter().hline(ui.max_rect().x_range(), line, egui::Stroke::new(1.0, theme::LINE));
    ui.add_space(theme::GAP * 2.0);
    let small = |text: String| egui::Label::new(egui::RichText::new(text).small().color(theme::MUTED)).wrap();
    ui.add(small(format!("Version {}", cmail::VERSION)));
    ui.add_space(theme::GAP / 2.0);
    ui.add(small(format!("Configuration file: {}", header.config.display())));
    ui.add_space(theme::GAP / 2.0);
    for (name, set) in &header.tokens {
        ui.add(small(format!("{name}: {}", if *set { "set" } else { "not set" })));
    }
    choice
}

/// Choose a screen, from four groups by task. Addresses comes first and is shown at start.
fn switcher(ui: &mut egui::Ui, screen: &mut Screen) {
    // The smallest window has room for every screen below the domain selector only if they are closer together.
    let is_short = ui.ctx().content_rect().height() < 460.0;
    let (gap, height) = if is_short { (theme::GAP / 2.0, 24.0) } else { (theme::GAP, 26.0) };
    // The group names differ from every screen's, so each screen's name finds one button.
    let groups = [
        ("Receive mail", [Screen::Addresses, Screen::Inboxes]),
        ("Your domains", [Screen::Domains, Screen::Setup]),
        ("Send mail", [Screen::Sending, Screen::SendAs]),
        ("This app", [Screen::Health, Screen::Settings]),
    ];
    for (index, (group, screens)) in groups.into_iter().enumerate() {
        if index > 0 {
            ui.add_space(gap);
        }
        ui.label(egui::RichText::new(group).small().color(theme::MUTED));
        ui.spacing_mut().item_spacing.y = 0.0;
        for value in screens {
            if nav_item(ui, *screen == value, value.title(), height).clicked() {
                *screen = value;
            }
        }
        ui.spacing_mut().item_spacing.y = theme::GAP;
    }
}

/// One screen in the sidebar. The screen shown is in 600 weight with a green bar beside it: the
/// weight carries the state, the bar repeats it. Hover underlines the name; keyboard focus
/// draws the 2 px ring every control has.
fn nav_item(ui: &mut egui::Ui, selected: bool, name: &str, height: f32) -> egui::Response {
    let font = if selected { theme::semibold(13.0) } else { egui::FontId::proportional(13.0) };
    let galley = ui.painter().layout_no_wrap(name.to_owned(), font, theme::TEXT);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), egui::Sense::click());
    let enabled = ui.is_enabled();
    response.widget_info(|| egui::WidgetInfo::selected(Role::Button, enabled, selected, name));
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let text = egui::pos2(rect.left() + 12.0, rect.center().y - galley.size().y / 2.0);
        if selected {
            let bar = egui::Rect::from_min_size(
                rect.left_top() + egui::vec2(0.0, 6.0),
                egui::vec2(3.0, rect.height() - 12.0),
            );
            painter.rect_filled(bar, 0.0, theme::ACCENT);
        } else if response.hovered() {
            let under = text.y + galley.size().y;
            painter.hline(text.x..=text.x + galley.size().x, under, egui::Stroke::new(1.0, theme::TEXT));
        }
        if response.has_focus() {
            let ring = egui::Stroke::new(2.0, theme::TEXT);
            painter.rect_stroke(rect, theme::RADIUS, ring, egui::StrokeKind::Inside);
        }
        painter.galley(text, galley, theme::TEXT);
    }
    response
}

/// A heading below the window's own, such as an account on the Inboxes screen.
fn subheading(ui: &mut egui::Ui, text: &str) {
    ui.add_space(theme::GAP / 2.0);
    let id = ui.label(egui::RichText::new(text).font(theme::semibold(15.0)).color(theme::TEXT)).id;
    ui.ctx().accesskit_node_builder(id, |node| {
        node.set_role(Role::Heading);
        node.clear_value();
        node.set_label(text);
        node.set_level(2);
    });
}

/// The configured domains that could not be loaded, and why, below what a screen shows of the others.
fn not_loaded(ui: &mut egui::Ui, skipped: &[(String, String)]) {
    if skipped.is_empty() {
        return;
    }
    ui.add_space(8.0);
    subheading(ui, "Not loaded");
    for (domain, reason) in skipped {
        ui.label(format!("{domain}: {reason}"));
    }
}

/// Draw the addresses of the domain `selected` in the sidebar, or of all of them, each in a section of its own; true
/// when the user asked to reload. A click on an address opens it in `panel`.
fn view(
    ui: &mut egui::Ui,
    state: &State<Listings>,
    selected: Option<&str>,
    refocus: &mut bool,
    panel: &mut addresses::Panel,
) -> bool {
    let words = Words { loading: (TITLE, "Loading addresses…"), failed: "Could not load addresses" };
    let state = list::shown(state, selected);
    let is_partial = matches!(&state, State::Loaded(shown) if shown.is_loading());
    screen(
        ui,
        &state,
        is_partial,
        refocus,
        words,
        |shown| (shown.title(), shown.summary()),
        |ui, shown| {
            page(ui, ("addresses", selected), |ui| {
                let mut listings = shown.listings().peekable();
                if listings.peek().is_some() {
                    let hint = if listings.any(|listing| !listing.addresses.is_empty()) {
                        "Choose an address to change where it forwards. The catch-all is not changed here."
                    } else {
                        "No rule names a single address, so there is nothing to change here."
                    };
                    ui.label(egui::RichText::new(hint).color(theme::MUTED));
                    ui.add_space(theme::GAP);
                }
                sections(ui, shown, panel);
                scroll_with_keys(ui);
            });
        },
    )
}

/// Draw the Inboxes screen for the domain `selected` in the sidebar, or for all of them; true when the user asked to
/// reload.
fn inboxes_view(ui: &mut egui::Ui, state: &State<Inboxes>, selected: Option<&str>, refocus: &mut bool) -> bool {
    let words = Words { loading: ("Inboxes", "Loading inboxes…"), failed: "Could not load inboxes" };
    screen(
        ui,
        &inboxes::shown(state, selected),
        false,
        refocus,
        words,
        |loaded| ("Inboxes".into(), loaded.summary()),
        |ui, loaded| {
            page(ui, ("inboxes", selected), |ui| {
                inboxes::view(ui, loaded, selected);
                scroll_with_keys(ui);
            });
        },
    )
}

/// Draw the Health screen; true when the user asked to run the checks again, also by turning
/// offline mode on or off. `default` is the default domain, when the checks are for it because all of them are selected.
fn health_view(
    ui: &mut egui::Ui,
    state: &State<Health>,
    refocus: &mut bool,
    offline: &mut health::Offline,
    default: Option<&str>,
) -> bool {
    let words = Words { loading: ("Health", "Running the checks…"), failed: "Could not run the checks" };
    let mut turned = false;
    let reload = screen(
        ui,
        state,
        false,
        refocus,
        words,
        |loaded| ("Health".into(), loaded.summary()),
        |ui, loaded| {
            page(ui, "health", |ui| {
                if let Some(default) = default {
                    ui.label(format!(
                        "These checks are for {default}, the default domain. To check another one, choose it in the \
                         Domain list above the screens on the left."
                    ));
                }
                turned = health::view(ui, loaded, offline);
                scroll_with_keys(ui);
            });
        },
    );
    reload || turned
}

/// Draw the Settings screen: true when the user asked to reload, and the change they asked for.
fn settings_view(
    ui: &mut egui::Ui,
    state: &State<Settings>,
    refocus: &mut bool,
    form: &mut settings::Form,
) -> (bool, Option<settings::Action>) {
    let words = Words { loading: ("Settings", "Loading settings…"), failed: "Could not load settings" };
    let mut change = None;
    let reload = screen(
        ui,
        state,
        false,
        refocus,
        words,
        |loaded| ("Settings".into(), loaded.summary()),
        |ui, loaded| {
            page(ui, "settings", |ui| {
                change = settings::view(ui, loaded, form);
                // The keys move the text cursor while a field is being typed in.
                if !ui.ctx().egui_wants_keyboard_input() {
                    scroll_with_keys(ui);
                }
            });
        },
    );
    (reload, change)
}

/// Draw the Send as screen; true when the user asked to reload.
fn send_as_view(
    ui: &mut egui::Ui,
    state: &State<cmail::send_as::Guide>,
    refocus: &mut bool,
    ticks: &mut send_as::Ticks,
) -> bool {
    let words = Words { loading: ("Send as", "Loading the guide…"), failed: "Could not load the guide" };
    // The January 2027 notice shows in every state, so a guide that fails to load still tells the
    // user Gmail Send as is going away; loaded, it sits above the first step as before.
    let reload = screen(
        ui,
        state,
        false,
        refocus,
        words,
        |loaded| ("Send as".into(), send_as::summary(loaded)),
        |ui, loaded| {
            page(ui, "send as", |ui| {
                send_as_notice(ui);
                send_as::view(ui, loaded, ticks);
                scroll_with_keys(ui);
            });
        },
    );
    if !matches!(state, State::Loaded(_)) {
        send_as_notice(ui);
    }
    reload
}

fn send_as_notice(ui: &mut egui::Ui) {
    ui.label(theme::strong(send_as::NOTICE));
    ui.add_space(8.0);
}

/// Draw the Domains screen; true when the user asked to reload.
fn domains_view(ui: &mut egui::Ui, state: &State<Overview>, refocus: &mut bool) -> bool {
    let words = Words { loading: ("Domains", "Loading domains…"), failed: "Could not load domains" };
    screen(
        ui,
        state,
        false,
        refocus,
        words,
        |loaded| ("Domains".into(), loaded.summary()),
        |ui, loaded| {
            page(ui, "domains", |ui| {
                domains::view(ui, loaded);
                scroll_with_keys(ui);
            });
        },
    )
}

/// A screen's heading and status while it loads, and its status when the load failed.
struct Words {
    loading: (&'static str, &'static str),
    failed: &'static str,
}

/// Draw a screen: its heading and status, with Reload beside them once there is something to
/// reload, then what it shows once loaded. True when the user asked to reload.
///
/// There is no Reload while loading, so egui drops its focus: `refocus` remembers a
/// reload pressed from the keyboard and gives the focus back when Reload returns. A screen that
/// `is_partial` is still loading some of what it shows, and already draws the rest.
fn screen<T>(
    ui: &mut egui::Ui,
    state: &State<T>,
    is_partial: bool,
    refocus: &mut bool,
    words: Words,
    title: impl FnOnce(&T) -> (String, String),
    body: impl FnOnce(&mut egui::Ui, &T),
) -> bool {
    let (heading, status) = match state {
        State::Loading => (words.loading.0.to_owned(), words.loading.1.to_owned()),
        State::Failed(message) => (words.failed.to_owned(), message.clone()),
        State::Loaded(loaded) if is_partial => (title(loaded).0, words.loading.1.to_owned()),
        State::Loaded(loaded) => title(loaded),
    };
    // Every state draws these two first, so they keep their ids; a screen reader reads
    // out the status's new text when a load starts, finishes or fails, and not the
    // heading's, so a reload is announced once.
    // The heading and status on the left, Reload on the right once there is something to reload.
    let mut reload = None;
    ui.horizontal_top(|ui| {
        let room = (ui.available_width() - 104.0).max(160.0);
        ui.allocate_ui_with_layout(egui::vec2(room, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            // A failed load says why in the error colour; any other status is secondary.
            let tone = if matches!(state, State::Failed(_)) { theme::DANGER } else { theme::MUTED };
            headline_in(ui, &heading, &status, tone);
        });
        if !is_partial && !matches!(state, State::Loading) {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| reload = Some(ui.button("Reload")));
        }
    });
    rule(ui);
    if let State::Loaded(loaded) = state {
        body(ui, loaded);
    }
    let Some(reload) = reload else {
        if has_gone_on(ui) || ui.memory(|memory| memory.top_modal_layer().is_some()) {
            *refocus = false;
        }
        return false;
    };
    if std::mem::take(refocus) {
        reload.request_focus();
    }
    keep_side_arrows(&reload);
    let clicked = reload.clicked();
    *refocus = clicked && reload.has_focus();
    clicked
}

/// Whether the user has gone on to another control, so that one which comes back later must not take the focus from it.
/// The focus stays for a moment on a control that is no longer drawn, which does not count.
fn has_gone_on(ui: &egui::Ui) -> bool {
    let is_drawn = |id| ui.ctx().viewport(|viewport| viewport.this_pass.widgets.get(id).is_some());
    ui.memory(egui::Memory::focused).is_some_and(is_drawn) || ui.input(|input| input.pointer.any_pressed())
}

/// The 1 px black line under a screen's heading: the one firm line on a page, as on the website.
fn rule(ui: &mut egui::Ui) {
    ui.add_space(theme::GAP / 2.0);
    let y = ui.cursor().top();
    ui.painter().hline(ui.max_rect().x_range(), y, egui::Stroke::new(1.0, theme::TEXT));
    ui.add_space(theme::GAP * 1.5);
}

/// A screen's heading and the status under it. The status is read out when its text
/// changes and the heading is not, so a reload is announced once. It also names the window.
fn headline(ui: &mut egui::Ui, heading: &str, status: &str) {
    headline_in(ui, heading, status, theme::MUTED);
}

/// [`headline`], with the status in `tone`.
fn headline_in(ui: &mut egui::Ui, heading: &str, status: &str, tone: egui::Color32) {
    ui.ctx().accesskit_node_builder(egui::accesskit_root_id(), |window| window.set_label(TITLE));
    let heading_id = ui.heading(heading).id;
    let status = ui.label(egui::RichText::new(status).color(tone)).id;
    ui.ctx().accesskit_node_builder(heading_id, |node| {
        // A label's text is its value; a heading is named by its label. It is not a live
        // region: a load is announced once, through the status below.
        node.set_role(Role::Heading);
        node.clear_value();
        node.set_label(heading);
        node.set_level(1);
    });
    ui.ctx().accesskit_node_builder(status, |node| node.set_live(Live::Polite));
}

/// Draw a screen's content in a scroll area, and return where the area is. It takes the width of the screen also when the content is
/// narrower, so its scrollbar is at the right edge and not on the content. Each page that `shows` something else opens
/// at its top and keeps its own place. Only the area depends on that: the ids in it stay as they are, and so does the
/// keyboard focus.
fn page(ui: &mut egui::Ui, shows: impl egui::AsIdSalt, content: impl FnOnce(&mut egui::Ui)) -> egui::Rect {
    // The area cuts off what is drawn outside it, such as the ring of a focused field: it starts a little
    // before the content, which stays in line with the heading, and ends a little after it.
    const REACH: i8 = 4;
    let screen = ui.available_rect_before_wrap();
    let room = screen.with_min_x(screen.left() - f32::from(REACH));
    let area = egui::ScrollArea::both().id_salt(shows).auto_shrink([false, true]);
    let area = area.content_margin(egui::Margin::symmetric(REACH, 0));
    // Not a scope: that would widen the screen, and move what is drawn below the area out of line.
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(room));
    let content = |ui: &mut egui::Ui| {
        content(ui);
        scroll_to_focused(ui);
    };
    let shown = area.show(&mut child, content).inner_rect;
    ui.advance_cursor_after_rect(child.min_rect().intersect(screen));
    shown
}

/// Left and Right scroll the page, so on `focused` they do not move the keyboard focus to a widget beside it.
fn keep_side_arrows(focused: &egui::Response) {
    let filter = egui::EventFilter { horizontal_arrows: true, ..Default::default() };
    if focused.has_focus() {
        focused.ctx.memory_mut(|memory| memory.set_focus_lock_filter(focused.id, filter));
    }
}

/// egui scrolls by wheel and drag only. A page keeps a little of the last one in view;
/// Left and Right move a page sideways, for a window too narrow or zoomed for every column.
fn scroll_with_keys(ui: &egui::Ui) {
    // The keys move the text cursor while a field is being typed in, and a dialog covers the page.
    if ui.ctx().text_edit_focused() || ui.memory(|memory| memory.top_modal_layer().is_some()) {
        return;
    }
    scroll_by_page(ui);
    let side = ui.clip_rect().width() * 0.8;
    scroll_on(ui, [(egui::Key::ArrowLeft, egui::vec2(side, 0.0)), (egui::Key::ArrowRight, egui::vec2(-side, 0.0))]);
}

/// Page Up, Page Down, Home and End scroll what `ui` is in.
fn scroll_by_page(ui: &egui::Ui) {
    let (page, all) = (ui.clip_rect().height() * 0.8, ui.min_rect().height());
    let keys = [
        (egui::Key::PageUp, egui::vec2(0.0, page)),
        (egui::Key::PageDown, egui::vec2(0.0, -page)),
        (egui::Key::Home, egui::vec2(0.0, all)),
        (egui::Key::End, egui::vec2(0.0, -all)),
    ];
    scroll_on(ui, keys);
}

/// Scroll the widget that has just got the keyboard focus into view, if it is in the scroll area `ui` is in: egui does
/// not. Only once, so the user can scroll away from it, and not when the screen scrolls to something else, such as the
/// outcome of a change. Call it after the content.
fn scroll_to_focused(ui: &egui::Ui) {
    if ui.memory(|memory| memory.top_modal_layer().is_some()) {
        return; // the focus is in the dialog
    }
    let focused = ui.memory(egui::Memory::focused);
    let last = egui::Id::unique("last focused widget");
    let before = ui.data_mut(|data| std::mem::replace(data.get_temp_mut_or_default(last), focused));
    let Some(id) = focused.filter(|_| focused != before) else { return };
    // What is clicked is in view already, and text that moves under a pressed button is selected.
    if ui.input(|input| input.pointer.any_down()) {
        return;
    }
    let target = ui.ctx().viewport(|viewport| {
        let pass = &viewport.this_pass;
        let ((layer, area), (its_layer, place)) = (pass.widgets.order(ui.unique_id())?, pass.widgets.order(id)?);
        // What the area holds comes after it; what is drawn below the area is not there yet.
        let is_here = its_layer == layer && place > area && pass.scroll_target.iter().all(Option::is_none);
        pass.widgets.get(id).filter(|_| is_here).map(|widget| widget.rect)
    });
    if let Some(rect) = target {
        ui.scroll_to_rect(rect, None);
    }
}

fn scroll_on<const N: usize>(ui: &egui::Ui, keys: [(egui::Key, egui::Vec2); N]) {
    for (key, delta) in keys {
        if ui.input(|input| input.key_pressed(key)) {
            ui.scroll_with_delta(delta);
        }
    }
}

/// One row of the Addresses table.
struct AddressRow<'a> {
    name: String,
    target: &'a str,
    status: &'static str,
    /// The address it names and its listing, which a click opens; none for a catch-all or a custom matcher.
    opens: Option<(&'a list::Listing, &'a list::Forwarding)>,
}

/// The rows of a domain's table: its addresses, then its catch-all, configured or not. Unless the screen
/// `is_one` domain's, a row that names no address names the domain instead, as the Inboxes screen does.
fn address_rows(listing: &Listing, is_one: bool) -> Vec<AddressRow<'_>> {
    let status = |row: &list::Row| if row.enabled { "enabled" } else { "disabled" };
    let of_domain = |text: &str| if is_one { text.to_string() } else { format!("{text} of {}", listing.domain) };
    let rows = listing.rows.iter().map(|row| {
        let known = listing.addresses.iter().find(|known| known.address.eq_ignore_ascii_case(&row.address));
        AddressRow {
            name: if known.is_some() { row.address.clone() } else { of_domain(&row.address) },
            target: &row.target,
            status: status(row),
            opens: known.map(|known| (listing, known)),
        }
    });
    let (name, target, status) = match &listing.catch_all {
        Some(row) => (of_domain(&row.address), row.target.as_str(), status(row)),
        None => (of_domain("catch-all"), "", "not configured"),
    };
    rows.chain([AddressRow { name, target, status, opens: None }]).collect()
}

/// `text` in lines of at most `width`.
fn wrapped(ui: &egui::Ui, text: &str, width: f32) -> std::sync::Arc<egui::Galley> {
    egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Wrap), width, egui::TextStyle::Body)
}

/// How wide the columns of the address tables are: the same in every section, so that they are in line.
struct Columns {
    /// Where an address and a target wrap.
    address: f32,
    target: f32,
    /// What each column takes at least, also in a section with only short texts.
    least: [f32; 3],
    gap: f32,
}

impl Columns {
    fn of<'a>(ui: &egui::Ui, rows: impl Iterator<Item = &'a AddressRow<'a>> + Clone) -> Columns {
        // Grid cells do not wrap; destinations get the width the other columns leave, so Status stays in view.
        let width = |text: &str| wrapped(ui, text, f32::INFINITY).size().x;
        // Addresses are set in Plex Mono, so they are measured in it too.
        let addresses = rows.clone().map(|row| theme::width(ui, theme::mono(&row.name))).fold(0.0, f32::max);
        let targets = rows.map(|row| width(row.target)).fold(0.0, f32::max);
        let room = ui.available_width() - width("not configured") - 2.0 * 24.0;
        let (address, target) = theme::columns(room, addresses, targets);
        // What the columns leave goes between them, so the table fills a wide window; not so much that a row is
        // hard to follow.
        let gap = 24.0 + ((room - addresses - targets) / 2.0).clamp(0.0, 120.0);
        Columns { address, target, least: [addresses.min(address), targets.min(target), 0.0], gap }
    }
}

/// The addresses of each domain under its name. One domain has only its table: the screen's heading names it.
fn sections(ui: &mut egui::Ui, shown: &list::Shown, panel: &mut addresses::Panel) {
    let is_one = shown.is_one();
    let listings = shown.sections.iter().map(|section| section.listing());
    let tables: Vec<Vec<AddressRow>> =
        listings.map(|listing| listing.map_or_else(Vec::new, |listing| address_rows(listing, is_one))).collect();
    let columns = Columns::of(ui, tables.iter().flatten());
    let width = ui.available_width();
    for (section, rows) in shown.sections.iter().zip(tables) {
        // Its ids do not depend on the sections above it, so the keyboard focus stays when one of them has loaded.
        ui.push_id(&section.name, |ui| {
            ui.set_max_width(width); // a table that is wider than a narrow window does not widen the texts below it
            if !is_one {
                subheading(ui, &section.name);
            }
            match &section.read {
                None => {
                    ui.label(egui::RichText::new("Loading…").color(theme::MUTED));
                }
                Some(Err(failure)) => {
                    let why = format!("Could not load: {}", failure.hinted);
                    ui.label(egui::RichText::new(why).color(theme::DANGER));
                }
                Some(Ok(_)) if is_one => table(ui, "Addresses", rows, &columns, panel),
                Some(Ok(_)) => table(ui, &format!("Addresses of {}", section.name), rows, &columns, panel),
            }
            if !is_one {
                ui.add_space(theme::GAP);
            }
        });
    }
}

/// The table of a domain's addresses, called `name`; a click on the row of an address opens it in `panel`.
fn table(ui: &mut egui::Ui, name: &str, rows: Vec<AddressRow>, columns: &Columns, panel: &mut addresses::Panel) {
    egui::Grid::new("addresses").num_columns(3).spacing([columns.gap, 8.0]).show(ui, |ui| {
        ui.ctx().accesskit_node_builder(ui.unique_id(), |node| {
            node.set_role(Role::Table);
            node.set_label(name);
            node.set_row_count(rows.len() + 1); // the title row too
            node.set_column_count(3);
        });
        let titles = ["Address", "Forwards to", "Status"].map(|title| egui::Label::new(theme::strong(title)));
        draw_row(ui, 0, Role::ColumnHeader, titles, columns.least);
        ui.end_row();
        for (index, row) in rows.into_iter().enumerate() {
            let target = wrapped(ui, row.target, columns.target).into();
            let address = theme::wrapped(ui, theme::mono(&row.name), columns.address).into();
            let cells = [address, target, theme::toned(row.status).into()];
            let Some((listing, forwarding)) = row.opens else {
                table_row(ui, index + 1, Role::Cell, cells);
                continue;
            };
            let (address, clicked) = button_row(ui, index + 1, &row.name, cells);
            if panel.gives_back(&forwarding.address) {
                address.request_focus();
            }
            if clicked {
                panel.open(listing, forwarding, address.has_focus());
            }
        }
    });
}

/// One grid row, also a table row for a screen reader: it can then say which address a
/// status belongs to. egui::Grid itself adds no row or cell to the accessibility tree.
fn table_row<const N: usize>(ui: &mut egui::Ui, index: usize, role: Role, cells: [egui::WidgetText; N]) {
    draw_row(ui, index, role, cells.map(egui::Label::new), [0.0; N]);
    ui.end_row();
}

/// A [`table_row`] that is clicked as a whole. Its first cell is a button called `name`, for the keyboard and
/// a screen reader. That button, and whether the row was clicked.
fn button_row<const N: usize>(
    ui: &mut egui::Ui,
    index: usize,
    name: &str,
    cells: [egui::WidgetText; N],
) -> (egui::Response, bool) {
    let mut first = true;
    // Text that can be selected would take the click.
    let cells = cells.map(|text| {
        let label = egui::Label::new(text).selectable(false);
        if std::mem::take(&mut first) {
            label.sense(egui::Sense::click())
        } else {
            label
        }
    });
    let (bounds, button) = draw_row(ui, index, Role::Cell, cells, [0.0; N]);
    ui.ctx().accesskit_node_builder(button.id, |node| {
        node.set_role(Role::Button);
        node.clear_value();
        node.set_label(name);
    });
    let whole = bounds.with_max_x(bounds.right().max(ui.max_rect().right())).expand2(egui::vec2(0.0, 4.0));
    let whole = ui.interact(whole, button.id.with("row"), egui::Sense::CLICK);
    if whole.hovered() || button.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        ui.painter().hline(button.rect.x_range(), button.rect.bottom(), egui::Stroke::new(1.0, theme::TEXT));
    }
    if button.gained_focus() {
        button.scroll_to_me(None);
    }
    keep_side_arrows(&button);
    if button.has_focus() {
        let ring = egui::Stroke::new(2.0, theme::TEXT);
        ui.painter().rect_stroke(button.rect.expand(3.0), theme::RADIUS, ring, egui::StrokeKind::Inside);
    }
    ui.end_row();
    let clicked = button.clicked() || whole.clicked();
    (button, clicked)
}

/// Draw the cells of a row, each at least as wide as `widths` says, and the line under them: where they are, and the
/// first one.
fn draw_row<const N: usize>(
    ui: &mut egui::Ui,
    index: usize,
    role: Role,
    cells: [egui::Label; N],
    widths: [f32; N],
) -> (egui::Rect, egui::Response) {
    // Takes no space: the row's node only groups the cells drawn into the grid below.
    let row = ui.new_child(egui::UiBuilder::new().accessibility_role(Role::Row)).unique_id();
    let (mut bounds, mut first) = (egui::Rect::NOTHING, None);
    for (column, (label, width)) in cells.into_iter().zip(widths).enumerate() {
        let cell = egui::UiBuilder::new().accessibility_role(role).accessibility_parent(row);
        let cell = ui.scope_builder(cell, |ui| {
            ui.set_min_width(width);
            ui.add(label)
        });
        first.get_or_insert(cell.inner);
        let cell = cell.response;
        ui.ctx().accesskit_node_builder(cell.id, |node| {
            node.set_row_index(index);
            node.set_column_index(column);
        });
        bounds = bounds.union(cell.rect);
    }
    // Rows are told apart by a line under each, not by stripes; the titles' line is black.
    let line = if role == Role::ColumnHeader { theme::TEXT } else { theme::LINE };
    theme::row_line(ui, bounds, line);
    ui.ctx().accesskit_node_builder(row, |node| {
        node.set_row_index(index);
        node.set_bounds(egui::accesskit::Rect::new(
            bounds.min.x.into(),
            bounds.min.y.into(),
            bounds.max.x.into(),
            bounds.max.y.into(),
        ));
    });
    (bounds, first.expect("a row has a cell"))
}

fn save_png(path: &std::path::Path, image: &egui::ColorImage) -> Result<(), Box<dyn std::error::Error>> {
    let [width, height] = image.resolution();
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut encoder = png::Encoder::new(file, width.try_into()?, height.try_into()?);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let pixels: Vec<u8> = image.pixels().iter().flat_map(|pixel| pixel.to_srgba_unmultiplied()).collect();
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&pixels)?;
    Ok(writer.finish()?)
}

/// The icon of the window and, on macOS, of the Dock. macOS shows it exactly as given, so its
/// tile keeps the margin of Apple's icon grid; elsewhere the tile fills the image.
fn window_icon() -> egui::IconData {
    let png: &[u8] = if cfg!(target_os = "macos") {
        include_bytes!("../assets/icon/icon-macos.png")
    } else {
        include_bytes!("../assets/icon/icon.png")
    };
    eframe::icon_data::from_png_bytes(png).expect("the built-in icon is a valid PNG")
}

fn main() {
    // First, while this is the only thread: removing a variable races with any other thread
    // that reads the environment.
    drop_exported_settings();
    let usage_error = |error: String| -> ! {
        eprintln!("cmail-app: {error}\n\n{USAGE}");
        std::process::exit(2);
    };
    let args = parse_args(std::env::args().skip(1)).unwrap_or_else(|error| usage_error(error));
    if args.help {
        println!("{USAGE}");
        return;
    }
    if args.version {
        println!("cmail-app {}", cmail::VERSION);
        return;
    }
    let checking = args.screenshot.is_some();
    if checking {
        loopback(std::env::var("CMAIL_CF_API").ok()).unwrap_or_else(|error| usage_error(error));
    }
    let mut opened = Home::new(args.config);
    if let Some(domain) = args.domain {
        let found = Domains::read(&opened).and_then(|choices| choices.find(&domain));
        opened.select(Some(found.unwrap_or_else(|error| {
            eprintln!("cmail-app: {}", runner::describe(&error));
            std::process::exit(3);
        })));
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let (outcome, workers) = (Outcome::default(), Workers::with_tool_dirs(tool_dirs(home.as_deref())));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("cmail")
            .with_icon(window_icon())
            // Room for the sidebar beside a screen; 720×420 is the least that still fits.
            .with_inner_size([1040.0, 680.0])
            .with_min_inner_size([720.0, 420.0]),
        ..Default::default()
    };
    let (for_app, workers_for_app) = (outcome.clone(), workers.clone());
    let app = move |cc: &eframe::CreationContext<'_>| {
        let mut app = App::new(&cc.egui_ctx, opened, workers_for_app, args.screenshot, for_app);
        app.screen = args.screen.unwrap_or(Screen::Addresses);
        app
    };
    let ran = startup::catch_startup(|started| {
        let app = move |cc: &eframe::CreationContext<'_>| {
            started();
            Ok(Box::new(app(cc)) as Box<dyn eframe::App>)
        };
        eframe::run_native("cmail", options, Box::new(app))
    });
    workers.finish();
    let result = match ran {
        Err(error) => Err(error),
        Ok(Err(error)) => Err(format!("could not open the window: {error}")),
        Ok(Ok(())) if !checking => return,
        Ok(Ok(())) => outcome.lock().unwrap().take().unwrap_or(Err("closed before the screenshot".into())),
    };
    match result {
        Ok(summary) => println!("{summary}"),
        Err(error) => {
            eprintln!("cmail-app: {error}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::App as _;
    use egui_kittest::{
        kittest::{NodeT, Queryable},
        Harness,
    };

    #[test]
    fn the_window_icon_is_square_with_clear_corners() {
        let icon = window_icon();
        assert_eq!(icon.width, icon.height);
        assert_eq!(icon.width % 4, 0, "egui asks for a multiple of 4");
        assert_eq!(icon.rgba[3], 0, "the corner outside the tile is transparent");
    }

    fn args(list: &[&str]) -> Result<Args, String> {
        parse_args(list.iter().map(|arg| arg.to_string()))
    }

    /// The environment is one per process and tests run in threads: tests that change it take
    /// turns, and leave no exported setting behind and PATH and XDG_CONFIG_HOME as they were. Public DNS cannot be reached.
    pub fn environment() -> Environment {
        static ENVIRONMENT: Mutex<()> = Mutex::new(());
        let guard = ENVIRONMENT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let kept = ["PATH", "XDG_CONFIG_HOME"].map(|name| (name, std::env::var_os(name)));
        // No test asks public DNS: one that needs an answer serves it.
        std::env::set_var("CMAIL_DOH_URL", "http://127.0.0.1:9/dns-query");
        Environment { kept, _guard: guard }
    }

    pub struct Environment {
        kept: [(&'static str, Option<std::ffi::OsString>); 2],
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl Drop for Environment {
        fn drop(&mut self) {
            drop_exported_settings();
            std::env::remove_var("CMAIL_CF_API");
            std::env::remove_var("CMAIL_DOH_URL");
            for (name, value) in &mut self.kept {
                match value.take() {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }

    /// A directory of its own for one test, deleted after it.
    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new() -> TempDir {
            use std::sync::atomic::{AtomicU32, Ordering};
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let name = format!("cmail-app-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst));
            let path = std::env::temp_dir().join(name);
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }

        /// A private configuration file with `text` in it.
        pub fn config(&self, text: &str) -> PathBuf {
            use std::os::unix::fs::PermissionsExt;
            let path = self.0.join("config.env");
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Prompts for an operation that must ask nothing.
    pub struct Silent;

    impl cmail::prompt::Prompts for Silent {
        fn confirm(&self, question: &str) -> bool {
            panic!("asked {question}")
        }
        fn type_phrase(&self, question: &str, _phrase: &str) -> Option<String> {
            panic!("asked {question}")
        }
        fn choose(&self, question: &str, _options: &[String]) -> Option<usize> {
            panic!("asked {question}")
        }
        fn ask(&self, question: &str, _secret: bool) -> Option<String> {
            panic!("asked {question}")
        }
        fn pause(&self) -> bool {
            panic!("paused")
        }
        fn wait(&self, wait: &cmail::prompt::Wait<'_>) -> cmail::prompt::Waited {
            panic!("waited for {}", wait.label)
        }
        fn open_link(&self, url: &str) {
            panic!("opened {url}")
        }
        fn progress(&self, _event: cmail::prompt::Progress<'_>) {}
    }

    /// Every name and value in the accessibility tree.
    pub fn tree_text<State>(window: &Harness<'_, State>) -> Vec<String> {
        let nodes = window.root().children_recursive().map(|node| node.accesskit_node());
        nodes.flat_map(|node| [node.label(), node.value()]).flatten().map(|text| text.to_string()).collect()
    }

    /// The window's widgets are found by the names a screen reader gets from AccessKit.
    fn window(state: State) -> Harness<'static> {
        let mut harness = crate::theme::harness().build_ui(move |ui| {
            view(ui, &state, None, &mut false, &mut addresses::Panel::default());
        });
        harness.run();
        harness
    }

    #[test]
    fn the_window_shows_every_address_of_the_domain() {
        let window = window(State::Loaded(list::tests::parse(list::tests::SAMPLE).into()));
        for text in [
            "example.com",
            "4 addresses, 3 enabled",
            "bot@example.com",
            "worker parser",
            "contact@example.com",
            "pending@example.org (unverified), ghost@example.io (unregistered)",
            "hello@example.com",
            "owner@example.net (verified)",
            "catch-all",
            "Reload",
        ] {
            window.get_by_label(text);
        }
        assert_eq!(window.query_all_by_label("enabled").count(), 3);
        assert_eq!(window.query_all_by_label("disabled").count(), 2);
    }

    /// The sample domain, a second one without a catch-all, and one that could not be loaded.
    fn sample_domains() -> Listings {
        let second = list::tests::SAMPLE.replace("example.com", "example.dev");
        let mut second = list::tests::parse(&second);
        second.catch_all = None;
        let broken = list::Section::failed("broken.example", "DOMAIN is other.example");
        Listings { sections: vec![list::tests::parse(list::tests::SAMPLE).into(), broken, second.into()] }
    }

    #[test]
    fn each_domain_has_a_section_with_its_heading_and_its_table() {
        let mut window = window(State::Loaded(sample_domains()));
        window.set_size(egui::vec2(1040.0, 900.0)).run();
        for text in ["8 addresses in 2 domains, 6 enabled, 1 domain not loaded", "Reload"] {
            window.get_by_label(text);
        }
        let level = |name: &str| window.get_by_role_and_label(Role::Heading, name).accesskit_node().level();
        assert_eq!(level("Addresses"), Some(1));
        let names = ["example.com", "broken.example", "example.dev"];
        assert_eq!(names.map(level), [Some(2); 3]);
        assert_eq!(window.query_all_by_role(Role::Heading).count(), 4);
        // A domain that failed says why under its own name, between the two others.
        let top = |text: &str| window.get_by_label(text).rect().top();
        let order = [
            "hello@example.com",
            "broken.example",
            "Could not load: DOMAIN is other.example",
            "example.dev",
            "hello@example.dev",
        ];
        assert!(order.map(top).is_sorted(), "{:?}", order.map(top));
        for (domain, catch_all) in [("example.com", ["drop", "disabled"]), ("example.dev", ["", "not configured"])] {
            let name = format!("Addresses of {domain}");
            let table = window.get_by_role_and_label(Role::Table, &name);
            assert_eq!(table.query_all_by_role(Role::Row).count(), 1 + 5, "the titles, four rules and the catch-all");
            let hello = format!("hello@{domain}");
            assert_eq!(row_of(&window, &hello), [&hello, "owner@example.net (verified)", "enabled"]);
            // A row that names no address says which domain it is for.
            table.get_by_label(&format!("custom matcher (odd rule) of {domain}"));
            let name = format!("catch-all of {domain}");
            assert_eq!(row_of(&window, &name), [&name, catch_all[0], catch_all[1]]);
        }
        assert_eq!(window.query_all_by_role(Role::Table).count(), 2);
    }

    #[test]
    fn an_error_below_a_table_that_is_too_wide_wraps_in_the_window() {
        let mut listings = sample_domains();
        let reason = "Cloudflare refused the token of this domain because it does not have the permissions it needs";
        listings.sections[1] = list::Section::failed("broken.example", reason);
        listings.sections[2] = list::Section::failed("other.example", reason);
        let mut window = window(State::Loaded(listings));
        window.set_size(egui::vec2(300.0, 1200.0)).run();
        let table = window.get_by_role_and_label(Role::Table, "Addresses of example.com");
        assert!(table.get_by_label("Status").rect().right() > 300.0, "the table must not fit");
        for error in window.get_all_by_label_contains("Could not load: ") {
            assert!(error.rect().right() <= 300.0, "{:?}", error.rect());
        }
    }

    #[test]
    fn the_columns_of_every_section_are_in_line_and_stay_in_a_narrow_window() {
        let mut listings = sample_domains();
        // One domain has only short texts, and the other an address and destinations that wrap.
        let mut short = list::tests::parse(&list::tests::SAMPLE.replace("example.com", "a.dev"));
        short.rows.truncate(1);
        let long = "a.very.long.address.for.one.purpose.only@example.com";
        let mut wide = listings.first().clone();
        wide.rows[0].address = long.into();
        listings.sections = vec![wide.into(), short.into()];
        let mut window = window(State::Loaded(listings));
        for width in [1040.0, 720.0, 500.0] {
            window.set_size(egui::vec2(width, 900.0)).run();
            for title in ["Forwards to", "Status"] {
                let columns: Vec<_> = window.get_all_by_label(title).map(|title| title.rect()).collect();
                assert_eq!(columns.len(), 2);
                assert!((columns[0].left() - columns[1].left()).abs() < 1.0, "{title} at {width}: {columns:?}");
                assert!(columns[0].right() <= width, "{title} at {width}: {columns:?}");
            }
        }
    }

    fn sample_inboxes() -> Inboxes {
        let user = |name: &&str| {
            let domain = name.split(['@', ' ']).nth(1).unwrap().into();
            inboxes::User { domain, name: name.to_string() }
        };
        let inbox = |email: &str, state, used_by: &[&str]| inboxes::Inbox {
            email: email.into(),
            state,
            used_by: used_by.iter().map(user).collect(),
        };
        let account = |id: &str, name: &str, domains: &[&str], inboxes| inboxes::Account {
            id: id.into(),
            name: name.into(),
            domains: domains.iter().map(|domain| domain.to_string()).collect(),
            inboxes,
        };
        Inboxes {
            accounts: vec![
                account(
                    "1111",
                    "Personal",
                    &["example.com", "example.org"],
                    vec![
                        inbox("owner@example.net", "verified", &["hello@example.com", "team@example.org"]),
                        inbox("pending@example.org", "unverified", &["old@example.com (disabled)"]),
                        inbox("spare@example.net", "verified", &[]),
                    ],
                ),
                account(
                    "2222",
                    "",
                    &["example.dev"],
                    vec![inbox("ghost@example.io", "unregistered", &["me@example.dev"])],
                ),
            ],
            skipped: vec![("broken.example".into(), "DOMAIN is other.example".into())],
        }
    }

    #[test]
    fn the_inboxes_screen_groups_inboxes_by_account_with_their_state_and_users() {
        let mut window = crate::theme::harness().build_ui(move |ui| {
            inboxes_view(ui, &State::Loaded(sample_inboxes()), None, &mut false);
        });
        window.run();
        for text in [
            "Inboxes",
            "4 inboxes in 2 accounts, 1 domain not loaded",
            "Domains: example.com, example.org",
            "Domains: example.dev",
            "owner@example.net",
            "hello@example.com, team@example.org",
            "pending@example.org",
            "old@example.com (disabled)",
            "spare@example.net",
            "no address",
            "ghost@example.io",
            "unregistered",
            "me@example.dev",
            "broken.example: DOMAIN is other.example",
            "Reload",
        ] {
            window.get_by_label(text);
        }
        assert_eq!(window.query_all_by_label("verified").count(), 2);
        assert_eq!(window.query_all_by_label("unverified").count(), 1);
        for account in ["Cloudflare account Personal (1111)", "Cloudflare account 2222"] {
            let heading = window.get_by_label(account);
            assert_eq!(heading.accesskit_node().role(), Role::Heading, "{account}");
            assert_eq!(heading.accesskit_node().level(), Some(2), "{account}");
            let name = format!("Inboxes of {account}");
            let table = window.get_by_label(&name);
            assert_eq!(table.accesskit_node().role(), Role::Table, "{account}");
        }
        // Each status and its users are cells of the inbox's row, so a screen reader can name it.
        let rows: Vec<_> = window.get_all_by_role(Role::Row).collect();
        assert_eq!(rows.len(), 6, "a title row and the inboxes of each account");
    }

    #[test]
    fn the_inboxes_screen_says_while_it_loads_and_when_it_fails() {
        for (state, heading, status) in [
            (State::Loading, "Inboxes", "Loading inboxes…"),
            (State::Failed("no network".into()), "Could not load inboxes", "no network"),
        ] {
            let mut window = crate::theme::harness().build_ui(move |ui| {
                inboxes_view(ui, &state, None, &mut false);
            });
            window.run();
            assert_eq!(window.get_by_label(heading).accesskit_node().role(), Role::Heading);
            window.get_by_label(status);
        }
    }

    fn sample_overview() -> Overview {
        use cmail::domains::State as Setup;
        use domains::{Lookup, Routing, Row};
        let row = |domain: &str, default, setup, problem: &str, zone, routing| Row {
            domain: domain.into(),
            default,
            setup,
            problem: problem.into(),
            zone,
            routing,
        };
        let routing = |enabled| Lookup::Found(Routing { enabled, status: "ready".into() });
        Overview {
            rows: vec![
                row("example.com", true, Setup::Ready, "", Lookup::Found("active".into()), routing(true)),
                row("example.org", false, Setup::Ready, "", Lookup::Failed("HTTP 500".into()), Lookup::Skipped),
                row(
                    "example.dev",
                    false,
                    Setup::Incomplete,
                    "DEST_EMAIL is required",
                    Lookup::Found("pending".into()),
                    routing(false),
                ),
                row(
                    "broken.example",
                    false,
                    Setup::Invalid,
                    "DOMAIN is other.example",
                    Lookup::Skipped,
                    Lookup::Skipped,
                ),
            ],
        }
    }

    /// The texts of the cells in the row that holds `text`, in column order.
    fn row_of<S>(window: &Harness<'_, S>, text: &str) -> Vec<String> {
        let cell = window.get_by_label(text).accesskit_node().parent().unwrap();
        let row = cell.parent().unwrap();
        assert_eq!(row.role(), Role::Row, "{text}");
        row.children()
            .map(|cell| cell.children().filter_map(|node| node.label().or(node.value())).collect::<String>())
            .collect()
    }

    #[test]
    fn the_domains_screen_lists_every_domain_with_its_setup_zone_and_routing() {
        let mut window = crate::theme::harness().build_ui(move |ui| {
            domains_view(ui, &State::Loaded(sample_overview()), &mut false);
        });
        window.run();
        for text in ["Domains", "4 domains, 3 need attention", "Reload"] {
            window.get_by_label(text);
        }
        let table = window.get_by_label("Configured domains").accesskit_node();
        assert_eq!(
            (table.role(), table.data().row_count(), table.data().column_count()),
            (Role::Table, Some(5), Some(5))
        );
        assert_eq!(row_of(&window, "Needs attention"), ["Domain", "Setup", "Zone", "Email Routing", "Needs attention"]);
        assert_eq!(
            row_of(&window, "example.com (default)"),
            ["example.com (default)", "ready", "active", "enabled (ready)", "nothing"]
        );
        // The domain that could not be read says why in its own row, beside the others.
        assert_eq!(row_of(&window, "example.org"), ["example.org", "ready", "could not read", "not read", "HTTP 500"]);
        assert_eq!(
            row_of(&window, "example.dev"),
            [
                "example.dev",
                "incomplete",
                "pending",
                "disabled (ready)",
                "DEST_EMAIL is required; the zone is pending; Email Routing is disabled"
            ]
        );
        assert_eq!(
            row_of(&window, "broken.example"),
            ["broken.example", "invalid", "not read", "not read", "DOMAIN is other.example"]
        );
    }

    #[test]
    fn the_domains_screen_says_while_it_loads_and_when_it_fails() {
        for (state, heading, status) in [
            (State::Loading, "Domains", "Loading domains…"),
            (State::Failed("no network".into()), "Could not load domains", "no network"),
        ] {
            let mut window = crate::theme::harness().build_ui(move |ui| {
                domains_view(ui, &state, &mut false);
            });
            window.run();
            assert_eq!(window.get_by_label(heading).accesskit_node().role(), Role::Heading);
            window.get_by_label(status);
        }
    }

    #[test]
    fn the_switcher_starts_on_addresses_and_chooses_inboxes() {
        let mut window =
            crate::theme::harness().build_ui_state(|ui, screen: &mut Screen| switcher(ui, screen), Screen::Addresses);
        window.run();
        window.get_by_label("Addresses");
        window.get_by_label("Inboxes").click();
        window.run();
        assert_eq!(window.state(), &Screen::Inboxes);
        window.get_by_label("Addresses").click();
        window.run();
        assert_eq!(window.state(), &Screen::Addresses);
        window.get_by_label("Domains").click();
        window.run();
        assert_eq!(window.state(), &Screen::Domains);
    }

    #[test]
    fn the_switcher_chooses_health_settings_setup_sending_and_send_as() {
        let mut window =
            crate::theme::harness().build_ui_state(|ui, screen: &mut Screen| switcher(ui, screen), Screen::Addresses);
        window.run();
        for (name, screen) in [
            ("Health", Screen::Health),
            ("Settings", Screen::Settings),
            ("Setup", Screen::Setup),
            ("Sending", Screen::Sending),
            ("Send as", Screen::SendAs),
        ] {
            window.get_by_label(name).click();
            window.run();
            assert_eq!(window.state(), &screen, "{name}");
        }
    }

    #[test]
    fn a_long_list_scrolls_from_the_keyboard() {
        let mut listing = list::tests::parse(list::tests::SAMPLE);
        let row = |n| list::Row { address: format!("a{n}@example.com"), target: "drop".into(), enabled: true };
        listing.rows = (0..60).map(row).collect();
        let mut window = window(State::Loaded(listing.into()));
        window.set_size(egui::vec2(720.0, 420.0)).run();
        // Reload is above the list: the window's bottom edge is where the list stops showing.
        let bottom = window.ctx.content_rect().bottom();
        let mut press = |key| {
            window.key_press(key);
            window.run();
            let top = |label| window.get_by_label(label).rect().top();
            (top("a0@example.com"), top("catch-all"))
        };
        let (start, last) = press(egui::Key::Home);
        assert!(last > bottom, "the list must not fit");
        let (paged, _) = press(egui::Key::PageDown);
        assert!(paged < start - 100.0 && paged > start - bottom, "Page Down moved {start} to {paged}");
        assert_eq!(press(egui::Key::PageUp).0, start);
        assert!(press(egui::Key::End).1 < bottom, "End must show the last row");
        assert_eq!(press(egui::Key::Home).0, start);
    }

    #[test]
    fn long_destinations_wrap_so_the_status_stays_in_the_window() {
        let mut listing = list::tests::parse(list::tests::SAMPLE);
        let long = "firstname.lastname@example.net (unregistered), other.lastname@example.net (unregistered)";
        listing.rows[0].target = long.into();
        let mut window = window(State::Loaded(listing.into()));
        window.set_size(egui::vec2(720.0, 420.0)).run();
        for (text, count) in [("Status", 1), ("enabled", 3), ("disabled", 2)] {
            let cells: Vec<_> = window.query_all_by_label(text).map(|cell| cell.rect()).collect();
            assert_eq!(cells.len(), count);
            assert!(cells.iter().all(|cell| cell.right() <= 712.0), "{text} is cut off: {cells:?}");
        }
        let height = |text| window.get_by_label(text).rect().height();
        assert!(height(long) > 1.5 * height("owner@example.net (verified)"), "the destinations must wrap");
    }

    #[test]
    fn the_scrollbar_is_at_the_edge_of_the_screen_when_the_content_is_narrow() {
        let mut window = theme::harness().build_ui_state(
            |ui, (room, area): &mut (egui::Rect, egui::Rect)| {
                *room = ui.available_rect_before_wrap();
                *area = page(ui, "test", |ui| {
                    ui.label("short");
                });
                ui.label("below");
            },
            (egui::Rect::NOTHING, egui::Rect::NOTHING),
        );
        window.set_size(egui::vec2(720.0, 420.0)).run();
        let (room, area) = *window.state();
        assert_eq!(area.right(), room.right(), "the scroll area must take the width of the screen");
        // What is drawn around a widget, such as its focus ring, is not cut off, and the text does not move.
        let text = window.get_by_label("short").rect();
        assert_eq!(text.left(), room.left());
        assert!(area.left() <= text.left() - 3.0, "a focus ring is cut off at {area:?}");
        let below = window.get_by_label("below").rect();
        assert!(below.left() == room.left() && below.top() >= text.bottom(), "out of line below the area: {below:?}");
    }

    #[test]
    fn a_long_address_wraps_so_the_other_columns_stay_in_the_window() {
        let long = "firstname.lastname-newsletter-and-announcements-for-customers@example.com";
        let mut listing = list::tests::parse(list::tests::SAMPLE);
        listing.rows[0].address = long.into();
        let mut inboxes = sample_inboxes();
        inboxes.accounts[0].inboxes[0].email = long.into();
        let mut addresses = window(State::Loaded(listing.into()));
        let mut inboxes = theme::harness().build_ui(move |ui| inboxes::view(ui, &inboxes, None));
        for (window, last, texts) in [
            (&mut addresses, "Status", ["enabled", "disabled"]),
            (&mut inboxes, "Used by", ["hello@example.com, team@example.org", "no address"]),
        ] {
            window.set_size(egui::vec2(500.0, 420.0)).run();
            let height = |text| window.query_all_by_label(text).next().unwrap().rect().height();
            assert!(height(long) > 1.5 * height(last), "the address must wrap");
            for text in texts.into_iter().chain([last]) {
                let right = window.query_all_by_label(text).map(|cell| cell.rect().right()).fold(0.0, f32::max);
                assert!(right <= 492.0, "{text} is cut off at {right}");
            }
        }
    }

    #[test]
    fn a_domain_without_a_catch_all_says_it_is_not_configured() {
        let json = list::tests::SAMPLE
            .replace(r#""catch_all":{"enabled":false,"actions":[{"type":"drop","value":[]}]}"#, r#""catch_all":null"#);
        let listing = list::tests::parse(&json);
        assert_eq!(listing.catch_all, None);
        let window = window(State::Loaded(listing.into()));
        let row = |text| window.get_by_label(text).rect().center().y;
        assert_eq!(row("catch-all"), row("not configured"), "the two cells must share a row");
        assert_eq!(
            window.query_all_by_label("disabled").count(),
            1,
            "no catch-all status beside the one disabled address"
        );
    }

    #[test]
    fn a_single_address_is_counted_in_the_singular() {
        let mut listing = list::tests::parse(list::tests::SAMPLE);
        listing.rows.truncate(1);
        let window = window(State::Loaded(listing.into()));
        window.get_by_label("1 address, 1 enabled");
        assert_eq!(window.query_all_by_label("1 addresses, 1 enabled").count(), 0);
    }

    #[test]
    fn a_forward_without_a_destination_says_so() {
        let json = list::tests::SAMPLE.replace(r#"{"email":"owner@example.net","state":"verified"}"#, "");
        let window = window(State::Loaded(list::tests::parse(&json).into()));
        let row = |text| window.get_by_label(text).rect().center().y;
        assert_eq!(row("hello@example.com"), row("forward (no destination)"));
    }

    #[test]
    fn a_rule_name_with_quotes_markup_and_accents_is_shown_unchanged() {
        // Only characters the bundled fonts can draw: the harness fails on a missing glyph.
        let name = r#"Zoë's "sales" <b>&amp;</b> Ünïcødé"#;
        let json = list::tests::SAMPLE.replace("odd rule", &name.replace('"', "\\\""));
        let window = window(State::Loaded(list::tests::parse(&json).into()));
        window.get_by_label(&format!("custom matcher ({name})"));
    }

    #[test]
    fn a_failure_shows_the_message_and_offers_reload() {
        let window = window(State::Failed("cmail: a domain is required".into()));
        window.get_by_label("cmail: a domain is required");
        window.get_by_label("Reload");
    }

    #[test]
    fn reload_is_reported_once_per_click() {
        let mut window = crate::theme::harness().build_ui_state(
            |ui, clicks: &mut u32| {
                let failed = State::Failed("offline".into());
                *clicks += view(ui, &failed, None, &mut false, &mut Default::default()) as u32
            },
            0,
        );
        window.get_by_label("Reload").click();
        window.run();
        assert_eq!(*window.state(), 1);
    }

    /// The window as the app drives it: Reload starts loading, a test ends it.
    fn app(state: State) -> Harness<'static, (State, bool)> {
        let mut harness = crate::theme::harness().build_ui_state(
            |ui, (state, refocus): &mut (State, bool)| {
                if view(ui, state, None, refocus, &mut addresses::Panel::default()) {
                    *state = State::Loading;
                }
            },
            (state, false),
        );
        harness.run();
        harness
    }

    fn sample() -> Listings {
        list::tests::parse(list::tests::SAMPLE).into()
    }

    #[test]
    fn reload_keeps_the_keyboard_focus_through_the_load() {
        for end in [State::Loaded(sample()), State::Failed("offline".into())] {
            let mut window = app(State::Loaded(sample()));
            window.get_by_label("Reload").focus();
            window.run();
            assert!(window.get_by_label("Reload").is_focused());
            window.key_press(egui::Key::Enter);
            window.run();
            assert!(matches!(window.state().0, State::Loading), "Enter must reload");
            assert_eq!(window.query_all_by_label("Reload").count(), 0, "no Reload while loading");
            window.state_mut().0 = end;
            window.run();
            assert!(window.get_by_label("Reload").is_focused(), "Reload must get the focus back");
        }
    }

    #[test]
    fn after_setup_the_addresses_load_again_and_the_other_screens_when_next_shown() {
        let _environment = environment();
        let (url, _, _) = runner::tests::recording(std::collections::HashMap::new());
        std::env::set_var("CMAIL_CF_API", url);
        let directory = TempDir::new();
        let config = directory.config("DOMAIN=example.com\nDEST_EMAIL=owner@example.net\n");
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, config.clone().into(), Workers::default(), None, Outcome::default());
        let token = (token_name("CLOUDFLARE_API_TOKEN"), true);
        assert!(!app.header.tokens.contains(&token));
        // Setup saved the token.
        std::fs::write(
            &config,
            "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nCLOUDFLARE_API_TOKEN=synthetic-token\n",
        )
        .unwrap();
        app.inboxes.state = Some(State::Failed("old".into()));
        app.domains.state = Some(State::Failed("old".into()));
        app.kept().settings.state = Some(State::Failed("old".into()));
        // What is still being read is from before setup too.
        let checks = Operation::start(&app.workers, &ctx, |_| cmail::error::die("still loading"));
        app.kept().health.start(checks);
        app.addresses.state = Some(State::Failed("old".into()));
        // The Sending plan read before setup, such as an error that points to setup.
        app.load_sending(&ctx);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.kept().sending.busy() {
            app.finish_kept(&ctx);
            assert!(std::time::Instant::now() < deadline, "the plan was never read");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!app.kept().sending.unread());
        app.kept().health.state = Some(State::Loading);
        app.after_setup(&ctx);
        assert!(
            app.addresses.busy() && matches!(app.addresses.state, Some(State::Loading)),
            "the addresses load again"
        );
        assert!(app.header.tokens.contains(&token), "the header is read again");
        assert!(app.inboxes.unread() && app.domains.unread(), "loaded when next shown");
        assert!(app.kept().settings.unread(), "and so are the settings");
        assert!(app.kept().health.unread() && !app.kept().health.busy(), "the checks start again");
        assert!(app.kept().sending.unread(), "the Sending plan is read again when next shown");
    }

    #[test]
    fn after_a_saved_setting_no_screen_shows_what_was_read_before_it() {
        let _environment = environment();
        drop_exported_settings();
        let directory = TempDir::new();
        let config = directory.config("DOMAIN=example.org\n");
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, config.into(), Workers::default(), None, Outcome::default());
        for (outcome, stale) in [(Err("cancelled — nothing was changed".into()), true), (Ok(vec![]), false)] {
            app.addresses.clear();
            app.addresses.state = Some(State::Loaded(sample()));
            app.inboxes.state = Some(State::Failed("old".into()));
            app.domains.state = Some(State::Failed("old".into()));
            let settings =
                Settings { site: app.home.site_if_any(), rows: Vec::new(), outcome: Some(outcome), import: false };
            app.kept().changing = Some(Operation::start(&app.workers, &ctx, move |_| Ok(settings)));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while app.kept().changing.is_some() {
                app.logic(&ctx, &mut eframe::Frame::_new_kittest());
                assert!(std::time::Instant::now() < deadline, "the change never ended");
            }
            let kept =
                (matches!(app.addresses.state, Some(State::Loaded(_))), !app.inboxes.unread(), !app.domains.unread());
            assert_eq!(kept, (stale, stale, stale), "a change that was not saved reads nothing again");
        }
    }

    #[test]
    fn a_reload_by_mouse_does_not_take_the_focus() {
        let mut window = app(State::Failed("offline".into()));
        window.get_by_label("Reload").click();
        window.run();
        window.state_mut().0 = State::Failed("offline".into());
        window.run();
        assert!(!window.get_by_label("Reload").is_focused());
    }

    #[test]
    fn every_column_can_be_scrolled_into_a_narrow_window_from_the_keyboard() {
        // With Reload focused too, as after a reload: arrow keys must still scroll and leave the focus.
        for focused in [false, true] {
            let mut window = window(State::Loaded(sample()));
            window.set_size(egui::vec2(360.0, 210.0)).run();
            if focused {
                window.get_by_label("Reload").focus();
                window.run();
            }
            let right = |window: &Harness, text| {
                window.query_all_by_label(text).map(|cell| cell.rect().right()).fold(0.0, f32::max)
            };
            let left = |window: &Harness, text| window.get_by_label(text).rect().left();
            let start = left(&window, "Address");
            assert!(right(&window, "Status") > 352.0, "the window must be too narrow for every column");
            window.key_press(egui::Key::ArrowRight);
            window.run();
            for text in ["Status", "enabled", "disabled"] {
                assert!(right(&window, text) <= 352.0, "Right must bring {text} into view");
            }
            assert!(left(&window, "Address") < start, "Right must scroll sideways");
            window.key_press(egui::Key::ArrowLeft);
            window.run();
            assert_eq!(left(&window, "Address"), start, "Left must scroll back to the first column");
            assert_eq!(window.get_by_label("Reload").is_focused(), focused);
        }
    }

    #[test]
    fn a_screen_reader_is_told_when_a_load_finishes_or_fails() {
        let mut window = app(State::Loading);
        // The status is the one live region, so a load is announced once through it.
        let live = |window: &Harness<'_, (State, bool)>, text: &str| {
            let node = window.get_by_label(text).accesskit_node();
            assert_eq!(node.live(), Live::Polite, "{text} must be live");
            node.id()
        };
        let quiet = |window: &Harness<'_, (State, bool)>, text: &str| {
            let node = window.get_by_label(text).accesskit_node();
            assert_eq!(node.live(), Live::Off, "{text} must not be read out again");
            node.id()
        };
        let (heading, status) = (quiet(&window, "cmail"), live(&window, "Loading addresses…"));
        window.state_mut().0 = State::Loaded(sample());
        window.run();
        assert_eq!((quiet(&window, "example.com"), live(&window, "4 addresses, 3 enabled")), (heading, status));
        window.state_mut().0 = State::Failed("cmail: a domain is required".into());
        window.run();
        let failed = (quiet(&window, "Could not load addresses"), live(&window, "cmail: a domain is required"));
        assert_eq!(failed, (heading, status), "the same nodes must change, so the status change is read out");
    }

    #[test]
    fn the_domain_is_a_heading_the_addresses_a_table_and_the_window_is_named() {
        let window = window(State::Loaded(sample()));
        assert_eq!(window.root().accesskit_node().label().as_deref(), Some("cmail"));
        let domain = window.get_by_label("example.com").accesskit_node();
        assert_eq!((domain.role(), domain.level()), (Role::Heading, Some(1)));
        let table = window.get_by_label("Addresses").accesskit_node();
        assert_eq!(
            (table.role(), table.data().row_count(), table.data().column_count()),
            (Role::Table, Some(6), Some(3))
        );
        // Each text sits in a cell of its row, so a status is read with its address.
        let place = |text: &str| {
            let cell = window.get_by_label(text).accesskit_node().parent().unwrap();
            let row = cell.parent().unwrap();
            assert_eq!(row.role(), Role::Row, "{text}");
            assert_eq!(row.parent().map(|table| table.id()), Some(table.id()), "{text}");
            (cell.role(), row.data().row_index(), cell.data().column_index())
        };
        assert_eq!(place("Status"), (Role::ColumnHeader, Some(0), Some(2)));
        assert_eq!(place("bot@example.com"), (Role::Cell, Some(1), Some(0)));
        let row = |text| place(text).1;
        assert_eq!(row("hello@example.com"), row("owner@example.net (verified)"));
        assert_eq!(place("catch-all"), (Role::Cell, Some(5), Some(0)));
    }

    #[test]
    fn a_check_never_falls_back_to_the_real_config_or_cloudflare() {
        assert!(args(&["--screenshot", "x.png"]).is_err());
        assert!(args(&["--screenshot", "x.png", "--config", "f"]).is_ok());
        let screen = args(&["--screenshot", "x.png", "--config", "f", "--screen", "send-as"]);
        assert_eq!(screen.map(|parsed| parsed.screen), Ok(Some(Screen::SendAs)));
        assert!(args(&["--screen", "inboxes"]).is_err(), "--screen needs --screenshot");
        assert!(args(&["--screenshot", "x.png", "--config", "f", "--screen", "wat"]).is_err());
        for api in ["", "https://api.cloudflare.com/client/v4", "http://127.0.0.1:9@example.com/", "http://10.0.0.1:9"]
        {
            assert!(loopback(Some(api.into())).is_err(), "{api}");
        }
        assert!(loopback(None).is_err());
        assert!(loopback(Some("http://127.0.0.1:9/client/v4".into())).is_ok());
    }

    #[test]
    fn arguments() {
        assert!(args(&["--config"]).is_err());
        assert!(args(&["--wat"]).is_err());
        assert!(args(&["--cmail", "cmail"]).is_err(), "the app runs no cmail program");
        assert_eq!(args(&[]), Ok(Args::default()));
        for wrong in [&["--domain"][..], &["--domain", ""], &["--domain", "not_a_domain"], &["--domain", "--config"]] {
            assert_eq!(args(wrong), Err("--domain needs a domain name such as example.com".into()), "{wrong:?}");
        }
        let given = args(&["--domain", "example.org", "--config", "f", "--screenshot", "x.png"]).unwrap();
        assert_eq!(given.domain.as_deref(), Some("example.org"), "also with --screenshot");
        for version in ["--version", "-V"] {
            assert_eq!(args(&[version]), Ok(Args { version: true, ..Args::default() }));
        }
    }

    #[test]
    fn exported_settings_are_dropped_and_other_variables_kept() {
        let _environment = environment();
        for key in ["DOMAIN", "CLOUDFLARE_API_TOKEN", "SAVED_INBOXES", "CMAIL_CONFIG", "ENV_FILE"] {
            std::env::set_var(key, "exported");
        }
        std::env::set_var("CMAIL_CF_API", "http://127.0.0.1:9");
        drop_exported_settings();
        for key in config::KEYS.into_iter().chain(["CMAIL_CONFIG", "ENV_FILE"]) {
            assert_eq!(std::env::var_os(key), None, "{key}");
        }
        assert_eq!(std::env::var("CMAIL_CF_API").as_deref(), Ok("http://127.0.0.1:9"));
    }

    /// The sidebar's header once the app is opened on `home`.
    fn header(home: &Home) -> Header {
        let mut home = home.clone();
        home.select(Domains::read(&home).unwrap_or_default().only().map(str::to_string));
        Header::read(&home)
    }

    #[test]
    fn the_sidebar_says_the_version_and_which_tokens_are_set_and_never_shows_one() {
        let directory = TempDir::new();
        let token = "synthetic-token-7f3a";
        let path = directory.config(&format!("DOMAIN=example.com\nCLOUDFLARE_API_TOKEN={token}\nGDDY_PAT=\n"));
        let header = header(&path.clone().into());
        let mut window = crate::theme::harness().build_ui(move |ui| {
            sidebar(ui, &mut Screen::Addresses, &header, &Domains::default(), None);
        });
        window.run();
        window.get_by_label(TITLE); // one node: the logo beside the name adds none
        window.get_by_label(&format!("Version {}", cmail::VERSION));
        window.get_by_label(&format!("Configuration file: {}", path.display()));
        for text in ["Cloudflare token: set", "Sending token: not set", "GoDaddy token: not set"] {
            window.get_by_label(text);
        }
        let texts = tree_text(&window);
        assert!(texts.iter().all(|text| !text.contains(token)), "{texts:?}");
    }

    #[test]
    fn the_logo_is_decoded_once() {
        let ctx = egui::Context::default();
        assert_eq!(logo_mark(&ctx).id(), logo_mark(&ctx).id());
    }

    #[test]
    fn every_screen_is_in_view_in_the_sidebar_of_the_smallest_window() {
        let _environment = environment();
        drop_exported_settings();
        let directory = TempDir::new();
        let config = directory.config("DOMAIN=example.com\n");
        let mut app = App::new(&egui::Context::default(), config.into(), Workers::default(), None, Outcome::default());
        app.addresses.clear();
        app.addresses.state = Some(State::Loaded(sample()));
        let mut window =
            theme::harness().build_ui_state(|ui, app: &mut App| app.ui(ui, &mut eframe::Frame::_new_kittest()), app);
        // The harness puts a margin of 8 around the app, which the real window does not have.
        window.set_size(egui::vec2(720.0 + 16.0, 420.0 + 16.0));
        window.run_steps(3);
        // The sidebar scrolls in what its bottom margin of 20 leaves.
        let rect = window.get_by_label("Settings").rect();
        assert!(rect.bottom() <= 8.0 + 420.0 - 20.0, "Settings is cut off: {rect:?}");
    }

    #[test]
    fn the_sidebar_and_the_settings_say_the_same_about_a_token_of_its_own() {
        let directory = TempDir::new();
        let store = serde_json::json!({"version": 1, "domains": {"example.com": {"token": "client"}}});
        let env = site::tests::split(&directory, "CLOUDFLARE_API_TOKEN__CLIENT=synthetic-token\n", &store);
        let home = Home::from(env);
        assert!(header(&home).tokens.contains(&(token_name("CLOUDFLARE_API_TOKEN"), true)));
        let settings = settings::load(home.site().unwrap()).unwrap();
        assert!(settings.rows.iter().any(|row| row.key == "CLOUDFLARE_API_TOKEN" && row.shown == "set"));
    }

    #[test]
    fn a_file_that_cannot_be_read_sets_no_token() {
        let header = header(&PathBuf::from("/does/not/exist/cmail.env").into());
        assert_eq!(header.tokens, [("Cloudflare token", false), ("Sending token", false), ("GoDaddy token", false)]);
    }

    /// A question on screen, and the answer once one is given.
    fn question(shown: &[&str], kind: Kind) -> Harness<'static, Option<Answer>> {
        let asked = runner::tests::standalone(shown, kind);
        let mut typed = String::new();
        let mut harness = crate::theme::harness().build_ui_state(
            move |ui, answer: &mut Option<Answer>| {
                if let Some(given) = dialog(ui.ctx(), &asked, &mut typed) {
                    *answer = Some(given);
                }
            },
            None,
        );
        harness.run();
        harness
    }

    #[test]
    fn each_question_has_its_own_identity() {
        let first = runner::tests::standalone(&[], Kind::Pause);
        let second = runner::tests::standalone(&[], Kind::Pause);
        assert_ne!(first.id, second.id, "even identical follow-on questions get a fresh modal");
    }

    #[test]
    fn a_follow_on_question_opens_where_its_own_content_puts_it() {
        // The second question is much taller than the first. Drawn in the first question's modal,
        // it would appear at the first one's place and shift as its height changes; in its own
        // modal it is where it stays from the first frame it is shown.
        let lines: Vec<String> = (1..=40).map(|n| format!("Line {n} reported before the question.")).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let first = runner::tests::standalone(&["A short question."], Kind::Confirm("First?".into()));
        let second = runner::tests::standalone(&refs, Kind::Confirm("Second?".into()));
        let mut harness = crate::theme::harness().build_ui_state(
            move |ui, dialogs: &mut Dialogs| {
                let answer = match dialogs.front_mut() {
                    Some((question, typed)) => dialog(ui.ctx(), question, typed),
                    None => None,
                };
                if let Some(answer) = answer {
                    dialogs.pop_front().unwrap().0.answer(answer);
                }
            },
            Dialogs::from([(first, String::new()), (second, String::new())]),
        );
        harness.set_size(egui::vec2(720.0, 420.0));
        harness.run();
        harness.get_by_label("Yes").click();
        harness.run(); // the first question is answered and gone
        harness.run(); // the follow-on question, first frame
        harness.get_by_label("Second?");
        let place = |harness: &Harness<'_, Dialogs>| harness.get_by_label("No").rect();
        let first_frame = place(&harness);
        harness.run();
        assert_eq!(place(&harness), first_frame, "the follow-on dialog must not shift");
        for button in ["No", "Yes"] {
            let rect = harness.get_by_label(button).rect();
            assert!(rect.top() >= 0.0 && rect.bottom() <= 420.0, "{button} is out of the window: {rect:?}");
        }
    }

    #[test]
    fn a_follow_on_question_accepts_a_click_in_its_first_frame() {
        let lines: Vec<String> = (1..=40).map(|n| format!("Line {n} reported before the question.")).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let first = runner::tests::standalone(&["A short question."], Kind::Confirm("First?".into()));
        let second = runner::tests::standalone(&refs, Kind::Confirm("Second?".into()));
        let mut harness = crate::theme::harness().build_ui_state(
            move |ui, dialogs: &mut Dialogs| {
                let answer = match dialogs.front_mut() {
                    Some((question, typed)) => dialog(ui.ctx(), question, typed),
                    None => None,
                };
                if let Some(answer) = answer {
                    dialogs.pop_front().unwrap().0.answer(answer);
                }
            },
            Dialogs::from([(first, String::new()), (second, String::new())]),
        );
        harness.set_size(egui::vec2(720.0, 420.0));
        harness.run();
        harness.get_by_label("Yes").click();
        harness.run(); // the first question is answered and gone
        harness.run(); // the follow-on question, first frame
        harness.get_by_label("Second?");
        let rect = harness.get_by_label("No").rect();
        let pos = egui::pos2(rect.center().x, rect.bottom() - 1.0);
        harness.event(egui::Event::PointerMoved(pos));
        harness.event(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        });
        harness.run(); // press where the button stood in its first frame
        harness.event(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        });
        harness.run(); // release at that same position, without waiting for a stable rect
        assert!(harness.state().is_empty(), "the first-frame click must answer the follow-on");
    }

    #[test]
    fn a_change_is_shown_with_its_question_and_no_is_the_default() {
        let change = "hello@example.com: owner@example.net -> new@example.net";
        let ask = || question(&[change], Kind::Confirm("Change where hello@example.com forwards?".into()));
        let window = ask();
        window.get_by_label(change);
        window.get_by_label("Change where hello@example.com forwards?");
        assert!(window.get_by_label("No").is_focused(), "No must be the default");
        for (button, answer) in [("No", Answer::No), ("Yes", Answer::Yes)] {
            let mut window = ask();
            window.get_by_label(button).click();
            window.run();
            assert_eq!(window.state(), &Some(answer), "{button}");
        }
        let mut window = ask();
        window.key_press(egui::Key::Enter);
        window.run();
        assert_eq!(window.state(), &Some(Answer::No), "Enter must answer the default");
        let mut window = ask();
        window.key_press(egui::Key::Escape);
        window.run();
        assert_eq!(window.state(), &Some(Answer::No), "Escape must answer no");
    }

    #[test]
    fn a_question_asked_while_another_is_open_waits_its_turn() {
        let (ctx, workers) = (egui::Context::default(), Workers::default());
        let asking = |question: &'static str| {
            Some(Operation::start(&workers, &ctx, move |ctx| {
                ctx.prompts.confirm(question);
                Ok(())
            }))
        };
        let mut first = asking("First?");
        let mut dialogs = Dialogs::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        // The first operation asks; its question goes on screen.
        while dialogs.is_empty() {
            assert!(std::time::Instant::now() < deadline, "the first question never arrived");
            ended(&mut first, &mut dialogs);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // Further operations ask while it is open: their questions wait their turn, oldest first.
        let mut second = asking("Second?");
        while dialogs.len() < 2 {
            assert!(std::time::Instant::now() < deadline, "the second question never arrived");
            ended(&mut first, &mut dialogs);
            ended(&mut second, &mut dialogs);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let mut third = asking("Third?");
        while dialogs.len() < 3 {
            assert!(std::time::Instant::now() < deadline, "the third question never arrived");
            ended(&mut first, &mut dialogs);
            ended(&mut second, &mut dialogs);
            ended(&mut third, &mut dialogs);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let kinds = |dialogs: &Dialogs| dialogs.iter().map(|(question, _)| question.kind.clone()).collect::<Vec<_>>();
        assert_eq!(
            kinds(&dialogs),
            vec![Kind::Confirm("First?".into()), Kind::Confirm("Second?".into()), Kind::Confirm("Third?".into())],
            "the questions wait their turn, oldest first"
        );
        // No question is answered for the user: every operation still waits for its own answer.
        for _ in 0..20 {
            ended(&mut first, &mut dialogs);
            ended(&mut second, &mut dialogs);
            ended(&mut third, &mut dialogs);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            first.is_some() && second.is_some() && third.is_some(),
            "no operation ended before its question was answered"
        );
        // Answering the open question shows the one that waited, and every operation then ends.
        for expected in ["Second?", "Third?"] {
            dialogs.pop_front().unwrap().0.answer(Answer::No);
            assert_eq!(
                dialogs.front().map(|(question, _)| question.kind.clone()),
                Some(Kind::Confirm(expected.into())),
                "the next question shows"
            );
        }
        dialogs.pop_front().unwrap().0.answer(Answer::No);
        assert!(dialogs.is_empty());
        while first.is_some() || second.is_some() || third.is_some() {
            assert!(std::time::Instant::now() < deadline, "the operations never ended");
            ended(&mut first, &mut dialogs);
            ended(&mut second, &mut dialogs);
            ended(&mut third, &mut dialogs);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn a_long_text_before_a_question_scrolls_so_its_buttons_stay_in_the_window() {
        let lines: Vec<String> =
            (1..=40).map(|n| format!("Step {n}: Copy every DNS record you still need into Cloudflare.")).collect();
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut window = question(&lines, Kind::Confirm("Set up example.com?".into()));
        window.set_size(egui::vec2(720.0, 420.0));
        window.run();
        for button in ["No", "Yes"] {
            let rect = window.get_by_label(button).rect();
            assert!(rect.top() >= 0.0 && rect.bottom() <= 420.0, "{button} is out of the window: {rect:?}");
        }
    }

    #[test]
    fn what_was_reported_last_is_in_view_when_a_yes_approves_it() {
        let mut lines: Vec<String> = (1..=20).map(|n| format!("Line {n} of what setup did before.")).collect();
        lines.extend(["current nameservers", "desired nameservers", "this replaces ALL nameservers"].map(String::from));
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut window = question(&refs, Kind::Confirm("apply nameserver change".into()));
        window.set_size(egui::vec2(720.0, 420.0));
        window.run();
        window.run(); // the text follows a smaller window one frame later
        let question = window.get_by_label("apply nameserver change").rect();
        // The text starts at most half the window above its question; a line above that is cut off.
        for line in &refs[20..] {
            let rect = window.get_by_label(line).rect();
            let seen = rect.bottom() <= question.top() && rect.top() >= question.top() - 210.0;
            assert!(seen, "{line} is out of view: {rect:?}, question {question:?}");
        }
    }

    #[test]
    fn every_option_is_in_view_when_the_window_has_room_for_them() {
        let options: Vec<String> = (1..=5).map(|n| format!("inbox{n}@example.net (verified)")).collect();
        let kind = Kind::Choose { question: "Which inbox?".into(), options: options.clone() };
        let mut window = question(&["Saved inboxes for hello@example.com:"], kind);
        window.set_size(egui::vec2(1040.0, 680.0));
        window.run();
        let last = window.get_by_label(options.last().unwrap()).rect();
        let cancel = window.get_by_label("Cancel").rect();
        assert!(last.bottom() <= cancel.top(), "the last option is cut off: {last:?}, Cancel {cancel:?}");
    }

    #[test]
    fn a_secret_is_typed_into_a_masked_field() {
        let secret = "typed-secret-9c2e";
        let mut window = question(&[], Kind::Ask { question: "Cloudflare API token".into(), secret: true });
        window.get_by_label("Cloudflare API token");
        window.get_by_role(Role::PasswordInput).type_text(secret);
        window.run();
        let texts = tree_text(&window);
        assert!(texts.iter().all(|text| !text.contains(secret)), "{texts:?}");
        window.get_by_label("OK").click();
        window.run();
        assert_eq!(window.state(), &Some(Answer::Text(secret.into())));
    }

    #[test]
    fn return_in_a_text_field_answers_as_ok_does() {
        let mut window = question(&[], Kind::Ask { question: "Domain to register at GoDaddy".into(), secret: false });
        assert!(window.get_by_role(Role::TextInput).is_focused(), "the keyboard starts in the field");
        window.event(egui::Event::Text("new-name.example".into()));
        window.run();
        assert_eq!(window.state(), &None, "typing alone answers nothing");
        window.key_press(egui::Key::Enter);
        window.run();
        assert_eq!(window.state(), &Some(Answer::Text("new-name.example".into())));
    }

    #[test]
    fn return_does_not_send_a_typed_approval() {
        let kind =
            Kind::TypePhrase { question: "Type to approve this purchase".into(), phrase: "buy example.com".into() };
        let mut window = question(&[], kind);
        window.event(egui::Event::Text("buy example.com".into()));
        window.run();
        window.key_press(egui::Key::Enter);
        window.run();
        assert_eq!(window.state(), &None, "Return alone approves nothing");
        assert!(window.get_by_role(Role::TextInput).is_focused(), "the field keeps the keyboard");
        window.get_by_label("OK").click();
        window.run();
        assert_eq!(window.state(), &Some(Answer::Text("buy example.com".into())));
    }

    #[test]
    fn a_typed_phrase_answers_with_the_text_and_cancel_or_escape_with_no() {
        let kind =
            || Kind::TypePhrase { question: "Type the domain to remove it".into(), phrase: "example.com".into() };
        // The hint says what to type, and OK answers with what was typed.
        let mut window = question(&[], kind());
        window.get_by_label("Type the domain to remove it");
        window.get_by_label("Type example.com to continue");
        window.get_by_role(Role::TextInput).type_text("example.com");
        window.run();
        window.get_by_label("OK").click();
        window.run();
        assert_eq!(window.state(), &Some(Answer::Text("example.com".into())));
        // Cancel and Escape answer no, as every cancel does.
        let mut window = question(&[], kind());
        window.get_by_label("Cancel").click();
        window.run();
        assert_eq!(window.state(), &Some(Answer::No), "Cancel");
        let mut window = question(&[], kind());
        window.key_press(egui::Key::Escape);
        window.run();
        assert_eq!(window.state(), &Some(Answer::No), "Escape");
    }

    #[test]
    fn a_pause_continues_with_yes_and_cancels_with_no() {
        let ask = || question(&[], Kind::Pause);
        let window = ask();
        window.get_by_label("Continue when you are ready.");
        assert!(window.get_by_label("Cancel").is_focused(), "Cancel must be the default");
        for (button, answer) in [("Continue", Answer::Yes), ("Cancel", Answer::No)] {
            let mut window = ask();
            window.get_by_label(button).click();
            window.run();
            assert_eq!(window.state(), &Some(answer), "{button}");
        }
    }

    #[test]
    fn a_long_choice_scrolls_so_cancel_stays_in_the_window() {
        let lines: Vec<String> = (1..=40).map(|n| format!("Line {n} reported before the question.")).collect();
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let options: Vec<String> = (1..=40).map(|n| format!("domain-{n}.example")).collect();
        let kind = Kind::Choose { question: "Which domain should receive mail?".into(), options };
        let mut window = question(&lines, kind);
        window.set_size(egui::vec2(720.0, 420.0));
        window.run();
        let cancel = window.get_by_label("Cancel").rect();
        assert!(cancel.top() >= 0.0 && cancel.bottom() <= 420.0, "Cancel is out of the window: {cancel:?}");
        let (first, second) =
            (window.get_by_label("domain-1.example").rect(), window.get_by_label("domain-2.example").rect());
        assert!(second.top() >= first.bottom(), "the options are one per line: {first:?} {second:?}");
        assert!(window.get_by_label("domain-1.example").is_focused(), "the keyboard starts on the first option");
    }

    #[test]
    fn a_choice_with_twenty_options_lets_every_option_be_scrolled_into_the_window() {
        let options: Vec<String> = (1..=20).map(|n| format!("domain-{n}.example")).collect();
        let kind = Kind::Choose { question: "Which domain should receive mail?".into(), options };
        let mut window = question(&[], kind);
        window.set_size(egui::vec2(720.0, 420.0));
        window.run();
        let cancel = window.get_by_label("Cancel").rect();
        assert!(cancel.top() >= 0.0 && cancel.bottom() <= 420.0, "Cancel is out of the window: {cancel:?}");
        // The options list is capped, so most options start out of view: each one must scroll into the window.
        for n in 1..=20 {
            let label = format!("domain-{n}.example");
            window.get_by_label(&label).scroll_to_me();
            window.run();
            let rect = window.get_by_label(&label).rect();
            assert!(
                rect.top() >= 0.0 && rect.bottom() <= 420.0,
                "{label} cannot be scrolled into the window: {rect:?}"
            );
        }
        window.get_by_label("domain-20.example").click();
        window.run();
        assert_eq!(window.state(), &Some(Answer::Pick(19)), "the last option answers once scrolled into view");
    }

    #[test]
    fn the_app_looks_for_tools_in_the_usual_install_places() {
        let home = Path::new("/Users/someone");
        assert_eq!(
            tool_dirs(Some(home)),
            ["/Users/someone/.local/bin", "/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from)
        );
        assert_eq!(tool_dirs(None), ["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    }

    #[test]
    fn a_choice_answers_with_its_index_and_cancel_with_no() {
        let options = vec!["work@example.org (verified)".to_string(), "home@example.org (verified)".to_string()];
        let kind = Kind::Choose { question: "Which inbox should hello@example.com forward to?".into(), options };
        for (button, answer) in [("home@example.org (verified)", Answer::Pick(1)), ("Cancel", Answer::No)] {
            let mut window = question(&[], kind.clone());
            window.get_by_label(button).click();
            window.run();
            assert_eq!(window.state(), &Some(answer), "{button}");
        }
    }

    use crate::runner::tests::{rule, serving, Reply, ACCOUNT, ZONE};
    use serde_json::json;
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    /// Poll the addresses load to its end, applying its answer as `logic()` does.
    fn settle_addresses(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.addresses.busy() {
            app.addresses.finished();
            assert!(Instant::now() < deadline, "the addresses never loaded");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Poll the inboxes load to its end, applying its answer as `logic()` does.
    fn settle_inboxes(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.inboxes.busy() {
            app.inboxes.finished();
            assert!(Instant::now() < deadline, "the inboxes never loaded");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The app over a loopback Cloudflare, its addresses and its inboxes loaded.
    fn loaded_app(routes: HashMap<String, Vec<Reply>>) -> (App, egui::Context, TempDir, Environment) {
        let environment = environment();
        drop_exported_settings();
        let (url, _, _) = serving(routes);
        std::env::set_var("CMAIL_CF_API", url);
        let directory = TempDir::new();
        let config = directory.config(&format!(
            "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\n\
             CLOUDFLARE_API_TOKEN=synthetic-token\nCF_ZONE_ID={ZONE}\nCF_ACCOUNT_ID={ACCOUNT}\n"
        ));
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, config.into(), Workers::default(), None, Outcome::default());
        settle_addresses(&mut app);
        assert!(matches!(app.addresses.state, Some(State::Loaded(_))), "the addresses loaded");
        app.load_inboxes(&ctx);
        settle_inboxes(&mut app);
        assert!(matches!(app.inboxes.state, Some(State::Loaded(_))), "the inboxes loaded");
        (app, ctx, directory, environment)
    }

    /// Run the panel's change to its end, answering every question `answer`.
    fn run_change(app: &mut App, ctx: &egui::Context, answer: Answer) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            app.panel_change(ctx);
            while let Some((question, _)) = app.dialog.pop_front() {
                question.answer(answer.clone());
            }
            if !app.panel.busy() && app.dialog.is_empty() {
                return;
            }
            assert!(Instant::now() < deadline, "the change neither asked nor ended");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The zone and the catch-all of a loopback Cloudflare; each test adds its own rules list.
    fn zone_routes(catch_all: &str) -> Vec<(String, Vec<Reply>)> {
        let rules = format!("/zones/{ZONE}/email/routing/rules");
        vec![
            (
                format!("GET /zones/{ZONE}"),
                vec![Reply::Result(json!({"id": ZONE, "name": "example.com", "account": {"id": ACCOUNT}}))],
            ),
            (
                format!("GET {rules}/catch_all"),
                vec![Reply::Result(json!({"enabled": true, "matchers": [{"type": "all"}],
                    "actions": [{"type": "forward", "value": [catch_all]}]}))],
            ),
        ]
    }

    #[test]
    fn a_change_from_the_panel_is_shown_on_the_inboxes_screen_when_next_opened() {
        let rules = format!("/zones/{ZONE}/email/routing/rules");
        let put = format!("PUT {rules}/r1");
        let verified = |email: &str| json!({"email": email, "verified": "2026-01-01T00:00:00Z"});
        let mut routes = zone_routes("pending@example.org");
        routes.push((
            format!("GET {rules}?per_page=50&page=1"),
            vec![Reply::Changes {
                after: put.clone(),
                before: Box::new(Reply::Result(json!([rule("owner@example.net")]))),
                then: Box::new(Reply::Result(json!([rule("new@example.net")]))),
            }],
        ));
        routes.push((
            format!("GET /accounts/{ACCOUNT}/email/routing/addresses?per_page=50&page=1"),
            vec![Reply::Result(json!([
                verified("owner@example.net"),
                verified("new@example.net"),
                verified("work@example.org"),
                {"email": "pending@example.org", "verified": null},
            ]))],
        ));
        routes.push((put.clone(), vec![Reply::Result(rule("new@example.net"))]));
        routes.push((format!("GET {rules}/r1"), vec![Reply::Result(rule("new@example.net"))]));
        let (mut app, ctx, _directory, _environment) = loaded_app(routes.into_iter().collect());
        // The Inboxes screen was opened earlier and shows the old forwarding.
        let Some(State::Loaded(before)) = &app.inboxes.state else { panic!("the inboxes did not load") };
        let owner = before.accounts[0].inboxes.iter().find(|inbox| inbox.email == "owner@example.net").unwrap();
        assert_eq!(owner.users().as_deref(), Some("hello@example.com"));
        // Change where hello@example.com forwards, from the Addresses panel.
        app.panel.start(
            &app.workers,
            &ctx,
            &app.home,
            addresses::Change {
                domain: "example.com".into(),
                address: "hello@example.com".into(),
                inbox: "new@example.net".into(),
            },
        );
        run_change(&mut app, &ctx, Answer::Yes);
        // The Inboxes screen reads the new state the next time it is opened, without Reload.
        assert!(app.inboxes.unread(), "the inboxes must be read again when their screen is next shown");
        app.load_inboxes(&ctx);
        settle_inboxes(&mut app);
        let Some(State::Loaded(after)) = &app.inboxes.state else { panic!("the inboxes did not load") };
        let new = after.accounts[0].inboxes.iter().find(|inbox| inbox.email == "new@example.net").unwrap();
        assert_eq!(new.users().as_deref(), Some("hello@example.com"), "the Inboxes screen shows the new forwarding");
    }

    #[test]
    fn a_registration_reads_the_addresses_again_and_shows_the_inbox_as_unverified() {
        let rules = format!("/zones/{ZONE}/email/routing/rules");
        let addresses = format!("/accounts/{ACCOUNT}/email/routing/addresses");
        let post = format!("POST {addresses}");
        let verified = |email: &str| json!({"email": email, "verified": "2026-01-01T00:00:00Z"});
        let mut routes = zone_routes("ghost@example.io");
        routes
            .push((format!("GET {rules}?per_page=50&page=1"), vec![Reply::Result(json!([rule("owner@example.net")]))]));
        routes.push((
            format!("GET {addresses}?per_page=50&page=1"),
            vec![Reply::Changes {
                after: post.clone(),
                before: Box::new(Reply::Result(json!([
                    verified("owner@example.net"),
                    verified("new@example.net"),
                    verified("work@example.org"),
                    {"email": "pending@example.org", "verified": null},
                ]))),
                then: Box::new(Reply::Result(json!([
                    verified("owner@example.net"),
                    verified("new@example.net"),
                    verified("work@example.org"),
                    {"email": "pending@example.org", "verified": null},
                    {"email": "ghost@example.io", "verified": null},
                ]))),
            }],
        ));
        routes.push((post.clone(), vec![Reply::Result(json!({"email": "ghost@example.io", "verified": null}))]));
        let (mut app, ctx, _directory, _environment) = loaded_app(routes.into_iter().collect());
        // The catch-all forwards to an inbox Cloudflare does not list yet.
        let Some(State::Loaded(listing)) = &app.addresses.state else { panic!("the addresses did not load") };
        assert_eq!(
            listing.first().catch_all.as_ref().map(|row| row.target.as_str()),
            Some("ghost@example.io (unregistered)")
        );
        // Register the inbox from the Addresses panel.
        app.panel.start(
            &app.workers,
            &ctx,
            &app.home,
            addresses::Change {
                domain: "example.com".into(),
                address: "hello@example.com".into(),
                inbox: "ghost@example.io".into(),
            },
        );
        run_change(&mut app, &ctx, Answer::Yes);
        // The Addresses table shows the registered inbox as unverified, without Reload.
        assert!(app.addresses.busy(), "the addresses must be read again after the registration");
        settle_addresses(&mut app);
        let Some(State::Loaded(listing)) = &app.addresses.state else { panic!("the addresses did not load") };
        assert_eq!(
            listing.first().catch_all.as_ref().map(|row| row.target.as_str()),
            Some("ghost@example.io (unverified)")
        );
        // A registration refreshes the Inboxes screen too, when next opened.
        assert!(app.inboxes.unread(), "the inboxes must be read again when their screen is next shown");
        app.load_inboxes(&ctx);
        settle_inboxes(&mut app);
        let Some(State::Loaded(inboxes)) = &app.inboxes.state else { panic!("the inboxes did not load") };
        let ghost = inboxes.accounts[0].inboxes.iter().find(|inbox| inbox.email == "ghost@example.io").unwrap();
        assert_eq!(ghost.state, "unverified");
    }

    #[test]
    fn a_refused_change_refreshes_no_screen() {
        let rules = format!("/zones/{ZONE}/email/routing/rules");
        let verified = |email: &str| json!({"email": email, "verified": "2026-01-01T00:00:00Z"});
        let mut routes = zone_routes("pending@example.org");
        routes
            .push((format!("GET {rules}?per_page=50&page=1"), vec![Reply::Result(json!([rule("owner@example.net")]))]));
        routes.push((
            format!("GET /accounts/{ACCOUNT}/email/routing/addresses?per_page=50&page=1"),
            vec![Reply::Result(json!([
                verified("owner@example.net"),
                verified("new@example.net"),
                {"email": "pending@example.org", "verified": null},
            ]))],
        ));
        let (mut app, ctx, _directory, _environment) = loaded_app(routes.into_iter().collect());
        // Refuse the change the panel asks for: nothing was written.
        app.panel.start(
            &app.workers,
            &ctx,
            &app.home,
            addresses::Change {
                domain: "example.com".into(),
                address: "hello@example.com".into(),
                inbox: "new@example.net".into(),
            },
        );
        run_change(&mut app, &ctx, Answer::No);
        assert!(!app.addresses.busy(), "a refused change loads the addresses again");
        assert!(matches!(app.inboxes.state, Some(State::Loaded(_))), "a refused change invalidates the inboxes");
        let Some(State::Loaded(listing)) = &app.addresses.state else { panic!("the addresses did not load") };
        assert_eq!(listing.first().rows[0].target, "owner@example.net (verified)", "the table changed");
    }

    #[test]
    fn a_write_whose_outcome_is_unknown_reads_the_addresses_again() {
        let rules = format!("/zones/{ZONE}/email/routing/rules");
        let put = format!("PUT {rules}/r1");
        let verified = |email: &str| json!({"email": email, "verified": "2026-01-01T00:00:00Z"});
        let mut routes = zone_routes("owner@example.net");
        // Cloudflare makes the change, but its answer is a failure.
        routes.push((
            format!("GET {rules}?per_page=50&page=1"),
            vec![Reply::Changes {
                after: put.clone(),
                before: Box::new(Reply::Result(json!([rule("owner@example.net")]))),
                then: Box::new(Reply::Result(json!([rule("new@example.net")]))),
            }],
        ));
        routes.push((
            format!("GET /accounts/{ACCOUNT}/email/routing/addresses?per_page=50&page=1"),
            vec![Reply::Result(json!([verified("owner@example.net"), verified("new@example.net")]))],
        ));
        routes.push((put, vec![Reply::Status(502, json!({"success": false, "errors": []}))]));
        let (mut app, ctx, _directory, _environment) = loaded_app(routes.into_iter().collect());
        let inbox = "new@example.net".into();
        let change = addresses::Change { domain: "example.com".into(), address: "hello@example.com".into(), inbox };
        app.panel.start(&app.workers, &ctx, &app.home, change);
        run_change(&mut app, &ctx, Answer::Yes);
        assert!(app.addresses.busy() && app.inboxes.unread(), "both screens must be read again");
        settle_addresses(&mut app);
        let Some(State::Loaded(listing)) = &app.addresses.state else { panic!("the addresses did not load") };
        assert_eq!(listing.first().rows[0].target, "new@example.net (verified)");
    }

    #[test]
    fn stop_waiting_stays_in_the_window_under_a_screen_that_fills_it() {
        let _environment = environment();
        drop_exported_settings();
        let directory = TempDir::new();
        let config = directory.config("DOMAIN=example.com\n");
        let mut app = App::new(&egui::Context::default(), config.into(), Workers::default(), None, Outcome::default());
        let mut listing = list::tests::parse(list::tests::SAMPLE);
        listing.rows = (0..60).map(|n| list::Row { address: format!("a{n}"), ..listing.rows[0].clone() }).collect();
        app.addresses.clear();
        app.addresses.state = Some(State::Loaded(listing.into()));
        let load = Operation::start(&app.workers, &egui::Context::default(), |run| {
            run.wait("_dmarc record", Instant::now(), "missing", 600)?;
            cmail::error::die("the wait never ended")
        });
        app.addresses.running = vec![(app.shown.clone(), load)];
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.addresses.waiting().is_none() {
            assert!(Instant::now() < deadline, "the operation never waited");
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut window =
            theme::harness().build_ui_state(|ui, app: &mut App| app.ui(ui, &mut eframe::Frame::_new_kittest()), app);
        for size in [egui::vec2(1040.0, 680.0), egui::vec2(720.0, 420.0)] {
            window.set_size(size);
            window.run_steps(3); // a wait repaints like a spinner, which run() refuses
            for text in ["Waiting for _dmarc record", "Stop waiting"] {
                let rect = window.get_by_label(text).rect();
                assert!(rect.bottom() <= size.y, "{text} is below a window of {size:?}: {rect:?}");
            }
        }
    }

    /// The screenshot a frame asked for, which a backend completes with the rendered frame.
    fn requested_screenshot(output: &egui::FullOutput) -> Option<egui::ScreenshotCallback> {
        output.viewport_output.values().flat_map(|viewport| viewport.commands.iter()).find_map(
            |command| match command {
                egui::ViewportCommand::Screenshot(callback) => Some(callback.clone()),
                _ => None,
            },
        )
    }

    /// Whether a frame asked to close the window.
    fn asked_to_close(output: &egui::FullOutput) -> bool {
        output
            .viewport_output
            .values()
            .flat_map(|viewport| viewport.commands.iter())
            .any(|command| matches!(command, egui::ViewportCommand::Close))
    }

    #[test]
    fn a_screenshot_run_with_a_screen_that_loads_on_demand_finishes_once_it_loads() {
        let _environment = environment();
        drop_exported_settings();
        let rules = format!("/zones/{ZONE}/email/routing/rules");
        let mut routes = zone_routes("pending@example.org");
        routes
            .push((format!("GET {rules}?per_page=50&page=1"), vec![Reply::Result(json!([rule("owner@example.net")]))]));
        routes.push((
            format!("GET /accounts/{ACCOUNT}/email/routing/addresses?per_page=50&page=1"),
            vec![Reply::Result(json!([{"email": "owner@example.net", "verified": "2026-01-01T00:00:00Z"}]))],
        ));
        let (url, _, _) = serving(routes.into_iter().collect());
        std::env::set_var("CMAIL_CF_API", url);
        let directory = TempDir::new();
        let config = directory.config(&format!(
            "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\n\
             CLOUDFLARE_API_TOKEN=synthetic-token\nCF_ZONE_ID={ZONE}\nCF_ACCOUNT_ID={ACCOUNT}\n"
        ));
        let png = directory.0.join("send-as.png");
        let ctx = egui::Context::default();
        let outcome = Outcome::default();
        let mut app = App::new(&ctx, config.into(), Workers::default(), Some(png.clone()), outcome.clone());
        // What main() sets from --screen send-as; ui() loads the screen on demand.
        app.screen = Screen::SendAs;
        let mut frame = eframe::Frame::_new_kittest();
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1040.0, 680.0))),
            ..Default::default()
        };
        // One frame as eframe runs it: logic() first, then ui(), so the real on-demand load and
        // the real wait in take_screenshot() are what this test drives. No renderer runs here,
        // so the font texture delta a frame uploads is discarded, not applied.
        let run_frame = |app: &mut App, frame: &mut eframe::Frame| {
            let mut output = ctx.run_ui(input(), |ui| {
                app.logic(ui, frame);
                app.ui(ui, frame);
            });
            output.textures_delta.clear();
            output
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let callback = loop {
            let output = run_frame(&mut app, &mut frame);
            let requested = requested_screenshot(&output);
            // The run waits for the shown screen and the addresses: no screenshot while either is
            // still loading, so a screen whose load never ends keeps the run waiting here.
            let loading =
                matches!(app.addresses.shown(), State::Loading) || matches!(app.kept().send_as.shown(), State::Loading);
            if loading {
                assert!(requested.is_none(), "the screenshot was requested before the shown screen loaded");
            }
            if let Some(callback) = requested {
                break callback;
            }
            assert!(Instant::now() < deadline, "the run never finished: the Send as screen never loaded");
            std::thread::sleep(Duration::from_millis(5));
        };
        // A backend completes the request with the rendered frame; the app then saves it and closes.
        callback
            .complete(std::sync::Arc::new(egui::ColorImage::new([320, 240], vec![egui::Color32::WHITE; 320 * 240])));
        let output = run_frame(&mut app, &mut frame);
        assert!(asked_to_close(&output), "the window was not asked to close after the screenshot");
        let printed = match outcome.lock().unwrap().take() {
            Some(Ok(printed)) => printed,
            other => panic!("the run did not finish with the addresses summary: {other:?}"),
        };
        let Some(State::Loaded(listing)) = &app.addresses.state else { panic!("the addresses did not load") };
        assert_eq!(printed, listing.shown(None).summary());
        assert!(matches!(app.kept().send_as.state, Some(State::Loaded(_))), "the Send as screen did not load");
        let data = std::fs::read(&png).expect("the screenshot was not saved");
        assert!(data.starts_with(b"\x89PNG") && data.len() > 100, "the saved screenshot is not a PNG");
    }

    /// The four screens that show one domain load the one selected, wherever its settings are.
    #[test]
    fn the_screens_for_one_domain_show_the_one_selected_in_both_layouts() {
        let _environment = environment();
        drop_exported_settings();
        sending::tests::serve(sending::tests::routes(vec![sending::tests::present()], true));
        let (single, beside) = (TempDir::new(), TempDir::new());
        let (zone, account) = (runner::tests::ZONE, runner::tests::ACCOUNT);
        let record = serde_json::json!({"destination": "owner@example.net", "addresses": ["hello"], "zone_id": zone,
            "account_id": account});
        let store = serde_json::json!({"version": 1, "default": "example.com",
            "domains": {"example.org": {"destination": "org@example.net"}, "example.com": record}});
        let tokens = "CLOUDFLARE_API_TOKEN=synthetic-token\nCF_SENDING_TOKEN=synthetic-sending-token\n";
        for path in [single.config(&sending::tests::file(true)), site::tests::split(&beside, tokens, &store)] {
            let ctx = egui::Context::default();
            let mut app = App::new(&ctx, path.into(), Workers::default(), None, Outcome::default());
            app.select(Some("example.com".into()));
            app.offline.on = true;
            app.load_health(&ctx);
            app.load_settings(&ctx);
            app.load_send_as(&ctx);
            app.load_sending(&ctx);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let busy =
                |kept: &Kept| kept.health.busy() || kept.settings.busy() || kept.send_as.busy() || kept.sending.busy();
            while busy(app.kept()) {
                app.logic(&ctx, &mut eframe::Frame::_new_kittest());
                assert!(std::time::Instant::now() < deadline, "a screen never loaded");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let Some(State::Loaded(health)) = &app.kept().health.state else { panic!("no checks") };
            assert!(health.checks.iter().all(|check| check.state == "pass"), "{:?}", health.checks);
            let Some(State::Loaded(settings)) = &app.kept().settings.state else { panic!("no settings") };
            assert_eq!(settings.site.domain(), "example.com");
            let inbox = settings.rows.iter().find(|row| row.key == "DEST_EMAIL").unwrap();
            assert_eq!(inbox.shown, "owner@example.net");
            let Some(State::Loaded(guide)) = &app.kept().send_as.state else { panic!("no guide") };
            assert_eq!((guide.address.as_str(), guide.gmail.as_str()), ("hello@example.com", "owner@example.net"));
            app.screen = Screen::Sending;
            let mut window = theme::harness()
                .build_ui_state(|ui, app: &mut App| app.ui(ui, &mut eframe::Frame::_new_kittest()), app);
            window.run_steps(3);
            window.get_by_label("Sending for example.com");
            window.get_by_label("Email Sending is enabled");
        }
    }

    /// example.com, the default domain, and example.org use the shared token and one account; example.dev has a token
    /// and an account of its own. Each has a zone.
    const DOMAINS: [(&str, char, char); 3] =
        [("example.com", 'a', 'b'), ("example.org", 'c', 'b'), ("example.dev", 'd', 'e')];

    fn id(of: char) -> String {
        of.to_string().repeat(32)
    }

    /// The app on [`DOMAINS`] in `domains.json`, over a loopback Cloudflare.
    struct Several {
        app: App,
        ctx: egui::Context,
        env: PathBuf,
        requests: runner::tests::Log<String>,
        _directory: TempDir,
        _environment: Environment,
    }

    /// The domains whose zones `requests` read, in the order of [`DOMAINS`].
    fn zones_read(requests: &[String]) -> Vec<&'static str> {
        let was_read = |zone: char| {
            let path = format!("GET /zones/{}", id(zone));
            requests.iter().any(|request| request.starts_with(&path))
        };
        DOMAINS.into_iter().filter(|(_, zone, _)| was_read(*zone)).map(|(domain, ..)| domain).collect()
    }

    impl Several {
        fn new() -> Several {
            let environment = environment();
            drop_exported_settings();
            let verified = |email: &str| json!({"email": email, "verified": "2026-01-01T00:00:00Z"});
            let (mut routes, mut lists) = (HashMap::new(), HashMap::new());
            for (domain, zone, account) in DOMAINS {
                let rules = format!("/zones/{}/email/routing/rules", id(zone));
                let inboxes = format!("/accounts/{}/email/routing/addresses", id(account));
                let rule = |inbox: &str| {
                    json!({"id": "r1", "name": "fwd", "enabled": true, "priority": 3,
                        "matchers": [{"type": "literal", "field": "to", "value": format!("hello@{domain}")}],
                        "actions": [{"type": "forward", "value": [inbox]}]})
                };
                let zone_data =
                    json!({"id": id(zone), "name": domain, "status": "active", "account": {"id": id(account)}});
                let list = |inbox: &str| Box::new(Reply::Result(json!([rule(inbox)])));
                let (before, then) = (list("owner@example.net"), list("new@example.net"));
                let changes = Reply::Changes { after: format!("PUT {rules}/r1"), before, then };
                lists.insert(format!("GET {rules}?per_page=50&page=1"), vec![changes]);
                routes.extend([
                    (format!("GET /zones/{}", id(zone)), zone_data),
                    (format!("GET /zones/{}/email/routing", id(zone)), json!({"enabled": true, "status": "ready"})),
                    (format!("GET {rules}/catch_all"), serde_json::Value::Null),
                    (format!("PUT {rules}/r1"), rule("new@example.net")),
                    (format!("GET {rules}/r1"), rule("new@example.net")),
                    (
                        format!("GET {inboxes}?per_page=50&page=1"),
                        json!([verified("owner@example.net"), verified("new@example.net")]),
                    ),
                    (format!("POST {inboxes}"), json!({"email": "ghost@example.io", "verified": null})),
                ]);
            }
            lists.extend(routes.into_iter().map(|(request, result)| (request, vec![Reply::Result(result)])));
            lists.extend(DOMAINS.map(|(domain, ..)| {
                (format!("GET /dns-query?name=_dmarc.{domain}&type=TXT"), vec![sending::tests::missing()])
            }));
            let (url, requests, _) = serving(lists);
            std::env::set_var("CMAIL_DOH_URL", format!("{url}/dns-query"));
            std::env::set_var("CMAIL_CF_API", url);
            // As setup saves them: without the account.
            let record =
                |zone| json!({"destination": "owner@example.net", "addresses": ["hello"], "zone_id": id(zone)});
            let mut domains: serde_json::Map<String, serde_json::Value> =
                DOMAINS.into_iter().map(|(domain, zone, _)| (domain.into(), record(zone))).collect();
            domains["example.dev"]["token"] = "dev".into();
            let store = json!({"version": 1, "default": "example.com", "domains": domains});
            let directory = TempDir::new();
            let tokens = "CLOUDFLARE_API_TOKEN=shared-token\nCLOUDFLARE_API_TOKEN__DEV=dev-token\n\
                          CF_SENDING_TOKEN__DEV=dev-sending-token\n";
            let env = site::tests::split(&directory, tokens, &store);
            let ctx = egui::Context::default();
            let mut app = App::new(&ctx, env.clone().into(), Workers::default(), None, Outcome::default());
            app.recheck.stop(); // it reads the zones too
            app.offline.on = true;
            Several { app, ctx, env, requests, _directory: directory, _environment: environment }
        }

        /// Run frames until nothing is loading or changing. Every question gets `answer`; their texts.
        fn settle(&mut self, answer: Answer) -> Vec<String> {
            let mut asked = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                eframe::App::logic(&mut self.app, &self.ctx, &mut eframe::Frame::_new_kittest());
                while let Some((question, _)) = self.app.dialog.pop_front() {
                    let Kind::Confirm(text) = &question.kind else { panic!("unexpected question {:?}", question.kind) };
                    asked.push(text.clone());
                    question.answer(answer.clone());
                }
                let app = &self.app;
                let kept = |kept: &Kept| {
                    let reading = kept.health.busy() || kept.settings.busy() || kept.send_as.busy();
                    reading || kept.sending.busy() || kept.changing.is_some()
                };
                let lists = app.addresses.busy() || app.inboxes.busy() || app.domains.busy();
                if !lists && !app.panel.busy() && !app.kept.values().any(kept) {
                    return asked;
                }
                assert!(Instant::now() < deadline, "a load or a change never ended; asked: {asked:?}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn site(&self, domain: &str) -> Site {
            self.app.home.site_of(domain)
        }

        /// Select another domain, which the screens about one domain then show.
        fn switch(&mut self, domain: &str) {
            self.app.select(Some(domain.into()));
            assert_eq!(self.app.look().unwrap().domain(), domain);
            assert_eq!(self.app.shown.domain(), domain);
        }

        /// The window that draws the app, as wide as the narrowest one or wider.
        fn window(self, width: f32) -> (Harness<'static, App>, TempDir, Environment) {
            let Several { app, _directory, _environment, .. } = self;
            (app_window(app, egui::vec2(width, 1400.0)), _directory, _environment)
        }

        /// Read every screen, the ones about one domain for each of them.
        fn read_everything(&mut self) {
            for (domain, ..) in DOMAINS.into_iter().rev() {
                self.switch(domain);
                self.app.load_health(&self.ctx);
                self.app.load_settings(&self.ctx);
                self.app.load_send_as(&self.ctx);
                self.app.load_sending(&self.ctx);
            }
            self.app.load_inboxes(&self.ctx);
            self.app.load_domains(&self.ctx);
            self.settle(Answer::No);
            assert_eq!(self.unread(), Vec::<String>::new());
            self.requests.lock().unwrap().clear();
        }

        /// The screens of [`DOMAINS`] that will be read again when next shown.
        fn unread(&self) -> Vec<String> {
            let mut unread = Vec::new();
            for (domain, ..) in DOMAINS {
                let kept = &self.app.kept[&self.site(domain)];
                let screens = [
                    ("health", kept.health.unread()),
                    ("settings", kept.settings.unread()),
                    ("sending", kept.sending.unread()),
                    ("send as", kept.send_as.unread()),
                ];
                unread.extend(
                    screens.iter().filter(|(_, unread)| *unread).map(|(name, _)| format!("{name} of {domain}")),
                );
            }
            unread
        }

        /// The domains whose zones were read since the last time, in the order of [`DOMAINS`].
        fn read(&self) -> Vec<&'static str> {
            zones_read(&std::mem::take(&mut *self.requests.lock().unwrap()))
        }

        fn save(&mut self, key: &'static str, value: &str, answer: Answer) -> Vec<String> {
            self.app.change_settings(&self.ctx, settings::Action::Save { key, value: value.into() });
            assert!(self.app.kept().changing.is_some(), "the change did not start");
            self.settle(answer)
        }

        fn forward(&mut self, domain: &str, inbox: &str) -> Vec<String> {
            let (address, inbox) = (format!("hello@{domain}"), inbox.into());
            let change = addresses::Change { domain: domain.into(), address, inbox };
            self.app.panel.start(&self.app.workers, &self.ctx, &self.app.home, change);
            self.settle(Answer::Yes)
        }
    }

    #[test]
    fn a_slow_answer_is_kept_for_its_domain_and_never_shown_for_another() {
        let mut several = Several::new();
        several.settle(Answer::No);
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let site = several.site("example.com");
        // The settings of example.com take long to read.
        let slow = Operation::load(&several.app.workers, &several.ctx, move |_| {
            wait.recv().unwrap();
            settings::load(site)
        });
        several.app.kept().settings.start(slow);
        several.switch("example.org");
        let Several { mut app, ctx, .. } = several;
        app.screen = Screen::Settings;
        // Its own settings load as soon as the screen shows it, and end first.
        let mut window = theme::harness().build_ui_state(
            |ui, app: &mut App| {
                let mut frame = eframe::Frame::_new_kittest();
                eframe::App::logic(app, ui.ctx(), &mut frame);
                eframe::App::ui(app, ui, &mut frame);
            },
            app,
        );
        window.set_size(egui::vec2(1040.0, 1400.0));
        let until = |window: &mut Harness<'_, App>, done: &dyn Fn(&mut App) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done(window.state_mut()) {
                assert!(Instant::now() < deadline, "the settings never loaded");
                window.step();
                std::thread::sleep(Duration::from_millis(5));
            }
            window.run_steps(3);
        };
        let shows = |window: &Harness<'_, App>, domain: &str| {
            ["example.com", "example.org"].map(|text| window.query_all_by_label(text).count() > 0)
                == ["example.com", "example.org"].map(|text| text == domain)
        };
        until(&mut window, &|app| !app.kept().settings.busy() && !app.kept().settings.unread());
        assert!(shows(&window, "example.org"), "{:?}", tree_text(&window));
        let com = window.state().home.site_of("example.com");
        assert!(window.state().kept[&com].settings.busy(), "example.com is still being read");
        // The late answer comes while example.org is shown.
        release.send(()).unwrap();
        until(&mut window, &|app| !app.kept[&com].settings.busy());
        assert!(shows(&window, "example.org"), "{:?}", tree_text(&window));
        // It is there once example.com is shown again, without another load.
        window.state_mut().select(Some("example.com".into()));
        window.run_steps(3);
        assert!(!window.state().kept[&com].settings.busy());
        assert!(shows(&window, "example.com"), "{:?}", tree_text(&window));
        drop(ctx);
    }

    #[test]
    fn a_change_finishes_on_its_domain_after_a_switch_and_its_question_names_it() {
        let mut several = Several::new();
        several.read_everything();
        several
            .app
            .change_settings(&several.ctx, settings::Action::Save { key: "NOTIFY_FROM", value: "alerts".into() });
        several.switch("example.org");
        let asked = several.settle(Answer::Yes);
        let file = several.env.with_file_name("domains.json");
        assert_eq!(asked, [format!("Change NOTIFY_FROM for example.com in {}?", file.display())]);
        let saved = |domain| several.site(domain).config().unwrap().get("NOTIFY_FROM").to_string();
        assert_eq!((saved("example.com"), saved("example.org")), ("alerts".into(), String::new()));
        let outcome = |domain: &str| match &several.app.kept[&several.site(domain)].settings.state {
            Some(State::Loaded(settings)) => settings.outcome.clone(),
            _ => panic!("the settings of {domain} are not there"),
        };
        assert_eq!(outcome("example.com"), Some(Ok(vec!["Updated NOTIFY_FROM (value hidden).".into()])));
        assert_eq!(outcome("example.org"), None);
    }

    /// Another program can change the default domain: the one selected stays, and what a change to it did.
    #[test]
    fn a_new_default_domain_is_shown_only_while_all_of_them_are_selected() {
        let mut several = Several::new();
        several.read_everything();
        cmail::domains::set_default(&several.env, "example.org").unwrap();
        several.save("NOTIFY_FROM", "alerts", Answer::Yes);
        several.app.load_settings(&several.ctx);
        assert_eq!(several.app.shown.domain(), "example.com");
        several.app.select(None);
        several.app.load_health(&several.ctx);
        assert_eq!(several.app.shown.domain(), "example.org");
    }

    /// A window that draws `app` and takes what its operations did, as the real one does. The harness puts a margin of 8
    /// around the app, which the real window does not have.
    pub fn app_window(app: App, size: egui::Vec2) -> Harness<'static, App> {
        let mut window = theme::harness().build_ui_state(
            |ui, app: &mut App| {
                let mut frame = eframe::Frame::_new_kittest();
                eframe::App::logic(app, ui.ctx(), &mut frame);
                eframe::App::ui(app, ui, &mut frame);
            },
            app,
        );
        window.set_size(size + egui::vec2(16.0, 16.0));
        window.run_steps(3);
        window
    }

    /// Draw frames until the screen on show has been read.
    pub fn shown_screen(window: &mut Harness<'_, App>) {
        let deadline = Instant::now() + Duration::from_secs(10);
        window.step();
        while window.state().unread() || window.state().busy() {
            assert!(Instant::now() < deadline, "the screen never loaded");
            std::thread::sleep(Duration::from_millis(5));
            window.step();
        }
        window.run_steps(3);
    }

    /// The value of the selector, as a screen reader reads it with its name.
    pub fn selector_value(window: &Harness<'_, App>) -> Option<String> {
        let selector = window.get_by_role_and_label(Role::ComboBox, selector::NAME);
        let node = selector.accesskit_node();
        if cfg!(target_os = "linux") {
            assert_eq!(node.description(), node.value(), "AT-SPI has only a description for it");
        }
        node.value()
    }

    #[test]
    fn the_app_opens_on_all_domains_or_the_only_one_or_the_one_given() {
        let _environment = environment();
        drop_exported_settings();
        std::env::set_var("CMAIL_CF_API", "http://127.0.0.1:9");
        let (one, files, split, none) = (TempDir::new(), TempDir::new(), TempDir::new(), TempDir::new());
        let one = one.config("DOMAIN=example.com\n");
        let own = site::tests::private(&files, "domains/example.org.env", "DOMAIN=example.org\n");
        // A second file for the domain of the app's own file is not used, so it is no further domain.
        site::tests::private(&files, "domains/example.com.env", "DOMAIN=example.com\n");
        let files = files.config("DOMAIN=example.com\n");
        let store = json!({"version": 1, "default": "example.org", "domains": {"example.com": {}, "example.org": {}}});
        let split = site::tests::split(&split, "", &store);
        let open = |config: &Path, domain: Option<&str>| {
            let mut home = Home::from(config.to_path_buf());
            if let Some(domain) = domain {
                home.select(Some(Domains::read(&home).unwrap().find(domain).unwrap()));
            }
            let mut app = App::new(&egui::Context::default(), home, Workers::default(), None, Outcome::default());
            app.recheck.stop();
            app
        };
        let selected = |app: &App| app.home.selected().map(str::to_string);
        assert_eq!(selected(&open(&one, None)).as_deref(), Some("example.com"));
        assert_eq!(selected(&open(&none.0.join("cmail.env"), None)), None, "there is no domain yet");
        for config in [&files, &split] {
            assert_eq!(selected(&open(config, None)), None, "all of them");
            let app = open(config, Some("Example.ORG"));
            assert_eq!((selected(&app).as_deref(), app.shown.domain()), (Some("example.org"), "example.org"));
            let window = app_window(app, egui::vec2(720.0, 420.0));
            assert_eq!(selector_value(&window).as_deref(), Some("example.org"));
        }
        assert_eq!(open(&files, Some("example.org")).shown.file(), own);
        let refused = |config: &Path| {
            let choices = Domains::read(&config.to_path_buf().into()).unwrap();
            runner::describe(&choices.find("Other.example").unwrap_err())
        };
        assert_eq!(refused(&split), "other.example is not one of the configured domains: example.com, example.org");
        assert_eq!(refused(&none.0.join("cmail.env")), "other.example is not configured, and no other domain is");
    }

    #[test]
    fn a_screen_about_one_domain_asks_for_it_and_loads_nothing_while_all_are_selected() {
        let mut several = Several::new();
        several.settle(Answer::No);
        several.requests.lock().unwrap().clear();
        let requests = several.requests.clone();
        let (mut window, _directory, _environment) = several.window(1040.0);
        assert_eq!(selector_value(&window).as_deref(), Some(selector::ALL));
        for screen in [Screen::Settings, Screen::Sending, Screen::SendAs] {
            window.state_mut().screen = screen;
            window.run_steps(5);
            window.get_by_role_and_label(Role::Heading, screen.title());
            window.get_by_label(selector::ASK);
            for (domain, ..) in DOMAINS {
                window.get_by_role_and_label(Role::Button, domain);
            }
            let notice = window.query_all_by_label(send_as::NOTICE).count();
            assert_eq!(notice, usize::from(screen == Screen::SendAs), "it shows in every state");
        }
        let nothing = |kept: &Kept| kept.settings.unread() && kept.sending.unread() && kept.send_as.unread();
        assert!(window.state().kept.values().all(nothing), "nothing was loaded");
        assert_eq!(*requests.lock().unwrap(), Vec::<String>::new());

        // A domain chosen there from the keyboard is selected, and the screen shows it.
        window.get_by_role_and_label(Role::Button, "example.org").focus();
        window.run();
        window.key_press(egui::Key::Enter);
        shown_screen(&mut window);
        assert_eq!(selector_value(&window).as_deref(), Some("example.org"));
        assert_eq!(window.query_all_by_label(selector::ASK).count(), 0);
        assert!(window.get_by_label("Reload").is_focused(), "the keyboard goes on at the screen");
        window.state_mut().screen = Screen::Settings;
        shown_screen(&mut window);
        let Some(State::Loaded(settings)) = &window.state_mut().kept().settings.state else { panic!("no settings") };
        assert_eq!(settings.site.domain(), "example.org");
    }

    #[test]
    fn a_screenshot_of_a_screen_that_asks_for_a_domain_is_taken() {
        let mut several = Several::new();
        several.settle(Answer::No);
        several.app.screenshot = Some(several._directory.0.join("sending.png"));
        several.app.screen = Screen::Sending;
        let (window, _directory, _environment) = several.window(1040.0);
        assert!(window.state().screenshot.is_none(), "the run waits for a screen that loads nothing");
    }

    /// The files of domains are beside the app's own one, whichever domain is selected.
    #[test]
    fn an_import_goes_beside_the_apps_file_while_another_domain_is_selected() {
        let _environment = environment();
        drop_exported_settings();
        std::env::set_var("CMAIL_CF_API", "http://127.0.0.1:9");
        let directory = TempDir::new();
        let own = site::tests::private(&directory, "domains/example.org.env", "DOMAIN=example.org\n");
        let source = site::tests::private(&directory, "old.env", "DOMAIN=example.net\n");
        let config = directory.config("DOMAIN=example.com\n");
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, config.into(), Workers::default(), None, Outcome::default());
        app.recheck.stop();
        app.select(Some("example.org".into()));
        assert_eq!(app.shown.file(), own);
        app.kept().settings.state = Some(State::Loaded(settings::load(app.shown.clone()).unwrap()));
        app.change_settings(&ctx, settings::Action::Import(vec![source]));
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.kept().changing.is_some() {
            app.finish_kept(&ctx);
            if let Some((question, _)) = app.dialog.pop_front() {
                question.answer(Answer::Yes);
            }
            assert!(Instant::now() < deadline, "the import never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(directory.0.join("domains/example.net.env").exists());
        assert!(app.choices.has("example.net"), "the selector has it at once");
        let Some(State::Loaded(settings)) = &app.kept().settings.state else { panic!("the settings are not there") };
        assert_eq!((settings.site.domain(), settings.changed()), ("example.org", true), "what it did stays on screen");
    }

    #[test]
    fn the_other_screens_keep_working_while_all_domains_are_selected() {
        let (mut window, _directory, _environment) = Several::new().window(1040.0);
        for screen in [Screen::Addresses, Screen::Inboxes, Screen::Domains, Screen::Setup, Screen::Health] {
            window.state_mut().screen = screen;
            shown_screen(&mut window);
            assert_eq!(window.query_all_by_label(selector::ASK).count(), 0, "{screen:?}");
        }
        let note = |window: &Harness<'_, App>| window.query_all_by_label_contains("These checks are for").count();
        window.get_by_label_contains("These checks are for example.com, the default domain.");
        window.state_mut().select(Some("example.org".into()));
        shown_screen(&mut window);
        assert_eq!(note(&window), 0, "the selector says it");
        // Without a default domain there is none to check.
        let store = window.state().home.file().with_file_name("domains.json");
        let saved = std::fs::read_to_string(&store).unwrap();
        std::fs::write(&store, saved.replace("\"default\"", "\"was_default\"")).unwrap();
        let app = window.state_mut();
        app.refresh();
        app.select(None);
        window.run_steps(3);
        window.get_by_label(selector::ASK);
    }

    /// The app's own file can have settings but no domain yet, beside files of domains: its settings are corrected here.
    #[test]
    fn a_file_without_a_domain_keeps_its_settings_on_screen() {
        let _environment = environment();
        drop_exported_settings();
        let directory = TempDir::new();
        site::tests::private(&directory, "domains/example.org.env", "DOMAIN=example.org\n");
        let config = directory.config("DOMAIN=not_a_domain\n");
        let mut app = App::new(&egui::Context::default(), config.into(), Workers::default(), None, Outcome::default());
        app.recheck.stop();
        app.screen = Screen::Settings;
        let mut window = app_window(app, egui::vec2(1040.0, 1400.0));
        shown_screen(&mut window);
        assert_eq!(selector_value(&window).as_deref(), Some(selector::ALL));
        window.get_by_label("Change DOMAIN");
        window.state_mut().screen = Screen::Sending;
        window.run_steps(3);
        window.get_by_label(selector::ASK);
    }

    #[test]
    fn the_selector_works_from_the_keyboard_and_gets_the_focus_back() {
        let mut several = Several::new();
        several.settle(Answer::No);
        let (mut window, _directory, _environment) = several.window(720.0);
        let focus = |window: &Harness<'_, App>| {
            let focused: Vec<String> = window
                .root()
                .children_recursive()
                .filter(|node| node.is_focused())
                .map(|node| node.accesskit_node().label().unwrap_or_default())
                .collect();
            focused.join(", ")
        };
        let press = |window: &mut Harness<'_, App>, key| {
            window.key_press(key);
            window.run_steps(4);
        };
        // It is the first stop.
        press(&mut window, egui::Key::Tab);
        assert_eq!(focus(&window), selector::NAME);
        press(&mut window, egui::Key::Enter);
        press(&mut window, egui::Key::ArrowDown);
        assert_eq!(focus(&window), selector::ALL);
        press(&mut window, egui::Key::ArrowDown);
        press(&mut window, egui::Key::ArrowDown);
        assert_eq!(focus(&window), "example.org");
        press(&mut window, egui::Key::Enter);
        assert_eq!((selector_value(&window).as_deref(), focus(&window)), (Some("example.org"), selector::NAME.into()));
        assert_eq!(window.query_all_by_role_and_label(Role::Button, "example.dev").count(), 0, "the menu has closed");
        assert_eq!(window.state().shown.domain(), "example.org");

        press(&mut window, egui::Key::Space);
        press(&mut window, egui::Key::ArrowDown);
        press(&mut window, egui::Key::Escape);
        assert_eq!((selector_value(&window).as_deref(), focus(&window)), (Some("example.org"), selector::NAME.into()));
        assert_eq!(window.query_all_by_role_and_label(Role::Button, "example.dev").count(), 0, "the menu has closed");

        // The mouse leaves no focus ring that the user did not cause.
        window.state_mut().select(None);
        window.run_steps(2);
        window.get_by_role_and_label(Role::ComboBox, selector::NAME).click();
        window.run_steps(4);
        window.get_by_role_and_label(Role::Button, "example.dev").click();
        window.run_steps(4);
        assert_eq!(selector_value(&window).as_deref(), Some("example.dev"));
    }

    #[test]
    fn a_single_domain_is_a_plain_label() {
        let _environment = environment();
        drop_exported_settings();
        std::env::set_var("CMAIL_CF_API", "http://127.0.0.1:9");
        let directory = TempDir::new();
        let config = directory.config("DOMAIN=example.com\n");
        let mut app = App::new(&egui::Context::default(), config.into(), Workers::default(), None, Outcome::default());
        app.recheck.stop();
        app.screen = Screen::Setup;
        let window = app_window(app, egui::vec2(720.0, 420.0));
        assert_eq!(window.query_all_by_role(Role::ComboBox).count(), 0);
        assert_eq!(window.get_by_label("example.com").accesskit_node().role(), Role::Label);
        assert_eq!(window.query_all_by_label(selector::ALL).count(), 0);
    }

    /// The longest name that a domain can have, in the narrowest window, whose sidebar is 172 points wide.
    #[test]
    fn a_long_domain_name_fits_the_narrow_sidebar_and_leaves_every_screen_in_view() {
        let long = format!("{0}.{0}.{0}.{1}.example", "a".repeat(60), "b".repeat(60));
        assert!(config::domain_valid(&long) && long.len() > 240, "{}", long.len());
        let _environment = environment();
        drop_exported_settings();
        std::env::set_var("CMAIL_CF_API", "http://127.0.0.1:9");
        for domains in [json!({&long: {}}), json!({&long: {}, "example.com": {}})] {
            let several = domains.as_object().unwrap().len() > 1;
            let directory = TempDir::new();
            let env = site::tests::split(&directory, "", &json!({"version": 1, "domains": domains}));
            let mut home = Home::from(env);
            home.select(Some(long.clone()));
            let mut app = App::new(&egui::Context::default(), home, Workers::default(), None, Outcome::default());
            app.recheck.stop();
            app.screen = Screen::Setup;
            let mut window = app_window(app, egui::vec2(720.0, 420.0));
            let sidebar = egui::Rect::from_min_size(egui::pos2(8.0, 8.0), egui::vec2(172.0, 420.0));
            // The margins of the sidebar: 20 left, 16 right and 20 below.
            let room =
                egui::Rect::from_min_max(sidebar.min + egui::vec2(20.0, 0.0), sidebar.max - egui::vec2(16.0, 20.0));
            let shown = if several {
                assert_eq!(selector_value(&window).as_ref(), Some(&long), "the whole name is read out");
                window.get_by_role_and_label(Role::ComboBox, selector::NAME).rect()
            } else {
                window.get_by_label(&long).rect()
            };
            assert!(room.expand(0.5).contains_rect(shown), "{shown:?} is not in {room:?}");
            let last = window.get_by_label("Settings").rect();
            assert!(room.expand(0.5).contains_rect(last), "Settings is cut off: {last:?}");
            if several {
                window.get_by_role_and_label(Role::ComboBox, selector::NAME).click();
                window.run_steps(4);
                let option = window.get_by_role_and_label(Role::Button, &long).rect();
                assert!(option.right() < 8.0 + 720.0, "the name leaves the window: {option:?}");
            }
        }
    }

    /// The notice about Gmail shows in every state, also above a list of domains that fills the window.
    #[test]
    fn the_send_as_notice_stays_in_the_window_above_many_domains() {
        let _environment = environment();
        drop_exported_settings();
        std::env::set_var("CMAIL_CF_API", "http://127.0.0.1:9");
        let domains: serde_json::Map<String, serde_json::Value> =
            (10..50).map(|index| (format!("d{index}.example"), json!({}))).collect();
        let directory = TempDir::new();
        let env = site::tests::split(&directory, "", &json!({"version": 1, "domains": domains}));
        let mut app = App::new(&egui::Context::default(), env.into(), Workers::default(), None, Outcome::default());
        app.recheck.stop();
        app.screen = Screen::SendAs;
        let mut window = app_window(app, egui::vec2(720.0, 420.0));
        let notice = window.get_by_label(send_as::NOTICE).rect();
        assert!(notice.bottom() < 8.0 + 420.0, "the notice is below the window: {notice:?}");
        // The keyboard brings a button further down into view.
        window.get_by_role_and_label(Role::Button, "d49.example").focus();
        window.run_steps(5);
        let last = window.get_by_role_and_label(Role::Button, "d49.example").rect();
        assert!(last.bottom() < 8.0 + 420.0, "the focused button is below the window: {last:?}");
    }

    #[test]
    fn the_domain_selected_stays_until_it_is_no_longer_configured() {
        let mut several = Several::new();
        several.settle(Answer::No);
        several.app.select(Some("example.org".into()));
        let store = several.env.with_file_name("domains.json");
        let saved = std::fs::read_to_string(&store).unwrap();
        // A list that cannot be read for a moment changes nothing.
        std::fs::write(&store, "{").unwrap();
        several.app.refresh();
        assert_eq!((several.app.home.selected(), several.app.choices.is_choice()), (Some("example.org"), true));
        let mut fewer: serde_json::Value = serde_json::from_str(&saved).unwrap();
        fewer["domains"].as_object_mut().unwrap().remove("example.org");
        std::fs::write(&store, fewer.to_string()).unwrap();
        several.app.refresh();
        assert_eq!((several.app.home.selected(), several.app.shown.domain()), (None, "example.com"));
        fewer["domains"].as_object_mut().unwrap().remove("example.dev");
        std::fs::write(&store, fewer.to_string()).unwrap();
        several.app.refresh();
        assert_eq!(several.app.home.selected(), Some("example.com"), "the only one");
        // It stays when others come back, so what is on screen does.
        std::fs::write(&store, saved).unwrap();
        several.app.refresh();
        assert_eq!(several.app.home.selected(), Some("example.com"));
    }

    /// As `cmail domains remove` says to do for the domain of the app's own file.
    #[test]
    fn no_other_domain_is_selected_when_the_apps_own_file_is_deleted() {
        let _environment = environment();
        drop_exported_settings();
        std::env::set_var("CMAIL_CF_API", "http://127.0.0.1:9");
        let directory = TempDir::new();
        site::tests::private(&directory, "domains/example.net.env", "DOMAIN=example.net\n");
        site::tests::private(&directory, "domains/example.org.env", "DOMAIN=example.org\n");
        let config = directory.config("DOMAIN=example.com\n");
        let mut home = Home::from(config.clone());
        home.select(Some("example.com".into()));
        let mut app = App::new(&egui::Context::default(), home, Workers::default(), None, Outcome::default());
        app.recheck.stop();
        std::fs::remove_file(&config).unwrap();
        app.refresh();
        assert_eq!(app.home.selected(), None);
        assert!(app.asks(Screen::Settings) && app.asks(Screen::Health));
    }

    #[test]
    fn the_domain_selected_is_followed_to_the_name_another_program_gives_it() {
        let _environment = environment();
        drop_exported_settings();
        std::env::set_var("CMAIL_CF_API", "http://127.0.0.1:9");
        let directory = TempDir::new();
        site::tests::private(&directory, "domains/example.org.env", "DOMAIN=example.org\n");
        let config = directory.config("DOMAIN=example.com\n");
        let mut home = Home::from(config.clone());
        home.select(Some("example.com".into()));
        let mut app = App::new(&egui::Context::default(), home, Workers::default(), None, Outcome::default());
        app.recheck.stop();
        std::fs::write(&config, "DOMAIN=example.net\n").unwrap();
        app.refresh();
        assert_eq!((app.home.selected(), app.shown.domain()), (Some("example.net"), "example.net"));
    }

    /// The core's questions do not all name a domain. The window has them do so for a domain with a file of its own too.
    #[test]
    fn a_question_that_names_no_domain_gets_its_name() {
        let _environment = environment();
        drop_exported_settings();
        let directory = TempDir::new();
        let config = directory.config("DOMAIN=example.com\n");
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, config.clone().into(), Workers::default(), None, Outcome::default());
        app.recheck.stop();
        let settings = settings::load(app.shown.clone()).unwrap();
        app.kept().settings.state = Some(State::Loaded(settings));
        app.change_settings(&ctx, settings::Action::Save { key: "NOTIFY_FROM", value: "alerts".into() });
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.dialog.is_empty() {
            app.finish_kept(&ctx);
            assert!(Instant::now() < deadline, "the change never asked");
            std::thread::sleep(Duration::from_millis(5));
        }
        let expected = format!("example.com: Change NOTIFY_FROM in {}?", config.display());
        assert_eq!(app.dialog[0].0.kind, Kind::Confirm(expected));
    }

    #[test]
    fn a_change_reads_again_only_the_domain_it_is_for() {
        let mut several = Several::new();
        several.read_everything();
        several.save("NOTIFY_FROM", "alerts", Answer::No);
        assert_eq!((several.unread(), several.read()), (vec![], vec![]), "a refused change reads nothing");
        several.save("NOTIFY_FROM", "alerts", Answer::Yes);
        let unread = ["health", "sending", "send as"].map(|screen| format!("{screen} of example.com"));
        assert_eq!(several.unread(), unread, "its settings were read with the change");
        assert_eq!(several.read(), ["example.com"], "the addresses");
        assert!(several.app.inboxes.unread() && several.app.domains.unread());
        several.app.load_inboxes(&several.ctx);
        several.app.load_domains(&several.ctx);
        several.settle(Answer::No);
        assert_eq!(several.read(), ["example.com"], "the inboxes and the domains");
        let Some(State::Loaded(listings)) = &several.app.addresses.state else { panic!("no addresses") };
        assert_eq!(listings.shown(None).summary(), "3 addresses in 3 domains, 3 enabled");
        let Some(State::Loaded(inboxes)) = &several.app.inboxes.state else { panic!("no inboxes") };
        assert_eq!(inboxes.summary(), "4 inboxes in 2 accounts");
        let Some(State::Loaded(overview)) = &several.app.domains.state else { panic!("no domains") };
        assert_eq!(overview.summary(), "3 domains, 0 need attention");
    }

    #[test]
    fn a_new_shared_token_reads_every_domain_that_uses_it_again() {
        let mut several = Several::new();
        several.read_everything();
        several.save("CLOUDFLARE_API_TOKEN", "another-token", Answer::Yes);
        let mut unread = vec![];
        for domain in ["example.com", "example.org"] {
            let screens = ["health", "settings", "sending", "send as"].map(|screen| format!("{screen} of {domain}"));
            unread.extend(screens.into_iter().filter(|screen| screen != "settings of example.com"));
        }
        assert_eq!(several.unread(), unread, "example.dev has a token of its own");
        assert_eq!(several.read(), ["example.com", "example.org"]);
        // The token of its own is read again for that domain only.
        several.read_everything();
        several.switch("example.dev");
        several.save("CLOUDFLARE_API_TOKEN", "another-dev-token", Answer::Yes);
        assert_eq!(several.read(), ["example.dev"]);
    }

    /// The domains are read at the same time, and the inboxes of an account only once.
    #[test]
    fn an_account_with_several_domains_is_read_once() {
        let mut several = Several::new();
        several.settle(Answer::No);
        several.requests.lock().unwrap().clear();
        several.app.load_inboxes(&several.ctx);
        several.settle(Answer::No);
        let requests = several.requests.lock().unwrap();
        let mut accounts: Vec<&String> = requests.iter().filter(|request| request.contains("/accounts/")).collect();
        accounts.sort();
        let read = |account| format!("GET /accounts/{}/email/routing/addresses?per_page=50&page=1", id(account));
        assert_eq!(accounts, [&read('b'), &read('e')]);
    }

    #[test]
    fn the_screens_about_every_domain_wait_for_a_free_slot() {
        let mut several = Several::new();
        several.settle(Answer::No);
        let mut held = Vec::new();
        for _ in 0..runner::LOADS {
            let (release, wait) = std::sync::mpsc::channel::<()>();
            let (started, has_started) = std::sync::mpsc::channel();
            let load = Operation::load(&several.app.workers, &several.ctx, move |_| {
                started.send(()).unwrap();
                let _ = wait.recv();
                Ok(())
            });
            has_started.recv_timeout(Duration::from_secs(10)).unwrap();
            held.push((release, load));
        }
        several.read();
        several.app.addresses.clear();
        several.app.load(&several.ctx);
        several.app.load_inboxes(&several.ctx);
        several.app.load_domains(&several.ctx);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(several.read(), Vec::<&str>::new(), "four loads are running");
        drop(held);
        several.settle(Answer::No);
        assert_eq!(several.read(), ["example.com", "example.org", "example.dev"]);
    }

    #[test]
    fn addresses_that_cannot_be_read_say_what_the_token_needs() {
        let refused = json!({"success": false, "errors": [{"code": 10000, "message": "Authentication error"}]});
        let _environment = environment();
        drop_exported_settings();
        let routes = HashMap::from([(format!("GET /zones/{ZONE}"), vec![Reply::Status(403, refused)])]);
        std::env::set_var("CMAIL_CF_API", serving(routes).0);
        let directory = TempDir::new();
        let config =
            directory.config(&format!("DOMAIN=example.com\nCLOUDFLARE_API_TOKEN=synthetic-token\nCF_ZONE_ID={ZONE}\n"));
        let mut app = App::new(&egui::Context::default(), config.into(), Workers::default(), None, Outcome::default());
        settle_addresses(&mut app);
        let Some(State::Failed(error)) = &app.addresses.state else { panic!("the addresses loaded") };
        let lines: Vec<&str> = error.lines().collect();
        assert_eq!(lines.len(), 2, "{error}");
        assert!(lines[0].starts_with("Cloudflare API error: GET /zones/"), "{error}");
        assert_eq!(lines[1], "Warning: check Zone Resources includes example.com; grant Zone > Zone > Read");
    }

    /// Enable sending can save a token of the domain's own. Its screen has read the plan again by itself.
    #[test]
    fn a_token_that_enable_sending_saves_is_shown_on_the_other_screens() {
        let mut several = Several::new();
        several.read_everything();
        let store = several.env.with_file_name("domains.json");
        let site = several.site("example.com");
        let enable = Operation::start(&several.app.workers, &several.ctx, move |run| {
            let mut saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
            saved["domains"]["example.com"]["sending_token"] = "dev".into();
            std::fs::write(&store, saved.to_string()).unwrap();
            run.info("synthetic outcome");
            Ok(sending::plan(run, &site, sending::CHOICES[0].dmarc))
        });
        several.app.kept().sending.enable_with(enable);
        several.settle(Answer::No);
        let unread = ["health", "settings", "send as"].map(|screen| format!("{screen} of example.com"));
        assert_eq!(several.unread(), unread);
        assert_eq!(several.read(), ["example.com"]);
        assert_eq!(several.app.kept().sending.outcome().map(|lines| lines[0].as_str()), Some("synthetic outcome"));
    }

    #[test]
    fn a_changed_address_reads_its_domain_again_and_a_new_inbox_every_domain_of_the_account() {
        let mut several = Several::new();
        several.read_everything();
        let asked = several.forward("example.org", "new@example.net");
        assert_eq!(asked, ["Change where hello@example.org forwards?"]);
        assert_eq!(several.read(), ["example.org"]);
        let unread = ["health", "settings", "sending", "send as"].map(|screen| format!("{screen} of example.org"));
        assert_eq!(several.unread(), unread, "the change can have saved DEST_EMAIL");

        several.read_everything();
        let asked = several.forward("example.org", "ghost@example.io");
        let register = "Register ghost@example.io and send Cloudflare's verification email to it?";
        assert_eq!(asked, [format!("example.org: {register}")]);
        assert_eq!(several.read(), ["example.com", "example.org"], "both show the inboxes of the account");
        assert!(several.unread().iter().all(|screen| screen.ends_with("example.org")), "{:?}", several.unread());

        // example.com is still being read when the inbox is registered: that read can be from before it.
        let (never, wait) = std::sync::mpsc::channel::<()>();
        let old = Operation::start(&several.app.workers, &several.ctx, move |_| {
            let _ = wait.recv();
            cmail::error::die("the old read was used")
        });
        let com = several.site("example.com");
        several.app.addresses.forget(&com);
        several.app.addresses.state = Some(State::Loading);
        several.app.addresses.running.push((com, old));
        several.forward("example.org", "ghost@example.io");
        assert_eq!(several.read(), ["example.com", "example.org"]);
        assert!(matches!(several.app.addresses.state, Some(State::Loaded(_))));
        drop(never);
    }

    /// A change can end while a screen about every domain is still being read for the others.
    #[test]
    fn a_domain_changed_during_a_load_is_read_by_the_next_one() {
        let mut several = Several::new();
        several.settle(Answer::No);
        several.app.load_settings(&several.ctx);
        several.settle(Answer::No);
        let (com, org) = (several.site("example.com"), several.site("example.org"));
        let (release, wait) = std::sync::mpsc::channel::<()>();
        several.app.load_inboxes(&several.ctx);
        let slow = several.app.inboxes.running.iter().position(|(site, _)| *site == org).unwrap();
        let (_, load) = several.app.inboxes.running.remove(slow);
        let load = Operation::start(&several.app.workers, &several.ctx, move |_| {
            wait.recv().unwrap();
            match runner::tests::next(&load) {
                Message::Done(read, _) => read,
                Message::Ask(_) => panic!("a load asked something"),
            }
        });
        several.app.inboxes.running.push((org, load));
        several
            .app
            .change_settings(&several.ctx, settings::Action::Save { key: "NOTIFY_FROM", value: "alerts".into() });
        let deadline = Instant::now() + Duration::from_secs(10);
        while several.app.kept[&com].changing.is_some() {
            eframe::App::logic(&mut several.app, &several.ctx, &mut eframe::Frame::_new_kittest());
            if let Some((question, _)) = several.app.dialog.pop_front() {
                question.answer(Answer::Yes);
            }
            assert!(Instant::now() < deadline, "the change never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
        release.send(()).unwrap();
        several.settle(Answer::No);
        assert!(several.app.inboxes.unread(), "a screen without example.com");
        several.app.load_inboxes(&several.ctx);
        several.settle(Answer::No);
        let Some(State::Loaded(inboxes)) = &several.app.inboxes.state else { panic!("no inboxes") };
        assert_eq!(inboxes.accounts[0].domains, ["example.com", "example.org"]);
    }

    #[test]
    fn a_row_that_the_recheck_reads_replaces_the_one_on_screen_and_stays() {
        let mut several = Several::new();
        several.read_everything();
        let zones = |several: &Several| {
            let Some(State::Loaded(overview)) = &several.app.domains.state else { panic!("no domains") };
            overview.rows.iter().map(Row::zone_text).collect::<Vec<_>>()
        };
        let Some(State::Loaded(overview)) = &several.app.domains.state else { panic!("no domains") };
        let pending = Row { zone: domains::Lookup::Found("pending".into()), ..overview.rows[0].clone() };
        several.app.domains.merge(&[pending]);
        assert_eq!(zones(&several), ["pending", "active", "active"]);
        several.app.recheck.due();
        let deadline = Instant::now() + Duration::from_secs(10);
        while zones(&several)[0] == "pending" {
            several.app.recheck_domains(&several.ctx);
            assert!(!several.app.domains.busy(), "the screen does not load again");
            assert!(Instant::now() < deadline, "the row never changed");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Another domain that is read again leaves it as it is.
        several.app.domains.forget(&several.site("example.org"));
        several.app.load_domains(&several.ctx);
        several.settle(Answer::No);
        assert_eq!(zones(&several), ["active", "active", "active"]);
    }

    #[test]
    fn an_import_is_about_no_domain_on_screen_and_reads_only_the_new_one() {
        let mut several = Several::new();
        several.read_everything();
        let text = format!("DOMAIN=example.net\nCLOUDFLARE_API_TOKEN=shared-token\nCF_ZONE_ID={}\n", id('f'));
        let source = site::tests::private(&several._directory, "old.env", &text);
        several.app.change_settings(&several.ctx, settings::Action::Import(vec![source]));
        let asked = several.settle(Answer::Yes);
        assert_eq!(asked.len(), 1);
        assert!(asked[0].starts_with("Add the settings in these files to "), "{asked:?}");
        assert_eq!((several.unread(), several.read()), (vec![], vec![]), "the other domains are as they were");
        let Some(State::Loaded(listings)) = &several.app.addresses.state else { panic!("no addresses") };
        let every = listings.shown(None);
        assert_eq!(every.summary(), "3 addresses in 3 domains, 3 enabled, 1 domain not loaded", "it has no zone here");
        assert!(every.sections.iter().any(|section| section.name == "example.net" && section.listing().is_none()));
    }

    #[test]
    fn the_first_domain_is_shown_with_the_outcome_of_the_import_that_added_it() {
        let _environment = environment();
        drop_exported_settings();
        let directory = TempDir::new();
        let env = site::tests::split(&directory, "", &json!({"version": 1, "domains": {}}));
        let source = site::tests::private(&directory, "old.env", "DOMAIN=example.net\n");
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, env.into(), Workers::default(), None, Outcome::default());
        app.recheck.stop();
        assert_eq!(app.shown.domain(), "");
        app.kept().settings.state = Some(State::Loaded(settings::load(app.shown.clone()).unwrap()));
        app.change_settings(&ctx, settings::Action::Import(vec![source]));
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.kept.values().any(|kept| kept.changing.is_some()) {
            app.finish_kept(&ctx);
            if let Some((question, _)) = app.dialog.pop_front() {
                question.answer(Answer::Yes);
            }
            assert!(Instant::now() < deadline, "the import never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(app.shown.domain(), "example.net");
        let Some(State::Loaded(settings)) = &app.kept().settings.state else { panic!("the settings are not there") };
        assert!(settings.changed() && settings.import && settings.site.domain() == "example.net");
    }

    /// Without a file of its own the app starts with no domain. An import adds files beside it, and not that file.
    #[test]
    fn the_outcome_of_a_first_import_without_an_app_file_stays_on_screen() {
        let _environment = environment();
        drop_exported_settings();
        std::env::set_var("CMAIL_CF_API", "http://127.0.0.1:9");
        for names in [&["example.org"][..], &["example.org", "example.net"]] {
            let directory = TempDir::new();
            let private = |name: &&str| {
                site::tests::private(
                    &directory,
                    &format!("{name}.old"),
                    &format!("DOMAIN={name}\nNOTIFY_FROM=alerts\n"),
                )
            };
            let sources = names.iter().map(private).collect();
            let config = directory.0.join("cmail.env");
            let ctx = egui::Context::default();
            let mut app = App::new(&ctx, config.clone().into(), Workers::default(), None, Outcome::default());
            app.recheck.stop();
            app.kept().settings.state = Some(State::Loaded(settings::load(app.shown.clone()).unwrap()));
            app.change_settings(&ctx, settings::Action::Import(sources));
            let deadline = Instant::now() + Duration::from_secs(10);
            while app.kept.values().any(|kept| kept.changing.is_some()) {
                app.finish_kept(&ctx);
                if let Some((question, _)) = app.dialog.pop_front() {
                    question.answer(Answer::Yes);
                }
                assert!(Instant::now() < deadline, "the import never ended");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(!config.exists());
            let first = names.iter().min().unwrap(); // the files are listed by name
            assert_eq!(app.home.selected(), Some(*first));
            app.screen = Screen::Settings;
            assert!(!app.asks(Screen::Settings) && !app.unread(), "nothing replaces the outcome");
            let Some(State::Loaded(settings)) = &app.kept().settings.state else { panic!("no settings") };
            assert!(settings.changed() && settings.import && settings.site.domain() == *first);
            assert!(settings.rows.iter().any(|row| row.key == "NOTIFY_FROM" && row.shown == "alerts"));
        }
    }

    /// The table loads other domains again after the change, and the dialog over it must not offer the old inbox.
    #[test]
    fn after_a_change_the_dialog_has_the_new_inbox_picked_while_other_domains_load() {
        let mut several = Several::new();
        several.settle(Answer::No);
        // example.com was read before new@example.net was verified in the account it shares with example.org.
        let com = several.site("example.com");
        let mut listing = several.app.addresses.parts()[&com].clone().unwrap();
        listing.inboxes = vec![("new@example.net".into(), false), ("owner@example.net".into(), true)];
        several.app.addresses.put(com, Ok(listing));
        several.app.load(&several.ctx);
        let Several { app, _directory, _environment, .. } = several;
        let mut window = theme::harness().build_ui_state(
            |ui, app: &mut App| {
                let mut frame = eframe::Frame::_new_kittest();
                eframe::App::logic(app, ui.ctx(), &mut frame);
                eframe::App::ui(app, ui, &mut frame);
            },
            app,
        );
        window.set_size(egui::vec2(1040.0, 680.0));
        let until = |window: &mut Harness<'_, App>, done: &dyn Fn(&App) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done(window.state()) {
                assert!(Instant::now() < deadline, "the change neither asked nor ended");
                window.step();
                std::thread::sleep(Duration::from_millis(5));
            }
            window.run_steps(3);
        };
        window.run_steps(3);
        for button in ["hello@example.org", "new@example.net", addresses::CHANGE] {
            window.get_by_label(button).click();
            window.run_steps(3);
        }
        until(&mut window, &|app| !app.dialog.is_empty());
        window.get_by_label("Yes").click();
        window.step();
        until(&mut window, &|app| !app.panel.busy() && !app.addresses.busy());
        let picked = window.get_by_label("new@example.net (now)").accesskit_node().toggled();
        assert_eq!(picked, Some(egui::accesskit::Toggled::True));
        assert!(
            window.get_by_label(addresses::CHANGE).accesskit_node().is_disabled(),
            "one press would undo the change"
        );
    }

    /// Which of [`DOMAINS`] have their address on screen.
    fn on_screen(window: &Harness<'_, App>) -> Vec<&'static str> {
        let is_shown = |domain: &str| window.query_all_by_label(&format!("hello@{domain}")).count() > 0;
        DOMAINS.into_iter().map(|(domain, ..)| domain).filter(|domain| is_shown(domain)).collect()
    }

    fn select(window: &mut Harness<'_, App>, domain: Option<&str>) {
        window.state_mut().select(domain.map(str::to_string));
        window.run_steps(3);
    }

    #[test]
    fn all_domains_shows_every_section_and_a_selected_one_only_its_own() {
        let several = Several::new();
        let requests = Arc::clone(&several.requests);
        let (mut window, _directory, _environment) = several.window(1040.0);
        shown_screen(&mut window);
        let every = DOMAINS.map(|(domain, ..)| domain);
        window.get_by_label("3 addresses in 3 domains, 3 enabled");
        for domain in every {
            let heading = window.get_by_role_and_label(Role::Heading, domain);
            assert_eq!(heading.accesskit_node().level(), Some(2));
        }
        assert_eq!(on_screen(&window), every);
        requests.lock().unwrap().clear();
        for domain in every {
            select(&mut window, Some(domain));
            // It looks as the only domain does.
            assert_eq!(on_screen(&window), [domain]);
            assert_eq!(window.get_by_role_and_label(Role::Heading, domain).accesskit_node().level(), Some(1));
            for text in ["1 address, 1 enabled", "catch-all", "Reload"] {
                window.get_by_label(text);
            }
            window.get_by_role_and_label(Role::Table, "Addresses");
        }
        assert_eq!(*requests.lock().unwrap(), Vec::<String>::new(), "each one had been read");
        window.get_by_label("Reload").click();
        shown_screen(&mut window);
        assert_eq!(on_screen(&window), ["example.dev"]);
        assert_eq!(zones_read(&requests.lock().unwrap()), ["example.dev"], "Reload is for what is on screen");
        select(&mut window, None);
        assert_eq!(on_screen(&window), every);
    }

    /// The Inboxes screen of `several`, once it has loaded.
    fn inboxes_window(mut several: Several) -> (Harness<'static, App>, TempDir, Environment) {
        several.settle(Answer::No);
        several.app.screen = Screen::Inboxes;
        let (mut window, directory, environment) = several.window(1040.0);
        shown_screen(&mut window);
        (window, directory, environment)
    }

    #[test]
    fn the_inboxes_screen_follows_the_selector() {
        let several = Several::new();
        let requests = Arc::clone(&several.requests);
        let (mut window, _directory, _environment) = inboxes_window(several);
        let account = |id: char| format!("Cloudflare account {}", self::id(id));
        let has = |window: &Harness<'_, App>, text: &str| window.query_all_by_label(text).count() > 0;
        let all = |window: &Harness<'_, App>| {
            window.get_by_label("4 inboxes in 2 accounts");
            assert!(has(window, &account('b')) && has(window, &account('e')));
            assert_eq!(row_of(window, "hello@example.com, hello@example.org")[0], "owner@example.net");
            assert_eq!(window.query_all_by_label("no address").count(), 2);
        };
        all(&window);
        requests.lock().unwrap().clear();
        // Only the scroll area is another one for each domain, so a screen reader stays in the table.
        let table = |window: &Harness<'_, App>| {
            let name = format!("Inboxes of {}", account('b'));
            window.get_by_role_and_label(Role::Table, &name).accesskit_node().id()
        };
        let before = table(&window);
        for (domain, _, its) in DOMAINS {
            select(&mut window, Some(domain));
            if its == 'b' {
                assert_eq!(table(&window), before, "{domain}");
            }
            window.get_by_role_and_label(Role::Heading, "Inboxes");
            window.get_by_label("2 inboxes in 1 account");
            assert_eq!(['b', 'e'].map(|id| has(&window, &account(id))), ['b', 'e'].map(|id| id == its), "{domain}");
            assert_eq!(row_of(&window, "owner@example.net")[2], format!("hello@{domain}"));
            assert_eq!(row_of(&window, "new@example.net")[2], format!("no address of {domain}"));
        }
        assert_eq!(*requests.lock().unwrap(), Vec::<String>::new(), "each one had been read");
        // Reload is for the account on screen: any of its tokens can be the one that lists the inboxes.
        for (domain, read) in
            [("example.dev", vec!["example.dev"]), ("example.org", vec!["example.com", "example.org"])]
        {
            select(&mut window, Some(domain));
            window.get_by_label("Reload").click();
            window.step();
            shown_screen(&mut window);
            window.get_by_label("2 inboxes in 1 account");
            assert_eq!(zones_read(&std::mem::take(&mut *requests.lock().unwrap())), read);
        }
        select(&mut window, None);
        all(&window);
    }

    #[test]
    fn a_selected_domain_without_inboxes_to_show_says_why() {
        let several = Several::new();
        let tokens = std::fs::read_to_string(&several.env).unwrap();
        std::fs::write(&several.env, tokens.replace("CLOUDFLARE_API_TOKEN__DEV=dev-token\n", "")).unwrap();
        let (env, requests) = (several.env.clone(), Arc::clone(&several.requests));
        let (mut window, _directory, _environment) = inboxes_window(several);
        window.get_by_label("2 inboxes in 1 account, 1 domain not loaded");
        select(&mut window, Some("example.dev"));
        window.get_by_role_and_label(Role::Heading, "Could not load inboxes");
        window.get_by_label_contains("CLOUDFLARE_API_TOKEN__DEV");
        window.get_by_label("Reload");
        select(&mut window, Some("example.com"));
        window.get_by_label("2 inboxes in 1 account");
        assert_eq!(
            window.query_all_by_label_contains("CLOUDFLARE_API_TOKEN__DEV").count(),
            0,
            "it is another domain's"
        );

        // One that another program has added is read once it is selected.
        let store = env.with_file_name("domains.json");
        let mut saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
        saved["domains"]["example.net"] = json!({"destination": "owner@example.net", "zone_id": id('f')});
        std::fs::write(&store, saved.to_string()).unwrap();
        window.state_mut().refresh(); // as another screen does when it loads
        requests.lock().unwrap().clear();
        select(&mut window, Some("example.net"));
        shown_screen(&mut window);
        window.get_by_role_and_label(Role::Heading, "Could not load inboxes"); // it has no zone here
        window.get_by_label_contains("example.net: ");
        assert_eq!(zones_read(&requests.lock().unwrap()), Vec::<&str>::new(), "the others are as they were");
    }

    #[test]
    fn a_domain_that_fails_says_why_in_its_section_and_the_others_still_work() {
        let mut several = Several::new();
        several.settle(Answer::No);
        let tokens = std::fs::read_to_string(&several.env).unwrap();
        std::fs::write(&several.env, tokens.replace("CLOUDFLARE_API_TOKEN__DEV=dev-token\n", "")).unwrap();
        several.app.addresses.clear();
        several.app.load(&several.ctx);
        let (mut window, _directory, _environment) = several.window(1040.0);
        shown_screen(&mut window);
        window.get_by_label("2 addresses in 2 domains, 2 enabled, 1 domain not loaded");
        assert_eq!(on_screen(&window), ["example.com", "example.org"]);
        let reason = window.get_by_label_contains("CLOUDFLARE_API_TOKEN__DEV").rect();
        let heading = window.get_by_role_and_label(Role::Heading, "example.dev").rect();
        assert!(reason.top() >= heading.bottom() && reason.top() < heading.bottom() + 20.0, "{heading:?} {reason:?}");
        // Another domain is changed as ever.
        change(&mut window, "hello@example.org", "new@example.net");
        window.get_by_label_contains("hello@example.org now forwards to new@example.net");
        window.get_by_label("Close").click();
        window.run_steps(3);
        window.get_by_label_contains("CLOUDFLARE_API_TOKEN__DEV");
        // By itself, the failed domain is the whole screen.
        select(&mut window, Some("example.dev"));
        window.get_by_role_and_label(Role::Heading, "Could not load addresses");
        window.get_by_label_contains("CLOUDFLARE_API_TOKEN__DEV");
        window.get_by_label("Reload");
        assert_eq!(on_screen(&window), Vec::<&str>::new());
    }

    /// The page once kept its place when another domain was selected or another screen shown, so a long list opened
    /// partway down.
    #[test]
    fn a_domain_and_a_screen_open_at_the_top_and_keep_the_focus_and_their_own_place() {
        let mut several = Several::new();
        several.settle(Answer::No);
        for domain in ["example.com", "example.org"] {
            let site = several.site(domain);
            let mut listing = several.app.addresses.parts()[&site].clone().unwrap();
            let row = |n| list::Row { address: format!("a{n}@{domain}"), target: "drop".into(), enabled: true };
            listing.rows.extend((0..60).map(row));
            several.app.addresses.put(site, Ok(listing));
        }
        several.app.load(&several.ctx);
        several.app.load_inboxes(&several.ctx);
        several.settle(Answer::No);
        let (mut window, _directory, _environment) = several.window(1040.0);
        window.set_size(egui::vec2(1056.0, 420.0));
        window.run_steps(3);
        let top = |window: &Harness<'_, App>, label: &str| window.get_by_label(label).rect().top();
        select(&mut window, Some("example.org"));
        let start = top(&window, "hello@example.org");
        select(&mut window, Some("example.com"));
        assert_eq!(top(&window, "hello@example.com"), start);
        // The selector is not in the page, so it keeps the keyboard focus.
        window.get_by_role_and_label(Role::ComboBox, selector::NAME).focus();
        window.run_steps(3);
        let ids = |window: &Harness<'_, App>| {
            let heading = window.get_by_role_and_label(Role::Heading, window.state().home.selected().unwrap());
            let status = window.get_by_label("61 addresses, 61 enabled");
            [heading, status, window.get_by_label("Reload")].map(|node| node.accesskit_node().id())
        };
        let before = ids(&window);
        window.key_press(egui::Key::End);
        window.run_steps(3);
        let end = top(&window, "hello@example.com");
        assert!(end < start - 1000.0, "End did not scroll: {end}");

        select(&mut window, Some("example.org"));
        assert_eq!(top(&window, "hello@example.org"), start, "it opens partway down");
        assert!(window.get_by_role_and_label(Role::ComboBox, selector::NAME).is_focused());
        assert_eq!(ids(&window), before, "a screen reader would take them for new ones");
        select(&mut window, Some("example.com"));
        assert_eq!(top(&window, "hello@example.com"), end, "it was left there");

        window.state_mut().screen = Screen::Inboxes;
        window.set_size(egui::vec2(1056.0, 160.0)); // the inboxes do not fit
        window.run_steps(3);
        let (reload, first) = (window.get_by_label("Reload"), window.get_by_label_contains("Cloudflare keeps inboxes"));
        assert!(first.rect().top() > reload.rect().bottom(), "the inboxes open partway down: {:?}", first.rect());
    }

    /// Forward `address` to the listed `inbox` in the window, and answer yes.
    fn change(window: &mut Harness<'_, App>, address: &str, inbox: &str) {
        for button in [address, inbox, addresses::CHANGE] {
            window.get_by_label(button).click();
            window.run_steps(3);
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while window.state().panel.busy() || window.state().addresses.busy() {
            assert_eq!(on_screen(window).first(), Some(&"example.com"), "the other sections stay");
            if !window.state().dialog.is_empty() {
                window.run_steps(3);
                window.get_by_label(&format!("Change where {address} forwards?"));
                window.get_by_label("Yes").click();
            }
            assert!(Instant::now() < deadline, "the change neither asked nor ended");
            window.step();
            std::thread::sleep(Duration::from_millis(5));
        }
        window.run_steps(3);
    }

    #[test]
    fn a_change_is_made_on_the_domain_of_its_address_and_reads_only_that_one_again() {
        let several = Several::new();
        let requests = Arc::clone(&several.requests);
        let (mut window, _directory, _environment) = several.window(1040.0);
        shown_screen(&mut window);
        requests.lock().unwrap().clear();
        // Every domain has a hello@.
        window.get_by_label("hello@example.org").click();
        window.run_steps(3);
        window.get_by_role_and_label(Role::Heading, "Forward hello@example.org to");
        window.get_by_label("Close").click();
        window.run_steps(3);
        change(&mut window, "hello@example.org", "new@example.net");
        let requests = requests.lock().unwrap();
        let writes: Vec<_> = requests.iter().filter(|request| !request.starts_with("GET ")).collect();
        assert_eq!(writes, [&format!("PUT /zones/{}/email/routing/rules/r1", id('c'))]);
        assert_eq!(zones_read(&requests), ["example.org"]);
        let target = |domain: &str| row_of(&window, &format!("hello@{domain}"))[1].clone();
        let (old, new) = ("owner@example.net (verified)", "new@example.net (verified)");
        assert_eq!(DOMAINS.map(|(domain, ..)| target(domain)), [old, new, old]);
    }

    /// Read the addresses of `domain` again; the load ends once the sender says so.
    fn read_slowly(app: &mut App, ctx: &egui::Context, domain: &str) -> std::sync::mpsc::Sender<()> {
        let site = app.home.site_of(domain);
        app.addresses.forget(&site);
        app.load(ctx);
        let (_, load) = app.addresses.running.pop().expect("the domain is read again");
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let slow = Operation::start(&app.workers, ctx, move |_| {
            wait.recv().unwrap();
            match runner::tests::next(&load) {
                Message::Done(read, _) => read,
                Message::Ask(_) => panic!("a load asked something"),
            }
        });
        app.addresses.running.push((site, slow));
        release
    }

    #[test]
    fn the_sections_that_have_loaded_can_be_used_while_another_one_loads() {
        let mut several = Several::new();
        several.settle(Answer::No);
        let release = read_slowly(&mut several.app, &several.ctx, "example.org");
        // Reload was pressed from the keyboard.
        several.app.refocus = true;
        let (mut window, _directory, _environment) = several.window(1040.0);
        assert_eq!(on_screen(&window), ["example.com", "example.dev"]);
        for text in ["Loading addresses…", "Loading…"] {
            window.get_by_label(text);
        }
        window.get_by_role_and_label(Role::Heading, "example.org");
        assert_eq!(window.query_all_by_label("Reload").count(), 0, "not before every section has loaded");
        // The one selected has loaded, so its screen is complete.
        select(&mut window, Some("example.com"));
        window.get_by_label("1 address, 1 enabled");
        window.get_by_label("Reload");
        assert!(!window.state().busy());
        select(&mut window, Some("example.org"));
        assert_eq!((on_screen(&window), window.query_all_by_label("Reload").count()), (vec![], 0));
        select(&mut window, None);
        window.state_mut().refocus = true;
        // The user goes on in a section below the one that is loading, and stays there when it ends.
        window.get_by_label("hello@example.dev").focus();
        window.run_steps(3);
        release.send(()).unwrap();
        shown_screen(&mut window);
        assert_eq!(on_screen(&window).len(), 3);
        window.get_by_label("Reload");
        assert!(window.get_by_label("hello@example.dev").is_focused(), "the focus moved when the load ended");
    }

    #[test]
    fn the_row_of_a_closed_dialog_takes_no_focus_from_another_one_when_it_comes_back() {
        for goes_on in [true, false] {
            let mut several = Several::new();
            several.settle(Answer::No);
            let ctx = several.ctx.clone();
            let (mut window, _directory, _environment) = several.window(1040.0);
            window.get_by_label("hello@example.com").focus();
            window.run_steps(3);
            window.key_press(egui::Key::Enter);
            window.run_steps(3);
            window.get_by_label("Forward hello@example.com to");
            // As after a registration, the domain is read again while its dialog is open.
            let release = read_slowly(window.state_mut(), &ctx, "example.com");
            window.run_steps(3);
            window.key_press(egui::Key::Escape);
            window.run_steps(3);
            assert_eq!(on_screen(&window), ["example.org", "example.dev"]);
            if goes_on {
                window.get_by_label("hello@example.dev").focus();
                window.run_steps(3);
            }
            release.send(()).unwrap();
            shown_screen(&mut window);
            let focused = if goes_on { "hello@example.dev" } else { "hello@example.com" };
            assert!(window.get_by_label(focused).is_focused(), "{focused} must have the focus");
        }
    }

    #[test]
    fn a_load_that_stops_fails_in_its_section_only() {
        let mut several = Several::new();
        several.settle(Answer::No);
        let org = several.site("example.org");
        several.app.addresses.forget(&org);
        several.app.load(&several.ctx);
        let load = &mut several.app.addresses.running[0].1;
        *load = Operation::start(&several.app.workers, &several.ctx, |_| cmail::error::die("the load stopped"));
        let (mut window, _directory, _environment) = several.window(1040.0);
        shown_screen(&mut window);
        assert_eq!(on_screen(&window), ["example.com", "example.dev"]);
        window.get_by_label("Could not load: the load stopped");
        window.get_by_label("2 addresses in 2 domains, 2 enabled, 1 domain not loaded");
        // Reload reads it again.
        select(&mut window, Some("example.org"));
        window.get_by_label("example.org: the load stopped");
        window.get_by_label("Reload").click();
        shown_screen(&mut window);
        assert_eq!(on_screen(&window), ["example.org"]);
    }

    /// The selector offers only names that are domains, and the only one is then selected by itself.
    #[test]
    fn a_record_without_a_valid_name_has_a_section_beside_the_only_domain() {
        let mut several = Several::new();
        let store = several.env.with_file_name("domains.json");
        let mut saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
        let domains = saved["domains"].as_object_mut().unwrap();
        domains.remove("example.dev");
        let record = domains.remove("example.org").unwrap();
        domains.insert("example,org".into(), record);
        std::fs::write(&store, saved.to_string()).unwrap();
        several.app.addresses.clear();
        several.app.load(&several.ctx);
        assert_eq!(several.app.home.selected(), Some("example.com"));
        let (mut window, _directory, _environment) = several.window(1040.0);
        shown_screen(&mut window);
        assert_eq!(on_screen(&window), ["example.com"]);
        window.get_by_role_and_label(Role::Heading, "example,org");
        window.get_by_label("1 address in 1 domain, 1 enabled, 1 domain not loaded");
    }

    /// Run frames of a --screenshot run until it ends, or for `frames`; what it prints, once it has.
    fn screenshot_run(several: &mut Several, frames: usize) -> Option<Result<String, String>> {
        for _ in 0..frames {
            let mut frame = eframe::Frame::_new_kittest();
            let mut output = several.ctx.run_ui(egui::RawInput::default(), |ui| {
                eframe::App::logic(&mut several.app, ui, &mut frame);
                eframe::App::ui(&mut several.app, ui, &mut frame);
            });
            output.textures_delta.clear();
            if let Some(callback) = requested_screenshot(&output) {
                callback.complete(Arc::new(egui::ColorImage::new([8, 8], vec![egui::Color32::WHITE; 64])));
                return several.app.outcome.lock().unwrap().take();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }

    #[test]
    fn a_screenshot_run_waits_for_every_domain_and_fails_when_none_loaded() {
        let mut several = Several::new();
        several.settle(Answer::No);
        several.app.screenshot = Some(several._directory.0.join("window.png"));
        several.app.select(Some("example.com".into()));
        let release = read_slowly(&mut several.app, &several.ctx.clone(), "example.org");
        assert_eq!(screenshot_run(&mut several, 20), None, "example.org is still being read");
        release.send(()).unwrap();
        let printed = screenshot_run(&mut several, 2000).expect("the run never ended");
        assert_eq!(printed, Ok("3 addresses in 3 domains, 3 enabled".into()));

        std::fs::write(&several.env, "").unwrap();
        several.app.addresses.clear();
        several.app.load(&several.ctx);
        several.app.select(None);
        several.app.screenshot = Some(several._directory.0.join("window.png"));
        let error = screenshot_run(&mut several, 2000).expect("the run never ended").unwrap_err();
        assert!(DOMAINS.iter().all(|(domain, ..)| error.contains(&format!("{domain}: "))), "{error}");
    }

    #[test]
    fn a_domain_that_another_program_added_is_read_when_it_is_selected() {
        let mut several = Several::new();
        several.read_everything();
        let store = several.env.with_file_name("domains.json");
        let mut saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
        saved["domains"]["example.net"] = json!({"destination": "owner@example.net", "zone_id": id('f')});
        std::fs::write(&store, saved.to_string()).unwrap();
        several.app.refresh(); // as another screen does when it loads
        let requests = Arc::clone(&several.requests);
        let (mut window, _directory, _environment) = several.window(1040.0);
        select(&mut window, Some("example.net"));
        shown_screen(&mut window);
        assert_eq!(on_screen(&window), Vec::<&str>::new());
        window.get_by_role_and_label(Role::Heading, "Could not load addresses"); // it has no zone here
        window.get_by_label_contains("example.net: ");
        assert_eq!(zones_read(&requests.lock().unwrap()), Vec::<&str>::new(), "the others are as they were");
        select(&mut window, None);
        window.get_by_label("3 addresses in 3 domains, 3 enabled, 1 domain not loaded");
    }

    /// The page once scrolled under the pressed button, and the text that passed below it was selected.
    #[test]
    fn a_click_in_a_field_cut_off_by_the_window_selects_nothing() {
        let _environment = environment();
        drop_exported_settings();
        let directory = TempDir::new();
        let config = directory.config("DOMAIN=example.com\n");
        let mut app = App::new(&egui::Context::default(), config.into(), Workers::default(), None, Outcome::default());
        app.recheck.stop();
        app.screen = Screen::Settings;
        let mut window = app_window(app, egui::vec2(1040.0, 1400.0));
        shown_screen(&mut window);
        let field = |window: &Harness<'_, App>| window.get_by_role(Role::MultilineTextInput).rect();
        let text = "/tmp/one.env\n/tmp/two.env\n/tmp/three.env";
        window.get_by_role(Role::MultilineTextInput).focus();
        window.run_steps(3);
        window.get_by_role(Role::MultilineTextInput).type_text(text);
        window.run_steps(3);
        window.key_press(egui::Key::Escape);
        window.run_steps(3);
        assert!(!window.get_by_role(Role::MultilineTextInput).is_focused());
        // Only its first line is above the edge of the page, 24 points above that of the window.
        let height = field(&window).top() + 22.0 + 24.0;
        window.set_size(egui::vec2(1056.0, height + 8.0));
        window.run_steps(3);
        let before = field(&window);
        assert!(before.top() < height - 24.0 && before.bottom() > height - 24.0, "{before:?} in {height}");
        let pos = before.left_top() + egui::vec2(60.0, 10.0);
        let press = |pressed| {
            let (button, modifiers) = (egui::PointerButton::Primary, egui::Modifiers::NONE);
            egui::Event::PointerButton { pos, button, pressed, modifiers }
        };
        window.event(egui::Event::PointerMoved(pos));
        window.run_steps(2);
        window.event(press(true));
        window.run_steps(5);
        assert!(window.get_by_role(Role::MultilineTextInput).is_focused());
        assert_eq!(field(&window), before, "the page moved while the button was down");
        window.event(press(false));
        window.run_steps(5);
        window.event(egui::Event::Text("x".into()));
        window.run_steps(3);
        let value = window.get_by_role(Role::MultilineTextInput).accesskit_node().value().unwrap_or_default();
        assert_eq!(value.replace('x', ""), text, "the key replaced something");
        assert_eq!(value.len(), text.len() + 1);
    }

    #[test]
    fn a_setup_reads_its_domain_again_and_those_of_the_account_that_miss_its_inbox() {
        let mut several = Several::new();
        several.read_everything();
        setup::tests::finished_setup(&mut several.app.setup, "example.org");
        several.app.after_setup(&several.ctx);
        several.app.recheck.stop();
        several.settle(Answer::No);
        assert_eq!(several.read(), ["example.org"]);
        several.read_everything();
        // Its inbox is one that example.com, in the same account, does not list as verified.
        let store = several.env.with_file_name("domains.json");
        let mut saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
        saved["domains"]["example.org"]["destination"] = "ghost@example.io".into();
        std::fs::write(&store, saved.to_string()).unwrap();
        several.app.after_setup(&several.ctx);
        several.app.recheck.stop();
        several.settle(Answer::No);
        assert_eq!(several.read(), ["example.com", "example.org"]);
        // The account of a domain that was not there before is not known: it can be that of any domain.
        several.read_everything();
        let site = several.site("example.org");
        several.app.addresses.forget(&site);
        several.app.after_setup(&several.ctx);
        several.app.recheck.stop();
        several.settle(Answer::No);
        assert_eq!(several.read(), ["example.com", "example.org", "example.dev"]);
    }

    #[test]
    fn a_setup_that_stops_before_it_saves_anything_reads_no_domain_again() {
        let mut several = Several::new();
        several.read_everything();
        let site = several.site("example.net");
        let overrides = config::Overrides {
            domain: Some("example.net".into()),
            destination: Some("ghost@example.net".into()), // setup refuses an inbox on the domain itself
            addresses: Some("hello".into()),
            token: Some("typed-token".into()),
            ..Default::default()
        };
        let request = setup::Request { site: site.clone(), overrides, may_start: false };
        several.app.setup.prefill("example.net", false);
        several.app.setup.start(&several.app.workers, &several.ctx, setup::Action::Run(request));
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut asked = 0;
        while !several.app.setup.finished(&mut several.app.dialog) {
            if let Some((question, _)) = several.app.dialog.pop_front() {
                question.answer(Answer::Yes);
                asked += 1;
            }
            assert!(Instant::now() < deadline, "the setup never stopped");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!((asked, several.app.setup.domain()), (1, "example.net"));
        assert_eq!(site.config().unwrap().get("DEST_EMAIL"), "", "nothing was saved");
        several.app.after_setup(&several.ctx);
        several.app.recheck.stop();
        several.settle(Answer::No);
        assert_eq!((several.unread(), several.read()), (vec![], vec![]), "the other domains are as they were");
    }

    #[test]
    fn what_is_typed_for_one_domain_is_not_carried_to_another() {
        let mut several = Several::new();
        several.read_everything();
        several.app.screen = Screen::Settings;
        let (com, org) = (several.site("example.com"), several.site("example.org"));
        let Several { app, _directory, _environment, .. } = several;
        let mut window =
            theme::harness().build_ui_state(|ui, app: &mut App| app.ui(ui, &mut eframe::Frame::_new_kittest()), app);
        window.set_size(egui::vec2(1040.0, 1400.0));
        window.run();
        let field = |window: &Harness<'_, App>| {
            let field = window.get_by_label_contains("New value of NOTIFY_FROM");
            assert_eq!(field.accesskit_node().role(), Role::TextInput);
            field.accesskit_node().value().unwrap_or_default()
        };
        let undo = |window: &mut Harness<'_, App>| {
            window.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
            window.run();
        };
        let type_in = |window: &mut Harness<'_, App>, label: &str, text: &str| {
            window.get_by_role_and_label(Role::TextInput, label).focus();
            window.run();
            window.get_by_role_and_label(Role::TextInput, label).type_text(text);
            // Past egui's one second without a change, so undo goes back to it.
            window.run_steps(8);
        };
        window.get_by_label("Change NOTIFY_FROM").click();
        window.run();
        window
            .get_by_role_and_label(Role::TextInput, &label_of(&window, "New value of NOTIFY_FROM"))
            .type_text("for-com");
        window.run_steps(8);
        assert_eq!(field(&window), "for-com");
        // The field of the other domain opens empty, and undo in it brings nothing back.
        window.state_mut().select(Some("example.org".into()));
        window.run();
        assert_eq!(window.query_all_by_label_contains("New value of").count(), 0, "nothing is being changed there");
        window.get_by_label("Change NOTIFY_FROM").click();
        window.run();
        undo(&mut window);
        assert_eq!(field(&window), "");
        window.state_mut().select(Some("example.com".into()));
        window.run();
        assert_eq!(field(&window), "for-com", "it is still there for its own domain");

        window.state_mut().screen = Screen::Sending;
        window.run();
        type_in(&mut window, "Subject", " for com");
        window.state_mut().select(Some("example.org".into()));
        window.run();
        window.get_by_role_and_label(Role::TextInput, "Subject").focus();
        window.run();
        undo(&mut window);
        let subject = |window: &Harness<'_, App>, site| window.state().kept[site].sending.subject().to_string();
        assert_eq!(
            (subject(&window, &com), subject(&window, &org)),
            ("cmail test for com".into(), "cmail test".into())
        );
    }

    /// The whole label that starts with `start`.
    fn label_of(window: &Harness<'_, App>, start: &str) -> String {
        window.get_by_label_contains(start).accesskit_node().label().unwrap_or_default().to_string()
    }

    #[test]
    fn a_new_domain_in_the_apps_own_file_keeps_the_outcome_on_screen() {
        let _environment = environment();
        drop_exported_settings();
        let directory = TempDir::new();
        let config = directory.config("DOMAIN=example.com\nNOTIFY_FROM=alerts\n");
        site::tests::private(&directory, "domains/example.org.env", "DOMAIN=example.org\n");
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, config.into(), Workers::default(), None, Outcome::default());
        app.recheck.stop();
        let setups = |app: &mut App| {
            app.load_domains(&ctx);
            let deadline = Instant::now() + Duration::from_secs(10);
            while app.domains.busy() {
                app.domains.finished();
                assert!(Instant::now() < deadline, "the domains never loaded");
                std::thread::sleep(Duration::from_millis(5));
            }
            let Some(State::Loaded(overview)) = &app.domains.state else { panic!("no domains") };
            overview.rows.iter().map(|row| format!("{}: {}", row.name(), row.setup.as_str())).collect::<Vec<_>>()
        };
        assert_eq!(setups(&mut app), ["example.com (default): incomplete", "example.org: incomplete"]);
        app.kept().settings.state = Some(State::Loaded(settings::load(app.shown.clone()).unwrap()));
        app.change_settings(&ctx, settings::Action::Save { key: "DOMAIN", value: "example.org".into() });
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.kept.values().any(|kept| kept.changing.is_some()) {
            app.finish_kept(&ctx);
            if let Some((question, _)) = app.dialog.pop_front() {
                question.answer(Answer::Yes);
            }
            assert!(Instant::now() < deadline, "the change never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(app.shown.domain(), "example.org");
        let shown = app.shown.clone();
        let Some(State::Loaded(settings)) = &app.kept().settings.state else { panic!("the settings are not there") };
        assert_eq!((&settings.site, settings.changed()), (&shown, true), "a further change is for the new domain");
        // The change made the other file one that is not used, without a change to that file.
        assert_eq!(setups(&mut app), ["example.org (default): incomplete", "example.org: unused"]);
    }

    #[test]
    fn checks_that_ran_online_are_not_shown_for_another_domain_once_offline_is_on() {
        let mut several = Several::new();
        several.read_everything();
        several.app.offline.on = false;
        several.app.load_health(&several.ctx);
        assert!(several.app.kept[&several.site("example.org")].health.unread(), "they ran offline");
        several.settle(Answer::No);
        let Some(State::Loaded(health)) = &several.app.kept().health.state else { panic!("no checks") };
        assert!(!health.offline);
    }
}
