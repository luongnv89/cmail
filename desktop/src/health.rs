//! The Health screen: the checks of `cmail doctor` on the configuration file, each with its result
//! and what to do next. Offline, Cloudflare and GoDaddy are not asked, as with `cmail doctor --offline`.
//! The checks only read: they change nothing.

use crate::runner::AppWords;
use cmail::config::{self, Config};
use cmail::context::Context;
use cmail::doctor::{self, Next};
use cmail::error::{Result, Step, Words};
use eframe::egui;
use egui::accesskit::Role;
use std::path::PathBuf;

/// One check as the screen shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub name: &'static str,
    /// `pass`, `fail` or `skipped`, the words of `cmail doctor`.
    pub state: &'static str,
    pub message: &'static str,
    /// What to do next; empty when there is nothing to do.
    pub next: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Health {
    pub checks: Vec<Check>,
    /// Cloudflare and GoDaddy were not asked.
    pub offline: bool,
}

impl Health {
    pub fn summary(&self) -> String {
        let count = |state| self.checks.iter().filter(|check| check.state == state).count();
        let mut summary = format!("{} passed, {} failed", count("pass"), count("fail"));
        if count("skipped") > 0 {
            summary += &format!(", {} skipped", count("skipped"));
        }
        summary
    }
}

/// Run the checks on the configuration file at `path`. A missing or incomplete file is a check that
/// fails, not an error, so the screen can say what to do about it.
pub fn load(ctx: &Context<'_>, path: PathBuf, offline: bool) -> Result<Health> {
    let config = config::exists_or_link(&path).then(|| Config::saved(path));
    // The Settings screen can correct a file it can read, not one it cannot.
    let readable = config.as_ref().is_some_and(|read| read.is_ok());
    // The app drops REGISTRAR from the environment, so without a file the registrar is the default one.
    let report = doctor::checks(ctx, config, "manual", offline)?;
    let checks = report
        .rows
        .into_iter()
        .map(|row| Check { name: row.name, state: row.state, message: row.message, next: next(row.next, readable) })
        .collect();
    Ok(Health { checks, offline })
}

/// What to do next, in the app's words. `readable`: the Settings screen can read the file.
fn next(next: Option<Next>, readable: bool) -> String {
    match next {
        None => String::new(),
        Some(Next::CreateSettings) => format!("Run {}.", AppWords.step(&Step::CreateSettings)),
        Some(Next::CorrectSettings(problem)) if readable => {
            format!("{}; correct it on {}.", problem.sentence(&AppWords), AppWords.step(&Step::Settings))
        }
        Some(Next::CorrectSettings(problem)) => format!("{}.", problem.sentence(&AppWords)),
        Some(Next::Text(text)) => text.to_string(),
    }
}

/// The offline switch. The checks run again when it is turned, and it is not on screen while they
/// run: `refocus` remembers that it had the keyboard focus, and gives it back when it returns.
#[derive(Default)]
pub struct Offline {
    pub on: bool,
    refocus: bool,
}

