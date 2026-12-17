//! `setup` driven by scripted answers, in this process and without a terminal. What it prints at
//! a terminal is covered by tests/cli_test.py and tests/setup_flow_test.py.

#[path = "support/probe.rs"]
mod probe;
#[allow(dead_code)] // this file needs only part of it
mod support;

use cmail::config::{Config, Overrides};
use cmail::context::{Context, Nameservers};
use cmail::error::Error;
use cmail::setup::{Setup, Stopped};
use probe::Probe;
use serde_json::{json, Value};
use support::{Answer, Fixture, Scripted};

const ZONE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ACCOUNT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const CONFIG: &str =
    "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=hello,contact\nCLOUDFLARE_API_TOKEN=synthetic-token\n";
/// The numbered steps; only the manual registrar's step 5 is here, not GoDaddy's.
const STEPS: [&str; 9] = [
    "Dependencies",
    "Configuration",
    "Cloudflare API token",
    "Cloudflare zone: example.com",
    "Registrar nameservers: example.com",
    "Waiting for zone activation (nameserver propagation)",
    "Enable Cloudflare Email Routing",
    "Destination address: owner@example.net",
    "Forwarding addresses (hello,contact -> owner@example.net)",
];

fn zone(status: &str) -> Value {
    json!({"id": ZONE, "name": "example.com", "status": status, "account": {"id": ACCOUNT},
           "name_servers": ["alice.ns.cloudflare.com", "bob.ns.cloudflare.com"]})
}

fn inbox(verified: bool) -> Value {
    json!({"email": "owner@example.net", "verified": verified.then_some("2026-01-01T00:00:00Z")})
}

fn rule(local: &str, destination: &str) -> Value {
    json!({
        "name": format!("fwd {local}@example.com"), "enabled": true, "priority": 0,
        "matchers": [{"type": "literal", "field": "to", "value": format!("{local}@example.com")}],
        "actions": [{"type": "forward", "value": [destination]}],
    })
}

fn zones() -> String {
    "GET /zones?name=example.com".into()
}
fn routing() -> String {
    format!("GET /zones/{ZONE}/email/routing")
}
fn inboxes(method: &str) -> String {
    let query = if method == "GET" { "?per_page=50&page=1" } else { "" };
    format!("{method} /accounts/{ACCOUNT}/email/routing/addresses{query}")
}
fn rules(method: &str) -> String {
    let query = if method == "GET" { "?per_page=50&page=1" } else { "" };
    format!("{method} /zones/{ZONE}/email/routing/rules{query}")
}

/// Cloudflare before setup: an account and nothing in it. Every write setup may make succeeds.
fn empty_account(config: &str) -> Fixture {
    let fixture = Fixture::new(config);
    fixture.route("GET /user/tokens/verify", json!({"status": "active"}));
    fixture.route(&zones(), json!([]));
    fixture.route("GET /accounts", json!([{"id": ACCOUNT, "name": "Owner"}]));
    fixture.route("POST /zones", zone("pending"));
    fixture.route(&format!("GET /zones/{ZONE}"), zone("pending"));
    fixture.route(&routing(), json!({"enabled": false}));
    fixture.route(&format!("POST /zones/{ZONE}/email/routing/dns"), json!({"enabled": true}));
    fixture.route(&inboxes("GET"), json!([]));
    fixture.route(&inboxes("POST"), inbox(false));
    fixture.route(&rules("GET"), json!([]));
    fixture.route(&rules("POST"), json!({}));
    fixture
}

/// Cloudflare after setup, with `existing` as its rules.
fn finished_account(existing: Value) -> Fixture {
    let fixture = empty_account(CONFIG);
    fixture.route(&zones(), json!([zone("active")]));
    fixture.route(&format!("GET /zones/{ZONE}"), zone("active"));
    fixture.route(&routing(), json!({"enabled": true}));
    fixture.route(&inboxes("GET"), json!([inbox(true)]));
    fixture.route(&rules("GET"), existing);
    fixture
}

fn setup(fixture: &Fixture, ctx: &Context<'_>) -> Result<Config, Stopped> {
    Setup::load(fixture.config_path(), Overrides::default()).unwrap().run_in(ctx)
}

fn failure(result: Result<Config, Stopped>) -> String {
    match result {
        Err(Stopped::Failed(Error::Fail(message))) => message.message,
        other => panic!("expected a failure, got {other:?}"),
    }
}

fn requests(writes: &[(String, Value)]) -> Vec<&str> {
    writes.iter().map(|(request, _)| request.as_str()).collect()
}

