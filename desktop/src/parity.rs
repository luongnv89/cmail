//! The app and `cmail` do the same thing (#90).
//!
//! Each case takes one action through the app's own path, in this process as its screens run it,
//! and through the real `cmail` binary at a terminal. Each program gets its own loopback Cloudflare
//! with the same routes and its own copy of the same file. Both must then have sent the same writes,
//! with the same bodies and in the same order, and must leave the same file. The refresh tests
//! share one file between the two: a change one makes shows in the other when it reads again.
//!
//! An app task that adds an action adds its case to [`cases`].
//!
//! Needs `cmail` built: `cargo build` at the repository root, or `CMAIL_BIN` set to the binary.

use crate::addresses::{self, Change};
use crate::list;
use crate::runner::tests::{next, recording, rule, ACCOUNT, ZONE};
use crate::runner::{describe, Answer, Kind, Message, Operation, Workers};
use crate::settings;
use crate::setup::{self, Ran};
use crate::tests::{environment, Silent, TempDir};
use cmail::config::{Config, Overrides};
use cmail::context::Context;
use cmail::error::Result;
use cmail::forward::Action;
use eframe::egui;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

/// What the app does, as its screen starts it.
#[derive(Clone)]
enum App {
    /// A change on the Addresses screen.
    Forward(Change),
    /// A setting saved on the Settings screen.
    Set(&'static str, &'static str),
    /// Preview, or setup run, on the Setup screen, for the domain of the file.
    Setup { preview: bool },
}

/// How the one rule an action writes is written.
#[derive(Clone, Copy)]
enum Rule {
    /// hello@example.com's rule r1 changes where it forwards.
    Changed,
    /// hello@example.com's rule is created.
    Created,
}

impl Rule {
    fn request(self) -> String {
        let rules = format!("/zones/{ZONE}/email/routing/rules");
        match self {
            Rule::Changed => format!("PUT {rules}/r1"),
            Rule::Created => format!("POST {rules}"),
        }
    }
}

struct Case {
    name: &'static str,
    /// The inboxes the starting file saves for hello@example.com.
    saved: &'static [&'static str],
    /// The file both programs start from, given `saved`.
    file: fn(&[&str]) -> String,
    /// Where hello@example.com forwards once its rule is changed.
    to: &'static str,
    /// The routes of the loopback Cloudflare, given `to`.
    cloudflare: fn(&str) -> HashMap<String, Value>,
    app: App,
    /// `cmail` arguments after `--config FILE`, and what is typed at its terminal.
    cli: &'static [&'static str],
    typed: &'static str,
    /// A question only the app asks, by its start: `cmail` writes these without asking.
    app_only: Option<&'static str>,
    /// The one rule written and where it forwards, if the action writes one.
    rule: Option<(Rule, &'static str)>,
    /// A setting and the value the action leaves in the file; None when the file must not change.
    leaves: Option<(&'static str, &'static str)>,
}

