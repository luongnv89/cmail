//! The GoDaddy steps of `setup` driven by scripted answers, with a fake `gddy`. What they print at a
//! terminal is covered by tests/setup_flow_test.py.

#[allow(dead_code)] // this file needs only part of it
mod support;

use cmail::config::{Config, Overrides};
use cmail::context::Context;
use cmail::error::Error;
use cmail::setup::{Setup, Stopped};
use serde_json::json;
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use support::{Answer, Fixture, Scripted};

const ZONE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const CONFIG: &str = "REGISTRAR=godaddy\nGDDY_ENV=ote\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\n\
CLOUDFLARE_API_TOKEN=synthetic-token\n";
const NAMESERVERS: &str = "confirm: apply nameserver change";

/// Signed out, and owns owned.example. new.example can be bought. Only shell builtins: PATH has
/// nothing else on it.
const GDDY: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$0.log"
case "$1 $2" in
  'auth status') echo '{"data":[]}' ;;
  'domain list') echo '{"data":[{"domain":"owned.example"}]}' ;;
  'domain get')
    [ "$3" = owned.example ] || [ -e "$0.bought" ] || exit 1
    echo '{"data":{"nameServers":["ns1.registrar.example"]}}' ;;
  'domain quote')
    echo '{"data":{"domain":"new.example","available":true,"price":"12.00","currency":"USD","quoteToken":"quote-1",
      "requiredAgreements":[{"title":"Terms","url":"https://example.com/terms"}]}}' ;;
  'domain purchase') : > "$0.bought" ;;
  'auth login' | 'domain available' | 'domain nameservers') ;;
  *) exit 99 ;;
esac
"#;

/// The fake is the only program on PATH while this lives, so the real `gddy` can never run.
struct GoDaddy {
    path: Option<OsString>,
    /// Dropped after `path` is restored: it holds the lock on the environment.
    fixture: Fixture,
}

impl GoDaddy {
    fn new(config: &str, domain: &str) -> GoDaddy {
        let fixture = Fixture::new(config);
        let zone = json!({"id": ZONE, "name": domain, "status": "active", "account": {"id": "acc"},
                          "name_servers": ["alice.ns.cloudflare.com", "bob.ns.cloudflare.com"]});
        fixture.route("GET /user/tokens/verify", json!({"status": "active"}));
        fixture.route(&format!("GET /zones?name={domain}"), json!([zone.clone()]));
        fixture.route(&format!("GET /zones/{ZONE}"), zone);
        fixture.route(&format!("GET /zones/{ZONE}/email/routing"), json!({"enabled": true}));
        fixture.route(
            "GET /accounts/acc/email/routing/addresses?per_page=50&page=1",
            json!([{"email": "owner@example.net", "verified": "2026-01-01T00:00:00Z"}]),
        );
        fixture.route(&format!("GET /zones/{ZONE}/email/routing/rules?per_page=50&page=1"), json!([]));
        fixture.route(&format!("POST /zones/{ZONE}/email/routing/rules"), json!({}));
        let godaddy = GoDaddy { path: std::env::var_os("PATH"), fixture };
        let gddy = godaddy.gddy();
        std::fs::write(&gddy, GDDY).unwrap();
        std::fs::set_permissions(&gddy, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::env::set_var("PATH", gddy.parent().unwrap());
        assert_eq!(cmail::find_in_path("gddy"), Some(gddy));
        godaddy
    }

    fn gddy(&self) -> PathBuf {
        self.fixture.config_path().with_file_name("gddy")
    }

    fn setup(&self, prompts: &Scripted) -> Result<Config, Stopped> {
        Setup::load(self.fixture.config_path(), Overrides::default()).unwrap().run_in(&Context::new(prompts))
    }

    /// Every `gddy` command so far, without its time limit.
    fn calls(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.gddy().with_extension("log")).unwrap_or_default();
        log.lines().map(|line| line.split(" --timeout ").next().unwrap().to_string()).collect()
    }
}

impl Drop for GoDaddy {
    fn drop(&mut self) {
        match self.path.take() {
            Some(path) => std::env::set_var("PATH", path),
            None => std::env::remove_var("PATH"),
        }
    }
}

