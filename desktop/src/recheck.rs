//! Rechecking pending domains while the app is open, and saying when one becomes active.
//!
//! A nameserver change can take 24–48 hours, longer than setup waits for it. While the window is
//! open, a read in the background lists the configured domains every [`INTERVAL`], whichever screen
//! is shown, and reads Cloudflare again only for those whose zone is not settled yet: pending,
//! initializing, or not read so far. An active zone, or one that needs attention, is not read again
//! until setup runs in the app, which may change it.
//! A domain is followed by its name, wherever its settings are. One set up later, on the Setup screen or in a terminal, is found by the next listing.
//!
//! A zone seen pending or initializing and then active is announced in a banner above every screen,
//! which a screen reader reads out, and the Domains screen shows its new row without loading again.
//! A domain whose setup finished in the app is the exception: the setup announced its activation
//! itself, so its notice is dropped and it is not announced again.
//! Every request is a read. What was seen is kept in memory only: a domain that became active while
//! the app was closed shows as active, without a banner.

use crate::domains::{self, Lookup, Routing, Row};
use crate::runner::{Message, Operation, Workers};
use crate::site::Home;
use crate::{setup::Wizard, Screen};
use cmail::domains::State as Setup;
use cmail::setup::Activation;
use eframe::egui;
use egui::accesskit::Live;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// How often the pending domains are read again.
pub const INTERVAL: Duration = Duration::from_secs(60);

/// A domain whose zone became active while the app was open.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub domain: String,
    /// Setup has steps left for it: its file is not ready, or Email Routing is not on.
    pub unfinished: bool,
}

/// The background read and what it has seen.
pub struct Recheck {
    /// When the next read starts; never once stopped.
    next: Option<Instant>,
    /// The last zone status read for each domain, by its name: where its settings are can change, such as when
    /// they move to `domains.json`.
    seen: HashMap<String, String>,
    running: Option<Operation<Vec<Row>>>,
    /// Shown until dismissed, oldest first.
    notices: Vec<Notice>,
    /// Domains whose setup finished in the app: the setup announced their activation itself, so
    /// the first read that sees one active forgets it, without a notice.
    set_up: HashSet<String>,
    /// Dismiss had the keyboard focus when pressed: the next frame gives it to the screen below.
    refocus: bool,
}

impl Recheck {
    /// The first read starts at once.
    pub fn new() -> Recheck {
        Recheck {
            next: Some(Instant::now()),
            seen: HashMap::new(),
            running: None,
            notices: Vec::new(),
            set_up: HashSet::new(),
            refocus: false,
        }
    }

    /// Read again at the next frame, such as after setup changed a file. Settled zones are forgotten,
    /// so they are read again as on first sight, without a notice; a zone still waiting is kept, so
    /// it is announced when it becomes active.
    pub fn due(&mut self) {
        self.seen.retain(|_, status| Activation::of(status) == Activation::Waiting);
        self.next = Some(Instant::now());
    }

    /// Stop: the read in progress is dropped, and no other starts until [`Recheck::due`].
    pub fn stop(&mut self) {
        (self.running, self.next) = (None, None);
    }

    /// Forget `domain`: its setup finished in the app, so the banner drops its notice and the
    /// first read that sees its zone active treats it as first sight, without announcing it
    /// again. Other domains keep their notices.
    pub fn setup_finished(&mut self, domain: &str) {
        self.notices.retain(|notice| notice.domain != domain);
        self.set_up.insert(domain.to_string());
    }

    #[cfg(test)]
    pub fn is_due(&self) -> bool {
        self.next.is_some()
    }

    /// Take the read that ended: its rows, for the Domains screen. Start the next read once it is due. The window
    /// is woken for it, so it runs while nothing else happens on screen.
    pub fn update(&mut self, workers: &Workers, window: &egui::Context, home: &Home) -> Vec<Row> {
        let mut read = Vec::new();
        if let Some(running) = &self.running {
            match running.poll() {
                None => return read, // its end wakes the window
                // A read asks nothing; dropping a question answers no.
                Some(Message::Ask(question)) => {
                    drop(question);
                    return read;
                }
                Some(Message::Done(rows, _)) => {
                    self.running = None;
                    // A listing that failed, such as a missing file, is tried again at the next read.
                    read = rows.unwrap_or_default();
                    self.settle(&read);
                }
            }
        }
        let Some(next) = self.next else { return read };
        let now = Instant::now();
        if now < next {
            window.request_repaint_after(next - now);
            return read;
        }
        self.next = Some(now + INTERVAL);
        let settled: HashSet<String> = self.settled().cloned().collect();
        let home = home.clone();
        self.running = Some(Operation::load(workers, window, move |ctx| {
            domains::reread(ctx, &home, |domain| !settled.contains(domain))
        }));
        read
    }

