//! Offline helpers for tests that drive core commands in this process: scripted answers instead
//! of a terminal, and a loopback Cloudflare API instead of the network.

use cmail::config::KEYS;
use cmail::prompt::{Progress, Prompts, Wait, Waited};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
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
}

impl Scripted {
    pub fn new(answers: impl IntoIterator<Item = Answer>) -> Scripted {
        Scripted {
            answers: RefCell::new(answers.into_iter().collect()),
            transcript: RefCell::default(),
            stop_after: None,
        }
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
        self.say(entry);
        self.answers.borrow_mut().pop_front()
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
            Progress::Note(text) => format!("note: {text}"),
            Progress::Waiting(text) => format!("waiting: {text}"),
            Progress::Warn(text) => format!("warn: {text}"),
            Progress::Text(text) => format!("text: {text}"),
            Progress::Result(text) => format!("result: {text}"),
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

/// A private configuration file and a loopback API. While it lives, no configuration comes from
/// the developer's environment and no request can leave this machine.
pub struct Fixture {
    directory: tempfile::TempDir,
    routes: Arc<Mutex<Routes>>,
    requests: Arc<Mutex<Vec<(String, Value)>>>,
    _environment: MutexGuard<'static, ()>,
}

impl Fixture {
    pub fn new(config: &str) -> Fixture {
        let environment = ENVIRONMENT.lock().unwrap_or_else(PoisonError::into_inner);
        for key in KEYS {
            std::env::remove_var(key);
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::env::set_var("CMAIL_CF_API", &url);
        std::env::set_var("CMAIL_DOH_URL", format!("{url}/dns-query"));
        let (routes, requests) = (Arc::default(), Arc::default());
        let fixture = Fixture {
            directory: tempfile::tempdir().unwrap(),
            routes: Arc::clone(&routes),
            requests: Arc::clone(&requests),
            _environment: environment,
        };
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                answer(stream.unwrap(), &routes, &requests);
            }
        });
        std::fs::write(fixture.config_path(), config).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(fixture.config_path(), std::fs::Permissions::from_mode(0o600)).unwrap();
        fixture
    }

    pub fn config_path(&self) -> PathBuf {
        self.directory.path().join("config.env")
    }

    pub fn config(&self) -> String {
        std::fs::read_to_string(self.config_path()).unwrap()
    }

    /// Answer `METHOD /path` with `result`; a request without a route gets HTTP 500.
    pub fn route(&self, request: &str, result: Value) {
        self.route_each(request, [result]);
    }

    /// Answer each `METHOD /path` with the next of `results`, then keep giving the last one.
    pub fn route_each(&self, request: &str, results: impl IntoIterator<Item = Value>) {
        self.route_raw(request, results.into_iter().map(|result| json!({"success": true, "result": result})));
    }

    /// Like `route_each`, with whole answers instead of Cloudflare results, such as those of public DNS.
    pub fn route_raw(&self, request: &str, answers: impl IntoIterator<Item = Value>) {
        self.routes.lock().unwrap().insert(request.into(), answers.into_iter().collect());
    }

    /// How many requests arrived, reads included.
    pub fn requests(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    /// Every request that was not a GET, with its body.
    pub fn writes(&self) -> Vec<(String, Value)> {
        self.requests.lock().unwrap().iter().filter(|(request, _)| !request.starts_with("GET ")).cloned().collect()
    }
}

fn answer(stream: TcpStream, routes: &Mutex<Routes>, requests: &Mutex<Vec<(String, Value)>>) {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    let request = first.split(' ').take(2).collect::<Vec<_>>().join(" ");
    let mut length = 0;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        if header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap();
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let found = routes.lock().unwrap().get_mut(&request).and_then(|answers| match answers.len() {
        0 | 1 => answers.front().cloned(),
        _ => answers.pop_front(),
    });
    requests.lock().unwrap().push((request, serde_json::from_slice(&body).unwrap_or(Value::Null)));
    let (status, text) = match found {
        Some(response) => ("200 OK", response.to_string()),
        None => ("500 Internal Server Error", "unexpected request".to_string()),
    };
    let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", text.len());
    reader.get_mut().write_all(format!("{head}{text}").as_bytes()).unwrap();
}
