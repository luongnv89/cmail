//! The app and `cmail` do the same thing (#90).
//!
//! Each case takes one action through the app's own path, in this process as its screens run it,
//! and through the real `cmail` binary at a terminal. Each program gets its own loopback Cloudflare
//! with the same routes and its own copy of the same file. Both must then have sent the same writes,
//! with the same bodies and in the same order, and must leave the same file. The refresh tests
//! share one file between the two: a change one makes shows in the other when it reads again.
//!
//! An app task that adds an action adds its case to [`cases`]. The Sending screen's actions leave the
//! file as it was and write other bodies than a rule, so they have their own [`sending_cases`]. Moving the files to
//! `domains.json` is about a whole directory, so it has a test of its own.
//!
//! Needs `cmail` built: `cargo build` at the repository root, or `CMAIL_BIN` set to the binary.

use crate::addresses::{self, Change};
use crate::migrate;
use crate::runner::tests::{next, recording, rule, serving, Reply, ACCOUNT, ZONE};
use crate::runner::{describe, Answer, Kind, Message, Operation, Workers};
use crate::sending;
use crate::settings;
use crate::setup::{self, Ran};
use crate::site::tests::site;
use crate::tests::{environment, TempDir};
use cmail::config::{Config, Overrides};
use cmail::context::Context;
use cmail::error::Result;
use cmail::sending::Dmarc;
use eframe::egui;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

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
    /// The file both programs start from.
    file: fn() -> String,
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

fn forward(inbox: &str) -> App {
    App::Forward(Change { domain: "example.com".into(), address: "hello@example.com".into(), inbox: inbox.into() })
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "change to a typed inbox",
            file: start,
            to: "new@example.net",
            cloudflare: routes,
            app: forward("new@example.net"),
            cli: &["forward", "hello@example.com", "--destination", "new@example.net"],
            typed: "y\n",
            app_only: None,
            rule: Some((Rule::Changed, "new@example.net")),
            leaves: Some(("DEST_EMAIL", "new@example.net")),
        },
        Case {
            name: "save a setting",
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
fn start() -> String {
    format!(
        "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\n\
         CLOUDFLARE_API_TOKEN=synthetic-token\nCF_ZONE_ID={ZONE}\nCF_ACCOUNT_ID={ACCOUNT}\n"
    )
}

/// [`start`] before setup has found the zone, so a run must save its ID.
fn without_zone() -> String {
    start().replace(&format!("CF_ZONE_ID={ZONE}\n"), "")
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
            let (asked, result) = operate(move |ctx| addresses::run(ctx, &path.into(), change));
            let outcome = match result {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(error)) => Err(format!("the app did not load the addresses again: {}", describe(&error))),
                Err(error) => Err(format!("the app changed nothing: {}", describe(&error))),
            };
            (asked, outcome)
        }
        App::Set(key, value) => {
            let (asked, result) = operate(move |ctx| settings::save(ctx, site(path), key, value.into()));
            let outcome = match result {
                Ok(saved) if saved.changed() => Ok(()),
                Ok(saved) => Err(format!("the app did not save {key}: {:?}", saved.outcome)),
                Err(error) => Err(format!("the app could not read the settings: {}", describe(&error))),
            };
            (asked, outcome)
        }
        App::Setup { preview } => {
            let request = setup::Request { site: site(path), overrides: Overrides::default(), may_start: false };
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

/// Run `cmail --config PATH ARGS` as [`at_terminal`] does; its standard output and standard error, after it exited 0.
fn run_cli(path: &Path, url: &str, args: &[&str], typed: &str) -> (String, String) {
    let args = [&["--config", path.to_str().unwrap()], args].concat();
    let (code, stdout, stderr) = at_terminal(&TempDir::new(), url, &args, typed);
    assert_eq!(code, Some(0), "cmail {args:?} failed:\n{stdout}{stderr}");
    (stdout, stderr)
}

/// Run `cmail ARGS` at a terminal that types `typed`, against the Cloudflare at `url`, with no exported setting and
/// its default files in `home`; its exit code, standard output and standard error.
fn at_terminal(home: &TempDir, url: &str, args: &[&str], typed: &str) -> (Option<i32>, String, String) {
    let helper = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/tty_answer.py");
    let output = Command::new("python3")
        .arg(helper)
        .arg(typed)
        .arg(cmail())
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &home.0)
        .env("XDG_CONFIG_HOME", &home.0)
        .env("LANG", "C.UTF-8")
        .env("NO_COLOR", "1")
        .env("CMAIL_CF_API", url)
        .env("CMAIL_DOH_URL", format!("{url}/dns-query"))
        .output()
        .expect("python3 runs desktop/tests/tty_answer.py");
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (output.status.code(), text(&output.stdout), text(&output.stderr))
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
    let app_file = app_directory.config(&(case.file)());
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
    let cli_file = cli_directory.config(&(case.file)());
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
                assert_ne!(app.file, (case.file)(), "{name}: the file was not changed");
                let file = TempDir::new();
                let left = Config::saved(file.config(&app.file)).unwrap();
                assert_eq!(left.get(key), value, "{name}: {key} in\n{}", app.file);
            }
            None => assert_eq!(app.file, (case.file)(), "{name}: the file must not change"),
        }

        let asked: Vec<&String> =
            app.asked.iter().filter(|question| !case.app_only.is_some_and(|only| question.starts_with(only))).collect();
        assert_eq!(asked.len() + usize::from(case.app_only.is_some()), app.asked.len(), "{name}: {:?}", app.asked);
        assert_eq!(asked, cli.asked.iter().collect::<Vec<_>>(), "{name}: the app's questions, then cmail's");
    }
}