#[test]
fn nine_steps_run_with_scripted_answers() {
    let fixture = empty_account("ADDRESSES=\n");
    // Step 4 reads the new zone, step 5 reads it again, and step 6 sees it become active.
    fixture.route_each(&format!("GET /zones/{ZONE}"), ["pending", "pending", "pending", "active"].map(zone));
    fixture.route_each(&inboxes("GET"), [json!([]), json!([inbox(false)]), json!([inbox(true)])]);
    let prompts =
        Scripted::new(["owner@example.net", "hello,contact", "Example.COM", "synthetic-token"].map(Answer::Typed));
    let config = setup(&fixture, &Context::new(&prompts)).unwrap();

    let said = prompts.transcript();
    let steps: Vec<&str> = said.iter().filter_map(|line| line.strip_prefix("step: ")).collect();
    assert_eq!(steps, STEPS);
    let questions: Vec<&String> = said.iter().filter(|line| line.starts_with("ask")).collect();
    assert_eq!(
        questions,
        [
            "ask: email address to receive forwarded mail (any provider)",
            "ask: addresses to create, comma-separated (e.g. hello,contact,me)",
            "ask: domain you already own, at any registrar (e.g. example.com)",
            "ask secret: paste Cloudflare API token",
        ]
    );
    let waits: Vec<&String> = said.iter().filter(|line| line.starts_with("wait: ")).collect();
    assert_eq!(waits, ["wait: activation 20s", "wait: verification 15s", "wait: verification 15s"]);
    assert!(said.iter().all(|line| !line.contains("synthetic-token")), "{said:?}");

    let writes = fixture.writes();
    let enable = format!("POST /zones/{ZONE}/email/routing/dns");
    assert_eq!(requests(&writes), ["POST /zones", enable.as_str(), &inboxes("POST"), &rules("POST"), &rules("POST")]);
    assert_eq!(writes[0].1, json!({"name": "example.com", "account": {"id": ACCOUNT}}));
    assert_eq!(writes[2].1, json!({"email": "owner@example.net"}));
    assert_eq!(writes[3].1, rule("hello", "owner@example.net"));
    assert_eq!(writes[4].1["matchers"], rule("contact", "owner@example.net")["matchers"]);

    let saved = fixture.config();
    for (key, value) in [
        ("DOMAIN", "example.com"),
        ("DEST_EMAIL", "owner@example.net"),
        ("ADDRESSES", "hello,contact"),
        ("CLOUDFLARE_API_TOKEN", "synthetic-token"),
        ("CF_ZONE_ID", ZONE),
    ] {
        assert_eq!(config.get(key), value);
        assert!(saved.contains(&format!("{key}='{value}'\n")), "{saved}");
    }
}

#[test]
fn a_rerun_after_a_stop_skips_the_finished_steps() {
    let fixture = empty_account(CONFIG);
    fixture.route_each(&format!("GET /zones/{ZONE}"), ["pending", "pending", "active"].map(zone));
    let prompts = Probe::new([], 0, &|| ());
    let ctx = Context::new(&prompts);
    let result = setup(&fixture, &ctx);
    assert!(matches!(result, Err(Stopped::Failed(Error::Cancelled(_)))), "{result:?}");
    assert_eq!(ctx.trail().step(), STEPS[7]);
    let first = fixture.writes();
    assert_eq!(requests(&first), ["POST /zones", &format!("POST /zones/{ZONE}/email/routing/dns"), &inboxes("POST")]);

    // What the first run left at Cloudflare, and the user has clicked the link since.
    fixture.route(&zones(), json!([zone("active")]));
    fixture.route(&routing(), json!({"enabled": true}));
    fixture.route(&inboxes("GET"), json!([inbox(true)]));
    let prompts = Scripted::new([]);
    setup(&fixture, &Context::new(&prompts)).unwrap();
    let said = prompts.transcript();
    for skipped in [
        "done: zone already exists",
        "done: zone already active on Cloudflare — no registrar changes needed",
        "done: email routing already enabled",
        "done: owner@example.net verified",
    ] {
        assert!(said.iter().any(|line| line == skipped), "{skipped}: {said:?}");
    }
    assert!(said.iter().all(|line| !line.starts_with("ask") && !line.starts_with("wait")), "{said:?}");
    assert_eq!(requests(&fixture.writes()[first.len()..]), [rules("POST"), rules("POST")]);

    // With both rules there as well, another run changes nothing.
    fixture.route(&rules("GET"), json!([rule("hello", "owner@example.net"), rule("contact", "owner@example.net")]));
    let before = fixture.writes().len();
    let prompts = Scripted::new([]);
    setup(&fixture, &Context::new(&prompts)).unwrap();
    assert_eq!(prompts.transcript().last().unwrap(), "done: contact@example.com already exists");
    assert_eq!(fixture.writes().len(), before);
}

