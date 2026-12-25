//! Changing where an address forwards, in a dialog opened from its row of the Addresses table: to an inbox
//! registered in the domain's Cloudflare account, picked from a list, or to one that is typed.
//!
//! Each change runs the cmail core's forward through [`crate::runner`], so it asks what the CLI asks:
//! the change is shown and asked first, and an inbox Cloudflare does not know is registered, which
//! sends Cloudflare's verification email, only after a yes. The inboxes that `cmail forward --save` keeps
//! to switch between are for a terminal: here every inbox is in the list. The catch-all is shown in the
//! table but not changed.

use crate::list::{self, Forwarding, Listing, Listings};
use crate::runner::{describe, describe_with, FileWords, Operation, Workers};
use crate::State;
use cmail::config::{self, Place, Source};
use cmail::context::Context;
use cmail::error::{Error, Result};
use cmail::forward::{quoted, Action, Forward, Request};
use eframe::egui;
use egui::accesskit::Live;
use std::path::{Path, PathBuf};

/// The dialog's button. A next step names it too.
pub const CHANGE: &str = "Forward to this inbox";
/// The choice under the listed inboxes, for one that is typed.
const ANOTHER: &str = "Another inbox";

/// A change the user asked for.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    /// The configured domain the address is listed for, whose settings the change uses.
    pub domain: String,
    pub address: String,
    /// Where it will forward.
    pub inbox: String,
}

/// How a change ended, with the lines it reported.
#[derive(Clone, Debug, PartialEq)]
enum Outcome {
    /// Made, or there was nothing to change.
    Done(Vec<String>),
    /// The user acts first: Cloudflare sent the inbox its verification email.
    Notice(Vec<String>),
    /// Nothing was changed, or it is not known whether it was: the first line says which.
    Failed(Vec<String>),
}

/// How the panel's change has ended, once it has.
pub enum Ended {
    /// Nothing has ended yet; a question the change asks goes to the dialog.
    Running,
    /// A change ended. `listings` is the addresses read again after it, when that load
    /// succeeded; `changed` is true when the change may have written to Cloudflare or the
    /// configuration file, so the screens that read them show the new state when next opened.
    Change { listings: Option<Listings>, changed: bool },
}

#[derive(Clone, Debug, PartialEq)]
enum Pick {
    Listed(String),
    Another,
}

/// What the dialog shows and what has been typed into it. It lives outside the listings, so a
/// reload keeps it open.
#[derive(Default)]
pub struct Panel {
    /// The address being changed, with its domain, as last listed. The dialog is open while there is one.
    chosen: Option<(String, Forwarding)>,
    /// The dialog has just been opened: from the keyboard, the picked inbox gets the focus.
    opened: bool,
    /// The dialog was opened from the keyboard, so its row gets the focus back when it closes.
    from_keyboard: bool,
    /// The address whose row gets the focus back now.
    give_back: Option<String>,
    /// The inbox picked for it; None is the one it forwards to now.
    pick: Option<Pick>,
    /// The inbox typed for [`Pick::Another`].
    inbox: String,
    outcome: Option<Outcome>,
    /// The change in progress. Its value is how the change ended, with the addresses loaded again
    /// after it, and whether a write was sent whose outcome is unknown.
    running: Option<Operation<(Result<Result<Listings>>, bool)>>,
    /// The app's file and the domain of the last change, to word why it was refused.
    changing: (PathBuf, String),
    /// Whether the button had the keyboard focus when it was pressed. Only a press from the
    /// keyboard gets the focus back when the change ends, as Reload does; a mouse click leaves no
    /// focus ring the user did not cause.
    keyboard: bool,
    /// A change has just ended: a button pressed from the keyboard gets it back, and its outcome is
    /// scrolled into view. That waits until now, so the question asked first could take the keyboard.
    ended: bool,
}

impl Panel {
    /// Start `change`, unless one is in progress: the panel runs one change at a time.
    pub fn start(&mut self, workers: &Workers, window: &egui::Context, path: PathBuf, change: Change) {
        if self.running.is_none() {
            // The last outcome goes, so a screen reader does not read it out again with the new question.
            self.outcome = None;
            self.changing = (path.clone(), change.domain.clone());
            self.running = Some(Operation::start(workers, window, move |ctx| {
                let ended = run(ctx, path, change);
                Ok((ended, ctx.trail().outcome_unknown()))
            }));
        }
    }

    /// How the change in progress has ended, once it has. A question it asks joins the dialogs waiting.
    pub fn finished(&mut self, dialog: &mut crate::Dialogs) -> Ended {
        let Some((answer, mut lines)) = crate::ended(&mut self.running, dialog) else {
            return Ended::Running;
        };
        self.ended = true;
        let (answer, unknown) = answer.unwrap_or_else(|error| (Err(error), false));
        let (outcome, listings, changed) = match answer {
            Ok(Ok(listings)) => (Outcome::Done(lines), Some(listings), true),
            Ok(Err(error)) => {
                lines.push(format!("Could not load the addresses again: {}", describe(&error)));
                (Outcome::Done(lines), None, true)
            }
            Err(error) => {
                // Said in words, not by colour, and read out with the message.
                let (cue, outcome, changed): (_, fn(_) -> _, bool) = match error {
                    Error::Pending(..) => ("Action needed", Outcome::Notice, true),
                    // The change may have been made, so the addresses are read again.
                    _ if unknown => ("Outcome unknown", Outcome::Failed, true),
                    _ => ("Not changed", Outcome::Failed, false),
                };
                let (path, domain) = &self.changing;
                let why = refusal(path, domain, &error);
                let lines = std::iter::once(format!("{cue}: {why}")).chain(lines).collect();
                (outcome(lines), None, changed)
            }
        };
        // What was typed stays until it has been used, so a refused change can be corrected.
        if matches!(outcome, Outcome::Done(_)) {
            self.inbox.clear();
            self.pick = None;
        }
        self.outcome = Some(outcome);
        Ended::Change { listings, changed }
    }

