//! Result rendering on stdout: JSON envelopes, check lists, and plain records.

use crate::style::{self, boxed, clean, span, Level, Mode, Role};
use crate::ui;
use serde_json::{json, Value};

/// `{schema_version:1, command, data}` on one line.
pub fn envelope(command: &str, data: Value) -> String {
    json!({"schema_version": 1, "command": command, "data": data}).to_string()
}

pub fn print(text: &str) {
    ui::clear_progress();
    print!("{text}");
    if !text.ends_with('\n') {
        println!();
    }
}

/// One tab-separated record with escaped fields.
pub fn record(fields: &[&str]) -> String {
    fields.iter().map(|f| clean(f, true)).collect::<Vec<_>>().join("\t")
}

#[derive(Clone, Debug)]
pub struct Check {
    pub name: String,
    pub state: String,
    pub message: String,
    pub next: String,
}

pub fn check(name: &str, state: &str, message: &str, next: &str) -> Check {
    Check { name: name.into(), state: state.into(), message: message.into(), next: next.into() }
}

pub fn level(state: &str) -> Level {
    match state {
        "pass" | "ready" => Level::Ok,
        "fail" | "blocked" => Level::Bad,
        _ => Level::Warn,
    }
}

pub fn checks_json(checks: &[Check]) -> Value {
    Value::Array(
        checks
            .iter()
            .map(|c| json!({"name": c.name, "state": c.state, "message": c.message, "next": c.next}))
            .collect(),
    )
}

/// Boxed check list for terminals; `name state message next` records otherwise.
pub fn checks_text(mode: &Mode, title: &str, checks: &[Check], footer_extra: Option<String>) -> String {
    if !mode.styled {
        let mut out: String = checks.iter().map(|c| record(&[&c.name, &c.state, &c.message, &c.next]) + "\n").collect();
        if let Some(extra) = footer_extra {
            out.push_str(&record(&["elapsed", &extra]));
            out.push('\n');
        }
        return out;
    }
    // Guidance is what the user acts on, so messages wrap and are never cut.
    let room = style::room(mode);
    let counts = [Level::Ok, Level::Warn, Level::Bad].map(|l| checks.iter().filter(|c| level(&c.state) == l).count());
    let mut lines = style::tally_lines(mode, None, counts, "ok", room);
    let state_w = checks.iter().map(|c| style::width(&c.state)).max().unwrap_or(0) + 2;
    let name_w = checks.iter().map(|c| style::width(&clean(&c.name, false))).max().unwrap_or(0);
    let indent = state_w + 2 + name_w + 2;
    // Beside the names when the message column keeps 24 cells; otherwise stacked below each name.
    let side = room >= indent + 24;
    for c in checks {
        let name = clean(&c.name, false);
        let mut first = style::status(mode, level(&c.state), &c.state);
        first.push(span(Role::Text, " ".repeat(state_w - style::width(&c.state))));
        first.push(span(Role::Text, name.clone()));
        let (lead, text_room) = if side { (indent, room - indent) } else { (2, room.saturating_sub(2)) };
        let mut message = style::wrap(&clean(&c.message, false), text_room).into_iter();
        if side {
            first.push(span(Role::Text, " ".repeat(name_w - style::width(&name) + 2)));
            first.push(span(Role::Text, message.next().unwrap_or_default()));
        }
        if style::line_width(&first) <= room {
            lines.push(first);
        } else {
            // Even the mark, state and name do not fit: the name gets its own lines.
            lines.push(style::status(mode, level(&c.state), &c.state));
            for part in style::wrap(&name, room.saturating_sub(2)) {
                lines.push(vec![span(Role::Text, format!("  {part}"))]);
            }
        }
        for more in message {
            lines.push(vec![span(Role::Text, format!("{}{more}", " ".repeat(lead)))]);
        }
        if !c.next.is_empty() {
            let next_lead = if side { indent - 6 } else { 2 };
            for (i, part) in
                style::wrap(&clean(&c.next, false), room.saturating_sub(next_lead + 6)).into_iter().enumerate()
            {
                let label = if i == 0 { "next: " } else { "      " };
                lines.push(vec![span(Role::Dim, format!("{}{label}{part}", " ".repeat(next_lead)))]);
            }
        }
    }
    boxed(mode, title, Some(&checks_footer(mode, checks, footer_extra)), &[lines])
}

