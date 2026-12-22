//! The terminal a command runs at: results on stdout, and stderr diagnostics such as progress,
//! prompts and errors.
//!
//! Everything but results goes to stderr, so stdout stays pipeable.

use crate::error::{Error, Problem};
use crate::output::{checks_json, checks_text, envelope, Check};
use crate::style::{self, span, Line, Mode, Role};
use crate::term;
use crate::wording::Commands;
use cmail::error::{Input, Step, Words};
use cmail::program::Program;
use serde_json::json;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

/// Stands for a space at which [`Ui::wrapped`] does not break a line. No text has this character.
const UNBROKEN: char = '\u{e000}';

/// The words of [`Commands`], each command kept on one line.
struct Whole<'a>(&'a Ui);

impl Words for Whole<'_> {
    fn step(&self, step: &Step) -> String {
        self.0.whole(&Commands(&self.0.options.program).step(step))
    }

    fn input(&self, input: Input) -> String {
        Commands(&self.0.options.program).input(input)
    }
}

#[derive(Debug)]
pub struct Options {
    pub json: bool,
    pub verbose: bool,
    pub quiet: bool,
    pub no_browser: bool,
    /// `cmail config set`, for usage hints.
    pub command: String,
    /// How messages name this program.
    pub program: Program,
    /// stderr and stdout are decided separately: stdout may be piped while stderr is a terminal.
    pub err: Mode,
    pub out: Mode,
}

/// What to print when an interrupt arrives (setup prints its recovery guide).
pub type InterruptHook = Box<dyn Fn(&Ui) + Send>;

/// Shared with the signal thread, which clears the progress line and runs the interrupt hook.
pub struct Ui {
    pub options: Options,
    /// Cells taken by the progress line now on screen (0: none).
    drawn: Mutex<usize>,
    /// Waiting notes already printed above a progress line.
    noted: Mutex<Vec<String>>,
    interrupted: Mutex<Option<InterruptHook>>,
}

/// `4m 10s`, `20m`, `45s`.
pub fn duration(seconds: u64) -> String {
    match (seconds / 60, seconds % 60) {
        (0, s) => format!("{s}s"),
        (m, 0) => format!("{m}m"),
        (m, s) => format!("{m}m {s}s"),
    }
}

/// `◷ activation  ■■■■······  4m 10s / 20m  pending`, fitted to one line shorter than
/// the width: the status goes first, then the meter shrinks, then goes.
pub fn progress_line(mode: &Mode, label: &str, elapsed: u64, limit: u64, status: &str) -> Line {
    let max = mode.width.saturating_sub(1);
    let time = format!("{} / {}", duration(elapsed), duration(limit));
    // The time always shows; a label too long for what is left is shortened.
    let label = style::truncate(label, max.saturating_sub(2 + 2 + style::width(&time)), mode.g().ellipsis);
    let label = label.as_str();
    let head = format!("{} {label}", mode.g().clock);
    let base = style::width(&head) + 2 + style::width(&time);
    let status_w = if status.is_empty() { 0 } else { 2 + style::width(status) };
    let with_status = base + status_w + 2 + 5 <= max;
    let used = base + if with_status { status_w } else { 0 };
    let cells = max.saturating_sub(used + 2).min(20);
    let value = (elapsed.min(limit) * 100).checked_div(limit).unwrap_or(100) as u8;
    let mut line = vec![span(Role::Dim, mode.g().clock), span(Role::Text, format!(" {label}  "))];
    if cells >= 5 {
        line.extend(style::meter_cells(mode, value, cells));
        line.push(span(Role::Text, "  "));
    }
    line.push(span(Role::Text, time));
    if with_status && !status.is_empty() {
        line.push(span(Role::Text, "  "));
        line.push(span(Role::Dim, status.to_string()));
    }
    line
}

impl Ui {
    pub fn new(options: Options) -> Ui {
        Ui { options, drawn: Mutex::new(0), noted: Mutex::default(), interrupted: Mutex::default() }
    }

    pub fn on_interrupt(&self, hook: Option<InterruptHook>) {
        *self.interrupted.lock().unwrap() = hook;
    }

