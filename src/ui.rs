//! Process-wide options and stderr diagnostics: progress, prompts, errors.
//!
//! Results go to stdout through `output`; everything here writes to stderr so
//! stdout stays pipeable.

use crate::error::Error;
use crate::style::{self, span, Line, Mode, Role};
use crate::term;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

#[derive(Debug)]
pub struct Ctx {
    pub json: bool,
    pub timeout: u32,
    pub wait_timeout: u64,
    pub verbose: bool,
    pub quiet: bool,
    pub no_browser: bool,
    /// `cmail config set`, for usage hints.
    pub command: String,
    /// stderr and stdout are decided separately: stdout may be piped while stderr is a terminal.
    pub err: Mode,
    pub out: Mode,
}

/// Numbered steps of `cmail setup`.
pub const SETUP_STEPS: usize = 9;

static CTX: OnceLock<Ctx> = OnceLock::new();
static STEP: Mutex<String> = Mutex::new(String::new());
/// Cells taken by the progress line now on screen (0: none).
static PROGRESS: Mutex<usize> = Mutex::new(0);

pub fn init(ctx: Ctx) {
    let _ = CTX.set(ctx);
}

pub fn ctx() -> &'static Ctx {
    CTX.get_or_init(|| Ctx {
        json: false,
        timeout: 30,
        wait_timeout: 1200,
        verbose: false,
        quiet: false,
        no_browser: false,
        command: String::new(),
        err: Mode::plain(),
        out: Mode::plain(),
    })
}

fn emit(text: &str) {
    clear_progress();
    eprintln!("{text}");
}

/// Erase the progress line, if one is drawn, before anything else prints.
pub fn clear_progress() {
    let mut drawn = PROGRESS.lock().unwrap();
    if *drawn > 0 {
        eprint!("\r{}\r", " ".repeat(*drawn));
        *drawn = 0;
    }
}

