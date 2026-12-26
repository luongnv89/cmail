//! The Sending screen: Cloudflare Email Sending for one domain, the one whose plan is on screen, as
//! `cmail sending enable` and `cmail notify` do it.
//!
//! The screen first shows the read-only plan of `cmail sending enable --dry-run`: the DNS records
//! Cloudflare adds and what happens to DMARC, for the DMARC choice made on the screen. Nothing is
//! written before that plan is on screen. Enable sending then runs the core's own enable through
//! [`crate::runner`], so it asks what the CLI asks, each dialog showing what the core printed since
//! the previous one. It needs CF_SENDING_TOKEN set first, on the Settings
//! screen: without it the core would save a pasted token before it shows anything.
//!
//! A test message is sent as `cmail notify` sends it, which asks nothing. Once it has been sent, the
//! screen gives the crontab command that sends the same message, to copy. A message that cannot be
//! scheduled as typed — a line break in it, or a backslash right before a % — gets no command, and
//! the screen says why and what to change.

use crate::runner::{describe, AppWords, Operation, Workers};
use crate::site::Site;
use crate::State;
use cmail::context::Context;
use cmail::error::{Error, Result, Step, Words};
use cmail::forward::quoted;
use cmail::notify::{Notify, Options, Sent};
use cmail::output::Check;
use cmail::sending::{Dmarc, Enable, Plan};
use eframe::egui;
use egui::accesskit::{Live, Role};

/// The screen's buttons. A next step names Enable sending too.
pub const ENABLE: &str = "Enable sending";
pub const SEND: &str = "Send test message";
pub const COPY: &str = "Copy cron command";

/// A DMARC choice of `cmail sending enable --dmarc`: its name there, and what it does, in the CLI's
/// own words.
pub struct Choice {
    pub dmarc: Dmarc,
    pub name: &'static str,
    pub does: &'static str,
}

/// What to do when _dmarc has no record, as `--dmarc` offers it; the first is its default.
pub const CHOICES: [Choice; 3] = [
    Choice { dmarc: Dmarc::Auto, name: "auto", does: "Ask whether you send as @DOMAIN from Gmail or another service" },
    Choice {
        dmarc: Dmarc::Monitor,
        name: "none",
        does: "You add v=DMARC1; p=none; by hand; cmail waits for it before onboarding",
    },
    Choice { dmarc: Dmarc::Reject, name: "reject", does: "Cloudflare adds v=DMARC1; p=reject;" },
];

/// A test message as typed. An empty subject, recipient or sender takes the default `cmail notify`
/// takes: "cmail notification", DEST_EMAIL, and NOTIFY_FROM or the first address.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub subject: String,
    pub text: String,
    pub to: String,
    /// A local part: the message comes from it at the domain.
    pub from: String,
}

impl Default for Message {
    /// The test the core suggests once sending is enabled.
    fn default() -> Message {
        Message { subject: "cmail test".into(), text: "it works".into(), to: String::new(), from: String::new() }
    }
}

impl Message {
    /// The subject, recipient and sender given, without the spaces around them; None for each left
    /// empty.
    fn given(&self) -> [(&'static str, Option<String>); 3] {
        let given = |value: &str| Some(value.trim()).filter(|value| !value.is_empty()).map(str::to_string);
        [("--subject", given(&self.subject)), ("--to", given(&self.to)), ("--from", given(&self.from))]
    }

    /// The `cmail notify` arguments that send this message as the screen sends it.
    pub fn args(&self) -> Vec<String> {
        let mut args = vec!["notify".to_string()];
        for (flag, value) in self.given() {
            match value {
                // One word, so a value that starts like an option is still the value.
                Some(value) if value.starts_with('-') => args.push(format!("{flag}={value}")),
                Some(value) => args.extend([flag.to_string(), value]),
                None => {}
            }
        }
        // A message that starts like an option is still the message.
        if self.text.starts_with('-') {
            args.push("--".into());
        }
        args.push(self.text.clone());
        args
    }
}

/// Why no crontab command is offered for a message with a line break in it: cron would read the
/// rest of the line as standard input, not as part of the command.
const CRON_LINE_BREAK: &str =
    "a line break in the message would end the crontab line; remove it and send again to get a cron command";

/// Why no crontab command is offered for a message with a backslash right before a %: cron versions
/// disagree on whether that % is still escaped, which no offline test can settle, so no command is
/// offered rather than one that may send something other than the message typed.
const CRON_BACKSLASH_PERCENT: &str =
    "a backslash right before % cannot be escaped reliably in crontab; remove the backslash or the % and send again to get a cron command";

/// The crontab command that sends `message` as the screen sent it, for the domain of `site`, or why
/// none is offered. `cmail` is the program cron runs: give its full path, because cron runs with a
/// short PATH. The file is always named, because cron does not set XDG_CONFIG_HOME, and by its absolute
/// path, because cron would read a relative one from HOME, not from where the app ran. Every % is
/// escaped, because cron turns an unescaped one into a line break. A message with a line break, or with
/// a backslash right before a %, is declined with the reason instead: a line break would end the crontab
/// line, and cron versions disagree on whether a backslash before % leaves the % escaped.
pub fn cron(cmail: &str, site: &Site, message: &Message) -> std::result::Result<String, &'static str> {
    let path = std::path::absolute(site.file()).unwrap_or_else(|_| site.file().to_path_buf());
    let mut words = vec![cmail.to_string(), "--config".into(), path.display().to_string()];
    if site.is_split() {
        words.extend(["--domain".into(), site.domain().into()]); // the file does not say which one
    }
    words.extend(message.args());
    if words.iter().any(|word| word.contains(['\n', '\r'])) {
        return Err(CRON_LINE_BREAK);
    }
    if words.iter().any(|word| word.contains("\\%")) {
        return Err(CRON_BACKSLASH_PERCENT);
    }
    let plain = |word: &str| {
        !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_-./:@=+,".contains(&byte))
    };
    let words: Vec<String> = words.iter().map(|word| if plain(word) { word.clone() } else { quoted(word) }).collect();
    Ok(words.join(" ").replace('%', "\\%"))
}

/// The read-only plan for `dmarc`, as `cmail sending enable --dry-run --dmarc NAME` makes it.
pub(crate) fn plan(ctx: &Context<'_>, site: &Site, dmarc: Dmarc) -> Result<Plan> {
    Enable::load(site.source(), dmarc)?.with_cmail(site.program()).plan(ctx)
}

/// Onboard the domain as `cmail sending enable --dmarc NAME` does, then make the plan again. An
/// error when nothing was enabled.
pub(crate) fn enable(ctx: &Context<'_>, site: &Site, dmarc: Dmarc) -> Result<Result<Plan>> {
    Enable::load(site.source(), dmarc)?.with_cmail(site.program()).run_in(ctx)?;
    Ok(plan(ctx, site, dmarc))
}

/// Send `message` as `cmail notify` sends it: what Cloudflare answered, and the recipient.
pub(crate) fn notify(ctx: &Context<'_>, site: &Site, message: Message) -> Result<(Sent, String)> {
    let [(_, subject), (_, to), (_, from)] = message.given();
    let options = Options::new(subject, to, from)?;
    let notify = Notify::load(site.source(), options, message.text)?.with_cmail(site.program());
    let sent = notify.run_in(ctx)?;
    Ok((sent, notify.recipient().to_string()))
}

/// The plan's check named `name`, if it has one.
fn check<'a>(plan: &'a Plan, name: &str) -> Option<&'a Check> {
    plan.actions.iter().find(|check| check.name == name)
}

/// Whether Cloudflare already sends for the domain.
fn is_enabled(plan: &Plan) -> bool {
    check(plan, "sending").is_some_and(|check| check.state == "ready")
}

/// Why Enable sending cannot run on this plan, if it cannot.
fn refused(plan: &Plan) -> Option<String> {
    let state = |name| check(plan, name).map(|check| check.state.as_str());
    if state("config") == Some("blocked") {
        return Some(format!("{ENABLE} needs DOMAIN and CF_ZONE_ID set first, as the plan says."));
    }
    if state("token") != Some("ready") {
        let set = AppWords.step(&Step::Set("CF_SENDING_TOKEN"));
        return Some(format!(
            "{ENABLE} needs CF_SENDING_TOKEN, a sending-only Cloudflare token separate from CLOUDFLARE_API_TOKEN: set {set} first."
        ));
    }
    if is_enabled(plan) {
        return Some(format!("Email Sending is already enabled for {}.", plan.domain));
    }
    None
}

/// The screen's heading once the plan is read: the domain it is for.
fn heading(plan: &Plan) -> String {
    match plan.domain.as_str() {
        "" => "Sending (DOMAIN not set)".into(),
        domain => format!("Sending for {domain}"),
    }
}

/// The plan in one line, for the screen's status.
fn summary(plan: &Plan) -> String {
    let blocked = plan.actions.iter().find(|check| check.state == "blocked" && check.name != "dmarc");
    match (blocked, check(plan, "sending")) {
        (Some(blocked), _) => blocked.message.clone(),
        (None, Some(sending)) => sending.message.clone(),
        (None, None) => "Read-only Email Sending plan".into(),
    }
}

/// What the user asked for on the screen.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Asked {
    /// Another DMARC choice: the plan is made again for it.
    Choose,
    Enable,
    Send,
}

