//! `setup` driven by scripted answers, in this process and without a terminal. What it prints at
//! a terminal is covered by tests/cli_test.py and tests/setup_flow_test.py.

#[path = "support/probe.rs"]
mod probe;
#[allow(dead_code)] // this file needs only part of it
mod support;

use cmail::config::{parse, value_of, Config, Overrides};
use cmail::context::{Context, Nameservers};
use cmail::error::Error;
use cmail::setup::{Setup, Stopped};
use probe::Probe;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use support::{write_private, Answer, Fixture, Layout, Scripted, LAYOUTS};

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

/// The answer that setup needs beside `domains.json` when it does not find the zone: to add the domain.
fn add_zone(layout: Layout) -> Option<Answer> {
    (layout == Layout::Split).then_some(Answer::Pick(0))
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
        let prompts = Probe::new(add_zone(layout), 0, &|| ());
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

const TOKEN: &str = "CLOUDFLARE_API_TOKEN=synthetic-token\n";
const NO_DOMAINS: &str = r#"{"version": 1}"#;
/// What setup starts from, by name of its files: a single file without a domain, a `domains.json` without one,
/// and a fresh start without and with `.env`.
const WITHOUT_A_DOMAIN: [&[(&str, &str)]; 4] =
    [&[(".env", "ADDRESSES=hello\n")], &[(".env", TOKEN), ("domains.json", NO_DOMAINS)], &[], &[(".env", TOKEN)]];

/// A run at the default location, which the fixture's `.env` stands for.
fn first_setup(fixture: &Fixture, ctx: &Context<'_>) -> Result<Config, Stopped> {
    Setup::load(fixture.env_path(), Overrides::default()).unwrap().at_default(true).run_in(ctx)
}

#[test]
fn nothing_is_asked_when_the_answers_cannot_be_saved() {
    use std::os::unix::fs::PermissionsExt;
    for files in WITHOUT_A_DOMAIN {
        let fixture = Fixture::of_files(files);
        let directory = fixture.env_path().parent().unwrap().to_path_buf();
        let _writable = Writable(directory.clone());
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o500)).unwrap();
        let before = fixture.files();
        let prompts = Scripted::new([]);
        let message = failure(first_setup(&fixture, &Context::new(&prompts)));
        assert!(
            message.starts_with("could not save the configuration") || message.starts_with("could not create config"),
            "{message}"
        );
        assert!(prompts.transcript().iter().all(|line| !line.starts_with("ask")), "{files:?}");
        assert_eq!((fixture.requests(), fixture.files()), (0, before));
    }
}

/// macOS refuses to replace a file with this flag, although its directory can be written to.
#[cfg(target_os = "macos")]
#[test]
fn a_file_that_cannot_be_replaced_stops_setup_before_cloudflare_is_changed() {
    let flag = |path: &std::path::Path, flag: &str| {
        assert!(std::process::Command::new("/usr/bin/chflags").arg(flag).arg(path).status().unwrap().success());
    };
    let stopped = |fixture: Fixture, path: PathBuf, run: &dyn Fn(&Fixture, &Context<'_>) -> Result<Config, Stopped>| {
        let before = fixture.files();
        flag(&path, "uchg");
        let prompts = Scripted::new([]);
        let result = run(&fixture, &Context::new(&prompts));
        flag(&path, "nouchg");
        let (message, name) = (failure(result), path.display());
        assert!(
            message.starts_with("could not save ") || message.starts_with("could not secure "),
            "{name}: {message}"
        );
        assert!(prompts.transcript().iter().all(|line| !line.starts_with("ask")), "{name}");
        assert_eq!((fixture.requests(), fixture.files()), (0, before), "{name}");
    };
    for (layout, name) in [(Layout::File, "config.env"), (Layout::Split, ".env"), (Layout::Split, "domains.json")] {
        let fixture = account(layout, CONFIG);
        let path = fixture.config_path().with_file_name(name);
        stopped(fixture, path, &setup);
    }
    for name in [".env", "domains.json"] {
        let fixture = Fixture::of_files(&[(".env", TOKEN), ("domains.json", NO_DOMAINS)]);
        let path = fixture.env_path().with_file_name(name);
        stopped(fixture, path, &first_setup);
    }
}

