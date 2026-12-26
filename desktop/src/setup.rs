//! The Setup screen: receiving mail for a domain at any registrar, in the nine steps of
//! `cmail setup`, without a terminal.
//!
//! Preview runs setup's read-only plan with what the form holds, the token only in memory: it
//! creates no file and sends only reads. Start asks first, then runs the nine steps through
//! [`crate::runner`], with the step and every line on screen as they come, such as the nameservers to
//! set while setup waits for Cloudflare. Cancel stops the run before its next step, or at once in a
//! wait or a GoDaddy sign-in; what earlier steps saved is kept. While a GoDaddy domain is being
//! chosen, the busy words name the choice instead of setup. A domain that has settings already is
//! continued instead: setup runs again on them, as they were saved, and skips every step that is
//! already done.
//!
//! The settings are where `cmail setup --domain` would find them or put them: in `domains.json`, in the
//! app's own file or in one beside it. As there, a fresh start at the default location creates
//! `domains.json` and `.env`. A new domain is
//! at any registrar, whose nameservers the user changes, or at GoDaddy: [`crate::godaddy`] then
//! chooses or buys it first, and setup changes its nameservers once asked. A continued domain keeps
//! the registrar it was saved with.

use crate::godaddy::{self, Account, Chosen, CHOOSE};
use crate::runner::{describe, describe_with, AppWords, Message, Operation, Workers};
use crate::site::{Home, Site};
use cmail::config::{self, Config, Overrides};
use cmail::context::Context;
use cmail::domains::State;
use cmail::error::{die, Error, Input, Part, Result, Step, Words};
use cmail::program::Program;
use cmail::setup::{self, Plan, Recovery, Setup, Stopped};
use eframe::egui;
use egui::accesskit::Live;

/// The screen's buttons.
pub const PREVIEW: &str = "Preview";
pub const START: &str = "Start setup";
pub const CONTINUE: &str = "Continue setup";
pub const CANCEL: &str = "Cancel setup";
/// The stop button while a GoDaddy domain is being chosen.
pub const CANCEL_CHOOSE: &str = "Cancel choosing the domain";
/// The registrars a new domain can be at.
pub const MANUAL: &str = "Any registrar: you change the nameservers";
pub const GODADDY: &str = "GoDaddy: the app changes the nameservers with gddy";

/// Why the form cannot be used without a token.
const TOKEN_NEEDED: &str = "Enter a Cloudflare API token; Preview and setup use it to reach your Cloudflare account.";

/// The choice of typing a token, beside the tokens saved for other domains.
pub const NEW_TOKEN: &str = "Enter a new token";

/// Why a token saved for another domain was not used.
const TOKEN_GONE: &str = "The token saved for that domain is no longer there; choose another one or enter a new token.";

/// The domain to set up, and what replaces its saved settings.
#[derive(Clone, Debug)]
pub struct Request {
    pub site: Site,
    pub overrides: Overrides,
    /// Whether it may be the first domain of a new `domains.json`: [`Home::may_start`].
    pub may_start: bool,
}

impl Request {
    /// Setup for this request, with its settings loaded; nothing is saved or sent yet.
    fn load(self) -> Result<Setup> {
        let cmail = self.site.program();
        let Request { site, mut overrides, may_start } = self;
        if site.is_split() {
            // The files have several domains. A single file tells its own, and a domain given again would clear
            // its zone.
            overrides.domain.get_or_insert_with(|| site.domain().to_string());
        }
        Ok(Setup::load(site.source().path, overrides)?.with_cmail(cmail).at_default(may_start))
    }
}

/// How the app words why setup stopped, with the file of the run in the command that creates it.
struct SetupWords(Program);

impl Words for SetupWords {
    fn step(&self, step: &Step) -> String {
        match step {
            Step::CreateSettings => format!("{} config init in a terminal", self.0),
            Step::Give(Input::Destination) => {
                "enter it in the form (for a saved domain: DEST_EMAIL on the Settings screen)".into()
            }
            _ => AppWords.step(step),
        }
    }

    fn input(&self, input: Input) -> String {
        AppWords.input(input)
    }

    fn text(&self, text: &str, next: Option<&Part>) -> String {
        AppWords.text(text, next)
    }
}

/// What the user asked for.
pub enum Action {
    Preview(Request),
    Run(Request),
    /// Choose or buy a GoDaddy domain, with the account of the app's file.
    Choose(Home),
}

/// How a run of the nine steps ended, once it began.
pub enum Ran {
    Finished(Summary),
    /// It stopped; what earlier steps saved is kept.
    Stopped(Error, Recovery),
}

/// What a finished setup set up.
#[derive(Debug)]
pub struct Summary {
    pub domain: String,
    pub destination: String,
    pub addresses: Vec<String>,
}

/// What the screen shows once an operation ended.
enum Outcome {
    Plan(Plan),
    Finished(Summary),
    Stopped {
        error: Error,
        /// The error as the screen shows it.
        message: String,
        recovery: Recovery,
    },
    /// Nothing was started or changed.
    Failed(String),
    /// The GoDaddy domain chosen, now in the form.
    Chosen(Chosen),
    /// Why no GoDaddy domain was chosen.
    NotChosen(String),
}

/// The form, the run in progress and what the last one did. It lives in the app, so switching screens
/// keeps it.
pub struct Wizard {
    /// Counts the times the form was emptied for another domain. Each time its fields get new ids, so undo does not
    /// bring back what was typed before.
    form: u64,
    domain: String,
    inbox: String,
    addresses: String,
    token: String,
    /// A new domain is at GoDaddy, not at any registrar.
    godaddy: bool,
    /// The GoDaddy domain chosen last, until setup ran. Setup uses the account it was chosen with, or asks for
    /// the choice again when the app's file has another one by then.
    chosen: Option<Chosen>,
    /// Another domain whose saved token this domain uses instead of a typed one, while it has none itself.
    /// The token is read again when Preview or Start is pressed, and never shown or kept in the form.
    reuse: Option<String>,
    /// The domain of the app's file was put in the form when the screen was first shown.
    filled: bool,
    running: Option<Operation<Outcome>>,
    /// The operation in progress, for the busy block's words; None once it ended.
    running_kind: Option<Running>,
    /// The domain of the operation started last: the form may hold another one by the time its result is read.
    started: String,
    /// The lines of the last run, once it ended.
    log: Vec<String>,
    outcome: Option<Outcome>,
    /// Why the form cannot be used as it is.
    problem: Option<String>,
    /// The button that had the keyboard focus when pressed. egui drops it once the form is off:
    /// Cancel takes it while the operation runs, and the button gets it back when it ends.
    refocus: Option<Pressed>,
    /// A question is on screen: it keeps the keyboard focus.
    asking: bool,
}

/// A button of the form that starts an operation.
#[derive(Clone, Copy, PartialEq)]
enum Pressed {
    Preview,
    Run,
    Choose,
}

/// The operation in progress, for the words the busy block uses: they name it, so a GoDaddy domain
/// choice is not worded as a setup run.
#[derive(Clone, Copy, PartialEq)]
enum Running {
    Preview,
    Run,
    Choose,
}

impl Default for Wizard {
    fn default() -> Wizard {
        Wizard {
            form: 0,
            domain: String::new(),
            inbox: String::new(),
            addresses: "hello".into(),
            token: String::new(),
            godaddy: false,
            chosen: None,
            reuse: None,
            filled: false,
            running: None,
            running_kind: None,
            started: String::new(),
            log: Vec::new(),
            outcome: None,
            problem: None,
            refocus: None,
            asking: false,
        }
    }
}

impl Wizard {
    /// Start `action`, unless something is in progress.
    pub fn start(&mut self, workers: &Workers, window: &egui::Context, action: Action) {
        if self.running.is_some() {
            return;
        }
        (self.log, self.outcome) = (Vec::new(), None);
        self.started = self.domain.trim().to_ascii_lowercase();
        self.running_kind = Some(match &action {
            Action::Preview(_) => Running::Preview,
            Action::Run(_) => Running::Run,
            Action::Choose(_) => Running::Choose,
        });
        self.running = Some(match action {
            Action::Preview(request) => Operation::start(workers, window, move |ctx| {
                Ok(preview(ctx, request).map_or_else(|error| Outcome::Failed(describe(&error)), Outcome::Plan))
            }),
            Action::Run(request) => Operation::start(workers, window, move |ctx| {
                let words = SetupWords(request.site.program());
                Ok(match run(ctx, request) {
                    Ok(Ran::Finished(summary)) => Outcome::Finished(summary),
                    Ok(Ran::Stopped(error, recovery)) => {
                        Outcome::Stopped { message: describe_with(&error, &words), error, recovery }
                    }
                    Err(error) => Outcome::Failed(describe(&error)),
                })
            }),
            Action::Choose(home) => Operation::start(workers, window, move |ctx| {
                Ok(godaddy::choose(ctx, &home)
                    .map_or_else(|error| Outcome::NotChosen(describe(&error)), Outcome::Chosen))
            }),
        });
    }

    /// Take what the operation in progress did once it ended; true when setup ran, so other screens
    /// may show something old. A question it asks joins the dialogs waiting.
    pub fn finished(&mut self, dialog: &mut crate::Dialogs) -> bool {
        let ended = match self.running.as_ref().and_then(Operation::poll) {
            Some(Message::Ask(question)) => {
                dialog.push_back((question, String::new()));
                None
            }
            // Read once Done has arrived: the worker reported every line before it sent Done.
            Some(Message::Done(answer, _)) => {
                self.log = self.running.take().map(|running| running.log()).unwrap_or_default();
                self.running_kind = None;
                Some(answer)
            }
            None => None,
        };
        self.asking = !dialog.is_empty();
        let Some(ended) = ended else { return false };
        let outcome = ended.unwrap_or_else(|error| Outcome::Failed(describe(&error)));
        if let Outcome::Chosen(chosen) = &outcome {
            self.domain = chosen.domain.clone();
            self.chosen = Some(chosen.clone());
        }
        let ran = matches!(outcome, Outcome::Finished(_) | Outcome::Stopped { .. });
        if ran {
            self.token.clear(); // saved, or to be typed again
            self.reuse = None; // saved too once Cloudflare accepted it, so it is not chosen again by itself
            self.chosen = None; // a rerun may need the token that was replaced since
        }
        self.outcome = Some(outcome);
        ran
    }

    /// The domain that setup is running for, or ran for last; empty while a GoDaddy domain is being chosen.
    pub fn domain(&self) -> &str {
        match (&self.outcome, self.running_kind) {
            (Some(Outcome::Finished(summary)), _) => &summary.domain,
            (_, Some(Running::Choose)) => "",
            _ => &self.started,
        }
    }

    /// The domain of the setup that finished, once one has; None when the last run stopped, failed
    /// or chose nothing. A domain set up in the app no longer needs the banner's notice telling the
    /// user to continue its setup, and its activation is not announced again.
    pub fn finished_domain(&self) -> Option<&str> {
        match &self.outcome {
            Some(Outcome::Finished(summary)) => Some(&summary.domain),
            _ => None,
        }
    }

