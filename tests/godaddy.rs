//! The GoDaddy steps of `setup` driven by scripted answers, with a fake `gddy`. What they print at a
//! terminal is covered by tests/setup_flow_test.py.

#[allow(dead_code)] // this file needs only part of it
mod support;

use cmail::config::{Config, Overrides};
use cmail::context::Context;
use cmail::doctor;
use cmail::error::{Error, Part};
use cmail::godaddy::{self, Io};
use cmail::setup::{Setup, Stopped};
use serde_json::{json, Value};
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
printf '%s\n' "$GDDY_PAT" >> "$0.pats"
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
        GoDaddy::in_fixture(Fixture::new(config), domain)
    }

    fn in_fixture(fixture: Fixture, domain: &str) -> GoDaddy {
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

    /// The token that each `gddy` command so far got, empty for none.
    fn tokens(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.gddy().with_extension("pats")).unwrap_or_default();
        log.lines().map(str::to_string).collect()
    }

    /// Every `gddy` command so far got this environment, if it takes one, and this token.
    fn assert_account(&self, env: &str, token: &str) {
        let (calls, tokens) = (self.calls(), self.tokens());
        let with_env = calls.iter().filter(|call| call.contains("--env ")).collect::<Vec<_>>();
        assert!(
            !with_env.is_empty() && with_env.iter().all(|call| call.contains(&format!("--env {env}"))),
            "{calls:?}"
        );
        assert!(tokens.len() == calls.len() && tokens.iter().all(|sent| sent == token), "{tokens:?}");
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
fn a_bought_domain_is_saved_with_the_answers_held_until_then() {
    let files = [("domains.json", r#"{"version": 1}"#)];
    for files in [&files[..], &[]] {
        let godaddy = GoDaddy::in_fixture(Fixture::of_files(files), "new.example");
        // It stops at the token question, after the purchase.
        let prompts = Scripted::new([Answer::Typed("new.example"), Answer::Yes, Answer::Typed("new.example")]);
        let given = Overrides {
            registrar: Some("godaddy".into()),
            destination: Some("owner@example.net".into()),
            ..Overrides::default()
        };
        let setup = Setup::load(godaddy.fixture.env_path(), given).unwrap().at_default(true);
        assert!(setup.run_in(&Context::new(&prompts)).is_err());
        let saved: Value = serde_json::from_str(&godaddy.fixture.files()["domains.json"]).unwrap();
        let record = json!({"destination": "owner@example.net", "registrar": "godaddy"});
        assert_eq!(saved, json!({"version": 1, "default": "new.example", "domains": {"new.example": record}}));
    }
}

const SHARED: &str = "CLOUDFLARE_API_TOKEN=synthetic-token\nGDDY_PAT=shared-pat\nGDDY_PAT__OWN=own-pat\n";

/// Everything for owned.example, chosen in `ote` with this GoDaddy token, as the desktop app gives it.
fn chosen_with(token: &str) -> Overrides {
    Overrides {
        domain: Some("owned.example".into()),
        destination: Some("owner@example.net".into()),
        registrar: Some("godaddy".into()),
        godaddy_env: Some("ote".into()),
        godaddy_pat: Some(token.into()),
        ..Overrides::default()
    }
}

#[test]
fn a_run_uses_the_token_a_domain_was_chosen_with_and_leaves_the_shared_one_as_it_is() {
    let shared = r#"{"version": 1, "domains": {"other.example": {}}}"#;
    let own = r#"{"version": 1, "domains": {"owned.example": {"godaddy_env": "prod", "godaddy_token": "own"}}}"#;
    // A domain with a token of its own keeps its environment as well.
    for (domains, env) in [(shared, "ote"), (own, "prod")] {
        for token in ["", "chosen-pat"] {
            let files = [(".env", SHARED), ("domains.json", domains)];
            let godaddy = GoDaddy::in_fixture(Fixture::of_files(&files), "owned.example");
            let prompts = Scripted::new([Answer::Yes]);
            let setup = Setup::load(godaddy.fixture.env_path(), chosen_with(token)).unwrap();
            setup.run_in(&Context::new(&prompts)).unwrap();
            prompts.transcript(); // the nameserver question was answered
            godaddy.assert_account("ote", token);
            let files = godaddy.fixture.files();
            assert_eq!(files[".env"], SHARED, "{env} {token:?}");
            let saved: Value = serde_json::from_str(&files["domains.json"]).unwrap();
            assert_eq!(saved["domains"]["owned.example"]["godaddy_env"], env, "{token:?}");
        }
    }
}

#[test]
fn a_single_file_is_saved_with_the_token_its_domain_was_chosen_with() {
    for token in ["", "chosen-pat"] {
        let godaddy = GoDaddy::new(&format!("{CONFIG}GDDY_PAT=file-pat\n"), "owned.example");
        let setup = Setup::load(godaddy.fixture.config_path(), chosen_with(token)).unwrap();
        setup.run_in(&Context::new(&Scripted::new([Answer::Yes]))).unwrap();
        godaddy.assert_account("ote", token);
        assert_eq!(godaddy.fixture.saved("GDDY_PAT"), token);
    }
}

#[test]
fn a_first_domain_leaves_a_shared_token_that_is_already_there() {
    for token in ["", "chosen-pat"] {
        let godaddy = GoDaddy::in_fixture(Fixture::of_files(&[(".env", SHARED)]), "owned.example");
        let setup = Setup::load(godaddy.fixture.env_path(), chosen_with(token)).unwrap().at_default(true);
        setup.run_in(&Context::new(&Scripted::new([Answer::Yes]))).unwrap();
        godaddy.assert_account("ote", token);
        let files = godaddy.fixture.files();
        assert_eq!(files[".env"], SHARED, "{token:?}");
        assert!(files["domains.json"].contains(r#""godaddy_env": "ote""#), "{files:?}");
    }
}

#[test]
fn a_domain_picked_during_setup_is_set_up_with_the_same_account() {
    const REPLACED: &str = "CLOUDFLARE_API_TOKEN=synthetic-token\nGDDY_PAT=replaced-pat\n";
    let files = [(".env", SHARED), ("domains.json", r#"{"version": 1}"#)];
    let godaddy = GoDaddy::in_fixture(Fixture::of_files(&files), "owned.example");
    // Another program replaces the token while setup asks for the domain.
    let env = godaddy.fixture.env_path();
    let prompts = Scripted::new([Answer::Typed("owned.example"), Answer::Yes])
        .before("ask: domain to use", move || std::fs::write(&env, REPLACED).unwrap());
    let given = Overrides { domain: None, godaddy_pat: None, ..chosen_with("") };
    Setup::load(godaddy.fixture.env_path(), given).unwrap().run_in(&Context::new(&prompts)).unwrap();
    assert!(prompts.transcript().contains(&NAMESERVERS.to_string()));
    godaddy.assert_account("ote", "shared-pat");
    assert_eq!(godaddy.fixture.files()[".env"], REPLACED);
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
fn an_inbox_on_the_chosen_domain_is_refused_before_anything_is_bought_or_saved() {
    for domain in ["new.example", "owned.example"] {
        let config = CONFIG.replace("owner@example.net", &format!("owner@{domain}"));
        let godaddy = GoDaddy::new(&config, domain);
        // Every answer that would buy it.
        let answers = [Answer::Typed(domain), Answer::Yes, Answer::Typed(domain), Answer::Yes];
        let result = godaddy.setup(&Scripted::new(answers));
        let Err(Stopped::Failed(Error::Config(problem))) = result else { panic!("{domain}: {result:?}") };
        assert!(problem.message.starts_with(&format!("owner@{domain} is on {domain}, ")), "{problem:?}");
        assert_eq!(godaddy.calls(), ["auth status --json", "auth login --env ote", "domain list --env ote --json"]);
        assert_eq!((godaddy.fixture.requests(), godaddy.fixture.config()), (0, config));
    }
}

#[test]
fn a_stop_during_sign_in_ends_setup_before_the_domain_list() {
    let godaddy = GoDaddy::new(CONFIG, "new.example");
    let prompts = Scripted::new([]).stop_after("done: gddy authenticated");
    let result = godaddy.setup(&prompts);
    assert!(matches!(result, Err(Stopped::Failed(Error::Cancelled(_)))), "{result:?}");
    assert_eq!(godaddy.calls(), ["auth status --json", "auth login --env ote"]);
    assert_eq!(godaddy.fixture.requests(), 0);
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

/// Prints where it was started from and the PATH it got, on stdout, and a line on stderr.
const WHERE: &str = r#"#!/bin/sh
printf '%s\n%s\n' "$0" "$PATH"
printf 'signing in to %s\n' "$1" >&2
"#;

/// PATH without gddy, as an app opened from Finder has it, and a directory holding [`WHERE`] as
/// gddy. Both are in the fixture's directory, removed with it.
fn finder_path(godaddy: &GoDaddy) -> (PathBuf, PathBuf) {
    let directory = godaddy.gddy().parent().unwrap().to_path_buf();
    let (empty, tools) = (directory.join("empty"), directory.join("tools"));
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::create_dir_all(&tools).unwrap();
    std::fs::write(tools.join("gddy"), WHERE).unwrap();
    std::fs::set_permissions(tools.join("gddy"), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::env::set_var("PATH", &empty);
    assert_eq!(cmail::find_in_path("gddy"), None, "gddy must not be on PATH");
    (empty, tools)
}

fn config(godaddy: &GoDaddy) -> Config {
    Config::load(godaddy.fixture.config_path(), &Overrides::default()).unwrap()
}

#[test]
fn gddy_outside_path_is_found_in_the_tool_directories_and_run_by_its_full_path() {
    let godaddy = GoDaddy::new(CONFIG, "new.example");
    let (empty, tools) = finder_path(&godaddy);
    let prompts = Scripted::new([]);
    let mut ctx = Context::new(&prompts);
    assert_eq!(cmail::find_tool(&ctx, "gddy"), None);
    assert_eq!(godaddy::gddy(&ctx, &config(&godaddy), &["auth", "status"], Io::Capture), (false, String::new()));

    ctx.tool_dirs = vec![empty.join("missing"), tools.clone()];
    let gddy = tools.join("gddy");
    assert_eq!(cmail::find_tool(&ctx, "gddy"), Some(gddy.clone()));
    let (ok, out) = godaddy::gddy(&ctx, &config(&godaddy), &["auth", "status"], Io::Capture);
    assert!(ok, "{out}");
    let path = std::env::join_paths([empty.clone(), empty.join("missing"), tools]).unwrap();
    assert_eq!(out, format!("{}\n{}\n", gddy.display(), path.to_string_lossy()));
    assert!(godaddy.calls().is_empty(), "the fake on PATH before was not run");
}

#[test]
fn setup_and_doctor_say_gddy_is_missing_only_when_no_tool_directory_has_it() {
    let godaddy = GoDaddy::new(CONFIG, "new.example");
    let (empty, tools) = finder_path(&godaddy);
    let hint = |tool_dirs: Vec<PathBuf>| {
        let prompts = Scripted::new([]);
        let mut ctx = Context::new(&prompts);
        ctx.tool_dirs = tool_dirs;
        let setup = Setup::load(godaddy.fixture.config_path(), Overrides::default()).unwrap();
        match setup.run_in(&ctx) {
            Err(Stopped::Failed(Error::Fail(problem))) => {
                assert_eq!(problem.message, "gddy missing");
                match &problem.next[0] {
                    Part::Text(text) => text.clone(),
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("expected gddy missing, got {other:?}"),
        }
    };
    let install =
        "Install manually: https://developer.godaddy.com/en/docs/api-users/cli/set-up; check GitHub/network access, ";
    assert_eq!(hint(Vec::new()), format!("{install}add ~/.local/bin to PATH, then re-run "));
    assert_eq!(
        hint(vec![empty.clone(), empty.join("missing")]),
        format!("{install}put it in {}, {} or on PATH, then re-run ", empty.display(), empty.join("missing").display())
    );

    let prompts = Scripted::new([]);
    let mut ctx = Context::new(&prompts);
    let gddy_row = |ctx: &Context<'_>| {
        let report = doctor::checks(ctx, None, "godaddy", true).unwrap();
        report.rows.into_iter().find(|row| row.name == "gddy").map(|row| (row.state, row.message))
    };
    assert_eq!(gddy_row(&ctx), Some(("fail", "gddy missing")));
    ctx.tool_dirs = vec![tools];
    assert_eq!(gddy_row(&ctx), Some(("pass", "gddy available")));
}

#[test]
fn a_program_without_a_terminal_gets_what_gddy_shows_as_lines_of_the_run() {
    let godaddy = GoDaddy::new(CONFIG, "new.example");
    let (empty, tools) = finder_path(&godaddy);
    let gddy = tools.join("gddy").display().to_string();
    let path = std::env::join_paths([empty, tools.clone()]).unwrap().to_string_lossy().into_owned();
    let stdout = format!("{gddy}\n{path}\n");
    let stderr = "signing in to auth";
    for (io, returned, shown) in [
        (Io::ToStderr, "", vec![gddy.as_str(), path.as_str(), stderr]),
        (Io::CaptureShowErrors, stdout.as_str(), vec![stderr]),
        (Io::Capture, stdout.as_str(), vec![]),
        (Io::Silent, "", vec![]),
    ] {
        let prompts = Scripted::new([]);
        let mut ctx = Context::new(&prompts);
        ctx.tool_dirs = vec![tools.clone()];
        ctx.capture_tool_output = true;
        assert_eq!(godaddy::gddy(&ctx, &config(&godaddy), &["auth", "login"], io), (true, returned.to_string()));
        let said = prompts.transcript();
        let mut notes: Vec<&str> = said.iter().filter_map(|said| said.strip_prefix("note: ")).collect();
        notes.sort(); // stdout and stderr are read side by side, so they may interleave
        let mut shown = shown;
        shown.sort();
        assert_eq!(notes, shown);
    }
}

/// Exits at once, with its output still open in a program it leaves running, as a browser gddy
/// opens may be. Writes that program's id next to it, to be stopped once seen.
const LEAVES_RUNNING: &str = r#"#!/bin/sh
echo '{"data":[]}'
echo 'Opening the browser' >&2
/bin/sleep 30 &
echo $! > "$0.pid"
exit "$1"
"#;

#[test]
fn gddy_ends_once_it_exits_even_when_a_program_it_left_running_holds_its_output() {
    let godaddy = GoDaddy::new(CONFIG, "new.example");
    let (_, tools) = finder_path(&godaddy);
    let gddy = tools.join("gddy");
    std::fs::write(&gddy, LEAVES_RUNNING).unwrap();
    for (io, code, expected, shown) in [
        (Io::ToStderr, "0", (true, ""), vec!["Opening the browser", r#"{"data":[]}"#]),
        (Io::Capture, "0", (true, "{\"data\":[]}\n"), vec![]),
        (Io::CaptureShowErrors, "3", (false, "{\"data\":[]}\n"), vec!["Opening the browser"]),
    ] {
        let prompts = Scripted::new([]);
        let mut ctx = Context::new(&prompts);
        ctx.tool_dirs = vec![tools.clone()];
        ctx.capture_tool_output = true;
        let started = std::time::Instant::now();
        let result = godaddy::gddy(&ctx, &config(&godaddy), &[code], io);
        let took = started.elapsed();
        if let Ok(pid) = std::fs::read_to_string(gddy.with_extension("pid")) {
            let _ = std::process::Command::new("/bin/kill").arg(pid.trim()).status();
        }
        assert!(took < std::time::Duration::from_secs(5), "{code}: took {took:?}");
        assert_eq!((result.0, result.1.as_str()), expected, "{code}");
        let said = prompts.transcript();
        let mut notes: Vec<&str> = said.iter().filter_map(|said| said.strip_prefix("note: ")).collect();
        notes.sort();
        let mut shown = shown;
        shown.sort();
        assert_eq!(notes, shown, "{code}");
    }
}

#[test]
fn the_app_buys_a_new_name_only_once_it_is_typed_and_lists_owned_domains() {
    let godaddy = GoDaddy::new(CONFIG, "new.example");
    let prompts = Scripted::new([]);
    let ctx = Context::new(&prompts);
    let config = config(&godaddy);
    assert_eq!(godaddy::owned_domains(&ctx, &config).unwrap(), ["owned.example"]);
    godaddy::register_if_new(&ctx, &config, "owned.example").unwrap();
    for (typed, bought) in [("New.Example", false), ("new.example", true)] {
        let prompts = Scripted::new([Answer::Yes, Answer::Typed(typed)]);
        let result = godaddy::register_if_new(&Context::new(&prompts), &config, "new.example");
        assert_eq!(result.is_ok(), bought, "{typed}: {result:?}");
        let purchases = godaddy.calls().iter().filter(|call| call.starts_with("domain purchase")).count();
        assert_eq!(purchases, usize::from(bought), "{typed}");
    }
    assert_eq!(godaddy.fixture.config(), CONFIG, "nothing is saved");
}