/// A change on a domain with a file of its own: the app, started on the default file, writes what `cmail`
/// writes with the domain's file, and leaves the default file alone.
#[test]
fn a_change_on_another_domain_uses_the_file_and_the_zone_of_that_domain() {
    let _environment = environment();
    crate::drop_exported_settings();
    let other = "c".repeat(32);
    let on_other = |text: String| text.replace(ZONE, &other).replace("example.com", "example.org");
    let cloudflare = || -> HashMap<String, Value> {
        let second = routes("new@example.net").into_iter().filter(|(request, _)| request.contains("/zones/"));
        let second = second
            .map(|(request, answer)| (on_other(request), serde_json::from_str(&on_other(answer.to_string())).unwrap()));
        routes("owner@example.net").into_iter().chain(second).collect()
    };
    // The default file, and the file of example.org beside it.
    let files = || {
        use std::os::unix::fs::PermissionsExt;
        let directory = TempDir::new();
        let default = directory.config(&start());
        let own = directory.0.join("domains/example.org.env");
        std::fs::create_dir(directory.0.join("domains")).unwrap();
        std::fs::write(&own, on_other(start())).unwrap();
        std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o600)).unwrap();
        (directory, default, own)
    };
    let writes = |requests: &[(String, String)]| -> Vec<(String, String)> {
        requests.iter().filter(|(request, _)| !request.starts_with("GET ")).cloned().collect()
    };
    let change =
        Change { domain: "example.org".into(), address: "hello@example.org".into(), inbox: "new@example.net".into() };
    let (url, _, app_requests) = recording(cloudflare());
    std::env::set_var("CMAIL_CF_API", &url);
    let (_app_directory, default, app_own) = files();
    let path = default.clone();
    let (_, result) = operate(move |ctx| addresses::run(ctx, &path.into(), change));
    let listing = match result {
        Ok(Ok(listing)) => listing,
        Ok(Err(error)) | Err(error) => panic!("{}", describe(&error)),
    };
    assert_eq!(listing.domain, "example.org", "the domain that was changed is read again");
    let read = |zone: &str| {
        let requests = app_requests.lock().unwrap();
        let rules = format!("/zones/{zone}/email/routing/rules");
        requests.iter().filter(|(request, _)| request.contains(&rules)).count()
    };
    assert!(read(&other) > 0 && read(ZONE) == 0, "and no other one");
    assert_eq!(std::fs::read_to_string(&default).unwrap(), start(), "the default file");

    let (url, _, cli_requests) = recording(cloudflare());
    let (_cli_directory, _, cli_own) = files();
    run_cli(&cli_own, &url, &["forward", "hello@example.org", "--destination", "new@example.net"], "y\n");
    let sent = writes(&app_requests.lock().unwrap());
    assert_eq!(sent, writes(&cli_requests.lock().unwrap()), "the app's writes, then cmail's");
    assert!(sent.len() == 1 && sent[0].0.contains(&other), "{sent:?}");
    let left = |path: &Path| std::fs::read_to_string(path).unwrap();
    assert_eq!(left(&app_own), left(&cli_own), "the file the app left, then the one cmail left");
    assert_ne!(left(&app_own), on_other(start()), "the file was not changed");
}