fn failure(result: Result<Config, Stopped>) -> String {
    match result {
        Err(Stopped::Failed(Error::Fail(message))) => message.message,
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[test]
fn the_godaddy_steps_buy_a_domain_and_point_it_at_cloudflare() {
    let godaddy = GoDaddy::new(CONFIG, "new.example");
    let prompts = Scripted::new([Answer::Typed("new.example"), Answer::Yes, Answer::Typed("new.example"), Answer::Yes]);
    let config = godaddy.setup(&prompts).unwrap();
    assert_eq!(config.get("DOMAIN"), "new.example");
    assert!(godaddy.fixture.config().contains("DOMAIN='new.example'"), "{}", godaddy.fixture.config());

    let said = prompts.transcript();
    let questions: Vec<usize> =
        (0..said.len()).filter(|&i| ["ask", "confirm", "type"].iter().any(|kind| said[i].starts_with(kind))).collect();
    assert_eq!(
        questions.iter().map(|&i| said[i].as_str()).collect::<Vec<_>>(),
        [
            "ask: domain to use",
            "confirm: attempt registration via gddy now? (charges your GoDaddy account)",
            "type new.example: purchase new.example at the quoted price, including fees, and accept the displayed agreements?",
            NAMESERVERS,
        ]
    );
    // The price and the agreements are shown right before the approval.
    let quote = &said[questions[2] - 1];
    assert!(quote.contains("\"price\": \"12.00\"") && quote.contains("https://example.com/terms"), "{quote}");
    assert_eq!(
        godaddy.calls(),
        [
            "auth status --json",
            "auth login --env ote",
            "domain list --env ote --json",
            "domain get new.example --env ote",
            "domain available new.example --env ote",
            "domain quote new.example --env ote --json --fields all",
            "domain purchase --quote-token quote-1 --agree --confirm --env ote",
            "domain get new.example --env ote --json",
            "domain nameservers set --nameserver alice.ns.cloudflare.com --nameserver bob.ns.cloudflare.com new.example --env ote",
        ]
    );
}

#[test]
fn only_the_typed_domain_name_buys_it() {
    for (answers, reason) in [
        (vec![], "registration declined"),
        (vec![Answer::No], "registration declined"),
        (vec![Answer::Yes], "purchase declined"), // no answer to the approval
        (vec![Answer::Yes, Answer::Typed("")], "purchase declined"),
        (vec![Answer::Yes, Answer::Typed("y")], "purchase declined"),
        (vec![Answer::Yes, Answer::Typed("yes")], "purchase declined"),
        (vec![Answer::Yes, Answer::Typed("New.Example")], "purchase declined"),
        (vec![Answer::Yes, Answer::Typed("new.example ")], "purchase declined"),
        (vec![Answer::Yes, Answer::Typed("owned.example")], "purchase declined"),
    ] {
        let case = format!("{answers:?}");
        let godaddy = GoDaddy::new(CONFIG, "new.example");
        let prompts = Scripted::new(std::iter::once(Answer::Typed("new.example")).chain(answers));
        let message = failure(godaddy.setup(&prompts));
        prompts.transcript(); // every answer was used
        assert!(message.starts_with(reason), "{case}: {message}");
        let calls = godaddy.calls();
        assert!(calls.iter().all(|call| !call.starts_with("domain purchase")), "{case}: {calls:?}");
        assert_eq!((godaddy.fixture.requests(), godaddy.fixture.config().as_str()), (0, CONFIG), "{case}");
    }
}

#[test]
fn nameservers_change_only_after_a_yes() {
    for answers in [vec![Answer::No], vec![]] {
        let godaddy = GoDaddy::new(&format!("{CONFIG}DOMAIN=owned.example\n"), "owned.example");
        let prompts = Scripted::new(answers);
        let message = failure(godaddy.setup(&prompts));
        assert!(message.starts_with("aborted before nameserver change"), "{message}");
        assert_eq!(prompts.transcript().last().unwrap(), NAMESERVERS);
        assert_eq!(
            godaddy.calls(),
            ["auth status --json", "auth login --env ote", "domain get owned.example --env ote --json"]
        );
    }
}
