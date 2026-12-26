//! Core operations off the window's thread, with their questions as dialogs.
//!
//! An [`Operation`] runs a cmail core function on a worker thread with its own
//! [`Context`]. When the core asks something, the worker sends a [`Question`] to the window and
//! waits for the answer. The question carries every line the operation reported since its
//! previous question, except those it said no longer hold ([`Prompts::outdated`]), so a change is
//! always shown together with the question that approves it.
//! A window that goes away answers no: nothing the user did not approve is written.
//!
//! Every screen that writes must start its core operation here, so the change is shown and asked
//! first. `forward` asks before it changes a rule or registers an inbox, but saves an inbox with
//! `--save` without asking, and `Config::set`, `domains add` and `domains import` write without
//! asking in the core: a screen that offers them asks a Confirm question in its operation before it
//! starts them, as the Addresses screen does for saving an inbox and the Settings screen does for a
//! setting. A Confirm answered yes also makes the app wait for the write when it closes.
//!
//! While it runs, an operation also shows the step it is at and every line it reported so far, for a
//! screen that follows a long run such as setup. Stopping it ends a wait at once, a GoDaddy sign-in
//! with it, and a run that checks between its steps at the next check.

use crate::addresses::CHANGE;
use crate::sending::ENABLE;
use crate::site::Site;
use cmail::config::is_secret;
use cmail::context::Context;
use cmail::domains::Entry;
use cmail::error::{die, Error, Input, Part, Problem, Result, Step, Words};
use cmail::forward::Action;
use cmail::prompt::{Progress, Prompts, Wait, Waited};
use eframe::egui;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// What an operation asks.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// A yes/no question; the default is no.
    Confirm(String),
    /// Approval by typing `phrase`.
    TypePhrase {
        question: String,
        phrase: String,
    },
    Choose {
        question: String,
        options: Vec<String>,
    },
    /// One value; a `secret` is never shown.
    Ask {
        question: String,
        secret: bool,
    },
    /// The user reads or does something first.
    Pause,
}

/// The user's answer. `No` is also every cancel.
#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    No,
    Yes,
    Text(String),
    /// An index from 0.
    Pick(usize),
}

/// The next question's id, so that every question is unlike every other.
static NEXT_QUESTION: AtomicU64 = AtomicU64::new(1);

/// A question waiting for the user.
pub struct Question {
    /// Unique in this process: the dialog of this question is its own modal, so a follow-on
    /// question opens where its own content puts it, not where the previous one stood.
    pub id: u64,
    /// What the operation reported since its previous question, in order.
    pub shown: Vec<String>,
    pub kind: Kind,
    reply: Sender<Answer>,
    shared: Arc<Shared>,
}

impl Question {
    /// Say that the question is about `domain`, unless its text does: the window can show another domain by the time it
    /// is asked.
    pub fn about(&mut self, domain: &str) {
        let text = match &mut self.kind {
            Kind::Confirm(question)
            | Kind::TypePhrase { question, .. }
            | Kind::Choose { question, .. }
            | Kind::Ask { question, .. } => question,
            Kind::Pause => {
                if !self.shown.iter().any(|line| names(line, domain)) {
                    self.shown.push(format!("This is about {domain}."));
                }
                return;
            }
        };
        if !names(text, domain) {
            *text = format!("{domain}: {text}");
        }
    }

    pub fn answer(self, answer: Answer) {
        // Recorded before the worker can go on, so a window closed right after an approval still
        // waits for the write it approved.
        let approves = matches!(
            (&self.kind, &answer),
            (Kind::Confirm(_), Answer::Yes) | (Kind::TypePhrase { .. }, Answer::Text(_))
        );
        if approves {
            self.shared.approved.store(true, Ordering::SeqCst);
        }
        let _ = self.reply.send(answer);
    }
}

/// Whether `text` names `domain` itself, not only a longer name that contains it or a file named after it.
fn names(text: &str, domain: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || c == '-';
    text.match_indices(domain).any(|(at, _)| {
        let (before, after) = (&text[..at], &text[at + domain.len()..]);
        let goes_on = after.strip_prefix('.').unwrap_or(after).starts_with(part);
        !before.ends_with(|c| part(c) || c == '.' || c == '/') && !goes_on
    })
}

pub enum Message<T> {
    Ask(Question),
    /// The operation ended, with the lines it reported after its last question.
    Done(Result<T>, Vec<String>),
}

/// What the window and a worker both see.
#[derive(Default)]
struct Shared {
    /// The user approved a question of this operation, so it may be writing.
    approved: AtomicBool,
    /// Stop: the user asked to, or the window is gone.
    cancel: AtomicBool,
    /// What a running wait is waiting for.
    waiting: Mutex<Option<String>>,
    /// The step the operation is at, such as `Step 5 of 9: Registrar nameservers`.
    step: Mutex<Option<String>>,
    /// Every line the operation reported so far, questions or not.
    log: Mutex<Vec<String>>,
    /// The lines reported since the last question, so a screen can show them while a wait runs.
    pending: Mutex<Vec<String>>,
}

pub fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How many loads run at a time; the others wait for one to end.
pub const LOADS: usize = 4;

/// The loads running now.
#[derive(Default)]
struct Slots {
    used: Mutex<usize>,
    freed: Condvar,
}

/// One of the [`LOADS`], free again once this is dropped.
struct Slot(Arc<Slots>);