#[test]
fn a_setting_the_app_saves_shows_in_cmail_when_it_reads_again() {
    let _environment = environment();
    crate::drop_exported_settings();
    let (url, _, _) = recording(routes("owner@example.net"));
    std::env::set_var("CMAIL_CF_API", &url);
    let directory = TempDir::new();
    let path = directory.config(&start());
    let shown = |key: &str| {
        let (output, _) = run_cli(&path, &url, &["--format", "json", "config", "show"], "");
        let shown: Value = serde_json::from_str(&output).unwrap_or_else(|error| panic!("{error}: {output}"));
        shown["data"]["settings"][key].as_str().unwrap_or_else(|| panic!("no {key} in {shown}")).to_string()
    };
    assert_eq!(shown("NOTIFY_FROM"), "");

    run_app(&App::Set("NOTIFY_FROM", "alerts"), &path).1.unwrap();
    assert_eq!(shown("NOTIFY_FROM"), "alerts");
}

/// Everything in the directory of the default files, with a backup under a name without its time.
fn left_by(home: &TempDir) -> BTreeMap<String, (u32, String)> {
    let time = "backup-YYYYMMDD-HHMMSS".len();
    let named = |name: String| if name.starts_with("backup-") { format!("backup{}", &name[time..]) } else { name };
    migrate::tests::tree(&home.0.join("cmail")).into_iter().map(|(name, data)| (named(name), data)).collect()
}

/// The banner's button and `cmail config migrate` (#278): the same plan, the same questions, and then the same files
/// with the same modes, the backup included. Neither asks Cloudflare.
#[test]
fn the_app_moves_the_files_as_cmail_config_migrate_does() {
    let _environment = environment();
    crate::drop_exported_settings();
    let mut mixed = migrate::tests::files();
    mixed[1].1 += "GDDY_PAT=token-pat\nGDDY_ENV=ote\nREGISTRAR=godaddy\n";
    mixed[2].1 += "CLOUDFLARE_API_TOKEN__SPARE=token-spare\n";
    mixed.push(("domains/example.com.env", mixed[0].1.replace("alerts", "unused"))); // the default file goes first
    let only_own = migrate::tests::files().split_off(1);
    let (yes, no) = (Answer::Yes, Answer::No);
    let cases = [
        ("several domains", migrate::tests::files(), vec![yes.clone()], "y\n"),
        ("every kind of token", mixed, vec![yes.clone()], "y\n"),
        ("one domain", migrate::tests::files()[..1].to_vec(), vec![yes.clone()], "y\n"),
        ("a default domain chosen", migrate::tests::without_default(), vec![Answer::Pick(1), yes.clone()], "2\ny\n"),
        ("no default domain", only_own, vec![Answer::Pick(2), yes], "3\ny\n"),
        ("no", migrate::tests::files(), vec![no.clone()], "n\n"),
        ("no after a choice", migrate::tests::without_default(), vec![Answer::Pick(0), no], "1\nn\n"),
    ];
    for (name, files, answers, typed) in cases {
        let (url, _, requests) = recording(HashMap::new());
        std::env::set_var("CMAIL_CF_API", &url);
        let (app, cli) = (TempDir::new(), TempDir::new());
        let env = migrate::tests::write(&app, &files);
        migrate::tests::write(&cli, &files);
        let before = left_by(&app);
        assert_eq!(before, left_by(&cli));

        std::env::set_var("XDG_CONFIG_HOME", &app.0); // put back when the test ends
        assert_eq!(cmail::config::default_path(), env, "never the real one");
        let (mut offer, mut dialog, mut shown) = (migrate::Offer::default(), crate::Dialogs::new(), Vec::new());
        let changes = answers.last() == Some(&Answer::Yes);
        let mut answers = answers.into_iter();
        offer.start(&Workers::default(), &egui::Context::default());
        let deadline = Instant::now() + Duration::from_secs(10);
        while offer.busy() {
            assert!(Instant::now() < deadline, "{name}: the app never ended");
            offer.finished(&mut dialog);
            let Some((question, _)) = dialog.pop_front() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            let (Kind::Confirm(text) | Kind::Choose { question: text, .. }) = &question.kind else {
                panic!("{name}: the app asked {:?}", question.kind)
            };
            shown.push((question.shown.join("\n\n"), text.clone()));
            question.answer(answers.next().unwrap_or_else(|| panic!("{name}: one question too many")));
        }
        assert_eq!(answers.next(), None, "{name}: a question too few");

        let (code, stdout, stderr) = at_terminal(&cli, &url, &["config", "migrate"], typed);
        assert_eq!(code, Some(if changes { 0 } else { 1 }), "{name}: {stdout}{stderr}");
        assert_eq!(left_by(&app), left_by(&cli), "{name}: the files the app left, then those cmail left");
        assert_eq!(left_by(&app) != before, changes, "{name}");
        let printed = (stdout + &stderr).replace(&cli.0.display().to_string(), "HOME");
        for (index, (plan, question)) in shown.iter().enumerate() {
            let plan = plan.replace(&app.0.display().to_string(), "HOME");
            // Only the app says again what was chosen before.
            let plan = if index == 0 { plan.as_str() } else { plan.rsplit_once("\n\n").unwrap().0 };
            assert!(plan.contains("Steps:") && printed.contains(plan), "{name}: {plan}\nin\n{printed}");
            assert!(printed.contains(question), "{name}: {question}\nin\n{printed}");
        }
        assert_eq!(*requests.lock().unwrap(), Vec::new(), "{name}: neither asks Cloudflare");
    }
}