#[test]
fn a_domain_saved_by_another_program_during_the_questions_is_kept() {
    let theirs = "DOMAIN=other.example\nDEST_EMAIL=other@example.net\nCF_ZONE_ID=cccccccccccccccccccccccccccccccc\n";
    let only = |name: &str, body: &str| BTreeMap::from([(name.to_string(), body.to_string())]);
    let run = |files: &[(&str, &str)], name: &str, body: &'static str| {
        let fixture = Fixture::of_files(files);
        let path = fixture.env_path().with_file_name(name);
        let prompts = Scripted::new(["owner@example.net", "example.com"].map(Answer::Typed))
            .before("ask: domain you already own", move || write_private(&path, body.as_bytes()));
        let error = first_setup(&fixture, &Context::new(&prompts)).expect_err("Cloudflare has no routes here");
        (fixture, prompts.transcript(), error)
    };
    // A single file is for the other domain now.
    let (fixture, said, _) = run(&[(".env", "ADDRESSES=info\n")], ".env", theirs);
    assert_eq!(fixture.files(), only(".env", theirs));
    let path = fixture.env_path();
    let told = format!(
        "warn: {} is for other.example, and keeps its settings; those given for example.com are not saved",
        path.display()
    );
    assert!(said.contains(&told), "{said:?}");
    drop(fixture);

    // The start is not fresh any more: a new domains.json would hide the other domain.
    let (fixture, _, error) = run(&[], ".env", theirs);
    let Stopped::Failed(Error::Config(problem)) = error else { panic!("expected a stop, got {error:?}") };
    assert!(problem.message.starts_with("another program saved settings in "), "{}", problem.message);
    assert_eq!((fixture.files(), fixture.requests()), (only(".env", theirs), 0));
    drop(fixture);

    // domains.json has room for both.
    let other = r#"{"version": 1, "domains": {"other.example": {"destination": "other@example.net"}}}"#;
    let (fixture, ..) = run(&[("domains.json", NO_DOMAINS)], "domains.json", other);
    let saved: Value = serde_json::from_str(&fixture.files()["domains.json"]).unwrap();
    let domains = json!({"other.example": {"destination": "other@example.net"},
                         "example.com": {"destination": "owner@example.net"}});
    assert_eq!(saved, json!({"version": 1, "default": "other.example", "domains": domains}));
}