impl Slot {
    /// Wait for a free one. An error when the load is no longer wanted by then.
    fn take(slots: &Arc<Slots>, ctx: &Context<'_>) -> Result<Slot> {
        let mut used = locked(&slots.used);
        loop {
            ctx.check()?;
            if *used < LOADS {
                *used += 1;
                return Ok(Slot(Arc::clone(slots)));
            }
            used = slots.freed.wait(used).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        *locked(&self.0.used) -= 1;
        self.0.freed.notify_all(); // one that is no longer wanted takes none, so every one looks
    }
}

type Worker = (JoinHandle<()>, Arc<Shared>);

/// The workers of this process, so that it can wait for approved writes before it exits.
#[derive(Clone, Default)]
pub struct Workers {
    running: Arc<Mutex<Vec<Worker>>>,
    /// Where operations look for a tool such as gddy after PATH: [`Context::tool_dirs`].
    tool_dirs: Vec<PathBuf>,
    slots: Arc<Slots>,
}

impl Workers {
    /// Workers whose operations also look for tools in `tool_dirs`.
    pub fn with_tool_dirs(tool_dirs: Vec<PathBuf>) -> Workers {
        Workers { tool_dirs, ..Workers::default() }
    }

    fn add(&self, worker: JoinHandle<()>, shared: Arc<Shared>) {
        let mut workers = locked(&self.running);
        workers.retain(|(worker, _)| !worker.is_finished());
        workers.push((worker, shared));
    }

    /// Wait for every worker the user approved a question of, so that a confirmed write and the
    /// configuration change after it finish. Call it once the window is gone: then every open
    /// question has been answered no. Reads are not waited for.
    pub fn finish(&self) {
        for (worker, shared) in std::mem::take(&mut *locked(&self.running)) {
            if shared.approved.load(Ordering::SeqCst) {
                let _ = worker.join();
            }
        }
    }
}

/// One core operation running on its own thread. Dropping it stops its waits; its open question
/// is answered no once that question is dropped too.
pub struct Operation<T> {
    messages: Receiver<Message<T>>,
    shared: Arc<Shared>,
}

impl<T: Send + 'static> Operation<T> {
    pub fn start(
        workers: &Workers,
        window: &egui::Context,
        run: impl FnOnce(&Context<'_>) -> Result<T> + Send + 'static,
    ) -> Operation<T> {
        let (send, messages) = channel();
        let shared = Arc::new(Shared::default());
        let dialogs =
            Asks { messages: send, lines: Mutex::default(), shared: Arc::clone(&shared), window: window.clone() };
        let tool_dirs = workers.tool_dirs.clone();
        let worker = std::thread::spawn(move || {
            let mut ctx = Context::new(&dialogs);
            ctx.tool_dirs = tool_dirs;
            // The app has no terminal: what a tool such as gddy shows comes as lines of the run.
            ctx.capture_tool_output = true;
            let result = run(&ctx);
            let lines = std::mem::take(&mut *locked(&dialogs.lines));
            locked(&dialogs.shared.pending).clear();
            let _ = dialogs.messages.send(Message::Done(result, lines));
            dialogs.window.request_repaint();
        });
        workers.add(worker, Arc::clone(&shared));
        Operation { messages, shared }
    }

    /// [`Operation::start`] for a load that asks Cloudflare or another service: at most [`LOADS`] of them run at a time.
    /// What the user asked for, such as a change, does not wait for them, and neither does reading only files. One that is dropped before its turn reads nothing.
    pub fn load(
        workers: &Workers,
        window: &egui::Context,
        run: impl FnOnce(&Context<'_>) -> Result<T> + Send + 'static,
    ) -> Operation<T> {
        let slots = Arc::clone(&workers.slots);
        Operation::start(workers, window, move |ctx| {
            let _slot = Slot::take(&slots, ctx)?;
            run(ctx)
        })
    }
}

impl<T> Operation<T> {
    /// The next message, if one has arrived.
    pub fn poll(&self) -> Option<Message<T>> {
        match self.messages.try_recv() {
            Ok(message) => Some(message),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Message::Done(die("the operation stopped unexpectedly"), Vec::new()))
            }
        }
    }

    /// What a running wait is waiting for.
    pub fn waiting(&self) -> Option<String> {
        locked(&self.shared.waiting).clone()
    }

    /// The step the operation is at, once it has started one.
    pub fn step(&self) -> Option<String> {
        locked(&self.shared.step).clone()
    }

    /// Every line the operation reported so far, in order.
    pub fn log(&self) -> Vec<String> {
        locked(&self.shared.log).clone()
    }

    /// The lines reported since the last question, so a screen can show them while a wait runs:
    /// what a wait is waiting for is often a record the run printed just before waiting.
    pub fn pending(&self) -> Vec<String> {
        locked(&self.shared.pending).clone()
    }

    /// Stop: a wait ends at once, a GoDaddy sign-in with it, and a run that checks between its
    /// steps stops at the next check.
    pub fn stop_waiting(&self) {
        self.shared.cancel.store(true, Ordering::SeqCst);
    }
}

impl<T> Drop for Operation<T> {
    fn drop(&mut self) {
        self.stop_waiting();
    }
}

/// The worker's side: [`Prompts`] that ask the window.
struct Asks<T> {
    messages: Sender<Message<T>>,
    /// Reported since the previous question.
    lines: Mutex<Vec<String>>,
    shared: Arc<Shared>,
    window: egui::Context,
}

impl<T> Asks<T> {
    /// Ask the window and wait for the answer; None once the window is gone.
    fn ask_window(&self, kind: Kind) -> Option<Answer> {
        let (reply, answer) = channel();
        let shown = std::mem::take(&mut *locked(&self.lines));
        locked(&self.shared.pending).clear();
        let question = Question {
            id: NEXT_QUESTION.fetch_add(1, Ordering::Relaxed),
            shown,
            kind,
            reply,
            shared: Arc::clone(&self.shared),
        };
        self.messages.send(Message::Ask(question)).ok()?;
        self.window.request_repaint();
        answer.recv().ok()
    }

    fn line(&self, text: String) {
        locked(&self.shared.log).push(text.clone());
        locked(&self.shared.pending).push(text.clone());
        locked(&self.lines).push(text);
        self.window.request_repaint();
    }
}

/// How often a wait checks whether the user stopped it.
const WAIT_SLICE: Duration = Duration::from_millis(100);

impl<T: Send> Prompts for Asks<T> {
    fn confirm(&self, question: &str) -> bool {
        self.ask_window(Kind::Confirm(question.into())) == Some(Answer::Yes)
    }

