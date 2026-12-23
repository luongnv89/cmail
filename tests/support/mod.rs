//! Offline helpers for tests that drive core commands in this process: scripted answers instead
//! of a terminal, and a loopback Cloudflare API instead of the network.

use cmail::config::{is_secret, parse, value_of, with_settings, Source, KEYS};
use cmail::error::{Input, Step, Words};
use cmail::prompt::{Progress, Prompts, Wait, Waited};
use cmail::store::{Record, Store};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[derive(Debug)]
pub enum Answer {
    Yes,
    No,
    /// An index from 0.
    Pick(usize),
    Typed(&'static str),
}

/// Answers in order and records everything the command said. With no answers left, every
/// question gets "no answer", as when a terminal's input ends.
pub struct Scripted {
    answers: RefCell<VecDeque<Answer>>,
    transcript: RefCell<Vec<String>>,
    /// The user stops the command once it has said this entry.
    stop_after: Option<String>,
    /// What happens just before an answer to the question that starts like this.
    before: Option<(String, Box<dyn Fn()>)>,
}

impl Scripted {
    pub fn new(answers: impl IntoIterator<Item = Answer>) -> Scripted {
        Scripted {
            answers: RefCell::new(answers.into_iter().collect()),
            transcript: RefCell::default(),
            stop_after: None,
            before: None,
        }
    }

    /// Do this while a question that starts with `entry` is open, such as `ask: domain`.
    pub fn before(self, entry: &str, action: impl Fn() + 'static) -> Scripted {
        Scripted { before: Some((entry.into(), Box::new(action))), ..self }
    }

    /// The user asks to stop as soon as the command has said `entry`, such as `step: Configuration`.
    pub fn stop_after(self, entry: &str) -> Scripted {
        Scripted { stop_after: Some(entry.into()), ..self }
    }

    /// What was asked and reported, one entry per call; every answer must have been used.
    pub fn transcript(self) -> Vec<String> {
        assert!(self.answers.borrow().is_empty(), "unused answers: {:?}", self.answers.borrow());
        self.transcript.into_inner()
    }

    fn say(&self, entry: String) {
        self.transcript.borrow_mut().push(entry);
    }

    fn next(&self, entry: String) -> Option<Answer> {
        if let Some((_, action)) = self.before.as_ref().filter(|(question, _)| entry.starts_with(question)) {
            action();
        }
        self.say(entry);
        self.answers.borrow_mut().pop_front()
    }
}

/// How the tests name what a reported line tells the user to do: as the command line does with
/// `cmail`. This mirrors `src/wording.rs`, which the integration tests cannot reach; the binary's
/// unit tests check the two wordings agree.
pub struct Commands;

impl Words for Commands {
    fn step(&self, step: &Step) -> String {
        match step {
            Step::Setup => "cmail setup".into(),
            Step::AnswerSetup => "cmail setup in an interactive terminal".into(),
            Step::EnableSending => "cmail sending enable".into(),
            Step::AnswerSending => "cmail sending enable in an interactive terminal".into(),
            Step::StartSending => "cmail sending enable in a terminal".into(),
            Step::Settings => "cmail config".into(),
            Step::CreateSettings => "cmail config init".into(),
            Step::Set(key) if is_secret(key) => format!("cmail config set {key} --stdin"),
            Step::Set(key) => {
                format!("cmail config set {key} {}", if *key == "DEST_EMAIL" { "EMAIL" } else { "VALUE" })
            }
            Step::SetValue(key, _) if is_secret(key) => format!("cmail config set {key} --stdin"),
            Step::SetValue(key, value) => format!("cmail config set {key} {value}"),
            Step::Forward(rerun) => rerun.command("cmail"),
            Step::ForwardEach => "cmail forward".into(),
            Step::VerifyInbox => "cmail forward or cmail setup".into(),
            Step::Migrate => "cmail config migrate".into(),
            Step::DefaultDomain => "run cmail domains default DOMAIN".into(),
            Step::Give(Input::Domain) => "pass --domain for another domain".into(),
            Step::Give(Input::Message) => "pass MESSAGE or pipe text to --stdin".into(),
            Step::Give(Input::Recipient) => "pass --to EMAIL".into(),
            Step::Give(Input::Sender) => "pass --from LOCAL".into(),
            Step::Give(input) => format!("pass {}", self.input(*input)),
        }
    }

