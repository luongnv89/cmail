//! The command line's answers to [`Prompts`]: questions on stderr, replies from stdin.

use crate::ui::Ui;
use cmail::error::Problem;
use cmail::prompt::{Progress, Prompts, Wait, Waited};

fn numbered(options: &[String]) -> String {
    options.iter().enumerate().map(|(i, option)| format!("  {}) {option}\n", i + 1)).collect()
}

impl Prompts for Ui {
    fn confirm(&self, question: &str) -> bool {
        Ui::confirm(self, question)
    }

    fn type_phrase(&self, question: &str, phrase: &str) -> Option<String> {
        Ui::type_phrase(self, question, phrase)
    }

    fn choose(&self, question: &str, options: &[String]) -> Option<usize> {
        self.always(&numbered(options));
        Ui::choose(self, question, options.len()).map(|number| number - 1)
    }

    fn ask(&self, question: &str, secret: bool) -> Option<String> {
        Ui::ask(self, question, secret)
    }

    fn ask_valid(&self, question: &str, wrong: &dyn Fn(&str) -> Option<String>) -> Option<String> {
        Ui::ask_valid(self, question, wrong)
    }

    fn choose_one(&self, question: &str, options: &[String]) -> Option<usize> {
        self.always(&numbered(options));
        Ui::choose_one(self, question, options.len()).map(|number| number - 1)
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

    /// [`Ui::open_url`] needs `BROWSER`, macOS or one of these programs.
    fn opens_links(&self) -> bool {
        let chosen = std::env::var_os("BROWSER").is_some_and(|browser| !browser.is_empty());
        let found = || ["xdg-open", "wslview"].into_iter().any(|tool| crate::find_in_path(tool).is_some());
        !self.options.no_browser && (chosen || cfg!(target_os = "macos") || found())
    }

    fn progress(&self, event: Progress<'_>) {
        // Lines that can name a next step are worded here, as errors are in `Ui::report`.
        let worded = |problem: &Problem| self.worded_whole(problem);
        match event {
            Progress::Step { title, place: Some((n, total)) } => self.step_of(n, total, title),
            Progress::Step { title, place: None } => self.step(title),
            Progress::Info(text) => self.log(text),
            Progress::Done(text) => self.ok(text),
            Progress::Note(problem) => self.note(&worded(problem)),
            Progress::Waiting(text) => self.wait_note(text),
            Progress::Warn(problem) => self.warn(&worded(problem)),
            Progress::Text(text) => self.always(text),
            Progress::Result(problem) => self.result(&worded(problem)),
        }
    }

    fn request(&self, message: &str) {
        self.verbose(message);
    }
}
