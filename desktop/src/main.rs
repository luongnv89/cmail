//! cmail's desktop app: for now, the addresses of every configured domain, as `cmail list` reports them,
//! the inboxes of every configured domain by Cloudflare account, an overview of every configured
//! domain, the checks of `cmail doctor`, the settings, which it changes as `cmail config set`
//! does, setup of a domain, as `cmail setup` does it, Cloudflare Email Sending, which it enables
//! and tests as `cmail sending enable` and `cmail notify` do, and the steps of `cmail send-as` as a
//! checklist.
//!
//! It links the cmail core and uses only its configuration files: [`site`] says which domain a screen is for and where
//! the settings of that domain are. Every core operation runs through [`runner`], whose dialogs show what a change
//! does and ask first.

mod addresses;
mod domains;
mod godaddy;
mod health;
mod inboxes;
mod list;
#[cfg(test)]
mod parity;
mod recheck;
mod runner;
mod send_as;
mod sending;
mod settings;
mod setup;
mod site;
mod startup;
mod theme;

use cmail::config;
use domains::Overview;
use eframe::egui;
use egui::accesskit::{Live, Role};
use health::Health;
use inboxes::Inboxes;
use list::Listings;
use runner::{Answer, Kind, Message, Operation, Question, Workers};
use settings::Settings;
use site::{Home, Site};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const USAGE: &str = "Usage: cmail-app [--config FILE] [--screenshot FILE [--screen NAME]]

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
    /// What the app was opened on, with every configured domain. [`App::site`] is the one that the screens for one
    /// domain show.
    home: Home,
    header: Header,
    screen: Screen,
    state: State<Listings>,
    /// The load in progress, if any.
    loading: Option<Operation<Listings>>,
    /// None until the Inboxes screen is first shown.
    inboxes: Option<State<Inboxes>>,
    loading_inboxes: Option<Operation<Inboxes>>,
    /// Changing where an address forwards, in a dialog on the Addresses screen.
    panel: addresses::Panel,
    /// None until the Domains screen is first shown.
    domains: Option<State<Overview>>,
    loading_domains: Option<Operation<Overview>>,
    /// None until the Health screen is first shown.
    health: Option<State<Health>>,
    loading_health: Option<Operation<Health>>,
    /// The Health screen leaves out the checks that ask Cloudflare and GoDaddy.
    offline: health::Offline,
    /// None until the Settings screen is first shown.
    settings: Option<State<Settings>>,
    /// Loading the settings, or a change to them, which loads them again when it ends.
    loading_settings: Option<Operation<Settings>>,
    /// What has been typed on the Settings screen.
    form: settings::Form,
    /// The Setup screen's form and the setup in progress.
    setup: setup::Wizard,
    /// The Sending screen: its plan, what has been typed into it, and what it is doing.
    sending: sending::Page,
    /// None until the Send as screen is first shown.
    send_as: Option<State<cmail::send_as::Guide>>,
    loading_send_as: Option<Operation<cmail::send_as::Guide>>,
    /// The steps ticked on the Send as screen.
    ticks: send_as::Ticks,
    /// Pending domains read again in the background, and the banner of those that became active.
    recheck: recheck::Recheck,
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
            home,
            screen: Screen::Addresses,
            state: State::Loading,
            loading: None,
            inboxes: None,
            loading_inboxes: None,
            panel: addresses::Panel::default(),
            domains: None,
            loading_domains: None,
            health: None,
            loading_health: None,
            offline: health::Offline::default(),
            settings: None,
            loading_settings: None,
            form: settings::Form::default(),
            setup: setup::Wizard::default(),
            sending: sending::Page::default(),
            send_as: None,
            loading_send_as: None,
            ticks: send_as::Ticks::default(),
            recheck: recheck::Recheck::new(),
            dialog: Dialogs::new(),
            workers,
            screenshot,
            outcome,
            refocus: false,
        };
        app.load(ctx);
        app
    }

    /// The domain that the screens for one domain show: the default one. An error when there is none to choose.
    fn site(&self) -> cmail::error::Result<Site> {
        self.home.site()
    }

    /// Load in the background, so the window stays responsive while Cloudflare answers.
    fn load(&mut self, ctx: &egui::Context) {
        let home = self.home.clone();
        self.header = Header::read(&home);
        self.state = State::Loading;
        self.loading = Some(Operation::start(&self.workers, ctx, move |run| list::load(run, &home)));
    }

    fn load_inboxes(&mut self, ctx: &egui::Context) {
        let home = self.home.clone();
        self.header = Header::read(&home);
        self.inboxes = Some(State::Loading);
        self.loading_inboxes = Some(Operation::start(&self.workers, ctx, move |run| inboxes::load(run, &home)));
    }

    fn load_domains(&mut self, ctx: &egui::Context) {
        let home = self.home.clone();
        self.header = Header::read(&home);
        self.domains = Some(State::Loading);
        self.loading_domains = Some(Operation::start(&self.workers, ctx, move |run| domains::load(run, &home)));
    }

    fn load_health(&mut self, ctx: &egui::Context) {
        let (site, offline) = (self.site(), self.offline.on);
        self.header = Header::read(&self.home);
        self.health = Some(State::Loading);
        self.loading_health = Some(Operation::start(&self.workers, ctx, move |run| health::load(run, &site?, offline)));
    }

    fn load_settings(&mut self, ctx: &egui::Context) {
        let site = self.home.site_if_any();
        self.header = Header::read(&self.home);
        self.settings = Some(State::Loading);
        self.loading_settings = Some(Operation::start(&self.workers, ctx, move |_| settings::load(site)));
    }

    fn load_send_as(&mut self, ctx: &egui::Context) {
        let site = self.site();
        self.header = Header::read(&self.home);
        self.send_as = Some(State::Loading);
        self.loading_send_as = Some(Operation::start(&self.workers, ctx, move |_| send_as::load(&site?)));
    }

    /// Start the change the Settings screen asked for. It asks first, and the screen keeps showing
    /// the settings until it ends. A setting is saved for the domain whose settings are on screen.
    fn change_settings(&mut self, ctx: &egui::Context, action: settings::Action) {
        let Some(State::Loaded(settings)) = &self.settings else { return };
        let (site, home) = (settings.site.clone(), self.home.clone());
        self.loading_settings = Some(match action {
            settings::Action::Save { key, value } => {
                Operation::start(&self.workers, ctx, move |run| settings::save(run, site, key, value))
            }
            settings::Action::Import(sources) => {
                Operation::start(&self.workers, ctx, move |run| settings::import(run, &home, sources))
            }
        });
    }

    /// Setup changed a file and Cloudflare: the addresses load again now, the other screens when
    /// next shown. A load in progress is left to end. A domain whose setup finished no longer needs
    /// the banner's notice telling the user to continue its setup, and its activation is not
    /// announced again.
    fn after_setup(&mut self, ctx: &egui::Context) {
        if self.loading.is_none() && !self.panel.busy() {
            self.load(ctx);
        }
        self.header = Header::read(&self.home);
        if self.loading_settings.is_none() {
            self.settings = None;
        }
        if self.loading_inboxes.is_none() {
            self.inboxes = None;
        }
        if self.loading_domains.is_none() {
            self.domains = None;
        }
        if self.loading_health.is_none() {
            self.health = None;
        }
        if self.loading_send_as.is_none() {
            self.send_as = None; // its steps name the settings
        }
        self.sending.forget_plan();
        // A domain set up here was announced by the setup itself: the banner drops its notice and
        // does not announce its activation again.
        if let Some(domain) = self.setup.finished_domain() {
            self.recheck.setup_finished(domain);
        }
        self.recheck.due();
    }

    /// The Addresses panel's change, once one has ended.
    fn panel_change(&mut self, ctx: &egui::Context) {
        let ended = self.panel.finished(&mut self.dialog);
        if let addresses::Ended::Change { listings, changed } = ended {
            self.after_change(ctx, listings, changed);
        }
    }

    /// A change from the Addresses panel ended: the addresses read again after it replace the
    /// table; when it wrote something but no addresses came back — a registration waits for its
    /// verification email, or the reload after a made change failed — the addresses load again
    /// now. The inboxes are read again when their screen is next shown. A load in progress is
    /// left to end.
    fn after_change(&mut self, ctx: &egui::Context, listings: Option<Listings>, changed: bool) {
        if let Some(listings) = listings {
            self.state = State::Loaded(listings);
        } else if changed && self.loading.is_none() {
            self.load(ctx);
        }
        if changed && self.loading_inboxes.is_none() {
            self.inboxes = None;
        }
    }

    /// Read pending domains again when due, whichever screen is shown; a Domains screen that has loaded
    /// shows what was read.
    fn recheck_domains(&mut self, ctx: &egui::Context) {
        let overview = match &mut self.domains {
            Some(State::Loaded(overview)) => Some(overview),
            _ => None,
        };
        self.recheck.update(&self.workers, ctx, &self.home, overview);
    }

    /// Whether the screen on show is loading.
    fn busy(&self) -> bool {
        match self.screen {
            Screen::Addresses => self.loading.is_some() || self.panel.busy(),
            Screen::Inboxes => self.loading_inboxes.is_some(),
            Screen::Domains => self.loading_domains.is_some(),
            Screen::Health => self.loading_health.is_some(),
            Screen::Settings => self.loading_settings.is_some(),
            Screen::Setup => self.setup.busy(),
            Screen::Sending => self.sending.busy(),
            Screen::SendAs => self.loading_send_as.is_some(),
        }
    }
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
        let summary = match &self.state {
            State::Loading => return,
            State::Loaded(listings) => Ok(listings.summary()),
            State::Failed(error) => Err(error.clone()),
        };
        let shown = match self.screen {
            Screen::Addresses | Screen::Setup => true,
            Screen::Inboxes => self.inboxes.is_some(),
            Screen::Domains => self.domains.is_some(),
            Screen::Health => self.health.is_some(),
            Screen::Settings => self.settings.is_some(),
            Screen::Sending => !self.sending.unread(),
            Screen::SendAs => self.send_as.is_some(),
        };
        if !shown || self.busy() {
            return;
        }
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
        if let Some(answer) = finished(&mut self.loading_inboxes, &mut self.dialog) {
            self.inboxes = Some(answer.map_or_else(State::Failed, State::Loaded));
        }
        self.panel_change(ctx);
        if let Some(answer) = finished(&mut self.loading_domains, &mut self.dialog) {
            self.domains = Some(answer.map_or_else(State::Failed, State::Loaded));
        }
        if let Some(answer) = finished(&mut self.loading_health, &mut self.dialog) {
            self.health = Some(answer.map_or_else(State::Failed, State::Loaded));
        }
        if self.setup.finished(&mut self.dialog) {
            self.after_setup(ctx);
        }
        self.sending.finished(&mut self.dialog);
        self.recheck_domains(ctx);
        if let Some(answer) = finished(&mut self.loading_settings, &mut self.dialog) {
            self.header = Header::read(&self.home);
            if let Ok(settings) = &answer {
                self.form.finished(settings);
            }
            if answer.as_ref().is_ok_and(Settings::changed) && self.loading_health.is_none() {
                self.health = None; // checked again when next shown
            }
            if answer.as_ref().is_ok_and(Settings::changed) && self.loading_send_as.is_none() {
                self.send_as = None; // its steps name the settings
            }
            if answer.as_ref().is_ok_and(Settings::changed) {
                // Read again when next shown; what is being read now is for the old settings.
                self.sending.forget_plan();
                (self.inboxes, self.loading_inboxes) = (None, None);
                (self.domains, self.loading_domains) = (None, None);
                if !self.panel.busy() {
                    self.load(ctx); // a change in progress loads them itself
                }
            }
            self.settings = Some(answer.map_or_else(State::Failed, State::Loaded));
        }
        if let Some(answer) = finished(&mut self.loading_send_as, &mut self.dialog) {
            self.send_as = Some(answer.map_or_else(State::Failed, State::Loaded));
        }
        if let Some(answer) = finished(&mut self.loading, &mut self.dialog) {
            self.state = answer.map_or_else(State::Failed, State::Loaded);
        }
        self.take_screenshot(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let waiting = match self.screen {
            Screen::Addresses => self.loading.as_ref().and_then(Operation::waiting), // a change says it in its dialog
            Screen::Inboxes => self.loading_inboxes.as_ref().and_then(Operation::waiting),
            Screen::Domains => self.loading_domains.as_ref().and_then(Operation::waiting),
            Screen::Health => self.loading_health.as_ref().and_then(Operation::waiting),
            Screen::Settings => self.loading_settings.as_ref().and_then(Operation::waiting),
            Screen::Setup => None, // shown beside its own Cancel setup
            Screen::Sending => self.sending.waiting(),
            Screen::SendAs => self.loading_send_as.as_ref().and_then(Operation::waiting),
        };
        let mut screen = self.screen;
        let mut change = None;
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
                egui::ScrollArea::vertical()
                    .id_salt("navigation")
                    .show(ui, |ui| sidebar(ui, &mut screen, &self.header));
            });
        let mut margin = egui::Margin::symmetric(if narrow { 20 } else { 32 }, 24);
        if waiting.is_some() {
            // The screen scrolls in all the height it gets, so the line and the button below it, two rows
            // of 26 points, need room of their own to stay in the window.
            margin.bottom += 2 * 26;
        }
        let page = egui::Frame::NONE.fill(theme::SURFACE).inner_margin(margin);
        let (reload, stop) = egui::CentralPanel::default()
            .frame(page)
            .show(ui, |ui| {
                recheck::banner(ui, &mut self.recheck, &mut screen, &mut self.setup);
                let refocus = &mut self.refocus;
                let reload = match screen {
                    Screen::Addresses => {
                        let (reload, change) = addresses::screen(ui, &self.state, refocus, &mut self.panel);
                        if let Some(change) = change {
                            self.panel.start(&self.workers, ui.ctx(), &self.home, change);
                        }
                        reload
                    }
                    Screen::Inboxes => inboxes_view(ui, self.inboxes.as_ref().unwrap_or(&State::Loading), refocus),
                    Screen::Domains => domains_view(ui, self.domains.as_ref().unwrap_or(&State::Loading), refocus),
                    Screen::Health => {
                        let state = self.health.as_ref().unwrap_or(&State::Loading);
                        health_view(ui, state, refocus, &mut self.offline)
                    }
                    Screen::Settings => {
                        let state = self.settings.as_ref().unwrap_or(&State::Loading);
                        let (reload, asked) = settings_view(ui, state, refocus, &mut self.form);
                        change = asked;
                        reload
                    }
                    Screen::Setup => {
                        if let Some(action) = setup::view(ui, &mut self.setup, &self.home) {
                            self.setup.start(&self.workers, ui.ctx(), action);
                        }
                        false // nothing to reload
                    }
                    Screen::Sending => self.sending.view(ui, refocus, &self.workers),
                    Screen::SendAs => {
                        let state = self.send_as.as_ref().unwrap_or(&State::Loading);
                        send_as_view(ui, state, refocus, &mut self.ticks)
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
            match self.screen {
                Screen::Addresses => self.loading.iter().for_each(Operation::stop_waiting),
                Screen::Inboxes => self.loading_inboxes.iter().for_each(Operation::stop_waiting),
                Screen::Domains => self.loading_domains.iter().for_each(Operation::stop_waiting),
                Screen::Health => self.loading_health.iter().for_each(Operation::stop_waiting),
                Screen::Settings => self.loading_settings.iter().for_each(Operation::stop_waiting),
                Screen::Setup => self.setup.stop_waiting(),
                Screen::Sending => self.sending.stop_waiting(),
                Screen::SendAs => self.loading_send_as.iter().for_each(Operation::stop_waiting),
            }
        }
        self.screen = screen;
        if screen == Screen::Inboxes && self.inboxes.is_none() {
            self.load_inboxes(ui.ctx());
        } else if screen == Screen::Domains && self.domains.is_none() {
            self.load_domains(ui.ctx());
        } else if screen == Screen::Health && self.health.is_none() {
            self.load_health(ui.ctx());
        } else if screen == Screen::Settings && self.settings.is_none() {
            self.load_settings(ui.ctx());
        } else if screen == Screen::Sending && self.sending.unread() {
            self.sending.load(&self.workers, ui.ctx(), self.site(), false);
        } else if screen == Screen::SendAs && self.send_as.is_none() {
            self.load_send_as(ui.ctx());
        } else if reload && !self.busy() {
            match screen {
                Screen::Addresses => self.load(ui.ctx()),
                Screen::Inboxes => self.load_inboxes(ui.ctx()),
                Screen::Domains => self.load_domains(ui.ctx()),
                Screen::Health => self.load_health(ui.ctx()),
                Screen::Settings => self.load_settings(ui.ctx()),
                Screen::Setup => {}
                Screen::Sending => self.sending.load(&self.workers, ui.ctx(), self.site(), false),
                Screen::SendAs => self.load_send_as(ui.ctx()),
            }
        }
        // One change at a time: a settings change waits for the load in progress to end.
        if let Some(action) = change.filter(|_| self.loading_settings.is_none()) {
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
        self.loading = None;
        self.loading_inboxes = None;
        self.panel = addresses::Panel::default();
        self.loading_domains = None;
        self.loading_health = None;
        self.loading_settings = None;
        self.setup = setup::Wizard::default();
        self.sending = sending::Page::default();
        self.loading_send_as = None;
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
    /// A file that cannot be read sets no token; the load then says why.
    fn read(home: &Home) -> Header {
        let saved = home.site_if_any().config().ok();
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

/// The column on the left of every screen: the logo and the app's name, the screens, then the
/// version, the file the app reads and which tokens it sets, never their values.
fn sidebar(ui: &mut egui::Ui, screen: &mut Screen, header: &Header) {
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
}

/// Choose a screen, from four groups by task. Addresses comes first and is shown at start.
fn switcher(ui: &mut egui::Ui, screen: &mut Screen) {
    // The group names differ from every screen's, so each screen's name finds one button.
    let groups: [(&str, [(Screen, &str); 2]); 4] = [
        ("Receive mail", [(Screen::Addresses, "Addresses"), (Screen::Inboxes, "Inboxes")]),
        ("Your domains", [(Screen::Domains, "Domains"), (Screen::Setup, "Setup")]),
        ("Send mail", [(Screen::Sending, "Sending"), (Screen::SendAs, "Send as")]),
        ("This app", [(Screen::Health, "Health"), (Screen::Settings, "Settings")]),
    ];
    for (index, (group, screens)) in groups.into_iter().enumerate() {
        if index > 0 {
            ui.add_space(theme::GAP);
        }
        ui.label(egui::RichText::new(group).small().color(theme::MUTED));
        ui.spacing_mut().item_spacing.y = 0.0;
        for (value, name) in screens {
            if nav_item(ui, *screen == value, name).clicked() {
                *screen = value;
            }
        }
        ui.spacing_mut().item_spacing.y = theme::GAP;
    }
}

/// One screen in the sidebar. The screen shown is in 600 weight with a green bar beside it: the
/// weight carries the state, the bar repeats it. Hover underlines the name; keyboard focus
/// draws the 2 px ring every control has.
fn nav_item(ui: &mut egui::Ui, selected: bool, name: &str) -> egui::Response {
    let font = if selected { theme::semibold(13.0) } else { egui::FontId::proportional(13.0) };
    let galley = ui.painter().layout_no_wrap(name.to_owned(), font, theme::TEXT);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 26.0), egui::Sense::click());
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

/// Draw the addresses; true when the user asked to reload. A click on an address opens it in `panel`.
fn view(ui: &mut egui::Ui, state: &State<Listings>, refocus: &mut bool, panel: &mut addresses::Panel) -> bool {
    let words = Words { loading: (TITLE, "Loading addresses…"), failed: "Could not load addresses" };
    screen(
        ui,
        state,
        refocus,
        words,
        |listings| (listings.title(), listings.summary()),
        |ui, listings| {
            page(ui, |ui| {
                let hint = if listings.addresses().next().is_some() {
                    "Choose an address to change where it forwards. The catch-all is not changed here."
                } else {
                    "No rule names a single address, so there is nothing to change here."
                };
                ui.label(egui::RichText::new(hint).color(theme::MUTED));
                ui.add_space(theme::GAP);
                table(ui, listings, panel);
                not_loaded(ui, &listings.skipped);
                scroll_with_keys(ui);
            });
        },
    )
}

/// Draw the Inboxes screen; true when the user asked to reload.
fn inboxes_view(ui: &mut egui::Ui, state: &State<Inboxes>, refocus: &mut bool) -> bool {
    let words = Words { loading: ("Inboxes", "Loading inboxes…"), failed: "Could not load inboxes" };
    screen(
        ui,
        state,
        refocus,
        words,
        |loaded| ("Inboxes".into(), loaded.summary()),
        |ui, loaded| {
            page(ui, |ui| {
                inboxes::view(ui, loaded);
                scroll_with_keys(ui);
            });
        },
    )
}

/// Draw the Health screen; true when the user asked to run the checks again, also by turning
/// offline mode on or off.
fn health_view(ui: &mut egui::Ui, state: &State<Health>, refocus: &mut bool, offline: &mut health::Offline) -> bool {
    let words = Words { loading: ("Health", "Running the checks…"), failed: "Could not run the checks" };
    let mut turned = false;
    let reload = screen(
        ui,
        state,
        refocus,
        words,
        |loaded| ("Health".into(), loaded.summary()),
        |ui, loaded| {
            page(ui, |ui| {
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
        refocus,
        words,
        |loaded| ("Settings".into(), loaded.summary()),
        |ui, loaded| {
            page(ui, |ui| {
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
    let notice = |ui: &mut egui::Ui| {
        ui.label(theme::strong(send_as::NOTICE));
        ui.add_space(8.0);
    };
    let reload = screen(
        ui,
        state,
        refocus,
        words,
        |loaded| ("Send as".into(), send_as::summary(loaded)),
        |ui, loaded| {
            page(ui, |ui| {
                notice(ui);
                send_as::view(ui, loaded, ticks);
                scroll_with_keys(ui);
            });
        },
    );
    if !matches!(state, State::Loaded(_)) {
        notice(ui);
    }
    reload
}

/// Draw the Domains screen; true when the user asked to reload.
fn domains_view(ui: &mut egui::Ui, state: &State<Overview>, refocus: &mut bool) -> bool {
    let words = Words { loading: ("Domains", "Loading domains…"), failed: "Could not load domains" };
    screen(
        ui,
        state,
        refocus,
        words,
        |loaded| ("Domains".into(), loaded.summary()),
        |ui, loaded| {
            page(ui, |ui| {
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
/// reload pressed from the keyboard and gives the focus back when Reload returns.
fn screen<T>(
    ui: &mut egui::Ui,
    state: &State<T>,
    refocus: &mut bool,
    words: Words,
    title: impl FnOnce(&T) -> (String, String),
    body: impl FnOnce(&mut egui::Ui, &T),
) -> bool {
    let (heading, status) = match state {
        State::Loading => (words.loading.0.to_owned(), words.loading.1.to_owned()),
        State::Failed(message) => (words.failed.to_owned(), message.clone()),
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
        if !matches!(state, State::Loading) {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| reload = Some(ui.button("Reload")));
        }
    });
    rule(ui);
    if let State::Loaded(loaded) = state {
        body(ui, loaded);
    }
    let Some(reload) = reload else { return false };
    if std::mem::take(refocus) {
        reload.request_focus();
    }
    keep_side_arrows(&reload);
    let clicked = reload.clicked();
    *refocus = clicked && reload.has_focus();
    clicked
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
/// narrower, so its scrollbar is at the right edge and not on the content.
fn page(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) -> egui::Rect {
    // The area cuts off what is drawn outside it, such as the ring of a focused field: it starts a little
    // before the content, which stays in line with the heading, and ends a little after it.
    const REACH: i8 = 4;
    let screen = ui.available_rect_before_wrap();
    let room = screen.with_min_x(screen.left() - f32::from(REACH));
    let area = egui::ScrollArea::both().auto_shrink([false, true]).content_margin(egui::Margin::symmetric(REACH, 0));
    // Not a scope: that would widen the screen, and move what is drawn below the area out of line.
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(room));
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
    let (clip, all) = (ui.clip_rect(), ui.min_rect().height());
    let (page, side) = (clip.height() * 0.8, clip.width() * 0.8);
    let keys = [
        (egui::Key::PageUp, egui::vec2(0.0, page)),
        (egui::Key::PageDown, egui::vec2(0.0, -page)),
        (egui::Key::Home, egui::vec2(0.0, all)),
        (egui::Key::End, egui::vec2(0.0, -all)),
        (egui::Key::ArrowLeft, egui::vec2(side, 0.0)),
        (egui::Key::ArrowRight, egui::vec2(-side, 0.0)),
    ];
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

/// The rows of the Addresses table: each domain's addresses, then its catch-all, configured or not. With
/// several domains, a row that names no address names its domain instead, as the Inboxes screen does.
fn address_rows(listings: &Listings) -> Vec<AddressRow<'_>> {
    let status = |row: &list::Row| if row.enabled { "enabled" } else { "disabled" };
    let mut rows = Vec::new();
    for listing in &listings.domains {
        let of_domain = |text: &str| match listings.only() {
            Some(_) => text.to_string(),
            None => format!("{text} of {}", listing.domain),
        };
        for row in &listing.rows {
            let known = listing.addresses.iter().find(|known| known.address.eq_ignore_ascii_case(&row.address));
            rows.push(AddressRow {
                name: if known.is_some() { row.address.clone() } else { of_domain(&row.address) },
                target: &row.target,
                status: status(row),
                opens: known.map(|known| (listing, known)),
            });
        }
        let (name, target, status) = match &listing.catch_all {
            Some(row) => (of_domain(&row.address), row.target.as_str(), status(row)),
            None => (of_domain("catch-all"), "", "not configured"),
        };
        rows.push(AddressRow { name, target, status, opens: None });
    }
    rows
}

/// The Addresses table; a click on the row of an address opens it in `panel`.
fn table(ui: &mut egui::Ui, listings: &Listings, panel: &mut addresses::Panel) {
    let rows = address_rows(listings);
    // Grid cells do not wrap; destinations get the width the other columns leave, so Status stays in view.
    let wrapped = |ui: &egui::Ui, text: &str, width: f32| {
        egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Wrap), width, egui::TextStyle::Body)
    };
    let width = |text: &str| wrapped(ui, text, f32::INFINITY).size().x;
    // Addresses are set in Plex Mono, so they are measured in it too.
    let addresses = rows.iter().map(|row| theme::width(ui, theme::mono(&row.name))).fold(0.0, f32::max);
    let targets = rows.iter().map(|row| width(row.target)).fold(0.0, f32::max);
    let room = ui.available_width() - width("not configured") - 2.0 * 24.0;
    let (address_width, target_width) = theme::columns(room, addresses, targets);
    // What the columns leave goes between them, so the table fills a wide window; not so much that a row is
    // hard to follow.
    let gap = 24.0 + ((room - addresses - targets) / 2.0).clamp(0.0, 120.0);
    egui::Grid::new("addresses").num_columns(3).spacing([gap, 8.0]).show(ui, |ui| {
        ui.ctx().accesskit_node_builder(ui.unique_id(), |node| {
            node.set_role(Role::Table);
            node.set_label("Addresses");
            node.set_row_count(rows.len() + 1); // the title row too
            node.set_column_count(3);
        });
        let titles = ["Address", "Forwards to", "Status"].map(|title| crate::theme::strong(title).into());
        table_row(ui, 0, Role::ColumnHeader, titles);
        for (index, row) in rows.into_iter().enumerate() {
            let target = wrapped(ui, row.target, target_width).into();
            let address = theme::wrapped(ui, theme::mono(&row.name), address_width).into();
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
    draw_row(ui, index, role, cells.map(egui::Label::new));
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
    let (bounds, button) = draw_row(ui, index, Role::Cell, cells);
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

/// Draw the cells of a row and the line under them: where they are, and the first one.
fn draw_row<const N: usize>(
    ui: &mut egui::Ui,
    index: usize,
    role: Role,
    cells: [egui::Label; N],
) -> (egui::Rect, egui::Response) {
    // Takes no space: the row's node only groups the cells drawn into the grid below.
    let row = ui.new_child(egui::UiBuilder::new().accessibility_role(Role::Row)).unique_id();
    let (mut bounds, mut first) = (egui::Rect::NOTHING, None);
    for (column, label) in cells.into_iter().enumerate() {
        let cell = egui::UiBuilder::new().accessibility_role(role).accessibility_parent(row);
        let cell = ui.scope_builder(cell, |ui| ui.add(label));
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
    let opened = Home::new(args.config);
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
    /// turns, and leave no exported setting behind and PATH and XDG_CONFIG_HOME as they were.
    pub fn environment() -> Environment {
        static ENVIRONMENT: Mutex<()> = Mutex::new(());
        let guard = ENVIRONMENT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let kept = ["PATH", "XDG_CONFIG_HOME"].map(|name| (name, std::env::var_os(name)));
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
            view(ui, &state, &mut false, &mut addresses::Panel::default());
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
        Listings {
            domains: vec![list::tests::parse(list::tests::SAMPLE), second],
            skipped: vec![("broken.example".into(), "DOMAIN is other.example".into())],
        }
    }

    #[test]
    fn the_addresses_of_every_domain_are_in_one_table() {
        let window = window(State::Loaded(sample_domains()));
        for text in ["8 addresses in 2 domains, 6 enabled, 1 domain not loaded", "Reload", "Not loaded"] {
            window.get_by_label(text);
        }
        window.get_by_role_and_label(Role::Heading, "Addresses");
        assert_eq!(window.query_all_by_role(Role::Table).count(), 1);
        assert_eq!(window.query_all_by_role(Role::Row).count(), 1 + 5 + 5, "the titles and each domain's rows");
        assert_eq!(
            row_of(&window, "hello@example.com"),
            ["hello@example.com", "owner@example.net (verified)", "enabled"]
        );
        assert_eq!(
            row_of(&window, "hello@example.dev"),
            ["hello@example.dev", "owner@example.net (verified)", "enabled"]
        );
        // A row that names no address says which domain it is for.
        window.get_by_label("custom matcher (odd rule) of example.com");
        assert_eq!(row_of(&window, "catch-all of example.com"), ["catch-all of example.com", "drop", "disabled"]);
        assert_eq!(row_of(&window, "catch-all of example.dev"), ["catch-all of example.dev", "", "not configured"]);
        window.get_by_label("broken.example: DOMAIN is other.example");
    }

    fn sample_inboxes() -> Inboxes {
        let inbox = |email: &str, state, used_by: &[&str]| inboxes::Inbox {
            email: email.into(),
            state,
            used_by: used_by.iter().map(|address| address.to_string()).collect(),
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
            inboxes_view(ui, &State::Loaded(sample_inboxes()), &mut false);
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
                inboxes_view(ui, &state, &mut false);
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
    fn row_of(window: &Harness<'_>, text: &str) -> Vec<String> {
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
                *area = page(ui, |ui| {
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
        let mut inboxes = theme::harness().build_ui(move |ui| inboxes::view(ui, &inboxes));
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
                *clicks += view(ui, &State::Failed("offline".into()), &mut false, &mut Default::default()) as u32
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
                if view(ui, state, refocus, &mut addresses::Panel::default()) {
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
        app.inboxes = Some(State::Failed("old".into()));
        app.domains = Some(State::Failed("old".into()));
        app.settings = Some(State::Failed("old".into()));
        app.health = Some(State::Failed("old".into()));
        // A load still in progress is left to end.
        app.loading_health = Some(Operation::start(&app.workers, &ctx, |_| cmail::error::die("still loading")));
        app.state = State::Failed("old".into());
        // The Sending plan read before setup, such as an error that points to setup.
        app.sending.load(&app.workers, &ctx, app.site(), false);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.sending.busy() {
            app.sending.finished(&mut app.dialog);
            assert!(std::time::Instant::now() < deadline, "the plan was never read");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!app.sending.unread());
        app.after_setup(&ctx);
        assert!(app.loading.is_some() && matches!(app.state, State::Failed(_)), "the load in progress goes on");
        assert!(app.header.tokens.contains(&token), "the header is read again");
        assert!(app.inboxes.is_none() && app.domains.is_none() && app.settings.is_none(), "loaded when next shown");
        assert!(matches!(app.health, Some(State::Failed(_))), "the checks in progress keep their screen");
        assert!(app.sending.unread(), "the Sending plan is read again when next shown");
        app.loading = None;
        app.after_setup(&ctx);
        assert!(app.loading.is_some() && matches!(app.state, State::Loading), "the addresses load again");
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
            app.loading = None;
            app.state = State::Loaded(sample());
            app.inboxes = Some(State::Failed("old".into()));
            app.domains = Some(State::Failed("old".into()));
            let settings =
                Settings { site: app.home.site_if_any(), rows: Vec::new(), outcome: Some(outcome), import: false };
            app.loading_settings = Some(Operation::start(&app.workers, &ctx, move |_| Ok(settings)));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while app.loading_settings.is_some() {
                app.logic(&ctx, &mut eframe::Frame::_new_kittest());
                assert!(std::time::Instant::now() < deadline, "the change never ended");
            }
            let kept = (matches!(app.state, State::Loaded(_)), app.inboxes.is_some(), app.domains.is_some());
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

    #[test]
    fn the_sidebar_says_the_version_and_which_tokens_are_set_and_never_shows_one() {
        let directory = TempDir::new();
        let token = "synthetic-token-7f3a";
        let path = directory.config(&format!("DOMAIN=example.com\nCLOUDFLARE_API_TOKEN={token}\nGDDY_PAT=\n"));
        let header = Header::read(&path.clone().into());
        let mut window = crate::theme::harness().build_ui(move |ui| sidebar(ui, &mut Screen::Addresses, &header));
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
        app.loading = None;
        app.state = State::Loaded(sample());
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
        assert!(Header::read(&home).tokens.contains(&(token_name("CLOUDFLARE_API_TOKEN"), true)));
        let settings = settings::load(home.site().unwrap()).unwrap();
        assert!(settings.rows.iter().any(|row| row.key == "CLOUDFLARE_API_TOKEN" && row.shown == "set"));
    }

    #[test]
    fn a_file_that_cannot_be_read_sets_no_token() {
        let header = Header::read(&PathBuf::from("/does/not/exist/cmail.env").into());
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
        while app.loading.is_some() {
            if let Some(answer) = finished(&mut app.loading, &mut app.dialog) {
                app.state = answer.map_or_else(State::Failed, State::Loaded);
            }
            assert!(Instant::now() < deadline, "the addresses never loaded");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Poll the inboxes load to its end, applying its answer as `logic()` does.
    fn settle_inboxes(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.loading_inboxes.is_some() {
            if let Some(answer) = finished(&mut app.loading_inboxes, &mut app.dialog) {
                app.inboxes = Some(answer.map_or_else(State::Failed, State::Loaded));
            }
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
        assert!(matches!(app.state, State::Loaded(_)), "the addresses loaded");
        app.load_inboxes(&ctx);
        settle_inboxes(&mut app);
        assert!(matches!(app.inboxes, Some(State::Loaded(_))), "the inboxes loaded");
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
        let Some(State::Loaded(before)) = &app.inboxes else { panic!("the inboxes did not load") };
        let owner = before.accounts[0].inboxes.iter().find(|inbox| inbox.email == "owner@example.net").unwrap();
        assert_eq!(owner.used_by, ["hello@example.com"]);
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
        assert!(app.inboxes.is_none(), "the inboxes must be read again when their screen is next shown");
        app.load_inboxes(&ctx);
        settle_inboxes(&mut app);
        let Some(State::Loaded(after)) = &app.inboxes else { panic!("the inboxes did not load") };
        let new = after.accounts[0].inboxes.iter().find(|inbox| inbox.email == "new@example.net").unwrap();
        assert_eq!(new.used_by, ["hello@example.com"], "the Inboxes screen shows the new forwarding");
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
        let State::Loaded(listing) = &app.state else { panic!("the addresses did not load") };
        assert_eq!(
            listing.domains[0].catch_all.as_ref().map(|row| row.target.as_str()),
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
        assert!(app.loading.is_some(), "the addresses must be read again after the registration");
        settle_addresses(&mut app);
        let State::Loaded(listing) = &app.state else { panic!("the addresses did not load") };
        assert_eq!(
            listing.domains[0].catch_all.as_ref().map(|row| row.target.as_str()),
            Some("ghost@example.io (unverified)")
        );
        // A registration refreshes the Inboxes screen too, when next opened.
        assert!(app.inboxes.is_none(), "the inboxes must be read again when their screen is next shown");
        app.load_inboxes(&ctx);
        settle_inboxes(&mut app);
        let Some(State::Loaded(inboxes)) = &app.inboxes else { panic!("the inboxes did not load") };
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
        assert!(app.loading.is_none(), "a refused change loads the addresses again");
        assert!(matches!(app.inboxes, Some(State::Loaded(_))), "a refused change invalidates the inboxes");
        let State::Loaded(listing) = &app.state else { panic!("the addresses did not load") };
        assert_eq!(listing.domains[0].rows[0].target, "owner@example.net (verified)", "the table changed");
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
        assert!(app.loading.is_some() && app.inboxes.is_none(), "both screens must be read again");
        settle_addresses(&mut app);
        let State::Loaded(listing) = &app.state else { panic!("the addresses did not load") };
        assert_eq!(listing.domains[0].rows[0].target, "new@example.net (verified)");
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
        app.state = State::Loaded(listing.into());
        app.loading = Some(Operation::start(&app.workers, &egui::Context::default(), |run| {
            run.wait("_dmarc record", Instant::now(), "missing", 600)?;
            cmail::error::die("the wait never ended")
        }));
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.loading.as_ref().and_then(Operation::waiting).is_none() {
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
            let loading = matches!(app.state, State::Loading)
                || app.send_as.is_none()
                || matches!(app.send_as, Some(State::Loading));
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
        let State::Loaded(listing) = &app.state else { panic!("the addresses did not load") };
        assert_eq!(printed, listing.summary());
        assert!(matches!(app.send_as, Some(State::Loaded(_))), "the Send as screen did not load");
        let data = std::fs::read(&png).expect("the screenshot was not saved");
        assert!(data.starts_with(b"\x89PNG") && data.len() > 100, "the saved screenshot is not a PNG");
    }

    /// The four screens that show one domain load the default one, wherever its settings are.
    #[test]
    fn the_screens_for_one_domain_show_the_default_one_in_both_layouts() {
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
            app.offline.on = true;
            app.load_health(&ctx);
            app.load_settings(&ctx);
            app.load_send_as(&ctx);
            app.sending.load(&app.workers, &ctx, app.site(), false);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while app.loading_health.is_some()
                || app.loading_settings.is_some()
                || app.loading_send_as.is_some()
                || app.sending.busy()
            {
                app.logic(&ctx, &mut eframe::Frame::_new_kittest());
                assert!(std::time::Instant::now() < deadline, "a screen never loaded");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let Some(State::Loaded(health)) = &app.health else { panic!("no checks") };
            assert!(health.checks.iter().all(|check| check.state == "pass"), "{:?}", health.checks);
            let Some(State::Loaded(settings)) = &app.settings else { panic!("no settings") };
            assert_eq!(settings.site.domain(), "example.com");
            let inbox = settings.rows.iter().find(|row| row.key == "DEST_EMAIL").unwrap();
            assert_eq!(inbox.shown, "owner@example.net");
            let Some(State::Loaded(guide)) = &app.send_as else { panic!("no guide") };
            assert_eq!((guide.address.as_str(), guide.gmail.as_str()), ("hello@example.com", "owner@example.net"));
            app.screen = Screen::Sending;
            let mut window = theme::harness()
                .build_ui_state(|ui, app: &mut App| app.ui(ui, &mut eframe::Frame::_new_kittest()), app);
            window.run_steps(3);
            window.get_by_label("Sending for example.com");
            window.get_by_label("Email Sending is enabled");
        }
    }
}
