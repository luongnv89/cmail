//! The checks of `cmail doctor`: the configuration, the tools it needs and, unless offline, the
//! provider tokens. They change nothing and print nothing: each program shows the rows its own way.

use crate::cloudflare::Cf;
use crate::config::Config;
use crate::context::Context;
use crate::error::{Error, Problem, Result};
use crate::find_in_path;
use crate::godaddy;

/// What a check that did not pass asks the user to do. Some name something each program offers in
/// its own words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// Create the configuration file, which does not exist.
    CreateSettings,
    /// Correct the configuration, which says what is wrong with it.
    CorrectSettings(Problem),
    /// Text any program can show.
    Text(&'static str),
}

/// One check: what it checks, `pass`, `fail` or `skipped`, what it found, and what to do next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub name: &'static str,
    pub state: &'static str,
    pub message: &'static str,
    /// None when there is nothing to do.
    pub next: Option<Next>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub rows: Vec<Row>,
    /// The configuration is missing, invalid or incomplete.
    pub invalid: bool,
    /// A tool or a provider check failed.
    pub failed: bool,
}

fn row(name: &'static str, state: &'static str, message: &'static str, next: Option<Next>) -> Row {
    Row { name, state, message, next }
}

fn pass(name: &'static str, message: &'static str) -> Row {
    row(name, "pass", message, None)
}