    fn input(&self, input: Input) -> String {
        match input {
            Input::Address => "ADDRESS",
            Input::Domain => "--domain",
            Input::DomainAndToken => "a domain (DOMAIN or --domain) and CLOUDFLARE_API_TOKEN",
            Input::Destination => "--destination",
            Input::SavedInbox => "--save",
            Input::Message => "MESSAGE",
            Input::Subject => "--subject",
            Input::Recipient => "--to",
            Input::Sender => "--from",
        }
        .into()
    }
}

impl Prompts for Scripted {
    fn confirm(&self, question: &str) -> bool {
        match self.next(format!("confirm: {question}")) {
            Some(Answer::Yes) => true,
            Some(Answer::No) | None => false,
            Some(other) => panic!("{other:?} does not answer a confirm: {question}"),
        }
    }

    fn type_phrase(&self, question: &str, phrase: &str) -> Option<String> {
        typed(self.next(format!("type {phrase}: {question}")))
    }

    fn choose(&self, question: &str, options: &[String]) -> Option<usize> {
        match self.next(format!("choose: {question} [{}]", options.join(" | "))) {
            Some(Answer::Pick(index)) => Some(index),
            None => None,
            Some(other) => panic!("{other:?} does not answer a choice: {question}"),
        }
    }

    fn ask(&self, question: &str, secret: bool) -> Option<String> {
        typed(self.next(format!("{}: {question}", if secret { "ask secret" } else { "ask" })))
    }

    fn pause(&self) -> bool {
        matches!(self.next("pause".into()), Some(Answer::Yes))
    }

    fn wait(&self, wait: &Wait<'_>) -> Waited {
        self.say(format!("wait: {} {}s", wait.label, wait.seconds));
        Waited::Elapsed
    }

    fn open_link(&self, url: &str) {
        self.say(format!("open: {url}"));
    }

    fn cancelled(&self) -> bool {
        self.stop_after.as_ref().is_some_and(|entry| self.transcript.borrow().contains(entry))
    }

    fn progress(&self, event: Progress<'_>) {
        self.say(match event {
            Progress::Step { title, .. } => format!("step: {title}"),
            Progress::Info(text) => format!("info: {text}"),
            Progress::Done(text) => format!("done: {text}"),
            Progress::Note(problem) => format!("note: {}", problem.sentence(&Commands)),
            Progress::Waiting(text) => format!("waiting: {text}"),
            Progress::Warn(problem) => format!("warn: {}", problem.sentence(&Commands)),
            Progress::Text(text) => format!("text: {text}"),
            Progress::Result(problem) => format!("result: {}", problem.sentence(&Commands)),
        });
    }
}

fn typed(answer: Option<Answer>) -> Option<String> {
    match answer {
        Some(Answer::Typed(text)) => Some(text.to_string()),
        None => None,
        Some(other) => panic!("{other:?} is not typed text"),
    }
}

/// What each request is answered with, in order; the last answer repeats.
type Routes = HashMap<String, VecDeque<Value>>;

/// The environment is process-wide and tests run in threads, so one fixture exists at a time.
static ENVIRONMENT: Mutex<()> = Mutex::new(());

/// Where a fixture keeps the configuration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Layout {
    /// One file with everything.
    File,
    /// Tokens in `.env` and settings in `domains.json`, which has another domain too.
    Split,
}

pub const LAYOUTS: [Layout; 2] = [Layout::File, Layout::Split];

/// The other domain of the split layout, which no run may change.
const OTHER: &str = r#"{"destination":"other@example.net","addresses":["hello"],"note":"kept"}"#;

/// A private configuration file and a loopback API. While it lives, no configuration comes from
/// the developer's environment and no request can leave this machine.
pub struct Fixture {
    directory: tempfile::TempDir,
    /// The domain that the configuration is for, in the split layout.
    domain: Option<String>,
    routes: Arc<Mutex<Routes>>,
    requests: Arc<Mutex<Vec<(String, Value)>>>,
    /// The token that each request carried, in the same order; empty without one.
    tokens: Arc<Mutex<Vec<String>>>,
    _environment: MutexGuard<'static, ()>,
}