    pub fn busy(&self) -> bool {
        self.running.is_some()
    }

    /// Every line of the run in progress, or of the last one.
    fn log(&self) -> Vec<String> {
        self.running.as_ref().map_or_else(|| self.log.clone(), Operation::log)
    }

    /// What the run in progress is waiting for.
    pub fn waiting(&self) -> Option<String> {
        self.running.as_ref().and_then(Operation::waiting)
    }

    pub fn stop_waiting(&self) {
        self.running.iter().for_each(Operation::stop_waiting);
    }

    /// Put `domain` in the form, so setup goes on with its file; with `focus`, the button that runs
    /// setup takes the keyboard focus. What was typed for another domain goes. Nothing changes while setup runs.
    pub fn prefill(&mut self, domain: &str, focus: bool) {
        if !self.busy() {
            if !self.domain.trim().eq_ignore_ascii_case(domain) {
                let Wizard { inbox, addresses, token, .. } = Wizard::default();
                (self.inbox, self.addresses, self.token, self.reuse) = (inbox, addresses, token, None);
                self.form += 1;
            }
            (self.domain, self.filled, self.problem) = (domain.to_string(), true, None);
            if focus {
                self.refocus = Some(Pressed::Run);
            }
        }
    }

    /// What the form asks for; why not, when it cannot be used.
    fn request(&self, home: &Home, preview: bool) -> std::result::Result<Action, String> {
        let Some(Target { site, continuing, token_saved }) = target(home, &self.domain) else {
            return Err("Enter the domain as a name such as example.com, without https:// or a path.".into());
        };
        let typed = |value: &str| Some(value.trim().to_string()).filter(|value| !value.is_empty());
        let token = match &self.reuse {
            // Only while this domain has no token, and only one still offered for it: never the domain's
            // own, never that of a domain that lost its token.
            Some(source) if !token_saved => {
                match saved_tokens(home, site.domain()).into_iter().find(|shared| shared.site.domain() == source) {
                    Some(shared) => Some(shared.token()?),
                    None => return Err(TOKEN_GONE.into()),
                }
            }
            _ => typed(&self.token),
        };
        let overrides = if continuing {
            if token.is_none() && !token_saved {
                return Err(TOKEN_NEEDED.into());
            }
            // The file as it was saved: a domain given again would clear its zone, and the registrar
            // stays the user's.
            Overrides { token, ..Overrides::default() }
        } else {
            let Some(inbox) = typed(&self.inbox).filter(|inbox| config::field_valid("DEST_EMAIL", inbox)) else {
                return Err("Enter the inbox that receives the mail, such as you@example.net.".into());
            };
            let Some(addresses) = typed(&self.addresses).filter(|list| config::field_valid("ADDRESSES", list)) else {
                return Err("Enter the addresses to create, separated by commas, such as hello,contact.".into());
            };
            if token.is_none() {
                return Err(TOKEN_NEEDED.into());
            }
            let mut overrides = Overrides {
                domain: Some(self.domain.trim().to_ascii_lowercase()),
                destination: Some(inbox),
                addresses: Some(addresses),
                registrar: Some(if self.godaddy { "godaddy" } else { "manual" }.into()),
                token,
                ..Overrides::default()
            };
            if self.godaddy {
                // From the file choose reads, so the run uses the same GoDaddy environment and token the
                // domain was chosen with. When they changed since, the domain may not be in that account, and
                // setup with the old ones would put a replaced token back.
                let account = Account::read(home).map_err(|error| describe(&error))?;
                let domain = self.domain.trim();
                let chosen = self.chosen.as_ref().filter(|chosen| chosen.domain.eq_ignore_ascii_case(domain));
                if chosen.is_some_and(|chosen| chosen.account != account) {
                    return Err(format!(
                        "The GoDaddy token or environment changed after {domain} was chosen. Press {CHOOSE} to choose it again."
                    ));
                }
                overrides.godaddy_env = Some(account.env);
                overrides.godaddy_pat = Some(account.pat);
            }
            overrides
        };
        let request = Request { may_start: home.may_start(&site), site, overrides };
        Ok(if preview { Action::Preview(request) } else { Action::Run(request) })
    }
}

/// A Cloudflare API token saved for other domains, which a new domain may use too.
#[derive(Debug)]
struct Shared {
    /// Every domain whose file holds that same token, by name.
    domains: Vec<String>,
    /// The first of them; the token is read again from its file when it is used.
    site: Site,
}

impl Shared {
    /// The choice that uses it.
    fn label(&self) -> String {
        format!("Use the token saved for {}", self.domains.join(", "))
    }

    /// The token, read from its file again: it may have changed since the form was drawn.
    fn token(&self) -> std::result::Result<String, String> {
        self.site
            .config()
            .ok()
            .map(|saved| saved.get("CLOUDFLARE_API_TOKEN").trim().to_string())
            .filter(|token| !token.is_empty())
            .ok_or_else(|| TOKEN_GONE.to_string())
    }
}

/// The Cloudflare API tokens saved in the files of other domains than `domain`: one for each different token,
/// with the domains that share it. Only CLOUDFLARE_API_TOKEN is offered. A file that commands would not use is
/// left out, and so is one without a domain or a token. The tokens are compared here and kept nowhere.
fn saved_tokens(home: &Home, domain: &str) -> Vec<Shared> {
    let mut found: Vec<(String, Shared)> = Vec::new();
    // A domain in domains.json uses a token in the app's own file, which is not another domain's to offer.
    for entry in home.entries().unwrap_or_default().into_iter().filter(|entry| !entry.is_record()) {
        if entry.domain == domain || entry.domain.is_empty() || matches!(entry.state, State::Invalid | State::Unused) {
            continue;
        }
        let Ok(saved) = entry.config() else { continue };
        let token = saved.get("CLOUDFLARE_API_TOKEN").trim();
        if token.is_empty() {
            continue;
        }
        match found.iter_mut().find(|(seen, _)| seen == token) {
            Some((_, shared)) => shared.domains.push(entry.domain),
            None => {
                let shared = Shared { site: (&entry).into(), domains: vec![entry.domain] };
                found.push((token.to_string(), shared));
            }
        }
    }
    found.into_iter().map(|(_, shared)| shared).collect()
}

/// The domain in the form, as setup finds it.
struct Target {
    site: Site,
    /// The domain has settings already, so setup continues on them.
    continuing: bool,
    /// It has a Cloudflare API token, never shown.
    token_saved: bool,
}

/// `domain` as setup finds it in `home`. None when it is not a domain name.
fn target(home: &Home, domain: &str) -> Option<Target> {
    let domain = domain.trim();
    if !config::field_valid("DOMAIN", domain) {
        return None;
    }
    let site = home.site_of(domain);
    let configured =
        |saved: &Config| !saved.is_unconfigured() && saved.get("DOMAIN").eq_ignore_ascii_case(site.domain());
    let saved = site.config().ok().filter(configured);
    let token_saved = saved.as_ref().is_some_and(|saved| !saved.get("CLOUDFLARE_API_TOKEN").is_empty());
    Some(Target { site, continuing: saved.is_some(), token_saved })
}

/// Setup's read-only plan, as `cmail setup --dry-run` makes it: it asks nothing and sends only reads.
pub(crate) fn preview(ctx: &Context<'_>, request: Request) -> Result<Plan> {
    request.load()?.plan(ctx)
}

/// Ask first, then run the nine steps as `cmail setup` does. An error when nothing was started.
pub(crate) fn run(ctx: &Context<'_>, request: Request) -> Result<Ran> {
    let file = request.site.file().display().to_string();
    let setup = request.load()?;
    let domain = setup.config().get("DOMAIN").to_string();
    if !ctx.prompts.confirm(&format!("Set up {domain} with {file}?")) {
        return die("cancelled — nothing was changed");
    }
    Ok(match setup.run_in(ctx) {
        Ok(config) => Ran::Finished(Summary {
            domain: config.get("DOMAIN").into(),
            destination: config.get("DEST_EMAIL").into(),
            addresses: config.addresses(),
        }),
        Err(Stopped::Unreadable(error) | Stopped::Failed(error)) => Ran::Stopped(error, setup::recovery(ctx.trail())),
    })
}

/// Draw the Setup screen for `home`; what the user asked for, if anything.
pub fn view(ui: &mut egui::Ui, wizard: &mut Wizard, home: &Home) -> Option<Action> {
    if !std::mem::replace(&mut wizard.filled, true) && wizard.domain.is_empty() {
        // domains.json is for several domains, so there the form starts empty, for another one.
        wizard.domain = home.own_domain().unwrap_or_default();
    }
    let target = target(home, &wizard.domain);
    let status = match (&wizard.running, &wizard.outcome) {
        (Some(_), _) => wizard.running.as_ref().and_then(Operation::step).unwrap_or_else(|| "Starting…".into()),
        (None, Some(Outcome::Plan(_))) => "Preview ready: nothing was changed".into(),
        (None, Some(Outcome::Finished(_))) => format!("Setup finished: {}", wizard.started),
        (None, Some(Outcome::Stopped { .. })) => format!("Setup did not finish: {}", wizard.started),
        (None, Some(Outcome::Failed(_))) => "Nothing was changed".into(),
        (None, Some(Outcome::Chosen(chosen))) => format!("GoDaddy domain chosen: {}", chosen.domain),
        (None, Some(Outcome::NotChosen(_))) => "No GoDaddy domain chosen".into(),
        (None, None) => "Set up receiving for a domain at any registrar".into(),
    };
    crate::headline(ui, "Setup", &status);
    let file = target.as_ref().map_or(home.file(), |target| target.site.file());
    ui.label(egui::RichText::new(format!("Configuration file: {}", file.display())).color(crate::theme::MUTED));
    // While a run is under way, "Step 6 of 9: …" is also drawn as nine segments.
    let place = status.strip_prefix("Step ").and_then(|rest| rest.split_once(':')).and_then(|(place, _)| {
        let (current, total) = place.split_once(" of ")?;
        Some((current.parse::<usize>().ok()?, total.parse::<usize>().ok()?))
    });
    if let (Some(_), Some((current, total))) = (&wizard.running, place) {
        crate::theme::steps(ui, current, total);
    }
    crate::rule(ui);
    let mut asked = None;
    egui::ScrollArea::vertical().id_salt("setup").show(ui, |ui| {
        asked = ui.push_id(wizard.form, |ui| form(ui, wizard, home, target.as_ref())).inner;
        progress(ui, wizard);
        outcome(ui, wizard, home);
        crate::scroll_with_keys(ui);
        crate::scroll_to_focused(ui);
    });
    asked
}