/// A progress line needs stderr to be a real terminal, whatever FORCE_COLOR says.
fn progress_on() -> bool {
    let c = ctx();
    !c.quiet && c.err.styled && term::fd_is_tty(2)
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

/// Wait `seconds`. On a terminal, redraw one progress line every second instead of
/// printing notes; elsewhere just sleep (callers print their own notes).
pub fn wait(label: &str, started: Instant, limit: u64, status: &str, seconds: u64) {
    if !progress_on() {
        term::sleep(seconds);
        return;
    }
    let mode = &ctx().err;
    for _ in 0..seconds {
        let line = progress_line(mode, label, started.elapsed().as_secs(), limit, status);
        let shown = style::paint_line(mode, &line, mode.width.saturating_sub(1));
        let mut drawn = PROGRESS.lock().unwrap();
        let used = style::line_width(&line);
        eprint!("\r{shown}{}", " ".repeat(drawn.saturating_sub(used)));
        *drawn = used.max(*drawn);
        drop(drawn);
        term::sleep(1);
    }
}

/// A routine waiting note. With a progress line on screen each distinct note prints
/// once (agents reading a pseudo-terminal log still see it), not on every recheck.
pub fn wait_note(message: &str) {
    static SHOWN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    if progress_on() {
        let mut shown = SHOWN.lock().unwrap();
        if shown.iter().any(|m| m == message) {
            return;
        }
        shown.push(message.to_string());
    }
    note(message);
}

/// Wrap `text` for a styled stderr, continuing each line under the text after a
/// `prefix` that is `indent` cells wide.
fn wrapped(text: &str, indent: usize) -> String {
    let c = ctx();
    if !c.err.styled {
        return text.to_string();
    }
    // Too little room beside the prefix: continue at the left edge instead.
    let indent = if c.err.width.saturating_sub(indent) < 16 { 0 } else { indent };
    let room = c.err.width.saturating_sub(indent).max(1);
    // Words (URLs, paths, commands) stay whole so they can be copied.
    let lines: Vec<String> = text.split('\n').flat_map(|part| style::wrap_words(part, room)).collect();
    lines.join(&format!("\n{}", " ".repeat(indent)))
}

fn mark(role: Role, glyph: &str) -> String {
    ctx().err.paint(role, glyph)
}

/// Routine progress (suppressed by --quiet).
pub fn log(message: &str) {
    if !ctx().quiet {
        emit(&format!("{} {message}", mark(Role::Border, "==>")));
    }
}

pub fn ok(message: &str) {
    if !ctx().quiet {
        emit(&format!(" {} {message}", mark(Role::Low, ctx().err.g().ok)));
    }
}

/// Warnings always print: they ask the user to act or explain a risk.
pub fn warn(message: &str) {
    emit(&format!(" {} {message}", mark(Role::Mid, ctx().err.g().warn)));
}

pub fn note(message: &str) {
    if !ctx().quiet {
        emit(&ctx().err.paint(Role::Dim, &format!("    {message}")));
    }
}

/// Start a named workflow step; setup recovery reports the step it stopped at.
pub fn step(title: &str) {
    *STEP.lock().unwrap() = title.to_string();
    if !ctx().quiet {
        let rule = ctx().err.g().rule;
        emit(&format!("\n{}", ctx().err.paint(Role::Border, &format!("{rule} {title} {rule}"))));
    }
}

/// A numbered step: `── step 3/9 · Cloudflare API token ──`. Recovery still reports the title.
pub fn step_of(n: usize, total: usize, title: &str) {
    *STEP.lock().unwrap() = title.to_string();
    if !ctx().quiet {
        let c = ctx();
        let rule = c.err.g().rule;
        let sep = c.err.g().sep;
        let place = c.err.paint(Role::Border, &format!("{rule} step {n}/{total}{sep}"));
        emit(&format!(
            "\n{place}{}{}",
            c.err.paint(Role::Title, title),
            c.err.paint(Role::Border, &format!(" {rule}"))
        ));
    }
}

/// Record the step for recovery guidance without printing a header.
pub fn step_silently(title: &str) {
    *STEP.lock().unwrap() = title.to_string();
}

pub fn current_step() -> String {
    let step = STEP.lock().unwrap().clone();
    if step.is_empty() {
        "startup".into()
    } else {
        step
    }
}

/// Text printed even with --quiet (instructions the user must act on).
pub fn always(text: &str) {
    clear_progress();
    eprint!("{text}");
}

pub fn verbose(message: &str) {
    if ctx().verbose {
        emit(message);
    }
}

fn question(text: &str) {
    clear_progress();
    eprint!("{} {text}", mark(Role::Mid, " ?"));
}

/// `[y/N]` question on the terminal; anything but y/yes declines.
pub fn confirm(text: &str) -> bool {
    question(&format!("{text} [y/N] "));
    matches!(term::read_line().map(|a| a.to_ascii_lowercase()).as_deref(), Some("y" | "yes"))
}

/// Typed approval for any charge: no flag or environment variable skips it.
pub fn confirm_payment(text: &str, phrase: &str) -> bool {
    type_phrase(text, phrase).as_deref() == Some(phrase)
}

/// What the user typed when asked for `phrase`; `None` without a terminal or when input ends.
pub fn type_phrase(text: &str, phrase: &str) -> Option<String> {
    if !term::stdin_is_tty() {
        warn("payment approval must be typed at an interactive terminal — nothing was charged");
        return None;
    }
    question(&format!("{text}\n    Type {phrase} to approve this charge (anything else cancels): "));
    term::read_line()
}

/// Ask for a number from 1 to `count`; anything else is `None`.
pub fn choose(text: &str, count: usize) -> Option<usize> {
    question(&format!("{text} [1-{count}] "));
    term::read_line()?.trim().parse().ok().filter(|n| (1..=count).contains(n))
}

/// Ask for one value; `None` when input ends.
pub fn ask(text: &str, secret: bool) -> Option<String> {
    question(&format!("{text}: "));
    if secret {
        let value = term::read_secret();
        eprintln!();
        value
    } else {
        term::read_line()
    }
}

pub fn pause() -> bool {
    clear_progress();
    eprint!("{} ", ctx().err.paint(Role::Dim, "… press Enter to continue"));
    term::read_line().is_some()
}

/// Best-effort browser open; the URL is always printed for manual opening.
pub fn open_url(url: &str) {
    clear_progress();
    eprintln!("Open: {url}");
    if ctx().no_browser {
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

/// Print a failure on stderr and return its exit code.
pub fn report(error: &Error) -> i32 {
    let c = ctx();
    let bad = c.err.paint(Role::High, &format!("{} ", c.err.g().bad));
    let strong = |text: &str| c.err.paint(Role::High, &c.err.paint(Role::Title, text));
    let hint = |text: &str| emit(&c.err.paint(Role::Dim, &format!("hint: {}", wrapped(text, 6))));
    let lead = |word: &str| style::width(c.err.g().bad) + 1 + style::width(word) + 1;
    match error {
        Error::Usage(message) => {
            emit(&format!("{bad}{} {}", strong("cmail:"), wrapped(message, lead("cmail:"))));
            let command = if c.command.is_empty() { String::new() } else { format!("{} ", c.command) };
            hint(&format!("cmail {command}--help"));
        }
        Error::Config(message) => print_config_error(message),
        Error::Fail(message) => emit(&format!("{bad}{} {}", strong("error:"), wrapped(message, lead("error:")))),
        Error::Exit(_) => {}
    }
    error.code()
}

/// Configuration problems: printed where the old `config_error` printed them.
pub fn print_config_error(message: &str) {
    print_input_error(message, "correct the private config locally (cmail config --help)");
}

/// An invalid-input failure (exit 3) with the hint that fits it.
pub fn print_input_error(message: &str, hint: &str) {
    let c = ctx();
    let bad = c.err.paint(Role::High, &format!("{} ", c.err.g().bad));
    let lead = style::width(c.err.g().bad) + 1 + style::width("cmail:") + 1;
    emit(&format!("{bad}{} {}", c.err.paint(Role::Title, "cmail:"), wrapped(message, lead)));
    emit(&c.err.paint(Role::Dim, &format!("hint: {}", wrapped(hint, 6))));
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