/// What the Sending screen shows, what has been typed into it, and what it is doing.
#[derive(Default)]
pub struct Page {
    /// The domain that the plan is for, or that is being read. Enable sending and the test message are for the
    /// same one, also when another domain is the default one by then.
    site: Option<Site>,
    /// None until the screen is first shown.
    plan: Option<State<Plan>>,
    /// Reading the plan.
    loading: Option<Operation<Plan>>,
    /// The DMARC choice, an index into [`CHOICES`].
    choice: usize,
    /// The choice the plan on screen, or the one being read, was made for.
    planned: usize,
    /// Enabling sending. Its value is the plan made again after it.
    enabling: Option<Operation<Result<Plan>>>,
    /// What the last Enable sending did.
    enabled: Option<Vec<String>>,
    /// What the plan says can have changed: Enable sending ended without a plan, but a _dmarc record was added, or the
    /// settings changed meanwhile. It is read again.
    reread: bool,
    message: Message,
    /// Sending a test message.
    sending: Option<Operation<(Sent, String)>>,
    /// The message being sent, and the domain it is sent for.
    outgoing: Option<(Message, Site)>,
    /// What the last test message did.
    sent: Option<Vec<String>>,
    /// The crontab command that sends the last message sent again, and whether it names cmail by
    /// its full path.
    cron: Option<(String, bool)>,
    /// Why no crontab command is offered for the last message sent, when none is.
    cron_declined: Option<&'static str>,
    copied: bool,
    /// The button that started the last enable or send.
    pressed: Option<&'static str>,
    /// An enable or a send has just ended: its button gets the keyboard back, and its outcome is
    /// scrolled into view. That waits until now, so the question asked first could take the keyboard.
    ended: bool,
}

impl Page {
    #[cfg(test)]
    pub fn subject(&self) -> &str {
        &self.message.subject
    }

    /// Enable sending with `run`.
    #[cfg(test)]
    pub fn enable_with(&mut self, run: Operation<Result<Plan>>) {
        self.enabling = Some(run);
    }

    /// What the last Enable sending did.
    #[cfg(test)]
    pub fn outcome(&self) -> Option<&Vec<String>> {
        self.enabled.as_ref()
    }

    /// The plan has not been read yet: the screen is shown for the first time.
    pub fn unread(&self) -> bool {
        self.plan.is_none()
    }

    /// Read the plan again when the screen is next shown, as after a setting was saved, or once what is being written
    /// has ended. What was typed stays; the last outcomes go, as what they say was missing may be set now.
    pub fn forget_plan(&mut self) {
        if self.writing() {
            self.reread = true;
        } else {
            // A plan that is being read is for the old settings.
            (self.plan, self.loading, self.enabled) = (None, None, None);
            self.forget_sent();
        }
    }

    /// Drop what the last test message did.
    fn forget_sent(&mut self) {
        (self.sent, self.cron, self.cron_declined, self.copied) = (None, None, None, false);
    }

    /// Read the plan of `site`, for the DMARC choice on screen. `keep` keeps the plan shown until the new
    /// one is read.
    pub fn load(&mut self, workers: &Workers, window: &egui::Context, site: Result<Site>, keep: bool) {
        if !keep || self.plan.is_none() {
            self.plan = Some(State::Loading);
        }
        self.planned = self.choice;
        let dmarc = CHOICES[self.choice].dmarc;
        self.site = site.as_ref().ok().cloned();
        self.loading = Some(Operation::load(workers, window, move |ctx| plan(ctx, &site?, dmarc)));
    }

    /// Something is running: the buttons are off until it ends.
    pub fn busy(&self) -> bool {
        self.loading.is_some() || self.writing()
    }

    /// Enabling or sending: the DMARC choice is off until it ends. Reading the plan leaves it on, so
    /// a choice made from the keyboard keeps the focus.
    pub fn writing(&self) -> bool {
        self.enabling.is_some() || self.sending.is_some()
    }

    /// What the operation in progress is waiting for, such as a _dmarc record added by hand.
    pub fn waiting(&self) -> Option<String> {
        let loading = self.loading.as_ref().and_then(Operation::waiting);
        loading.or_else(|| self.enabling.as_ref().and_then(Operation::waiting))
    }

    /// The lines Enable sending has reported since its last question, shown while it waits: what
    /// it waits for is often a record it printed just before waiting, and those lines would
    /// otherwise come only with the next question or the result.
    pub fn waiting_lines(&self) -> Vec<String> {
        match self.enabling.as_ref() {
            Some(operation) if operation.waiting().is_some() => operation.pending(),
            _ => Vec::new(),
        }
    }

    pub fn stop_waiting(&self) {
        self.loading.iter().for_each(Operation::stop_waiting);
        self.enabling.iter().for_each(Operation::stop_waiting);
        self.sending.iter().for_each(Operation::stop_waiting);
    }

    /// Take what has ended; true when Enable sending has, which can have saved a token. A question an operation asks
    /// joins the dialogs waiting.
    pub fn finished(&mut self, dialog: &mut crate::Dialogs) -> bool {
        if let Some(answer) = crate::finished(&mut self.loading, dialog) {
            let again = std::mem::take(&mut self.reread) && matches!(self.plan, Some(State::Loaded(_)));
            match answer {
                // The plan stays, so that what Enable sending did is still on screen.
                Err(error) if again => {
                    self.enabled.get_or_insert_default().push(format!("Could not read the plan again: {error}"));
                }
                answer => self.plan = Some(answer.map_or_else(State::Failed, State::Loaded)),
            }
        }
        let enabling = crate::ended(&mut self.enabling, dialog);
        let has_enabled = enabling.is_some();
        if let Some((answer, mut lines)) = enabling {
            self.ended = true;
            match answer {
                Ok(Ok(plan)) => self.plan = Some(State::Loaded(plan)),
                Ok(Err(error)) => lines.push(format!("Could not read the plan again: {}", describe(&error))),
                Err(error) => {
                    self.reread = true;
                    // Said in words, not by colour, and read out with the message.
                    let cue = if matches!(error, Error::Pending(..)) { "Action needed" } else { "Not enabled" };
                    lines.insert(0, format!("{cue}: {}", describe(&error)));
                }
            }
            self.enabled = Some(lines);
        }
        if let Some((answer, mut lines)) = crate::ended(&mut self.sending, dialog) {
            self.ended = true;
            let outgoing = self.outgoing.take();
            match answer {
                Ok((sent, to)) => {
                    let id = sent.message_id.as_deref().unwrap_or("unknown");
                    lines.insert(0, format!("Sent (message_id {id}) to {to}"));
                    let (cmail, full) = match cmail::find_in_path("cmail") {
                        Some(found) => (found.display().to_string(), true),
                        None => ("cmail".to_string(), false),
                    };
                    if let Some((message, site)) = outgoing {
                        match cron(&cmail, &site, &message) {
                            Ok(line) => {
                                self.cron = Some((line, full));
                                self.cron_declined = None;
                            }
                            Err(reason) => {
                                self.cron = None;
                                self.cron_declined = Some(reason);
                            }
                        }
                    } else {
                        self.cron = None;
                    }
                }
                Err(error) => lines.insert(0, format!("Not sent: {}", describe(&error))),
            }
            self.sent = Some(lines);
        }
        has_enabled
    }

    /// Start what the user asked for, unless something is running.
    fn start(&mut self, asked: Asked, workers: &Workers, window: &egui::Context) {
        if self.busy() {
            return;
        }
        let Some(site) = self.site.clone() else { return }; // no plan was read, so there is nothing to act on
        match asked {
            Asked::Choose => {
                if self.choice != self.planned {
                    self.enabled = None; // it was about the other choice
                }
                self.load(workers, window, Ok(site), true)
            }
            Asked::Enable => {
                // The last outcome goes, so a screen reader does not read it out again with the question.
                (self.enabled, self.pressed) = (None, Some(ENABLE));
                if self.cron.is_none() && self.cron_declined.is_none() {
                    self.forget_sent(); // a message that was not sent may be sent after this
                }
                let dmarc = CHOICES[self.choice].dmarc;
                self.enabling = Some(Operation::start(workers, window, move |ctx| enable(ctx, &site, dmarc)));
            }
            Asked::Send => {
                self.forget_sent();
                self.pressed = Some(SEND);
                let message = self.message.clone();
                self.outgoing = Some((message.clone(), site.clone()));
                self.sending = Some(Operation::start(workers, window, move |ctx| notify(ctx, &site, message)));
            }
        }
    }

    /// Draw the Sending screen and start what the user asks for; true when the user asked to reload.
    pub fn view(&mut self, ui: &mut egui::Ui, refocus: &mut bool, workers: &Workers) -> bool {
        let words = crate::Words {
            loading: ("Sending", "Reading the Email Sending plan…"),
            failed: "Could not read the Email Sending plan",
        };
        let mut asked = None;
        let (busy, writing) = (self.busy(), self.writing());
        // The buttons are off while the plan is read again, so the keyboard waits for that too.
        let ended = self.pressed.filter(|_| self.ended && !self.reread);
        let waiting_lines = self.waiting_lines();
        let Page { plan, choice, planned, enabled, message, sent, cron, cron_declined, copied, .. } = self;
        let reload = crate::screen(
            ui,
            plan.as_ref().unwrap_or(&State::Loading),
            false,
            refocus,
            words,
            |plan| (heading(plan), summary(plan)),
            |ui, plan| {
                crate::page(ui, "sending", |ui| {
                    let mut form = Form {
                        choice,
                        planned: *planned,
                        enabled,
                        waiting_lines: &waiting_lines,
                        message,
                        sent,
                        cron,
                        cron_declined,
                        copied,
                        busy,
                        writing,
                        ended,
                    };
                    asked = form.view(ui, plan);
                    // Page Up, Page Down, Home, End, Left and Right, unless a text field has the keyboard.
                    crate::scroll_with_keys(ui);
                });
            },
        );
        self.ended &= self.reread;
        // A choice made while the plan was being read is planned once that read has ended, so Enable
        // sending is only ever offered with the plan of the choice on screen.
        let asked = asked.or((self.choice != self.planned || self.reread).then_some(Asked::Choose));
        if let Some(asked) = asked {
            self.start(asked, workers, ui.ctx());
        }
        reload
    }
}