#[test]
fn a_first_domain_with_a_godaddy_token_puts_it_in_env() {
    let fixture = Fixture::of_files(&[]);
    let given =
        Overrides { godaddy_env: Some("ote".into()), godaddy_pat: Some("synthetic-pat".into()), ..given("hello") };
    let setup = Setup::load(fixture.env_path(), given).unwrap().at_default(true);
    assert!(setup.run_in(&Context::new(&Scripted::new([]))).is_err(), "Cloudflare has no routes here");
    let files = fixture.files();
    assert!(files[".env"].contains("GDDY_PAT='synthetic-pat'\n"), "{files:?}");
    assert!(!files["domains.json"].contains("synthetic"), "{files:?}");
    assert!(files["domains.json"].contains(r#""godaddy_env": "ote""#), "{files:?}");
}

#[test]
fn a_first_domain_can_be_saved_through_a_symlink_to_the_directory() {
    let fixture = Fixture::of_files(&[]);
    let link = tempfile::tempdir().unwrap();
    let directory = link.path().join("cmail");
    std::os::unix::fs::symlink(fixture.env_path().parent().unwrap(), &directory).unwrap();
    let setup = Setup::load(directory.join(".env"), given("hello")).unwrap().at_default(true);
    assert!(setup.run_in(&Context::new(&Scripted::new([]))).is_err(), "Cloudflare has no routes here");
    assert_eq!(fixture.files().keys().collect::<Vec<_>>(), [".env", "domains.json"]);
}

#[test]
fn a_program_that_is_not_at_the_default_location_creates_one_file() {
    let fixture = Fixture::of_files(&[]);
    let setup = Setup::load(fixture.env_path(), given("hello")).unwrap();
    assert!(setup.run_in(&Context::new(&Scripted::new([]))).is_err(), "Cloudflare has no routes here");
    let files = fixture.files();
    assert_eq!(files.keys().collect::<Vec<_>>(), [".env"]);
    assert!(files[".env"].contains("DOMAIN='example.com'\n"), "{files:?}");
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
fn an_inbox_on_the_domain_itself_is_refused_before_anything_is_saved_or_sent() {
    let refused = "Hello@example.com is on example.com, whose mail is to be forwarded, so it cannot be the inbox that receives it — to use one on another domain that you can already open, pass --destination and rerun cmail setup";
    let check = |fixture: &Fixture, result: Result<Config, Stopped>, message: &str| {
        let Err(Stopped::Failed(Error::Config(problem))) = result else { panic!("{result:?}") };
        assert_eq!(problem.sentence(&support::Commands), message);
        assert_eq!(fixture.requests(), 0);
    };
    // Asked before the domain is known, and after.
    let fixture = Fixture::of_files(&[]);
    let prompts = Scripted::new(["Hello@example.com", "example.com"].map(Answer::Typed));
    check(&fixture, first_setup(&fixture, &Context::new(&prompts)), refused);
    assert_eq!(fixture.files(), BTreeMap::new());
    drop(fixture); // one fixture at a time
    let fixture = Fixture::new("DOMAIN=example.com\n");
    let prompts = Scripted::new([Answer::Typed("Hello@example.com")]);
    check(&fixture, setup(&fixture, &Context::new(&prompts)), refused);
    assert_eq!(fixture.saved("DEST_EMAIL"), "");
    drop(fixture);

    // Given for the run or saved: the preview says so too. A subdomain is another domain.
    let fixture = finished_account(Layout::File, json!([]));
    let given = |inbox: &str| Overrides { destination: Some(inbox.into()), ..given("hello") };
    let load = |inbox| Setup::load(fixture.config_path(), given(inbox)).unwrap();
    let plan = |inbox| {
        let plan = load(inbox).plan(&Context::new(&Scripted::new([]))).unwrap();
        plan.actions.into_iter().find(|action| action.name == "destination").unwrap().state
    };
    assert_eq!((plan("hello@EXAMPLE.com"), plan("me@mail.example.com")), ("blocked".into(), "manual".into()));
    let (before, asked) = (fixture.files(), fixture.requests());
    let result = load("hello@example.com").run_in(&Context::new(&Scripted::new([])));
    assert!(matches!(result, Err(Stopped::Failed(Error::Config(_)))), "{result:?}");
    assert_eq!((fixture.files(), fixture.requests()), (before, asked));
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
        let prompts = Scripted::new(add_zone(layout)).stop_after("step: Cloudflare zone: example.com");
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

/// The key of the token that only example.com uses.
const OWN: &str = "CLOUDFLARE_API_TOKEN__EXAMPLE_COM";
const CHOICES: &str = "choose: what should setup do for example.com? [Add example.com to Cloudflare | Check again, after giving the token access to example.com | Use another token for example.com]";
const REPLACE: &str = "confirm: replace CLOUDFLARE_API_TOKEN with the new token? 2 domains use it: other.example, example.com. The new token needs access to each of them. No keeps that token and saves the new one for example.com only";

/// A domain beside `domains.json` that is set up at Cloudflare, but each lookup of its zone gives the next of
/// `lookups`. Its saved token, `synthetic-token`, is the shared one.
fn looked_up(lookups: impl IntoIterator<Item = Value>) -> Fixture {
    let fixture = finished_account(Layout::Split, json!([rule("hello", "owner@example.net")]));
    fixture.save_as_another_program("ADDRESSES", "hello");
    fixture.route_each(&zones(), lookups);
    fixture
}

/// Setup with `token` typed in the app, if any, and what it said, which never has a token.
fn told(fixture: &Fixture, token: Option<&str>, prompts: Scripted) -> (Result<Config, Stopped>, Vec<String>) {
    let source = fixture.source();
    let given = Overrides { token: token.map(str::to_string), ..source.overrides() };
    let result = Setup::load(source.path, given).unwrap().run_in(&Context::new(&prompts));
    let said = prompts.transcript();
    for token in ["synthetic-token", "new-token", "own-token", "wrong-token", "exported-token"] {
        assert!(said.iter().all(|line| !line.contains(token)), "{said:?}");
    }
    (result, said)
}

fn questions(said: &[String]) -> Vec<&str> {
    let asked = |line: &&str| ["ask", "choose", "confirm"].iter().any(|kind| line.starts_with(kind));
    said.iter().map(String::as_str).filter(asked).collect()
}

#[test]
fn a_domain_that_the_token_cannot_see_is_created_only_when_the_user_says_so() {
    // The zone of another domain in the answer is not this one either.
    let mut other = zone("active");
    other["name"] = json!("shop.example.com");
    for lookup in [json!([]), json!([other])] {
        let fixture = looked_up([lookup.clone()]);
        let (result, said) = told(&fixture, None, Scripted::new([Answer::Pick(0)]));
        result.unwrap();
        assert_eq!(questions(&said), [CHOICES]);
        assert_eq!(requests(&fixture.writes()), ["POST /zones"]);
        assert_eq!(fixture.saved("CF_ZONE_ID"), ZONE);
        drop(fixture); // one fixture at a time

        let fixture = looked_up([lookup]);
        let before = fixture.files();
        let prompts = Scripted::new([]);
        let Err(Stopped::Failed(Error::Fail(problem))) = setup(&fixture, &Context::new(&prompts)) else {
            panic!("no answer is no approval")
        };
        assert_eq!(
            problem.sentence(&support::Commands),
            "no choice was made, so nothing was created at Cloudflare — run cmail setup in an interactive terminal and choose: add the domain to Cloudflare, check again after giving the token access to it, or use another token for it"
        );
        assert_eq!((fixture.writes(), fixture.files()), (vec![], before));
    }
}

#[test]
fn the_zone_is_looked_up_again_once_the_token_has_access() {
    let fixture = looked_up([json!([]), json!([]), json!([zone("active")])]);
    let tokens = fixture.files()[".env"].clone();
    let (result, said) = told(&fixture, None, Scripted::new([Answer::Pick(1), Answer::Pick(1)]));
    result.unwrap();
    assert_eq!(questions(&said), [CHOICES, CHOICES]);
    // The hint comes before each choice: a token of several domains keeps its other rows.
    let how = "warn: example.com was not found with CLOUDFLARE_API_TOKEN. Either it is not on Cloudflare yet, or the token has no access to it. To give it access, edit the token at https://dash.cloudflare.com/profile/api-tokens: add a row for example.com under Zone Resources and keep the others. The token itself stays the same";
    assert_eq!(said.iter().filter(|line| *line == how).count(), 2, "{said:?}");
    assert!(said.iter().position(|line| line == how) < said.iter().position(|line| line == CHOICES), "{said:?}");
    assert!(said.contains(&"done: zone already exists".to_string()), "{said:?}");
    assert_eq!((fixture.writes(), &fixture.files()[".env"]), (vec![], &tokens));
}

#[test]
fn another_token_for_the_domain_is_saved_once_it_sees_the_domain() {
    let fixture = looked_up([json!([]), json!([]), json!([zone("active")])]);
    let answers = [Answer::Pick(2), Answer::Typed("wrong-token"), Answer::Pick(2), Answer::Typed("own-token")];
    let (result, said) = told(&fixture, None, Scripted::new(answers.into_iter().chain([Answer::No])));
    assert_eq!(result.unwrap().get("CLOUDFLARE_API_TOKEN"), "own-token");
    let paste = "ask secret: paste Cloudflare API token";
    assert_eq!(questions(&said), [CHOICES, paste, CHOICES, paste, REPLACE]);
    assert!(said.contains(&format!("done: Cloudflare token saved to .env as {OWN}")), "{said:?}");
    assert_eq!(
        (fixture.saved("CLOUDFLARE_API_TOKEN"), fixture.saved(OWN)),
        ("synthetic-token".into(), "own-token".into())
    );
    assert!(!fixture.files()[".env"].contains("wrong-token"), "it never saw the domain");
}

#[test]
fn a_new_token_replaces_the_shared_one_only_after_a_yes() {
    for (answer, shared, own) in [
        (Some(Answer::Yes), "new-token", ""),
        (Some(Answer::No), "synthetic-token", "new-token"),
        (None, "synthetic-token", "new-token"),
    ] {
        let fixture = looked_up([json!([zone("active")])]);
        let (result, said) = told(&fixture, Some("new-token"), Scripted::new(answer));
        result.unwrap();
        assert_eq!(questions(&said), [REPLACE]);
        assert_eq!((fixture.saved("CLOUDFLARE_API_TOKEN").as_str(), fixture.saved(OWN).as_str()), (shared, own));
        let used = Config::load(fixture.source().path, &fixture.source().overrides()).unwrap();
        assert_eq!(used.get("CLOUDFLARE_API_TOKEN"), "new-token", "later commands use it");
    }
    // The same token again replaces nothing.
    let fixture = looked_up([json!([zone("active")])]);
    let before = fixture.files()[".env"].clone();
    let (result, said) = told(&fixture, Some("synthetic-token"), Scripted::new([]));
    result.unwrap();
    assert_eq!((questions(&said), &fixture.files()[".env"]), (vec![], &before));
}

#[test]
fn a_new_token_that_cannot_see_the_domain_is_saved_only_with_a_new_zone() {
    let fixture = looked_up([json!([])]);
    let before = fixture.files();
    let (result, _) = told(&fixture, Some("new-token"), Scripted::new([]));
    let message = failure(result);
    assert_eq!(message, "no choice was made, so nothing was created at Cloudflare, and the new token was not saved");
    assert_eq!((fixture.writes(), fixture.files()), (vec![], before));

    let (result, said) = told(&fixture, Some("new-token"), Scripted::new([Answer::Pick(0), Answer::No]));
    result.unwrap();
    let note = "note: The new token is not saved yet. Setup saves it once it can see example.com or you choose to add example.com to Cloudflare.";
    assert!(said.contains(&note.to_string()), "{said:?}");
    assert_eq!(questions(&said), [CHOICES, REPLACE]);
    let place = |line: &str| said.iter().position(|said| said.starts_with(line)).unwrap();
    assert!(place("done: Cloudflare token saved") < place("info: creating zone"), "{said:?}");
    assert_eq!((requests(&fixture.writes()), fixture.saved(OWN)), (vec!["POST /zones"], "new-token".into()));
}

#[test]
fn a_stop_at_a_question_about_the_token_or_the_zone_changes_nothing() {
    for (lookup, question) in [(json!([]), CHOICES), (json!([zone("active")]), REPLACE)] {
        let fixture = looked_up([lookup]);
        let before = fixture.files();
        let (result, _) = told(&fixture, Some("new-token"), Scripted::new([]).stop_after(question));
        assert!(matches!(result, Err(Stopped::Failed(Error::Cancelled(_)))), "{result:?}");
        assert_eq!((fixture.writes(), fixture.files()), (vec![], before));
    }
}

#[test]
fn no_other_token_after_the_choice_to_use_one_changes_nothing() {
    let paste = "ask secret: paste Cloudflare API token";
    for (given, lost) in [(None, ""), (Some("new-token"), ", and the new token was not saved")] {
        for answer in [None, Some(Answer::Typed(""))] {
            let fixture = looked_up([json!([])]);
            let before = fixture.files();
            let answers = [Answer::Pick(2)].into_iter().chain(answer);
            let (result, said) = told(&fixture, given, Scripted::new(answers));
            let Err(Stopped::Failed(Error::Fail(problem))) = result else { panic!("{result:?}") };
            assert_eq!(
                problem.sentence(&support::Commands),
                format!("no other token was given, so nothing was created at Cloudflare{lost} — run cmail setup in an interactive terminal and choose: add the domain to Cloudflare, check again after giving the token access to it, or use another token for it")
            );
            assert_eq!(questions(&said), [CHOICES, paste]);
            assert_eq!((fixture.writes(), fixture.files()), (vec![], before));
        }
        // The user stops while the question is open, which answers it with nothing in the app too.
        for answer in [None, Some(Answer::Typed(""))] {
            let fixture = looked_up([json!([])]);
            let before = fixture.files();
            let answers = [Answer::Pick(2)].into_iter().chain(answer);
            let (result, _) = told(&fixture, given, Scripted::new(answers).stop_after(paste));
            assert!(matches!(result, Err(Stopped::Failed(Error::Cancelled(_)))), "{result:?}");
            assert_eq!((fixture.writes(), fixture.files()), (vec![], before));
        }
    }
}

#[test]
fn a_yes_counts_only_for_the_domains_that_the_question_named() {
    let fixture = looked_up([json!([zone("active")])]);
    let path = fixture.env_path().with_file_name("domains.json");
    let prompts = Scripted::new([Answer::Yes, Answer::No]).before("confirm: replace", move || {
        let mut store: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        store["domains"]["third.example"] = json!({});
        write_private(&path, store.to_string().as_bytes());
    });
    let (result, said) = told(&fixture, Some("new-token"), prompts);
    result.unwrap();
    let three = REPLACE.replace(
        "2 domains use it: other.example, example.com",
        "3 domains use it: other.example, example.com, third.example",
    );
    assert_eq!(questions(&said), [REPLACE, three.as_str()]);
    assert_eq!(
        (fixture.saved("CLOUDFLARE_API_TOKEN"), fixture.saved(OWN)),
        ("synthetic-token".into(), "new-token".into())
    );
}

#[test]
fn an_exported_token_is_only_for_the_run() {
    let fixture = looked_up([json!([zone("active")]), json!([]), json!([zone("active")])]);
    let before = fixture.files()[".env"].clone();
    std::env::set_var("CLOUDFLARE_API_TOKEN", "exported-token"); // the next fixture removes it
    let (result, said) = told(&fixture, None, Scripted::new([]));
    assert_eq!(result.unwrap().get("CLOUDFLARE_API_TOKEN"), "exported-token");
    assert_eq!((questions(&said), &fixture.files()[".env"]), (vec![], &before));

    // Another token is saved, but the exported one still goes before it.
    let answers = [Answer::Pick(2), Answer::Typed("own-token"), Answer::No];
    let (result, said) = told(&fixture, None, Scripted::new(answers));
    result.unwrap();
    let warning = |key: &str| {
        format!("warn: later commands use the exported CLOUDFLARE_API_TOKEN instead of {key} in .env, until you unset the exported one")
    };
    assert!(said.contains(&warning(OWN)), "{said:?}");
    assert_eq!(
        (fixture.saved("CLOUDFLARE_API_TOKEN"), fixture.saved(OWN)),
        ("synthetic-token".into(), "own-token".into())
    );
    drop(fixture); // one fixture at a time

    // The same when the other token becomes the shared one, which has the name of the exported one.
    let fixture = looked_up([json!([]), json!([zone("active")])]);
    std::env::set_var("CLOUDFLARE_API_TOKEN", "exported-token"); // the next fixture removes it
    let answers = [Answer::Pick(2), Answer::Typed("new-token"), Answer::Yes];
    let (result, said) = told(&fixture, None, Scripted::new(answers));
    result.unwrap();
    assert!(said.contains(&warning("CLOUDFLARE_API_TOKEN")), "{said:?}");
    assert_eq!(fixture.saved("CLOUDFLARE_API_TOKEN"), "new-token");
}

#[test]
fn the_question_about_the_only_domain_of_a_token_says_what_no_does() {
    let one = "confirm: replace CLOUDFLARE_API_TOKEN with the new token? 1 domain uses it: example.com. No keeps that token and saves the new one for example.com only";
    for (answer, shared, own) in [(Answer::Yes, "new-token", ""), (Answer::No, "synthetic-token", "new-token")] {
        let fixture = looked_up([json!([zone("active")])]);
        let path = fixture.env_path().with_file_name("domains.json");
        let mut store: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        store["domains"].as_object_mut().unwrap().remove("other.example").unwrap();
        write_private(&path, store.to_string().as_bytes());
        let (result, said) = told(&fixture, Some("new-token"), Scripted::new([answer]));
        result.unwrap();
        assert_eq!(questions(&said), [one]);
        let tokens = parse(fixture.files()[".env"].as_bytes()).unwrap();
        assert_eq!((value_of(&tokens, "CLOUDFLARE_API_TOKEN"), value_of(&tokens, OWN)), (shared, own));
    }
}

#[test]
fn a_token_that_sees_no_account_is_named_beside_domains_json() {
    let hint = |name: &str| {
        format!("warn: Cloudflare did not list the accounts with {name}. Its Account Resources must include the account that owns example.com")
    };
    for (token, answers, name) in [
        (None, vec![Answer::Pick(0)], "CLOUDFLARE_API_TOKEN"),
        (Some("new-token"), vec![Answer::Pick(0), Answer::No], OWN),
    ] {
        let fixture = looked_up([json!([])]);
        fixture.route("GET /accounts", json!([]));
        let (result, said) = told(&fixture, token, Scripted::new(answers));
        assert_eq!(failure(result), "no Cloudflare account visible to token — no zone created or nameservers changed");
        assert!(said.contains(&hint(name)), "{said:?}");
        assert_eq!(fixture.writes(), []);
    }
    // A single file has only one token, so there is nothing to tell apart.
    let fixture = empty_account(CONFIG);
    fixture.route("GET /accounts", json!([]));
    let prompts = Scripted::new([]);
    assert!(setup(&fixture, &Context::new(&prompts)).is_err());
    assert!(prompts.transcript().iter().all(|line| !line.contains("did not list the accounts")));
}

#[test]
fn the_plan_says_that_setup_asks_before_it_creates_a_zone() {
    let plan = |setup: Setup| {
        let plan = setup.plan(&Context::new(&Scripted::new([]))).unwrap();
        plan.actions.into_iter().find(|action| action.name == "zone").unwrap()
    };
    let asks = "example.com was not found with CLOUDFLARE_API_TOKEN. Setup asks before it creates a zone.";
    for (layout, message) in
        [(Layout::File, "Create a Cloudflare zone and fetch its assigned nameservers."), (Layout::Split, asks)]
    {
        let fixture = account(layout, CONFIG);
        let zone = plan(load(&fixture));
        assert_eq!((zone.state.as_str(), zone.message.as_str()), ("planned", message));
        assert_eq!(zone.next.contains("use another token for it"), layout == Layout::Split, "{}", zone.next);
    }
    // A first domain, which will create domains.json.
    let fixture = account(Layout::File, "");
    let setup = Setup::load(fixture.env_path(), given("hello")).unwrap().at_default(true);
    assert_eq!(plan(setup).message, asks);
}