    fn type_phrase(&self, question: &str, phrase: &str) -> Option<String> {
        match self.ask_window(Kind::TypePhrase { question: question.into(), phrase: phrase.into() }) {
            Some(Answer::Text(text)) => Some(text),
            _ => None,
        }
    }

    fn choose(&self, question: &str, options: &[String]) -> Option<usize> {
        match self.ask_window(Kind::Choose { question: question.into(), options: options.to_vec() }) {
            Some(Answer::Pick(index)) => Some(index),
            _ => None,
        }
    }

    fn ask(&self, question: &str, secret: bool) -> Option<String> {
        match self.ask_window(Kind::Ask { question: question.into(), secret }) {
            Some(Answer::Text(text)) => Some(text),
            _ => None,
        }
    }

    fn pause(&self) -> bool {
        self.ask_window(Kind::Pause) == Some(Answer::Yes)
    }

    fn wait(&self, wait: &Wait<'_>) -> Waited {
        locked(&self.shared.waiting).get_or_insert_with(|| format!("Waiting for {}", wait.label));
        self.window.request_repaint();
        let end = Instant::now() + Duration::from_secs(wait.seconds);
        let waited = loop {
            if self.shared.cancel.load(Ordering::SeqCst) {
                break Waited::Cancelled;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break Waited::Elapsed;
            }
            std::thread::sleep(left.min(WAIT_SLICE));
        };
        *locked(&self.shared.waiting) = None;
        self.window.request_repaint();
        waited
    }

    /// The app opens no browser yet: the link is shown with the next question or the result.
    fn open_link(&self, url: &str) {
        self.line(url.to_string());
    }

    fn cancelled(&self) -> bool {
        self.shared.cancel.load(Ordering::SeqCst)
    }

    fn outdated(&self, first: &str, now: &str) {
        for lines in [&self.lines, &self.shared.pending] {
            let mut lines = locked(lines);
            if let Some(at) = lines.iter().rposition(|line| line == first.trim_end_matches('\n')) {
                lines.truncate(at);
                lines.push(now.trim_end_matches('\n').to_string());
            }
        }
    }

    fn progress(&self, event: Progress<'_>) {
        match event {
            Progress::Step { title, place } => {
                *locked(&self.shared.step) = Some(match place {
                    Some((n, total)) => format!("Step {n} of {total}: {title}"),
                    None => title.to_string(),
                });
                self.window.request_repaint();
            }
            Progress::Waiting(text) => {
                *locked(&self.shared.waiting) = Some(text.to_string());
                self.window.request_repaint();
            }
            // DEST_EMAIL stays because other addresses forward elsewhere: that is how the Addresses screen is
            // meant to be used, and only setup minds, which says so itself.
            Progress::Warn(problem) if problem.next.contains(&Part::Step(Step::ForwardEach)) => {}
            Progress::Warn(problem) => self.line(format!("Warning: {}", problem.sentence(&AppWords))),
            Progress::Text(text) => self.line(text.trim_end_matches('\n').to_string()),
            Progress::Note(problem) => self.line(problem.sentence(&AppWords)),
            Progress::Info(text) | Progress::Done(text) => self.line(text.to_string()),
            Progress::Result(problem) => self.line(problem.sentence(&AppWords)),
        }
    }
}

/// How the app names what a message tells the user to do: a screen when it has one (the Setup screen
/// for setup, the Addresses screen for where an address forwards, the Settings screen for a
/// setting, the Sending screen for enabling sending again), else the command line. Creating the
/// sending token is left to the command line: the Sending screen needs it set first.
pub struct AppWords;

impl Words for AppWords {
    fn step(&self, step: &Step) -> String {
        match step {
            Step::Setup | Step::AnswerSetup => "setup on the Setup screen".into(),
            Step::EnableSending => format!("{ENABLE} on the Sending screen"),
            Step::AnswerSending | Step::StartSending => "cmail sending enable in a terminal".into(),
            Step::Settings => "the Settings screen".into(),
            Step::CreateSettings => "cmail config init in a terminal".into(),
            Step::Set(key) => format!("{key} on the Settings screen"),
            Step::SetValue(key, _) => format!("{key} on the Settings screen"),
            Step::Forward(rerun) => match &rerun.action {
                Action::Destination(inbox) => format!("{CHANGE} with {inbox} on the Addresses screen"),
                // The Addresses screen lists every inbox, so it has no saved ones to switch between.
                Action::Save(_) | Action::Switch => format!("{} in a terminal", rerun.command("cmail")),
            },
            Step::ForwardEach => "the Addresses screen".into(),
            Step::VerifyInbox => format!("{CHANGE} on the Addresses screen"),
            Step::Migrate => "cmail config migrate in a terminal".into(),
            Step::DefaultDomain => "set \"default\" in domains.json to one of its domains".into(),
            Step::Give(input) => format!("enter {}", self.input(*input)),
        }
    }

    fn input(&self, input: Input) -> String {
        match input {
            Input::Address => "the address",
            Input::Domain => "the domain",
            Input::DomainAndToken => "DOMAIN and CLOUDFLARE_API_TOKEN on the Settings screen",
            Input::Destination => "the inbox",
            Input::SavedInbox => "the inbox to save",
            Input::Message => "the message",
            Input::Subject => "the subject",
            Input::Recipient => "the recipient",
            Input::Sender => "the sender",
        }
        .into()
    }

    /// The core writes the command line's verb before a step; when the step names one
    /// of the app's own buttons, the app says "press" instead of "run" or "rerun".
    fn text(&self, text: &str, next: Option<&Part>) -> String {
        match next {
            Some(Part::Step(step)) if names_a_button(step) => press(text),
            _ => text.to_string(),
        }
    }
}

