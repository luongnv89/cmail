//! What one run of a command carries: who to tell, how long to wait, and how far it got.
//!
//! Every run gets its own [`Context`], so one process can run several at once. State that belongs
//! to a run lives here or in the program's [`Prompts`], never in a `static`.

use crate::error::{Error, Problem, Result};
use crate::prompt::{Progress, Prompts, Wait, Waited};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

/// Numbered steps of `cmail setup`.
pub const SETUP_STEPS: usize = 9;

pub struct Context<'a> {
    pub prompts: &'a dyn Prompts,
    /// How long one request to a provider may take, in seconds.
    pub timeout: u32,
    /// The option that changes `timeout`, for the advice after a request that reached it; `None` for a program
    /// that has none.
    pub timeout_option: Option<&'static str>,
    /// How long one wait for something outside cmail may take in all, in seconds.
    pub wait_timeout: u64,
    /// Where to look for a tool such as `gddy` after PATH. The app fills it: opened from Finder, it
    /// does not get the PATH a shell would give it. Empty by default, so PATH alone counts.
    pub tool_dirs: Vec<PathBuf>,
    /// Report what an external tool prints as lines of the run instead of on stderr, for a program
    /// without a terminal. Off by default.
    pub capture_tool_output: bool,
    trail: Arc<Trail>,
    /// The warnings reported so far, so a program can attach them to what they belong to.
    warnings: Mutex<Vec<String>>,
}

/// How far a run has come with the nameservers of its domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nameservers {
    /// No nameserver step yet, or one that sent no change.
    NotReached,
    /// The GoDaddy update was reached, so they may have changed.
    Update,
    /// The user changes them at the registrar; cmail never does.
    Manual,
}

/// How far a run got, for recovery guidance. It is shared, so that another thread can read it
/// when the run is interrupted.
pub struct Trail {
    started: Instant,
    reached: Mutex<(String, Nameservers)>,
    /// How many [`Writing`] there are.
    writing: AtomicUsize,
    /// A change was sent, and whether it was made is not known.
    unknown: AtomicBool,
}

/// A change was sent to a provider, or is about to be, and is not confirmed until this is dropped.
pub(crate) struct Writing(Arc<Trail>);

