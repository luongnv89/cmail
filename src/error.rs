//! What went wrong, in a form every program can show.
//!
//! An [`Error`] says which kind of failure it is (its exit code), what happened, and what the user
//! can do next. The core never names a command, an option or a button: where the text needs one it
//! holds a [`Step`] or an [`Input`], and each program puts in its own [`Words`].

use crate::forward::Rerun;
use std::fmt;

/// Failure categories map one-to-one onto the documented exit codes.
#[derive(Debug)]
pub enum Error {
    /// Invalid arguments or a command used where it cannot run (exit 2).
    Usage(Problem),
    /// Invalid or incomplete configuration or input (exit 3).
    Config(Problem),
    /// Provider, network, or runtime failure (exit 1).
    Fail(Problem),
    /// The user stopped a wait (exit 130, as for an interrupt).
    Cancelled(Problem),
    /// Nothing is wrong, but the user has to do something outside cmail before the command can go
    /// on: a warning rather than a failure. It ends with this exit code.
    Pending(i32, Problem),
    /// The program already printed its own diagnostics; exit with this code. Core code never
    /// returns it.
    Exit(i32),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn code(&self) -> i32 {
        match self {
            Error::Usage(_) => 2,
            Error::Config(_) => 3,
            Error::Fail(_) => 1,
            Error::Cancelled(_) => 130,
            Error::Pending(code, _) | Error::Exit(code) => *code,
        }
    }

    /// What happened and what to do next; `None` when the program already said so.
    pub fn problem(&self) -> Option<&Problem> {
        match self {
            Error::Usage(problem)
            | Error::Config(problem)
            | Error::Fail(problem)
            | Error::Cancelled(problem)
            | Error::Pending(_, problem) => Some(problem),
            Error::Exit(_) => None,
        }
    }
}

/// What happened and what the user can do about it. It reads as its message wherever text is
/// expected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// The input that is wrong, when it is one. The message then continues after its name:
    /// `must be an email address`.
    pub input: Option<Input>,
    /// What happened, and what was left as it was.
    pub message: String,
    /// What to do next; empty when the message says it all.
    pub next: Vec<Part>,
    /// What helps to correct it, such as the path of the file: a line of its own under the message, for a program that
    /// has a place for it.
    pub hint: Option<String>,
    /// Where the next step stands in the message when both are one sentence, and what joins them.
    place: usize,
    joint: &'static str,
}

/// A piece of a next step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    /// Text any program can show.
    Text(String),
    /// Something the program offers, named by the program.
    Step(Step),
}

/// Something the user can do in the program itself. The text around it reads well when the program
/// names it with a noun: `then re-run ` and `cmail setup`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Setup,
    /// Setup, where its questions can be answered: this run got no answer.
    AnswerSetup,
    EnableSending,
    /// Enabling sending, where its questions can be answered: this run got no answer.
    AnswerSending,
    /// Enabling sending, from a command that asks nothing and may run unattended.
    StartSending,
    /// The settings as a whole.
    Settings,
    /// Creating the configuration file.
    CreateSettings,
    /// Changing one setting, by its key.
    Set(&'static str),
    /// Changing one setting to a value the message already names.
    SetValue(&'static str, String),
    /// Changing where one address forwards.
    Forward(Rerun),
    /// Changing where each of several addresses forwards, one by one.
    ForwardEach,
    /// Registering an inbox so that Cloudflare can verify it.
    VerifyInbox,
    /// Changing the configuration files to the split layout.
    Migrate,
    /// Choosing the default domain in domains.json. A verb phrase, like [`Step::Give`].
    DefaultDomain,
    /// Giving an input another value. Unlike the others it is a verb phrase: `pass --to EMAIL`.
    Give(Input),
}

/// What a user gives a command. Each program has its own name for it, such as an option or a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// The address whose forwarding changes.
    Address,
    Domain,
    /// The domain and CLOUDFLARE_API_TOKEN, when either is missing.
    DomainAndToken,
    /// The inbox to forward to.
    Destination,
    /// The inbox to save for later.
    SavedInbox,
    Message,
    Subject,
    Recipient,
    Sender,
}

/// How one program names what it offers.
pub trait Words {
    fn step(&self, step: &Step) -> String;
    fn input(&self, input: Input) -> String;

    /// A literal part of the next step as this program shows it, with the part that
    /// follows it. The default keeps the core's text as written, which is the command
    /// line's wording; a program that offers the following step as one of its own
    /// buttons rewords the verb that introduces it.
    fn text(&self, text: &str, next: Option<&Part>) -> String {
        let _ = next;
        text.to_string()
    }
}

impl Problem {
    pub fn new(message: impl Into<String>) -> Problem {
        let message = message.into();
        Problem { input: None, place: message.len(), message, next: Vec::new(), hint: None, joint: "" }
    }