/// The steps AppWords names with one of the app's own buttons — the Addresses dialog's
/// one and the Sending screen's Enable sending, which those files note a next step
/// names — as opposed to a screen, a field or a terminal command, which keep the verb
/// the core writes.
fn names_a_button(step: &Step) -> bool {
    match step {
        Step::Forward(rerun) => matches!(rerun.action, Action::Destination(_)),
        Step::VerifyInbox | Step::EnableSending => true,
        _ => false,
    }
}

/// The command-line verb the core writes at the end of `text` before a step, as the
/// app says it before one of its own buttons.
fn press(text: &str) -> String {
    for verb in ["rerun: ", "run: ", "rerun "] {
        if let Some(head) = text.strip_suffix(verb) {
            return format!("{head}press ");
        }
    }
    text.to_string()
}

/// How the app words a problem of a domain whose settings no screen edits: it names the domain, and the file to
/// correct.
pub struct DomainWords<'a>(pub &'a Site);

impl DomainWords<'_> {
    /// `what` for the domain, where it is saved; `secret`: with the tokens.
    fn place(&self, what: &str, secret: bool) -> String {
        let DomainWords(site) = self;
        let file = if secret { site.file().to_path_buf() } else { site.settings_path() };
        match site.domain() {
            "" => format!("{what} in the configuration file {}", file.display()),
            domain => format!("{what} for {domain} in the configuration file {}", file.display()),
        }
    }
}

/// A problem of a listed domain, in the words of what can fix it: for the default domain the Settings screen, which edits
/// it once it is selected.
pub fn sentence_for(entry: &Entry, problem: &Problem) -> String {
    if entry.default {
        problem.sentence(&AppWords)
    } else {
        problem.sentence(&DomainWords(&entry.into()))
    }
}

/// [`describe`] for a listed domain, in the words of [`sentence_for`].
pub fn describe_for(entry: &Entry, error: &Error) -> String {
    error.problem().map_or_else(|| describe(error), |problem| sentence_for(entry, problem))
}

impl Words for DomainWords<'_> {
    fn step(&self, step: &Step) -> String {
        match step {
            Step::Settings => self.place("the settings", false),
            Step::Set(key) if is_secret(key) => {
                // A domain with a token of its own is not fixed by changing the shared one.
                let named = self.0.config().ok().and_then(|config| config.token_key(key));
                self.place(named.as_deref().unwrap_or(key), true)
            }
            Step::Set(key) => self.place(key, false),
            _ => AppWords.step(step),
        }
    }

    fn input(&self, input: Input) -> String {
        match input {
            // The Settings screen does not edit this domain, so its missing token stays pointed at its file.
            Input::DomainAndToken => self.place("DOMAIN and CLOUDFLARE_API_TOKEN", true),
            _ => AppWords.input(input),
        }
    }

    fn text(&self, text: &str, next: Option<&Part>) -> String {
        // The verb before a button is the app's, whatever domain the words name.
        AppWords.text(text, next)
    }
}

/// An error as the window shows it, in the words of the screen that reports it.
pub fn describe_with(error: &Error, words: &dyn Words) -> String {
    error.problem().map_or_else(|| "the operation failed".into(), |problem| problem.sentence(words))
}

/// An error as the window shows it.
pub fn describe(error: &Error) -> String {
    describe_with(error, &AppWords)
}