fn forward(action: Action) -> App {
    App::Forward(Change { address: "hello@example.com".into(), action })
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "change to a typed inbox",
            saved: &[],
            file: start,
            to: "new@example.net",
            cloudflare: routes,
            app: forward(Action::Destination("new@example.net".into())),
            cli: &["forward", "hello@example.com", "--destination", "new@example.net"],
            typed: "y\n",
            app_only: None,
            rule: Some((Rule::Changed, "new@example.net")),
            leaves: Some(("DEST_EMAIL", "new@example.net")),
        },
        Case {
            name: "switch to the other saved inbox",
            saved: &["owner@example.net", "work@example.org"],
            file: start,
            to: "work@example.org",
            cloudflare: routes,
            app: forward(Action::Switch),
            cli: &["forward", "hello@example.com"],
            typed: "y\n",
            app_only: None,
            rule: Some((Rule::Changed, "work@example.org")),
            leaves: Some(("DEST_EMAIL", "work@example.org")),
        },
        Case {
            name: "save an inbox",
            saved: &[],
            file: start,
            to: "owner@example.net",
            cloudflare: routes,
            app: forward(Action::Save("work@example.org".into())),
            cli: &["forward", "hello@example.com", "--save", "work@example.org"],
            typed: "",
            // The app asks before it saves; `cmail forward --save` does not (#142).
            app_only: Some("Save work@example.org for hello@example.com in "),
            rule: None,
            leaves: Some(("SAVED_INBOXES", "hello@example.com:owner@example.net,work@example.org")),
        },
        Case {
            name: "save a setting",
            saved: &[],
            file: start,
            to: "owner@example.net",
            cloudflare: routes,
            app: App::Set("NOTIFY_FROM", "alerts"),
            cli: &["config", "set", "NOTIFY_FROM", "alerts"],
            typed: "",
            // The Settings screen asks before it changes the file; `cmail config set` does not.
            app_only: Some("Change NOTIFY_FROM in "),
            rule: None,
            leaves: Some(("NOTIFY_FROM", "alerts")),
        },
        Case {
            name: "preview setup",
            saved: &[],
            file: without_zone,
            to: "owner@example.net",
            cloudflare: |_| setup::tests::cloudflare("active"),
            app: App::Setup { preview: true },
            cli: &["--no-browser", "setup", "--dry-run"],
            typed: "",
            app_only: None,
            rule: None,
            leaves: None,
        },
        Case {
            name: "run setup on a file that holds the token",
            saved: &[],
            file: without_zone,
            to: "owner@example.net",
            cloudflare: |_| setup::tests::cloudflare("active"),
            app: App::Setup { preview: false },
            cli: &["--no-browser", "setup"],
            typed: "",
            // The Setup screen asks before it starts; `cmail setup` asks only what it needs.
            app_only: Some("Set up example.com with "),
            rule: Some((Rule::Created, "owner@example.net")),
            leaves: Some(("CF_ZONE_ID", ZONE)),
        },
    ]
}

/// The file both programs start from: hello@example.com forwards to owner@example.net.
fn start(saved: &[&str]) -> String {
    let saved =
        if saved.is_empty() { String::new() } else { format!("SAVED_INBOXES=hello@example.com:{}\n", saved.join(",")) };
    format!(
        "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\n\
         CLOUDFLARE_API_TOKEN=synthetic-token\nCF_ZONE_ID={ZONE}\nCF_ACCOUNT_ID={ACCOUNT}\n{saved}"
    )
}

/// [`start`] before setup has found the zone, so a run must save its ID.
fn without_zone(saved: &[&str]) -> String {
    start(saved).replace(&format!("CF_ZONE_ID={ZONE}\n"), "")
}

/// The account has owner, new and work verified; a change of the rule ends at `to`.
fn routes(to: &str) -> HashMap<String, Value> {
    let rules = format!("/zones/{ZONE}/email/routing/rules");
    let verified = |email: &str| json!({"email": email, "verified": "2026-01-01T00:00:00Z"});
    HashMap::from([
        (format!("GET /zones/{ZONE}"), json!({"id": ZONE, "name": "example.com", "account": {"id": ACCOUNT}})),
        (format!("GET {rules}?per_page=50&page=1"), json!([rule("owner@example.net")])),
        (format!("GET {rules}/catch_all"), json!({"enabled": false, "matchers": [{"type": "all"}], "actions": []})),
        (
            format!("GET /accounts/{ACCOUNT}/email/routing/addresses?per_page=50&page=1"),
            json!([verified("owner@example.net"), verified("new@example.net"), verified("work@example.org")]),
        ),
        (format!("PUT {rules}/r1"), rule(to)),
        (format!("GET {rules}/r1"), rule(to)),
    ])
}