/// The parts of the page the screen draws below its heading.
struct Form<'a> {
    choice: &'a mut usize,
    planned: usize,
    enabled: &'a Option<Vec<String>>,
    /// The lines the waiting enable has reported since its last question.
    waiting_lines: &'a [String],
    message: &'a mut Message,
    sent: &'a Option<Vec<String>>,
    cron: &'a Option<(String, bool)>,
    /// Why no crontab command is offered for the last message sent, when none is.
    cron_declined: &'a Option<&'static str>,
    copied: &'a mut bool,
    busy: bool,
    /// Enabling or sending.
    writing: bool,
    /// The button whose enable or send has just ended.
    ended: Option<&'static str>,
}

impl Form<'_> {
    fn view(&mut self, ui: &mut egui::Ui, plan: &Plan) -> Option<Asked> {
        let enabled = is_enabled(plan);
        if enabled {
            crate::subheading(ui, "Email Sending is enabled");
            ui.label("There is nothing left to enable: send a test message below.");
        } else {
            crate::subheading(ui, "What enabling sending does");
            ui.label(
                "Nothing has been written yet: this is the read-only plan, as cmail sending enable --dry-run shows it.",
            );
        }
        ui.add_space(4.0);
        table(ui, &plan.actions);
        ui.add_space(8.0);
        // The DMARC choice is for enabling: it changes nothing any more.
        let mut asked = if enabled { None } else { self.dmarc(ui) };
        ui.add_space(4.0);
        let refused = refused(plan);
        let ready = refused.is_none() && !self.busy && self.planned == *self.choice;
        let enable = crate::theme::primary_enabled(ui, ready, ENABLE);
        // Once sending is enabled, Enable sending stays off: the keyboard goes to the next step instead.
        let send_focus = match self.ended {
            Some(ENABLE) if ready => {
                enable.request_focus();
                false
            }
            ended => ended.is_some(),
        };
        if enable.clicked() {
            asked = Some(Asked::Enable);
        }
        if let Some(refused) = refused {
            ui.label(refused);
        } else if self.busy {
            ui.label("The buttons are off until the operation in progress ends.");
        }
        // While Enable sending waits for something such as a _dmarc record added by hand, what it
        // reported since its last question — the record to add — stays on screen.
        for line in self.waiting_lines {
            ui.label(line);
        }
        let shown = announce(ui, self.enabled);
        if self.ended == Some(ENABLE) {
            reveal(ui, shown);
        }
        ui.add_space(8.0);
        ui.separator();
        asked.or(self.test(ui, send_focus))
    }

    /// The DMARC choices; Choose when the user picked another one.
    fn dmarc(&mut self, ui: &mut egui::Ui) -> Option<Asked> {
        crate::subheading(ui, "When _dmarc has no record");
        let mut chose = None;
        ui.add_enabled_ui(!self.writing, |ui| {
            for (index, option) in CHOICES.iter().enumerate() {
                if ui.radio_value(self.choice, index, format!("{}: {}", option.name, option.does)).changed() {
                    chose = Some(Asked::Choose);
                }
            }
        });
        chose
    }

    /// The test message and, once one has been sent, the cron command that sends it again. `focus`
    /// gives Send test message the keyboard.
    fn test(&mut self, ui: &mut egui::Ui, focus: bool) -> Option<Asked> {
        crate::subheading(ui, "Test message");
        ui.label("Sent as cmail notify sends it, to your own verified inbox. It asks nothing first.");
        let fields = [
            ("Subject", &mut self.message.subject, "cmail notification"),
            ("Message", &mut self.message.text, "it works"),
            ("To", &mut self.message.to, "DEST_EMAIL"),
            ("From (a local part such as hello)", &mut self.message.from, "NOTIFY_FROM, else the first address"),
        ];
        for (name, value, hint) in fields {
            let label = ui.label(name);
            let layouter = &mut crate::theme::field_text;
            let field = egui::TextEdit::singleline(value).hint_text(hint).desired_width(f32::INFINITY);
            ui.add(field.layouter(layouter)).labelled_by(label.id);
        }
        let send = crate::theme::primary_enabled(ui, !self.busy, SEND);
        if focus {
            send.request_focus();
        }
        let mut shown = announce(ui, self.sent);
        if let Some((line, full)) = self.cron {
            ui.add_space(8.0);
            let about = ui.label(
                "The cron command that sends this message again. Put a schedule such as 0 8 * * * before it in crontab -e:",
            );
            shown = shown.union(about.rect).union(ui.label(egui::RichText::new(line).monospace()).rect);
            if !*full {
                let hint =
                    "cmail is not on this app's PATH, and cron runs with a short one: write cmail's full path instead.";
                shown = shown.union(live(ui, hint).rect);
            }
            let copy = ui.button(COPY);
            shown = shown.union(copy.rect);
            if copy.clicked() {
                ui.ctx().copy_text(line.clone());
                *self.copied = true;
            }
            if *self.copied {
                live(ui, "Copied.");
            }
        } else if let Some(reason) = self.cron_declined {
            ui.add_space(8.0);
            let why = live(ui, &format!("This message cannot be scheduled as typed: {reason}."));
            shown = shown.union(why.rect);
        }
        if self.ended == Some(SEND) {
            reveal(ui, shown);
        }
        send.clicked().then_some(Asked::Send)
    }
}

/// An outcome's lines, read out when they appear; where they are.
fn announce(ui: &mut egui::Ui, lines: &Option<Vec<String>>) -> egui::Rect {
    lines.iter().flatten().map(|line| live(ui, line).rect).fold(egui::Rect::NOTHING, egui::Rect::union)
}

/// A line a screen reader reads out when it appears or changes.
fn live(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let label = ui.label(text);
    ui.ctx().accesskit_node_builder(label.id, |node| node.set_live(Live::Polite));
    label
}

/// Scroll what an operation that has just ended reported into view, if it reported anything.
fn reveal(ui: &egui::Ui, shown: egui::Rect) {
    if shown.is_positive() {
        ui.scroll_to_rect(shown, None);
    }
}

/// The plan's checks as a table: each check, its result, and what to do next. The results and next
/// steps wrap, so the table stays in the window.
fn table(ui: &mut egui::Ui, checks: &[Check]) {
    let wrapped = |ui: &egui::Ui, text: &str, width: f32| {
        egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Wrap), width, egui::TextStyle::Body)
    };
    let width = |text: &str| wrapped(ui, text, f32::INFINITY).size().x;
    let names = checks.iter().map(|check| width(&check.name)).fold(width("Check"), f32::max);
    let rest = ((ui.available_width() - names - 2.0 * 24.0) / 2.0).max(160.0);
    egui::Grid::new("sending plan").num_columns(3).spacing([24.0, 8.0]).show(ui, |ui| {
        ui.ctx().accesskit_node_builder(ui.unique_id(), |node| {
            node.set_role(Role::Table);
            node.set_label("Email Sending plan");
            node.set_row_count(checks.len() + 1);
            node.set_column_count(3);
        });
        let titles = ["Check", "Result", "Next step"].map(|title| crate::theme::strong(title).into());
        crate::table_row(ui, 0, Role::ColumnHeader, titles);
        for (index, check) in checks.iter().enumerate() {
            let result = format!("{}: {}", check.state, check.message);
            let result = crate::theme::wrapped(ui, crate::theme::toned(result), rest).into();
            let next = crate::theme::wrapped(ui, next_step(ui, &check.next), rest).into();
            let cells = [check.name.as_str().into(), result, next];
            crate::table_row(ui, index + 1, Role::Cell, cells);
        }
    });
}

/// What the plan's next steps run after `cmail`, `--config FILE` and `--domain NAME`. A command ends where
/// one of these does; the words around it ("Run", "first.", "in a terminal") are not part of it.
const COMMANDS: [&str; 3] = ["config set CF_SENDING_TOKEN --stdin", "sending enable", "setup"];

/// Where `text` names a cmail command, as byte ranges from "cmail" to the end of the command.
fn commands(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(offset) = text[from..].find("cmail ") {
        let start = from + offset;
        from = start + "cmail".len();
        if text[..start].ends_with(|c: char| !c.is_whitespace()) {
            continue;
        }
        let mut end = from;
        for option in [" --config ", " --domain "] {
            if let Some(rest) = text[end..].strip_prefix(option) {
                end += option.len() + word(rest);
            }
        }
        let tail = text[end..].strip_prefix(' ').and_then(|rest| {
            COMMANDS.into_iter().find(|command| {
                rest.strip_prefix(command)
                    .is_some_and(|after| !after.starts_with(|c: char| c.is_alphanumeric() || c == '-'))
            })
        });
        if let Some(command) = tail {
            end += 1 + command.len();
            found.push(start..end);
            from = end;
        }
    }
    found
}