/// A failed read as the screen shows it: its sentence, then each hint the run reported since
/// `mark` (the token permission to add, as the CLI prints it), one per line. A read that
/// reported no hint keeps its sentence alone.
pub fn with_hints(ctx: &Context<'_>, mark: usize, sentence: String) -> String {
    let hints = ctx.warnings_since(mark);
    if hints.is_empty() {
        return sentence;
    }
    std::iter::once(sentence).chain(hints).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::site::tests::{private, split};
    use crate::site::Home;
    use crate::tests::{environment, TempDir};
    use cmail::error::Problem;
    use cmail::forward::{Forward, Request, Rerun};
    use serde_json::{json, Value};
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    /// The next message of `operation`, as the window's next frames would get it.
    pub fn next<T>(operation: &Operation<T>) -> Message<T> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(message) = operation.poll() {
                return message;
            }
            assert!(Instant::now() < deadline, "no message from the operation");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn question<T>(operation: &Operation<T>) -> Question {
        match next(operation) {
            Message::Ask(question) => question,
            Message::Done(..) => panic!("the operation ended without asking"),
        }
    }

    /// A question no operation sent, to drive the dialog itself.
    pub fn standalone(shown: &[&str], kind: Kind) -> Question {
        let (reply, _) = channel();
        Question {
            id: NEXT_QUESTION.fetch_add(1, Ordering::Relaxed),
            shown: shown.iter().map(|line| line.to_string()).collect(),
            kind,
            reply,
            shared: Arc::new(Shared::default()),
        }
    }

    pub fn done<T>(operation: &Operation<T>) -> (Result<T>, Vec<String>) {
        match next(operation) {
            Message::Done(result, lines) => (result, lines),
            Message::Ask(question) => panic!("unexpected question {:?}", question.kind),
        }
    }

    /// A loopback Cloudflare: answers `METHOD /path` from `routes` and records every request.
    pub fn cloudflare(routes: HashMap<String, Value>) -> (String, Arc<Mutex<Vec<String>>>) {
        let (url, requests, _) = recording(routes);
        (url, requests)
    }

    /// What a loopback Cloudflare has received so far.
    pub type Log<T> = Arc<Mutex<Vec<T>>>;

    /// [`cloudflare`], which also records each request with the body it carried, empty for a read.
    pub fn recording(routes: HashMap<String, Value>) -> (String, Log<String>, Log<(String, String)>) {
        serving(routes.into_iter().map(|(request, result)| (request, vec![Reply::Result(result)])).collect())
    }

    /// One answer of a loopback server.
    #[derive(Clone, Debug)]
    pub enum Reply {
        /// A Cloudflare answer: the value is its `result`.
        Result(Value),
        /// A body sent as it is, such as public DNS answers.
        Raw(Value),
        /// A refusal: the HTTP status and the body sent as it is, such as a Cloudflare error.
        Status(u16, Value),
        /// `before` until the server has received the write `after`, then `then`: what Cloudflare
        /// lists changes once something is added to it.
        Changes { after: String, before: Box<Reply>, then: Box<Reply> },
    }

    /// [`recording`], with answers taken in turn: each request takes the next answer of its route,
    /// and the last one answers every request after it. Public DNS can be served here too.
    pub fn serving(routes: HashMap<String, Vec<Reply>>) -> (String, Log<String>, Log<(String, String)>) {
        let mut routes: HashMap<String, std::collections::VecDeque<Reply>> =
            routes.into_iter().map(|(request, replies)| (request, replies.into())).collect();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let (seen, sent) = (Arc::clone(&requests), Arc::clone(&bodies));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut reader = BufReader::new(stream.unwrap());
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                let request = first.split(' ').take(2).collect::<Vec<_>>().join(" ");
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    match header.split_once(':') {
                        _ if header.trim().is_empty() => break,
                        Some((name, value)) if name.eq_ignore_ascii_case("content-length") => {
                            length = value.trim().parse().unwrap()
                        }
                        _ => {}
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let reply = routes.get_mut(&request).and_then(|replies| match replies.len() {
                    0 => None,
                    1 => replies.front().cloned(),
                    _ => replies.pop_front(),
                });
                let mut reply = reply;
                while let Some(Reply::Changes { after, before, then }) = reply {
                    let written = seen.lock().unwrap().contains(&after);
                    reply = Some(*if written { then } else { before });
                }
                let (status, answer) = match reply {
                    Some(Reply::Result(result)) => {
                        ("200 OK".to_string(), json!({"success": true, "result": result}).to_string())
                    }
                    Some(Reply::Raw(body)) => ("200 OK".to_string(), body.to_string()),
                    Some(Reply::Status(status, body)) => (format!("{status} Refused"), body.to_string()),
                    Some(Reply::Changes { .. }) | None => {
                        ("500 Internal Server Error".to_string(), "unexpected request".to_string())
                    }
                };
                sent.lock().unwrap().push((request.clone(), String::from_utf8_lossy(&body).into_owned()));
                seen.lock().unwrap().push(request);
                let head =
                    format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", answer.len());
                reader.get_mut().write_all(format!("{head}{answer}").as_bytes()).unwrap();
            }
        });
        (url, requests, bodies)
    }

    pub const ZONE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    pub const ACCOUNT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const CHANGE: &str = "hello@example.com: owner@example.net -> new@example.net";

    /// The rule of hello@example.com, forwarding to `destination`.
    pub fn rule(destination: &str) -> Value {
        json!({
            "id": "r1", "name": "fwd hello@example.com", "enabled": true, "priority": 3,
            "matchers": [{"type": "literal", "field": "to", "value": "hello@example.com"}],
            "actions": [{"type": "forward", "value": [destination]}],
        })
    }

    /// `cmail forward hello --destination new@example.net`, run by the core through the dialogs:
    /// the question it asks, how `answer` ends it, the requests that are not reads, and the file.
    fn forward(answer: Option<Answer>) -> ((Vec<String>, Kind), Result<()>, Vec<String>, String) {
        let _environment = environment();
        crate::drop_exported_settings();
        let rules = format!("/zones/{ZONE}/email/routing/rules");
        let routes = HashMap::from([
            (format!("GET /zones/{ZONE}"), json!({"id": ZONE, "name": "example.com", "account": {"id": ACCOUNT}})),
            (format!("GET {rules}?per_page=50&page=1"), json!([rule("owner@example.net")])),
            (
                format!("GET /accounts/{ACCOUNT}/email/routing/addresses?per_page=50&page=1"),
                json!([
                    {"email": "owner@example.net", "verified": "2026-01-01T00:00:00Z"},
                    {"email": "new@example.net", "verified": "2026-01-01T00:00:00Z"},
                ]),
            ),
            (format!("PUT {rules}/r1"), rule("new@example.net")),
            (format!("GET {rules}/r1"), rule("new@example.net")),
        ]);
        let (url, requests) = cloudflare(routes);
        std::env::set_var("CMAIL_CF_API", url);
        let directory = TempDir::new();
        let path = directory.config(&format!(
            "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\n\
             CLOUDFLARE_API_TOKEN=synthetic-token\nCF_ZONE_ID={ZONE}\nCF_ACCOUNT_ID={ACCOUNT}\n"
        ));
        let request = Request {
            address: "hello".into(),
            domain: None,
            action: Action::Destination("new@example.net".into()),
            cmail: "cmail-app".into(),
        };
        let file = path.clone();
        let operation = Operation::start(&Workers::default(), &egui::Context::default(), move |ctx| {
            Forward::load(file, request)?.run_in(ctx)
        });
        let asked = question(&operation);
        let seen = (asked.shown.clone(), asked.kind.clone());
        match answer {
            Some(answer) => asked.answer(answer),
            None => drop(asked),
        }
        let (result, _) = done(&operation);
        let writes = requests.lock().unwrap().iter().filter(|r| !r.starts_with("GET ")).cloned().collect();
        (seen, result, writes, std::fs::read_to_string(&path).unwrap())
    }

    #[test]
    fn a_change_is_asked_with_what_it_replaces_and_written_only_after_yes() {
        let ((shown, kind), result, writes, config) = forward(Some(Answer::Yes));
        assert_eq!(shown, [CHANGE]);
        assert_eq!(kind, Kind::Confirm("Change where hello@example.com forwards?".into()));
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(writes, [format!("PUT /zones/{ZONE}/email/routing/rules/r1")]);
        assert!(config.contains("DEST_EMAIL='new@example.net'"), "{config}");
    }

    #[test]
    fn no_or_a_closed_window_writes_nothing() {
        for answer in [Some(Answer::No), None] {
            let ((shown, _), result, writes, config) = forward(answer.clone());
            assert_eq!(shown, [CHANGE], "{answer:?}");
            let error = result.expect_err("nothing may be written");
            assert!(
                describe(&error).starts_with("cancelled — nothing was changed"),
                "{answer:?}: {}",
                describe(&error)
            );
            assert_eq!(writes, Vec::<String>::new(), "{answer:?}");
            assert!(config.contains("DEST_EMAIL=owner@example.net"), "{answer:?}: {config}");
        }
    }

    #[test]
    fn closing_waits_only_for_operations_with_an_approved_change() {
        let (workers, window) = (Workers::default(), egui::Context::default());
        let written = Arc::new(AtomicBool::new(false));
        let (release, released) = channel::<()>();
        let writing = Arc::clone(&written);
        let approved = Operation::start(&workers, &window, move |ctx| {
            assert!(ctx.prompts.confirm("Change it?"));
            released.recv().unwrap();
            std::thread::sleep(Duration::from_millis(100)); // the write after the approval
            writing.store(true, Ordering::SeqCst);
            Ok(())
        });
        let (_hold, held) = channel::<()>();
        let refused = Operation::start(&workers, &window, move |ctx| {
            assert!(!ctx.prompts.confirm("Change it?"));
            let _ = held.recv(); // still busy when the window closes
            Ok(())
        });
        question(&approved).answer(Answer::Yes);
        drop(question(&refused));
        release.send(()).unwrap();
        drop((approved, refused));
        let (finished, finishing) = channel();
        std::thread::spawn(move || {
            workers.finish();
            finished.send(()).unwrap();
        });
        finishing.recv_timeout(Duration::from_secs(5)).expect("finish waited for an operation nobody approved");
        assert!(written.load(Ordering::SeqCst), "finish returned before the approved write ended");
    }

    #[test]
    fn stop_waiting_ends_a_wait_at_once() {
        let operation = Operation::start(&Workers::default(), &egui::Context::default(), |ctx| {
            ctx.wait("activation", Instant::now(), "pending", 600)
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while operation.waiting().is_none() {
            assert!(Instant::now() < deadline, "the wait never started");
            std::thread::yield_now();
        }
        assert_eq!(operation.waiting().as_deref(), Some("Waiting for activation"));
        operation.stop_waiting();
        let (result, _) = done(&operation);
        assert!(matches!(result, Err(Error::Cancelled(_))), "{result:?}");
        assert_eq!(operation.waiting(), None);
    }

    /// Run frames of nothing until `ready` holds, as a window polls a running operation.
    fn until(ready: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready() {
            assert!(Instant::now() < deadline, "never happened");
            std::thread::yield_now();
        }
    }

    #[test]
    fn a_running_operation_shows_its_step_and_every_line_at_once() {
        let (release, released) = channel::<()>();
        let operation = Operation::start(&Workers::default(), &egui::Context::default(), move |ctx| {
            ctx.step_of(5, 9, "Registrar nameservers: example.com");
            ctx.text("Cloudflare assigned these nameservers:\n  alice.ns.cloudflare.com\n");
            ctx.warn("zone is 'pending'");
            released.recv().unwrap();
            Ok(())
        });
        until(|| operation.log().len() == 2);
        assert_eq!(operation.step().as_deref(), Some("Step 5 of 9: Registrar nameservers: example.com"));
        assert_eq!(
            operation.log(),
            ["Cloudflare assigned these nameservers:\n  alice.ns.cloudflare.com", "Warning: zone is 'pending'"]
        );
        assert!(operation.poll().is_none(), "the lines are shown before the operation ends");
        release.send(()).unwrap();
        // The result still brings the lines reported since the last question, as before.
        let (result, lines) = done(&operation);
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(lines, operation.log());
    }

    #[test]
    fn a_stopped_run_ends_at_its_next_check() {
        let (started, starting) = channel::<()>();
        let (go, going) = channel::<()>();
        let operation = Operation::start(&Workers::default(), &egui::Context::default(), move |ctx| {
            ctx.step_of(4, 9, "Cloudflare zone: example.com");
            let before = ctx.check();
            started.send(()).unwrap();
            going.recv().unwrap();
            before?;
            ctx.check()
        });
        starting.recv().unwrap();
        operation.stop_waiting();
        go.send(()).unwrap();
        let (result, _) = done(&operation);
        let error = result.expect_err("the run must stop");
        assert!(matches!(error, Error::Cancelled(_)), "{error:?}");
        assert_eq!(
            describe(&error),
            "stopped after step \"Cloudflare zone: example.com\"; nothing more was sent, and what earlier steps saved is kept"
        );
    }

    #[test]
    fn closing_waits_for_an_approved_run_to_reach_its_next_check() {
        let workers = Workers::default();
        let written = Arc::new(AtomicBool::new(false));
        let writing = Arc::clone(&written);
        let operation = Operation::start(&workers, &egui::Context::default(), move |ctx| {
            assert!(ctx.prompts.confirm("Set up example.com?"));
            while ctx.check().is_ok() {
                std::thread::yield_now();
            }
            std::thread::sleep(Duration::from_millis(100)); // the step that was running when the window closed
            writing.store(true, Ordering::SeqCst);
            Ok(())
        });
        question(&operation).answer(Answer::Yes);
        drop(operation); // the window closes
        let (finished, finishing) = channel();
        std::thread::spawn(move || {
            workers.finish();
            finished.send(()).unwrap();
        });
        finishing.recv_timeout(Duration::from_secs(5)).expect("the run never stopped");
        assert!(written.load(Ordering::SeqCst), "finish returned before the approved run stopped");
    }

    #[test]
    fn lines_without_a_question_after_them_come_with_the_result() {
        let operation = Operation::start(&Workers::default(), &egui::Context::default(), |ctx| {
            ctx.warn("check token access");
            ctx.text("a\nb\n");
            die::<()>("Cloudflare API error")
        });
        let (result, lines) = done(&operation);
        assert_eq!(describe(&result.unwrap_err()), "Cloudflare API error");
        assert_eq!(lines, ["Warning: check token access", "a\nb"]);
    }

    #[test]
    fn pending_lines_are_those_reported_since_the_last_question() {
        let (release, released) = channel::<()>();
        let operation = Operation::start(&Workers::default(), &egui::Context::default(), move |ctx| {
            ctx.text("before the question");
            assert!(ctx.prompts.confirm("continue?"), "the answer is yes");
            ctx.text("after the question");
            released.recv().unwrap();
            Ok(())
        });
        let asked = question(&operation);
        assert_eq!(asked.shown, ["before the question"]);
        assert_eq!(operation.pending(), Vec::<String>::new(), "the question took the pending lines");
        asked.answer(Answer::Yes);
        until(|| operation.pending() == ["after the question"]);
        release.send(()).unwrap();
        let (result, lines) = done(&operation);
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(lines, ["after the question"], "the result still brings them");
        assert_eq!(operation.pending(), Vec::<String>::new(), "the result took the pending lines");
    }

    #[test]
    fn next_steps_name_what_the_app_has_or_a_terminal_command() {
        for (step, words) in [
            (Step::Setup, "setup on the Setup screen"),
            (Step::AnswerSetup, "setup on the Setup screen"),
            (Step::Settings, "the Settings screen"),
            (Step::Set("CF_ZONE_ID"), "CF_ZONE_ID on the Settings screen"),
            (Step::SetValue("DEST_EMAIL", "new@example.net".into()), "DEST_EMAIL on the Settings screen"),
            (Step::ForwardEach, "the Addresses screen"),
            (Step::CreateSettings, "cmail config init in a terminal"),
            (Step::Give(Input::Domain), "enter the domain"),
            (Step::VerifyInbox, "Forward to this inbox on the Addresses screen"),
            (Step::EnableSending, "Enable sending on the Sending screen"),
            // The Sending screen needs the token set first, so creating one is left to a terminal.
            (Step::StartSending, "cmail sending enable in a terminal"),
            (Step::AnswerSending, "cmail sending enable in a terminal"),
        ] {
            assert_eq!(AppWords.step(&step), words);
        }
        let rerun = |action| Step::Forward(Rerun { address: "hello@example.com".into(), domain: None, action });
        for (step, words) in [
            (
                rerun(Action::Destination("new@example.net".into())),
                "Forward to this inbox with new@example.net on the Addresses screen",
            ),
            (rerun(Action::Save("EMAIL".into())), "cmail forward hello@example.com --save EMAIL in a terminal"),
            (rerun(Action::Switch), "cmail forward hello@example.com in a terminal"),
        ] {
            assert_eq!(AppWords.step(&step), words);
        }
    }

    #[test]
    fn forward_lines_worded_for_the_app_name_no_command() {
        // The lines forward reports while changing an inbox and syncing the default one, as the
        // app words them: each names a screen or a button, never a command. Creating a missing
        // configuration file stays a terminal command, as it already is in the app's errors.
        let rerun = |action| Step::Forward(Rerun { address: "hello@example.com".into(), domain: None, action });
        for line in [
            Problem::new("o'brien@example.net cannot be saved. To return to it, run: ")
                .step(rerun(Action::Destination("o'brien@example.net".into()))),
            Problem::new("DEST_EMAIL stays owner@example.net; ")
                .step(Step::Setup)
                .and(" stops until every configured address forwards to one inbox"),
            Problem::new("could not save DEST_EMAIL=new@example.org; set it with ")
                .step(Step::SetValue("DEST_EMAIL", "new@example.org".into())),
        ] {
            let shown = line.sentence(&AppWords);
            for word in ["cmail ", "--", "terminal", "stdin"] {
                assert!(!shown.contains(word), "{word:?} is for the command line only: {shown}");
            }
        }
    }

    #[test]
    fn a_reported_line_with_a_next_step_is_shown_in_the_app_words() {
        let (release, released) = channel::<()>();
        let operation = Operation::start(&Workers::default(), &egui::Context::default(), move |ctx| {
            ctx.result(Problem::new("Return with: ").step(Step::Forward(Rerun {
                address: "hello@example.com".into(),
                domain: None,
                action: Action::Destination("old@example.net".into()),
            })));
            released.recv().unwrap();
            Ok(())
        });
        until(|| !operation.log().is_empty());
        assert_eq!(
            operation.log(),
            ["Return with: Forward to this inbox with old@example.net on the Addresses screen"]
        );
        release.send(()).unwrap();
        let (result, _) = done(&operation);
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn a_next_step_naming_an_app_button_says_press_not_run() {
        let rerun = |action| Step::Forward(Rerun { address: "hello@example.com".into(), domain: None, action });
        // The core's verb before a step that names one of the app's buttons becomes "press".
        for (text, step, expected) in [
            (
                "To save one, run: ",
                rerun(Action::Save("EMAIL".into())),
                "To save one, run: cmail forward hello@example.com --save EMAIL in a terminal",
            ),
            (
                "click the link, then rerun: ",
                rerun(Action::Destination("new@example.net".into())),
                "click the link, then press Forward to this inbox with new@example.net on the Addresses screen",
            ),
            (
                "add the record, then rerun ",
                Step::EnableSending,
                "add the record, then press Enable sending on the Sending screen",
            ),
        ] {
            let problem = Problem::new("m").next(" — ", text).step(step);
            assert_eq!(problem.next_in(&AppWords).unwrap(), expected);
        }
        // A text that is no verb stays as written, even before a button.
        let problem = Problem::new("m").next(": ", "add and verify it with ").step(Step::VerifyInbox);
        assert_eq!(
            problem.next_in(&AppWords).unwrap(),
            "add and verify it with Forward to this inbox on the Addresses screen"
        );
        // A verb before a screen, a field or a terminal command keeps the core's wording.
        for (text, step, expected) in [
            ("run ", Step::Setup, "run setup on the Setup screen"),
            ("run ", Step::StartSending, "run cmail sending enable in a terminal"),
            ("run ", Step::CreateSettings, "run cmail config init in a terminal"),
            (
                "or set it with ",
                Step::Set("CF_SENDING_TOKEN"),
                "or set it with CF_SENDING_TOKEN on the Settings screen",
            ),
        ] {
            let problem = Problem::new("m").next(" — ", text).step(step);
            assert_eq!(problem.next_in(&AppWords).unwrap(), expected);
        }
        // Another domain's words say press for a button too.
        let site = Home::from(PathBuf::from("/none/config.env")).site_of("example.org");
        let problem = Problem::new("m").next(". ", "To register it, run: ").step(Step::VerifyInbox);
        assert_eq!(
            problem.next_in(&DomainWords(&site)).unwrap(),
            "To register it, press Forward to this inbox on the Addresses screen"
        );
    }

    /// Only the settings of the default domain are on the Settings screen, so the words for another one name it, with
    /// the file to correct, and the token that it uses.
    #[test]
    fn the_words_of_another_domain_name_it_and_its_file() {
        let directory = TempDir::new();
        let default = directory.config("DOMAIN=example.com\n");
        let own = private(&directory, "domains/example.org.env", "DOMAIN=example.org\n");
        let own = own.display();
        let tokens = "CLOUDFLARE_API_TOKEN=shared\nCLOUDFLARE_API_TOKEN__CLIENT=client\n";
        let store = json!({"version": 1, "default": "example.com",
            "domains": {"example.com": {}, "example.org": {"token": "client"}}});
        let beside = TempDir::new();
        let env = split(&beside, tokens, &store);
        let (env_shown, store) = (env.display(), beside.0.join("domains.json"));
        let store = store.display();
        for (home, settings, zone, token, both) in [
            (
                Home::from(default),
                format!("the settings for example.org in the configuration file {own}"),
                format!("CF_ZONE_ID for example.org in the configuration file {own}"),
                format!("CLOUDFLARE_API_TOKEN for example.org in the configuration file {own}"),
                format!("DOMAIN and CLOUDFLARE_API_TOKEN for example.org in the configuration file {own}"),
            ),
            (
                Home::from(env.clone()),
                format!("the settings for example.org in the configuration file {store}"),
                format!("CF_ZONE_ID for example.org in the configuration file {store}"),
                format!("CLOUDFLARE_API_TOKEN__CLIENT for example.org in the configuration file {env_shown}"),
                format!("DOMAIN and CLOUDFLARE_API_TOKEN for example.org in the configuration file {env_shown}"),
            ),
        ] {
            let site = home.site_of("example.org");
            let words = DomainWords(&site);
            assert_eq!(words.step(&Step::Settings), settings);
            assert_eq!(words.step(&Step::Set("CF_ZONE_ID")), zone);
            assert_eq!(words.step(&Step::Set("CLOUDFLARE_API_TOKEN")), token);
            assert_eq!(words.input(Input::DomainAndToken), both);
            assert_eq!(words.step(&Step::Setup), AppWords.step(&Step::Setup));
            assert_eq!(words.input(Input::Domain), AppWords.input(Input::Domain));
        }
    }

    #[test]
    fn at_most_four_loads_run_at_a_time_and_a_change_does_not_wait_for_them() {
        let (workers, window) = (Workers::default(), egui::Context::default());
        let (started, starts) = channel();
        let mut release = Vec::new();
        let mut loads: Vec<Operation<usize>> = Vec::new();
        for n in 0..LOADS + 3 {
            let (go, wait) = channel::<()>();
            let started = started.clone();
            release.push(go);
            loads.push(Operation::load(&workers, &window, move |_| {
                started.send(n).unwrap();
                let _ = wait.recv();
                Ok(n)
            }));
        }
        let next = || starts.recv_timeout(Duration::from_secs(10)).expect("no load started");
        let mut running: Vec<usize> = (0..LOADS).map(|_| next()).collect();
        // A change starts, and ends, while every slot is taken.
        let change = Operation::start(&workers, &window, |_| Ok(()));
        assert!(done(&change).0.is_ok());
        assert!(starts.recv_timeout(Duration::from_millis(100)).is_err(), "a fifth load started");
        // One that is dropped before its turn never runs, and the others go on.
        let waiting: Vec<usize> = (0..loads.len()).filter(|n| !running.contains(n)).collect();
        let dropped = waiting[0];
        loads[dropped].stop_waiting();
        let mut ran = running.clone();
        while let Some(n) = running.pop() {
            release[n].send(()).unwrap();
            assert_eq!(done(&loads[n]).0.unwrap(), n);
            if ran.len() < loads.len() - 1 {
                let n = next();
                ran.push(n);
                running.push(n);
            }
        }
        ran.sort();
        assert_eq!(ran, (0..loads.len()).filter(|n| *n != dropped).collect::<Vec<_>>(), "every other one ran once");
        assert!(matches!(done(&loads[dropped]).0, Err(Error::Cancelled(_))));
        assert_eq!(*locked(&workers.slots.used), 0);
    }

    #[test]
    fn a_question_names_its_domain_once() {
        let about = |text: &str, domain: &str| {
            let mut question = standalone(&[], Kind::Confirm(text.into()));
            question.about(domain);
            let Kind::Confirm(text) = question.kind.clone() else { unreachable!() };
            text
        };
        for named in ["Onboard example.com to it?", "Change where hello@example.com forwards?", "Is it example.com."] {
            assert_eq!(about(named, "example.com"), named);
        }
        for other in
            ["Go on?", "Use my-example.com?", "Use example.com.au?", "Use mail.example.com?", "In /a/example.com.env?"]
        {
            assert_eq!(about(other, "example.com"), format!("example.com: {other}"));
        }
        let mut pause = standalone(&["Add the record."], Kind::Pause);
        pause.about("example.com");
        pause.about("example.com");
        assert_eq!(pause.shown, ["Add the record.", "This is about example.com."]);
    }
}
