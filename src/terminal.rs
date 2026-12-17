//! The command line's answers to [`Prompts`]: questions on stderr, replies from stdin.

use crate::{output, ui};
use cmail::prompt::{Progress, Prompts, Wait, Waited};

pub struct Terminal;

impl Prompts for Terminal {
    fn confirm(&self, question: &str) -> bool {
        ui::confirm(question)
    }

    fn type_phrase(&self, question: &str, phrase: &str) -> Option<String> {
        ui::type_phrase(question, phrase)
    }

    fn choose(&self, question: &str, options: &[String]) -> Option<usize> {
        let list: String = options.iter().enumerate().map(|(i, option)| format!("  {}) {option}\n", i + 1)).collect();
        ui::always(&list);
        ui::choose(question, options.len()).map(|number| number - 1)
    }

    fn ask(&self, question: &str, secret: bool) -> Option<String> {
        ui::ask(question, secret)
    }

    fn pause(&self) -> bool {
        ui::pause()
    }

    /// Ctrl-C ends the whole process, so a wait here is never cancelled on its own.
    fn wait(&self, wait: &Wait<'_>) -> Waited {
        ui::wait(wait.label, wait.started, wait.limit, wait.status, wait.seconds);
        Waited::Elapsed
    }

    fn open_link(&self, url: &str) {
        ui::open_url(url);
    }

    fn progress(&self, event: Progress<'_>) {
        match event {
            Progress::Step { title, place: Some((n, total)) } => ui::step_of(n, total, title),
            Progress::Step { title, place: None } => ui::step(title),
            Progress::Info(text) => ui::log(text),
            Progress::Done(text) => ui::ok(text),
            Progress::Note(text) => ui::note(text),
            Progress::Waiting(text) => ui::wait_note(text),
            Progress::Warn(text) => ui::warn(text),
            Progress::Text(text) => ui::always(text),
            Progress::Result(text) => output::print(text),
        }
    }
}