/// What the Sending screen does, as it starts it (#94).
#[derive(Clone)]
enum Sends {
    /// Enable sending with this DMARC choice.
    Enable(Dmarc),
    /// Send this test message.
    Notify(sending::Message),
}

struct SendCase {
    name: &'static str,
    app: Sends,
    /// The app's answers to its questions, in order, as typed at `cmail`'s terminal in `typed`.
    answers: &'static [bool],
    /// `cmail` arguments after `--config FILE`.
    cli: Vec<String>,
    typed: &'static str,
    /// What public DNS answers for _dmarc.example.com, in turn.
    dmarc: fn() -> Vec<Reply>,
    /// Email Sending lists example.com from the start.
    onboarded: bool,
    /// Each write and its body.
    writes: Vec<(String, Value)>,
}

fn sending_cases() -> Vec<SendCase> {
    let enable = |dmarc: &str| ["sending", "enable", "--dmarc", dmarc].map(String::from).to_vec();
    let onboard = || vec![(format!("POST {}", sending::tests::subdomains()), json!({"name": "example.com"}))];
    let message = sending::Message { from: "hello".into(), ..sending::Message::default() };
    vec![
        SendCase {
            name: "enable, auto, no _dmarc record, no other service sends as the domain",
            app: Sends::Enable(Dmarc::Auto),
            answers: &[false, true],
            cli: enable("auto"),
            typed: "n\ny\n",
            dmarc: || vec![sending::tests::missing()],
            onboarded: false,
            writes: onboard(),
        },
        SendCase {
            name: "enable, auto, with a _dmarc record",
            app: Sends::Enable(Dmarc::Auto),
            answers: &[true],
            cli: enable("auto"),
            typed: "y\n",
            dmarc: || vec![sending::tests::present()],
            onboarded: false,
            writes: onboard(),
        },
        SendCase {
            name: "enable, none, with a _dmarc record",
            app: Sends::Enable(Dmarc::Monitor),
            answers: &[true],
            cli: enable("none"),
            typed: "y\n",
            dmarc: || vec![sending::tests::present()],
            onboarded: false,
            writes: onboard(),
        },
        SendCase {
            name: "enable, reject, no _dmarc record",
            app: Sends::Enable(Dmarc::Reject),
            answers: &[true],
            cli: enable("reject"),
            typed: "y\n",
            dmarc: || vec![sending::tests::missing()],
            onboarded: false,
            writes: onboard(),
        },
        SendCase {
            name: "send a test message, as the copied cron command does",
            app: Sends::Notify(message.clone()),
            answers: &[],
            cli: message.args(),
            typed: "",
            dmarc: || vec![sending::tests::missing()],
            onboarded: true,
            writes: vec![(
                format!("POST /accounts/{ACCOUNT}/email/sending/send"),
                json!({"from": "hello@example.com", "to": ["owner@example.net"], "subject": "cmail test", "text": "it works"}),
            )],
        },
    ]
}

/// Run `run` as a screen runs it, answering its questions with `answers` in turn; the questions
/// it asked.
fn answering<T: Send + 'static>(
    answers: &[bool],
    run: impl FnOnce(&Context<'_>) -> Result<T> + Send + 'static,
) -> (Vec<String>, Result<T>) {
    let operation = Operation::start(&Workers::default(), &egui::Context::default(), run);
    let (mut asked, mut answers) = (Vec::new(), answers.iter());
    loop {
        match next(&operation) {
            Message::Ask(question) => {
                let Kind::Confirm(text) = &question.kind else { panic!("the app asked {:?}", question.kind) };
                asked.push(text.clone());
                let yes = *answers.next().unwrap_or_else(|| panic!("no answer for {text}"));
                question.answer(if yes { Answer::Yes } else { Answer::No });
            }
            Message::Done(result, _) => return (asked, result),
        }
    }
}

