//! Changing where an address forwards, beside the Addresses table: to a typed inbox, to an inbox
//! saved for it, or saving an inbox to switch to later, as `cmail forward` does.
//!
//! Each change runs the cmail core's forward through [`crate::runner`], so it asks what the CLI asks:
//! the change is shown and asked first, and an inbox Cloudflare does not know is registered, which
//! sends Cloudflare's verification email, only after a yes. The core saves an inbox without asking,
//! so the panel asks first; a yes also makes the app wait for the save when it closes. The catch-all
//! is shown in the table but not changed.

use crate::list::{self, Listing};
use crate::runner::{describe, Operation, Workers};
use crate::State;
use cmail::config;
use cmail::context::Context;
use cmail::error::{die, Error, Result};
use cmail::forward::{quoted, Action, Forward, Request};
use eframe::egui;
use egui::accesskit::Live;
use std::path::{Path, PathBuf};

/// The panel's buttons. A next step names them too.
pub const CHANGE: &str = "Change to this inbox";
pub const SAVE: &str = "Save this inbox";
pub const SWITCH: &str = "Switch to a saved inbox";

/// A change the user asked for.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub address: String,
    pub action: Action,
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
    /// A change ended. `listing` is the addresses read again after it, when that load
    /// succeeded; `changed` is true when the change may have written to Cloudflare or the
    /// configuration file, so the screens that read them show the new state when next opened.
    Change { listing: Option<Listing>, changed: bool },
}