impl Fixture {
    /// A single file with this content.
    pub fn new(config: &str) -> Fixture {
        let fixture = Fixture::empty();
        fixture.write("config.env", config.as_bytes());
        fixture
    }

    /// A directory with only these files, by name.
    pub fn of_files(files: &[(&str, &str)]) -> Fixture {
        let fixture = Fixture::empty();
        files.iter().for_each(|(name, body)| fixture.write(name, body.as_bytes()));
        fixture
    }

    /// The path of the file that is `.env` in the split layout.
    pub fn env_path(&self) -> PathBuf {
        self.directory.path().join(".env")
    }

    /// The same settings in either layout. In the split layout `config` must have a DOMAIN, and DRY_RUN is
    /// exported, because no file has it there.
    pub fn with(layout: Layout, config: &str) -> Fixture {
        if layout == Layout::File {
            return Fixture::new(config);
        }
        let mut fixture = Fixture::empty();
        let saved = parse(config.as_bytes()).unwrap();
        let (tokens, settings): (Vec<_>, Vec<_>) = saved.into_iter().partition(|(key, _)| is_secret(key));
        let mut record = Record::default();
        for (key, value) in settings.iter().filter(|(key, _)| key != "DOMAIN") {
            if !record.set(key, value) {
                std::env::set_var(key, value); // the next fixture removes it
            }
        }
        let domain = value_of(&settings, "DOMAIN").to_string();
        let other = format!(r#"{{"version": 1, "domains": {{"other.example": {OTHER}}}}}"#);
        let mut store = Store::parse(other.as_bytes()).unwrap();
        store.put(&domain, &record).unwrap();
        fixture.write("domains.json", &store.body().unwrap());
        let tokens: String = tokens.iter().map(|(key, token)| format!("{key}={token}\n")).collect();
        fixture.write(".env", tokens.as_bytes());
        fixture.domain = Some(domain);
        fixture
    }

    /// The environment and the API, without a file.
    fn empty() -> Fixture {
        let environment = ENVIRONMENT.lock().unwrap_or_else(PoisonError::into_inner);
        for key in KEYS {
            std::env::remove_var(key);
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::env::set_var("CMAIL_CF_API", &url);
        std::env::set_var("CMAIL_DOH_URL", format!("{url}/dns-query"));
        let (routes, requests, tokens) = (Arc::default(), Arc::default(), Arc::default());
        let fixture = Fixture {
            directory: tempfile::tempdir().unwrap(),
            domain: None,
            routes: Arc::clone(&routes),
            requests: Arc::clone(&requests),
            tokens: Arc::clone(&tokens),
            _environment: environment,
        };
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                answer(stream.unwrap(), &routes, &requests, &tokens);
            }
        });
        fixture
    }

    fn write(&self, name: &str, body: &[u8]) {
        write_private(&self.directory.path().join(name), body);
    }

    /// The path of the single file.
    pub fn config_path(&self) -> PathBuf {
        self.directory.path().join("config.env")
    }

    /// What a run is given to use this configuration.
    pub fn source(&self) -> Source {
        match &self.domain {
            None => self.config_path().into(),
            Some(domain) => Source { path: self.directory.path().join(".env"), domain: Some(domain.clone()) },
        }
    }

    /// The content of the single file.
    pub fn config(&self) -> String {
        std::fs::read_to_string(self.config_path()).unwrap()
    }

    /// Every file and its content, to compare.
    pub fn files(&self) -> BTreeMap<String, String> {
        let entries = std::fs::read_dir(self.directory.path()).unwrap().map(|entry| entry.unwrap());
        entries
            .map(|entry| (entry.file_name().into_string().unwrap(), std::fs::read_to_string(entry.path()).unwrap()))
            .collect()
    }

    /// The saved value of `key`, empty when there is none. In the split layout it must be in the file it
    /// belongs in, and the other domain must be as it was.
    pub fn saved(&self, key: &str) -> String {
        let files = self.files();
        let Some(domain) = &self.domain else {
            return value_of(&parse(files["config.env"].as_bytes()).unwrap(), key).into();
        };
        let json: Value = serde_json::from_str(&files["domains.json"]).unwrap();
        assert_eq!(json["domains"]["other.example"], serde_json::from_str::<Value>(OTHER).unwrap());
        assert_eq!(files.len(), 2, "{files:?}");
        let tokens = parse(files[".env"].as_bytes()).unwrap();
        assert!(tokens.iter().all(|(key, _)| is_secret(key)), "a setting in .env");
        if is_secret(key) {
            return value_of(&tokens, key).into();
        }
        let store = Store::parse(files["domains.json"].as_bytes()).unwrap();
        let record = store.record(domain).unwrap().unwrap();
        let value = record.settings().find(|(name, _)| *name == key).map(|(_, value)| value);
        value.unwrap_or_default()
    }

    /// Save a setting that is not a token as another program would that holds the lock.
    pub fn save_as_another_program(&self, key: &str, value: &str) {
        let Some(domain) = &self.domain else {
            return self.write("config.env", &with_settings(self.config().as_bytes(), &[(key, value)]));
        };
        let mut store = Store::parse(self.files()["domains.json"].as_bytes()).unwrap();
        let mut record = store.record(domain).unwrap().unwrap();
        assert!(record.set(key, value), "{key}");
        store.put(domain, &record).unwrap();
        self.write("domains.json", &store.body().unwrap());
    }

    /// Answer `METHOD /path` with `result`; a request without a route gets HTTP 500.
    pub fn route(&self, request: &str, result: Value) {
        self.route_each(request, [result]);
    }

    /// Answer each `METHOD /path` with the next of `results`, then keep giving the last one.
    pub fn route_each(&self, request: &str, results: impl IntoIterator<Item = Value>) {
        self.route_raw(request, results.into_iter().map(|result| json!({"success": true, "result": result})));
    }

    /// Like `route_each`, with whole answers instead of Cloudflare results, such as those of public DNS or
    /// [`refused`].
    pub fn route_raw(&self, request: &str, answers: impl IntoIterator<Item = Value>) {
        self.routes.lock().unwrap().insert(request.into(), answers.into_iter().collect());
    }

    /// How many requests arrived, reads included.
    pub fn requests(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    /// The token that each request to Cloudflare carried, in order. Public DNS gets none.
    pub fn tokens(&self) -> Vec<String> {
        self.tokens.lock().unwrap().iter().filter(|token| !token.is_empty()).cloned().collect()
    }

    /// Every request that was not a GET, with its body.
    pub fn writes(&self) -> Vec<(String, Value)> {
        self.requests.lock().unwrap().iter().filter(|(request, _)| !request.starts_with("GET ")).cloned().collect()
    }
}