impl Drop for Writing {
    fn drop(&mut self) {
        self.0.writing.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Trail {
    fn reached(&self) -> MutexGuard<'_, (String, Nameservers)> {
        self.reached.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The step the run is at, or `startup`.
    pub fn step(&self) -> String {
        match self.reached().0.as_str() {
            "" => "startup".into(),
            step => step.to_string(),
        }
    }

    pub fn nameservers(&self) -> Nameservers {
        self.reached().1
    }

    /// Whether the outcome of a change would be unknown if the run ended now.
    pub fn is_writing(&self) -> bool {
        self.writing.load(Ordering::SeqCst) > 0
    }

    /// Whether a change was sent to a provider that did not answer, failed, or does not read back as changed: it may
    /// have been made, so what was read before it can be out of date.
    pub fn outcome_unknown(&self) -> bool {
        self.unknown.load(Ordering::SeqCst)
    }

    pub(crate) fn set_outcome_unknown(&self, unknown: bool) {
        self.unknown.store(unknown, Ordering::SeqCst);
    }

    pub fn elapsed_seconds(&self) -> u64 {
        self.started.elapsed().as_secs()
    }
}

impl<'a> Context<'a> {
    /// A run that starts now, with the default time limits.
    pub fn new(prompts: &'a dyn Prompts) -> Context<'a> {
        let reached = Mutex::new((String::new(), Nameservers::NotReached));
        let trail = Arc::new(Trail {
            started: Instant::now(),
            reached,
            writing: AtomicUsize::new(0),
            unknown: AtomicBool::new(false),
        });
        Context {
            prompts,
            timeout: 30,
            timeout_option: None,
            wait_timeout: 1200,
            tool_dirs: Vec::new(),
            capture_tool_output: false,
            trail,
            warnings: Mutex::new(Vec::new()),
        }
    }

    pub fn trail(&self) -> &Arc<Trail> {
        &self.trail
    }

    /// Mark a change as not confirmed for as long as the caller keeps the result.
    pub(crate) fn writing(&self) -> Writing {
        self.trail.writing.fetch_add(1, Ordering::SeqCst);
        Writing(Arc::clone(&self.trail))
    }

    /// Start a named step; recovery guidance reports the step a run stopped at.
    pub fn step(&self, title: &str) {
        self.step_silently(title);
        self.prompts.progress(Progress::Step { title, place: None });
    }

    /// Start step `n` of `total`. Recovery still reports the title.
    pub fn step_of(&self, n: usize, total: usize, title: &str) {
        self.step_silently(title);
        self.prompts.progress(Progress::Step { title, place: Some((n, total)) });
    }

    /// Record the step for recovery guidance without announcing it.
    pub fn step_silently(&self, title: &str) {
        self.trail.reached().0 = title.to_string();
    }

    pub fn reached_nameservers(&self, nameservers: Nameservers) {
        self.trail.reached().1 = nameservers;
    }

    pub fn info(&self, message: &str) {
        self.prompts.progress(Progress::Info(message));
    }

    pub fn done(&self, message: &str) {
        self.prompts.progress(Progress::Done(message));
    }

    pub fn note(&self, problem: impl Into<Problem>) {
        let problem = problem.into();
        self.prompts.progress(Progress::Note(&problem));
    }

    pub fn waiting(&self, message: &str) {
        self.prompts.progress(Progress::Waiting(message));
    }

    pub fn warn(&self, problem: impl Into<Problem>) {
        let problem = problem.into();
        // The hint a program attaches to what a failed read was missing keeps the message as
        // written; a next step in it is worded where the line itself is shown.
        self.warnings.lock().unwrap_or_else(PoisonError::into_inner).push(problem.message.clone());
        self.prompts.progress(Progress::Warn(&problem));
    }

    /// How many warnings the run has reported, as a mark for [`Context::warnings_since`].
    pub fn warnings_mark(&self) -> usize {
        self.warnings.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    /// The warnings reported since `mark`, so a program can show them beside what they belong to,
    /// such as the token permission a failed read was missing.
    pub fn warnings_since(&self, mark: usize) -> Vec<String> {
        self.warnings.lock().unwrap_or_else(PoisonError::into_inner)[mark..].to_vec()
    }

    pub fn text(&self, text: &str) {
        self.prompts.progress(Progress::Text(text));
    }

    pub fn result(&self, problem: impl Into<Problem>) {
        let problem = problem.into();
        self.prompts.progress(Progress::Result(&problem));
    }

    /// Stop here with [`Error::Cancelled`] if the user asked to stop. Call it only where stopping
    /// leaves nothing half done: never between a change and the save that records it.
    pub fn check(&self) -> Result<()> {
        if !self.prompts.cancelled() {
            return Ok(());
        }
        let step = self.trail.step();
        let problem = Problem::new(format!(
            "stopped after step \"{step}\"; nothing more was sent, and what earlier steps saved is kept"
        ));
        Err(Error::Cancelled(problem))
    }

    /// Wait `seconds` of a wait that began at `started` and may take `wait_timeout` in all.
    /// When the user stops it the run ends here with [`Error::Cancelled`]: pass the error on, so
    /// that nothing more is checked or changed.
    pub fn wait(&self, label: &str, started: Instant, status: &str, seconds: u64) -> Result<()> {
        match self.prompts.wait(&Wait { label, status, started, limit: self.wait_timeout, seconds }) {
            Waited::Elapsed => Ok(()),
            Waited::Cancelled => Err(Error::Cancelled(format!("stopped waiting for {label}").into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Prompts that record the warnings a run reports.
    struct Recorder(Mutex<Vec<String>>);

    impl Prompts for Recorder {
        fn confirm(&self, _: &str) -> bool {
            false
        }
        fn type_phrase(&self, _: &str, _: &str) -> Option<String> {
            None
        }
        fn choose(&self, _: &str, _: &[String]) -> Option<usize> {
            None
        }
        fn ask(&self, _: &str, _: bool) -> Option<String> {
            None
        }
        fn pause(&self) -> bool {
            false
        }
        fn wait(&self, _: &Wait<'_>) -> Waited {
            Waited::Elapsed
        }
        fn open_link(&self, _: &str) {}
        fn progress(&self, event: Progress<'_>) {
            if let Progress::Warn(text) = event {
                self.0.lock().unwrap().push(text.to_string());
            }
        }
    }

    #[test]
    fn warnings_are_recorded_so_a_program_can_attach_them_to_what_they_belong_to() {
        let recorder = Recorder(Mutex::new(Vec::new()));
        let ctx = Context::new(&recorder);
        assert_eq!(ctx.warnings_mark(), 0);
        assert_eq!(ctx.warnings_since(0), Vec::<String>::new());
        ctx.warn("first hint");
        ctx.info("routine progress is not a warning");
        let mark = ctx.warnings_mark();
        ctx.warn("second hint");
        assert_eq!(ctx.warnings_since(mark), ["second hint"]);
        assert_eq!(ctx.warnings_since(0), ["first hint", "second hint"]);
        // The run still reports each warning as it happens.
        assert_eq!(recorder.0.lock().unwrap().as_slice(), ["first hint", "second hint"]);
    }
}
