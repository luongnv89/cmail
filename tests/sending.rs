//! `sending enable` driven by scripted answers, in this process and without a terminal. What it
//! prints at a terminal is covered by tests/sending_test.py.

#[allow(dead_code)] // this file needs only part of it
mod support;

use cmail::config::Source;
use cmail::context::Context;
use cmail::error::{Error, Result};
use cmail::sending::{Dmarc, DmarcState, Enable};
use serde_json::{json, Value};
use support::{Answer, Commands, Fixture, Layout, Scripted, LAYOUTS};

const CONFIG: &str =
    "DOMAIN=example.com\nCF_ZONE_ID=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nCLOUDFLARE_API_TOKEN=main-token\n";
const SUBDOMAINS: &str = "/zones/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/email/sending/subdomains";
const DMARC: &str = "GET /dns-query?name=_dmarc.example.com&type=TXT";
const SEND_AS: &str = "confirm: Do you send as @example.com from Gmail (cmail send-as) or any other service?";

fn missing() -> Value {
    json!({"Status": 3})
}

fn monitoring() -> Value {
    json!({"Status": 0, "Answer": [{"type": 16, "data": "\"v=DMARC1; p=none;\""}]})
}

/// example.com is not onboarded until the POST, and has no DMARC record.
fn fixture(layout: Layout, config: &str) -> Fixture {
    let fixture = Fixture::with(layout, config);
    fixture.route(&format!("GET {SUBDOMAINS}?per_page=50&page=1"), json!([]));
    fixture.route(&format!("POST {SUBDOMAINS}"), json!({"tag": "t1", "name": "example.com", "enabled": true}));
    fixture.route(&format!("GET {SUBDOMAINS}/t1/dns"), json!([{"type": "MX", "name": "cf-bounce.example.com"}]));
    fixture.route_raw(DMARC, [missing()]);
    fixture
}

fn enable(fixture: &Fixture, dmarc: Dmarc, prompts: &Scripted) -> Result<()> {
    Enable::load(fixture.source(), dmarc)?.run_in(&Context::new(prompts))
}

#[test]
fn onboarding_asks_for_a_token_then_waits_for_the_dmarc_record() {
    for layout in LAYOUTS {
        let fixture = fixture(layout, CONFIG);
        let onboarded = json!([{"tag": "t1", "name": "example.com", "enabled": true}]);
        // The new token is tried on the list first, then the list is read before and after the POST.
        fixture.route_each(&format!("GET {SUBDOMAINS}?per_page=50&page=1"), [json!([]), json!([]), onboarded]);
        fixture.route_raw(DMARC, [missing(), missing(), monitoring()]);
        let prompts =
            Scripted::new([Answer::Typed("main-token"), Answer::Typed("sending-token"), Answer::Yes, Answer::Yes]);
        enable(&fixture, Dmarc::Auto, &prompts).unwrap();

        let said = prompts.transcript();
        let kinds = ["ask", "confirm", "open", "wait:", "done"];
        let exchange: Vec<&str> =
            said.iter().map(String::as_str).filter(|line| kinds.iter().any(|kind| line.starts_with(kind))).collect();
        assert_eq!(
            exchange,
            [
                "open: https://dash.cloudflare.com/profile/api-tokens",
                "ask secret: paste Cloudflare sending token", // the main token is refused
                "ask secret: paste Cloudflare sending token",
                "done: sending token verified and saved to your config",
                SEND_AS,
                "wait: _dmarc record 15s",
                "wait: _dmarc record 15s",
                "done: _dmarc.example.com found — Cloudflare keeps an existing DMARC record unchanged",
                "confirm: Onboard example.com to Cloudflare Email Sending?",
            ]
        );
        assert!(
            said.iter().any(|line| line.starts_with("result: Email Sending enabled for example.com\n")),
            "{said:?}"
        );
        assert!(said.iter().all(|line| !line.contains("main-token") && !line.contains("sending-token")), "{said:?}");
        assert_eq!(fixture.writes(), [(format!("POST {SUBDOMAINS}"), json!({"name": "example.com"}))]);
        assert_eq!(fixture.saved("CF_SENDING_TOKEN"), "sending-token", "{layout:?}");
    }
}