/// Cloudflare's answer with this HTTP status and error code, for `route_raw`.
pub fn refused(status: u16, code: i64) -> Value {
    json!({"_status": status, "success": false, "errors": [{"code": code, "message": "refused"}]})
}

/// Write a file that cmail accepts, as another program would.
pub fn write_private(path: &Path, body: &[u8]) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

fn answer(
    stream: TcpStream,
    routes: &Mutex<Routes>,
    requests: &Mutex<Vec<(String, Value)>>,
    tokens: &Mutex<Vec<String>>,
) {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    let request = first.split(' ').take(2).collect::<Vec<_>>().join(" ");
    let (mut length, mut token) = (0, String::new());
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        if header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap();
            } else if name.eq_ignore_ascii_case("authorization") {
                token = value.trim().trim_start_matches("Bearer ").into();
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let found = routes.lock().unwrap().get_mut(&request).and_then(|answers| match answers.len() {
        0 | 1 => answers.front().cloned(),
        _ => answers.pop_front(),
    });
    tokens.lock().unwrap().push(token);
    requests.lock().unwrap().push((request, serde_json::from_slice(&body).unwrap_or(Value::Null)));
    let (status, text) = match found {
        Some(response) => (response["_status"].as_u64().unwrap_or(200), response.to_string()),
        None => (500, "unexpected request".to_string()),
    };
    let head = format!("HTTP/1.1 {status} Status\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", text.len());
    reader.get_mut().write_all(format!("{head}{text}").as_bytes()).unwrap();
}