/// What one program did: each request with its body, the questions it asked, and the file it left.
struct Run {
    requests: Vec<(String, String)>,
    asked: Vec<String>,
    file: String,
    /// Why the app failed, if it did; `cmail` must exit 0.
    outcome: std::result::Result<(), String>,
}

impl Run {
    fn writes(&self) -> Vec<(String, String)> {
        self.requests.iter().filter(|(request, _)| !request.starts_with("GET ")).cloned().collect()
    }

    fn names(&self) -> Vec<&str> {
        self.requests.iter().map(|(request, _)| request.as_str()).collect()
    }
}

/// Run `run` as a screen runs it, answering yes to each question; the questions it asked.
fn operate<T: Send + 'static>(
    run: impl FnOnce(&Context<'_>) -> Result<T> + Send + 'static,
) -> (Vec<String>, Result<T>) {
    let operation = Operation::start(&Workers::default(), &egui::Context::default(), run);
    let mut asked = Vec::new();
    loop {
        match next(&operation) {
            Message::Ask(question) => {
                let Kind::Confirm(text) = &question.kind else { panic!("the app asked {:?}", question.kind) };
                asked.push(text.clone());
                question.answer(Answer::Yes);
            }
            Message::Done(result, _) => return (asked, result),
        }
    }
}

/// Take `app` as the app takes it, on the file at `path`; the questions it asked, and why it
/// failed if it did.
fn run_app(app: &App, path: &Path) -> (Vec<String>, std::result::Result<(), String>) {
    let path = path.to_path_buf();
    match app.clone() {
        App::Forward(change) => {
            let (asked, result) = operate(move |ctx| addresses::run(ctx, path, change));
            let outcome = match result {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(error)) => Err(format!("the app did not load the addresses again: {}", describe(&error))),
                Err(error) => Err(format!("the app changed nothing: {}", describe(&error))),
            };
            (asked, outcome)
        }
        App::Set(key, value) => {
            let (asked, result) = operate(move |ctx| settings::save(ctx, path, key, value.into()));
            let outcome = match result {
                Ok(saved) if saved.changed() => Ok(()),
                Ok(saved) => Err(format!("the app did not save {key}: {:?}", saved.outcome)),
                Err(error) => Err(format!("the app could not read the settings: {}", describe(&error))),
            };
            (asked, outcome)
        }
        App::Setup { preview } => {
            let request = setup::Request { path, overrides: Overrides::default() };
            if preview {
                let (asked, result) = operate(move |ctx| setup::preview(ctx, request));
                (asked, result.map(drop).map_err(|error| format!("the app made no plan: {}", describe(&error))))
            } else {
                let (asked, result) = operate(move |ctx| setup::run(ctx, request));
                let outcome = match result {
                    Ok(Ran::Finished(_)) => Ok(()),
                    Ok(Ran::Stopped(error, _)) => Err(format!("the app's setup stopped: {}", describe(&error))),
                    Err(error) => Err(format!("the app did not start setup: {}", describe(&error))),
                };
                (asked, outcome)
            }
        }
    }
}

/// The `cmail` binary: CMAIL_BIN, else the repository's debug build. A missing binary, or one
/// older than the source, fails the test rather than skipping it.
fn cmail() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let binary = std::env::var_os("CMAIL_BIN").map_or_else(|| root.join("target/debug/cmail"), PathBuf::from);
    let built = std::fs::metadata(&binary).and_then(|data| data.modified()).unwrap_or_else(|error| {
        panic!(
            "no cmail binary at {} ({error}): run cargo build at the repository root, or set CMAIL_BIN to the binary",
            binary.display()
        )
    });
    let source = newest(&root.join("src"));
    assert!(
        built >= source,
        "{} is older than the source in {}: run cargo build at the repository root, or set CMAIL_BIN to a current binary",
        binary.display(),
        root.join("src").display()
    );
    binary
}

