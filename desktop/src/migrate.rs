//! Offering to move the settings of every domain to `domains.json`, as `cmail config migrate` does.
//!
//! While the files are in the layout of cmail 0.8.0, a banner above every screen offers it. Its button shows the plan
//! that `cmail config migrate` prints, in a dialog that asks; the core makes the plan and does it, so both programs
//! write the same files. Not now hides the banner until the app starts again: nothing about it is saved.
//!
//! As the command does, it moves only the files at the default location, so the app offers it only when it was opened
//! on one of them.

use crate::runner::{describe_with, AppWords, Operation, Workers};
use crate::site::Home;
use crate::{theme, Dialogs};
use cmail::config;
use cmail::context::Context;
use cmail::domains;
use cmail::error::{Input, Part, Result, Step, Words};
use cmail::migrate::{self, Done};
use cmail::prompt::{Progress, Prompts, Wait, Waited};
use eframe::egui;
use egui::accesskit::Live;
use std::cell::{Cell, RefCell};
use std::path::Path;

/// The button that shows the plan and asks.
pub const SHOW: &str = "Show the plan";
/// The button that hides the banner until the app starts again.
pub const LATER: &str = "Not now";
/// The button that clears what the last run did.
pub const CLOSE: &str = "Close";

const OFFER: &str = "cmail can keep the settings of all domains in one file now, and they can share one token. \
                     You see the plan first, and nothing changes until you say yes.";
const WAIT: &str = "Another change is in progress. You can see the plan once it has ended.";

/// How a run ended that did not fail.
pub enum Ended {
    /// The user said no: nothing was changed.
    Declined,
    /// There was nothing to move, for the reason given.
    Nothing(String),
    Moved(Done),
}

/// Show the plan for the files at `default` and do it after a yes.
pub fn run(ctx: &Context<'_>, default: &Path) -> Result<Ended> {
    if domains::is_fresh(default) {
        return Ok(Ended::Nothing("The old files are gone, so there is nothing to move.".into()));
    }
    let plan = migrate::plan(default)?;
    let preview = "to see one first, use Preview on the Setup screen";
    let lines = plan.lines(preview, "in a terminal, run cmail domains import").join("\n");
    if plan.is_empty() {
        return Ok(Ended::Nothing(lines));
    }
    let asks = PlanFirst { asks: ctx.prompts, plan: lines, default: RefCell::default(), declined: Cell::default() };
    match plan.run(&Context::new(&asks), false) {
        Err(_) if asks.declined.get() => Ok(Ended::Declined),
        done => done.map(Ended::Moved),
    }
}

/// The prompts of a run, with the plan before each question. A dialog shows only what was reported since the last one,
/// and the core can ask for the default domain before it asks whether to go on.
struct PlanFirst<'a> {
    asks: &'a dyn Prompts,
    plan: String,
    /// The answer to the question about the default domain, which the plan does not know.
    default: RefCell<Option<String>>,
    declined: Cell<bool>,
}

impl PlanFirst<'_> {
    /// A label for each paragraph: a screen reader goes through them one by one.
    fn show(&self) {
        let chosen = self.default.borrow();
        for paragraph in self.plan.split("\n\n").chain(chosen.as_deref()) {
            self.asks.progress(Progress::Text(paragraph));
        }
    }
}

impl Prompts for PlanFirst<'_> {
    fn confirm(&self, question: &str) -> bool {
        self.show();
        let yes = self.asks.confirm(question);
        self.declined.set(!yes);
        yes
    }

    fn choose(&self, question: &str, options: &[String]) -> Option<usize> {
        self.show();
        let chosen = self.asks.choose(question, options);
        self.declined.set(chosen.is_none());
        let option = chosen.and_then(|index| options.get(index));
        *self.default.borrow_mut() = option.map(|option| format!("You chose as the default: {option}."));
        chosen
    }

    fn type_phrase(&self, question: &str, phrase: &str) -> Option<String> {
        self.asks.type_phrase(question, phrase)
    }

    fn ask(&self, question: &str, secret: bool) -> Option<String> {
        self.asks.ask(question, secret)
    }

    fn pause(&self) -> bool {
        self.asks.pause()
    }

    fn wait(&self, wait: &Wait<'_>) -> Waited {
        self.asks.wait(wait)
    }

    fn open_link(&self, url: &str) {
        self.asks.open_link(url);
    }

    fn progress(&self, event: Progress<'_>) {
        self.asks.progress(event);
    }

    fn cancelled(&self) -> bool {
        self.asks.cancelled()
    }
}

/// The app's words, with this banner's button for the step that migrates.
struct BannerWords;

impl Words for BannerWords {
    fn step(&self, step: &Step) -> String {
        match step {
            Step::Migrate => SHOW.into(),
            _ => AppWords.step(step),
        }
    }

    fn input(&self, input: Input) -> String {
        AppWords.input(input)
    }

    fn text(&self, text: &str, next: Option<&Part>) -> String {
        match (next, text.strip_suffix("run ")) {
            (Some(Part::Step(Step::Migrate)), Some(head)) => format!("{head}press "),
            _ => AppWords.text(text, next),
        }
    }
}