/// The length of the shell word `text` starts with, such as a path `quoted` wrote: 'a b'\''s.env'.
fn word(text: &str) -> usize {
    let mut quoted = false;
    let mut chars = text.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '\'' => quoted = !quoted,
            '\\' if !quoted => {
                chars.next();
            }
            ' ' if !quoted => return at,
            _ => {}
        }
    }
    text.len()
}

/// A next step with the commands it names in Plex Mono, as the cron command is, and the rest as
/// body text. The text itself is the step's, unchanged.
fn next_step(ui: &egui::Ui, text: &str) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let mut append = |part: egui::RichText| {
        part.append_to(&mut job, ui.style(), egui::FontSelection::Default, egui::Align::Center);
    };
    let mut at = 0;
    for command in commands(text) {
        append(egui::RichText::new(&text[at..command.start]));
        append(crate::theme::mono(&text[command.clone()]));
        at = command.end;
    }
    append(egui::RichText::new(&text[at..]));
    job
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::runner::tests::{done, question, serving, Log, Reply, ACCOUNT, ZONE};
    use crate::runner::{Answer, Kind};
    use crate::site::tests::site;
    use crate::tests::{environment, Environment, Silent, TempDir};
    use cmail::sending::DmarcState;
    use egui_kittest::{
        kittest::{NodeT, Queryable},
        Harness,
    };
    use serde_json::{json, Value};
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    /// The public DNS request for example.com's DMARC record.
    pub const DOH: &str = "GET /dns-query?name=_dmarc.example.com&type=TXT";
    /// Where Cloudflare lists the domains onboarded to Email Sending.
    pub fn subdomains() -> String {
        format!("/zones/{ZONE}/email/sending/subdomains")
    }

    /// Public DNS has no _dmarc record for example.com.
    pub fn missing() -> Reply {
        Reply::Raw(json!({"Status": 3}))
    }

    /// Public DNS has a p=none _dmarc record for example.com.
    pub fn present() -> Reply {
        Reply::Raw(json!({"Status": 0, "Answer": [{"type": 16, "data": "\"v=DMARC1; p=none;\""}]}))
    }

    /// Cloudflare and public DNS for example.com. Email Sending lists the domain once it is onboarded,
    /// or from the start when `onboarded`; `dmarc` answers the _dmarc lookups in turn. The account has
    /// owner@example.net verified, and a message sent to it is delivered.
    pub fn routes(dmarc: Vec<Reply>, onboarded: bool) -> HashMap<String, Vec<Reply>> {
        let entry = json!({"name": "example.com", "enabled": true, "id": "s1"});
        let subdomains = subdomains();
        let listed = Reply::Result(json!([entry]));
        let lists = match onboarded {
            true => listed,
            false => Reply::Changes {
                after: format!("POST {subdomains}"),
                before: Box::new(Reply::Result(json!([]))),
                then: Box::new(listed),
            },
        };
        let record = json!({"type": "MX", "name": "cf-bounce.example.com", "content": "route1.mx.cloudflare.net", "priority": 10});
        let verified = json!({"email": "owner@example.net", "verified": "2026-01-01T00:00:00Z"});
        let delivered = json!({"message_id": "m1", "delivered": ["owner@example.net"], "queued": []});
        HashMap::from([
            (format!("GET {subdomains}?per_page=50&page=1"), vec![lists]),
            (format!("POST {subdomains}"), vec![Reply::Result(entry)]),
            (format!("GET {subdomains}/s1/dns"), vec![Reply::Result(json!([record]))]),
            (DOH.to_string(), dmarc),
            (
                format!("GET /accounts/{ACCOUNT}/email/routing/addresses?per_page=50&page=1"),
                vec![Reply::Result(json!([verified]))],
            ),
            (format!("POST /accounts/{ACCOUNT}/email/sending/send"), vec![Reply::Result(delivered)]),
        ])
    }

    /// example.com's file, ready for sending once `token` sets CF_SENDING_TOKEN.
    pub fn file(token: bool) -> String {
        let token = if token { "CF_SENDING_TOKEN=synthetic-sending-token\n" } else { "" };
        format!(
            "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\n\
             CLOUDFLARE_API_TOKEN=synthetic-token\nCF_ZONE_ID={ZONE}\nCF_ACCOUNT_ID={ACCOUNT}\n{token}"
        )
    }

    /// Serve `routes`, and point both Cloudflare and public DNS at them.
    pub fn serve(routes: HashMap<String, Vec<Reply>>) -> (Log<String>, Log<(String, String)>) {
        let (url, requests, bodies) = serving(routes);
        std::env::set_var("CMAIL_CF_API", &url);
        std::env::set_var("CMAIL_DOH_URL", format!("{url}/dns-query"));
        (requests, bodies)
    }

    fn writes(requests: &Log<String>) -> Vec<String> {
        requests.lock().unwrap().iter().filter(|request| !request.starts_with("GET ")).cloned().collect()
    }

    #[test]
    fn the_records_and_the_dmarc_outcome_come_with_the_question_and_nothing_is_written_before_yes() {
        for answer in [Answer::No, Answer::Yes] {
            let _environment = environment();
            crate::drop_exported_settings();
            let (requests, _) = serve(routes(vec![missing()], false));
            let directory = TempDir::new();
            let path = directory.config(&file(true));
            let operation = Operation::start(&Workers::default(), &egui::Context::default(), move |ctx| {
                enable(ctx, &site(path), Dmarc::Reject)
            });
            let asked = question(&operation);
            let shown = asked.shown.join("\n");
            for text in [
                "Cloudflare Email Sending adds these DNS records for example.com:",
                "MX    cf-bounce.example.com  route1.mx.cloudflare.net",
                "TXT   cf-bounce._domainkey.example.com  DKIM public key generated by Cloudflare",
                "DMARC: _dmarc.example.com is missing, so Cloudflare will add TXT _dmarc v=DMARC1; p=reject;",
            ] {
                assert!(shown.contains(text), "{answer:?}: {text} in\n{shown}");
            }
            let onboard = "Onboard example.com to Cloudflare Email Sending (Cloudflare adds v=DMARC1; p=reject;)?";
            assert_eq!(asked.kind, Kind::Confirm(onboard.into()));
            assert_eq!(writes(&requests), Vec::<String>::new(), "nothing is written before the answer");
            asked.answer(answer.clone());
            let (result, lines) = done(&operation);
            if answer == Answer::No {
                let error = result.expect_err("no writes nothing");
                assert!(describe(&error).starts_with("cancelled — nothing was changed"), "{}", describe(&error));
                assert_eq!(writes(&requests), Vec::<String>::new());
                continue;
            }
            let plan = result.unwrap().unwrap();
            assert_eq!(writes(&requests), [format!("POST {}", subdomains())]);
            assert!(lines.iter().any(|line| line.starts_with("Email Sending enabled for example.com")), "{lines:?}");
            let sending = check(&plan, "sending").unwrap();
            assert_eq!(
                (sending.state.as_str(), sending.message.as_str()),
                ("ready", "sending already enabled for example.com")
            );
        }
    }

    #[test]
    fn none_waits_for_a_record_added_by_hand_and_stopping_writes_nothing() {
        let _environment = environment();
        crate::drop_exported_settings();
        let (requests, _) = serve(routes(vec![missing()], false));
        let directory = TempDir::new();
        let path = directory.config(&file(true));
        let operation = Operation::start(&Workers::default(), &egui::Context::default(), move |ctx| {
            enable(ctx, &site(path), Dmarc::Monitor)
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while operation.waiting().is_none() {
            assert!(Instant::now() < deadline, "none mode never waited for the record");
            std::thread::sleep(Duration::from_millis(5));
        }
        operation.stop_waiting();
        let (result, lines) = done(&operation);
        assert!(matches!(result, Err(Error::Cancelled(_))), "{:?}", result.map(|_| ()));
        let lines = lines.join("\n");
        assert!(lines.contains("Add this record in Cloudflare > example.com > DNS > Records"), "{lines}");
        assert!(lines.contains("Type: TXT   Name: _dmarc   Content: v=DMARC1; p=none;"), "{lines}");
        assert_eq!(writes(&requests), Vec::<String>::new());
    }

    #[test]
    fn the_cron_command_names_the_file_and_escapes_what_cron_and_the_shell_would_change() {
        let path = site("/home/me/My mail/it's.env");
        let message = Message {
            subject: " Disk 90% full ".into(),
            text: "it's done".into(),
            to: "".into(),
            from: "alerts".into(),
        };
        assert_eq!(
            cron("/usr/local/bin/cmail", &path, &message),
            Ok(
                r"/usr/local/bin/cmail --config '/home/me/My mail/it'\''s.env' notify --subject 'Disk 90\% full' --from alerts 'it'\''s done'".to_string()
            )
        );
        let message = Message { text: "-1 day".into(), ..Message::default() };
        assert_eq!(
            cron("cmail", &site("/c.env"), &message),
            Ok("cmail --config /c.env notify --subject 'cmail test' -- '-1 day'".to_string())
        );
        let message = Message { subject: "-1 day".into(), from: "--to".into(), ..Message::default() };
        assert_eq!(
            cron("cmail", &site("/c.env"), &message),
            Ok("cmail --config /c.env notify '--subject=-1 day' --from=--to 'it works'".to_string())
        );
        let message = Message { text: "two\nlines".into(), ..Message::default() };
        assert_eq!(
            cron("cmail", &site("/c.env"), &message),
            Err(CRON_LINE_BREAK),
            "a line break would end the crontab line"
        );
    }

    #[test]
    fn a_message_takes_the_defaults_cmail_notify_takes_for_what_is_left_empty() {
        assert_eq!(Message::default().args(), ["notify", "--subject", "cmail test", "it works"]);
        let message =
            Message { subject: " ".into(), text: "done".into(), to: " me@example.net ".into(), from: "".into() };
        assert_eq!(message.args(), ["notify", "--to", "me@example.net", "done"]);
    }

    #[test]
    fn the_commands_in_a_next_step_are_set_in_mono_and_the_text_is_unchanged() {
        let path = "cmail --config '/home/me/it'\\''s mail.env'";
        let text = format!(
            "Run {path} sending enable in a terminal to create one, or cmail config set CF_SENDING_TOKEN --stdin."
        );
        let shown = text.clone();
        let mut window = crate::theme::harness().build_ui_state(
            move |ui, job: &mut Option<egui::text::LayoutJob>| *job = Some(next_step(ui, &shown)),
            None,
        );
        window.run();
        let job = window.state().clone().unwrap();
        assert_eq!(job.text, text);
        let mono: Vec<&str> = job
            .sections
            .iter()
            .filter(|section| section.format.font_id.family == egui::FontFamily::Monospace)
            .map(|section| &job.text[section.byte_range.start.0..section.byte_range.end.0])
            .collect();
        assert_eq!(mono, [format!("{path} sending enable").as_str(), "cmail config set CF_SENDING_TOKEN --stdin"]);
        assert_eq!(commands("Run cmail setup first.").first(), Some(&(4..15)));
        let split = format!("{path} --domain example.com sending enable");
        assert_eq!(commands(&split).first(), Some(&(0..split.len())), "as it is named with domains.json");
        assert!(commands("Add TXT _dmarc v=DMARC1; p=none; in Cloudflare DNS, then rerun.").is_empty());
        assert!(commands("Run mycmail setup, or cmail setupx.").is_empty(), "only cmail's own commands");
    }

    /// A plan for example.com, read as the screen reads it, with or without a sending token.
    fn read_plan(token: bool, dmarc: Dmarc) -> Plan {
        let _environment = environment();
        crate::drop_exported_settings();
        serve(routes(vec![missing()], false));
        let directory = TempDir::new();
        plan(&Context::new(&Silent), &site(directory.config(&file(token))), dmarc).unwrap()
    }

    /// The screen with `plan` read, drawn as the app draws it but starting nothing.
    fn drawn(plan: Plan) -> Harness<'static, Page> {
        shown(Page { plan: Some(State::Loaded(plan)), ..Page::default() })
    }

    /// `page`, drawn as the app draws it but starting nothing.
    fn shown(page: Page) -> Harness<'static, Page> {
        let mut harness = crate::theme::harness().build_ui_state(
            |ui, page: &mut Page| {
                page.view(ui, &mut false, &Workers::default());
            },
            page,
        );
        harness.set_size(egui::vec2(720.0, 600.0));
        harness.run();
        harness
    }

    #[test]
    fn the_plan_shows_the_records_and_the_dmarc_outcome_before_anything_can_be_enabled() {
        let plan = read_plan(false, Dmarc::Reject);
        assert!(matches!(plan.dmarc, Some(DmarcState::Missing)));
        let window = drawn(plan);
        window.get_by_label("Sending for example.com");
        let table = window.get_by_label("Email Sending plan").accesskit_node();
        assert_eq!(table.role(), Role::Table);
        for text in [
            "planned: Cloudflare adds MX and SPF TXT on cf-bounce.example.com and DKIM TXT on cf-bounce._domainkey.example.com.",
            "planned: Cloudflare adds v=DMARC1; p=reject; and mail other services send as @example.com will bounce.",
            "blocked: CF_SENDING_TOKEN is not set.",
        ] {
            window.get_by_label(text);
        }
        assert!(window.get_by_label(ENABLE).accesskit_node().is_disabled(), "no token, no Enable");
        window.get_by_label(
            "Enable sending needs CF_SENDING_TOKEN, a sending-only Cloudflare token separate from CLOUDFLARE_API_TOKEN: set CF_SENDING_TOKEN on the Settings screen first.",
        );
        for choice in &CHOICES {
            window.get_by_label(&format!("{}: {}", choice.name, choice.does));
        }
    }

    #[test]
    fn with_the_token_set_enable_is_offered_for_the_plan_on_screen() {
        let window = drawn(read_plan(true, Dmarc::Auto));
        window.get_by_label("ready: CF_SENDING_TOKEN is set, separate from CLOUDFLARE_API_TOKEN.");
        window.get_by_label(
            "manual: _dmarc.example.com is missing; a real run asks whether you send as @example.com elsewhere.",
        );
        assert!(!window.get_by_label(ENABLE).accesskit_node().is_disabled());
    }

    #[test]
    fn a_saved_setting_has_the_plan_read_again_or_once_what_is_written_has_ended() {
        let mut page = Page { plan: Some(State::Loaded(read_plan(false, Dmarc::Auto))), ..Page::default() };
        page.message.subject = "typed".into();
        page.sent = Some(vec!["Not sent: CF_SENDING_TOKEN is not set".into()]);
        page.enabled = Some(vec!["Not enabled: CF_SENDING_TOKEN is not set".into()]);
        page.forget_plan();
        assert!(page.unread(), "read again when next shown");
        assert!(page.sent.is_none() && page.enabled.is_none(), "what the old settings gave is gone");
        assert_eq!(page.message.subject, "typed");
        let mut page = Page { plan: Some(State::Loaded(read_plan(false, Dmarc::Auto))), ..Page::default() };
        page.loading = Some(Operation::start(&Workers::default(), &egui::Context::default(), |_| Err(Error::Exit(1))));
        page.forget_plan();
        assert!(page.unread() && !page.busy(), "a plan that is being read is for the old settings");
        page.plan = Some(State::Loaded(read_plan(false, Dmarc::Auto)));
        page.enabling = Some(Operation::start(&Workers::default(), &egui::Context::default(), |_| Err(Error::Exit(1))));
        page.forget_plan();
        assert!(!page.unread() && page.busy() && page.reread, "the plan stays until that has ended");
    }

    #[test]
    fn the_cron_command_names_a_relative_file_by_its_absolute_path() {
        let sent = Sent { message_id: Some("m1".into()), delivered: Vec::new(), queued: Vec::new() };
        let mut page = Page {
            outgoing: Some((Message::default(), site("relative.env"))),
            sending: Some(Operation::start(&Workers::default(), &egui::Context::default(), move |_| {
                Ok((sent, "owner@example.net".to_string()))
            })),
            ..Page::default()
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while page.busy() {
            page.finished(&mut crate::Dialogs::new());
            assert!(Instant::now() < deadline, "the send never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
        let (line, _) = page.cron.expect("a cron command once the message is sent");
        let absolute = std::path::absolute("relative.env").unwrap();
        assert!(absolute.is_absolute());
        assert!(line.contains(&absolute.display().to_string()), "{line}");
        assert!(!line.contains(" relative.env "), "{line}");
    }

    #[test]
    fn the_cron_commands_path_hint_and_copied_are_read_out() {
        let plan = read_plan(true, Dmarc::Auto);
        let line = "cmail --config /c.env notify 'it works'".to_string();
        let window =
            shown(Page { plan: Some(State::Loaded(plan)), cron: Some((line, false)), copied: true, ..Page::default() });
        for text in [
            "cmail is not on this app's PATH, and cron runs with a short one: write cmail's full path instead.",
            "Copied.",
        ] {
            assert_eq!(window.get_by_label(text).accesskit_node().live(), Live::Polite, "{text}");
        }
    }

    #[test]
    fn the_plan_scrolls_from_the_keyboard_down_and_sideways() {
        let mut window = drawn(read_plan(true, Dmarc::Auto));
        window.set_size(egui::vec2(360.0, 300.0));
        window.run();
        let top = |window: &Harness<'_, Page>| window.get_by_label(SEND).rect().top();
        let right = |window: &Harness<'_, Page>| {
            window.get_by_label("Pass --dmarc none or --dmarc reject to decide now.").rect().right()
        };
        let (start, wide) = (top(&window), right(&window));
        assert!(wide > 352.0, "the window must be too narrow for every column: {wide}");
        window.key_press(egui::Key::End);
        window.run();
        assert!(top(&window) < start, "End must scroll down from {start}");
        window.key_press(egui::Key::Home);
        window.run();
        assert_eq!(top(&window), start, "Home must scroll back up");
        window.key_press(egui::Key::ArrowRight);
        window.run();
        assert!(right(&window) < wide, "Right must scroll sideways");

        // A text field keeps its keys: End moves its cursor, not the screen.
        let mut window = drawn(read_plan(true, Dmarc::Auto));
        window.set_size(egui::vec2(360.0, 300.0));
        window.run();
        window.query_all_by_role(Role::TextInput).next().expect("the subject field").focus();
        window.run();
        let start = top(&window);
        window.key_press(egui::Key::End);
        window.run();
        assert_eq!(top(&window), start, "End in a text field must not scroll");
    }

    /// The Sending screen as the app drives it, with its dialogs, over a loopback Cloudflare.
    struct Window {
        page: Page,
        dialog: crate::Dialogs,
        workers: Workers,
        path: PathBuf,
        requests: Log<String>,
        bodies: Log<(String, String)>,
        _directory: TempDir,
        _environment: Environment,
    }

    fn open(dmarc: Vec<Reply>) -> Harness<'static, Window> {
        let environment = environment();
        crate::drop_exported_settings();
        let (requests, bodies) = serve(routes(dmarc, false));
        let directory = TempDir::new();
        let path = directory.config(&file(true));
        let window = Window {
            page: Page::default(),
            dialog: crate::Dialogs::new(),
            workers: Workers::default(),
            path,
            requests,
            bodies,
            _directory: directory,
            _environment: environment,
        };
        let mut harness = crate::theme::harness().build_ui_state(
            |ui, window: &mut Window| {
                window.page.finished(&mut window.dialog);
                if window.page.unread() {
                    window.page.load(&window.workers, ui.ctx(), Ok(site(&window.path)), false);
                }
                window.page.view(ui, &mut false, &window.workers);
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
        harness.set_size(egui::vec2(720.0, 900.0));
        settle(&mut harness);
        harness
    }

    /// Run frames until an operation asks or nothing runs, and the window has settled after it.
    fn settle(window: &mut Harness<'_, Window>) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let settled = window.run_ok().is_some();
            let state = window.state();
            if settled && (!state.dialog.is_empty() || !state.page.busy()) {
                return;
            }
            assert!(Instant::now() < deadline, "the operation neither asked nor ended, or the window never settled");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn press(window: &mut Harness<'_, Window>, button: &str) {
        window.get_by_label(button).click();
        settle(window);
    }

    fn announced(window: &Harness<'_, Window>, text: &str) {
        assert_eq!(window.get_by_label(text).accesskit_node().live(), Live::Polite, "{text}");
    }

    /// `text` is scrolled into view, above Reload.
    fn in_view(window: &Harness<'_, Window>, text: &str) {
        let (shown, reload) = (window.get_by_label(text).rect(), window.get_by_label("Reload").rect());
        let bottom = window.ctx.content_rect().bottom();
        assert!(
            shown.top() >= reload.bottom() && shown.bottom() <= bottom,
            "{text} must be in view: {shown:?}, below Reload {reload:?} and above {bottom}"
        );
    }

    #[test]
    fn enable_asks_with_the_records_and_dmarc_outcome_then_onboards_and_reads_the_plan_again() {
        let mut window = open(vec![missing()]);
        window.get_by_label("Sending for example.com");
        press(&mut window, &format!("reject: {}", CHOICES[2].does));
        window.get_by_label(
            "planned: Cloudflare adds v=DMARC1; p=reject; and mail other services send as @example.com will bounce.",
        );
        press(&mut window, ENABLE);
        window.get_by_label("Onboard example.com to Cloudflare Email Sending (Cloudflare adds v=DMARC1; p=reject;)?");
        window.get_by_label("  DMARC: _dmarc.example.com is missing, so Cloudflare will add TXT _dmarc v=DMARC1; p=reject;\n         Mail that other services send as @example.com (such as Gmail Send-as) will then bounce.");
        assert_eq!(writes(&window.state().requests), Vec::<String>::new(), "nothing is written before the answer");
        press(&mut window, "Yes");
        assert_eq!(writes(&window.state().requests), [format!("POST {}", subdomains())]);
        let body =
            window.state().bodies.lock().unwrap().iter().find(|(request, _)| request.starts_with("POST ")).cloned();
        assert_eq!(
            body.map(|(_, body)| serde_json::from_str::<Value>(&body).unwrap()),
            Some(json!({"name": "example.com"}))
        );
        announced(&window, "Email Sending enabled for example.com\nDNS records Cloudflare manages for sending:\n  MX    cf-bounce.example.com  route1.mx.cloudflare.net (priority 10)");
        window.get_by_label("ready: sending already enabled for example.com");
        window.get_by_label("Email Sending is already enabled for example.com.");
        window.get_by_label("Email Sending is enabled");
        assert_eq!(window.query_all_by_label_contains("Nothing has been written yet").count(), 0);
        assert_eq!(window.query_all_by_role(Role::RadioButton).count(), 0, "the DMARC choice has no effect any more");
        assert!(window.get_by_label(ENABLE).accesskit_node().is_disabled());
    }

    #[test]
    fn a_test_message_is_sent_and_the_cron_command_that_sends_it_again_copied() {
        let mut window = open(vec![missing()]);
        press(&mut window, SEND);
        announced(&window, "Sent (message_id m1) to owner@example.net");
        let sent: Vec<(String, Value)> = window
            .state()
            .bodies
            .lock()
            .unwrap()
            .iter()
            .filter(|(request, _)| !request.starts_with("GET "))
            .map(|(request, body)| (request.clone(), serde_json::from_str(body).unwrap()))
            .collect();
        let send = format!("POST /accounts/{ACCOUNT}/email/sending/send");
        let body = json!({"from": "hello@example.com", "to": ["owner@example.net"], "subject": "cmail test", "text": "it works"});
        assert_eq!(sent, [(send, body)]);
        let (line, _) = window.state().page.cron.clone().expect("a cron command once the message is sent");
        assert!(line.contains(" --config "), "{line}");
        assert!(line.ends_with(" notify --subject 'cmail test' 'it works'"), "{line}");
        window.get_by_label(&line);
        window.get_by_label(COPY).click();
        window.step();
        let copied = window
            .output()
            .platform_output
            .commands
            .iter()
            .any(|command| matches!(command, egui::OutputCommand::CopyText(text) if *text == line));
        assert!(copied, "{:?}", window.output().platform_output.commands);
        announced(&window, "Copied.");
    }

    #[test]
    fn a_message_that_cannot_be_sent_says_why_and_offers_no_cron_command() {
        let mut window = open(vec![missing()]);
        window.state_mut().page.message.to = "not an address".into();
        window.run();
        press(&mut window, SEND);
        announced(&window, "Not sent: the recipient must be an email address such as you@example.net");
        assert!(window.state().page.cron.is_none());
        assert_eq!(writes(&window.state().requests), Vec::<String>::new());
    }

    #[test]
    fn a_message_with_a_backslash_before_a_percent_is_declined_with_the_reason() {
        // The general rule, on varied inputs: any backslash right before a % declines the command,
        // in the message text or in another field.
        for text in [r"Disk 90\% full", r"\%", r"a\%b", r"100\%"] {
            let message = Message { text: text.into(), ..Message::default() };
            assert_eq!(cron("cmail", &site("/c.env"), &message), Err(CRON_BACKSLASH_PERCENT), "{text}");
        }
        let message = Message { subject: r"90\%".into(), ..Message::default() };
        assert_eq!(cron("cmail", &site("/c.env"), &message), Err(CRON_BACKSLASH_PERCENT));
        // A % with no backslash before it still gets a command, escaped for cron.
        let message = Message { text: "Disk 90% full".into(), ..Message::default() };
        assert!(cron("cmail", &site("/c.env"), &message).is_ok(), "a plain % is escaped and offered");
    }

    #[test]
    fn a_message_that_cannot_be_scheduled_says_why_and_offers_no_cron_command() {
        let mut window = open(vec![missing()]);
        window.state_mut().page.message.text = "two\nlines".into();
        window.run();
        press(&mut window, SEND);
        announced(&window, "Sent (message_id m1) to owner@example.net");
        assert!(window.state().page.cron.is_none());
        announced(&window, &format!("This message cannot be scheduled as typed: {CRON_LINE_BREAK}."));
    }

    #[test]
    fn the_declined_cron_command_reason_is_read_out() {
        let plan = read_plan(true, Dmarc::Auto);
        let window = shown(Page {
            plan: Some(State::Loaded(plan)),
            cron_declined: Some(CRON_BACKSLASH_PERCENT),
            ..Page::default()
        });
        let text = format!("This message cannot be scheduled as typed: {CRON_BACKSLASH_PERCENT}.");
        assert_eq!(window.get_by_label(&text).accesskit_node().live(), Live::Polite, "{text}");
    }

    #[test]
    fn send_gets_the_keyboard_back_and_its_outcome_is_scrolled_into_view() {
        let mut window = open(vec![missing()]);
        window.set_size(egui::vec2(720.0, 360.0));
        window.run();
        window.get_by_label(SEND).focus();
        window.run();
        window.key_press(egui::Key::Enter);
        settle(&mut window);
        announced(&window, "Sent (message_id m1) to owner@example.net");
        assert!(window.get_by_label(SEND).is_focused(), "Send test message must get the focus back");
        in_view(&window, "Sent (message_id m1) to owner@example.net");
        in_view(&window, COPY);
    }

    #[test]
    fn enable_gets_the_keyboard_back_or_gives_it_to_the_next_step_once_sending_is_on() {
        for (answer, focused) in [("No", ENABLE), ("Yes", SEND)] {
            let mut window = open(vec![missing()]);
            press(&mut window, &format!("reject: {}", CHOICES[2].does));
            window.set_size(egui::vec2(720.0, 360.0));
            window.get_by_label(ENABLE).focus();
            window.run();
            window.key_press(egui::Key::Enter);
            settle(&mut window);
            press(&mut window, answer);
            assert!(window.get_by_label(focused).is_focused(), "after {answer}, {focused} must have the focus");
            let outcome = match answer {
                "No" => "Not enabled: cancelled — nothing was changed",
                _ => "Email Sending enabled for example.com",
            };
            let line = window
                .state()
                .page
                .enabled
                .iter()
                .flatten()
                .find(|line| line.starts_with(outcome))
                .cloned()
                .unwrap_or_else(|| panic!("{outcome} in {:?}", window.state().page.enabled));
            in_view(&window, &line);
            drop(window); // it holds the environment
        }
    }

    #[test]
    fn a_no_after_the_record_was_found_shows_a_plan_that_has_it() {
        let mut window = open(vec![missing(), present()]);
        let blocked = "blocked: _dmarc.example.com is missing; none mode never onboards until it exists.";
        // The plan was read before the record was added; the run finds it, and asks.
        let page = &mut window.state_mut().page;
        (page.choice, page.planned) = (1, 1);
        if let Some(State::Loaded(plan)) = &mut page.plan {
            let dmarc = plan.actions.iter_mut().find(|check| check.name == "dmarc").unwrap();
            (dmarc.state, dmarc.message) =
                ("blocked".into(), "_dmarc.example.com is missing; none mode never onboards until it exists.".into());
        }
        window.run();
        window.get_by_label(blocked);
        press(&mut window, ENABLE);
        press(&mut window, "No");
        assert_eq!(window.query_all_by_label(blocked).count(), 0, "the plan is read again");
        window.get_by_label_contains("ready: _dmarc.example.com exists");
        announced(
            &window,
            "Not enabled: cancelled — nothing was changed at Cloudflare; example.com is not onboarded for sending",
        );
        assert!(window.get_by_label(ENABLE).is_focused(), "Enable sending gets the keyboard once it is on again");
    }

    #[test]
    fn a_record_found_by_the_wait_is_not_called_missing_in_the_question() {
        // The two plans and the first lookup of the run find no record; the check after the wait does.
        let mut window = open(vec![missing(), missing(), missing(), present()]);
        press(&mut window, &format!("none: {}", CHOICES[1].does));
        let path = window.state().path.clone();
        let run = Operation::start(&window.state().workers, &window.ctx, move |ctx| {
            let mut quick = Context::new(ctx.prompts);
            quick.wait_timeout = 1;
            enable(&quick, &site(path), Dmarc::Monitor)
        });
        window.state_mut().page.enabling = Some(run);
        settle(&mut window);
        window.get_by_label("Onboard example.com to Cloudflare Email Sending?");
        let shown = &window.state().dialog.front().expect("the question").0.shown;
        assert_eq!(shown.len(), 3, "{shown:?}");
        assert!(shown[0].contains("Cloudflare Email Sending adds these DNS records for example.com:"), "{shown:?}");
        assert_eq!(shown[1], "  DMARC: _dmarc.example.com exists (policy p=none) — Cloudflare keeps an existing DMARC record unchanged.\n         v=DMARC1; p=none;");
        assert_eq!(shown[2], "_dmarc.example.com found — Cloudflare keeps an existing DMARC record unchanged");
        assert_eq!(writes(&window.state().requests), Vec::<String>::new(), "nothing is written before the answer");
        press(&mut window, "No");
    }

    #[test]
    fn a_refused_token_says_first_where_to_replace_it() {
        let environment = environment();
        crate::drop_exported_settings();
        let mut routes = routes(vec![missing()], false);
        let refused = json!({"success": false, "errors": [{"code": 10000, "message": "Authentication error"}]});
        routes.insert(format!("GET {}?per_page=50&page=1", subdomains()), vec![Reply::Status(401, refused)]);
        serve(routes);
        let directory = TempDir::new();
        let path = directory.config(&file(true));
        let mut page = Page::default();
        page.load(&Workers::default(), &egui::Context::default(), Ok(site(path)), false);
        let deadline = Instant::now() + Duration::from_secs(10);
        while page.busy() {
            page.finished(&mut crate::Dialogs::new());
            assert!(Instant::now() < deadline, "the plan was never read");
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(environment);
        let Some(State::Failed(error)) = &page.plan else { panic!("the plan was read with a refused token") };
        let lines: Vec<&str> = error.lines().collect();
        assert_eq!(
            lines[0],
            "Cloudflare refused CF_SENDING_TOKEN — save one that is active and grants Email Sending · Edit for example.com with CF_SENDING_TOKEN on the Settings screen"
        );
        assert!(lines[1].contains("HTTP 401") && lines.len() == 2, "the details come after it: {lines:?}");
    }

    #[test]
    fn a_dmarc_choice_keeps_the_focus_and_one_made_while_the_plan_is_read_is_planned() {
        let mut window = open(vec![missing()]);
        let reject = format!("reject: {}", CHOICES[2].does);
        window.get_by_label(&reject).focus();
        window.run();
        window.key_press(egui::Key::Space);
        settle(&mut window);
        assert_eq!(window.state().page.planned, 2);
        assert!(window.get_by_label(&reject).is_focused(), "the choice must keep the focus");

        // A read of the auto plan that ends only when told to.
        let (release, released) = std::sync::mpsc::channel::<()>();
        let context = window.ctx.clone();
        let state = window.state_mut();
        let path = state.path.clone();
        (state.page.choice, state.page.planned) = (0, 0);
        state.page.loading = Some(Operation::start(&state.workers, &context, move |ctx| {
            released.recv().ok();
            plan(ctx, &site(path), Dmarc::Auto)
        }));
        window.run();
        let none = format!("none: {}", CHOICES[1].does);
        assert!(!window.get_by_label(&none).accesskit_node().is_disabled(), "choices stay on while the plan is read");
        window.get_by_label(&none).click();
        window.run();
        assert_eq!((window.state().page.choice, window.state().page.planned), (1, 0));
        assert!(window.get_by_label(ENABLE).accesskit_node().is_disabled(), "no Enable while the plan is read");
        release.send(()).unwrap();
        settle(&mut window);
        assert_eq!(window.state().page.planned, 1, "the choice made while the plan was read is planned");
        window.get_by_label("Add TXT _dmarc v=DMARC1; p=none; in Cloudflare DNS, then rerun.");
        assert_eq!(window.query_all_by_label("Pass --dmarc none or --dmarc reject to decide now.").count(), 0);
        assert!(!window.get_by_label(ENABLE).accesskit_node().is_disabled());
    }

    #[test]
    fn enable_is_refused_with_the_config_reason_when_domain_or_zone_id_is_not_set() {
        let _environment = environment();
        crate::drop_exported_settings();
        let directory = TempDir::new();
        // DOMAIN missing: no lookup runs, so no server is needed.
        let no_domain = format!(
            "DEST_EMAIL=owner@example.net\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN=synthetic-token\nCF_ZONE_ID={ZONE}\nCF_ACCOUNT_ID={ACCOUNT}\nCF_SENDING_TOKEN=synthetic-sending-token\n"
        );
        let without_domain = plan(&Context::new(&Silent), &site(directory.config(&no_domain)), Dmarc::Auto).unwrap();
        assert_eq!(without_domain.domain, "");
        let window = drawn(without_domain);
        window.get_by_label("Sending (DOMAIN not set)");
        window.get_by_label("blocked: DOMAIN is not set.");
        assert!(window.get_by_label(ENABLE).accesskit_node().is_disabled(), "no DOMAIN, no Enable");
        window.get_by_label("Enable sending needs DOMAIN and CF_ZONE_ID set first, as the plan says.");

        // CF_ZONE_ID missing: the _dmarc lookup still runs, over the loopback DNS.
        serve(routes(vec![missing()], false));
        let no_zone = format!(
            "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN=synthetic-token\nCF_ACCOUNT_ID={ACCOUNT}\nCF_SENDING_TOKEN=synthetic-sending-token\n"
        );
        let without_zone = plan(&Context::new(&Silent), &site(directory.config(&no_zone)), Dmarc::Auto).unwrap();
        let window = drawn(without_zone);
        window.get_by_label("Sending for example.com");
        window.get_by_label("blocked: CF_ZONE_ID is not set.");
        assert!(window.get_by_label(ENABLE).accesskit_node().is_disabled(), "no CF_ZONE_ID, no Enable");
        window.get_by_label("Enable sending needs DOMAIN and CF_ZONE_ID set first, as the plan says.");
    }

    #[test]
    fn the_path_hint_shows_only_when_cmail_is_not_on_the_apps_path() {
        let hint = "cmail is not on this app's PATH, and cron runs with a short one: write cmail's full path instead.";
        let without = read_plan(true, Dmarc::Auto);
        let with = read_plan(true, Dmarc::Auto);
        let _environment = environment();
        crate::drop_exported_settings();
        let directory = TempDir::new();
        // A send that ends at once, driven through Page::finished as the app drives it.
        let send = |plan: Plan| {
            let mut page = Page {
                plan: Some(State::Loaded(plan)),
                outgoing: Some((Message::default(), site(directory.0.join("cmail.env")))),
                sending: Some(Operation::start(&Workers::default(), &egui::Context::default(), move |_| {
                    Ok((
                        Sent { message_id: Some("m1".into()), delivered: Vec::new(), queued: Vec::new() },
                        "owner@example.net".to_string(),
                    ))
                })),
                ..Page::default()
            };
            let deadline = Instant::now() + Duration::from_secs(10);
            while page.busy() {
                page.finished(&mut crate::Dialogs::new());
                assert!(Instant::now() < deadline, "the send never ended");
                std::thread::sleep(Duration::from_millis(5));
            }
            page
        };
        // No cmail on PATH: the command cannot name its full path, and the hint shows, read out.
        std::env::set_var("PATH", &directory.0);
        let page = send(without);
        let (line, full) = page.cron.clone().expect("a cron command once the message is sent");
        assert!(!full, "no cmail on PATH, so the command cannot name its full path");
        assert!(line.starts_with("cmail "), "{line}");
        let window = shown(page);
        assert_eq!(window.get_by_label(hint).accesskit_node().live(), Live::Polite, "{hint}");

        // A cmail executable on PATH: the command names its full path and no hint shows.
        use std::os::unix::fs::PermissionsExt;
        let cmail = directory.0.join("cmail");
        std::fs::write(&cmail, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&cmail, std::fs::Permissions::from_mode(0o755)).unwrap();
        let page = send(with);
        let (line, full) = page.cron.clone().expect("a cron command once the message is sent");
        assert!(full, "cmail is on PATH now");
        assert!(line.starts_with(&cmail.display().to_string()), "{line}");
        let window = shown(page);
        assert_eq!(window.query_all_by_label(hint).count(), 0, "no hint when cmail is on PATH");
    }

    #[test]
    fn could_not_read_the_plan_again_is_the_outcome_when_the_replan_fails() {
        let loaded = read_plan(true, Dmarc::Auto);
        let _environment = environment();
        crate::drop_exported_settings();
        let directory = TempDir::new();
        // A real read failure: a config file the plan read refuses (not mode 600).
        use std::os::unix::fs::PermissionsExt;
        let unreadable = directory.0.join("unreadable.env");
        std::fs::write(&unreadable, "DOMAIN=example.com\n").unwrap();
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o644)).unwrap();
        let error = match plan(&Context::new(&Silent), &site(unreadable), Dmarc::Auto) {
            Err(error) => error,
            Ok(_) => panic!("a file the read refuses, no plan"),
        };
        let expected = format!("Could not read the plan again: {}", describe(&error));
        let mut page = Page {
            plan: Some(State::Loaded(loaded)),
            enabling: Some(Operation::start(&Workers::default(), &egui::Context::default(), move |_| Ok(Err(error)))),
            ..Page::default()
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while page.busy() {
            page.finished(&mut crate::Dialogs::new());
            assert!(Instant::now() < deadline, "the enable never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
        let lines = page.enabled.clone().expect("an outcome once the enable ended");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0], expected, "{lines:?}");
        let window = shown(page);
        assert_eq!(window.get_by_label(&expected).accesskit_node().live(), Live::Polite, "{expected}");
    }

    /// Prompts whose every wait elapses at once, so a none-mode wait times out in a test.
    struct Elapsed;

    impl cmail::prompt::Prompts for Elapsed {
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
        fn wait(&self, _wait: &cmail::prompt::Wait<'_>) -> cmail::prompt::Waited {
            cmail::prompt::Waited::Elapsed
        }
        fn open_link(&self, url: &str) {
            panic!("opened {url}")
        }
        fn progress(&self, _event: cmail::prompt::Progress<'_>) {}
    }

    #[test]
    fn a_none_mode_wait_that_times_out_shows_the_action_needed_outcome() {
        // The real none-mode timeout: the loopback DNS never shows the record, and every wait elapses.
        let error = {
            let _environment = environment();
            crate::drop_exported_settings();
            serve(routes(vec![missing()], false));
            let directory = TempDir::new();
            let prompts = Elapsed;
            let mut ctx = Context::new(&prompts);
            ctx.wait_timeout = 1;
            match enable(&ctx, &site(directory.config(&file(true))), Dmarc::Monitor) {
                Err(error) => error,
                Ok(_) => panic!("none mode never onboards while _dmarc is missing"),
            }
        };
        assert!(matches!(error, Error::Pending(..)), "{error:?}");
        let loaded = read_plan(true, Dmarc::Auto);
        let expected = format!("Action needed: {}", describe(&error));
        let mut page = Page {
            plan: Some(State::Loaded(loaded)),
            enabling: Some(Operation::start(&Workers::default(), &egui::Context::default(), move |_| Err(error))),
            ..Page::default()
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while page.busy() {
            page.finished(&mut crate::Dialogs::new());
            assert!(Instant::now() < deadline, "the enable never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
        let lines = page.enabled.clone().expect("an outcome once the enable ended");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0], expected, "{lines:?}");
        assert!(lines[0].contains("_dmarc.example.com is still missing after 1s"), "{lines:?}");
        let window = shown(page);
        assert_eq!(window.get_by_label(&expected).accesskit_node().live(), Live::Polite, "{expected}");
    }

    #[test]
    fn the_record_to_add_is_on_screen_while_enable_waits_for_it() {
        // The auto choice with Yes to the Gmail question and no _dmarc record: the enable prints
        // the record to add and then waits for it, and the record stays on screen during the wait.
        let mut window = open(vec![missing()]);
        press(&mut window, ENABLE);
        // The command is for the file that the app was opened on, which is not the default one.
        let cmail = crate::site::program(&window.state().path);
        assert!(cmail.starts_with("cmail --config '"), "{cmail}");
        window.get_by_label(&format!("Do you send as @example.com from Gmail ({cmail} send-as) or any other service?"));
        window.get_by_label("Yes").click();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            // One frame at a time: a wait repaints like a spinner, which run() refuses.
            window.step();
            if window.state().page.waiting().is_some() {
                break;
            }
            assert!(Instant::now() < deadline, "the enable never waited for the _dmarc record");
            std::thread::sleep(Duration::from_millis(5));
        }
        window.step();
        window.get_by_label("  DMARC: _dmarc.example.com is missing — add a p=none record by hand first (below)");
        window.get_by_label_contains("Type: TXT   Name: _dmarc   Content: v=DMARC1; p=none;");
        // Stopping the wait ends the enable, and the record comes with the outcome as before.
        window.state_mut().page.stop_waiting();
        settle(&mut window);
        assert!(!window.state().page.busy(), "the stopped wait ends the enable");
    }

    #[test]
    fn the_record_to_add_is_on_screen_while_none_waits_for_it() {
        // The none choice with no _dmarc record waits without asking first; the record it printed
        // before waiting stays on screen during the wait.
        let mut window = open(vec![missing()]);
        press(&mut window, &format!("none: {}", CHOICES[1].does));
        window.get_by_label(ENABLE).click();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            // One frame at a time: a wait repaints like a spinner, which run() refuses.
            window.step();
            if window.state().page.waiting().is_some() {
                break;
            }
            assert!(Instant::now() < deadline, "the enable never waited for the _dmarc record");
            std::thread::sleep(Duration::from_millis(5));
        }
        window.step();
        window.get_by_label_contains("Type: TXT   Name: _dmarc   Content: v=DMARC1; p=none;");
        window.state_mut().page.stop_waiting();
        settle(&mut window);
        assert!(!window.state().page.busy(), "the stopped wait ends the enable");
    }

    #[test]
    fn the_heading_and_the_summary_fall_back_when_the_plan_has_no_domain_and_no_checks() {
        let empty = Plan { domain: String::new(), dmarc: None, actions: Vec::new() };
        assert_eq!(heading(&empty), "Sending (DOMAIN not set)");
        assert_eq!(summary(&empty), "Read-only Email Sending plan");
        let named = Plan { domain: "example.com".into(), dmarc: None, actions: Vec::new() };
        assert_eq!(heading(&named), "Sending for example.com");
        assert_eq!(summary(&named), "Read-only Email Sending plan");
    }

    /// With `domains.json`, the domain is the one whose plan is on screen, also after another program has changed the
    /// default one.
    #[test]
    fn a_message_is_sent_for_the_domain_on_screen_and_its_cron_command_names_it() {
        let _environment = environment();
        crate::drop_exported_settings();
        let (_, bodies) = serve(routes(vec![present()], true));
        let directory = TempDir::new();
        let record = json!({"destination": "owner@example.net", "addresses": ["hello"], "zone_id": ZONE,
            "account_id": ACCOUNT});
        let store = json!({"version": 1, "default": "example.com",
            "domains": {"example.com": record, "example.org": {"destination": "org@example.net"}}});
        let tokens = "CLOUDFLARE_API_TOKEN=synthetic-token\nCF_SENDING_TOKEN=synthetic-sending-token\n";
        let env = crate::site::tests::split(&directory, tokens, &store);
        let (workers, window) = (Workers::default(), egui::Context::default());
        let end = |page: &mut Page| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while page.busy() {
                page.finished(&mut crate::Dialogs::new());
                assert!(Instant::now() < deadline, "the operation never ended");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let mut page = Page::default();
        page.load(&workers, &window, Ok(site(&env)), false);
        end(&mut page);
        let Some(State::Loaded(plan)) = &page.plan else { panic!("the plan was not read") };
        assert_eq!(
            (plan.domain.as_str(), refused(plan)),
            ("example.com", Some("Email Sending is already enabled for example.com.".into()))
        );

        cmail::domains::set_default(&env, "example.org").unwrap();
        page.message.from = "hello".into();
        page.start(Asked::Send, &workers, &window);
        end(&mut page);
        assert_eq!(page.sent.as_ref().unwrap()[0], "Sent (message_id m1) to owner@example.net");
        let bodies = bodies.lock().unwrap();
        let (_, sent) = bodies.iter().find(|(request, _)| request.ends_with("/email/sending/send")).unwrap();
        assert!(sent.contains("hello@example.com"), "{sent}");
        let (line, _) = page.cron.expect("a cron command once the message is sent");
        assert!(line.contains(&format!(" --config {} --domain example.com notify ", env.display())), "{line}");
    }
}