/// When the newest Rust file under `directory` was changed.
fn newest(directory: &Path) -> SystemTime {
    let mut latest = SystemTime::UNIX_EPOCH;
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        let changed = if path.is_dir() {
            newest(&path)
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            std::fs::metadata(&path).and_then(|data| data.modified()).unwrap()
        } else {
            continue;
        };
        latest = latest.max(changed);
    }
    latest
}

/// Run `cmail --config PATH ARGS` at a terminal that types `typed`, against the Cloudflare at
/// `url`, with no exported setting and nothing else to read; its standard output and standard
/// error, after it exited 0.
fn run_cli(path: &Path, url: &str, args: &[&str], typed: &str) -> (String, String) {
    let home = TempDir::new();
    let helper = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/tty_answer.py");
    let output = Command::new("python3")
        .arg(helper)
        .arg(typed)
        .arg(cmail())
        .arg("--config")
        .arg(path)
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &home.0)
        .env("XDG_CONFIG_HOME", home.0.join("config"))
        .env("LANG", "C.UTF-8")
        .env("NO_COLOR", "1")
        .env("CMAIL_CF_API", url)
        .env("CMAIL_DOH_URL", "http://127.0.0.1:9/dns-query")
        .output()
        .expect("python3 runs desktop/tests/tty_answer.py");
    let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "cmail {args:?} failed ({}):\n{stdout}{stderr}", output.status);
    (stdout.into_owned(), stderr.into_owned())
}

/// The questions `cmail` asked in `stderr`, each the text between its `?` mark and its `[y/N]`.
fn questions(stderr: &str) -> Vec<String> {
    let parts: Vec<&str> = stderr.split(" [y/N] ").collect();
    let asked = &parts[..parts.len() - 1];
    let text = |part: &str| {
        let line = part.rsplit('\n').next().unwrap_or_default().trim_start();
        line.strip_prefix("? ").unwrap_or(line).to_string()
    };
    asked.iter().map(|part| text(part)).collect()
}

/// `case` taken by the app, then by `cmail`, each with its own Cloudflare and its own copy of the file.
fn both(case: &Case) -> (Run, Run) {
    let (app_url, _, app_requests) = recording((case.cloudflare)(case.to));
    let app_directory = TempDir::new();
    let app_file = app_directory.config(&(case.file)(case.saved));
    std::env::set_var("CMAIL_CF_API", &app_url);
    let (asked, outcome) = run_app(&case.app, &app_file);
    let app = Run {
        requests: app_requests.lock().unwrap().clone(),
        asked,
        file: std::fs::read_to_string(&app_file).unwrap(),
        outcome,
    };

    let (cli_url, _, cli_requests) = recording((case.cloudflare)(case.to));
    let cli_directory = TempDir::new();
    let cli_file = cli_directory.config(&(case.file)(case.saved));
    let (_, stderr) = run_cli(&cli_file, &cli_url, case.cli, case.typed);
    let cli = Run {
        requests: cli_requests.lock().unwrap().clone(),
        asked: questions(&stderr),
        file: std::fs::read_to_string(&cli_file).unwrap(),
        outcome: Ok(()),
    };
    (app, cli)
}