/// The fields and the buttons; what the user asked for, if anything.
fn form(ui: &mut egui::Ui, wizard: &mut Wizard, home: &Home, target: Option<&Target>) -> Option<Action> {
    let busy = wizard.busy();
    let continuing = target.is_some_and(|target| target.continuing);
    let token_saved = target.is_some_and(|target| target.token_saved);
    let (mut pressed, mut choose) = (None, None);
    let back = wizard.refocus.take_if(|_| !busy);
    ui.add_enabled_ui(!busy, |ui| {
        if !continuing {
            ui.label("Where the domain is registered");
            ui.radio_value(&mut wizard.godaddy, false, MANUAL);
            ui.radio_value(&mut wizard.godaddy, true, GODADDY);
        }
        field(ui, "Domain", &mut wizard.domain, "example.com", false);
        if wizard.godaddy && !continuing {
            ui.label("Signs in to GoDaddy, then lists your domains. A new name is bought only once you approve its price and type it.");
            let button = ui.button(CHOOSE);
            if back == Some(Pressed::Choose) {
                button.request_focus();
            }
            choose = button.clicked().then(|| button.has_focus());
        }
        if let Some(site) = target.filter(|target| target.continuing).map(|target| &target.site) {
            let saved = site.config().ok();
            let saved = |key| saved.as_ref().map_or("", |saved| saved.get(key)).to_string();
            let has = if site.is_split() { "is in domains.json" } else { "has a configuration file" };
            ui.label(format!(
                "This domain {has}. Setup goes on with the inbox ({}) and the addresses ({}) saved there, and skips every step that is already done.",
                saved("DEST_EMAIL"),
                saved("ADDRESSES")
            ));
            // The Settings screen edits only one domain.
            ui.label(if home.is_on_settings(site) {
                "To change them first, set DEST_EMAIL or ADDRESSES on the Settings screen.".to_string()
            } else {
                format!(
                    "To change them first, run {} config set DEST_EMAIL you@example.net (or ADDRESSES hello,contact) in a terminal.",
                    site.program()
                )
            });
        } else {
            field(ui, "Inbox that receives the mail", &mut wizard.inbox, "you@example.net", false);
            field(ui, "Addresses to create, separated by commas", &mut wizard.addresses, "hello,contact", false);
        }
        if token_saved {
            wizard.reuse = None; // the domain has its own token now
            field(ui, "Cloudflare API token (leave empty to use the saved one)", &mut wizard.token, "", true);
        } else {
            token_choice(ui, wizard, home, target);
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let preview = ui.button(PREVIEW);
            let run = crate::theme::primary(ui, if continuing { CONTINUE } else { START });
            match back {
                Some(Pressed::Preview) => preview.request_focus(),
                Some(Pressed::Run) => run.request_focus(),
                _ => {}
            }
            for (button, is_preview) in [(&preview, true), (&run, false)] {
                if button.clicked() {
                    pressed = Some((is_preview, button.has_focus()));
                }
            }
        });
    });
    if busy {
        // The words name the operation in progress, so a GoDaddy domain choice is not worded as a setup run.
        let (label, stop) = match wizard.running_kind {
            Some(Running::Choose) => ("The form is off until the domain choice ends.", CANCEL_CHOOSE),
            _ => ("The form is off until setup ends.", CANCEL),
        };
        ui.label(label);
        // The log shows its end, and the nameservers are at the start of a long entry. They stay while the
        // wait stops for each check of the zone.
        let step = wizard.running.as_ref().and_then(Operation::step).unwrap_or_default();
        if let Some(nameservers) = nameservers(&step, &wizard.log()) {
            ui.label(nameservers);
        }
        // Shown here, beside the stop button: the app's own Stop waiting is not drawn on this screen.
        if let Some(waiting) = wizard.waiting() {
            ui.label(waiting);
        }
        let cancel = ui.button(stop);
        // Not under a question: the dialog would lose its default answer.
        if wizard.refocus.is_some() && !wizard.asking && ui.memory(|memory| memory.focused().is_none()) {
            cancel.request_focus();
        }
        if cancel.clicked() {
            wizard.stop_waiting();
        }
    }
    if let Some(problem) = &wizard.problem {
        let label = ui.label(problem);
        ui.ctx().accesskit_node_builder(label.id, |node| node.set_live(Live::Polite));
    }
    if let Some(focused) = choose {
        wizard.problem = None;
        wizard.refocus = focused.then_some(Pressed::Choose);
        return Some(Action::Choose(home.clone()));
    }
    let (preview, focused) = pressed?;
    match wizard.request(home, preview) {
        Ok(action) => {
            wizard.problem = None;
            wizard.refocus = focused.then_some(if preview { Pressed::Preview } else { Pressed::Run });
            Some(action)
        }
        Err(problem) => {
            wizard.problem = Some(problem);
            // It says that Start setup goes on with the chosen domain, which it just did not.
            wizard.outcome.take_if(|outcome| matches!(outcome, Outcome::Chosen(_)));
            None
        }
    }
}

/// The token of a domain whose file holds none: a typed one, or one saved for other domains, named by
/// those domains only. Typing a new one is the default, as a token for each domain is safer.
fn token_choice(ui: &mut egui::Ui, wizard: &mut Wizard, home: &Home, target: Option<&Target>) {
    let offered = target.map_or_else(Vec::new, |target| saved_tokens(home, target.site.domain()));
    // Drop a chosen saved token only when the domain is valid and that token is no longer offered
    // for it. While the domain is being edited (target is None), the choice stays; when it is
    // dropped, the screen says why rather than silently switching back to a typed token.
    if target.is_some()
        && wizard.reuse.as_ref().is_some_and(|source| !offered.iter().any(|shared| shared.site.domain() == source))
    {
        wizard.reuse = None;
        wizard.problem = Some(TOKEN_GONE.to_string());
    }
    if !offered.is_empty() {
        let previous = wizard.reuse.clone();
        ui.radio_value(&mut wizard.reuse, None, NEW_TOKEN);
        for shared in &offered {
            ui.radio_value(&mut wizard.reuse, Some(shared.site.domain().to_string()), shared.label());
        }
        // A typed token is not used once a saved one is chosen; clear it so it is not kept.
        if previous != wizard.reuse && wizard.reuse.is_some() {
            wizard.token.clear();
        }
    }
    if wizard.reuse.is_none() {
        field(ui, "Cloudflare API token", &mut wizard.token, "", true);
        ui.label("The token is kept in memory until setup has checked it with Cloudflare and saved it.");
        ui.label(token_help());
    } else {
        let domain = wizard.domain.trim();
        ui.label(format!(
            "The token is read from that domain's file, never shown, and saved for {domain} once Cloudflare has checked it. It must also reach {domain}: a token made for specific zones passes that check, then may fail at the zone step, where setup finds or adds the zone. Then type a new token here and continue."
        ));
    }
}

/// Where to create the token and what it needs, as `cmail setup` says at a terminal.
fn token_help() -> String {
    let rows: String = setup::TOKEN_PERMISSIONS.iter().map(|row| format!("  {}\n", row.join(" > "))).collect();
    format!(
        "No token yet? Create a custom token at https://dash.cloudflare.com/profile/api-tokens with four permissions:\n{rows}Account Resources: the account that owns the domain. Zone Resources: the domain, or all zones from that account if cmail adds the domain."
    )
}

/// One labelled field; a `secret` is never shown. Its id is its name, not its place: a domain being typed
/// adds and removes rows above it, and the field keeps the keyboard focus.
fn field(ui: &mut egui::Ui, name: &str, text: &mut String, hint: &str, secret: bool) {
    let label = ui.label(name);
    let edit = egui::TextEdit::singleline(text).id_salt(name).hint_text(hint).password(secret);
    ui.add(edit.desired_width(f32::INFINITY)).labelled_by(label.id);
}

/// The nameservers to set at the registrar, while `step` is the wait for that change: from the instructions
/// setup printed in `log`. None at another step, or when setup changes them itself at GoDaddy.
fn nameservers(step: &str, log: &[String]) -> Option<String> {
    if !step.contains("Waiting for zone activation") {
        return None;
    }
    let entry = log.iter().rfind(|line| line.contains("Cloudflare assigned these nameservers to "))?;
    let listed = entry.lines().skip_while(|line| !line.starts_with("Cloudflare assigned")).skip(1);
    let names: Vec<&str> = listed.map_while(|line| line.strip_prefix("  ")).collect();
    (!names.is_empty()).then(|| format!("Set these Cloudflare nameservers at your registrar: {}", names.join(", ")))
}

/// What the run in progress, or the last one, reported. The step it is at is the screen's status.
fn progress(ui: &mut egui::Ui, wizard: &Wizard) {
    let log = wizard.log();
    if log.is_empty() {
        return;
    }
    ui.add_space(8.0);
    crate::subheading(ui, "Progress");
    egui::ScrollArea::vertical().id_salt("setup log").max_height(200.0).stick_to_bottom(true).show(ui, |ui| {
        for line in &log {
            ui.label(line);
        }
    });
}

/// The stopped run's next step, worded for the app. Where the app has a screen, field or
/// button for the action, the advice names it instead of the terminal command `cmail setup`
/// prints at a terminal, so a stop can be followed without one; a step the app has nothing
/// for — a dashboard, a registrar, an OS package — keeps the library's words. The step
/// prefixes mirror `cmail::setup::recovery`, which owns the CLI's wording.
fn app_next(recovery: &Recovery) -> String {
    let step = recovery.step.as_str();
    if step.starts_with("Configuration") {
        "Next: set the domain, the inbox that receives the mail and the addresses in the form on this screen (a bare domain such as example.com; local parts only, e.g. hello,contact), or any setting on the Settings screen. Keep the config private.".into()
    } else if step.starts_with("GoDaddy authentication") {
        "Next: run setup again on this screen — GoDaddy sign-in opens in your browser, where you complete consent. If using a PAT, replace an expired GDDY_PAT on the Settings screen.".into()
    } else if step.starts_with("Choose domain") {
        format!("Next: check the domain is in the correct GoDaddy account and environment — {CHOOSE} on this screen lists the account's domains. Check orders before retrying a purchase; type the domain in the form once owned.")
    } else if step.starts_with("Cloudflare API token") {
        "Next: create a token at https://dash.cloudflare.com/profile/api-tokens, then type it in the Cloudflare API token field on this screen and run setup again, or set CLOUDFLARE_API_TOKEN on the Settings screen. For network or service errors, fix connectivity before changing the token.".into()
    } else if step.starts_with("Cloudflare zone:") {
        "Next: check token Account Resources and Zone Resources at https://dash.cloudflare.com/profile/api-tokens. For account discovery problems, set CF_ACCOUNT_ID from the dashboard on the Settings screen; this does not grant permissions.".into()
    } else {
        recovery.next.clone()
    }
}