/// Check a configuration: `config` is None when its file does not exist, else the file as the
/// program reads it. `registrar` is the one to check for when no configuration says which.
/// Cloudflare and GoDaddy are asked only when not `offline` and every other check passed.
pub fn checks(ctx: &Context<'_>, config: Option<Result<Config>>, registrar: &str, offline: bool) -> Result<Report> {
    let mut rows = Vec::new();
    let mut registrar = registrar.to_string();
    let ready = match config {
        None => {
            rows.push(row("config", "fail", "configuration missing", Some(Next::CreateSettings)));
            None
        }
        Some(read) => {
            let ready = read.and_then(|config| {
                registrar = config.registrar().to_string();
                config.ready().map(|()| config)
            });
            match ready {
                Ok(config) => {
                    rows.push(pass("config", "configuration ready"));
                    Some(config)
                }
                Err(Error::Config(problem)) => {
                    let next = Some(Next::CorrectSettings(problem));
                    rows.push(row("config", "fail", "configuration incomplete", next));
                    None
                }
                Err(other) => return Err(other),
            }
        }
    };
    let invalid = ready.is_none();
    let mut failed = false;
    // gddy is required only for opt-in GoDaddy automation (REGISTRAR=godaddy).
    if registrar == "godaddy" {
        if find_in_path("gddy").is_some() {
            rows.push(pass("gddy", "gddy available"));
        } else {
            let next = "Install gddy and check PATH, or set REGISTRAR=manual to update nameservers at your registrar yourself.";
            rows.push(row("gddy", "fail", "gddy missing", Some(Next::Text(next))));
            failed = true;
        }
    } else if !invalid {
        rows.push(pass("registrar", "manual registrar mode; gddy not required"));
    }
    if let (false, false, Some(config)) = (offline, failed, &ready) {
        if Cf::new(config)?.token_valid(ctx) {
            rows.push(pass("cloudflare", "Cloudflare token active"));
        } else {
            let next = Some(Next::Text("Check token activity and connectivity."));
            rows.push(row("cloudflare", "fail", "Cloudflare token check failed", next));
            failed = true;
        }
        if registrar == "godaddy" {
            if !config.get("GDDY_PAT").is_empty() {
                let next = Some(Next::Text("Use setup --dry-run to check domain access."));
                rows.push(row("godaddy", "skipped", "GoDaddy PAT present; provider access not verified", next));
            } else if godaddy::auth_available(ctx, config) {
                rows.push(pass("godaddy", "GoDaddy authentication available"));
            } else {
                let next = Some(Next::Text("Run gddy auth login for the selected environment."));
                rows.push(row("godaddy", "fail", "GoDaddy authentication unavailable", next));
                failed = true;
            }
        }
    }
    Ok(Report { rows, invalid, failed })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::{Fixture, Scripted};
    use serde_json::json;

    const READY: &str =
        "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN=synthetic\n";

    /// The checks of the fixture's file, read as the app reads it.
    fn report(fixture: &Fixture, offline: bool) -> Result<Report> {
        let prompts = Scripted::new([]);
        checks(&Context::new(&prompts), Some(Config::saved(fixture.config_path())), "manual", offline)
    }

    fn names(report: &Report) -> Vec<(&str, &str)> {
        report.rows.iter().map(|row| (row.name, row.state)).collect()
    }

    #[test]
    fn a_missing_file_is_to_be_created_and_nothing_is_asked_of_cloudflare() {
        let fixture = Fixture::new("");
        let prompts = Scripted::new([]);
        let report = checks(&Context::new(&prompts), None, "manual", false).unwrap();
        assert_eq!(report.rows, [row("config", "fail", "configuration missing", Some(Next::CreateSettings))]);
        assert!(report.invalid && !report.failed);
        assert_eq!(fixture.requests(), 0);
    }

    #[test]
    fn an_incomplete_file_says_what_is_wrong_and_nothing_is_asked_of_cloudflare() {
        let fixture = Fixture::new("DOMAIN=example.com\n");
        let report = report(&fixture, false).unwrap();
        let next = Some(Next::CorrectSettings("DEST_EMAIL is required".into()));
        assert_eq!(report.rows, [row("config", "fail", "configuration incomplete", next)]);
        assert!(report.invalid);
        assert_eq!(fixture.requests(), 0);
    }

    #[test]
    fn offline_checks_skip_the_providers() {
        let fixture = Fixture::new(READY);
        let report = report(&fixture, true).unwrap();
        assert_eq!(names(&report), [("config", "pass"), ("registrar", "pass")]);
        assert!(!report.invalid && !report.failed);
        assert_eq!(fixture.requests(), 0);
    }

    #[test]
    fn online_checks_ask_cloudflare_whether_the_token_is_active() {
        let fixture = Fixture::new(READY);
        fixture.route("GET /user/tokens/verify", json!({"status": "active"}));
        let report = report(&fixture, false).unwrap();
        assert_eq!(names(&report), [("config", "pass"), ("registrar", "pass"), ("cloudflare", "pass")]);
        assert!(!report.failed);
        assert_eq!(fixture.requests(), 1);
    }

    #[test]
    fn a_token_cloudflare_does_not_accept_fails_with_a_next_step() {
        for status in [Some("disabled"), None] {
            let fixture = Fixture::new(READY);
            if let Some(status) = status {
                fixture.route("GET /user/tokens/verify", json!({ "status": status }));
            } // else no route: Cloudflare answers HTTP 500
            let report = report(&fixture, false).unwrap();
            let next = Some(Next::Text("Check token activity and connectivity."));
            assert_eq!(report.rows[2], row("cloudflare", "fail", "Cloudflare token check failed", next), "{status:?}");
            assert!(report.failed && !report.invalid, "{status:?}");
        }
    }

    #[test]
    fn without_a_file_the_given_registrar_is_checked() {
        let _fixture = Fixture::new("");
        let prompts = Scripted::new([]);
        let report = checks(&Context::new(&prompts), None, "godaddy", true).unwrap();
        // Whether gddy is on this machine's PATH decides its state, which cli_test.py checks.
        assert_eq!(report.rows.iter().map(|row| row.name).collect::<Vec<_>>(), ["config", "gddy"]);
        let report = checks(&Context::new(&prompts), None, "manual", true).unwrap();
        assert_eq!(report.rows.len(), 1, "no registrar row without a configuration");
    }
}