#[test]
fn a_no_or_no_answer_onboards_nothing() {
    for layout in LAYOUTS {
        let question =
            "confirm: Onboard example.com to Cloudflare Email Sending (Cloudflare adds v=DMARC1; p=reject;)?";
        for answers in [vec![Answer::No, Answer::No], vec![]] {
            let fixture = fixture(layout, &format!("{CONFIG}CF_SENDING_TOKEN=sending-token\n"));
            let prompts = Scripted::new(answers);
            let result = enable(&fixture, Dmarc::Auto, &prompts);
            assert!(matches!(&result, Err(Error::Fail(message)) if message.starts_with("cancelled")), "{result:?}");
            let said = prompts.transcript();
            assert!(said.iter().any(|line| line == SEND_AS), "{said:?}");
            assert_eq!(said.last().unwrap(), question);
            assert_eq!(fixture.writes(), []);
        }

        // Without a token there is nothing to go on with, and none is saved.
        let fixture = fixture(layout, CONFIG);
        let before = fixture.files();
        let result = enable(&fixture, Dmarc::Auto, &Scripted::new([]));
        assert!(matches!(&result, Err(Error::Fail(message)) if message.starts_with("no token input")), "{result:?}");
        assert_eq!((fixture.requests(), fixture.files()), (0, before));
    }
}

#[test]
fn the_plan_asks_nothing_and_changes_nothing() {
    for layout in LAYOUTS {
        let config = format!("{CONFIG}CF_SENDING_TOKEN=sending-token\nDRY_RUN=1\n");
        let fixture = fixture(layout, &config);
        let before = fixture.files();
        let load = || Enable::load(fixture.source(), Dmarc::Monitor).unwrap();
        assert!(load().dry_run());
        let prompts = Scripted::new([]);
        let plan = load().plan(&Context::new(&prompts)).unwrap();
        assert_eq!(prompts.transcript(), Vec::<String>::new());
        assert_eq!((plan.domain.as_str(), plan.dmarc), ("example.com", Some(DmarcState::Missing)));
        let states: Vec<_> = plan.actions.iter().map(|action| (action.name.as_str(), action.state.as_str())).collect();
        assert_eq!(states, [("token", "ready"), ("sending", "planned"), ("records", "planned"), ("dmarc", "blocked")]);

        // A program that forgets to check is refused: DRY_RUN=1 never onboards.
        let read = fixture.requests();
        let result = load().run_in(&Context::new(&Scripted::new([])));
        assert!(matches!(result, Err(Error::Usage(_))), "{result:?}");
        assert_eq!((fixture.requests(), fixture.writes(), fixture.files()), (read, vec![], before));
    }
}

/// The command line refuses such a domain before this; another program may not.
#[test]
fn a_domain_that_is_not_configured_says_to_run_setup_first() {
    let load = |fixture: &Fixture| {
        let source = Source { domain: Some("new.example".into()), ..fixture.source() };
        std::env::set_var("CF_ZONE_ID", "c".repeat(32)); // the next fixture removes it
        Enable::load(source, Dmarc::Auto)
    };
    for (token, problem) in [
        ("", "no token input"),
        (
            "CF_SENDING_TOKEN=main-token\n",
            "CF_SENDING_TOKEN must be a separate sending-only token, not CLOUDFLARE_API_TOKEN",
        ),
    ] {
        let fixture = Fixture::with(Layout::Split, &format!("{CONFIG}{token}"));
        let error = load(&fixture).and_then(|enable| enable.run_in(&Context::new(&Scripted::new([])))).unwrap_err();
        let said = error.problem().unwrap().sentence(&Commands);
        assert!(said.starts_with(problem), "{said}");
        assert!(said.ends_with(", and new.example is not in domains.json — run cmail setup first"), "{said}");
    }
    let fixture = Fixture::with(Layout::Split, CONFIG);
    fixture.route_raw("GET /dns-query?name=_dmarc.new.example&type=TXT", [missing()]);
    let plan = load(&fixture).unwrap().plan(&Context::new(&Scripted::new([]))).unwrap();
    let token = plan.actions.iter().find(|action| action.name == "token").unwrap();
    assert_eq!((token.state.as_str(), token.next.as_str()), ("blocked", "Run cmail setup first."));
}