/// `case` taken by the app, then by `cmail`, each with its own Cloudflare, public DNS and copy of
/// the file.
fn both_send(case: &SendCase) -> (Run, Run) {
    let start = sending::tests::file(true);
    let (app_url, _, app_requests) = serving(sending::tests::routes((case.dmarc)(), case.onboarded));
    let app_directory = TempDir::new();
    let app_file = app_directory.config(&start);
    std::env::set_var("CMAIL_CF_API", &app_url);
    std::env::set_var("CMAIL_DOH_URL", format!("{app_url}/dns-query"));
    let path = app_file.clone();
    let (asked, outcome) = match case.app.clone() {
        Sends::Enable(dmarc) => {
            let (asked, result) = answering(case.answers, move |ctx| sending::enable(ctx, &site(path), dmarc));
            let outcome = match result {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(error)) => Err(format!("the app did not read the plan again: {}", describe(&error))),
                Err(error) => Err(format!("the app enabled nothing: {}", describe(&error))),
            };
            (asked, outcome)
        }
        Sends::Notify(message) => {
            let (asked, result) = answering(case.answers, move |ctx| sending::notify(ctx, &site(path), message));
            (asked, result.map(|_| ()).map_err(|error| format!("the app sent nothing: {}", describe(&error))))
        }
    };
    // Each program names its own copy of the file in a question; that is the only difference allowed.
    let named = |asked: Vec<String>, path: &Path| -> Vec<String> {
        asked.iter().map(|question| question.replace(&crate::site::program(path), "cmail --config FILE")).collect()
    };
    let app = Run {
        requests: app_requests.lock().unwrap().clone(),
        asked: named(asked, &app_file),
        file: std::fs::read_to_string(&app_file).unwrap(),
        outcome,
    };

    let (cli_url, _, cli_requests) = serving(sending::tests::routes((case.dmarc)(), case.onboarded));
    let cli_directory = TempDir::new();
    let cli_file = cli_directory.config(&start);
    let args: Vec<&str> = case.cli.iter().map(String::as_str).collect();
    let (_, stderr) = run_cli(&cli_file, &cli_url, &args, case.typed);
    let cli = Run {
        requests: cli_requests.lock().unwrap().clone(),
        asked: named(questions(&stderr), &cli_file),
        file: std::fs::read_to_string(&cli_file).unwrap(),
        outcome: Ok(()),
    };
    (app, cli)
}

#[test]
fn enabling_sending_and_a_test_message_send_what_cmail_sends() {
    let _environment = environment();
    crate::drop_exported_settings();
    for case in sending_cases() {
        let name = case.name;
        let (app, cli) = both_send(&case);

        assert_eq!(app.outcome, Ok(()), "{name}");
        assert_eq!(app.writes(), cli.writes(), "{name}: the app's writes, then cmail's");
        let sent: Vec<(String, Value)> =
            app.writes().into_iter().map(|(request, body)| (request, serde_json::from_str(&body).unwrap())).collect();
        assert_eq!(sent, case.writes, "{name}: the writes and their bodies");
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
        assert_eq!(app.asked, cli.asked, "{name}: the app's questions, then cmail's");
        assert_eq!(app.asked.len(), case.answers.len(), "{name}: {:?}", app.asked);
        assert_eq!(app.file, cli.file, "{name}: the file the app left, then the one cmail left");
        assert_eq!(app.file, sending::tests::file(true), "{name}: neither changes the file");
    }
}

#[test]
fn the_dmarc_choices_are_the_ones_cmail_sending_enable_offers() {
    let output = Command::new(cmail()).args(["sending", "enable", "--help"]).env("NO_COLOR", "1").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    // The help wraps its lines; the words count, not where they break.
    let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let help = words(&String::from_utf8_lossy(&output.stdout));
    for choice in &sending::CHOICES {
        let offered = words(&format!("- {}: {}", choice.name, choice.does));
        assert!(help.contains(&offered), "{offered} in\n{help}");
    }
    assert!(help.contains("[default: auto]"), "{help}");
    assert_eq!(sending::CHOICES[0].name, "auto", "the app starts on cmail's default");
}
