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
use std::path::PathBuf;
use support::{Answer, Fixture, Layout, Scripted, LAYOUTS};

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
    account(Layout::File, config)
}

/// [`empty_account`] with the configuration in either layout.
fn account(layout: Layout, config: &str) -> Fixture {
    let fixture = Fixture::with(layout, config);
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
fn finished_account(layout: Layout, existing: Value) -> Fixture {
    let fixture = account(layout, CONFIG);
    fixture.route(&zones(), json!([zone("active")]));
    fixture.route(&format!("GET /zones/{ZONE}"), zone("active"));
    fixture.route(&routing(), json!({"enabled": true}));
    fixture.route(&inboxes("GET"), json!([inbox(true)]));
    fixture.route(&rules("GET"), existing);
    fixture
}

fn load(fixture: &Fixture) -> Setup {
    let source = fixture.source();
    Setup::load(source.path.clone(), source.overrides()).unwrap()
}

fn setup(fixture: &Fixture, ctx: &Context<'_>) -> Result<Config, Stopped> {
    load(fixture).run_in(ctx)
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
    for layout in LAYOUTS {
        let fixture = account(layout, CONFIG);
        fixture.route_each(&format!("GET /zones/{ZONE}"), ["pending", "pending", "active"].map(zone));
        let prompts = Probe::new([], 0, &|| ());
        let ctx = Context::new(&prompts);
        let result = setup(&fixture, &ctx);
        assert!(matches!(result, Err(Stopped::Failed(Error::Cancelled(_)))), "{result:?}");
        assert_eq!(ctx.trail().step(), STEPS[7]);
        let first = fixture.writes();
        assert_eq!(
            requests(&first),
            ["POST /zones", &format!("POST /zones/{ZONE}/email/routing/dns"), &inboxes("POST")]
        );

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
}

#[test]
fn a_conflicting_rule_is_never_overwritten() {
    for layout in LAYOUTS {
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
            let fixture = finished_account(layout, existing);
            let prompts = Scripted::new([]);
            let ctx = Context::new(&prompts);
            let message = failure(setup(&fixture, &ctx));
            assert!(
                message.starts_with("hello@example.com has an existing disabled, conflicting"),
                "{name}: {message}"
            );
            assert!(message.ends_with("Existing rules were not overwritten"), "{name}: {message}");
            assert_eq!(ctx.trail().step(), STEPS[8], "{name}");
            assert_eq!(fixture.writes(), [], "{name}");

            let prompts = Scripted::new([]);
            let plan = load(&fixture).plan(&Context::new(&prompts)).unwrap();
            let action = plan.actions.iter().find(|action| action.name == "hello@example.com").unwrap();
            assert_eq!(action.state, "blocked", "{name}");
        }
    }
}

#[test]
fn the_instructions_name_cmail_as_the_caller_does() {
    let run = |cmail: Option<&str>, accounts: Value| {
        let fixture = empty_account(CONFIG);
        fixture.route("GET /accounts", accounts);
        let setup = match cmail {
            None => load(&fixture),
            Some(cmail) => load(&fixture).with_cmail(cmail),
        };
        let prompts = Probe::new([], 0, &|| ());
        let result = setup.run_in(&Context::new(&prompts));
        assert!(result.is_err(), "it stops at the account or the first wait");
        prompts.scripted.transcript().join("\n")
    };
    let (one, two) = (json!({"id": ACCOUNT, "name": "Owner"}), json!({"id": ZONE, "name": "Other"}));
    for (given, cmail) in [(None, "cmail"), (Some("cmail --domain example.com"), "cmail --domain example.com")] {
        for accounts in [json!([]), json!([one, two])] {
            let said = run(given, accounts);
            assert!(said.contains(&format!("\n       {cmail} config set CF_ACCOUNT_ID <")), "{said}");
            assert!(said.contains(&format!("then rerun {cmail} setup.\n")), "{said}");
        }
        let said = run(given, json!([one]));
        assert!(said.contains(&format!("if the wait ends first, rerun {cmail} setup.\n")), "{said}");
        assert!(said.contains(&format!("({cmail} send-as, only if you want it)")), "{said}");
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
    for layout in LAYOUTS {
        let fixture = account(layout, &format!("{CONFIG}DRY_RUN=1\n"));
        let before = fixture.files();
        let load = || load(&fixture);
        assert!(load().dry_run());
        let prompts = Scripted::new([]);
        let plan = load().plan(&Context::new(&prompts)).unwrap();
        assert_eq!(prompts.transcript(), Vec::<String>::new());
        assert_eq!((plan.domain.as_str(), plan.registrar.as_str()), ("example.com", "manual"));
        let states: Vec<_> = plan.actions.iter().map(|action| (action.name.as_str(), action.state.as_str())).collect();
        assert!(
            states.contains(&("zone", "planned")) && states.contains(&("hello@example.com", "planned")),
            "{states:?}"
        );

        // A program that forgets to check is refused: DRY_RUN=1 never runs the steps.
        let read = fixture.requests();
        let result = load().run_in(&Context::new(&Scripted::new([])));
        assert!(matches!(result, Err(Stopped::Failed(Error::Usage(_)))), "{result:?}");
        assert_eq!((fixture.requests(), fixture.writes(), fixture.files()), (read, vec![], before));
    }
}

/// Where a domain without a file of its own gets one, beside the fixture's file.
fn new_file(fixture: &Fixture) -> PathBuf {
    fixture.config_path().with_file_name("domains").join("example.com.env")
}

/// Everything setup needs for a domain without a file, as the desktop app gives it: the token is
/// only in memory.
fn given(addresses: &str) -> Overrides {
    Overrides {
        domain: Some("example.com".into()),
        destination: Some("owner@example.net".into()),
        addresses: Some(addresses.into()),
        registrar: Some("manual".into()),
        token: Some("synthetic-token".into()),
        godaddy_env: None,
        godaddy_pat: None,
    }
}

#[test]
fn the_plan_of_a_domain_without_a_file_uses_the_given_token_and_writes_nothing() {
    let fixture = empty_account("");
    let path = new_file(&fixture);
    let prompts = Scripted::new([]);
    let plan = Setup::load(path.clone(), given("hello")).unwrap().plan(&Context::new(&prompts)).unwrap();
    assert_eq!(prompts.transcript(), Vec::<String>::new());
    assert_eq!((plan.domain.as_str(), plan.destination.as_str()), ("example.com", "owner@example.net"));
    let states: Vec<_> = plan.actions.iter().map(|action| (action.name.as_str(), action.state.as_str())).collect();
    assert!(states.contains(&("zone", "planned")) && states.contains(&("hello@example.com", "planned")), "{states:?}");
    assert!(fixture.requests() > 0, "the plan reads Cloudflare");
    assert_eq!(fixture.writes(), []);
    assert!(!path.parent().unwrap().exists(), "no file and no directory for it");
    assert_eq!(fixture.config(), "");

    // Without the token the plan cannot read Cloudflare: the given one is what it used.
    let without = Overrides { token: None, ..given("hello") };
    let result = Setup::load(path.clone(), without).unwrap().plan(&Context::new(&Scripted::new([])));
    assert!(
        matches!(&result, Err(Error::Config(problem)) if **problem == *"CLOUDFLARE_API_TOKEN is required"),
        "{result:?}"
    );
}

#[test]
fn a_given_token_is_saved_once_cloudflare_says_it_is_active() {
    let fixture = finished_account(
        Layout::File,
        json!([rule("hello", "owner@example.net"), rule("contact", "owner@example.net")]),
    );
    std::fs::write(fixture.config_path(), CONFIG.replace("CLOUDFLARE_API_TOKEN=synthetic-token\n", "")).unwrap();
    let given = Overrides { token: Some("synthetic-token".into()), ..Overrides::default() };
    let prompts = Scripted::new([]);
    Setup::load(fixture.config_path(), given.clone()).unwrap().run_in(&Context::new(&prompts)).unwrap();
    assert!(prompts.transcript().iter().all(|line| !line.starts_with("ask")));
    assert!(fixture.config().contains("CLOUDFLARE_API_TOKEN='synthetic-token'\n"), "{}", fixture.config());

    // A given token that is not active is replaced by a pasted one, and only that one is saved.
    std::fs::write(fixture.config_path(), CONFIG.replace("CLOUDFLARE_API_TOKEN=synthetic-token\n", "")).unwrap();
    fixture.route_each("GET /user/tokens/verify", [json!({"status": "disabled"}), json!({"status": "active"})]);
    let prompts = Scripted::new([Answer::Typed("pasted-token")]);
    Setup::load(fixture.config_path(), given).unwrap().run_in(&Context::new(&prompts)).unwrap();
    let said = prompts.transcript();
    assert!(said.contains(&"warn: token is 'disabled' — create an active replacement token".to_string()), "{said:?}");
    assert!(fixture.config().contains("CLOUDFLARE_API_TOKEN='pasted-token'\n"), "{}", fixture.config());
}

#[test]
fn a_stop_between_steps_sends_nothing_more_and_keeps_what_was_saved() {
    for layout in LAYOUTS {
        // Asked to stop while the zone is created: the zone is still recorded, then setup stops.
        let fixture = account(layout, CONFIG);
        let prompts = Scripted::new([]).stop_after("step: Cloudflare zone: example.com");
        let ctx = Context::new(&prompts);
        let result = setup(&fixture, &ctx);
        let Err(Stopped::Failed(Error::Cancelled(problem))) = result else { panic!("expected a stop, got {result:?}") };
        assert_eq!(
            problem.message,
            "stopped after step \"Cloudflare zone: example.com\"; nothing more was sent, and what earlier steps saved is kept"
        );
        assert_eq!(ctx.trail().step(), STEPS[3]);
        assert_eq!(requests(&fixture.writes()), ["POST /zones"]);
        assert_eq!(fixture.saved("CF_ZONE_ID"), ZONE, "{layout:?}");
        drop(fixture); // one fixture at a time

        // Asked to stop once the first address forwards: the second rule is not sent.
        let fixture = finished_account(layout, json!([]));
        let prompts = Scripted::new([]).stop_after("done: hello@example.com -> owner@example.net");
        let result = setup(&fixture, &Context::new(&prompts));
        assert!(matches!(result, Err(Stopped::Failed(Error::Cancelled(_)))), "{result:?}");
        assert_eq!(requests(&fixture.writes()), [rules("POST")]);
        assert_eq!(fixture.writes()[0].1, rule("hello", "owner@example.net"));
    }
}

#[test]
fn a_setup_stopped_before_its_token_was_saved_asks_for_it_when_run_again() {
    let fixture = finished_account(Layout::File, json!([]));
    let path = new_file(&fixture);
    let prompts = Scripted::new([]).stop_after("step: Configuration");
    let result = Setup::load(path.clone(), given("hello,contact")).unwrap().run_in(&Context::new(&prompts));
    assert!(matches!(result, Err(Stopped::Failed(Error::Cancelled(_)))), "{result:?}");
    assert_eq!(fixture.requests(), 0, "stopped before the token was checked");
    let saved = Config::saved(path.clone()).unwrap();
    assert_eq!((saved.get("DOMAIN"), saved.get("DEST_EMAIL")), ("example.com", "owner@example.net"));
    assert_eq!(saved.get("CLOUDFLARE_API_TOKEN"), "", "a token is saved only once Cloudflare said it is active");

    // Run again on the file alone, as after the program was closed: only the token is asked.
    let prompts = Scripted::new([Answer::Typed("synthetic-token")]);
    Setup::load(path.clone(), Overrides::default()).unwrap().run_in(&Context::new(&prompts)).unwrap();
    let said = prompts.transcript();
    let questions: Vec<&String> = said.iter().filter(|line| line.starts_with("ask")).collect();
    assert_eq!(questions, ["ask secret: paste Cloudflare API token"]);
    assert_eq!(requests(&fixture.writes()), [rules("POST"), rules("POST")]);
    assert_eq!(Config::saved(path).unwrap().get("CLOUDFLARE_API_TOKEN"), "synthetic-token");
}

#[test]
fn a_setup_that_stops_early_keeps_the_zone_id_of_its_domain() {
    for layout in LAYOUTS {
        let fixture = account(layout, &format!("{CONFIG}CF_ZONE_ID={ZONE}\n"));
        let prompts = Scripted::new([]).stop_after("step: Cloudflare API token");
        let result = setup(&fixture, &Context::new(&prompts));
        assert!(matches!(result, Err(Stopped::Failed(Error::Cancelled(_)))), "{result:?}");
        assert_eq!(fixture.saved("CF_ZONE_ID"), ZONE, "{layout:?}");
    }
}

#[test]
fn a_new_domain_is_set_up_from_given_values_alone() {
    let fixture = empty_account("");
    fixture.route_each(&format!("GET /zones/{ZONE}"), ["pending", "pending", "pending", "active"].map(zone));
    fixture.route_each(&inboxes("GET"), [json!([]), json!([inbox(false)]), json!([inbox(true)])]);
    let path = new_file(&fixture);
    let prompts = Scripted::new([]);
    let config = Setup::load(path.clone(), given("hello,contact")).unwrap().run_in(&Context::new(&prompts)).unwrap();

    let said = prompts.transcript();
    let steps: Vec<&str> = said.iter().filter_map(|line| line.strip_prefix("step: ")).collect();
    assert_eq!(steps, STEPS);
    assert!(said.iter().all(|line| !line.starts_with("ask")), "nothing is asked: {said:?}");
    assert!(said.iter().all(|line| !line.contains("synthetic-token")), "{said:?}");
    let enable = format!("POST /zones/{ZONE}/email/routing/dns");
    assert_eq!(
        requests(&fixture.writes()),
        ["POST /zones", enable.as_str(), &inboxes("POST"), &rules("POST"), &rules("POST")]
    );
    let saved = std::fs::read_to_string(&path).unwrap();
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
    assert_eq!(fixture.config(), "", "the other file is not changed");
}