    /// A change is in progress.
    pub fn busy(&self) -> bool {
        self.running.is_some()
    }

    /// What the change in progress is waiting for.
    pub fn waiting(&self) -> Option<String> {
        self.running.as_ref().and_then(Operation::waiting)
    }

    pub fn stop_waiting(&self) {
        self.running.iter().for_each(Operation::stop_waiting);
    }

    /// Open the dialog for an address of the table.
    pub fn open(&mut self, listing: &Listing, forwarding: &Forwarding, from_keyboard: bool) {
        self.chosen = Some((listing.domain.clone(), forwarding.clone()));
        self.inbox.clear();
        (self.pick, self.outcome) = (None, None);
        (self.opened, self.from_keyboard) = (true, from_keyboard);
    }

    /// Whether the row of `address` gets the keyboard focus back, once.
    pub fn gives_back(&mut self, address: &str) -> bool {
        self.give_back.take_if(|given| given == address).is_some()
    }

    /// Draw the dialog if it is open; the change the user asked for, if any. It stays open while a change is in
    /// progress and after it, to say how it ended.
    fn dialog(&mut self, ctx: &egui::Context, state: &State<Listings>) -> Option<Change> {
        let (domain, mut forwarding) = self.chosen.clone()?;
        let mut inboxes: &[(String, bool)] = &[];
        if let State::Loaded(listings) = state {
            let listed = |(listing, listed): &(&Listing, &Forwarding)| {
                listing.domain == domain && listed.address.eq_ignore_ascii_case(&forwarding.address)
            };
            // One that is no longer listed, such as when the load after a change failed, stays as it was.
            if let Some((listing, listed)) = listings.addresses().find(listed) {
                inboxes = &listing.inboxes;
                forwarding = listed.clone();
                self.chosen = Some((domain.clone(), forwarding.clone()));
            }
        }
        let window = ctx.content_rect().size();
        let waiting = self.waiting();
        let modal = egui::Modal::new(egui::Id::unique("change an address")).show(ctx, |ui| {
            ui.set_width((window.x - 100.0).min(460.0));
            crate::subheading(ui, &format!("Forward {} to", forwarding.address));
            // The rest scrolls in a short window, so the buttons stay in it.
            let room = window.y - if waiting.is_some() { 232.0 } else { 180.0 };
            let area = egui::ScrollArea::vertical().max_height(room).auto_shrink([false, true]);
            let inbox = area.show(ui, |ui| {
                let inbox = self.form(ui, &domain, &forwarding, inboxes);
                self.show_outcome(ui);
                inbox
            });
            if let Some(text) = &waiting {
                ui.label(text);
                if ui.button("Stop waiting").clicked() {
                    self.stop_waiting();
                }
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| self.buttons(ui, &domain, &forwarding, inbox.inner)).inner
        });
        (self.opened, self.ended) = (false, false);
        let dismissed = modal.should_close();
        let (asked, close) = modal.inner;
        if (close || dismissed) && !self.busy() {
            self.chosen = None;
            self.give_back = self.from_keyboard.then_some(forwarding.address);
        }
        asked
    }

    /// The inboxes to pick from and the field for another one; the inbox to change to, once one is picked that
    /// the address does not forward to already.
    fn form(
        &mut self,
        ui: &mut egui::Ui,
        domain: &str,
        forwarding: &Forwarding,
        inboxes: &[(String, bool)],
    ) -> Option<String> {
        if !forwarding.changeable {
            // The core refuses this rule, so the dialog says so before anything is tried, in the
            // core's own words, and names where the rule can be changed.
            ui.label(format!(
                "{} has more than one rule, a custom matcher, a Worker-managed rule or an action other than one forward, so cmail will not edit it. Change it in Cloudflare > {domain} > Email > Email Routing > Routing rules",
                forwarding.address
            ));
            return None;
        }
        let current = forwarding.inboxes.first().map(|(email, _)| email.as_str()).unwrap_or_default();
        let is_current = |email: &str| email.eq_ignore_ascii_case(current);
        // An inbox that is not registered in the account is not listed there, and is shown first.
        let unlisted = forwarding.inboxes.iter().filter(|_| !inboxes.iter().any(|(email, _)| is_current(email)));
        let unlisted = unlisted.map(|(email, state)| (email.as_str(), state == "verified"));
        let choices: Vec<(&str, bool)> =
            unlisted.chain(inboxes.iter().map(|(email, verified)| (email.as_str(), *verified))).collect();
        let mut picked = self.pick.clone().unwrap_or_else(|| Pick::Listed(current.to_string()));
        ui.add_enabled_ui(!self.busy(), |ui| {
            for (email, verified) in choices {
                let note = match (is_current(email), verified) {
                    (true, true) => " (now)",
                    (true, false) => " (now, not verified)",
                    (false, true) => "",
                    (false, false) => " (not verified)",
                };
                let chosen = matches!(&picked, Pick::Listed(picked) if picked.eq_ignore_ascii_case(email));
                let radio = ui.radio(chosen, format!("{email}{note}"));
                if chosen && self.opened && self.from_keyboard {
                    radio.request_focus();
                }
                if radio.clicked() {
                    picked = Pick::Listed(email.to_string());
                }
            }
            let another = ui.radio(picked == Pick::Another, ANOTHER);
            let just = another.clicked();
            if just {
                picked = Pick::Another;
            }
            if picked == Pick::Another {
                let field = egui::TextEdit::singleline(&mut self.inbox).hint_text("you@example.net");
                let field = ui.add(field.desired_width(f32::INFINITY)).labelled_by(another.id);
                if just {
                    field.request_focus();
                }
            }
        });
        self.pick = Some(picked.clone());
        let inbox = match picked {
            Pick::Listed(email) => email,
            Pick::Another => self.inbox.trim().to_string(),
        };
        (!inbox.is_empty() && !is_current(&inbox)).then_some(inbox)
    }