    /// Run on the signal thread, just before the process ends.
    pub fn interrupt(&self) {
        self.clear_progress();
        if let Some(hook) = self.interrupted.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            hook(self);
        }
    }

    pub fn print(&self, text: &str) {
        self.clear_progress();
        print!("{text}");
        if !text.ends_with('\n') {
            println!();
        }
    }

    /// Print checks in the selected format; JSON goes in the command's envelope.
    pub fn print_checks(&self, command: &str, title: &str, checks: &[Check]) {
        if self.options.json {
            self.print(&envelope(command, json!({"checks": checks_json(checks)})));
        } else {
            self.print_check_list(title, checks);
        }
    }

    /// The checks for a reader. In a box a long command can be broken over several lines, so one that names
    /// its file or domain is also printed below it as it must be run.
    pub fn print_check_list(&self, title: &str, checks: &[Check]) {
        let Options { out, program, .. } = &self.options;
        let list = checks_text(out, title, checks, None);
        self.print(&list);
        if !out.styled || !program.is_unbroken() {
            return;
        }
        let names = |next: &str| next.contains(" --config") || next.contains(" --domain");
        let broken = |c: &&Check| names(&c.next) && !list.contains(&c.next);
        for check in checks.iter().filter(broken) {
            self.print(&format!("{}: {}", check.name, check.next));
        }
    }

    fn emit(&self, text: &str) {
        self.clear_progress();
        eprintln!("{text}");
    }

    /// Erase the progress line, if one is drawn, before anything else prints.
    pub fn clear_progress(&self) {
        let mut drawn = self.drawn.lock().unwrap();
        if *drawn > 0 {
            eprint!("\r{}\r", " ".repeat(*drawn));
            *drawn = 0;
        }
    }

    /// A progress line needs stderr to be a real terminal, whatever FORCE_COLOR says.
    fn progress_on(&self) -> bool {
        let c = &self.options;
        !c.quiet && c.err.styled && term::fd_is_tty(2)
    }

    /// Wait `seconds`. On a terminal, redraw one progress line every second instead of
    /// printing notes; elsewhere just sleep (callers print their own notes).
    pub fn wait(&self, label: &str, started: Instant, limit: u64, status: &str, seconds: u64) {
        if !self.progress_on() {
            term::sleep(seconds);
            return;
        }
        let mode = &self.options.err;
        for _ in 0..seconds {
            let line = progress_line(mode, label, started.elapsed().as_secs(), limit, status);
            let shown = style::paint_line(mode, &line, mode.width.saturating_sub(1));
            let mut drawn = self.drawn.lock().unwrap();
            let used = style::line_width(&line);
            eprint!("\r{shown}{}", " ".repeat(drawn.saturating_sub(used)));
            *drawn = used.max(*drawn);
            drop(drawn);
            term::sleep(1);
        }
    }

    /// A routine waiting note. With a progress line on screen each distinct note prints
    /// once (agents reading a pseudo-terminal log still see it), not on every recheck.
    pub fn wait_note(&self, message: &str) {
        if self.progress_on() {
            let mut shown = self.noted.lock().unwrap();
            if shown.iter().any(|m| m == message) {
                return;
            }
            shown.push(message.to_string());
        }
        self.note(message);
    }

    /// Wrap `text` for a styled stderr, continuing each line under the text after a
    /// `prefix` that is `indent` cells wide.
    fn wrapped(&self, text: &str, indent: usize) -> String {
        let c = &self.options;
        if !c.err.styled {
            return text.replace(UNBROKEN, " ");
        }
        // Too little room beside the prefix: continue at the left edge instead.
        let indent = if c.err.width.saturating_sub(indent) < 16 { 0 } else { indent };
        let room = c.err.width.saturating_sub(indent).max(1);
        // Words (URLs, paths, commands) stay whole so they can be copied.
        let lines: Vec<String> = text.split('\n').flat_map(|part| style::wrap_words(part, room)).collect();
        lines.join(&format!("\n{}", " ".repeat(indent))).replace(UNBROKEN, " ")
    }

    fn mark(&self, role: Role, glyph: &str) -> String {
        self.options.err.paint(role, glyph)
    }

    /// Routine progress (suppressed by --quiet).
    pub fn log(&self, message: &str) {
        if !self.options.quiet {
            self.emit(&format!("{} {message}", self.mark(Role::Border, "==>")));
        }
    }

    pub fn ok(&self, message: &str) {
        if !self.options.quiet {
            self.emit(&format!(" {} {message}", self.mark(Role::Low, self.options.err.g().ok)));
        }
    }

    /// Warnings always print: they ask the user to act or explain a risk.
    pub fn warn(&self, message: &str) {
        self.emit(&format!(" {} {message}", self.mark(Role::Mid, self.options.err.g().warn)));
    }

    pub fn note(&self, message: &str) {
        if !self.options.quiet {
            self.emit(&self.options.err.paint(Role::Dim, &format!("    {message}")));
        }
    }

    /// Header of a named step.
    pub fn step(&self, title: &str) {
        if !self.options.quiet {
            let rule = self.options.err.g().rule;
            self.emit(&format!("\n{}", self.options.err.paint(Role::Border, &format!("{rule} {title} {rule}"))));
        }
    }

    /// A numbered step: `── step 3/9 · Cloudflare API token ──`.
    pub fn step_of(&self, n: usize, total: usize, title: &str) {
        if !self.options.quiet {
            let c = &self.options;
            let rule = c.err.g().rule;
            let sep = c.err.g().sep;
            let place = c.err.paint(Role::Border, &format!("{rule} step {n}/{total}{sep}"));
            self.emit(&format!(
                "\n{place}{}{}",
                c.err.paint(Role::Title, title),
                c.err.paint(Role::Border, &format!(" {rule}"))
            ));
        }
    }

    /// Text printed even with --quiet (instructions the user must act on).
    pub fn always(&self, text: &str) {
        self.clear_progress();
        eprint!("{text}");
    }

    pub fn verbose(&self, message: &str) {
        if self.options.verbose {
            self.emit(message);
        }
    }

    fn question(&self, text: &str) {
        self.clear_progress();
        eprint!("{} {text}", self.mark(Role::Mid, " ?"));
    }

    /// `[y/N]` question on the terminal; anything but y/yes declines.
    pub fn confirm(&self, text: &str) -> bool {
        self.question(&format!("{text} [y/N] "));
        matches!(term::read_line().map(|a| a.to_ascii_lowercase()).as_deref(), Some("y" | "yes"))
    }

    /// What the user typed when asked for `phrase`; `None` without a terminal or when input ends.
    pub fn type_phrase(&self, text: &str, phrase: &str) -> Option<String> {
        if !term::stdin_is_tty() {
            self.warn("payment approval must be typed at an interactive terminal — nothing was charged");
            return None;
        }
        self.question(&format!("{text}\n    Type {phrase} to approve this charge (anything else cancels): "));
        term::read_line()
    }

    /// Ask for a number from 1 to `count`; anything else is `None`.
    pub fn choose(&self, text: &str, count: usize) -> Option<usize> {
        self.question(&format!("{text} [1-{count}] "));
        term::read_line()?.trim().parse().ok().filter(|n| (1..=count).contains(n))
    }

    /// Ask for one value; `None` when input ends.
    pub fn ask(&self, text: &str, secret: bool) -> Option<String> {
        self.question(&format!("{text}: "));
        if secret {
            let value = term::read_secret();
            eprintln!();
            value
        } else {
            term::read_line()
        }
    }

    pub fn pause(&self) -> bool {
        self.clear_progress();
        eprint!("{} ", self.options.err.paint(Role::Dim, "… press Enter to continue"));
        term::read_line().is_some()
    }

    /// Best-effort browser open; the URL is always printed for manual opening.
    pub fn open_url(&self, url: &str) {
        self.clear_progress();
        eprintln!("Open: {url}");
        if self.options.no_browser {
            return;
        }
        let quiet = |mut command: std::process::Command| {
            let _ = command
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        };
        if let Some(browser) = std::env::var_os("BROWSER").filter(|b| !b.is_empty()) {
            let mut command = std::process::Command::new(browser);
            command.arg(url);
            quiet(command);
            return;
        }
        let opener = if cfg!(target_os = "macos") {
            Some("open")
        } else {
            ["xdg-open", "wslview"].into_iter().find(|tool| crate::find_in_path(tool).is_some())
        };
        if let Some(opener) = opener {
            let mut command = std::process::Command::new(opener);
            command.arg(url);
            quiet(command);
            term::sleep(1);
        }
    }

    /// A failure and its next step in the words of the command line.
    fn worded(&self, problem: &Problem) -> String {
        Commands(&self.options.program).sentence(problem)
    }

    /// [`Ui::worded`] for [`Ui::wrapped`], which then keeps each command on one line.
    fn worded_whole(&self, problem: &Problem) -> String {
        Commands(&self.options.program).sentence_in(&Whole(self), problem)
    }

    /// `command` so that a wrapped error keeps it on one line: a line break in it, or in a quoted path,
    /// would make it another command. Messages for the default file wrap as they always did.
    pub fn whole(&self, command: &str) -> String {
        if !self.options.program.is_unbroken() {
            return command.into();
        }
        command.replace(' ', &UNBROKEN.to_string())
    }

    /// Print a failure on stderr and return its exit code.
    pub fn report(&self, error: &Error) -> i32 {
        let c = &self.options;
        let bad = c.err.paint(Role::High, &format!("{} ", c.err.g().bad));
        let strong = |text: &str| c.err.paint(Role::High, &c.err.paint(Role::Title, text));
        let hint = |text: &str| self.emit(&c.err.paint(Role::Dim, &format!("hint: {}", self.wrapped(text, 6))));
        let lead = |word: &str| style::width(c.err.g().bad) + 1 + style::width(word) + 1;
        match error {
            Error::Usage(problem) => {
                let message = self.worded_whole(problem);
                self.emit(&format!("{bad}{} {}", strong("cmail:"), self.wrapped(&message, lead("cmail:"))));
                let command = if c.command.is_empty() { String::new() } else { format!("{} ", c.command) };
                hint(&format!("cmail {command}--help"));
            }
            Error::Config(problem) => self.print_config_error(problem),
            Error::Fail(problem) | Error::Cancelled(problem) => {
                let message = self.worded_whole(problem);
                self.emit(&format!("{bad}{} {}", strong("error:"), self.wrapped(&message, lead("error:"))))
            }
            Error::Pending(_, problem) => self.warn(&self.worded(problem)),
            Error::Exit(_) => {}
        }
        error.code()
    }

    /// Configuration problems: printed where the old `config_error` printed them.
    pub fn print_config_error(&self, problem: &Problem) {
        self.print_input_error(&self.worded_whole(problem), "correct the private config locally (cmail config --help)");
    }

    /// An invalid-input failure (exit 3) with the hint that fits it.
    pub fn print_input_error(&self, message: &str, hint: &str) {
        let c = &self.options;
        let bad = c.err.paint(Role::High, &format!("{} ", c.err.g().bad));
        let lead = style::width(c.err.g().bad) + 1 + style::width("cmail:") + 1;
        self.emit(&format!("{bad}{} {}", c.err.paint(Role::Title, "cmail:"), self.wrapped(message, lead)));
        self.emit(&c.err.paint(Role::Dim, &format!("hint: {}", self.wrapped(hint, 6))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::{Glyphs, Tier};

    fn text(line: &Line) -> String {
        line.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn durations() {
        assert_eq!(duration(45), "45s");
        assert_eq!(duration(1200), "20m");
        assert_eq!(duration(250), "4m 10s");
    }

    #[test]
    fn progress_line_fits_and_drops_status_first() {
        let mode = |width| Mode { styled: true, tier: Tier::None, glyphs: Glyphs::Unicode, width };
        assert_eq!(
            text(&progress_line(&mode(80), "activation", 250, 1200, "pending")),
            format!("◷ activation  {}{}  4m 10s / 20m  pending", "■".repeat(4), "·".repeat(16))
        );
        for width in [20, 24, 30, 40, 60, 80] {
            let line = text(&progress_line(&mode(width), "destination verification", 250, 1200, "unverified"));
            assert!(style::width(&line) < width, "{width}: {line}");
            assert!(line.contains("4m 10s / 20m"), "{width}: {line}");
        }
        let narrow = text(&progress_line(&mode(40), "activation", 250, 1200, "pending"));
        assert!(style::width(&narrow) < 40 && narrow.contains("4m 10s / 20m"), "{narrow}");
        let ascii = Mode { glyphs: Glyphs::Ascii, ..mode(80) };
        assert!(text(&progress_line(&ascii, "dmarc", 0, 60, "")).is_ascii());
    }
}