    /// The domains whose zone is not read again: active, or needing attention.
    fn settled(&self) -> impl Iterator<Item = &String> {
        self.seen.iter().filter(|(_, status)| Activation::of(status) != Activation::Waiting).map(|(domain, _)| domain)
    }

    /// Note what a read found, with a notice for each zone that went from waiting to active.
    /// A zone that could not be read keeps what was seen before, and is read again next time.
    fn settle(&mut self, read: &[Row]) {
        for row in read {
            let Lookup::Found(status) = &row.zone else { continue };
            let before = self.seen.insert(row.domain.clone(), status.clone());
            let waited = before.is_some_and(|before| Activation::of(&before) == Activation::Waiting);
            let active = Activation::of(status) == Activation::Active;
            // A domain set up in the app was announced by that setup itself: the first read that
            // sees its zone active forgets it, without a notice.
            if active && self.set_up.remove(&row.domain) {
                continue;
            }
            if waited && active {
                let routing = matches!(row.routing, Lookup::Found(Routing { enabled: true, .. }));
                let unfinished = row.setup != Setup::Ready || !routing;
                self.notices.retain(|notice| notice.domain != row.domain);
                self.notices.push(Notice { domain: row.domain.clone(), unfinished });
            }
        }
    }
}

/// The button that opens the Domains screen from the banner.
pub const OPEN_DOMAINS: &str = "Open Domains";
/// The button that clears the banner.
pub const DISMISS: &str = "Dismiss";

/// The button that continues the setup of `domain`.
pub fn continue_setup(domain: &str) -> String {
    format!("Continue setup for {domain}")
}

/// Draw the banner above every screen: each domain that became active, and what to do next. Continue
/// setup puts the domain in the Setup screen's form and shows that screen; it starts nothing.
///
/// The banner takes the same place in the window whether it shows notices or not, and each notice
/// keeps its own place, so the widgets after it keep their ids: a screen reader does not read the
/// screen out again, and a field being typed in keeps the focus, when a notice comes or goes.
pub fn banner(ui: &mut egui::Ui, recheck: &mut Recheck, screen: &mut Screen, wizard: &mut Wizard) {
    ui.push_id("recheck banner", |ui| {
        // Dismiss had the focus and is gone: the first widget after the banner takes it.
        if std::mem::take(&mut recheck.refocus) && ui.memory(|memory| memory.focused().is_none()) {
            ui.memory_mut(|memory| memory.move_focus(egui::FocusDirection::Next));
        }
        if !recheck.notices.is_empty() {
            notices(ui, recheck, screen, wizard);
            ui.add_space(crate::theme::GAP * 2.0);
        }
    });
}