    /// The button that forwards to `inbox`, off while there is none or a change is in progress, and Close. The
    /// change asked for, and whether to close.
    fn buttons(
        &mut self,
        ui: &mut egui::Ui,
        domain: &str,
        forwarding: &Forwarding,
        inbox: Option<String>,
    ) -> (Option<Change>, bool) {
        let busy = self.busy();
        // A press from the keyboard gets the focus back when the change ends.
        let mut focus = (self.ended && self.keyboard) || (self.opened && !forwarding.changeable);
        let mut asked = None;
        if forwarding.changeable {
            let button = crate::theme::primary_enabled(ui, !busy && inbox.is_some(), CHANGE);
            if focus && inbox.is_some() {
                button.request_focus();
                focus = false;
            }
            if button.clicked() {
                self.keyboard = button.has_focus();
                let (domain, address) = (domain.to_string(), forwarding.address.clone());
                asked = inbox.map(|inbox| Change { domain, address, inbox });
            }
        }
        let close = ui.add_enabled(!busy, egui::Button::new("Close"));
        if focus {
            close.request_focus();
        }
        (asked, close.clicked())
    }

    /// What the last change did; read out when it appears, and scrolled into view when it has just ended.
    fn show_outcome(&self, ui: &mut egui::Ui) {
        // In the text colour: egui's warning and error colours are too faint on the panel to read,
        // and each line that is not Done already starts by saying so.
        let lines = match &self.outcome {
            Some(Outcome::Done(lines) | Outcome::Notice(lines) | Outcome::Failed(lines)) => lines,
            None => return,
        };
        ui.add_space(8.0);
        let mut shown = egui::Rect::NOTHING;
        for line in lines {
            let label = ui.label(line);
            ui.ctx().accesskit_node_builder(label.id, |node| node.set_live(Live::Polite));
            shown = shown.union(label.rect);
        }
        if self.ended {
            ui.scroll_to_rect(shown, None);
        }
    }
}

/// Draw the Addresses screen: the table, and over it the dialog of the address chosen there. True when the
/// user asked to reload, and the change they asked for, if any.
pub fn screen(
    ui: &mut egui::Ui,
    state: &State<Listings>,
    refocus: &mut bool,
    panel: &mut Panel,
) -> (bool, Option<Change>) {
    let reload = crate::view(ui, state, refocus, panel);
    (reload, panel.dialog(ui.ctx(), state))
}

/// Where the settings of `domain` are, with `path` as the app's file: that file, the domain's own file beside
/// it, or its record in `domains.json`.
fn source(path: &Path, domain: &str) -> Source {
    Source { path: config::home_path_in(path, domain), domain: Some(domain.to_string()) }
}

/// Make `change` as `cmail forward` makes it, with the settings of its domain, then load the addresses of
/// every domain again from the app's file at `path`. An error when nothing was changed, or when the user must
/// act first.
pub(crate) fn run(ctx: &Context<'_>, path: PathBuf, change: Change) -> Result<Result<Listings>> {
    let Change { domain, address, inbox } = change;
    let source = source(&path, &domain);
    let place = source.place()?;
    let mut cmail = program(&source.path);
    if matches!(place, Place::Split { .. }) {
        cmail += &format!(" --domain {domain}"); // the file alone does not say which domain
    }
    let request = Request { address, domain: None, action: Action::Destination(inbox), cmail };
    Forward::load(source, request)?.run_in(ctx)?;
    Ok(list::load(ctx, path))
}

/// An error of a change on `domain`, as the panel shows it. The Settings screen edits only the app's file at
/// `path`, so for a domain with its settings elsewhere it names the file that has them.
fn refusal(path: &Path, domain: &str, error: &Error) -> String {
    match source(path, domain).place() {
        Ok(place) if place.settings_path() != path => {
            describe_with(error, &FileWords::of(&place.settings_path(), place.path()))
        }
        _ => describe(error),
    }
}

