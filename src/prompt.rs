//! How a command talks to the person running it.
//!
//! Core code asks through [`Prompts`] and never touches a terminal, so the command line, the
//! desktop app and a test with scripted answers can all drive the same command.
//!
//! No answer (input ended, the window was closed) is never an approval: `confirm` returns
//! false and the others return `None`, and the command stops without writing.

use crate::error::Problem;
use std::time::Instant;

/// What a command reports while it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress<'a> {
    /// A named step begins; `place` is `(3, 9)` for step 3 of 9.
    Step { title: &'a str, place: Option<(usize, usize)> },
    /// Routine progress.
    Info(&'a str),
    /// Something finished.
    Done(&'a str),
    /// Detail under the previous message. It can hold a next step, which each program names.
    Note(&'a Problem),
    /// What a wait is waiting for. It repeats on every recheck, so show each distinct text once
    /// where a live wait is on screen.
    Waiting(&'a str),
    /// A risk, or something the user must do. Always shown. It can hold a next step, which each
    /// program names.
    Warn(&'a Problem),
    /// Preformatted text the user needs to answer or act. Always shown, line breaks included.
    Text(&'a str),
    /// The command's result (stdout on the command line). Always shown. It can hold a next step,
    /// which each program names.
    Result(&'a Problem),
}

/// One stretch of a longer wait, such as 15 seconds between two checks.
#[derive(Clone, Copy, Debug)]
pub struct Wait<'a> {
    /// What is awaited, such as `activation`.
    pub label: &'a str,
    /// The last known state, such as `pending`; may be empty.
    pub status: &'a str,
    /// When the whole wait began.
    pub started: Instant,
    /// How long the whole wait may take, in seconds.
    pub limit: u64,
    /// How long to wait now, in seconds.
    pub seconds: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum Waited {
    /// The time passed; check again.
    Elapsed,
    /// The user stopped waiting. The command stops there, without another check.
    Cancelled,
}

/// The program running a command. Methods take `&self` so one value can be shared by everything
/// the command calls.
pub trait Prompts {
    /// A yes/no question; the default is no.
    fn confirm(&self, question: &str) -> bool;

    /// Ask the user to type `phrase` and return what they typed, unchanged. Core code calls
    /// [`confirm_typed`], which does the comparison.
    fn type_phrase(&self, question: &str, phrase: &str) -> Option<String>;

    /// Show `options` and return the index (from 0) of the chosen one.
    fn choose(&self, question: &str, options: &[String]) -> Option<usize>;

    /// Ask for one value; a `secret` is never shown while it is typed.
    fn ask(&self, question: &str, secret: bool) -> Option<String>;

    /// Let the user read or do something first; false when they did not continue.
    fn pause(&self) -> bool;

    /// Wait `wait.seconds`, or return [`Waited::Cancelled`] as soon as the user stops it.
    fn wait(&self, wait: &Wait<'_>) -> Waited;

    /// Open `url` in a browser if possible, and always show it.
    fn open_link(&self, url: &str);

    fn progress(&self, event: Progress<'_>);

    /// A request about to be sent, for a program that can show such detail. Never holds a secret.
    fn request(&self, _message: &str) {}

    /// The user asked to stop. A command that can stop between its steps asks this through
    /// [`crate::context::Context::check`]; a program that offers no way to stop keeps the default.
    fn cancelled(&self) -> bool {
        false
    }
}

/// Typed approval for a charge: true only when the user typed exactly `phrase`. The comparison
/// is here, not in [`Prompts`], so no program can turn it into a plain yes.
pub fn confirm_typed(prompts: &dyn Prompts, question: &str, phrase: &str) -> bool {
    prompts.type_phrase(question, phrase).as_deref() == Some(phrase)
}