/// `11 checks · 8 ok · 2 to do · 1 blocked`: each level that occurs, in the words of its states.
fn checks_footer(mode: &Mode, checks: &[Check], extra: Option<String>) -> String {
    let sep = mode.g().sep;
    let of = |l: Level| checks.iter().filter(|c| level(&c.state) == l).collect::<Vec<_>>();
    let ok = of(Level::Ok).len();
    let mut footer = format!("{}{sep}{ok} ok", style::count(checks.len(), "check", "checks"));
    let warn = of(Level::Warn);
    if !warn.is_empty() {
        let word = if warn.iter().all(|c| c.state == "skipped") { "skipped" } else { "to do" };
        footer.push_str(&format!("{sep}{} {word}", warn.len()));
    }
    let bad = of(Level::Bad);
    if !bad.is_empty() {
        let word = if bad.iter().any(|c| c.state == "blocked") { "blocked" } else { "failed" };
        footer.push_str(&format!("{sep}{} {word}", bad.len()));
    }
    if let Some(extra) = extra {
        footer.push_str(&format!("{sep}{extra}"));
    }
    footer
}

/// Print checks in the selected format; JSON goes in the command's envelope.
pub fn print_checks(command: &str, title: &str, checks: &[Check]) {
    if ui::ctx().json {
        print(&envelope(command, json!({"checks": checks_json(checks)})));
    } else {
        print(&checks_text(&ui::ctx().out, title, checks, None));
    }
}

pub fn elapsed(seconds: u64) -> String {
    let unit = if seconds == 1 { "second" } else { "seconds" };
    format!("{}m {}s ({seconds} {unit})", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_format() {
        assert_eq!(elapsed(134), "2m 14s (134 seconds)");
        assert_eq!(elapsed(1), "0m 1s (1 second)");
    }

    fn sample() -> Vec<Check> {
        vec![
            check(
                "config",
                "planned",
                "Setup will save explicit settings and discovered resource IDs in private configuration.",
                "",
            ),
            check("cloudflare", "ready", "Cloudflare token active; read access is checked below.", ""),
            check(
                "contact@example.com",
                "blocked",
                "An existing disabled or conflicting rule requires attention.",
                "Enable/correct the rule in Cloudflare; setup never overwrites conflicting rules.",
            ),
        ]
    }

    #[test]
    fn checks_fit_and_keep_every_word() {
        use crate::style::{Glyphs, Tier};
        for w in [100, 80, 60, 40, 24] {
            let mode = Mode { styled: true, tier: Tier::None, glyphs: Glyphs::Unicode, width: w };
            let out = checks_text(
                &mode,
                "Read-only setup plan for example.com",
                &sample(),
                Some("Elapsed time: 0m 0s".into()),
            );
            for line in out.lines() {
                assert!(style::width(line) <= w, "width {w}: {line:?}\n{out}");
            }
            let words: String = out.lines().skip(1).collect::<Vec<_>>().join(" ");
            for c in sample() {
                for word in format!("{} {} {}", c.name, c.message, c.next).split_whitespace() {
                    assert!(words.contains(word), "width {w}: {word}\n{out}");
                }
            }
        }
    }

    #[test]
    fn checks_footer_counts_each_level() {
        let mode = Mode { styled: true, ..Mode::plain() };
        assert_eq!(checks_footer(&mode, &sample(), None), "3 checks, 1 ok, 1 to do, 1 blocked");
        assert_eq!(checks_footer(&mode, &[check("config", "pass", "ready", "")], None), "1 check, 1 ok");
        assert_eq!(
            checks_footer(&mode, &[check("godaddy", "skipped", "", ""), check("x", "fail", "", "")], None),
            "2 checks, 0 ok, 1 skipped, 1 failed"
        );
    }

    #[test]
    fn plain_checks_are_records() {
        let text = checks_text(&Mode::plain(), "t", &[check("config", "pass", "ready\tnow", "")], None);
        assert_eq!(text, "config\tpass\tready\\tnow\t\n");
    }
}