#[test]
fn the_same_action_sends_the_same_requests_and_leaves_the_same_file() {
    let _environment = environment();
    crate::drop_exported_settings();
    for case in cases() {
        let name = case.name;
        let (app, cli) = both(&case);

        assert_eq!(app.writes(), cli.writes(), "{name}: the app's writes, then cmail's");
        assert_eq!(app.outcome, Ok(()), "{name}");
        let (app_names, cli_names) = (app.names(), cli.names());
        assert!(
            app_names.starts_with(&cli_names),
            "{name}: cmail's requests must start the app's\napp:   {app_names:?}\ncmail: {cli_names:?}"
        );
        let after = &app_names[cli_names.len()..];
        assert!(
            after.iter().all(|request| request.starts_with("GET ")),
            "{name}: after cmail's requests the app only reads again: {after:?}"
        );
        let expected: Vec<(String, Value)> =
            case.rule.map(|(rule, inbox)| (rule.request(), json!([inbox]))).into_iter().collect();
        let sent: Vec<(String, Value)> = app
            .writes()
            .into_iter()
            .map(|(request, body)| {
                (request, serde_json::from_str::<Value>(&body).unwrap()["actions"][0]["value"].clone())
            })
            .collect();
        assert_eq!(sent, expected, "{name}: the writes and where they forward");

        assert_eq!(app.file, cli.file, "{name}: the file the app left, then the one cmail left");
        match case.leaves {
            Some((key, value)) => {
                assert_ne!(app.file, (case.file)(case.saved), "{name}: the file was not changed");
                let file = TempDir::new();
                let left = Config::saved(file.config(&app.file)).unwrap();
                assert_eq!(left.get(key), value, "{name}: {key} in\n{}", app.file);
            }
            None => assert_eq!(app.file, (case.file)(case.saved), "{name}: the file must not change"),
        }

        let asked: Vec<&String> =
            app.asked.iter().filter(|question| !case.app_only.is_some_and(|only| question.starts_with(only))).collect();
        assert_eq!(asked.len() + usize::from(case.app_only.is_some()), app.asked.len(), "{name}: {:?}", app.asked);
        assert_eq!(asked, cli.asked.iter().collect::<Vec<_>>(), "{name}: the app's questions, then cmail's");
    }
}

#[test]
fn an_inbox_cmail_saves_shows_in_the_app_when_it_loads_again() {
    let _environment = environment();
    crate::drop_exported_settings();
    let (url, requests, _) = recording(routes("owner@example.net"));
    std::env::set_var("CMAIL_CF_API", &url);
    let directory = TempDir::new();
    let path = directory.config(&start(&[]));
    let saved = |path: &Path| {
        let listing = list::load(&Context::new(&Silent), path.to_path_buf()).unwrap();
        let hello = listing.addresses.iter().find(|forwarding| forwarding.address == "hello@example.com");
        hello.expect("hello@example.com is listed").saved.clone()
    };
    assert_eq!(saved(&path), Vec::<String>::new(), "nothing is saved before cmail saves it");

    run_cli(&path, &url, &["forward", "hello@example.com", "--save", "work@example.org"], "");

    // The routes did not change, so the inbox can only have come through the file.
    assert_eq!(saved(&path), ["owner@example.net", "work@example.org"], "the inboxes saved for hello@example.com");
    let requests = requests.lock().unwrap();
    assert!(requests.iter().all(|request| request.starts_with("GET ")), "{requests:?}");
}

#[test]
fn a_setting_and_an_inbox_the_app_saves_show_in_cmail_when_it_reads_again() {
    let _environment = environment();
    crate::drop_exported_settings();
    let (url, _, _) = recording(routes("owner@example.net"));
    std::env::set_var("CMAIL_CF_API", &url);
    let directory = TempDir::new();
    let path = directory.config(&start(&[]));
    let shown = |key: &str| {
        let (output, _) = run_cli(&path, &url, &["--format", "json", "config", "show"], "");
        let shown: Value = serde_json::from_str(&output).unwrap_or_else(|error| panic!("{error}: {output}"));
        shown["data"]["settings"][key].as_str().unwrap_or_else(|| panic!("no {key} in {shown}")).to_string()
    };
    assert_eq!(shown("NOTIFY_FROM"), "");
    assert_eq!(shown("SAVED_INBOXES"), "");

    run_app(&App::Set("NOTIFY_FROM", "alerts"), &path).1.unwrap();
    assert_eq!(shown("NOTIFY_FROM"), "alerts");

    run_app(&forward(Action::Save("work@example.org".into())), &path).1.unwrap();
    assert_eq!(shown("SAVED_INBOXES"), "hello@example.com:owner@example.net,work@example.org");
}