/// What the panel shows and what has been typed into it. It lives outside the listing, so a
/// reload keeps it.
#[derive(Default)]
pub struct Panel {
    /// The address being changed.
    chosen: Option<String>,
    /// The inbox typed for it.
    inbox: String,
    outcome: Option<Outcome>,
    /// The change in progress. Its value is how the change ended, with the listing loaded again
    /// after it, and whether a write was sent whose outcome is unknown.
    running: Option<Operation<(Result<Result<Listing>>, bool)>>,
    /// The button that started the last change.
    pressed: Option<&'static str>,
    /// Whether that button had the keyboard focus when it was pressed. Only a press from the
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
        let (outcome, listing, changed) = match answer {
            Ok(Ok(listing)) => (Outcome::Done(lines), Some(listing), true),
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
                let lines = std::iter::once(format!("{cue}: {}", describe(&error))).chain(lines).collect();
                (outcome(lines), None, changed)
            }
        };
        // What was typed stays until it has been used, so a refused change can be corrected.
        if matches!(outcome, Outcome::Done(_)) {
            self.inbox.clear();
        }
        self.outcome = Some(outcome);
        Ended::Change { listing, changed }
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

    /// Draw the panel; the change the user asked for, if any.
    fn view(&mut self, ui: &mut egui::Ui, listing: &Listing) -> Option<Change> {
        crate::subheading(ui, "Change where an address forwards");
        ui.label("The catch-all and rules without a single address are shown in the list but not changed here.");
        let asked = if listing.addresses.is_empty() {
            ui.label("No rule names a single address, so there is nothing to change here.");
            None
        } else {
            self.form(ui, listing)
        };
        self.show_outcome(ui);
        self.ended = false;
        asked
    }

    /// The address to change, where it forwards, the inbox field and the buttons.
    fn form(&mut self, ui: &mut egui::Ui, listing: &Listing) -> Option<Change> {
        let chosen = self.chosen.as_ref().and_then(|chosen| {
            listing.addresses.iter().find(|forwarding| forwarding.address.eq_ignore_ascii_case(chosen))
        });
        ui.add_space(4.0);
        let label = ui.label("Address");
        let mut keyboard = false;
        let combo = egui::ComboBox::from_id_salt("address to change")
            .selected_text(chosen.map_or("Choose an address", |forwarding| forwarding.address.as_str()))
            .width(ui.available_width())
            .show_ui(ui, |ui| {
                for forwarding in &listing.addresses {
                    // A rule the core would refuse is marked, so it is never chosen by surprise.
                    let label = if forwarding.changeable {
                        forwarding.address.clone()
                    } else {
                        format!("{} (not changeable)", forwarding.address)
                    };
                    let entry = ui.selectable_value(&mut self.chosen, Some(forwarding.address.clone()), label);
                    // The list closes by itself on a pointer click only, not on Space or Return.
                    if entry.clicked() {
                        keyboard = entry.has_focus();
                        ui.close();
                    }
                }
            });
        let combo = combo.response.labelled_by(label.id);
        if keyboard {
            combo.request_focus(); // the entry that had it is gone
        }
        let Some(forwarding) = chosen else {
            ui.label("Choose an address to change where it forwards.");
            return None;
        };
        let forwards: Vec<String> =
            forwarding.inboxes.iter().map(|(email, state)| format!("{email} ({state})")).collect();
        ui.label(format!(
            "Forwards to: {}",
            if forwards.is_empty() { "no inbox".to_string() } else { forwards.join(", ") }
        ));
        ui.label(format!(
            "Saved inboxes: {}",
            if forwarding.saved.is_empty() { "none".to_string() } else { forwarding.saved.join(", ") }
        ));
        ui.add_space(4.0);
        let label = ui.label("Inbox to change to or save");
        let field =
            egui::TextEdit::singleline(&mut self.inbox).hint_text("you@example.net").desired_width(f32::INFINITY);
        ui.add(field).labelled_by(label.id);
        let busy = self.busy();
        let mut pressed = None;
        ui.add_enabled_ui(!busy && forwarding.changeable, |ui| {
            for name in [CHANGE, SAVE, SWITCH] {
                let button = ui.button(name);
                if self.ended && self.pressed == Some(name) && self.keyboard {
                    button.request_focus();
                }
                if button.clicked() {
                    pressed = Some(name);
                    self.keyboard = button.has_focus();
                }
            }
        });
        if busy {
            ui.label("The buttons are off until the change in progress ends.");
        } else if !forwarding.changeable {
            // The core refuses this rule, so the panel says so before anything is tried, in the
            // core's own words, and names where the rule can be changed.
            ui.label(format!(
                "{} has more than one rule, a custom matcher, a Worker-managed rule or an action other than one forward, so cmail will not edit it. Change it in Cloudflare > {} > Email > Email Routing > Routing rules",
                forwarding.address, listing.domain
            ));
        }
        let pressed = pressed?;
        self.pressed = Some(pressed);
        let inbox = self.inbox.trim().to_string();
        let action = match pressed {
            CHANGE => Action::Destination(inbox),
            SAVE => Action::Save(inbox),
            _ => Action::Switch,
        };
        Some(Change { address: forwarding.address.clone(), action })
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

/// Draw the Addresses screen: the table, and once it has loaded, the panel beside it. True when the
/// user asked to reload, and the change they asked for, if any.
pub fn screen(
    ui: &mut egui::Ui,
    state: &State<Listing>,
    refocus: &mut bool,
    panel: &mut Panel,
) -> (bool, Option<Change>) {
    let State::Loaded(listing) = state else { return (crate::view(ui, state, refocus), None) };
    let size = ui.available_size();
    let layout = egui::Layout::top_down(egui::Align::Min);
    if size.x < 600.0 {
        // Too narrow for both side by side, as in a small window beside the sidebar: the panel goes
        // under the table, so every column of the table stays in view.
        let table = egui::vec2(size.x, (size.y * 0.55).max(160.0));
        let reload = ui
            .allocate_ui_with_layout(table, layout, |ui| {
                ui.set_min_width(table.x);
                ui.set_max_height(table.y);
                crate::view(ui, state, refocus)
            })
            .inner;
        ui.separator();
        let change =
            egui::ScrollArea::vertical().id_salt("change an address").show(ui, |ui| panel.view(ui, listing)).inner;
        return (reload, change);
    }
    let side = (size.x * 0.35).clamp(200.0, 280.0);
    ui.horizontal_top(|ui| {
        let table = egui::vec2((size.x - side - 3.0 * ui.spacing().item_spacing.x).max(0.0), size.y);
        let reload = ui
            .allocate_ui_with_layout(table, layout, |ui| {
                ui.set_min_width(table.x);
                crate::view(ui, state, refocus)
            })
            .inner;
        ui.separator();
        let change = ui.allocate_ui_with_layout(egui::vec2(side, size.y), layout, |ui| {
            egui::ScrollArea::vertical().id_salt("change an address").show(ui, |ui| panel.view(ui, listing)).inner
        });
        (reload, change.inner)
    })
    .inner
}

/// Make `change` as `cmail forward` makes it, then load the addresses again. An error
/// when nothing was changed, or when the user must act first.
pub(crate) fn run(ctx: &Context<'_>, path: PathBuf, change: Change) -> Result<Result<Listing>> {
    let Change { address, action } = change;
    let request = Request { address: address.clone(), domain: None, action: action.clone(), cmail: program(&path) };
    let forward = Forward::load(path.clone(), request)?;
    if let Action::Save(inbox) = &action {
        // An inbox the core refuses to save is not asked about: it says why instead, and writes nothing.
        if config::field_valid("DEST_EMAIL", inbox)
            && !ctx.prompts.confirm(&format!("Save {inbox} for {address} in {}?", path.display()))
        {
            return die("cancelled — nothing was changed");
        }
    }
    forward.run_in(ctx)?;
    Ok(list::load(ctx, path))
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
        state: State<Listing>,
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

    /// hello@example.com forwards to owner@example.net, and its file saves `saved` for it. The account
    /// has owner, new and work verified, and pending unverified; ghost@example.io is unregistered. A change
    /// that goes through ends at `to`.
    fn open(saved: &[&str], to: &str) -> Harness<'static, Window> {
        open_answering(saved, to, HashMap::new())
    }

    /// [`open`], with answers that can change once a write has been seen, so a read can fail after it.
    fn open_answering(saved: &[&str], to: &str, overrides: HashMap<String, Vec<Reply>>) -> Harness<'static, Window> {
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
        let saved = if saved.is_empty() {
            String::new()
        } else {
            format!("SAVED_INBOXES=hello@example.com:{}\n", saved.join(","))
        };
        let path = directory.config(&format!(
            "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\n\
             CLOUDFLARE_API_TOKEN=synthetic-token\nCF_ZONE_ID={ZONE}\nCF_ACCOUNT_ID={ACCOUNT}\n{saved}"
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
                if let Ended::Change { listing: Some(listing), .. } = window.panel.finished(&mut window.dialog) {
                    window.state = State::Loaded(listing);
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

    /// Choose `address` in the panel and type `inbox`.
    fn choose(window: &mut Harness<'_, Window>, address: &str, inbox: &str) {
        window.get_by_role(Role::ComboBox).click();
        window.run();
        window.get_by_role_and_label(Role::Button, address).click();
        window.run();
        if !inbox.is_empty() {
            window.get_by_role(Role::TextInput).focus();
            window.run();
            window.get_by_role(Role::TextInput).type_text(inbox);
            window.run();
        }
    }

    /// Press a button of the panel or the dialog, then wait for what the change does next.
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

    /// A line of the panel's outcome, which a screen reader reads out when it appears.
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
    fn the_addresses_and_the_catch_all_show_where_they_forward_and_the_chosen_one_its_saved_inboxes() {
        let mut window = open(&["owner@example.net", "work@example.org"], "new@example.net");
        // Each text sits in a cell of its row, so a screen reader reads an inbox with its address.
        let row = |window: &Harness<'_, Window>, text| {
            let cell = window.get_by_label(text).accesskit_node().parent().unwrap();
            cell.parent().unwrap().data().row_index()
        };
        assert_eq!(row(&window, "hello@example.com"), row(&window, "owner@example.net (verified)"));
        assert_eq!(row(&window, "catch-all"), row(&window, "pending@example.org (unverified)"));
        window.get_by_label(
            "The catch-all and rules without a single address are shown in the list but not changed here.",
        );
        window.get_by_label("Choose an address to change where it forwards.");
        assert_eq!(window.query_all_by_label(CHANGE).count(), 0, "nothing to change before an address is chosen");
        window.get_by_role(Role::ComboBox).click();
        window.run();
        assert_eq!(
            window.query_all_by_role_and_label(Role::Button, "catch-all").count(),
            0,
            "the catch-all is not offered"
        );
        window.get_by_role_and_label(Role::Button, "hello@example.com").click();
        window.run();
        window.get_by_label("Forwards to: owner@example.net (verified)");
        window.get_by_label("Saved inboxes: owner@example.net, work@example.org");
        for button in [CHANGE, SAVE, SWITCH] {
            window.get_by_label(button);
        }
        assert_eq!(writes(&window), Vec::<String>::new());
    }

    #[test]
    fn a_change_is_asked_first_then_made_and_the_addresses_loaded_again() {
        let mut window = open(&[], "new@example.net");
        choose(&mut window, "hello@example.com", " new@example.net ");
        press(&mut window, CHANGE);
        window.get_by_label("hello@example.com: owner@example.net -> new@example.net");
        window.get_by_label("Change where hello@example.com forwards?");
        assert_eq!(writes(&window), Vec::<String>::new(), "nothing is written before the answer");
        window.get_by_label("The buttons are off until the change in progress ends.");
        assert!(window.get_by_label(SAVE).accesskit_node().is_disabled(), "one change at a time");
        press(&mut window, "Yes");
        assert_eq!(writes(&window), [format!("PUT /zones/{ZONE}/email/routing/rules/r1")]);
        announced(&window, "hello@example.com now forwards to new@example.net (was owner@example.net)");
        announced(&window, "saved DEST_EMAIL=new@example.net: every configured address now forwards there");
        assert!(reloaded(&window), "the addresses must be read again after the change");
        assert_eq!(typed(&window), "", "a change that went through empties the field");
        assert!(config(&window).contains("DEST_EMAIL='new@example.net'"));
    }

    #[test]
    fn no_changes_nothing_and_keeps_the_typed_inbox() {
        let mut window = open(&[], "new@example.net");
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
        let mut window = open(&[], "new@example.net");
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
    fn an_address_whose_rule_the_core_would_refuse_is_marked_and_not_offered() {
        let mut overrides = HashMap::new();
        overrides.insert(
            format!("GET /zones/{ZONE}/email/routing/rules?per_page=50&page=1"),
            vec![Reply::Result(json!([rule("owner@example.net"), worker_rule()]))],
        );
        let mut window = open_answering(&[], "new@example.net", overrides);
        let notice = "bot@example.com has more than one rule, a custom matcher, a Worker-managed rule or an \
                      action other than one forward, so cmail will not edit it. Change it in Cloudflare > \
                      example.com > Email > Email Routing > Routing rules";
        // The combo marks the refused address and offers the changeable one unchanged.
        window.get_by_role(Role::ComboBox).click();
        window.run();
        window.get_by_role_and_label(Role::Button, "bot@example.com (not changeable)");
        window.get_by_role_and_label(Role::Button, "hello@example.com");
        window.get_by_role_and_label(Role::Button, "bot@example.com (not changeable)").click();
        window.run();
        // The panel says why before anything is tried, and no button can start a change.
        window.get_by_label(notice);
        for button in [CHANGE, SAVE, SWITCH] {
            assert!(window.get_by_label(button).accesskit_node().is_disabled(), "{button} must be off");
        }
        assert_eq!(writes(&window), Vec::<String>::new(), "nothing can be tried, so nothing is written");
        // The changeable address keeps its plain label, its buttons and no notice.
        choose(&mut window, "hello@example.com", "");
        assert_eq!(window.query_all_by_label(notice).count(), 0, "the notice is only for a refused rule");
        for button in [CHANGE, SAVE, SWITCH] {
            assert!(!window.get_by_label(button).accesskit_node().is_disabled(), "{button} stays on");
        }
    }

    #[test]
    fn saving_an_inbox_asks_first_and_writes_only_the_file() {
        for answer in ["No", "Yes"] {
            let mut window = open(&[], "new@example.net");
            let before = config(&window);
            choose(&mut window, "hello@example.com", "work@example.org");
            press(&mut window, SAVE);
            let question = format!("Save work@example.org for hello@example.com in {}?", window.state().path.display());
            window.get_by_label(&question);
            assert_eq!(config(&window), before, "nothing is saved before the answer");
            press(&mut window, answer);
            assert_eq!(writes(&window), Vec::<String>::new(), "{answer}: saving changes no rule");
            if answer == "No" {
                assert_eq!(config(&window), before);
                announced(&window, "Not changed: cancelled — nothing was changed");
                continue;
            }
            assert!(config(&window).contains("SAVED_INBOXES='hello@example.com:owner@example.net,work@example.org'"));
            announced(&window, "Saved inboxes for hello@example.com: owner@example.net (active), work@example.org");
            window.get_by_label("Saved inboxes: owner@example.net, work@example.org");
        }
    }

    /// Closing the window during an approved save waits for the save to finish (#142): another
    /// program holds the configuration's lock, as a write in progress would, so the save blocks
    /// inside the core until this test releases it.
    #[test]
    fn closing_during_an_approved_save_waits_for_the_save_to_finish() {
        let mut window = open(&[], "new@example.net");
        let path = window.state().path.clone();
        let locked = config::Locked::open(&path).unwrap();
        choose(&mut window, "hello@example.com", "work@example.org");
        press(&mut window, SAVE);
        // Answer yes without waiting for the change to end: it cannot, while the lock is held.
        window.get_by_label("Yes").click();
        window.run();
        // The save is blocked on the lock now, which the core says it is waiting for.
        let waiting = format!("waiting for another program to finish saving {}", path.display());
        let deadline = Instant::now() + Duration::from_secs(10);
        while window.state().panel.waiting().as_deref() != Some(waiting.as_str()) {
            assert!(Instant::now() < deadline, "the save never waited for the lock");
            std::thread::yield_now();
        }
        // The window closes: the app drops the operation, which stops its waits, and then waits
        // for the workers the user approved a question of, as main does after the window is gone.
        let workers = window.state().workers.clone();
        window.state_mut().panel.running = None;
        let (finished, finishing) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            workers.finish();
            let _ = finished.send(());
        });
        assert!(
            finishing.recv_timeout(Duration::from_millis(500)).is_err(),
            "finish returned before the approved save ended"
        );
        // The other program finishes its write: the save goes on, and finish returns once it ended.
        drop(locked);
        finishing.recv_timeout(Duration::from_secs(5)).expect("finish never returned once the save ended");
        assert!(
            config(&window).contains("SAVED_INBOXES='hello@example.com:owner@example.net,work@example.org'"),
            "{}",
            config(&window)
        );
    }

    #[test]
    fn closing_during_a_refused_save_waits_for_nothing() {
        let mut window = open(&[], "new@example.net");
        let before = config(&window);
        choose(&mut window, "hello@example.com", "work@example.org");
        press(&mut window, SAVE);
        press(&mut window, "No");
        // The window closes: finish waits only for operations the user approved a question of.
        let workers = window.state().workers.clone();
        let (finished, finishing) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            workers.finish();
            let _ = finished.send(());
        });
        finishing.recv_timeout(Duration::from_secs(5)).expect("finish waited for a save nobody approved");
        assert_eq!(config(&window), before, "a refused save wrote nothing");
    }

    #[test]
    fn an_inbox_that_cannot_be_saved_is_not_asked_about() {
        let mut window = open(&[], "new@example.net");
        let before = config(&window);
        choose(&mut window, "hello@example.com", "not an inbox");
        press(&mut window, SAVE);
        announced(&window, "Not changed: the inbox to save must be an email address such as you@example.net");
        assert_eq!(config(&window), before);
    }

    #[test]
    fn switching_takes_the_only_other_saved_inbox_or_asks_which() {
        // The only other saved inbox: no choice to make, but the change is still asked.
        let mut window = open(&["owner@example.net", "work@example.org"], "work@example.org");
        choose(&mut window, "hello@example.com", "");
        press(&mut window, SWITCH);
        window.get_by_label("hello@example.com: owner@example.net -> work@example.org");
        press(&mut window, "Yes");
        assert_eq!(writes(&window), [format!("PUT /zones/{ZONE}/email/routing/rules/r1")]);
        announced(&window, "hello@example.com now forwards to work@example.org (was owner@example.net)");
        drop(window); // it holds the environment

        let mut window = open(&["owner@example.net", "work@example.org", "new@example.net"], "new@example.net");
        choose(&mut window, "hello@example.com", "");
        press(&mut window, SWITCH);
        window.get_by_label("Which inbox should hello@example.com forward to?");
        // The buttons that opened it are disabled while it is open, so the dialog takes the focus.
        assert!(window.get_by_label("work@example.org (verified)").is_focused(), "the first inbox must have the focus");
        press(&mut window, "new@example.net (verified)");
        window.get_by_label("hello@example.com: owner@example.net -> new@example.net");
        press(&mut window, "Yes");
        assert_eq!(writes(&window), [format!("PUT /zones/{ZONE}/email/routing/rules/r1")]);
        assert!(reloaded(&window));
    }

    #[test]
    fn switching_without_another_saved_inbox_says_to_save_one_here() {
        let mut window = open(&[], "new@example.net");
        choose(&mut window, "hello@example.com", "");
        press(&mut window, SWITCH);
        announced(
            &window,
            "Not changed: hello@example.com forwards to owner@example.net and has no other saved inbox. To save one, press Save this inbox on the Addresses screen",
        );
        assert_eq!(writes(&window), Vec::<String>::new());
    }

    #[test]
    fn an_unregistered_inbox_is_sent_the_verification_email_after_a_yes_and_the_link_is_a_notice() {
        for answer in ["No", "Yes"] {
            let mut window = open(&[], "new@example.net");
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
                 (check Spam), then press Change to this inbox with ghost@example.io on the Addresses screen. \
                 hello@example.com is unchanged and still forwards to owner@example.net",
            );
            // A notice in the panel, not a failure of the screen: the addresses stay, and so does the inbox.
            window.get_by_label("example.com");
            window.get_by_label("Addresses");
            assert_eq!(typed(&window), "ghost@example.io");
        }
    }

    #[test]
    fn an_unverified_inbox_says_how_to_verify_it_and_changes_nothing() {
        let mut window = open(&[], "new@example.net");
        choose(&mut window, "hello@example.com", "pending@example.org");
        press(&mut window, CHANGE);
        assert!(window.state().dialog.is_empty(), "nothing to ask");
        announced(
            &window,
            "Not changed: pending@example.org is registered but not verified yet — click the Cloudflare verification link in \
             pending@example.org's inbox (check Spam; resend it from Cloudflare > example.com > Email > Email Routing > \
             Destination addresses), then press Change to this inbox with pending@example.org on the Addresses screen. \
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
                screen(ui, &State::Loaded(listing.clone()), &mut false, panel);
            },
            Panel::default(),
        );
        window.run();
        window.get_by_label("No rule names a single address, so there is nothing to change here.");
        assert_eq!(window.query_all_by_role(Role::ComboBox).count(), 0);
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
        let mut window = open(&[], "new@example.net");
        choose(&mut window, "hello@example.com", "new@example.net");
        press(&mut window, CHANGE);
        press(&mut window, "Yes");
        announced(&window, "hello@example.com now forwards to new@example.net (was owner@example.net)");
        assert!(!window.get_by_label(CHANGE).is_focused(), "a mouse click must not leave a focus ring on the button");
    }

    #[test]
    fn a_press_from_the_keyboard_gives_the_button_its_focus_back_when_the_change_ends() {
        let mut window = open(&[], "new@example.net");
        choose(&mut window, "hello@example.com", "new@example.net");
        window.get_by_label(CHANGE).focus();
        window.run();
        window.key_press(egui::Key::Enter);
        settle(&mut window);
        press(&mut window, "Yes");
        announced(&window, "hello@example.com now forwards to new@example.net (was owner@example.net)");
        assert!(window.get_by_label(CHANGE).is_focused(), "a press from the keyboard gets the focus back");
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
        let mut window = open_answering(&[], "new@example.net", overrides);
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
        assert_eq!(typed(&window), "", "a change that went through empties the field");
    }

    #[test]
    fn an_address_chosen_from_the_keyboard_closes_the_list() {
        let mut window = open(&[], "new@example.net");
        for key in [egui::Key::Space, egui::Key::Enter] {
            window.get_by_role(Role::ComboBox).focus();
            window.run();
            window.key_press(egui::Key::Space);
            window.run();
            window.get_by_role_and_label(Role::Button, "hello@example.com").focus();
            window.run();
            window.key_press(key);
            window.run();
            assert_eq!(window.state().panel.chosen.as_deref(), Some("hello@example.com"));
            let entries = window.query_all_by_role_and_label(Role::Button, "hello@example.com").count();
            assert_eq!(entries, 0, "{key:?} must close the list");
            assert!(window.get_by_role(Role::ComboBox).is_focused(), "{key:?}: the keyboard goes back to the field");
        }
    }

    #[test]
    fn a_write_that_got_no_clear_answer_is_not_called_unchanged() {
        let put = format!("PUT /zones/{ZONE}/email/routing/rules/r1");
        let failed = Reply::Status(502, json!({"success": false, "errors": [{"code": 1, "message": "bad gateway"}]}));
        let mut window = open_answering(&[], "new@example.net", HashMap::from([(put, vec![failed])]));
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
        listing.rows = (0..60).map(row).collect();
        let mut window = crate::theme::harness().build_ui_state(
            |ui, (state, panel): &mut (State<Listing>, Panel)| {
                screen(ui, state, &mut false, panel);
            },
            (State::Loaded(listing), Panel::default()),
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
        window.get_by_role(Role::ComboBox).click();
        window.run();
        window.get_by_role_and_label(Role::Button, "hello@example.com").click();
        window.run();
        window.get_by_role(Role::TextInput).focus();
        window.run();
        // Type an inbox, so the keys must move its text cursor and leave the text intact.
        window.get_by_role(Role::TextInput).type_text("owner@example");
        window.run();
        let value = |window: &Harness<'_, (State<Listing>, Panel)>| {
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
        // Once no field has the focus the same key does scroll, so the guard is what stops it.
        window.key_press(egui::Key::Escape);
        window.run();
        window.key_press(egui::Key::PageDown);
        window.run();
        assert!(
            window.get_by_label("a0.with.a.long.address@example.com").rect().top() < start.top(),
            "Page Down must scroll the table once no field has the focus"
        );
    }

    #[test]
    fn a_narrow_window_stacks_the_panel_under_the_table_and_keeps_its_controls_reachable() {
        let listing = list::tests::parse(list::tests::SAMPLE);
        let mut window = crate::theme::harness().build_ui_state(
            |ui, (state, panel): &mut (State<Listing>, Panel)| {
                screen(ui, state, &mut false, panel);
            },
            (State::Loaded(listing), Panel::default()),
        );
        let heading = "Change where an address forwards";
        // Wide: the panel sits beside the table, its heading above the first row.
        window.set_size(egui::vec2(720.0, 420.0));
        window.run();
        let row = window.get_by_label("hello@example.com").rect();
        assert!(window.get_by_label(heading).rect().top() < row.top(), "wide: the panel is beside the table");
        // Narrow: the panel stacks under the table, so the table keeps the whole width.
        window.set_size(egui::vec2(500.0, 800.0));
        window.run();
        let row = window.get_by_label("hello@example.com").rect();
        assert!(window.get_by_label(heading).rect().top() > row.top(), "narrow: the panel must stack under the table");
        let status = window.get_by_label("Status").rect();
        assert!(status.right() <= 500.0, "the Status column must stay in the window: {status:?}");
        // Narrower still, the columns overflow the table, and the keyboard still reaches every header.
        window.set_size(egui::vec2(360.0, 800.0));
        window.run();
        // The panel's combo shares the "Address" label with the first column header, so each header
        // is read inside the Addresses table, where its label is unique.
        let header = |window: &Harness<'_, (State<Listing>, Panel)>, text: &str| {
            window.get_by_role_and_label(Role::Table, "Addresses").get_by_label(text).rect()
        };
        let in_view = |rect: egui::Rect| rect.left() >= 8.0 && rect.right() <= 352.0;
        let first = header(&window, "Address");
        assert!(in_view(first), "the Address column header must start in view: {first:?}");
        let status = header(&window, "Status");
        assert!(!in_view(status), "at 360pt the table must be too narrow for every column: {status:?}");
        window.key_press(egui::Key::ArrowRight);
        window.run();
        for text in ["Forwards to", "Status"] {
            let rect = header(&window, text);
            assert!(in_view(rect), "Right must bring the {text} column header into view: {rect:?}");
        }
        window.key_press(egui::Key::ArrowLeft);
        window.run();
        let back = header(&window, "Address");
        assert_eq!(back.left(), first.left(), "Left must scroll back to the first column");
        assert!(in_view(back), "Left must bring the Address column header back into view: {back:?}");
        // Back to the narrow width, where the panel's controls stay reachable by keyboard.
        window.set_size(egui::vec2(500.0, 800.0));
        window.run();
        // The panel's controls stay reachable by keyboard at the narrow width.
        window.get_by_role(Role::ComboBox).click();
        window.run();
        window.get_by_role_and_label(Role::Button, "hello@example.com").click();
        window.run();
        window.get_by_role(Role::TextInput).focus();
        window.run();
        window.key_press(egui::Key::Tab);
        window.run();
        assert!(window.get_by_label(CHANGE).is_focused(), "Tab must reach the panel's buttons at a narrow width");
    }
}