#[test]
fn a_conflicting_rule_is_never_overwritten() {
    let good = || rule("hello", "owner@example.net");
    let mut disabled = good();
    disabled["enabled"] = json!(false);
    let mut dropped = good();
    dropped["actions"] = json!([{"type": "drop"}]);
    let mut also = good();
    also["actions"][0]["value"] = json!(["owner@example.net", "other@example.net"]);
    for (name, existing) in [
        ("another inbox", json!([rule("hello", "other@example.net")])),
        ("disabled", json!([disabled])),
        ("dropped", json!([dropped])),
        ("a second inbox", json!([also])),
        ("two rules", json!([good(), rule("hello", "other@example.net")])),
    ] {
        let fixture = finished_account(existing);
        let prompts = Scripted::new([]);
        let ctx = Context::new(&prompts);
        let message = failure(setup(&fixture, &ctx));
        assert!(message.starts_with("hello@example.com has an existing disabled, conflicting"), "{name}: {message}");
        assert!(message.ends_with("Existing rules were not overwritten"), "{name}: {message}");
        assert_eq!(ctx.trail().step(), STEPS[8], "{name}");
        assert_eq!(fixture.writes(), [], "{name}");

        let prompts = Scripted::new([]);
        let load = Setup::load(fixture.config_path(), Overrides::default()).unwrap();
        let plan = load.plan(&Context::new(&prompts)).unwrap();
        let action = plan.actions.iter().find(|action| action.name == "hello@example.com").unwrap();
        assert_eq!(action.state, "blocked", "{name}");
    }
}

#[test]
fn no_answer_stops_before_anything_is_sent() {
    let fixture = empty_account("CLOUDFLARE_API_TOKEN=synthetic-token\n");
    let prompts = Scripted::new([]);
    let ctx = Context::new(&prompts);
    let message = failure(setup(&fixture, &ctx));
    assert!(message.starts_with("DEST_EMAIL input unavailable"), "{message}");
    assert_eq!((ctx.trail().step().as_str(), ctx.trail().nameservers()), (STEPS[1], Nameservers::NotReached));
    assert_eq!(fixture.requests(), 0);
}

/// Gives a directory back its usual mode when dropped, even when the test fails.
struct Writable(std::path::PathBuf);

impl Drop for Writable {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
    }
}

#[test]
fn a_configuration_that_cannot_be_saved_stops_before_cloudflare_is_changed() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = empty_account(CONFIG); // the token comes from the file, so step 3 saves nothing
    let before = fixture.config();
    let directory = fixture.config_path().parent().unwrap().to_path_buf();
    let _writable = Writable(directory.clone());
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o500)).unwrap();
    let prompts = Scripted::new([]);
    let ctx = Context::new(&prompts);
    let message = failure(setup(&fixture, &ctx));
    assert!(message.starts_with("could not save the configuration"), "{message}");
    assert_eq!((ctx.trail().step().as_str(), ctx.trail().nameservers()), (STEPS[1], Nameservers::NotReached));
    assert_eq!(requests(&fixture.writes()), Vec::<&str>::new(), "no POST /zones before the stop");
    assert_eq!(fixture.requests(), 0);
    assert_eq!(fixture.config(), before);
}

#[test]
fn the_plan_asks_nothing_and_changes_nothing() {
    let fixture = empty_account(&format!("{CONFIG}DRY_RUN=1\n"));
    let before = fixture.config();
    let load = || Setup::load(fixture.config_path(), Overrides::default()).unwrap();
    assert!(load().dry_run());
    let prompts = Scripted::new([]);
    let plan = load().plan(&Context::new(&prompts)).unwrap();
    assert_eq!(prompts.transcript(), Vec::<String>::new());
    assert_eq!((plan.domain.as_str(), plan.registrar.as_str()), ("example.com", "manual"));
    let states: Vec<_> = plan.actions.iter().map(|action| (action.name.as_str(), action.state.as_str())).collect();
    assert!(states.contains(&("zone", "planned")) && states.contains(&("hello@example.com", "planned")), "{states:?}");

    // A program that forgets to check is refused: DRY_RUN=1 never runs the steps.
    let read = fixture.requests();
    let result = load().run_in(&Context::new(&Scripted::new([])));
    assert!(matches!(result, Err(Stopped::Failed(Error::Usage(_)))), "{result:?}");
    assert_eq!((fixture.requests(), fixture.writes(), fixture.config()), (read, vec![], before));
}