/// What the banner says of a run that ended.
fn outcome(done: &Done, default: &Path) -> Vec<String> {
    let store = default.with_file_name("domains.json");
    let (store, env) = (store.display(), default.display());
    let mut lines = vec![match done.moved {
        Some(1) => format!("Moved 1 domain to {store}. The tokens are in {env}."),
        Some(moved) => format!("Moved {moved} domains to {store}. The tokens are in {env}."),
        None => format!("Removed what was left of the old files. {store} has the settings."),
    }];
    match &done.default_domain {
        Some(domain) => lines.push(format!("The default domain is {domain}.")),
        None if done.domains.len() > 1 => lines
            .push("There is no default domain; to choose one, run cmail domains default DOMAIN in a terminal.".into()),
        None => {}
    }
    lines.push(format!(
        "The old files are in {}. They hold your tokens: delete them once you no longer need them.",
        done.backup.display()
    ));
    lines
}

/// The offer, and the run it started.
#[derive(Default)]
pub struct Offer {
    /// There are files to move, as of the last look.
    due: bool,
    /// Not now was pressed. Only a new start of the app offers it again.
    later: bool,
    /// A run failed: it can have stopped with `domains.json` in use and old files left, which another one removes.
    stopped: bool,
    running: Option<Operation<Ended>>,
    /// What the last run did, or why it stopped, until it is closed or another run ends that was not declined.
    outcome: Vec<String>,
    /// The button had the keyboard focus when it was pressed. A click leaves no focus ring the user did not cause.
    keyboard: bool,
    /// The run has just ended: the button that is there then gets the focus, once.
    give_back: bool,
    /// The banner was closed from the keyboard: the next frame gives the focus to the screen below.
    refocus: bool,
}

impl Offer {
    /// See whether there is anything to move for `home`. Files that the app was not opened on are not looked at.
    pub fn look(&mut self, home: &Home) {
        let default = config::default_path();
        let is_managed = home.file() == default || config::is_own_file(home.file());
        let is_left = || self.stopped && !migrate::plan(&default).is_ok_and(|plan| plan.is_empty());
        self.due = is_managed && (migrate::is_due(&default) || is_left());
    }

    pub fn busy(&self) -> bool {
        self.running.is_some()
    }

    /// Make the plan and ask, unless that is in progress.
    pub fn start(&mut self, workers: &Workers, window: &egui::Context) {
        if self.busy() {
            return;
        }
        let default = config::default_path();
        self.running = Some(Operation::start(workers, window, move |ctx| run(ctx, &default)));
    }

    /// Take the end of the run; whether files can have changed. A question it asks joins the dialogs waiting.
    pub fn finished(&mut self, dialog: &mut Dialogs) -> bool {
        let Some((ended, lines)) = crate::ended(&mut self.running, dialog) else { return false };
        self.give_back = std::mem::take(&mut self.keyboard);
        self.outcome = match ended {
            Ok(Ended::Declined) => return false,
            Ok(Ended::Nothing(why)) => vec![why],
            Ok(Ended::Moved(done)) => outcome(&done, &config::default_path()),
            Err(error) => {
                self.stopped = true;
                std::iter::once(format!("Stopped: {}", describe_with(&error, &BannerWords))).chain(lines).collect()
            }
        };
        true
    }

    fn is_offered(&self) -> bool {
        self.due && !self.later
    }
}

/// Draw the banner above every screen, if there is anything to offer or to say; whether to start. While `changing`, a
/// change is in progress that the files must not move under.
///
/// As [`crate::recheck::banner`], it keeps the ids of the widgets below it when it comes or goes.
pub fn banner(ui: &mut egui::Ui, offer: &mut Offer, changing: bool) -> bool {
    let draw = |ui: &mut egui::Ui| {
        if std::mem::take(&mut offer.refocus) && ui.memory(|memory| memory.focused().is_none()) {
            ui.memory_mut(|memory| memory.move_focus(egui::FocusDirection::Next));
        }
        if !offer.is_offered() && !offer.busy() && offer.outcome.is_empty() {
            return false;
        }
        let start = theme::offer_frame().show(ui, |ui| contents(ui, offer, changing)).inner;
        ui.add_space(theme::GAP * 2.0);
        start
    };
    ui.push_id("migration banner", draw).inner
}