fn notices(ui: &mut egui::Ui, recheck: &mut Recheck, screen: &mut Screen, wizard: &mut Wizard) {
    let mut handled = None;
    let (mut dismissed, mut refocus) = (false, false);
    // The one inverted region: news about a domain, above whatever screen is shown.
    crate::theme::banner_frame().show(ui, |ui| {
        crate::theme::invert(ui);
        ui.set_width(ui.available_width());
        for (index, Notice { domain, unfinished }) in recheck.notices.iter().enumerate() {
            let place = egui::UiBuilder::new().scope_id(ui.make_persistent_id(domain));
            ui.scope_builder(place, |ui| {
                let text = if *unfinished {
                    format!("{domain} is now active on Cloudflare. Continue setup to receive its mail.")
                } else {
                    format!("{domain} is now active on Cloudflare.")
                };
                let label = ui.label(text);
                ui.ctx().accesskit_node_builder(label.id, |node| node.set_live(Live::Polite));
                if !*unfinished {
                    return;
                }
                let button = ui.button(continue_setup(domain));
                if button.clicked() {
                    *screen = Screen::Setup;
                    // A setup in progress keeps its form, and the notice stays for later.
                    if !wizard.busy() {
                        // From the keyboard, the Setup screen's button takes the focus.
                        wizard.prefill(domain, button.has_focus());
                        handled = Some(index);
                    }
                }
            });
        }
        let place = egui::UiBuilder::new().scope_id(ui.make_persistent_id("recheck actions"));
        ui.scope_builder(place, |ui| {
            ui.horizontal(|ui| {
                if ui.button(OPEN_DOMAINS).clicked() {
                    *screen = Screen::Domains;
                }
                let dismiss = ui.button(DISMISS);
                if dismiss.clicked() {
                    dismissed = true;
                    // It moves on at the next frame, when this Enter cannot press the widget that takes it.
                    if dismiss.has_focus() {
                        dismiss.surrender_focus();
                        refocus = true;
                        ui.ctx().request_repaint();
                    }
                }
            });
        });
    });
    if dismissed {
        recheck.notices.clear();
        recheck.refocus = refocus;
    } else if let Some(index) = handled {
        recheck.notices.remove(index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::Overview;
    use crate::runner::tests::cloudflare;
    use crate::site::tests::{private, split};
    use crate::tests::{environment, TempDir};
    use egui::accesskit::Role;
    use egui_kittest::{
        kittest::{NodeT, Queryable},
        Harness,
    };
    use serde_json::{json, Value};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    fn row(domain: &str, setup: Setup, zone: Lookup<String>, routing: bool) -> Row {
        let routing = Lookup::Found(Routing { enabled: routing, status: "ready".into() });
        Row { domain: domain.into(), default: false, setup, problem: String::new(), zone, routing }
    }

    fn found(status: &str) -> Lookup<String> {
        Lookup::Found(status.into())
    }

    fn settled(recheck: &Recheck) -> Vec<String> {
        let mut settled: Vec<_> = recheck.settled().cloned().collect();
        settled.sort();
        settled
    }

    #[test]
    fn only_a_zone_seen_waiting_then_active_is_announced() {
        let mut recheck = Recheck::new();
        let ready = |domain, zone| row(domain, Setup::Ready, zone, true);
        // First sight: nothing is announced, whatever the status.
        recheck.settle(&[
            ready("a.example", found("pending")),
            ready("b.example", found("active")),
            ready("c.example", found("initializing")),
            ready("d.example", Lookup::Failed("HTTP 500".into())),
        ]);
        assert_eq!(recheck.notices, []);
        assert_eq!(settled(&recheck), ["b.example"], "only an active zone is not read again");
        // A failed read keeps what was seen; a zone that needs attention is not read again.
        recheck.settle(&[
            ready("a.example", Lookup::Failed("HTTP 500".into())),
            ready("c.example", found("moved")),
            ready("d.example", found("pending")),
        ]);
        assert_eq!(recheck.notices, []);
        assert_eq!(settled(&recheck), ["b.example", "c.example"]);
        recheck.settle(&[
            ready("a.example", found("active")),
            row("d.example", Setup::Incomplete, found("active"), false),
        ]);
        assert_eq!(
            recheck.notices,
            [
                Notice { domain: "a.example".into(), unfinished: false },
                Notice { domain: "d.example".into(), unfinished: true }
            ]
        );
        // Active again: no second notice.
        recheck.settle(&[ready("a.example", found("active"))]);
        assert_eq!(recheck.notices.len(), 2);
        assert_eq!(settled(&recheck), ["a.example", "b.example", "c.example", "d.example"]);
    }

    #[test]
    fn after_setup_settled_zones_are_read_again_as_on_first_sight() {
        let mut recheck = Recheck::new();
        let ready = |domain, status| row(domain, Setup::Ready, found(status), true);
        recheck.settle(&[ready("a.example", "active"), ready("b.example", "pending")]);
        recheck.due();
        let seen: Vec<_> = recheck.seen.keys().cloned().collect();
        assert_eq!(seen, ["b.example"], "only the waiting zone is remembered");
        assert_eq!(settled(&recheck), Vec::<String>::new());
        recheck.settle(&[ready("a.example", "active"), ready("b.example", "active")]);
        assert_eq!(recheck.notices, [Notice { domain: "b.example".into(), unfinished: false }]);
    }

    #[test]
    fn email_routing_that_is_off_leaves_setup_unfinished() {
        let mut recheck = Recheck::new();
        recheck.settle(&[row("a.example", Setup::Ready, found("pending"), false)]);
        recheck.settle(&[row("a.example", Setup::Ready, found("active"), false)]);
        assert_eq!(recheck.notices, [Notice { domain: "a.example".into(), unfinished: true }]);
    }

    /// The settings of a domain can move, as `cmail config migrate` moves them, while its zone is pending: it is the
    /// same domain, so it is announced, and not read again after that.
    #[test]
    fn a_domain_is_followed_by_name_when_its_settings_move_to_domains_json() {
        let _environment = environment();
        crate::drop_exported_settings();
        let directory = TempDir::new();
        let settings = |zone: &str| {
            format!("DEST_EMAIL=owner@example.net\nCLOUDFLARE_API_TOKEN=synthetic-token\nCF_ZONE_ID={zone}\n")
        };
        let env = private(&directory, ".env", &format!("DOMAIN=example.dev\n{}", settings(OTHER)));
        let own = private(&directory, "domains/example.com.env", &format!("DOMAIN=example.com\n{}", settings(ZONE)));
        let (url, pending) = cloudflare(routes("pending"));
        std::env::set_var("CMAIL_CF_API", url);
        let mut recheck = Recheck::new();
        tick(&mut recheck, &env, None);
        assert!(requests(&pending).contains(&format!("GET /zones/{ZONE}")));
        assert_eq!((settled(&recheck), &recheck.notices), (vec!["example.dev".to_string()], &vec![]));

        let record = |zone: &str| json!({"destination": "owner@example.net", "addresses": ["hello"], "zone_id": zone});
        let domains = json!({"example.dev": record(OTHER), "example.com": record(ZONE)});
        std::fs::remove_file(own).unwrap();
        split(&directory, "CLOUDFLARE_API_TOKEN=synthetic-token\n", &json!({"version": 1, "domains": domains}));
        let (url, active) = cloudflare(routes("active"));
        std::env::set_var("CMAIL_CF_API", url);
        tick(&mut recheck, &env, None);
        assert!(!requests(&active).iter().any(|request| request.contains(OTHER)), "example.dev was settled before");
        assert_eq!(recheck.notices, [notice("example.com", true)]);
        assert_eq!(settled(&recheck), ["example.com", "example.dev"]);
    }

    const ZONE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const OTHER: &str = "cccccccccccccccccccccccccccccccc";

    /// Cloudflare with example.com's zone `status`, Email Routing off, and example.dev active.
    fn routes(status: &str) -> HashMap<String, Value> {
        HashMap::from([
            (format!("GET /zones/{ZONE}"), json!({"id": ZONE, "name": "example.com", "status": status})),
            (format!("GET /zones/{ZONE}/email/routing"), json!({"enabled": false, "status": "unconfigured"})),
            (format!("GET /zones/{OTHER}"), json!({"id": OTHER, "name": "example.dev", "status": "active"})),
            (format!("GET /zones/{OTHER}/email/routing"), json!({"enabled": true, "status": "ready"})),
        ])
    }

    /// Run one read to its end, as the window's frames would.
    fn tick(recheck: &mut Recheck, config: &Path, mut overview: Option<&mut Overview>) {
        let (workers, window) = (Workers::default(), egui::Context::default());
        let home = Home::from(config.to_path_buf());
        // Not due(), which would forget the settled zones.
        recheck.next = Some(Instant::now());
        recheck.update(&workers, &window, &home);
        assert!(recheck.running.is_some(), "a read that is due starts");
        let deadline = Instant::now() + Duration::from_secs(10);
        while recheck.running.is_some() {
            assert!(Instant::now() < deadline, "the read never ended");
            std::thread::sleep(Duration::from_millis(5));
            let read = recheck.update(&workers, &window, &home);
            overview.iter_mut().for_each(|overview| domains::merge(overview.rows.iter_mut(), &read));
        }
    }

    fn requests(log: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        log.lock().unwrap().clone()
    }

    #[test]
    fn a_pending_domain_is_read_again_until_it_is_active_then_announced_and_shown() {
        let _environment = environment();
        crate::drop_exported_settings();
        let directory = TempDir::new();
        let settings = |domain: &str, zone: &str| {
            format!("DOMAIN={domain}\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN=synthetic-token\nCF_ZONE_ID={zone}\n")
        };
        let config = directory.config(&settings("example.com", ZONE));
        std::fs::create_dir(directory.0.join("domains")).unwrap();
        let own = directory.0.join("domains").join("example.dev.env");
        std::fs::write(&own, settings("example.dev", OTHER)).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let mut recheck = Recheck::new();
        // The Domains screen has not been shown: the read still runs.
        let (url, pending) = cloudflare(routes("pending"));
        std::env::set_var("CMAIL_CF_API", url);
        tick(&mut recheck, &config, None);
        assert_eq!(recheck.notices, []);
        let first = requests(&pending);
        assert!(
            first.contains(&format!("GET /zones/{ZONE}")) && first.contains(&format!("GET /zones/{OTHER}")),
            "{first:?}"
        );
        // Still pending: example.com is read again, and example.dev, already active, is not.
        tick(&mut recheck, &config, None);
        let second = requests(&pending)[first.len()..].to_vec();
        assert_eq!(second, [format!("GET /zones/{ZONE}"), format!("GET /zones/{ZONE}/email/routing")]);
        assert_eq!(recheck.notices, []);
        // The nameservers changed. The Domains screen, loaded meanwhile, shows the new row without loading again.
        let (url, active) = cloudflare(routes("active"));
        std::env::set_var("CMAIL_CF_API", url);
        let shown = |status: &str| row("example.com", Setup::Ready, found(status), false);
        let mut overview = Overview { rows: vec![Row { default: true, ..shown("pending") }] };
        tick(&mut recheck, &config, Some(&mut overview));
        assert_eq!(recheck.notices, [Notice { domain: "example.com".into(), unfinished: true }]);
        assert_eq!(overview.rows[0].zone, found("active"));
        assert_eq!(overview.rows[0].routing_text(), "disabled (unconfigured)");
        // Both are settled: a read sends nothing more.
        let before = requests(&active).len();
        tick(&mut recheck, &config, None);
        assert_eq!(requests(&active).len(), before);
        for request in requests(&pending).into_iter().chain(requests(&active)) {
            assert!(request.starts_with("GET "), "{request}");
        }
    }

    #[test]
    fn pending_domains_are_read_again_without_the_domains_screen() {
        let _environment = environment();
        let zone = "a".repeat(32);
        let routes = HashMap::from([(
            format!("GET /zones/{zone}"),
            json!({"id": zone, "name": "example.com", "status": "pending"}),
        )]);
        let (url, requests, _) = crate::runner::tests::recording(routes);
        std::env::set_var("CMAIL_CF_API", url);
        let directory = TempDir::new();
        let config = directory.config(&format!(
            "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nCLOUDFLARE_API_TOKEN=synthetic-token\nCF_ZONE_ID={zone}\n"
        ));
        let ctx = egui::Context::default();
        let mut app = crate::App::new(&ctx, config.into(), Workers::default(), None, crate::Outcome::default());
        // Only the Domains screen's read asks for Email Routing itself, and it does so last.
        let routing = format!("GET /zones/{zone}/email/routing");
        let read = |requests: &crate::runner::tests::Log<String>| requests.lock().unwrap().contains(&routing);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !read(&requests) {
            assert!(Instant::now() < deadline, "the pending zone was never read");
            app.recheck_domains(&ctx);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.domains.unread(), "the Domains screen was never shown");
        eframe::App::on_exit(&mut app, None);
    }

    /// The whole app frame loop, as eframe drives it — `logic`, then `ui`, every frame — over a
    /// loopback Cloudflare that moves example.com's zone from pending to active. The banner must
    /// be drawn: deleting `self.recheck_domains(ctx)` from `logic()` or the `recheck::banner`
    /// call from `ui()` leaves every other test green and turns this one red.
    #[test]
    fn the_app_frame_loop_draws_the_banner_when_a_pending_zone_becomes_active() {
        let _environment = environment();
        crate::drop_exported_settings();
        let directory = TempDir::new();
        let config = directory.config(&format!(
            "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN=synthetic-token\nCF_ZONE_ID={ZONE}\n"
        ));
        let (url, pending) = cloudflare(routes("pending"));
        std::env::set_var("CMAIL_CF_API", url);
        // One step is one frame: logic, then ui, on the harness's own context, as eframe calls
        // them. The frame is eframe's own test constructor, reached for directly rather than
        // through egui_kittest's eframe feature so the change stays out of Cargo.toml; the app
        // never reads it.
        let ctx = egui::Context::default();
        let app = crate::App::new(&ctx, config.into(), Workers::default(), None, crate::Outcome::default());
        let mut frame = eframe::Frame::_new_kittest();
        let mut window = crate::theme::harness().build_ui_state(
            move |ui, app: &mut crate::App| {
                eframe::App::logic(app, ui.ctx(), &mut frame);
                eframe::App::ui(app, ui, &mut frame);
            },
            app,
        );
        window.set_size(egui::vec2(1040.0, 680.0));
        let banner = "example.com is now active on Cloudflare. Continue setup to receive its mail.";
        // The first read starts on the first frame and sees the zone pending: no banner.
        let deadline = Instant::now() + Duration::from_secs(10);
        while window.state().recheck.seen.is_empty() {
            assert!(Instant::now() < deadline, "the first read never ended");
            window.step();
            std::thread::sleep(Duration::from_millis(5));
        }
        window.step();
        assert_eq!(window.query_all_by_label(banner).count(), 0, "no banner while the zone is pending");
        assert!(requests(&pending).contains(&format!("GET /zones/{ZONE}")), "the frame loop read the zone");
        // The nameservers changed. due() asks for the read at the next frame, as after_setup
        // does — INTERVAL is wall-clock — and the read still starts only inside logic().
        let (url, active) = cloudflare(routes("active"));
        std::env::set_var("CMAIL_CF_API", url);
        window.state_mut().recheck.due();
        let deadline = Instant::now() + Duration::from_secs(10);
        while window.query_all_by_label(banner).count() == 0 {
            assert!(Instant::now() < deadline, "the banner never appeared");
            window.step();
            std::thread::sleep(Duration::from_millis(5));
        }
        window.get_by_label(banner);
        window.get_by_label(&continue_setup("example.com"));
        assert!(requests(&active).contains(&format!("GET /zones/{ZONE}")), "the frame loop read the zone again");
        eframe::App::on_exit(window.state_mut(), None);
    }

    #[test]
    fn a_stopped_recheck_starts_no_read_until_it_is_due() {
        let (workers, window) = (Workers::default(), egui::Context::default());
        let mut recheck = Recheck::new();
        recheck.stop();
        recheck.update(&workers, &window, &PathBuf::from("/does/not/exist/cmail.env").into());
        assert!(!recheck.running.is_some());
    }

    /// The banner over the Setup screen, as the app draws them, with notices for `notices`.
    fn window(notices: Vec<Notice>, config: PathBuf) -> Harness<'static, (Recheck, Screen, Wizard)> {
        let mut recheck = Recheck::new();
        recheck.notices = notices;
        let home = Home::from(config);
        let mut harness = crate::theme::harness().build_ui_state(
            move |ui, (recheck, screen, wizard): &mut (Recheck, Screen, Wizard)| {
                banner(ui, recheck, screen, wizard);
                if *screen == Screen::Setup {
                    crate::setup::view(ui, wizard, &home);
                }
            },
            (recheck, Screen::Addresses, Wizard::default()),
        );
        harness.set_size(egui::vec2(720.0, 420.0));
        harness.run();
        harness
    }

    fn notice(domain: &str, unfinished: bool) -> Notice {
        Notice { domain: domain.into(), unfinished }
    }

    #[test]
    fn a_domain_set_up_in_the_app_loses_its_notice() {
        let mut recheck = Recheck::new();
        recheck.notices = vec![notice("a.example", true), notice("b.example", false)];
        recheck.setup_finished("a.example");
        assert_eq!(recheck.notices, [notice("b.example", false)], "only the set-up domain's notice goes");
        recheck.setup_finished("nobody.example");
        assert_eq!(recheck.notices, [notice("b.example", false)], "an unknown domain changes nothing");
    }

    #[test]
    fn a_domain_set_up_in_the_app_is_not_announced_again() {
        let mut recheck = Recheck::new();
        let ready = |domain, status| row(domain, Setup::Ready, found(status), true);
        // While its setup runs, the recheck reads the domain's zone as pending.
        recheck.settle(&[row("a.example", Setup::Incomplete, found("pending"), false)]);
        // Its setup finishes in the app, and the read after it sees the zone active.
        recheck.setup_finished("a.example");
        recheck.due();
        recheck.settle(&[ready("a.example", "active")]);
        assert_eq!(recheck.notices, [], "the activation the setup announced itself is not repeated");
        // One shot: a zone that waits again and then activates is announced.
        recheck.settle(&[ready("a.example", "pending")]);
        recheck.settle(&[ready("a.example", "active")]);
        assert_eq!(recheck.notices, [notice("a.example", false)], "a later activation is announced");
    }

    #[test]
    fn after_setup_forgets_the_domain_whose_setup_finished() {
        let _environment = environment();
        let (url, _, _) = crate::runner::tests::recording(std::collections::HashMap::new());
        std::env::set_var("CMAIL_CF_API", url);
        let directory = TempDir::new();
        let config = directory.config("DOMAIN=example.com\nDEST_EMAIL=owner@example.net\n");
        let ctx = egui::Context::default();
        let mut app = crate::App::new(&ctx, config.into(), Workers::default(), None, crate::Outcome::default());
        // Mid-setup the recheck saw the zone pending, then active before email routing was on, and
        // another domain's activation was announced.
        app.recheck.settle(&[row("example.com", Setup::Incomplete, found("pending"), false)]);
        app.recheck.settle(&[row("example.com", Setup::Incomplete, found("active"), false)]);
        app.recheck.settle(&[row("other.example", Setup::Ready, found("pending"), true)]);
        app.recheck.settle(&[row("other.example", Setup::Ready, found("active"), true)]);
        assert_eq!(app.recheck.notices, [notice("example.com", true), notice("other.example", false)]);
        // The setup of example.com finished in the app; a setup that stopped sets up nothing.
        crate::setup::tests::finished_setup(&mut app.setup, "example.com");
        app.after_setup(&ctx);
        assert_eq!(app.recheck.notices, [notice("other.example", false)], "no stale continue-setup notice remains");
        // The reads after setup see the zone wait and then activate: not announced again.
        app.recheck.settle(&[row("example.com", Setup::Ready, found("pending"), true)]);
        app.recheck.settle(&[row("example.com", Setup::Ready, found("active"), true)]);
        assert_eq!(
            app.recheck.notices,
            [notice("other.example", false)],
            "the activation the setup announced itself is not repeated"
        );
    }

    #[test]
    fn the_banner_says_which_domain_is_active_and_a_screen_reader_reads_it_out() {
        let directory = TempDir::new();
        let window = window(vec![notice("example.com", true), notice("example.dev", false)], directory.0.join("c.env"));
        for text in [
            "example.com is now active on Cloudflare. Continue setup to receive its mail.",
            "example.dev is now active on Cloudflare.",
        ] {
            assert_eq!(window.get_by_label(text).accesskit_node().live(), Live::Polite, "{text}");
        }
        window.get_by_label(&continue_setup("example.com"));
        assert_eq!(window.query_all_by_label(&continue_setup("example.dev")).count(), 0, "its setup is done");
        window.get_by_label(OPEN_DOMAINS);
        window.get_by_label(DISMISS);
    }

    #[test]
    fn continue_setup_fills_in_the_setup_form_and_starts_nothing() {
        let directory = TempDir::new();
        let mut window = window(vec![notice("example.com", true)], directory.0.join("config.env"));
        window.get_by_label(&continue_setup("example.com")).click();
        window.run();
        let (recheck, screen, wizard) = window.state();
        assert_eq!((screen, recheck.notices.len(), wizard.busy()), (&Screen::Setup, 0, false));
        let domain = window.get_by_role_and_label(Role::TextInput, "Domain").accesskit_node();
        assert_eq!(domain.value().as_deref(), Some("example.com"));
        assert!(!window.get_by_label(crate::setup::START).is_focused(), "a click leaves the focus alone");
    }

    #[test]
    fn open_domains_shows_the_domains_and_dismiss_clears_the_banner() {
        let directory = TempDir::new();
        let mut window = window(vec![notice("example.com", false)], directory.0.join("config.env"));
        window.get_by_label(OPEN_DOMAINS).click();
        window.run();
        assert_eq!((&window.state().1, window.state().0.notices.len()), (&Screen::Domains, 1));
        window.get_by_label(DISMISS).click();
        window.run();
        assert_eq!(window.state().0.notices, []);
        assert_eq!(window.query_all_by_label(OPEN_DOMAINS).count(), 0, "no banner once dismissed");
    }

    /// A button drawn after the banner and the screen's headline.
    const BELOW: &str = "Below";

    /// The banner, then a screen's headline and a button that counts its presses.
    fn screen(notices: Vec<Notice>) -> Harness<'static, (Recheck, Screen, Wizard, u32)> {
        let mut recheck = Recheck::new();
        recheck.notices = notices;
        let mut harness = crate::theme::harness().build_ui_state(
            |ui, (recheck, screen, wizard, presses): &mut (Recheck, Screen, Wizard, u32)| {
                banner(ui, recheck, screen, wizard);
                crate::headline(ui, "Domains", "Nothing to show.");
                if ui.button(BELOW).clicked() {
                    *presses += 1;
                }
            },
            (recheck, Screen::Addresses, Wizard::default(), 0),
        );
        harness.set_size(egui::vec2(720.0, 420.0));
        harness.run();
        harness
    }

    #[test]
    fn a_notice_that_comes_or_goes_leaves_the_screen_below_as_it_was() {
        let mut window = screen(Vec::new());
        let ids = |window: &Harness<'_, (Recheck, Screen, Wizard, u32)>| {
            ["Domains", "Nothing to show.", BELOW].map(|text| window.get_by_label(text).accesskit_node().id())
        };
        let before = ids(&window);
        window.get_by_label(BELOW).focus();
        window.run();
        window.state_mut().0.notices.push(notice("example.com", true));
        window.state_mut().0.notices.push(notice("example.dev", true));
        window.run();
        assert_eq!(ids(&window), before, "a notice that comes");
        assert!(window.get_by_label(BELOW).is_focused(), "the focus stays where it was");
        let other = "example.dev is now active on Cloudflare. Continue setup to receive its mail.";
        let other_id = window.get_by_label(other).accesskit_node().id();
        window.get_by_label(&continue_setup("example.com")).click();
        window.run();
        assert_eq!(window.state().0.notices, [notice("example.dev", true)]);
        assert_eq!(
            window.get_by_label(other).accesskit_node().id(),
            other_id,
            "the other notice is not read out again"
        );
        assert_eq!(ids(&window), before, "a notice that goes");
        window.get_by_label(DISMISS).click();
        window.run();
        assert_eq!(ids(&window), before, "a banner that is dismissed");
    }

    #[test]
    fn dismiss_from_the_keyboard_gives_the_focus_to_the_screen_below() {
        let mut window = screen(vec![notice("example.com", false)]);
        window.get_by_label(DISMISS).focus();
        window.run();
        window.key_press(egui::Key::Enter);
        window.run();
        assert_eq!(window.state().0.notices, []);
        assert_eq!(window.query_all_by_label(DISMISS).count(), 0, "no banner once dismissed");
        assert!(window.get_by_label(BELOW).is_focused(), "the first widget below takes the focus");
        assert_eq!(window.state().3, 0, "the Enter that pressed Dismiss presses nothing else");
    }

    #[test]
    fn continue_setup_from_the_keyboard_gives_the_focus_to_the_setup_button() {
        let directory = TempDir::new();
        let mut window = window(vec![notice("example.com", true)], directory.0.join("config.env"));
        window.get_by_label(&continue_setup("example.com")).focus();
        window.run();
        window.key_press(egui::Key::Enter);
        window.run();
        let (recheck, screen, wizard) = window.state();
        assert_eq!((screen, recheck.notices.len(), wizard.busy()), (&Screen::Setup, 0, false), "nothing starts");
        let run = window.query_by_label(crate::setup::START).or_else(|| window.query_by_label(crate::setup::CONTINUE));
        assert!(run.expect("the button that runs setup").is_focused());
    }

    /// Continue setup while a setup runs: the Setup screen shows, the running setup's form is kept
    /// and the notice stays in the banner.
    #[test]
    fn continue_setup_while_a_setup_runs_keeps_the_running_form_and_the_notice() {
        let directory = TempDir::new();
        let mut window = window(vec![notice("example.com", true)], directory.0.join("config.env"));
        // A setup is running for another domain, with its own form in the wizard. The operation
        // fails fast on an unparsable file, so the test stays offline; the wizard is busy until
        // the app takes the run's end, which this harness never does.
        let broken = directory.config("DOMAIN=a.example\nDOMAIN=b.example\n");
        let (workers, ctx) = (Workers::default(), egui::Context::default());
        let site = Home::from(broken).site().unwrap();
        let request = crate::setup::Request { site, overrides: Default::default(), may_start: false };
        {
            let wizard = &mut window.state_mut().2;
            wizard.prefill("example.org", false);
            wizard.start(&workers, &ctx, crate::setup::Action::Preview(request));
        }
        assert!(window.state().2.busy(), "a setup is running");
        window.run();
        window.get_by_label(&continue_setup("example.com")).click();
        window.run();
        let (recheck, screen, wizard) = window.state();
        assert_eq!(screen, &Screen::Setup, "the Setup screen is shown");
        assert_eq!(recheck.notices, [notice("example.com", true)], "the notice stays in the banner");
        assert!(wizard.busy(), "the running setup is untouched");
        let domain = window.get_by_role_and_label(Role::TextInput, "Domain").accesskit_node();
        assert_eq!(domain.value().as_deref(), Some("example.org"), "the running setup's form is unchanged");
    }
}