/// [`app_next`] for a stopped setup of `domain`. The Settings screen edits only one domain, so for another one the
/// advice names the command that changes the setting there. One without settings yet has only the form.
fn next_for(home: &Home, domain: &str, recovery: &Recovery) -> String {
    let (mut advice, site) = (app_next(recovery), home.site_of(domain));
    if home.is_on_settings(&site) {
        return advice;
    }
    let has_settings = match site.is_split() {
        true => !site.config().is_ok_and(|saved| saved.is_unconfigured()),
        false => config::exists_or_link(site.file()),
    };
    if !has_settings {
        advice = advice.replace(", or any setting on the Settings screen", ""); // config set would refuse it
    }
    // The setting that the advice is about: a token can be shared, and is then not changed for one domain.
    let steps = [("Cloudflare API token", "CLOUDFLARE_API_TOKEN"), ("GoDaddy authentication", "GDDY_PAT")];
    let key = steps.iter().find(|(step, _)| recovery.step.starts_with(step)).map_or("CF_ACCOUNT_ID", |(_, key)| key);
    advice.replace("on the Settings screen", &format!("with {} config set in a terminal", site.program().for_set(key)))
}

/// What the last preview or run ended with.
fn outcome(ui: &mut egui::Ui, wizard: &Wizard, home: &Home) {
    let Some(outcome) = &wizard.outcome else { return };
    ui.add_space(8.0);
    let said = |ui: &mut egui::Ui, text: &str| {
        let label = ui.label(text);
        ui.ctx().accesskit_node_builder(label.id, |node| node.set_live(Live::Polite));
    };
    match outcome {
        Outcome::Plan(plan) => {
            crate::subheading(ui, &format!("Read-only setup plan for {} (registrar: {})", plan.domain, plan.registrar));
            for check in &plan.actions {
                ui.label(format!("{} — {}: {}", check.name, check.state, check.message));
                if !check.next.is_empty() {
                    ui.label(format!("Next: {}", check.next));
                }
            }
        }
        Outcome::Finished(Summary { domain, destination, addresses }) => {
            crate::subheading(ui, "Receiving is set up");
            for address in addresses {
                ui.label(format!("{address}@{domain} -> {destination}"));
            }
            let first = addresses.first().map_or("", String::as_str);
            said(
                ui,
                &format!("Test it: from a different mailbox (not {destination}), send to {first}@{domain} and check delivery (including Spam)."),
            );
            ui.label("Delivery is not verified automatically.");
        }
        Outcome::Stopped { error, message, recovery } => {
            crate::subheading(ui, "Setup stopped");
            said(ui, &format!("Stopped: {message}"));
            ui.label(format!("Setup stopped at: {}", recovery.step));
            if let Some(nameservers) = nameservers(&recovery.step, &wizard.log) {
                ui.label(nameservers);
            }
            // A stop the user asked for needs no fix.
            if !matches!(error, Error::Cancelled(_)) {
                ui.label(next_for(home, &wizard.started, recovery));
            }
            ui.label(recovery.dns);
            ui.label("To go on, run setup again on this screen: every step that is already done is skipped.");
        }
        Outcome::Failed(message) => said(ui, &format!("Not started: {message}")),
        Outcome::Chosen(chosen) => said(
            ui,
            &format!(
                "{} is in the form. Start setup sets it up, and changes its nameservers at GoDaddy once you agree.",
                chosen.domain
            ),
        ),
        Outcome::NotChosen(message) => said(ui, &format!("No GoDaddy domain chosen: {message}")),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::runner::tests::{recording, serving, Log, Reply, ACCOUNT, ZONE};
    use crate::tests::{environment, tree_text, Environment, TempDir};
    use egui::accesskit::Role;
    use egui_kittest::{kittest::Queryable, Harness};
    use serde_json::{json, Value};
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    /// Mark the wizard's last run as a setup that finished `domain`, for a test of what follows a
    /// finished setup.
    pub fn finished_setup(wizard: &mut Wizard, domain: &str) {
        wizard.outcome = Some(Outcome::Finished(Summary {
            domain: domain.into(),
            destination: String::new(),
            addresses: Vec::new(),
        }));
    }

    /// Cloudflare for example.com: its zone is `status`, Email Routing is on, owner@example.net is
    /// verified, and no address forwards yet. Setup then creates only the rule of hello@example.com.
    pub fn cloudflare(status: &str) -> HashMap<String, Value> {
        let zone = json!({"id": ZONE, "name": "example.com", "status": status, "account": {"id": ACCOUNT},
                          "name_servers": ["alice.ns.cloudflare.com", "bob.ns.cloudflare.com"]});
        let rules = format!("/zones/{ZONE}/email/routing/rules");
        HashMap::from([
            ("GET /user/tokens/verify".to_string(), json!({"status": "active"})),
            ("GET /zones?name=example.com".to_string(), json!([zone])),
            (format!("GET /zones/{ZONE}"), zone),
            (format!("GET /zones/{ZONE}/email/routing"), json!({"enabled": true})),
            (
                format!("GET /accounts/{ACCOUNT}/email/routing/addresses?per_page=50&page=1"),
                json!([{"email": "owner@example.net", "verified": "2026-01-01T00:00:00Z"}]),
            ),
            (format!("GET {rules}?per_page=50&page=1"), json!([])),
            (format!("POST {rules}"), json!({"id": "r1"})),
        ])
    }

    /// The Setup screen as the app drives it, with its dialogs, for the app's file at `config`.
    pub struct Window {
        pub wizard: Wizard,
        pub dialog: crate::Dialogs,
        pub workers: Workers,
        home: Home,
        requests: Log<(String, String)>,
        _environment: Environment,
    }

    /// The screen of an app just opened on `config`, with Cloudflare as [`cloudflare`] says.
    fn open(config: &Path, status: &str) -> Harness<'static, Window> {
        open_with(config, status, Workers::default())
    }

    /// [`open`], with operations run by `workers`.
    pub fn open_with(config: &Path, status: &str, workers: Workers) -> Harness<'static, Window> {
        open_home(environment(), config.to_path_buf().into(), status, workers)
    }

    /// The Setup screen of an app opened on `home`, holding the environment that the test may have changed.
    fn open_home(environment: Environment, home: Home, status: &str, workers: Workers) -> Harness<'static, Window> {
        crate::drop_exported_settings();
        let (url, _, requests) = recording(cloudflare(status));
        std::env::set_var("CMAIL_CF_API", url);
        let window = Window {
            wizard: Wizard::default(),
            dialog: crate::Dialogs::new(),
            workers,
            home,
            requests,
            _environment: environment,
        };
        let mut harness = crate::theme::harness().build_ui_state(
            |ui, window: &mut Window| {
                window.wizard.finished(&mut window.dialog);
                if let Some(action) = view(ui, &mut window.wizard, &window.home) {
                    window.wizard.start(&window.workers, ui.ctx(), action);
                }
                let answer = match window.dialog.front_mut() {
                    Some((question, typed)) => crate::dialog(ui.ctx(), question, typed),
                    None => None,
                };
                if let Some(answer) = answer {
                    if let Some((question, _)) = window.dialog.pop_front() {
                        question.answer(answer);
                    }
                }
            },
            window,
        );
        harness.set_size(egui::vec2(720.0, 420.0));
        harness.run();
        harness
    }

    /// Run frames until `done` holds and the window has settled. The worker's message and its repaint
    /// can arrive in the middle of a run, so a run still repainting then goes on in the next one.
    pub fn settle_until(window: &mut Harness<'_, Window>, done: impl Fn(&Window) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let settled = window.run_ok().is_some();
            if settled && done(window.state()) {
                return;
            }
            assert!(Instant::now() < deadline, "the screen never got there");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Press a button of the screen or the dialog, then wait until setup asks or ends.
    pub fn press(window: &mut Harness<'_, Window>, button: &str) {
        // As a user would: at 720×420 a long form, such as GoDaddy's, ends below the window.
        window.get_by_label(button).scroll_to_me();
        window.run();
        window.get_by_label(button).click();
        settle_until(window, |window| !window.dialog.is_empty() || !window.wizard.busy());
    }

    pub fn type_into(window: &mut Harness<'_, Window>, role: Role, label: &str, text: &str) {
        window.get_by_role_and_label(role, label).focus();
        window.run();
        window.get_by_role_and_label(role, label).type_text(text);
        window.run();
    }

    /// Fill in the form for a new domain.
    fn fill(window: &mut Harness<'_, Window>, domain: &str) {
        type_into(window, Role::TextInput, "Domain", domain);
        type_into(window, Role::TextInput, "Inbox that receives the mail", "owner@example.net");
        type_into(window, Role::PasswordInput, "Cloudflare API token", "synthetic-token");
    }

    fn requests(window: &Harness<'_, Window>) -> Vec<(String, String)> {
        window.state().requests.lock().unwrap().clone()
    }

    pub fn writes(window: &Harness<'_, Window>) -> Vec<String> {
        requests(window)
            .into_iter()
            .map(|(request, _)| request)
            .filter(|request| !request.starts_with("GET "))
            .collect()
    }

    pub fn shown(window: &Harness<'_, Window>, text: &str) -> bool {
        tree_text(window).iter().any(|shown| shown.contains(text))
    }

    /// Continue setup in the banner puts another domain in the form.
    #[test]
    fn what_was_typed_for_one_domain_is_gone_once_the_form_is_for_another() {
        let directory = TempDir::new();
        let mut window = open(&directory.0.join("config.env"), "active");
        fill(&mut window, "example.com");
        window.run_steps(8); // past egui's one second without a change, so undo goes back to it
        window.state_mut().wizard.prefill("example.com", false);
        window.run();
        assert_eq!(window.state().wizard.token, "synthetic-token", "the same domain keeps it");
        window.state_mut().wizard.prefill("example.org", false);
        window.run();
        let left = |window: &Harness<'_, Window>| {
            let Wizard { domain, inbox, addresses, token, .. } = &window.state().wizard;
            [domain, inbox, addresses, token].map(String::clone)
        };
        assert_eq!(left(&window), ["example.org", "", "hello", ""]);
        window.get_by_role_and_label(Role::PasswordInput, "Cloudflare API token").focus();
        window.run();
        window.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
        window.run();
        assert_eq!(left(&window)[3], "", "undo does not bring the token back");
    }

    #[test]
    fn the_domain_of_a_finished_setup_is_named() {
        let mut wizard = Wizard::default();
        assert_eq!(wizard.finished_domain(), None, "nothing has run");
        wizard.outcome = Some(Outcome::Failed("it failed".into()));
        assert_eq!(wizard.finished_domain(), None, "a failed run set up nothing");
        let account = Account { env: "prod".into(), pat: String::new() };
        wizard.outcome = Some(Outcome::Chosen(Chosen { domain: "example.com".into(), account }));
        assert_eq!(wizard.finished_domain(), None, "a chosen domain is not set up yet");
        wizard.outcome = Some(Outcome::Finished(Summary {
            domain: "example.com".into(),
            destination: "owner@example.net".into(),
            addresses: vec!["hello@example.com".into()],
        }));
        assert_eq!(wizard.finished_domain(), Some("example.com"));
    }

    #[test]
    fn preview_creates_no_file_and_only_reads() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let mut window = open(&config, "active");
        fill(&mut window, "example.com");
        press(&mut window, PREVIEW);
        window.get_by_label("Preview ready: nothing was changed");
        window.get_by_label("Read-only setup plan for example.com (registrar: manual)");
        window.get_by_label("hello@example.com — planned: Create forwarding to owner@example.net.");
        let requests = requests(&window);
        assert!(
            !requests.is_empty() && requests.iter().all(|(request, _)| request.starts_with("GET ")),
            "{requests:?}"
        );
        assert_eq!(std::fs::read_dir(&directory.0).unwrap().count(), 0, "no file and no directory");
        assert!(!shown(&window, "synthetic-token"), "the token is never shown");
    }

    #[test]
    fn start_asks_first_then_sets_up_a_new_domain_without_a_terminal() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let mut window = open(&config, "active");
        fill(&mut window, "Example.com");
        press(&mut window, START);
        window.get_by_label(&format!("Set up example.com with {}?", config.display()));
        assert!((requests(&window).is_empty(), config.exists()) == (true, false), "nothing before the answer");
        press(&mut window, "Yes");
        window.get_by_label("Receiving is set up");
        let forwards = window.query_all_by_label("hello@example.com -> owner@example.net").count();
        assert_eq!(forwards, 2, "said as setup made it, then in the summary");
        window.get_by_label("Cloudflare token verified and saved to .env");
        let rules = format!("POST /zones/{ZONE}/email/routing/rules");
        assert_eq!(writes(&window), std::slice::from_ref(&rules));
        let (_, body) = requests(&window).into_iter().find(|(request, _)| *request == rules).unwrap();
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["actions"], json!([{"type": "forward", "value": ["owner@example.net"]}]));
        let saved = Config::saved(config.clone()).unwrap();
        for (key, value) in
            [("DOMAIN", "example.com"), ("CLOUDFLARE_API_TOKEN", "synthetic-token"), ("CF_ZONE_ID", ZONE)]
        {
            assert_eq!(saved.get(key), value, "{key}");
        }
        assert!(!shown(&window, "synthetic-token"), "the token is never shown");
        assert_eq!(window.state().wizard.token, "", "the token field empties once setup ran");
    }

    #[test]
    fn cancel_stops_setup_and_the_app_opened_again_continues_it() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let mut window = open(&config, "pending");
        fill(&mut window, "example.com");
        press(&mut window, START);
        window.get_by_label("Yes").click();
        settle_until(&mut window, |window| window.wizard.waiting().is_some());
        window.run(); // a frame drawn once the worker is in the wait
                      // While setup waits for Cloudflare, the screen says where it is and what to change at the registrar.
        window.get_by_label("Step 6 of 9: Waiting for zone activation (nameserver propagation)");
        assert!(shown(&window, "Cloudflare assigned these nameservers to example.com:\n  alice.ns.cloudflare.com"));
        let sent = requests(&window).len();
        press(&mut window, CANCEL);
        window.get_by_label("Setup stopped");
        window.get_by_label("Stopped: stopped waiting for activation");
        window.get_by_label("Setup stopped at: Waiting for zone activation (nameserver propagation)");
        assert_eq!(requests(&window).len(), sent, "nothing is sent after Cancel");
        assert_eq!(writes(&window), Vec::<String>::new());
        drop(window); // the app is closed

        // Opened again once Cloudflare has activated the zone: the saved file is continued.
        let mut window = open(&config, "active");
        assert_eq!(window.query_all_by_label(START).count(), 0, "the domain is continued, not started again");
        press(&mut window, CONTINUE);
        window.get_by_label(&format!("Set up example.com with {}?", config.display()));
        press(&mut window, "Yes");
        window.get_by_label("Receiving is set up");
        for skipped in ["zone already exists", "zone already active on Cloudflare — no registrar changes needed"] {
            window.get_by_label(skipped);
        }
        assert_eq!(writes(&window), [format!("POST /zones/{ZONE}/email/routing/rules")]);
        assert!(requests(&window).iter().all(|(request, _)| request != "GET /accounts"), "no account was looked for");
    }

    #[test]
    fn an_inbox_on_the_domain_itself_stops_setup_before_anything_is_sent() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let mut window = open(&config, "active");
        fill(&mut window, "mail.example.net");
        window.state_mut().wizard.inbox = "me@mail.example.net".into();
        press(&mut window, START);
        press(&mut window, "Yes");
        window.get_by_label("Setup stopped at: Configuration");
        let how = "to use one on another domain that you can already open, enter it in the form (for a saved domain: DEST_EMAIL on the Settings screen) and rerun setup on the Setup screen";
        assert!(shown(&window, how), "{}", tree_text(&window).join("\n"));
        assert_eq!(requests(&window), []);
    }

    #[test]
    fn a_step_that_fails_shows_where_setup_stopped_and_how_to_go_on() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        // The zone needs attention in Cloudflare, so step 6 fails instead of waiting for it.
        let mut window = open(&config, "moved");
        fill(&mut window, "example.com");
        press(&mut window, START);
        press(&mut window, "Yes");
        // A stop on a real error, not a Cancel: the screen names the step and shows its advice.
        window.get_by_label("Setup stopped");
        window.get_by_label("Setup stopped at: Waiting for zone activation (nameserver propagation)");
        assert!(shown(&window, "zone status 'moved' needs attention"), "{}", tree_text(&window).join("\n"));
        assert!(shown(
            &window,
            "Next: compare the nameservers at your domain registrar with those on Cloudflare Overview"
        ));
        assert!(shown(&window, "Wait for propagation (up to 24–48 hours)"));
        assert_eq!(writes(&window), Vec::<String>::new(), "a failed step changes nothing at Cloudflare");
    }

    /// AC1: the stopped advice words each step with what the app offers and names no terminal
    /// command the app has a screen for; a step the app has nothing for keeps the library's words.
    #[test]
    fn stopped_advice_is_worded_for_the_app_where_it_has_a_screen() {
        let recovery = |step: &str| Recovery { step: step.into(), next: "Next: library words.".into(), dns: "" };
        for (step, named) in [
            ("Configuration", "Settings screen"),
            ("GoDaddy authentication (prod)", "browser"),
            ("Choose domain", CHOOSE),
            ("Cloudflare API token", "Cloudflare API token field"),
            ("Cloudflare zone: example.com", "Settings screen"),
        ] {
            let advice = app_next(&recovery(step));
            assert!(advice.contains(named), "{step}: {advice}");
            for command in ["cmail", "gddy"] {
                assert!(!advice.contains(command), "{step} names {command}: {advice}");
            }
        }
        for step in [
            "Dependencies",
            "Registrar nameservers",
            "GoDaddy: point",
            "Waiting for zone activation",
            "Enable Cloudflare Email Routing",
            "Destination address: owner@example.net",
            "Forwarding addresses",
            "startup",
        ] {
            assert_eq!(app_next(&recovery(step)), "Next: library words.", "{step} keeps the library's words");
        }
    }

    /// The Settings screen edits only the default domain, so the advice for another one names a command for it.
    #[test]
    fn stopped_advice_for_another_domain_does_not_name_the_settings_screen() {
        let _environment = environment();
        let recovery = |step: &str| Recovery { step: step.into(), next: "Next: library words.".into(), dns: "" };
        let (single, beside) = (TempDir::new(), TempDir::new());
        let file = single.config("DOMAIN=example.com\n");
        let own = domain_file(&file, "example.org", "DOMAIN=example.org\n");
        let store = json!({"version": 1, "default": "example.com",
            "domains": {"example.com": {}, "example.org": {"token": "client"}}});
        let env = crate::site::tests::split(&beside, "", &store);
        let named = |path: &Path, rest: &str| {
            let path = cmail::forward::quoted(&path.display().to_string());
            format!("with cmail --config {path}{rest} config set in a terminal")
        };
        let domain = " --domain example.org";
        for (home, zone, token, pat) in [
            (Home::from(file), named(&own, ""), named(&own, ""), named(&own, "")),
            // example.org has a Cloudflare token of its own, and the shared GoDaddy one.
            (Home::from(env.clone()), named(&env, domain), named(&env, domain), named(&env, "")),
        ] {
            for (step, command) in [
                ("Configuration", &zone),
                ("Cloudflare zone: example.org", &zone),
                ("Cloudflare API token", &token),
                ("GoDaddy authentication (prod)", &pat),
            ] {
                let advice = next_for(&home, "example.org", &recovery(step));
                assert!(advice.contains(command) && !advice.contains("Settings screen"), "{step}: {advice}");
                let of_default = next_for(&home, "example.com", &recovery(step));
                assert_eq!(of_default, app_next(&recovery(step)), "{step}: the default domain is on that screen");
            }
            // Nothing is saved for this one, so no command can change a setting of it.
            let advice = next_for(&home, "new.example", &recovery("Configuration"));
            assert_eq!(advice, "Next: set the domain, the inbox that receives the mail and the addresses in the form on this screen (a bare domain such as example.com; local parts only, e.g. hello,contact). Keep the config private.");
        }
        // Setup creates the domain's own file before it checks the answers, and config set works on that.
        let file = single.0.join("config.env");
        let own = domain_file(&file, "new.example", "");
        let advice = next_for(&Home::from(file), "new.example", &recovery("Configuration"));
        assert!(advice.contains(&named(&own, " --domain new.example")), "{advice}");
    }

    /// Nothing is saved yet, so the file is for no domain; the form and the Settings screen are still the way on.
    #[test]
    fn a_first_setup_that_stops_at_the_configuration_names_the_settings_screen() {
        for chosen in [false, true] {
            let directory = TempDir::new();
            let (mut window, _) = open_default(&directory, chosen);
            fill(&mut window, "mail.example.net");
            window.state_mut().wizard.inbox = "me@mail.example.net".into();
            press(&mut window, START);
            press(&mut window, "Yes");
            window.get_by_label("Setup stopped at: Configuration");
            assert!(shown(&window, "or any setting on the Settings screen."), "{}", tree_text(&window).join("\n"));
        }
    }

    /// AC2: `cmail setup` at a terminal prints the same recovery text as before; only the app
    /// words the same stop differently.
    #[test]
    fn the_cli_keeps_its_terminal_wording() {
        let silent = crate::tests::Silent;
        let ctx = Context::new(&silent);
        ctx.step("Configuration");
        let recovery = setup::recovery(ctx.trail());
        assert!(recovery.next.contains("cmail config set"), "the CLI keeps its command: {}", recovery.next);
        let advice = app_next(&recovery);
        assert!(!advice.contains("cmail"), "the app words it for the screen: {advice}");
    }

    /// A stop at a step the app has a screen for shows the app's wording on the screen, not the
    /// CLI's command.
    #[test]
    fn a_configuration_stop_shows_the_app_wording() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let mut window = open(&config, "active");
        let recovery = Recovery {
            step: "Configuration".into(),
            next: "Next: set DOMAIN, DEST_EMAIL and ADDRESSES with cmail config set (a bare domain such as example.com; local parts only, e.g. hello,contact). Keep the config private.".into(),
            dns: "This run has not attempted a nameserver update.",
        };
        let error = die::<()>("synthetic stop").unwrap_err();
        window.state_mut().wizard.outcome = Some(Outcome::Stopped { message: describe(&error), error, recovery });
        window.run();
        window.get_by_label("Setup stopped");
        assert!(shown(&window, "Settings screen"), "{}", tree_text(&window).join("\n"));
        assert!(!shown(&window, "cmail config set"), "{}", tree_text(&window).join("\n"));
    }

    #[test]
    fn a_wait_is_said_beside_cancel_and_the_app_adds_no_stop_waiting() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let mut window = open(&config, "pending");
        fill(&mut window, "example.com");
        press(&mut window, START);
        window.get_by_label("Yes").click();
        settle_until(&mut window, |window| window.wizard.waiting().is_some());
        window.run();
        let waiting = window.state().wizard.waiting().unwrap();
        assert!(waiting.starts_with("status: pending — retrying in"), "{waiting}");
        window.get_by_label(&waiting);
        window.get_by_label(CANCEL);

        // The whole app on the Setup screen, during that wait: one control stops it.
        let ctx = egui::Context::default();
        let mut app = crate::App::new(&ctx, config.clone().into(), Workers::default(), None, crate::Outcome::default());
        app.screen = crate::Screen::Setup;
        std::mem::swap(&mut app.setup, &mut window.state_mut().wizard);
        let mut shown_app = crate::theme::harness().build_ui_state(
            |ui, app: &mut crate::App| eframe::App::ui(app, ui, &mut eframe::Frame::_new_kittest()),
            app,
        );
        shown_app.set_size(egui::vec2(720.0, 420.0));
        shown_app.run();
        assert!(shown_app.state().setup.waiting().is_some(), "still waiting");
        shown_app.get_by_label(CANCEL);
        shown_app.get_by_label(&waiting);
        assert_eq!(shown_app.query_all_by_label("Stop waiting").count(), 0, "no second Stop waiting");
    }

    #[test]
    fn a_new_token_is_asked_for_with_the_page_that_creates_it_and_its_permissions() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let mut window = open(&config, "active");
        let help = window.get_by_label_contains("https://dash.cloudflare.com/profile/api-tokens").value().unwrap();
        for row in [
            "Zone > Zone > Read (Edit if cmail adds the domain)",
            "Zone > Zone Settings > Edit",
            "Zone > Email Routing Rules > Edit",
            "Account > Email Routing Addresses > Edit",
        ] {
            assert!(help.contains(row), "{row}: {help}");
        }
        directory.config(&settings("example.com", REUSED)); // the same file, now with a token
        window.state_mut().wizard.domain = "example.com".into();
        window.run();
        assert!(!shown(&window, "No token yet?"), "a domain with a saved token needs none");
    }

    #[test]
    fn a_saved_domain_says_where_its_inbox_and_addresses_are_changed() {
        let directory = TempDir::new();
        let config = directory.config(&settings("other.example", REUSED));
        let own = domain_file(&config, "example.com", &settings("example.com", REUSED));
        let mut window = open(&config, "active");
        window.get_by_label("To change them first, set DEST_EMAIL or ADDRESSES on the Settings screen.");
        window.state_mut().wizard.domain = "example.com".into();
        window.run();
        window.get_by_label(&format!(
            "To change them first, run cmail --config '{}' config set DEST_EMAIL you@example.net (or ADDRESSES hello,contact) in a terminal.",
            own.display()
        ));
        window.state_mut().wizard.domain = "new.example".into();
        window.run();
        assert!(!shown(&window, "To change them first"), "a new domain has the fields");
    }

    #[test]
    fn the_status_names_the_domain_of_the_run_not_the_one_typed_since() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let mut window = open(&config, "moved");
        let another_typed = |window: &mut Harness<'_, Window>, status: &str| {
            window.get_by_label(status);
            window.state_mut().wizard.domain = "brand-new.example".into();
            window.run();
            window.get_by_label(status);
        };
        fill(&mut window, "example.com");
        press(&mut window, START);
        press(&mut window, "Yes");
        another_typed(&mut window, "Setup did not finish: example.com");

        let (url, ..) = recording(cloudflare("active"));
        std::env::set_var("CMAIL_CF_API", url);
        window.state_mut().wizard.domain = "example.com".into();
        window.run();
        press(&mut window, CONTINUE);
        press(&mut window, "Yes");
        another_typed(&mut window, "Setup finished: example.com");
    }

    /// The names are at the start of a long log entry, whose end is what the log shows.
    #[test]
    fn the_nameservers_to_set_are_shown_beside_the_wait_and_after_it_was_cancelled() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let mut window = open(&config, "pending");
        fill(&mut window, "example.com");
        press(&mut window, START);
        window.get_by_label("Yes").click();
        settle_until(&mut window, |window| window.wizard.waiting().is_some());
        window.run();
        let names =
            "Set these Cloudflare nameservers at your registrar: alice.ns.cloudflare.com, bob.ns.cloudflare.com";
        assert!(window.get_by_label(names).rect().bottom() <= window.get_by_label(CANCEL).rect().top());
        press(&mut window, CANCEL);
        window.get_by_label("Setup stopped");
        window.get_by_label(names);
    }

    #[test]
    fn no_to_start_changes_nothing_and_keeps_the_form() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let mut window = open(&config, "active");
        fill(&mut window, "example.com");
        press(&mut window, START);
        press(&mut window, "No");
        window.get_by_label("Not started: cancelled — nothing was changed");
        assert_eq!(requests(&window), Vec::new());
        assert_eq!(std::fs::read_dir(&directory.0).unwrap().count(), 0);
        assert_eq!(window.get_by_role_and_label(Role::TextInput, "Domain").value().as_deref(), Some("example.com"));
        assert_eq!(window.state().wizard.token, "synthetic-token", "the token is kept to try again");
    }

    #[test]
    fn a_new_domain_beside_a_file_for_another_gets_its_own_file() {
        let directory = TempDir::new();
        let other = "DOMAIN=other.example\nDEST_EMAIL=owner@example.net\nCLOUDFLARE_API_TOKEN=synthetic-token\n";
        let config = directory.config(other);
        let own = directory.0.join("domains/example.com.env");
        let mut window = open(&config, "active");
        window.get_by_label(CONTINUE); // the app's file is other.example's
        window.state_mut().wizard.domain = "example.com".into();
        window.run();
        window.get_by_label(&format!("Configuration file: {}", own.display()));
        type_into(&mut window, Role::TextInput, "Inbox that receives the mail", "owner@example.net");
        type_into(&mut window, Role::PasswordInput, "Cloudflare API token", "synthetic-token");
        press(&mut window, START);
        window.get_by_label(&format!("Set up example.com with {}?", own.display()));
        press(&mut window, "Yes");
        window.get_by_label("Receiving is set up");
        let saved = Config::saved(own).unwrap();
        assert_eq!((saved.get("DOMAIN"), saved.get("CLOUDFLARE_API_TOKEN")), ("example.com", "synthetic-token"));
        assert_eq!(std::fs::read_to_string(&config).unwrap(), other, "the other domain's file is not changed");
    }

    #[test]
    fn commands_name_the_file_of_a_domain_with_its_own() {
        let directory = TempDir::new();
        let config = directory.config(&settings("other.example", REUSED));
        let own = domain_file(&config, "example.com", &format!("{}ADDRESSES=hello\n", settings("example.com", REUSED)));
        let mut window = open(&config, "pending");
        window.state_mut().wizard.domain = "example.com".into();
        window.run();
        press(&mut window, CONTINUE);
        window.get_by_label("Yes").click();
        settle_until(&mut window, |window| window.wizard.waiting().is_some());
        press(&mut window, CANCEL);
        window.get_by_label("Setup stopped");
        let cmail = format!("cmail --config '{}'", own.display());
        for command in [format!("({cmail} send-as, only if you want it)"), format!("rerun {cmail} setup.")] {
            assert!(shown(&window, &command), "{command}: {}", tree_text(&window).join("\n"));
        }
    }

    #[test]
    fn commands_for_the_default_file_name_no_file() {
        let directory = TempDir::new();
        let config = directory.0.join("cmail/.env");
        let mut window = open(&config, "pending");
        std::env::set_var("XDG_CONFIG_HOME", &directory.0); // put back when the window is dropped
        assert_eq!(config, config::default_path());
        fill(&mut window, "example.com");
        press(&mut window, START);
        window.get_by_label("Yes").click();
        settle_until(&mut window, |window| window.wizard.waiting().is_some());
        press(&mut window, CANCEL);
        window.get_by_label("Setup stopped");
        for command in ["(cmail send-as, only if you want it)", "rerun cmail setup."] {
            assert!(shown(&window, command), "{command}: {}", tree_text(&window).join("\n"));
        }
    }

    #[test]
    fn a_preview_for_a_domain_without_a_file_says_to_run_setup_for_that_domain_first() {
        let directory = TempDir::new();
        let config = directory.config(&settings("other.example", REUSED));
        let own = config.with_file_name("domains").join("example.com.env");
        let mut window = open(&config, "active");
        // The zone is not there yet, and the token cannot list the accounts to add it to.
        let refused = json!({"success": false, "errors": [{"code": 9109, "message": "Unauthorized"}]});
        let (url, ..) = serving(HashMap::from([
            ("GET /user/tokens/verify".to_string(), vec![Reply::Result(json!({"status": "active"}))]),
            ("GET /zones?name=example.com".to_string(), vec![Reply::Result(json!([]))]),
            ("GET /accounts".to_string(), vec![Reply::Status(403, refused)]),
        ]));
        std::env::set_var("CMAIL_CF_API", url);
        window.state_mut().wizard.domain = "example.com".into();
        window.run();
        type_into(&mut window, Role::TextInput, "Inbox that receives the mail", "owner@example.net");
        type_into(&mut window, Role::PasswordInput, "Cloudflare API token", "synthetic-token");
        press(&mut window, PREVIEW);
        // config set needs a file, and --config alone does not tell setup the domain.
        let cmail = format!("cmail --config '{}' --domain example.com", own.display());
        for text in [
            format!("{} does not exist, so run {cmail} setup first,", own.display()),
            format!("then rerun {cmail} setup."),
        ] {
            assert!(shown(&window, &text), "{text}: {}", tree_text(&window).join("\n"));
        }
        assert!(!own.exists(), "Preview creates no file");
    }

    #[test]
    fn a_file_that_cannot_be_created_is_named_in_the_command_that_creates_it() {
        let directory = TempDir::new();
        let config = directory.config(&settings("other.example", REUSED));
        let own = config.with_file_name("domains").join("example.com.env");
        std::fs::write(own.parent().unwrap(), "not a directory").unwrap();
        let mut window = open(&config, "active");
        window.state_mut().wizard.domain = "example.com".into();
        window.run();
        type_into(&mut window, Role::TextInput, "Inbox that receives the mail", "owner@example.net");
        type_into(&mut window, Role::PasswordInput, "Cloudflare API token", "synthetic-token");
        press(&mut window, START);
        press(&mut window, "Yes");
        window.get_by_label("Setup stopped");
        let command = format!("cmail --config '{}' --domain example.com config init in a terminal", own.display());
        assert!(shown(&window, &command), "{command}: {}", tree_text(&window).join("\n"));
    }

    #[test]
    fn a_domain_typed_over_another_keeps_the_focus_while_the_form_changes() {
        let directory = TempDir::new();
        let config = directory.config(&settings("example.com", REUSED));
        let mut window = open(&config, "active");
        let domain = |window: &Harness<'_, Window>| window.state().wizard.domain.clone();
        window.get_by_label(CONTINUE); // example.com has a file, so the form has fewer rows
        window.get_by_role_and_label(Role::TextInput, "Domain").focus();
        window.run();
        // As a user types: the form gains the rows of a new domain after the first character.
        for typed in ["demo.example", "example.com.au"] {
            window.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
            window.run();
            for letter in typed.chars() {
                window.event(egui::Event::Text(letter.to_string()));
                window.run();
            }
            assert_eq!(domain(&window), typed);
            assert!(window.get_by_role_and_label(Role::TextInput, "Domain").is_focused());
        }
    }

    /// A token saved for other domains, never shown.
    const REUSED: &str = "reused-token";

    /// A domain's own file beside the app's file at `config`, with `text` in it.
    fn domain_file(config: &Path, domain: &str, text: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = config.with_file_name("domains").join(format!("{domain}.env"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        path
    }

    /// The settings of a domain set up with `token`, or without one.
    fn settings(domain: &str, token: &str) -> String {
        let token = if token.is_empty() { String::new() } else { format!("CLOUDFLARE_API_TOKEN={token}\n") };
        format!("DOMAIN={domain}\nDEST_EMAIL=owner@example.net\n{token}")
    }

    #[test]
    fn a_new_domain_can_use_the_token_saved_for_other_domains_without_showing_it() {
        let directory = TempDir::new();
        let config = directory.config(&settings("other.example", REUSED));
        let third = domain_file(&config, "third.example", &settings("third.example", REUSED));
        domain_file(&config, "fourth.example", &settings("fourth.example", "fourth-token"));
        domain_file(&config, "fifth.example", &settings("fifth.example", ""));
        // Only CLOUDFLARE_API_TOKEN is offered, and only from a file that commands would use.
        domain_file(
            &config,
            "sixth.example",
            &format!("{}CF_SENDING_TOKEN=sending-token\n", settings("sixth.example", "")),
        );
        domain_file(&config, "seventh.example", &settings("other.example", "invalid-token"));
        let own = config.with_file_name("domains").join("example.com.env");
        let mut window = open(&config, "active");
        // Tall enough for the registrar choice, the token choices and the problem below the buttons.
        window.set_size(egui::vec2(720.0, 600.0));
        window.state_mut().wizard.domain = "example.com".into();
        window.run();
        type_into(&mut window, Role::TextInput, "Inbox that receives the mail", "owner@example.net");

        // One choice for each token, named by the domains that share it. A new token is the default.
        let shared = "Use the token saved for other.example, third.example";
        window.get_by_label(NEW_TOKEN);
        window.get_by_label(shared);
        window.get_by_label("Use the token saved for fourth.example");
        for (domain, why) in [
            ("fifth.example", "it has no token"),
            ("sixth.example", "a sending token is not offered"),
            ("seventh.example", "a file for another domain than its name is not used"),
        ] {
            assert_eq!(window.query_all_by_label(&format!("Use the token saved for {domain}")).count(), 0, "{why}");
        }
        assert!(!shown(&window, "sending-token") && !shown(&window, "invalid-token"));
        window.get_by_role_and_label(Role::PasswordInput, "Cloudflare API token");
        press(&mut window, START);
        window.get_by_label(TOKEN_NEEDED);
        assert_eq!(requests(&window), Vec::new());

        window.get_by_label(shared).click();
        window.run();
        assert!(window.query_by_role_and_label(Role::PasswordInput, "Cloudflare API token").is_none());
        assert!(shown(&window, "a token made for specific zones passes that check, then may fail at the zone step"));
        press(&mut window, PREVIEW);
        window.get_by_label("Preview ready: nothing was changed");
        assert!(!own.exists(), "Preview saves nothing");
        assert!(!shown(&window, REUSED), "the token is not shown in the preview");

        press(&mut window, START);
        window.get_by_label(&format!("Set up example.com with {}?", own.display()));
        assert!(!shown(&window, REUSED), "the token is not in the question");
        press(&mut window, "Yes");
        window.get_by_label("Receiving is set up");
        assert!(requests(&window).iter().any(|(request, _)| request == "GET /user/tokens/verify"));
        let saved = Config::saved(own).unwrap();
        assert_eq!((saved.get("DOMAIN"), saved.get("CLOUDFLARE_API_TOKEN")), ("example.com", REUSED));
        assert_eq!(std::fs::read_to_string(&config).unwrap(), settings("other.example", REUSED));
        assert_eq!(std::fs::read_to_string(&third).unwrap(), settings("third.example", REUSED));
        assert_eq!(window.state().wizard.token, "", "the token never went into the field");
        assert!(!shown(&window, REUSED), "the token is never shown");
    }

    #[test]
    fn a_saved_token_that_is_gone_is_not_used() {
        let directory = TempDir::new();
        let config = directory.config(&settings("other.example", REUSED));
        let mut window = open(&config, "active");
        window.state_mut().wizard.domain = "example.com".into();
        window.run();
        type_into(&mut window, Role::TextInput, "Inbox that receives the mail", "owner@example.net");
        window.get_by_label("Use the token saved for other.example").click();
        window.run();
        assert_eq!(window.state().wizard.reuse.as_deref(), Some("other.example"));

        // Removed before Start is pressed: the request refuses it instead of sending an empty token.
        std::fs::write(&config, settings("other.example", "")).unwrap();
        let problem = window.state().wizard.request(&config.clone().into(), false).err();
        assert_eq!(problem.as_deref(), Some(TOKEN_GONE));

        // The next frame no longer offers it, and a token must be typed.
        window.run();
        assert_eq!(window.state().wizard.reuse, None);
        assert_eq!(window.query_all_by_label(NEW_TOKEN).count(), 0, "nothing else is offered");
        window.get_by_role_and_label(Role::PasswordInput, "Cloudflare API token");
        press(&mut window, START);
        window.get_by_label(TOKEN_NEEDED);
        assert_eq!(requests(&window), Vec::new());
    }

    #[test]
    fn a_chosen_saved_token_survives_editing_the_domain() {
        let directory = TempDir::new();
        let config = directory.config(&settings("other.example", REUSED));
        let mut window = open(&config, "active");
        window.set_size(egui::vec2(720.0, 600.0));
        window.state_mut().wizard.domain = "example.com".into();
        window.run();
        type_into(&mut window, Role::TextInput, "Inbox that receives the mail", "owner@example.net");

        // A typed token is cleared once a saved one is chosen: the saved token is used, not the typed one.
        type_into(&mut window, Role::PasswordInput, "Cloudflare API token", "typed-before-choosing");
        window.get_by_label("Use the token saved for other.example").click();
        window.run();
        assert_eq!(window.state().wizard.reuse.as_deref(), Some("other.example"));
        assert_eq!(window.state().wizard.token, "", "the typed token is cleared when a saved one is chosen");

        // Editing the domain through a briefly invalid value keeps the choice.
        type_into(&mut window, Role::TextInput, "Domain", "example.");
        window.run();
        assert_eq!(
            window.state().wizard.reuse.as_deref(),
            Some("other.example"),
            "the choice survives a briefly invalid domain mid-edit"
        );

        // The domain valid again, the choice is still selected.
        type_into(&mut window, Role::TextInput, "Domain", "example.com");
        window.run();
        assert_eq!(window.state().wizard.reuse.as_deref(), Some("other.example"));

        // The saved token removed while the domain stays valid: the choice is dropped and the
        // screen says why, instead of silently switching back to a typed token.
        std::fs::write(&config, settings("other.example", "")).unwrap();
        window.run();
        assert_eq!(window.state().wizard.reuse, None, "the choice is dropped when the token is gone");
        assert!(shown(&window, TOKEN_GONE), "the screen says why the choice was dropped");
    }

    #[test]
    fn a_token_typed_after_a_stop_replaces_the_one_reused() {
        let directory = TempDir::new();
        let config = directory.config(&settings("other.example", REUSED));
        let own = config.with_file_name("domains").join("example.com.env");
        let mut window = open(&config, "active");
        window.state_mut().wizard.domain = "example.com".into();
        window.run();
        type_into(&mut window, Role::TextInput, "Inbox that receives the mail", "owner@example.net");
        window.get_by_label("Use the token saved for other.example").click();
        window.run();
        // Setup saved the reused token, then stopped, as at a zone the token cannot reach.
        domain_file(&config, "example.com", &format!("{}ADDRESSES=hello\n", settings("example.com", REUSED)));
        window.run();
        assert_eq!(window.state().wizard.reuse, None, "the domain has its own token now");
        // Chosen before the file changed, it is ignored when the form is used, without waiting for a frame.
        window.state_mut().wizard.reuse = Some("other.example".into());
        let Ok(Action::Run(request)) = window.state().wizard.request(&config.clone().into(), false) else {
            panic!("not a run")
        };
        assert_eq!(request.overrides.token, None, "the saved one is used, not the other domain's");
        let typed = "typed-token";
        type_into(&mut window, Role::PasswordInput, "Cloudflare API token (leave empty to use the saved one)", typed);
        press(&mut window, CONTINUE);
        press(&mut window, "Yes");
        window.get_by_label("Receiving is set up");
        assert_eq!(Config::saved(own).unwrap().get("CLOUDFLARE_API_TOKEN"), typed, "the typed token is used");
        assert_eq!(std::fs::read_to_string(&config).unwrap(), settings("other.example", REUSED));
    }

    #[test]
    fn a_saved_domain_without_a_token_may_use_another_domains() {
        let directory = TempDir::new();
        let text = settings("example.com", "");
        let config = directory.config(&text);
        let other = domain_file(&config, "other.example", &settings("other.example", REUSED));
        // Its own file in domains/ is unused, as the app's file is for the same domain: never offered.
        domain_file(&config, "example.com", &settings("example.com", "unused-token"));
        let mut window = open(&config, "active");
        window.get_by_label(CONTINUE);
        assert_eq!(window.query_all_by_label("Use the token saved for example.com").count(), 0);
        window.get_by_label("Use the token saved for other.example").click();
        window.run();
        press(&mut window, PREVIEW);
        window.get_by_label("Preview ready: nothing was changed");
        assert_eq!(std::fs::read_to_string(&config).unwrap(), text, "Preview saves nothing");
        assert_eq!(std::fs::read_to_string(&other).unwrap(), settings("other.example", REUSED));
        assert!(!shown(&window, REUSED), "the token is never shown");
    }

    #[test]
    fn a_form_that_cannot_be_used_says_why_and_keeps_what_was_typed() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let mut window = open(&config, "active");
        let domain_problem = "Enter the domain as a name such as example.com, without https:// or a path.";
        let addresses_problem = "Enter the addresses to create, separated by commas, such as hello,contact.";
        for (domain, inbox, addresses, problem) in [
            ("https://example.com/", "owner@example.net", "hello", domain_problem),
            ("../example.com", "owner@example.net", "hello", domain_problem),
            (
                "example.com",
                "not an inbox",
                "hello",
                "Enter the inbox that receives the mail, such as you@example.net.",
            ),
            ("example.com", "owner@example.net", "a,,b", addresses_problem),
            ("example.com", "owner@example.net", "", addresses_problem),
            ("example.com", "owner@example.net", "hello", TOKEN_NEEDED), // the token field is empty
        ] {
            window.state_mut().wizard.domain = domain.into();
            window.state_mut().wizard.inbox = inbox.into();
            window.state_mut().wizard.addresses = addresses.into();
            window.run();
            press(&mut window, START);
            window.get_by_label(problem);
            assert!(window.state().dialog.is_empty(), "{problem}");
            assert_eq!(window.get_by_role_and_label(Role::TextInput, "Domain").value().as_deref(), Some(domain));
            let typed = window.get_by_role_and_label(Role::TextInput, "Addresses to create, separated by commas");
            assert_eq!(typed.value().as_deref(), Some(addresses));
        }
        assert_eq!(requests(&window), Vec::new());
        assert_eq!(std::fs::read_dir(&directory.0).unwrap().count(), 0);
    }

    #[test]
    fn a_saved_domain_without_a_token_asks_for_one() {
        let directory = TempDir::new();
        let text = "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\n";
        let config = directory.config(text);
        let mut window = open(&config, "active");
        window.get_by_label(CONTINUE);
        let saved = "Cloudflare API token (leave empty to use the saved one)";
        assert_eq!(window.query_all_by_label(saved).count(), 0, "no token is saved");
        for button in [PREVIEW, CONTINUE] {
            press(&mut window, button);
            window.get_by_label(TOKEN_NEEDED);
            assert!(window.state().dialog.is_empty(), "{button}");
        }
        assert_eq!(requests(&window), Vec::new());
        assert_eq!(std::fs::read_to_string(&config).unwrap(), text);
        type_into(&mut window, Role::PasswordInput, "Cloudflare API token", "synthetic-token");
        press(&mut window, PREVIEW);
        window.get_by_label("Preview ready: nothing was changed");
        assert_eq!(std::fs::read_to_string(&config).unwrap(), text, "Preview saves nothing");

        // Once a token is saved, the field may stay empty.
        std::fs::write(&config, format!("{text}CLOUDFLARE_API_TOKEN=synthetic-token\n")).unwrap();
        window.state_mut().wizard.token.clear();
        window.run();
        window.get_by_role_and_label(Role::PasswordInput, saved);
        press(&mut window, PREVIEW);
        window.get_by_label("Preview ready: nothing was changed");
        assert!(!shown(&window, "synthetic-token"), "the token is never shown");
    }

    #[test]
    fn the_screen_scrolls_from_the_keyboard() {
        let directory = TempDir::new();
        let mut window = open(&directory.0.join("config.env"), "active");
        window.set_size(egui::vec2(720.0, 200.0));
        window.run();
        let top = |window: &Harness<'_, Window>| window.get_by_label(PREVIEW).rect().top();
        let start = top(&window);
        window.key_press(egui::Key::End);
        window.run();
        assert!(top(&window) < start, "End must bring the buttons into view");
        window.key_press(egui::Key::Home);
        window.run();
        assert_eq!(top(&window), start, "Home must scroll back to the top");
    }

    #[test]
    fn preview_and_setup_started_from_the_keyboard_keep_the_focus_on_the_screen() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let mut window = open(&config, "pending");
        fill(&mut window, "example.com");
        // By mouse, no button takes the focus.
        press(&mut window, PREVIEW);
        window.get_by_label("Preview ready: nothing was changed");
        assert!(!window.get_by_label(PREVIEW).is_focused());

        window.get_by_label(PREVIEW).focus();
        window.run();
        window.key_press(egui::Key::Enter);
        settle_until(&mut window, |window| !window.wizard.busy() && window.wizard.outcome.is_some());
        window.get_by_label("Preview ready: nothing was changed");
        assert!(window.get_by_label(PREVIEW).is_focused(), "Preview must get the focus back");

        window.get_by_label(START).focus();
        window.run();
        window.key_press(egui::Key::Enter);
        settle_until(&mut window, |window| !window.dialog.is_empty());
        window.run();
        assert!(window.get_by_label("No").is_focused(), "the question keeps its default");
        window.get_by_label("Yes").click();
        settle_until(&mut window, |window| window.wizard.waiting().is_some());
        window.run();
        assert!(window.get_by_label(CANCEL).is_focused(), "Cancel takes the focus while setup runs");
        window.key_press(egui::Key::Enter);
        settle_until(&mut window, |window| !window.wizard.busy());
        window.get_by_label("Setup stopped");
        assert!(window.get_by_label(CONTINUE).is_focused(), "the button pressed gets the focus back");
    }

    /// The Setup screen of the app opened without a file, where the default one is in `directory`; that file.
    fn open_default(directory: &TempDir, chosen: bool) -> (Harness<'static, Window>, PathBuf) {
        let environment = environment();
        std::env::set_var("XDG_CONFIG_HOME", &directory.0); // put back when the test ends
        let default = config::default_path();
        assert!(default.starts_with(&directory.0), "never the real one: {}", default.display());
        let home = Home::new(chosen.then(|| default.clone()));
        (open_home(environment, home, "active", Workers::default()), default)
    }

    #[test]
    fn a_fresh_start_creates_both_files_as_cmail_setup_does() {
        let directory = TempDir::new();
        let (mut window, env) = open_default(&directory, false);
        let store = env.with_file_name("domains.json");
        fill(&mut window, "example.com");
        press(&mut window, PREVIEW);
        window.get_by_label("Preview ready: nothing was changed");
        assert_eq!(std::fs::read_dir(&directory.0).unwrap().count(), 0, "Preview creates nothing");
        press(&mut window, START);
        window.get_by_label(&format!("Set up example.com with {}?", env.display()));
        assert_eq!(std::fs::read_dir(&directory.0).unwrap().count(), 0, "nothing before the answer");
        press(&mut window, "Yes");
        window.get_by_label("Receiving is set up");
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(store).unwrap()).unwrap();
        assert_eq!(saved["default"], "example.com");
        let record = &saved["domains"]["example.com"];
        assert_eq!((&record["destination"], &record["zone_id"]), (&json!("owner@example.net"), &json!(ZONE)));
        let tokens = config::read_file(&env).unwrap();
        assert_eq!(config::value_of(&tokens, "CLOUDFLARE_API_TOKEN"), "synthetic-token");
        assert_eq!(config::domain_settings(&tokens), Vec::<&str>::new(), "only tokens are in .env");
        assert!(!env.with_file_name("domains").exists());
        // The app goes on with the domain there.
        window.run();
        window.get_by_label(CONTINUE);
        assert_eq!(window.state().home.site().unwrap(), window.state().home.site_of("example.com"));
    }

    #[test]
    fn a_file_given_with_config_stays_one_file_also_at_the_default_location() {
        let directory = TempDir::new();
        let (mut window, env) = open_default(&directory, true);
        fill(&mut window, "example.com");
        press(&mut window, START);
        press(&mut window, "Yes");
        window.get_by_label("Receiving is set up");
        assert!(!env.with_file_name("domains.json").exists());
        assert_eq!(Config::saved(env).unwrap().get("DOMAIN"), "example.com");
    }

    /// The v0.8.0 layout is not a fresh start: a further domain gets a file of its own there.
    #[test]
    fn a_further_domain_at_the_default_location_gets_its_own_file() {
        let directory = TempDir::new();
        let other = settings("other.example", "synthetic-token");
        let env = crate::site::tests::private(&directory, "cmail/.env", &other);
        let (mut window, default) = open_default(&directory, false);
        assert_eq!(default, env);
        window.state_mut().wizard.domain = "example.com".into();
        window.run();
        type_into(&mut window, Role::TextInput, "Inbox that receives the mail", "owner@example.net");
        type_into(&mut window, Role::PasswordInput, "Cloudflare API token", "synthetic-token");
        press(&mut window, START);
        press(&mut window, "Yes");
        window.get_by_label("Receiving is set up");
        let own = env.with_file_name("domains").join("example.com.env");
        assert_eq!(Config::saved(own.clone()).unwrap().get("CF_ZONE_ID"), ZONE);
        let folder: Vec<_> =
            std::fs::read_dir(own.parent().unwrap()).unwrap().map(|file| file.unwrap().path()).collect();
        assert_eq!(folder, [own], "no other file is created");
        assert!(!env.with_file_name("domains.json").exists());
        assert_eq!(std::fs::read_to_string(&env).unwrap(), other, "the other domain's file is not changed");
    }

    #[test]
    fn a_domain_in_domains_json_is_continued_there() {
        let directory = TempDir::new();
        let record = json!({"destination": "owner@example.net", "addresses": ["hello"], "zone_id": ZONE});
        let other = json!({"destination": "other@example.net"});
        let store = json!({"version": 1, "default": "other.example",
            "domains": {"other.example": other, "example.com": record}});
        let env = crate::site::tests::split(&directory, "CLOUDFLARE_API_TOKEN=synthetic-token\n", &store);
        let mut window = open(&env, "active");
        window.get_by_label(START); // the form is empty, for another domain
        type_into(&mut window, Role::TextInput, "Domain", "example.com");
        window.get_by_label("This domain is in domains.json. Setup goes on with the inbox (owner@example.net) and the addresses (hello) saved there, and skips every step that is already done.");
        window.get_by_label(&format!(
            "To change them first, run cmail --config {} --domain example.com config set DEST_EMAIL you@example.net (or ADDRESSES hello,contact) in a terminal.",
            cmail::forward::quoted(&env.display().to_string())
        ));
        press(&mut window, CONTINUE);
        press(&mut window, "Yes");
        window.get_by_label("Receiving is set up");
        assert_eq!(writes(&window), [format!("POST /zones/{ZONE}/email/routing/rules")]);
        let sent = requests(&window);
        assert!(sent.iter().all(|(request, _)| request != "GET /accounts"), "no account was looked for");
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(directory.0.join("domains.json")).unwrap()).unwrap();
        assert_eq!((&saved["default"], &saved["domains"]["other.example"]), (&json!("other.example"), &other));
    }
}