/// Draw the checks and the offline switch; true when the switch was turned.
pub fn view(ui: &mut egui::Ui, health: &Health, offline: &mut Offline) -> bool {
    let switch = ui.checkbox(&mut offline.on, "Offline: do not ask Cloudflare or GoDaddy");
    if std::mem::take(&mut offline.refocus) {
        switch.request_focus();
    }
    let turned = switch.changed();
    offline.refocus = turned && switch.has_focus();
    if health.offline {
        ui.label("These checks ran offline: the Cloudflare token and GoDaddy access were not checked.");
    }
    ui.add_space(8.0);
    let wrapped = |ui: &egui::Ui, text: &str, width: f32| {
        egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Wrap), width, egui::TextStyle::Body)
    };
    let width = |text: &str| wrapped(ui, text, f32::INFINITY).size().x;
    let names = health.checks.iter().map(|check| width(check.name)).fold(width("Check"), f32::max);
    let result = |check: &Check| format!("{}: {}", check.state, check.message);
    let results = health.checks.iter().map(|check| width(&result(check))).fold(width("Result"), f32::max);
    let next_width = (ui.available_width() - names - results - 2.0 * 24.0).max(160.0);
    egui::Grid::new("health").num_columns(3).striped(true).spacing([24.0, 8.0]).show(ui, |ui| {
        ui.ctx().accesskit_node_builder(ui.unique_id(), |node| {
            node.set_role(Role::Table);
            node.set_label("Checks");
            node.set_row_count(health.checks.len() + 1);
            node.set_column_count(3);
        });
        let titles = ["Check", "Result", "Next step"].map(|title| egui::RichText::new(title).strong().into());
        crate::table_row(ui, 0, Role::ColumnHeader, titles);
        for (index, check) in health.checks.iter().enumerate() {
            let next = wrapped(ui, &check.next, next_width).into();
            crate::table_row(ui, index + 1, Role::Cell, [check.name.into(), result(check).into(), next]);
        }
    });
    turned
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::tests::cloudflare;
    use crate::tests::{environment, Silent, TempDir};
    use crate::{health_view, State};
    use egui_kittest::kittest::{NodeT, Queryable};
    use egui_kittest::Harness;
    use serde_json::json;
    use std::collections::HashMap;

    const READY: &str =
        "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN=synthetic-token\n";

    /// The checks of a configuration file with `text` in it, or of none, against a loopback Cloudflare
    /// whose token is `active` or not; and the requests it got.
    fn checks(text: Option<&str>, active: bool, offline: bool) -> (Health, Vec<String>) {
        let _environment = environment();
        let status = if active { "active" } else { "disabled" };
        let (url, requests) =
            cloudflare(HashMap::from([("GET /user/tokens/verify".into(), json!({ "status": status }))]));
        std::env::set_var("CMAIL_CF_API", url);
        let directory = TempDir::new();
        let path = text.map_or_else(|| directory.0.join("config.env"), |text| directory.config(text));
        let health = load(&Context::new(&Silent), path, offline).unwrap();
        let requests = requests.lock().unwrap().clone();
        (health, requests)
    }

    fn rows(health: &Health) -> Vec<(&str, &str, &str, &str)> {
        health.checks.iter().map(|c| (c.name, c.state, c.message, c.next.as_str())).collect()
    }

    #[test]
    fn a_missing_file_says_how_to_create_it() {
        for offline in [false, true] {
            let (health, requests) = checks(None, true, offline);
            let next = "Run cmail config init in a terminal.";
            assert_eq!(rows(&health), [("config", "fail", "configuration missing", next)], "offline {offline}");
            assert_eq!(requests, Vec::<String>::new());
        }
    }

    #[test]
    fn an_incomplete_file_says_what_is_missing_and_where_to_set_it() {
        let (health, requests) = checks(Some("DOMAIN=example.com\n"), true, false);
        let next = "DEST_EMAIL is required; correct it on the Settings screen.";
        assert_eq!(rows(&health), [("config", "fail", "configuration incomplete", next)]);
        assert_eq!(requests, Vec::<String>::new());
    }

    #[test]
    fn a_ready_file_is_checked_with_cloudflare_unless_offline() {
        let (health, requests) = checks(Some(READY), true, false);
        let manual = ("registrar", "pass", "manual registrar mode; gddy not required", "");
        let config = ("config", "pass", "configuration ready", "");
        assert_eq!(rows(&health), [config, manual, ("cloudflare", "pass", "Cloudflare token active", "")]);
        assert_eq!(requests, ["GET /user/tokens/verify"]);
        assert_eq!(health.summary(), "3 passed, 0 failed");

        let (health, requests) = checks(Some(READY), false, false);
        let failed = ("cloudflare", "fail", "Cloudflare token check failed", "Check token activity and connectivity.");
        assert_eq!(rows(&health), [config, manual, failed]);
        assert_eq!(requests, ["GET /user/tokens/verify"]);
        assert_eq!(health.summary(), "2 passed, 1 failed");

        let (health, requests) = checks(Some(READY), true, true);
        assert_eq!(rows(&health), [config, manual]);
        assert!(health.offline);
        assert_eq!(requests, Vec::<String>::new(), "offline asks nothing");
    }

    fn window(health: Health) -> Harness<'static, Offline> {
        let header = crate::tests::header();
        let mut harness = Harness::new_ui_state(
            move |ui, offline: &mut Offline| {
                health_view(ui, &State::Loaded(health.clone()), &header, &mut false, offline);
            },
            Offline::default(),
        );
        harness.run();
        harness
    }

    #[test]
    fn the_health_screen_shows_each_check_with_its_result_and_next_step() {
        let (health, _) = checks(Some(READY), false, false);
        let window = window(health);
        for text in [
            "Health",
            "2 passed, 1 failed",
            "config",
            "pass: configuration ready",
            "cloudflare",
            "fail: Cloudflare token check failed",
            "Check token activity and connectivity.",
            "Next step",
        ] {
            window.get_by_label(text);
        }
        assert_eq!(window.get_by_label("Checks").accesskit_node().role(), Role::Table);
        assert_eq!(
            window
                .query_all_by_label(
                    "These checks ran offline: the Cloudflare token and GoDaddy access were not checked."
                )
                .count(),
            0
        );
    }

    #[test]
    fn offline_mode_is_switched_on_the_screen_and_said_in_the_result() {
        let (health, _) = checks(Some(READY), true, true);
        let mut window = window(health);
        window.get_by_label("These checks ran offline: the Cloudflare token and GoDaddy access were not checked.");
        window.get_by_label("Offline: do not ask Cloudflare or GoDaddy").click();
        window.run();
        assert!(window.state().on, "the switch must turn offline mode on");
    }

    #[test]
    fn turning_offline_mode_runs_the_checks_again() {
        let (health, _) = checks(Some(READY), true, false);
        let header = crate::tests::header();
        let mut window = Harness::new_ui_state(
            move |ui, (offline, runs): &mut (Offline, u32)| {
                *runs += health_view(ui, &State::Loaded(health.clone()), &header, &mut false, offline) as u32;
            },
            (Offline::default(), 0),
        );
        window.run();
        window.get_by_label("Offline: do not ask Cloudflare or GoDaddy").click();
        window.run();
        assert_eq!((window.state().0.on, window.state().1), (true, 1));
    }

    #[test]
    fn the_offline_switch_keeps_the_keyboard_focus_while_the_checks_run_again() {
        let (health, _) = checks(Some(READY), true, false);
        let header = crate::tests::header();
        let mut window = Harness::new_ui_state(
            move |ui, (state, offline): &mut (State<Health>, Offline)| {
                if health_view(ui, state, &header, &mut false, offline) {
                    *state = State::Loading;
                }
            },
            (State::Loaded(health.clone()), Offline::default()),
        );
        window.run();
        let switch = "Offline: do not ask Cloudflare or GoDaddy";
        window.get_by_label(switch).focus();
        window.run();
        window.key_press(egui::Key::Space);
        window.run();
        assert!(matches!(window.state().0, State::Loading), "Space must run the checks again");
        assert!(window.state().1.on);
        assert_eq!(window.query_all_by_label(switch).count(), 0, "no switch while the checks run");
        window.state_mut().0 = State::Loaded(health);
        window.run();
        assert!(window.get_by_label(switch).is_focused(), "the switch must get the focus back");
    }

    #[test]
    fn a_file_the_app_cannot_read_says_why_without_sending_to_the_settings_screen() {
        let _environment = environment();
        let directory = TempDir::new();
        let path = directory.config(READY);
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let health = load(&Context::new(&Silent), path, true).unwrap();
        let next = "selected config must have mode 600 (chmod 600 on the selected file).";
        assert_eq!(rows(&health), [("config", "fail", "configuration incomplete", next)]);
    }
}