fn contents(ui: &mut egui::Ui, offer: &mut Offer, changing: bool) -> bool {
    ui.set_width(ui.available_width());
    let offered = [OFFER.to_string()];
    let lines = if offer.outcome.is_empty() { &offered[..] } else { &offer.outcome };
    for line in lines {
        let label = ui.label(line);
        ui.ctx().accesskit_node_builder(label.id, |node| node.set_live(Live::Polite));
    }
    let is_offered = offer.is_offered() || offer.busy();
    if is_offered && changing {
        ui.label(WAIT);
    }
    let mut start = false;
    // The buttons keep their ids, and so the focus, when a line above them comes or goes.
    let place = egui::UiBuilder::new().scope_id(ui.make_persistent_id("migration actions"));
    ui.scope_builder(place, |ui| {
        ui.horizontal(|ui| {
            let mut first = None;
            if is_offered {
                let show = ui.add_enabled(!changing && !offer.busy(), egui::Button::new(SHOW));
                if show.clicked() {
                    start = true;
                    offer.keyboard = show.has_focus();
                }
                first = Some(show);
            }
            let close = ui.add_enabled(!offer.busy(), egui::Button::new(if is_offered { LATER } else { CLOSE }));
            if close.clicked() {
                offer.later |= is_offered;
                offer.outcome.clear();
                // It moves on at the next frame, when this Enter cannot press the widget that takes it.
                if close.has_focus() {
                    close.surrender_focus();
                    offer.refocus = true;
                    ui.ctx().request_repaint();
                }
            }
            if std::mem::take(&mut offer.give_back) {
                first.filter(egui::Response::enabled).unwrap_or(close).request_focus();
            }
        });
    });
    start
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::kept::Kept;
    use crate::runner::tests::{cloudflare, Log};
    use crate::site::tests::{private, split};
    use crate::tests::{app_window, environment, selector_value, shown_screen, tree_text, Environment, TempDir};
    use crate::{addresses, selector, settings, setup, App, Outcome, Screen, State};
    use egui::accesskit::Role;
    use egui_kittest::{kittest::NodeT, kittest::Queryable, Harness};
    use serde_json::json;
    use std::collections::{BTreeMap, HashMap};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    const QUESTION: &str = "Change the configuration files like this? Nothing changes at Cloudflare.";

    /// The zone of each domain of [`files`].
    const ZONES: [(&str, char); 3] = [("example.com", 'a'), ("example.org", 'c'), ("example.net", 'd')];

    fn settings_of(domain: &str, token: &str, more: &str) -> String {
        let zone = ZONES.iter().find(|(name, _)| *name == domain).map(|(_, zone)| zone.to_string().repeat(32));
        format!(
            "DOMAIN={domain}\nDEST_EMAIL=me@{domain}\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN={token}\nCF_ZONE_ID={}\n{more}",
            zone.unwrap()
        )
    }

    /// Files of cmail 0.8.0 for three domains: two share a token, one has its own.
    pub fn files() -> Vec<(&'static str, String)> {
        let net = "CF_SENDING_TOKEN=token-send\nSAVED_INBOXES='hello@example.net:me@example.net'\n";
        vec![
            (".env", format!("# mine\n{}", settings_of("example.com", "token-1", "NOTIFY_FROM=alerts\n"))),
            ("domains/example.org.env", settings_of("example.org", "token-1", "")),
            ("domains/example.net.env", settings_of("example.net", "token-2", net)),
        ]
    }

    /// [`files`] when the default file is for no domain, so that the default one is a question.
    pub fn without_default() -> Vec<(&'static str, String)> {
        let mut files = files();
        files[0].1 = "CLOUDFLARE_API_TOKEN=token-1\n".into();
        files
    }

    /// Write `files` where the default file is once XDG_CONFIG_HOME is `home`; that file.
    pub fn write(home: &TempDir, files: &[(&str, String)]) -> PathBuf {
        for (name, text) in files {
            private(home, &format!("cmail/{name}"), text);
        }
        for directory in ["cmail", "cmail/domains"].map(|name| home.0.join(name)) {
            if directory.exists() {
                fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        home.0.join("cmail/.env")
    }

    /// Everything below `directory`: the mode and the content of each file, and the mode of each directory.
    pub fn tree(directory: &Path) -> BTreeMap<String, (u32, String)> {
        let mut found = BTreeMap::new();
        for entry in fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let (path, name) = (entry.path(), entry.file_name().to_string_lossy().into_owned());
            let mode = entry.metadata().unwrap().permissions().mode() & 0o777;
            if path.is_dir() {
                let below = tree(&path).into_iter().map(|(below, data)| (format!("{name}/{below}"), data));
                found.extend(below);
                found.insert(name + "/", (mode, String::new()));
            } else {
                found.insert(name, (mode, fs::read_to_string(path).unwrap()));
            }
        }
        found
    }

    /// The app without --config, on files in a temporary directory.
    struct Opened {
        window: Harness<'static, App>,
        env: PathBuf,
        requests: Log<String>,
        home: TempDir,
        _environment: Environment,
    }

    impl Opened {
        fn new(files: &[(&str, String)]) -> Opened {
            Opened::selecting(files, None, egui::vec2(1040.0, 900.0))
        }

        fn selecting(files: &[(&str, String)], domain: Option<&str>, size: egui::Vec2) -> Opened {
            let environment = environment();
            crate::drop_exported_settings();
            let home = TempDir::new();
            let env = write(&home, files);
            let routes = ZONES.map(|(domain, zone)| {
                let id = zone.to_string().repeat(32);
                (
                    format!("GET /zones/{id}"),
                    json!({"id": id, "name": domain, "status": "active", "account": {"id": id}}),
                )
            });
            let (url, requests) = cloudflare(HashMap::from(routes));
            std::env::set_var("CMAIL_CF_API", url);
            // Put back when the test ends.
            std::env::set_var("XDG_CONFIG_HOME", &home.0);
            assert_eq!(config::default_path(), env, "never the real one");
            let window = app_window(app(domain), size);
            Opened { window, env, requests, home, _environment: environment }
        }

        fn directory(&self) -> &Path {
            self.env.parent().unwrap()
        }

        fn tree(&self) -> BTreeMap<String, (u32, String)> {
            tree(self.directory())
        }

        /// Draw frames until `is` holds.
        fn wait(&mut self, what: &str, is: impl Fn(&App) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !is(self.window.state()) {
                assert!(Instant::now() < deadline, "{what}: {:?}", tree_text(&self.window));
                std::thread::sleep(Duration::from_millis(5));
                self.window.step();
            }
            self.window.run_steps(3);
        }

        fn press(&mut self, label: &str) {
            self.window.get_by_role_and_label(Role::Button, label).click();
            self.window.step();
        }

        /// Press `button`, and wait for the question it leads to.
        fn ask(&mut self, button: &str) {
            self.press(button);
            self.wait("no question", |app| !app.dialog.is_empty());
        }

        /// Answer with `button`, and wait for the end of the run.
        fn answer(&mut self, button: &str) {
            self.press(button);
            self.wait("the run never ended", |app| !app.migrate.busy());
        }

        fn has(&self, label: &str) -> bool {
            self.window.query_all_by_label(label).count() > 0
        }

        /// Whether the dialog on screen has each of `lines` in its text.
        #[track_caller]
        fn shows(&self, lines: &[&str]) {
            let text = tree_text(&self.window);
            for line in lines {
                assert!(text.iter().any(|text| text.contains(line)), "{line} in {text:#?}");
            }
        }
    }

    impl Drop for Opened {
        fn drop(&mut self) {
            let _ = fs::set_permissions(self.home.0.join("cmail/domains"), fs::Permissions::from_mode(0o700));
        }
    }

    /// The app, started without --config. Its rechecks are off: they read the zones too.
    fn app(domain: Option<&str>) -> App {
        let mut home = Home::new(None);
        home.select(domain.map(String::from));
        opened_on(home)
    }

    fn opened_on(home: Home) -> App {
        let mut app = App::new(&egui::Context::default(), home, Workers::default(), None, Outcome::default());
        app.recheck.stop();
        app
    }

    const PLAN: [&str; 4] = [
        "move the settings to domains.json; .env keeps the tokens.",
        "example.org, from domains/example.org.env",
        "Copy the old files to backup-DATE-TIME; the copies hold your tokens",
        "Delete domains/example.net.env, domains/example.org.env",
    ];

    #[test]
    fn the_plan_is_shown_before_the_question_and_no_changes_nothing() {
        let mut opened = Opened::new(&files());
        let before = opened.tree();
        assert!(opened.has(OFFER));
        for no in ["No", "Escape"] {
            opened.ask(SHOW);
            opened.shows(&PLAN);
            opened.shows(&["The default domain is example.com.", QUESTION]);
            let is_off = |opened: &Opened| opened.window.get_by_label("Reload").accesskit_node().is_disabled();
            assert!(is_off(&opened), "nothing on the screen below can start a change now");
            assert_eq!(opened.tree(), before, "nothing before the answer");
            if no == "Escape" {
                opened.window.key_press(egui::Key::Escape);
                opened.wait("the run never ended", |app| !app.migrate.busy());
            } else {
                opened.answer(no);
            }
            assert_eq!(opened.tree(), before, "{no}: no file and no backup");
            assert!(!is_off(&opened));
            assert!(opened.has(OFFER) && opened.has(SHOW), "{no}: it is still offered");
            assert_eq!(opened.window.query_all_by_label_contains("cancelled").count(), 0, "a no is not a failure");
        }
    }

    /// The core asks for the default domain first, and only then whether to go on.
    #[test]
    fn each_question_shows_the_plan_and_a_no_to_either_changes_nothing() {
        let mut opened = Opened::new(&without_default());
        let before = opened.tree();
        let which = "Which domain is the default, for commands that name none?";
        opened.ask(SHOW);
        opened.shows(&PLAN);
        opened.shows(&[which]);
        opened.answer("Cancel");
        assert_eq!(opened.tree(), before);
        assert!(opened.has(SHOW));

        opened.ask(SHOW);
        opened.ask("example.org");
        assert!(!opened.has(which));
        opened.shows(&PLAN);
        opened.shows(&["You chose as the default: example.org.", QUESTION]);
        opened.answer("No");
        assert_eq!(opened.tree(), before);

        opened.ask(SHOW);
        opened.ask("example.org");
        opened.answer("Yes");
        opened.shows(&["Moved 2 domains to ", "The default domain is example.org.", "They hold your tokens"]);
        let store = cmail::store::Store::read(&opened.directory().join("domains.json")).unwrap();
        assert_eq!(store.default_domain().unwrap().as_deref(), Some("example.org"));
    }

    #[test]
    fn not_now_hides_the_banner_until_the_app_starts_again() {
        let mut opened = Opened::new(&files());
        let before = opened.tree();
        opened.press(LATER);
        opened.window.run_steps(3);
        for screen in [Screen::Inboxes, Screen::Health, Screen::Settings, Screen::Setup, Screen::Addresses] {
            opened.window.state_mut().screen = screen;
            shown_screen(&mut opened.window);
            assert!(!opened.has(OFFER) && !opened.has(SHOW) && !opened.has(LATER), "{screen:?}");
        }
        opened.press("Reload");
        shown_screen(&mut opened.window);
        assert!(!opened.has(OFFER), "a reload does not bring it back");
        assert_eq!(opened.tree(), before, "nothing about it is saved");
        let again = app_window(app(None), egui::vec2(1040.0, 900.0));
        again.get_by_label(OFFER);
    }

    #[test]
    fn afterwards_every_screen_reads_again_and_the_same_domain_stays_selected() {
        for selected in [Some("example.org"), None] {
            let mut opened = Opened::selecting(&files(), selected, egui::vec2(1040.0, 900.0));
            let of_one = [Screen::Health, Screen::Settings, Screen::Sending, Screen::SendAs];
            let every = [Screen::Addresses, Screen::Inboxes, Screen::Domains];
            for screen in every.into_iter().chain(of_one) {
                opened.window.state_mut().screen = screen;
                shown_screen(&mut opened.window);
            }
            let shown = opened.window.state().shown.clone();
            assert!(!shown.is_split());
            opened.window.state_mut().screen = Screen::Domains;
            opened.window.run_steps(3);
            opened.requests.lock().unwrap().clear();
            opened.ask(SHOW);
            opened.press("Yes");
            opened.wait("nothing was moved", |app| !app.migrate.busy());

            let app = opened.window.state();
            assert_eq!(app.home.selected(), selected);
            assert_eq!(selector_value(&opened.window).as_deref(), Some(selected.unwrap_or(selector::ALL)));
            assert_eq!((app.shown.domain(), app.shown.is_split()), (selected.unwrap_or("example.com"), true));
            assert_eq!(app.screen, Screen::Domains);
            assert!(app.inboxes.unread() && app.recheck.is_due(), "read again when next shown");
            let unread = |kept: &Kept| {
                kept.health.unread() && kept.settings.unread() && kept.sending.unread() && kept.send_as.unread()
            };
            assert!(app.kept.values().all(unread));
            opened.window.state_mut().recheck.stop();
            // The screen on show and the addresses load at once, each other one when it is shown: each asks for
            // every domain again.
            for screen in [Screen::Domains, Screen::Inboxes, Screen::Addresses] {
                opened.window.state_mut().screen = screen;
                shown_screen(&mut opened.window);
                opened.wait("the addresses never loaded", |app| !app.addresses.busy());
                let asked = std::mem::take(&mut *opened.requests.lock().unwrap());
                let is_read = |zone: char| {
                    asked.iter().any(|request| request.contains(&format!("/zones/{}", zone.to_string().repeat(32))))
                };
                // Loading the first screen loaded the addresses too.
                assert!(
                    screen == Screen::Addresses || ZONES.iter().all(|(_, zone)| is_read(*zone)),
                    "{screen:?}: {asked:?}"
                );
            }
            if selected.is_some() {
                opened.window.state_mut().screen = Screen::Settings;
                shown_screen(&mut opened.window);
                let Some(State::Loaded(settings)) = &opened.window.state_mut().kept().settings.state else {
                    panic!("no settings")
                };
                assert!(settings.site.is_split() && settings.site.domain() == "example.org");
            }
            assert!(!opened.has(OFFER) && !opened.has(SHOW), "there is nothing left to offer");
            opened.press(CLOSE);
            opened.window.run_steps(3);
            assert!(!opened.has(CLOSE) && opened.window.query_all_by_label_contains("Moved 3").count() == 0);
        }
    }

    /// What was typed for a domain is kept for it although its settings are in another place now.
    #[test]
    fn what_was_typed_for_a_domain_goes_with_it() {
        let mut opened = Opened::selecting(&files(), Some("example.org"), egui::vec2(1040.0, 1400.0));
        opened.window.state_mut().screen = Screen::Sending;
        shown_screen(&mut opened.window);
        opened.window.state_mut().screen = Screen::Settings;
        shown_screen(&mut opened.window);
        let import = opened.window.get_by_role(Role::MultilineTextInput);
        import.focus();
        import.type_text("/tmp/typed.env");
        opened.window.run_steps(3);
        opened.ask(SHOW);
        opened.answer("Yes");
        shown_screen(&mut opened.window);
        let import = opened.window.get_by_role(Role::MultilineTextInput).accesskit_node();
        assert_eq!(import.value().as_deref(), Some("/tmp/typed.env"));
    }

    #[test]
    fn it_is_offered_only_for_the_old_layout_at_the_default_location() {
        let _environment = environment();
        crate::drop_exported_settings();
        std::env::set_var("CMAIL_CF_API", "http://127.0.0.1:9");
        let home = TempDir::new();
        std::env::set_var("XDG_CONFIG_HOME", &home.0);
        let offered = |file: Option<PathBuf>| opened_on(Home::new(file)).migrate.is_offered();
        assert!(!offered(None), "a fresh start");
        let env = write(&home, &files());
        assert_eq!(config::default_path(), env);
        assert!(offered(None) && offered(Some(env.clone())));
        assert!(offered(Some(env.with_file_name("domains").join("example.org.env"))), "as cmail says it there");
        let elsewhere = TempDir::new();
        assert!(!offered(Some(elsewhere.config("DOMAIN=example.com\n"))));
        assert!(!offered(Some(private(&elsewhere, ".env", "DOMAIN=example.com\n"))), "cmail config migrate refuses it");
        assert!(!offered(Some(private(&home, "cmail/work.env", "DOMAIN=example.com\n"))));

        let done = TempDir::new();
        std::env::set_var("XDG_CONFIG_HOME", &done.0);
        let record = json!({"version": 1, "domains": {"example.com": {}}});
        let env = split(&done, "CLOUDFLARE_API_TOKEN=shared\n", &record);
        fs::create_dir(done.0.join("cmail")).unwrap();
        for file in [env.clone(), env.with_file_name("domains.json")] {
            fs::rename(&file, done.0.join("cmail").join(file.file_name().unwrap())).unwrap();
        }
        assert!(!offered(None), "domains.json is in use");
    }

    /// The app opened on a domain's own file: that is gone afterwards, and its path stands for the domain.
    #[test]
    fn the_app_on_the_file_of_one_domain_goes_on_with_it() {
        let mut opened = Opened::new(&files());
        let own = opened.directory().join("domains/example.org.env");
        opened.window = app_window(opened_on(Home::new(Some(own.clone()))), egui::vec2(1040.0, 900.0));
        opened.ask(SHOW);
        opened.answer("Yes");
        shown_screen(&mut opened.window);
        assert!(!own.exists());
        let app = opened.window.state();
        assert_eq!((app.home.selected(), app.shown.is_split()), (Some("example.org"), true));
        assert_eq!(app.shown.config().unwrap().get("DEST_EMAIL"), "me@example.org");
    }

    #[test]
    fn files_that_changed_since_the_plan_stay_and_the_banner_names_its_own_button() {
        let mut opened = Opened::new(&files());
        opened.ask(SHOW);
        let own = opened.directory().join("domains/example.org.env");
        fs::write(&own, settings_of("example.org", "token-3", "")).unwrap();
        let before = opened.tree();
        opened.answer("Yes");
        opened.shows(&["Stopped: the configuration files are not as planned any more; nothing was changed — to see the new plan, press Show the plan again"]);
        assert_eq!(opened.tree(), before);
        opened.ask(SHOW);
        opened.answer("Yes");
        assert!(opened.directory().join("domains.json").exists());
    }

    /// A run that stops once domains.json is in use: the screens follow, and the rest is offered until it is done.
    #[test]
    fn a_run_that_stopped_half_way_is_offered_again_and_finishes() {
        let mut opened = Opened::selecting(&files(), Some("example.org"), egui::vec2(1040.0, 900.0));
        let own = opened.directory().join("domains");
        opened.ask(SHOW);
        fs::set_permissions(&own, fs::Permissions::from_mode(0o500)).unwrap();
        opened.answer("Yes");
        opened
            .shows(&["Stopped: domains.json is in use, but could not delete ", "press Show the plan again to finish"]);
        let app = opened.window.state();
        assert_eq!((app.home.selected(), app.shown.is_split()), (Some("example.org"), true));
        opened.ask(SHOW);
        opened.shows(&["domains.json is in use already; remove what is left of the old files."]);
        opened.answer("No");
        opened.shows(&["Stopped: domains.json is in use, but could not delete "]); // that is still so
        assert!(!opened.has(OFFER));
        opened.ask(SHOW);
        fs::set_permissions(&own, fs::Permissions::from_mode(0o700)).unwrap();
        opened.answer("Yes");
        opened.shows(&["Removed what was left of the old files."]);
        assert_eq!(fs::read_dir(own).unwrap().count(), 0);
        assert!(!opened.has(SHOW));
    }

    #[test]
    fn a_file_that_is_not_valid_is_named_and_nothing_changes() {
        let mut files = files();
        files[1].1 = "DOMAIN=example.org\nDOMAIN=example.org\n".into();
        let mut opened = Opened::new(&files);
        let before = opened.tree();
        opened.press(SHOW);
        opened.wait("the plan never ended", |app| !app.migrate.busy());
        opened.shows(&["Stopped: nothing was changed — ", "domains/example.org.env"]);
        assert!(opened.window.state().dialog.is_empty(), "there is nothing to say yes to");
        assert_eq!(opened.tree(), before);
        assert!(opened.has(SHOW), "it can be tried again once the file is right");
    }

    #[test]
    fn the_plan_waits_for_a_change_in_progress() {
        let mut opened = Opened::selecting(&files(), Some("example.org"), egui::vec2(1040.0, 900.0));
        let app = opened.window.state_mut();
        app.kept().settings.state = Some(State::Loaded(settings::load(app.shown.clone()).unwrap()));
        let save = settings::Action::Save { key: "NOTIFY_FROM", value: "alerts".into() };
        app.change_settings(&egui::Context::default(), save);
        opened.wait("no question", |app| !app.dialog.is_empty());
        assert!(opened.window.get_by_label(SHOW).accesskit_node().is_disabled());
        assert!(opened.has(WAIT));
        opened.press("No");
        opened.wait("the change never ended", |app| !app.changing());
        assert!(!opened.window.get_by_label(SHOW).accesskit_node().is_disabled() && !opened.has(WAIT));
    }

    #[test]
    fn a_setup_an_address_and_sending_are_changes_too() {
        let mut opened = Opened::selecting(&files(), Some("example.org"), egui::vec2(1040.0, 900.0));
        let app = opened.window.state_mut();
        let (workers, ctx) = (Workers::default(), egui::Context::default());
        assert!(!app.changing());
        let request = setup::Request { site: app.shown.clone(), overrides: Default::default(), may_start: false };
        app.setup.start(&workers, &ctx, setup::Action::Preview(request));
        assert!(app.changing(), "a setup");
        app.setup = setup::Wizard::default();
        assert!(!app.changing());
        let (domain, address) = ("example.org".into(), "hello@example.org".into());
        let change = addresses::Change { domain, address, inbox: "new@example.net".into() };
        app.panel.start(&workers, &ctx, &app.home, change);
        assert!(app.changing(), "an address");
        app.panel = addresses::Panel::default();
        assert!(!app.changing());
        app.kept().sending.enable_with(Operation::start(&workers, &ctx, |_| cmail::error::die("stopped")));
        assert!(app.changing(), "sending");
    }

    /// `cmail config migrate` can do it in a terminal while the banner is on screen.
    #[test]
    fn files_that_were_moved_meanwhile_are_read_again_and_nothing_is_asked() {
        let mut opened = Opened::selecting(&files(), Some("example.org"), egui::vec2(1040.0, 900.0));
        let (env, (done, ended)) = (opened.env.clone(), std::sync::mpsc::channel());
        let _elsewhere = Operation::start(&Workers::default(), &egui::Context::default(), move |ctx| {
            let moved = migrate::plan(&env)?.run(ctx, true)?;
            let _ = done.send(moved.moved);
            Ok(())
        });
        assert_eq!(ended.recv(), Ok(Some(3)));
        assert!(opened.has(OFFER) && opened.has(SHOW), "the banner does not know yet");
        let moved = opened.tree();
        opened.press(SHOW);
        opened.wait("the run never ended", |app| !app.migrate.busy());
        assert!(opened.window.state().dialog.is_empty(), "there is nothing to say yes to");
        opened.shows(&["domains.json is in use already; there is nothing to migrate."]);
        assert!(!opened.has(SHOW) && opened.has(CLOSE));
        let app = opened.window.state();
        assert_eq!((app.home.selected(), app.shown.is_split()), (Some("example.org"), true));
        assert_eq!(opened.tree(), moved);
    }

    /// Where the plan names what to do next, it is what the app has for it, or a command for a terminal.
    #[test]
    fn the_plan_names_the_next_steps_in_the_words_of_the_app() {
        let mut files = files();
        files[1].1 += "DRY_RUN=1\n";
        files.push(("work.env", "DOMAIN=example.edu\nDEST_EMAIL=me@example.edu\n".into()));
        let mut opened = Opened::new(&files);
        opened.ask(SHOW);
        opened.shows(&[
            "is no longer only a preview — to see one first, use Preview on the Setup screen",
            "work.env; to add it: in a terminal, run cmail domains import ",
        ]);
    }

    #[test]
    fn files_that_are_gone_by_now_are_not_moved() {
        let mut opened = Opened::new(&files()[..1]);
        fs::remove_file(&opened.env).unwrap();
        opened.press(SHOW);
        opened.wait("the run never ended", |app| !app.migrate.busy());
        opened.shows(&["The old files are gone, so there is nothing to move."]);
        assert_eq!(opened.tree(), BTreeMap::new());
        assert!(!opened.has(SHOW) && opened.has(CLOSE));
    }

    #[test]
    fn the_keyboard_goes_on_where_it_was() {
        let mut opened = Opened::new(&files());
        shown_screen(&mut opened.window);
        let enter = |opened: &mut Opened, label: &str| {
            opened.window.get_by_role_and_label(Role::Button, label).focus();
            opened.window.run_steps(2);
            opened.window.key_press(egui::Key::Enter);
            opened.window.step();
        };
        enter(&mut opened, SHOW);
        opened.wait("no question", |app| !app.dialog.is_empty());
        assert!(opened.window.get_by_label("No").is_focused());
        opened.window.key_press(egui::Key::Enter);
        opened.wait("the run never ended", |app| !app.migrate.busy());
        assert!(opened.window.get_by_label(SHOW).is_focused(), "after a no");
        enter(&mut opened, SHOW);
        opened.wait("no question", |app| !app.dialog.is_empty());
        enter(&mut opened, "Yes");
        opened.wait("the run never ended", |app| !app.migrate.busy());
        assert!(opened.window.get_by_label(CLOSE).is_focused(), "after a yes");
        shown_screen(&mut opened.window);
        opened.window.key_press(egui::Key::Enter);
        opened.window.run_steps(3);
        assert!(!opened.has(CLOSE));
        assert!(opened.window.get_by_label("Reload").is_focused(), "the first widget below");
    }

    /// The line about a change in progress comes and goes above the buttons, which keep their ids.
    #[test]
    fn not_now_keeps_the_focus_while_another_change_comes_and_goes() {
        let mut opened = Opened::selecting(&files(), Some("example.org"), egui::vec2(1040.0, 900.0));
        shown_screen(&mut opened.window);
        opened.window.get_by_role_and_label(Role::Button, LATER).focus();
        opened.window.run_steps(3);
        assert!(opened.window.get_by_label(LATER).is_focused() && !opened.has(WAIT));
        let (end, ended) = std::sync::mpsc::channel::<()>();
        let change = Operation::start(&Workers::default(), &egui::Context::default(), move |_| {
            let _ = ended.recv();
            cmail::error::die("stopped")
        });
        opened.window.state_mut().kept().sending.enable_with(change);
        opened.window.run_steps(3);
        assert!(opened.has(WAIT));
        assert!(opened.window.get_by_label(LATER).is_focused(), "a change started");
        drop(end);
        opened.wait("the change never ended", |app| !app.changing());
        assert!(!opened.has(WAIT));
        assert!(opened.window.get_by_label(LATER).is_focused(), "the change ended");
    }

    /// The banner takes room from the screen below, so more of it starts out of view. What Tab reaches there scrolls into
    /// view, once: the page can be scrolled away from it, and the focus outside the page leaves the page where it is.
    #[test]
    fn what_the_keyboard_reaches_below_the_banner_scrolls_into_view() {
        let size = egui::vec2(1040.0, 680.0);
        for (screen, label) in [(Screen::Setup, setup::START), (Screen::Settings, "Import")] {
            let mut opened = Opened::selecting(&files(), Some("example.org"), size);
            opened.window.state_mut().setup.prefill("example.edu", false); // a new domain has every field
            opened.window.state_mut().screen = screen;
            shown_screen(&mut opened.window);
            assert!(opened.has(OFFER));
            // The page ends at the bottom margin of 24.
            let end = size.y + 8.0 - 24.0;
            let place = |opened: &Opened| opened.window.get_by_role_and_label(Role::Button, label).rect();
            let at_first = place(&opened);
            assert!(at_first.bottom() > end, "{label} starts out of view: {at_first:?}");
            let mut presses = 0;
            while !opened.window.get_by_role_and_label(Role::Button, label).is_focused() {
                presses += 1;
                assert!(presses < 80, "Tab never got to {label}");
                opened.window.key_press(egui::Key::Tab);
                opened.window.run_steps(2);
            }
            opened.window.run_steps(30);
            let banner = opened.window.get_by_label(LATER).rect();
            let is_seen = |rect: egui::Rect| rect.top() > banner.bottom() && rect.bottom() <= end;
            assert!(is_seen(place(&opened)), "{label}: {:?}", place(&opened));

            opened.window.hover_at(place(&opened).center());
            let wheel = |opened: &mut Opened, down: f32| {
                opened.window.event(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -down),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: egui::Modifiers::NONE,
                });
                opened.window.run_steps(30);
            };
            wheel(&mut opened, -1000.0);
            assert!(opened.window.get_by_role_and_label(Role::Button, label).is_focused());
            assert_eq!(place(&opened), at_first, "{label}: the wheel scrolls away from the focus");
            wheel(&mut opened, 1000.0);
            let scrolled = place(&opened);
            assert!(scrolled.bottom() < at_first.bottom());
            opened.window.get_by_role_and_label(Role::Button, LATER).focus();
            opened.window.run_steps(30);
            assert_eq!(place(&opened), scrolled, "the banner's button is not on the page");
        }
    }

    #[test]
    fn afterwards_the_banner_says_what_was_moved_and_that_there_is_no_default_domain() {
        let mut opened = Opened::new(&files()[..1]);
        opened.ask(SHOW);
        opened.answer("Yes");
        opened.shows(&["Moved 1 domain to ", "The default domain is example.com."]);
        drop(opened);

        let mut opened = Opened::new(&without_default());
        opened.ask(SHOW);
        opened.ask("no default domain");
        opened.answer("Yes");
        let none = "There is no default domain; to choose one, run cmail domains default DOMAIN in a terminal.";
        opened.shows(&["Moved 2 domains to ", none]);
        let store = cmail::store::Store::read(&opened.directory().join("domains.json")).unwrap();
        assert_eq!(store.default_domain().unwrap(), None);
    }

    /// The smallest window: the plan scrolls with the keys, the question and its buttons stay in the window, and so
    /// does the head of the screen below the banner.
    #[test]
    fn it_fits_the_smallest_window_and_the_keys_scroll_the_plan() {
        let size = egui::vec2(720.0, 420.0);
        let mut opened = Opened::selecting(&files(), None, size);
        shown_screen(&mut opened.window);
        let whole = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), size + egui::vec2(16.0, 16.0));
        for label in [SHOW, LATER, "Reload"] {
            assert!(whole.contains_rect(opened.window.get_by_label(label).rect()), "{label}");
        }
        opened.ask(SHOW);
        for label in ["No", "Yes", QUESTION] {
            assert!(whole.contains_rect(opened.window.get_by_label(label).rect()), "{label}");
        }
        let top = |opened: &Opened| opened.window.get_by_label_contains(PLAN[0]).rect().top();
        let end = top(&opened);
        assert!(end < 0.0, "a long plan opens at its steps, which are what a yes approves: {end}");
        opened.window.key_press(egui::Key::Home);
        opened.window.run_steps(30);
        assert!(whole.contains(egui::pos2(100.0, top(&opened))), "Home shows its start: {}", top(&opened));
        opened.window.key_press(egui::Key::End);
        opened.window.run_steps(30);
        assert!((top(&opened) - end).abs() < 1.0, "End shows its end");
        opened.answer("Yes");
        shown_screen(&mut opened.window);
        for label in [CLOSE, "Reload"] {
            assert!(whole.contains_rect(opened.window.get_by_label(label).rect()), "{label}");
        }
    }
}