    /// `input` is wrong; `message` continues after its name.
    pub fn with(input: Input, message: impl Into<String>) -> Problem {
        Problem { input: Some(input), ..Problem::new(message) }
    }

    /// Begin the next step with `text`. `joint` joins it to the message so far.
    pub fn next(mut self, joint: &'static str, text: impl Into<String>) -> Problem {
        self.place = self.message.len();
        self.joint = joint;
        self.and(text)
    }

    /// Continue the next step with something the program offers.
    pub fn step(mut self, step: Step) -> Problem {
        self.next.push(Part::Step(step));
        self
    }

    /// Continue the next step with `text`.
    pub fn and(mut self, text: impl Into<String>) -> Problem {
        let text = text.into();
        if !text.is_empty() {
            self.next.push(Part::Text(text));
        }
        self
    }

    /// Add the hint, unless there is one already.
    pub fn hint(mut self, hint: impl Into<String>) -> Problem {
        self.hint.get_or_insert_with(|| hint.into());
        self
    }

    /// Continue the message. In one sentence this comes after the next step.
    pub fn then(mut self, text: impl AsRef<str>) -> Problem {
        self.message.push_str(text.as_ref());
        self
    }

    /// The setting that the next step is to change, to a value that the user has.
    pub fn sets(&self) -> Option<&'static str> {
        self.next.iter().find_map(|part| match part {
            Part::Step(Step::Set(key)) => Some(*key),
            _ => None,
        })
    }

    /// The same problem when no setting can be saved yet, because of `why`: the next step is setup.
    pub fn setup_first(&self, why: &str) -> Problem {
        let problem = Problem { input: self.input, ..Problem::new(format!("{}, and {why}", self.message)) };
        problem.next(" — ", "run ").step(Step::Setup).and(" first")
    }

    /// Say first what this is about, such as one of several files.
    pub fn about(mut self, what: impl fmt::Display) -> Problem {
        let what = format!("{what}: ");
        self.place += what.len();
        self.message.insert_str(0, &what);
        self
    }

    /// The message, for a program that shows the next step apart from it.
    pub fn message_in(&self, words: &dyn Words) -> String {
        format!("{}{}", self.name_in(words), self.message)
    }

    /// The next step, for a program that shows it apart from the message.
    pub fn next_in(&self, words: &dyn Words) -> Option<String> {
        (!self.next.is_empty()).then(|| {
            self.next
                .iter()
                .enumerate()
                .map(|(index, part)| match part {
                    Part::Text(text) => words.text(text, self.next.get(index + 1)),
                    Part::Step(step) => words.step(step),
                })
                .collect()
        })
    }

    /// The message and the next step as one text.
    pub fn sentence(&self, words: &dyn Words) -> String {
        let Some(next) = self.next_in(words) else { return self.message_in(words) };
        let (before, after) = self.message.split_at(self.place);
        format!("{}{before}{}{next}{after}", self.name_in(words), self.joint)
    }

    fn name_in(&self, words: &dyn Words) -> String {
        self.input.map(|input| format!("{} ", words.input(input))).unwrap_or_default()
    }
}

impl From<String> for Problem {
    fn from(message: String) -> Problem {
        Problem::new(message)
    }
}

impl From<&str> for Problem {
    fn from(message: &str) -> Problem {
        Problem::new(message)
    }
}

impl From<&String> for Problem {
    fn from(message: &String) -> Problem {
        Problem::new(message.clone())
    }
}

impl std::ops::Deref for Problem {
    type Target = str;

    fn deref(&self) -> &str {
        &self.message
    }
}

impl PartialEq<str> for Problem {
    fn eq(&self, message: &str) -> bool {
        self.message == message
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// A configuration error or failure that says first what it is about, such as one of several files.
pub(crate) fn about(error: Error, what: impl fmt::Display) -> Error {
    match error {
        Error::Config(problem) => Error::Config(problem.about(what)),
        Error::Fail(problem) => Error::Fail(problem.about(what)),
        other => other,
    }
}

/// A configuration error with a hint, unless it has one already.
pub(crate) fn hinted(error: Error, hint: impl Into<String>) -> Error {
    match error {
        Error::Config(problem) => Error::Config(problem.hint(hint)),
        other => other,
    }
}

/// Runtime failure (the old `die`).
pub fn die<T>(problem: impl Into<Problem>) -> Result<T> {
    Err(Error::Fail(problem.into()))
}

pub fn usage<T>(problem: impl Into<Problem>) -> Result<T> {
    Err(Error::Usage(problem.into()))
}

pub fn config_error<T>(problem: impl Into<Problem>) -> Result<T> {
    Err(Error::Config(problem.into()))
}
