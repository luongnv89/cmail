//! [`Scripted`], plus what it leaves out: the requests a run announces, and a user who stops waiting.

use crate::support::{Answer, Scripted};
use cmail::prompt::{Progress, Prompts, Wait, Waited};
use std::cell::{Cell, RefCell};

pub struct Probe<'a> {
    pub scripted: Scripted,
    pub requests: RefCell<Vec<String>>,
    /// Waits that pass before the user stops one.
    patience: Cell<usize>,
    /// Runs while a yes/no question is open.
    asked: &'a dyn Fn(),
}

impl<'a> Probe<'a> {
    pub fn new(answers: impl IntoIterator<Item = Answer>, patience: usize, asked: &'a dyn Fn()) -> Probe<'a> {
        Probe { scripted: Scripted::new(answers), requests: RefCell::default(), patience: Cell::new(patience), asked }
    }
}

impl Prompts for Probe<'_> {
    fn confirm(&self, question: &str) -> bool {
        (self.asked)();
        self.scripted.confirm(question)
    }

    fn type_phrase(&self, question: &str, phrase: &str) -> Option<String> {
        self.scripted.type_phrase(question, phrase)
    }

    fn choose(&self, question: &str, options: &[String]) -> Option<usize> {
        self.scripted.choose(question, options)
    }

    fn ask(&self, question: &str, secret: bool) -> Option<String> {
        self.scripted.ask(question, secret)
    }

    fn pause(&self) -> bool {
        self.scripted.pause()
    }

    fn wait(&self, wait: &Wait<'_>) -> Waited {
        let elapsed = self.scripted.wait(wait);
        match self.patience.get() {
            0 => Waited::Cancelled,
            left => {
                self.patience.set(left - 1);
                elapsed
            }
        }
    }

    fn open_link(&self, url: &str) {
        self.scripted.open_link(url);
    }

    fn progress(&self, event: Progress<'_>) {
        self.scripted.progress(event);
    }

    fn request(&self, message: &str) {
        self.requests.borrow_mut().push(message.to_string());
    }
}