/// How the core's messages name cmail: run on this file, so a command they give works in a terminal.
pub(crate) fn program(path: &Path) -> String {
    if path == config::default_path() {
        return "cmail".into();
    }
    format!("cmail --config {}", quoted(&path.display().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::tests::{rule, serving, Reply, ACCOUNT, ZONE};
    use crate::tests::{environment, Environment, Silent, TempDir};
    use cmail::config::Config;
    use egui::accesskit::Role;
    use egui_kittest::{
        kittest::{NodeT, Queryable},
        Harness,
    };
    use serde_json::{json, Value};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    /// The Addresses screen as the app drives it, with its dialogs, over a loopback Cloudflare.
    struct Window {
        state: State<Listings>,
        panel: Panel,
        dialog: crate::Dialogs,
        workers: Workers,
        path: PathBuf,
        requests: Arc<Mutex<Vec<String>>>,
        _directory: TempDir,
        _environment: Environment,
    }

    /// The loopback Cloudflare's answers: every read the screen and a change make, and the write.
    fn routes(to: &str) -> HashMap<String, Value> {
        let rules = format!("/zones/{ZONE}/email/routing/rules");
        let addresses = format!("/accounts/{ACCOUNT}/email/routing/addresses");
        let verified = |email: &str| json!({"email": email, "verified": "2026-01-01T00:00:00Z"});
        HashMap::from([
            (format!("GET /zones/{ZONE}"), json!({"id": ZONE, "name": "example.com", "account": {"id": ACCOUNT}})),
            (format!("GET {rules}?per_page=50&page=1"), json!([rule("owner@example.net")])),
            (
                format!("GET {rules}/catch_all"),
                json!({"enabled": true, "matchers": [{"type": "all"}],
                       "actions": [{"type": "forward", "value": ["pending@example.org"]}]}),
            ),
            (
                format!("GET {addresses}?per_page=50&page=1"),
                json!([
                    verified("owner@example.net"),
                    verified("new@example.net"),
                    verified("work@example.org"),
                    {"email": "pending@example.org", "verified": null},
                ]),
            ),
            (format!("PUT {rules}/r1"), rule(to)),
            (format!("GET {rules}/r1"), rule(to)),
            (format!("POST {addresses}"), json!({"email": "ghost@example.io", "verified": null})),
        ])
    }

    /// hello@example.com forwards to owner@example.net. The account
    /// has owner, new and work verified, and pending unverified; ghost@example.io is unregistered. A change
    /// that goes through ends at `to`.
    fn open(to: &str) -> Harness<'static, Window> {
        open_answering(to, HashMap::new())
    }

    /// [`open`], with answers that can change once a write has been seen, so a read can fail after it.
    fn open_answering(to: &str, overrides: HashMap<String, Vec<Reply>>) -> Harness<'static, Window> {
        let environment = environment();
        crate::drop_exported_settings();
        let answers: HashMap<String, Vec<Reply>> = routes(to)
            .into_iter()
            .map(|(request, answer)| (request, vec![Reply::Result(answer)]))
            .chain(overrides)
            .collect();
        let (url, requests, _) = serving(answers);
        std::env::set_var("CMAIL_CF_API", url);
        let directory = TempDir::new();
        let path = directory.config(&format!(
            "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\n\
             CLOUDFLARE_API_TOKEN=synthetic-token\nCF_ZONE_ID={ZONE}\nCF_ACCOUNT_ID={ACCOUNT}\n"
        ));
        let listing = list::load(&Context::new(&Silent), path.clone()).unwrap();
        requests.lock().unwrap().clear();
        let window = Window {
            state: State::Loaded(listing),
            panel: Panel::default(),
            dialog: crate::Dialogs::new(),
            workers: Workers::default(),
            path,
            requests,
            _directory: directory,
            _environment: environment,
        };
        let mut harness = crate::theme::harness().build_ui_state(
            |ui, window: &mut Window| {
                if let Ended::Change { listings: Some(listings), .. } = window.panel.finished(&mut window.dialog) {
                    window.state = State::Loaded(listings);
                }
                let (_, change) = screen(ui, &window.state, &mut false, &mut window.panel);
                if let Some(change) = change {
                    window.panel.start(&window.workers, ui.ctx(), window.path.clone(), change);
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

    /// Run frames until the change asks a question or ends, and the window has settled after it.
    /// The worker's message and its repaint can arrive in the middle of a run, so a run that is
    /// still repainting then is not a failure: the next one goes on from there.
    fn settle(window: &mut Harness<'_, Window>) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let settled = window.run_ok().is_some();
            let state = window.state();
            if settled && (!state.dialog.is_empty() || state.panel.running.is_none()) {
                return;
            }
            assert!(Instant::now() < deadline, "the change neither asked nor ended, or the window never settled");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Click `address` in the table and type `inbox` in the dialog, as another inbox.
    fn choose(window: &mut Harness<'_, Window>, address: &str, inbox: &str) {
        window.get_by_role_and_label(Role::Button, address).click();
        window.run();
        if !inbox.is_empty() {
            window.get_by_label(ANOTHER).click();
            window.run();
            assert!(window.get_by_role(Role::TextInput).is_focused(), "the inbox can be typed at once");
            window.get_by_role(Role::TextInput).type_text(inbox);
            window.run();
        }
    }

    /// Press a button of a dialog, then wait for what the change does next.
    fn press(window: &mut Harness<'_, Window>, button: &str) {
        window.get_by_label(button).click();
        settle(window);
    }

    /// The requests that are not reads.
    fn writes(window: &Harness<'_, Window>) -> Vec<String> {
        let requests = window.state().requests.lock().unwrap();
        requests.iter().filter(|request| !request.starts_with("GET ")).cloned().collect()
    }

    /// Whether the addresses were read again after the first write.
    fn reloaded(window: &Harness<'_, Window>) -> bool {
        let requests = window.state().requests.lock().unwrap();
        let catch_all = format!("GET /zones/{ZONE}/email/routing/rules/catch_all");
        let first_write = requests.iter().position(|request| !request.starts_with("GET ")).unwrap_or(0);
        requests[first_write..].contains(&catch_all)
    }

    /// A line of the dialog's outcome, which a screen reader reads out when it appears.
    fn announced(window: &Harness<'_, Window>, text: &str) {
        assert_eq!(window.get_by_label(text).accesskit_node().live(), Live::Polite, "{text}");
    }

    fn typed(window: &Harness<'_, Window>) -> String {
        window.get_by_role(Role::TextInput).accesskit_node().value().unwrap_or_default().to_string()
    }

    fn config(window: &Harness<'_, Window>) -> String {
        std::fs::read_to_string(&window.state().path).unwrap()
    }

    #[test]
    fn the_addresses_and_the_catch_all_show_where_they_forward_and_the_chosen_one_every_inbox() {
        let mut window = open("new@example.net");
        // Each text sits in a cell of its row, so a screen reader reads an inbox with its address.
        let row = |window: &Harness<'_, Window>, text| {
            let cell = window.get_by_label(text).accesskit_node().parent().unwrap();
            cell.parent().unwrap().data().row_index()
        };
        assert_eq!(row(&window, "hello@example.com"), row(&window, "owner@example.net (verified)"));
        assert_eq!(row(&window, "catch-all"), row(&window, "pending@example.org (unverified)"));
        window.get_by_label("Choose an address to change where it forwards. The catch-all is not changed here.");
        assert_eq!(window.query_all_by_label(CHANGE).count(), 0, "nothing to change before an address is chosen");
        window.get_by_label("catch-all").click();
        window.run();
        assert_eq!(window.query_all_by_label("Close").count(), 0, "the catch-all opens nothing");
        window.get_by_role_and_label(Role::Button, "hello@example.com").click();
        window.run();
        window.get_by_label("Forward hello@example.com to");
        // Every inbox of the account can be picked, and the one it forwards to now is.
        let inboxes: Vec<String> = window
            .get_all_by_role(Role::RadioButton)
            .map(|radio| radio.accesskit_node().label().unwrap_or_default().to_string())
            .collect();
        let expected = [
            "new@example.net",
            "owner@example.net (now)",
            "pending@example.org (not verified)",
            "work@example.org",
            ANOTHER,
        ];
        assert_eq!(inboxes, expected);
        assert!(window.get_by_label(CHANGE).accesskit_node().is_disabled(), "it forwards there already");
        assert_eq!(window.query_all_by_role(Role::TextInput).count(), 0, "no field before another inbox is asked for");
        assert_eq!(writes(&window), Vec::<String>::new());
    }

    #[test]
    fn a_change_is_asked_first_then_made_and_the_addresses_loaded_again() {
        let mut window = open("new@example.net");
        choose(&mut window, "hello@example.com", " new@example.net ");
        press(&mut window, CHANGE);
        window.get_by_label("hello@example.com: owner@example.net -> new@example.net");
        window.get_by_label("Change where hello@example.com forwards?");
        assert_eq!(writes(&window), Vec::<String>::new(), "nothing is written before the answer");
        assert!(window.get_by_label(CHANGE).accesskit_node().is_disabled(), "one change at a time");
        press(&mut window, "Yes");
        assert_eq!(writes(&window), [format!("PUT /zones/{ZONE}/email/routing/rules/r1")]);
        announced(&window, "hello@example.com now forwards to new@example.net (was owner@example.net)");
        announced(&window, "saved DEST_EMAIL=new@example.net: every configured address now forwards there");
        assert!(reloaded(&window), "the addresses must be read again after the change");
        assert_eq!(window.query_all_by_role(Role::TextInput).count(), 0, "what was typed has been used");
        assert!(config(&window).contains("DEST_EMAIL='new@example.net'"));
    }

    #[test]
    fn an_inbox_picked_from_the_list_is_forwarded_to() {
        let mut window = open("work@example.org");
        choose(&mut window, "hello@example.com", "");
        press(&mut window, "work@example.org");
        press(&mut window, CHANGE);
        window.get_by_label("hello@example.com: owner@example.net -> work@example.org");
        press(&mut window, "Yes");
        assert_eq!(writes(&window), [format!("PUT /zones/{ZONE}/email/routing/rules/r1")]);
        announced(&window, "hello@example.com now forwards to work@example.org (was owner@example.net)");
        // Typing the inbox it forwards to already, in any case, offers no change either.
        press(&mut window, "Close");
        choose(&mut window, "hello@example.com", "OWNER@example.net");
        assert!(window.get_by_label(CHANGE).accesskit_node().is_disabled());
    }

    #[test]
    fn a_change_does_not_warn_that_other_addresses_forward_elsewhere() {
        let mut window = open("new@example.net");
        // team@example.com is configured too and does not forward to the new inbox, so DEST_EMAIL stays.
        let file = config(&window).replace("ADDRESSES=hello", "ADDRESSES=hello,team");
        std::fs::write(&window.state().path, &file).unwrap();
        choose(&mut window, "hello@example.com", "new@example.net");
        press(&mut window, CHANGE);
        press(&mut window, "Yes");
        announced(&window, "hello@example.com now forwards to new@example.net (was owner@example.net)");
        assert_eq!(config(&window), file);
        assert_eq!(window.query_all_by_label_contains("DEST_EMAIL").count(), 0);
    }

    #[test]
    fn no_changes_nothing_and_keeps_the_typed_inbox() {
        let mut window = open("new@example.net");
        choose(&mut window, "hello@example.com", "new@example.net");
        press(&mut window, CHANGE);
        press(&mut window, "No");
        assert_eq!(writes(&window), Vec::<String>::new());
        announced(
            &window,
            "Not changed: cancelled — nothing was changed; hello@example.com still forwards to owner@example.net",
        );
        assert_eq!(typed(&window), "new@example.net");
        window.get_by_label("example.com");
    }

    #[test]
    fn a_new_change_does_not_read_out_the_last_outcome_again() {
        let mut window = open("new@example.net");
        let cancelled =
            "Not changed: cancelled — nothing was changed; hello@example.com still forwards to owner@example.net";
        choose(&mut window, "hello@example.com", "new@example.net");
        press(&mut window, CHANGE);
        press(&mut window, "No");
        announced(&window, cancelled);
        press(&mut window, CHANGE);
        window.get_by_label("Change where hello@example.com forwards?");
        assert_eq!(window.query_all_by_label(cancelled).count(), 0, "the last outcome goes when a change starts");
        press(&mut window, "No");
        announced(&window, cancelled);
    }

    /// A rule the core refuses: created outside the API, here by a Worker.
    fn worker_rule() -> Value {
        json!({
            "id": "r2", "name": "worker rule", "enabled": true, "priority": 4, "source": "worker",
            "matchers": [{"type": "literal", "field": "to", "value": "bot@example.com"}],
            "actions": [{"type": "forward", "value": ["owner@example.net"]}],
        })
    }

    #[test]
    fn an_address_whose_rule_the_core_would_refuse_says_so_and_offers_no_change() {
        let mut overrides = HashMap::new();
        overrides.insert(
            format!("GET /zones/{ZONE}/email/routing/rules?per_page=50&page=1"),
            vec![Reply::Result(json!([rule("owner@example.net"), worker_rule()]))],
        );
        let mut window = open_answering("new@example.net", overrides);
        let notice = "bot@example.com has more than one rule, a custom matcher, a Worker-managed rule or an \
                      action other than one forward, so cmail will not edit it. Change it in Cloudflare > \
                      example.com > Email > Email Routing > Routing rules";
        choose(&mut window, "bot@example.com", "");
        // The dialog says why before anything is tried, and has no button that starts a change.
        window.get_by_label(notice);
        for button in [CHANGE, ANOTHER] {
            assert_eq!(window.query_all_by_label(button).count(), 0, "{button} must not be offered");
        }
        assert!(window.get_by_label("Close").is_focused());
        assert_eq!(writes(&window), Vec::<String>::new(), "nothing can be tried, so nothing is written");
        // The changeable address has its buttons and no notice.
        press(&mut window, "Close");
        choose(&mut window, "hello@example.com", "");
        assert_eq!(window.query_all_by_label(notice).count(), 0, "the notice is only for a refused rule");
        assert_eq!(window.query_all_by_label(CHANGE).count(), 1);
        assert!(!window.get_by_label(ANOTHER).accesskit_node().is_disabled());
    }

    /// Closing the window during an approved save waits for the save to finish (#142): another
    /// program holds the configuration's lock, as a write in progress would, so the save blocks
    /// inside the core until this test releases it.
    #[test]
    fn an_unregistered_inbox_is_sent_the_verification_email_after_a_yes_and_the_link_is_a_notice() {
        for answer in ["No", "Yes"] {
            let mut window = open("new@example.net");
            choose(&mut window, "hello@example.com", "ghost@example.io");
            press(&mut window, CHANGE);
            window.get_by_label("Register ghost@example.io and send Cloudflare's verification email to it?");
            press(&mut window, answer);
            if answer == "No" {
                assert_eq!(writes(&window), Vec::<String>::new());
                continue;
            }
            assert_eq!(writes(&window), [format!("POST /accounts/{ACCOUNT}/email/routing/addresses")]);
            announced(
                &window,
                "Action needed: ghost@example.io registered — click the Cloudflare verification link in ghost@example.io's inbox \
                 (check Spam), then press Forward to this inbox with ghost@example.io on the Addresses screen. \
                 hello@example.com is unchanged and still forwards to owner@example.net",
            );
            // A notice in the dialog, not a failure of the screen: the addresses stay, and so does the inbox.
            window.get_by_label("example.com");
            window.get_by_label("Addresses");
            assert_eq!(typed(&window), "ghost@example.io");
        }
    }

    #[test]
    fn an_unverified_inbox_says_how_to_verify_it_and_changes_nothing() {
        let mut window = open("new@example.net");
        choose(&mut window, "hello@example.com", "pending@example.org");
        press(&mut window, CHANGE);
        assert!(window.state().dialog.is_empty(), "nothing to ask");
        announced(
            &window,
            "Not changed: pending@example.org is registered but not verified yet — click the Cloudflare verification link in \
             pending@example.org's inbox (check Spam; resend it from Cloudflare > example.com > Email > Email Routing > \
             Destination addresses), then press Forward to this inbox with pending@example.org on the Addresses screen. \
             hello@example.com is unchanged and still forwards to owner@example.net",
        );
        assert_eq!(writes(&window), Vec::<String>::new());
    }

    #[test]
    fn a_domain_without_an_address_to_change_says_so() {
        let mut listing = list::tests::parse(list::tests::SAMPLE);
        listing.addresses.clear();
        let mut window = crate::theme::harness().build_ui_state(
            move |ui, panel: &mut Panel| {
                screen(ui, &State::Loaded(listing.clone().into()), &mut false, panel);
            },
            Panel::default(),
        );
        window.run();
        window.get_by_label("No rule names a single address, so there is nothing to change here.");
        assert_eq!(window.query_all_by_label("Close").count(), 0);
    }

    #[test]
    fn an_address_of_another_domain_is_changed_on_that_domain() {
        let sample = list::tests::SAMPLE;
        let other = sample.replace("example.com", "example.dev");
        let listings = Listings { domains: [sample, &other].map(list::tests::parse).into(), skipped: Vec::new() };
        let mut window = crate::theme::harness().build_ui_state(
            |ui, (state, panel, asked): &mut (State<Listings>, Panel, Option<Change>)| {
                let (_, change) = screen(ui, state, &mut false, panel);
                *asked = change.or(asked.take());
            },
            (State::Loaded(listings), Panel::default(), None),
        );
        window.set_size(egui::vec2(1040.0, 680.0));
        window.run();
        window.get_by_label("hello@example.dev").click();
        window.run();
        window.get_by_label(ANOTHER).click();
        window.run();
        window.get_by_role(Role::TextInput).type_text("me@example.net");
        window.run();
        window.get_by_label(CHANGE).click();
        window.run();
        let (domain, address) = ("example.dev".into(), "hello@example.dev".into());
        let expected = Change { domain, address, inbox: "me@example.net".into() };
        assert_eq!(window.state().2, Some(expected));
        // Where a refused rule can be changed is on its own domain too.
        window.get_by_label("Close").click();
        window.run();
        window.get_by_label("bot@example.dev").click();
        window.run();
        window.get_by_label_contains("Cloudflare > example.dev > Email");
    }

    #[test]
    fn a_domain_in_domains_json_is_changed_there() {
        use std::os::unix::fs::PermissionsExt;
        let _environment = environment();
        crate::drop_exported_settings();
        let (url, requests, _) = serving(
            routes("work@example.org")
                .into_iter()
                .map(|(request, answer)| (request, vec![Reply::Result(answer)]))
                .collect(),
        );
        std::env::set_var("CMAIL_CF_API", url);
        let directory = TempDir::new();
        let private = |name: &str, text: &str| {
            let path = directory.0.join(name);
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            path
        };
        let record = |zone: &str| json!({"destination": "owner@example.net", "addresses": ["hello"], "zone_id": zone});
        let domains = json!({"example.org": record(&"c".repeat(32)), "example.com": record(ZONE)});
        let store = json!({"version": 1, "default": "example.org", "domains": domains});
        private("domains.json", &store.to_string());
        let env = private(".env", "CLOUDFLARE_API_TOKEN=synthetic-token\n");
        let (domain, address) = ("example.com".into(), "hello@example.com".into());
        let change = Change { domain, address, inbox: "work@example.org".into() };
        let workers = Workers::default();
        let path = env.clone();
        let operation = Operation::start(&workers, &egui::Context::default(), move |ctx| run(ctx, path, change));
        let crate::runner::Message::Ask(question) = crate::runner::tests::next(&operation) else {
            panic!("the change did not ask")
        };
        assert_eq!(question.shown, ["hello@example.com: owner@example.net -> work@example.org"]);
        question.answer(crate::runner::Answer::Yes);
        let crate::runner::Message::Done(result, _) = crate::runner::tests::next(&operation) else {
            panic!("the change asked again")
        };
        assert!(result.is_ok(), "{:?}", result.err().map(|error| describe(&error)));
        let saved = |domain| Config::saved_in_split(env.clone(), domain).unwrap().get("DEST_EMAIL").to_string();
        assert_eq!(saved("example.com"), "work@example.org");
        assert_eq!(saved("example.org"), "owner@example.net", "the default domain is left alone");
        let requests = requests.lock().unwrap();
        let writes: Vec<_> = requests.iter().filter(|request| !request.starts_with("GET ")).collect();
        assert_eq!(writes, [&format!("PUT /zones/{ZONE}/email/routing/rules/r1")]);
    }

    #[test]
    fn hints_name_cmail_with_the_file_unless_it_is_the_default() {
        let _environment = environment();
        assert_eq!(program(&config::default_path()), "cmail");
        let path = Path::new("/home/me/Zoë's \"mail\"/<b>.env");
        assert_eq!(program(path), r#"cmail --config '/home/me/Zoë'\''s "mail"/<b>.env'"#);
    }

    #[test]
    fn a_mouse_click_does_not_leave_the_focus_on_the_button_when_the_change_ends() {
        let mut window = open("new@example.net");
        choose(&mut window, "hello@example.com", "new@example.net");
        press(&mut window, CHANGE);
        press(&mut window, "Yes");
        announced(&window, "hello@example.com now forwards to new@example.net (was owner@example.net)");
        assert!(!window.get_by_label(CHANGE).is_focused(), "a mouse click must not leave a focus ring on the button");
    }

    #[test]
    fn a_press_from_the_keyboard_keeps_the_focus_in_the_dialog_when_the_change_ends() {
        let mut window = open("new@example.net");
        choose(&mut window, "hello@example.com", "new@example.net");
        window.get_by_label(CHANGE).focus();
        window.run();
        window.key_press(egui::Key::Enter);
        settle(&mut window);
        press(&mut window, "Yes");
        announced(&window, "hello@example.com now forwards to new@example.net (was owner@example.net)");
        assert!(window.get_by_label("Close").is_focused(), "nothing is left to change");
        press(&mut window, "Close");
        // One that was not made gives the button its focus back, to try again.
        choose(&mut window, "hello@example.com", "work@example.org");
        window.get_by_label(CHANGE).focus();
        window.run();
        window.key_press(egui::Key::Enter);
        settle(&mut window);
        press(&mut window, "No");
        assert!(window.get_by_label(CHANGE).is_focused());
    }

    #[test]
    fn a_change_that_goes_through_but_whose_reload_fails_is_done_and_says_so() {
        // The catch-all read fails once the rule has been written: the change itself succeeded.
        let mut overrides = HashMap::new();
        overrides.insert(
            format!("GET /zones/{ZONE}/email/routing/rules/catch_all"),
            vec![Reply::Changes {
                after: format!("PUT /zones/{ZONE}/email/routing/rules/r1"),
                before: Box::new(Reply::Result(json!({"enabled": true, "matchers": [{"type": "all"}],
                    "actions": [{"type": "forward", "value": ["pending@example.org"]}]}))),
                then: Box::new(Reply::Raw(
                    json!({"success": false, "errors": [{"code": 1000, "message": "synthetic reload failure"}]}),
                )),
            }],
        );
        let mut window = open_answering("new@example.net", overrides);
        choose(&mut window, "hello@example.com", "new@example.net");
        press(&mut window, CHANGE);
        press(&mut window, "Yes");
        assert_eq!(writes(&window), [format!("PUT /zones/{ZONE}/email/routing/rules/r1")]);
        // The change is reported done, and the failed reload is shown with it.
        announced(&window, "hello@example.com now forwards to new@example.net (was owner@example.net)");
        let reload = window.get_by_label_contains("Could not load the addresses again:");
        assert_eq!(reload.accesskit_node().live(), Live::Polite, "the reload failure is read out");
        // The addresses on screen are the ones from before the change, and the typed inbox was used.
        window.get_by_label("owner@example.net (verified)");
        assert_eq!(window.query_all_by_role(Role::TextInput).count(), 0, "what was typed has been used");
    }

    #[test]
    fn an_address_opens_from_the_keyboard_and_gets_the_focus_back_when_the_dialog_closes() {
        let mut window = open("new@example.net");
        for (key, close) in [(egui::Key::Space, egui::Key::Escape), (egui::Key::Enter, egui::Key::Enter)] {
            window.get_by_label("hello@example.com").focus();
            window.run();
            window.key_press(key);
            window.run();
            assert!(window.get_by_label("owner@example.net (now)").is_focused(), "{key:?}: on the inbox picked now");
            if close == egui::Key::Enter {
                window.get_by_label("Close").focus();
                window.run();
            }
            window.key_press(close);
            window.run();
            assert_eq!(window.query_all_by_label("Close").count(), 0, "{close:?} must close the dialog");
            assert!(
                window.get_by_label("hello@example.com").is_focused(),
                "{key:?}: the keyboard goes back to the row"
            );
        }
    }

    #[test]
    fn a_click_anywhere_on_the_row_of_an_address_opens_it() {
        let mut window = open("new@example.net");
        window.get_by_label("owner@example.net (verified)").click();
        window.run();
        window.get_by_label("Forward hello@example.com to");
        press(&mut window, "Close");
        // It opens fresh the next time, without what was typed or the outcome of the last change.
        choose(&mut window, "hello@example.com", "not an inbox");
        press(&mut window, CHANGE);
        window.get_by_label_contains("Not changed");
        press(&mut window, "Close");
        choose(&mut window, "hello@example.com", "");
        assert_eq!(window.query_all_by_role(Role::TextInput).count(), 0);
        assert_eq!(window.query_all_by_label_contains("Not changed").count(), 0);
    }

    #[test]
    fn the_dialog_stays_open_while_a_change_is_in_progress() {
        let mut window = open("new@example.net");
        choose(&mut window, "hello@example.com", "new@example.net");
        press(&mut window, CHANGE);
        assert!(window.get_by_label("Close").accesskit_node().is_disabled());
        // Escape answers the question, and does not close the dialog that says how the change ended.
        window.key_press(egui::Key::Escape);
        settle(&mut window);
        window.get_by_label_contains("Not changed: cancelled");
        press(&mut window, "Close");
        assert_eq!(window.query_all_by_label("Close").count(), 0);
    }

    #[test]
    fn a_write_that_got_no_clear_answer_is_not_called_unchanged() {
        let put = format!("PUT /zones/{ZONE}/email/routing/rules/r1");
        let failed = Reply::Status(502, json!({"success": false, "errors": [{"code": 1, "message": "bad gateway"}]}));
        let mut window = open_answering("new@example.net", HashMap::from([(put, vec![failed])]));
        choose(&mut window, "hello@example.com", "new@example.net");
        press(&mut window, CHANGE);
        press(&mut window, "Yes");
        let outcome = window.get_by_label_contains("Outcome unknown: Cloudflare API error: PUT ");
        assert_eq!(outcome.accesskit_node().live(), Live::Polite);
        assert_eq!(window.query_all_by_label_contains("Not changed").count(), 0);
        assert_eq!(typed(&window), "new@example.net", "what was typed stays");
    }

    #[test]
    fn the_navigation_keys_do_not_scroll_the_table_while_the_inbox_field_has_focus() {
        let mut listing = list::tests::parse(list::tests::SAMPLE);
        // Long addresses, so the table overflows sideways too and Left and Right would scroll it.
        let row = |n| list::Row {
            address: format!("a{n}.with.a.long.address@example.com"),
            target: "drop".into(),
            enabled: true,
        };
        listing.rows.extend((0..60).map(row));
        let mut window = crate::theme::harness().build_ui_state(
            |ui, (state, panel): &mut (State<Listings>, Panel)| {
                screen(ui, state, &mut false, panel);
            },
            (State::Loaded(listing.into()), Panel::default()),
        );
        window.set_size(egui::vec2(640.0, 420.0));
        window.run();
        // The list is longer than the window, so the keys would scroll it if they were not guarded.
        let bottom = window.ctx.content_rect().bottom();
        assert!(
            window.get_by_label("a59.with.a.long.address@example.com").rect().top() > bottom,
            "the list must not fit"
        );
        // Choose an address, so the inbox field exists, and give it the focus.
        window.get_by_label("hello@example.com").click();
        window.run();
        window.get_by_label(ANOTHER).click();
        window.run();
        window.get_by_role(Role::TextInput).focus();
        window.run();
        // Type an inbox, so the keys must move its text cursor and leave the text intact.
        window.get_by_role(Role::TextInput).type_text("owner@example");
        window.run();
        let value = |window: &Harness<'_, (State<Listings>, Panel)>| {
            window.get_by_role(Role::TextInput).accesskit_node().value().unwrap_or_default().to_string()
        };
        let text = value(&window);
        assert_eq!(text, "owner@example");
        let start = window.get_by_label("a0.with.a.long.address@example.com").rect();
        for key in
            [egui::Key::ArrowDown, egui::Key::ArrowLeft, egui::Key::ArrowRight, egui::Key::End, egui::Key::PageDown]
        {
            window.key_press(key);
            window.run();
            assert_eq!(
                window.get_by_label("a0.with.a.long.address@example.com").rect(),
                start,
                "{key:?} must move the text cursor, not scroll the table, while the field has focus"
            );
            assert_eq!(value(&window), text, "{key:?} must leave the typed inbox intact");
        }
        // Once the dialog is closed the same key does scroll, so the guard is what stops it.
        window.key_press(egui::Key::Escape);
        window.run();
        window.key_press(egui::Key::PageDown);
        window.run();
        assert!(
            window.get_by_label("a0.with.a.long.address@example.com").rect().top() < start.top(),
            "Page Down must scroll the table once the dialog is closed"
        );
    }

    #[test]
    fn the_table_fills_the_window_and_the_dialog_fits_the_smallest_one() {
        let mut window = open("new@example.net");
        let table = |window: &Harness<'_, Window>, text: &str| {
            window.get_by_role_and_label(Role::Table, "Addresses").get_by_label(text).rect()
        };
        // The columns spread over a wide window, and stay in a narrow one.
        window.set_size(egui::vec2(800.0, 420.0));
        window.run();
        assert!(table(&window, "Status").left() > 560.0, "{:?}", table(&window, "Status"));
        window.set_size(egui::vec2(500.0, 420.0));
        window.run();
        assert!(table(&window, "Status").right() <= 500.0, "{:?}", table(&window, "Status"));
        choose(&mut window, "hello@example.com", "");
        for text in ["Forward hello@example.com to", CHANGE, "Close"] {
            let rect = window.get_by_label(text).rect();
            let inside = rect.left() >= 0.0 && rect.right() <= 500.0 && rect.top() >= 0.0 && rect.bottom() <= 420.0;
            assert!(inside, "{text} is out of the window: {rect:?}");
        }
    }
}
