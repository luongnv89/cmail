//! The command line's answers to [`Prompts`]: questions on stderr, replies from stdin.

use crate::ui::Ui;
use crate::wording::Commands;
use cmail::error::Problem;
use cmail::prompt::{Progress, Prompts, Wait, Waited};

impl Prompts for Ui {
    fn confirm(&self, question: &str) -> bool {
        Ui::confirm(self, question)
    }

    fn type_phrase(&self, question: &str, phrase: &str) -> Option<String> {
        Ui::type_phrase(self, question, phrase)
    }

    fn choose(&self, question: &str, options: &[String]) -> Option<usize> {
        let list: String = options.iter().enumerate().map(|(i, option)| format!("  {}) {option}\n", i + 1)).collect();
        self.always(&list);
        Ui::choose(self, question, options.len()).map(|number| number - 1)
    }

    fn ask(&self, question: &str, secret: bool) -> Option<String> {
        Ui::ask(self, question, secret)
    }

    fn pause(&self) -> bool {
        Ui::pause(self)
    }

    /// Ctrl-C ends the whole process, so a wait here is never cancelled on its own.
    fn wait(&self, wait: &Wait<'_>) -> Waited {
        Ui::wait(self, wait.label, wait.started, wait.limit, wait.status, wait.seconds);
        Waited::Elapsed
    }

    fn open_link(&self, url: &str) {
        self.open_url(url);
    }

    fn progress(&self, event: Progress<'_>) {
        // Lines that can name a next step are worded here, as errors are in `Ui::report`.
        let worded = |problem: &Problem| problem.sentence(&Commands(&self.options.program));
        match event {
            Progress::Step { title, place: Some((n, total)) } => self.step_of(n, total, title),
            Progress::Step { title, place: None } => self.step(title),
            Progress::Info(text) => self.log(text),
            Progress::Done(text) => self.ok(text),
            Progress::Note(problem) => self.note(&worded(problem)),
            Progress::Waiting(text) => self.wait_note(text),
            Progress::Warn(problem) => self.warn(&worded(problem)),
            Progress::Text(text) => self.always(text),
            Progress::Result(problem) => self.print(&worded(problem)),
        }
    }

    fn request(&self, message: &str) {
        self.verbose(message);
    }
}
