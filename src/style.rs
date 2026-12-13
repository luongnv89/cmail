//! btop-inspired styling (help text gets the accent role through clap's styles): decisions per stream, theme roles, and components.
//!
//! Commands name a [`Role`]; only this module knows escape codes. Every render
//! function takes an explicit [`Mode`] so tests can render each path without a
//! terminal.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    None,
    C16,
    C256,
    True,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyphs {
    Unicode,
    Ascii,
}

/// Styled streams get frames and (tier permitting) color; plain streams get
/// tab-separated records without escape codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub styled: bool,
    pub tier: Tier,
    pub glyphs: Glyphs,
    pub width: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Text,
    Title,
    Dim,
    Border,
    Low,
    Mid,
    High,
    /// A point (0-100) on the low → mid → high gradient, for meter cells.
    Grad(u8),
}

const LOW: (u8, u8, u8) = (0x77, 0xca, 0x9b);
const MID: (u8, u8, u8) = (0xcb, 0xc0, 0x6c);
const HIGH: (u8, u8, u8) = (0xdc, 0x4c, 0x4c);

/// The gradient color at `point` (0-100): low → mid over 0-50, mid → high over 50-100.
pub fn gradient(point: u8) -> (u8, u8, u8) {
    let point = point.min(100) as f64;
    let (from, to, t) = if point <= 50.0 { (LOW, MID, point / 50.0) } else { (MID, HIGH, (point - 50.0) / 50.0) };
    let mix = |a: u8, b: u8| (a as f64 + (b as f64 - a as f64) * t + 0.5).floor() as u8;
    (mix(from.0, to.0), mix(from.1, to.1), mix(from.2, to.2))
}

/// Inputs to the per-stream decision, gathered from the process environment.
pub struct Env {
    pub get: fn(&str) -> Option<String>,
}

fn set(env: &Env, key: &str) -> Option<String> {
    (env.get)(key).filter(|value| !value.is_empty())
}

impl Mode {
    pub fn plain() -> Mode {
        Mode { styled: false, tier: Tier::None, glyphs: Glyphs::Ascii, width: 80 }
    }

    /// Section 2 of the style guide: styled or plain, color tier, glyph set.
    pub fn detect(env: &Env, is_tty: bool, machine: bool, no_color: bool, columns: Option<usize>) -> Mode {
        let force = set(env, "FORCE_COLOR").is_some_and(|value| value != "0");
        let term = (env.get)("TERM").unwrap_or_default();
        let styled = !machine && term != "dumb" && (is_tty || force);
        let tier = if no_color || set(env, "NO_COLOR").is_some() {
            Tier::None
        } else if matches!(set(env, "COLORTERM").as_deref(), Some("truecolor" | "24bit")) {
            Tier::True
        } else if term.contains("256color") {
            Tier::C256
        } else {
            Tier::C16
        };
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"].iter().find_map(|key| set(env, key)).unwrap_or_default();
        let lower = locale.to_ascii_lowercase();
        let glyphs = if lower.contains("utf-8") || lower.contains("utf8") { Glyphs::Unicode } else { Glyphs::Ascii };
        let width = set(env, "COLUMNS").and_then(|value| value.parse().ok()).or(columns).unwrap_or(80).max(20);
        Mode { styled, tier, glyphs, width }
    }

    pub fn colored(&self) -> bool {
        self.styled && self.tier != Tier::None
    }

    pub fn sgr(&self, role: Role) -> String {
        if !self.colored() {
            return String::new();
        }
        let color = |rgb: (u8, u8, u8), basic: u8| -> String {
            match self.tier {
                Tier::True => format!("38;2;{};{};{}", rgb.0, rgb.1, rgb.2),
                Tier::C256 => format!("38;5;{}", to_256(rgb)),
                _ => basic.to_string(),
            }
        };
        let code = match role {
            Role::Text => return String::new(),
            Role::Title => "1".to_string(),
            Role::Dim => "2".to_string(),
            Role::Border => color((0x55, 0x6d, 0x59), 32),
            Role::Low => color(LOW, 92),
            Role::Mid => color(MID, 93),
            Role::High => color(HIGH, 91),
            Role::Grad(point) => {
                color(gradient(point), [92, 93, 91][(point.min(100) as usize * 3).saturating_sub(1) / 100])
            }
        };
        format!("\x1b[{code}m")
    }

    pub fn paint(&self, role: Role, text: &str) -> String {
        let start = self.sgr(role);
        if start.is_empty() {
            text.to_string()
        } else {
            format!("{start}{text}\x1b[0m")
        }
    }

    pub fn g(&self) -> &'static G {
        match self.glyphs {
            Glyphs::Unicode => &UNICODE,
            Glyphs::Ascii => &ASCII,
        }
    }
}

/// btop's 24-bit to 256-color conversion (rounding half up).
pub fn to_256((r, g, b): (u8, u8, u8)) -> u8 {
    let round = |value: u8, step: f64| ((value as f64) / step + 0.5).floor() as u8;
    let (gr, gg, gb) = (round(r, 11.0), round(g, 11.0), round(b, 11.0));
    if gr == gg && gg == gb {
        232u8.saturating_add(gr)
    } else {
        16 + 36 * round(r, 51.0) + 6 * round(g, 51.0) + round(b, 51.0)
    }
}

pub struct G {
    pub tl: &'static str,
    pub tr: &'static str,
    pub bl: &'static str,
    pub br: &'static str,
    pub h: &'static str,
    pub v: &'static str,
    pub open: &'static str,
    pub close: &'static str,
    pub foot_open: &'static str,
    pub foot_close: &'static str,
    pub tee_l: &'static str,
    pub tee_r: &'static str,
    pub ok: &'static str,
    pub warn: &'static str,
    pub bad: &'static str,
    pub arrow: &'static str,
    pub ellipsis: &'static str,
    pub sep: &'static str,
    pub empty: &'static str,
    pub rule: &'static str,
    pub cell: &'static str,
    pub cell_empty: &'static str,
    pub clock: &'static str,
}

pub static UNICODE: G = G {
    tl: "╭",
    tr: "╮",
    bl: "╰",
    br: "╯",
    h: "─",
    v: "│",
    open: "┐",
    close: "┌",
    foot_open: "┘",
    foot_close: "└",
    tee_l: "├",
    tee_r: "┤",
    ok: "●",
    warn: "▲",
    bad: "✗",
    arrow: "→",
    ellipsis: "…",
    sep: " · ",
    empty: "—",
    rule: "──",
    cell: "■",
    cell_empty: "·",
    clock: "◷",
};

pub static ASCII: G = G {
    tl: "+",
    tr: "+",
    bl: "+",
    br: "+",
    h: "-",
    v: "|",
    open: "[",
    close: "]",
    foot_open: "[",
    foot_close: "]",
    tee_l: "+",
    tee_r: "+",
    ok: "+",
    warn: "!",
    bad: "x",
    arrow: "->",
    ellipsis: "...",
    sep: ", ",
    empty: "-",
    rule: "--",
    cell: "#",
    cell_empty: ".",
    clock: "*",
};

/// Make user-supplied text safe to print: controls become visible escapes.
/// Plain output also escapes backslashes so each record stays one line.
pub fn clean(text: &str, plain: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\\' if plain => out.push_str("\\\\"),
            c if (c as u32) < 0x20 || (0x7f..=0x9f).contains(&(c as u32)) => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

/// Terminal cells taken by `text` (CJK and emoji count two).
pub fn width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

pub fn truncate(text: &str, max: usize, ellipsis: &str) -> String {
    if width(text) <= max {
        return text.to_string();
    }
    // Never return more than `max` cells: drop the ellipsis when it cannot fit.
    let ellipsis = if width(ellipsis) > max { "" } else { ellipsis };
    let room = max - width(ellipsis);
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > room {
            break;
        }
        used += w;
        out.push(ch);
    }
    out.push_str(ellipsis);
    out
}

/// Keep the end of `text` (a path's file name, say) within `max` cells.
pub fn truncate_left(text: &str, max: usize, ellipsis: &str) -> String {
    if width(text) <= max {
        return text.to_string();
    }
    let ellipsis = if width(ellipsis) > max { "" } else { ellipsis };
    let room = max - width(ellipsis);
    let mut kept: Vec<char> = Vec::new();
    let mut used = 0;
    for ch in text.chars().rev() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > room {
            break;
        }
        used += w;
        kept.push(ch);
    }
    format!("{ellipsis}{}", kept.into_iter().rev().collect::<String>())
}

/// Greedy word wrap to `max` cells; a word longer than a line breaks at the width.
pub fn wrap(text: &str, max: usize) -> Vec<String> {
    let max = max.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split(' ') {
        if !line.is_empty() && width(&line) + 1 + width(word) > max {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        let mut word = word;
        while width(&line) + width(word) > max {
            let room = max - width(&line);
            let mut head = truncate(word, room, "");
            if head.is_empty() {
                if !line.is_empty() {
                    lines.push(std::mem::take(&mut line));
                    continue;
                }
                // A character wider than the whole line still takes a line of its own.
                head = word.chars().next().map(String::from).unwrap_or_default();
            }
            line.push_str(&head);
            lines.push(std::mem::take(&mut line));
            word = &word[head.len()..];
        }
        line.push_str(word);
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

/// Greedy word wrap that never breaks a word; a word wider than `max` gets a line of its own.
pub fn wrap_words(text: &str, max: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split(' ') {
        if !line.is_empty() && width(&line) + 1 + width(word) > max {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    lines.push(line);
    lines
}

/// `1 rule`, `2 rules`.
pub fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Cells a box offers its content: the width less the frame, or the whole width
/// below 30 columns, where boxes drop their frame.
pub fn room(mode: &Mode) -> usize {
    if mode.width < 30 {
        mode.width
    } else {
        mode.width - 4
    }
}

/// Cells a box offers its title or footer text.
pub fn label_room(mode: &Mode) -> usize {
    if mode.width < 30 {
        mode.width
    } else {
        mode.width - 6
    }
}

/// A run of text drawn in one role.
#[derive(Clone, Debug)]
pub struct Span {
    pub role: Role,
    pub text: String,
}

pub fn span(role: Role, text: impl Into<String>) -> Span {
    Span { role, text: text.into() }
}

pub type Line = Vec<Span>;

pub fn line_width(line: &Line) -> usize {
    line.iter().map(|s| width(&s.text)).sum()
}

fn render_line(mode: &Mode, line: &Line, max: usize) -> (String, usize) {
    let mut out = String::new();
    let mut used = 0;
    for part in line {
        let room = max.saturating_sub(used);
        if room == 0 {
            break;
        }
        let text =
            if width(&part.text) > room { truncate(&part.text, room, mode.g().ellipsis) } else { part.text.clone() };
        used += width(&text);
        out.push_str(&mode.paint(part.role, &text));
    }
    (out, used)
}

/// Paint a line within `max` cells (for stderr lines outside a box).
pub fn paint_line(mode: &Mode, line: &Line, max: usize) -> String {
    render_line(mode, line, max).0
}

/// Pad cells of each column to a common width (two spaces between columns).
pub fn table(rows: &[Vec<Line>]) -> Vec<Line> {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> =
        (0..columns).map(|c| rows.iter().filter_map(|r| r.get(c)).map(line_width).max().unwrap_or(0)).collect();
    rows.iter()
        .map(|row| {
            let mut line = Line::new();
            for (c, cell) in row.iter().enumerate() {
                line.extend(cell.iter().cloned());
                if c + 1 < row.len() {
                    line.push(span(Role::Text, " ".repeat(widths[c] - line_width(cell) + 2)));
                }
            }
            line
        })
        .collect()
}

/// Status mark and word: ok (low), warn (mid), bad (high). The word carries the meaning.
pub fn status(mode: &Mode, level: Level, word: &str) -> Line {
    let g = mode.g();
    let (role, mark) = match level {
        Level::Ok => (Role::Low, g.ok),
        Level::Warn => (Role::Mid, g.warn),
        Level::Bad => (Role::High, g.bad),
    };
    vec![span(role, mark), span(Role::Text, format!(" {word}"))]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warn,
    Bad,
}

/// Meter cells: cell i (1..=cells) is filled when `value >= round(i * 100 / cells)`, in
/// the gradient color at its position; empty cells are faint (`·` without color).
pub fn meter_cells(mode: &Mode, value: u8, cells: usize) -> Line {
    let g = mode.g();
    (1..=cells)
        .map(|i| {
            let point = ((i * 100) as f64 / cells as f64 + 0.5).floor() as usize;
            if value as usize >= point {
                span(Role::Grad(point.min(100) as u8), g.cell)
            } else {
                span(Role::Dim, if mode.colored() { g.cell } else { g.cell_empty })
            }
        })
        .collect()
}

/// A meter followed by its value, right-aligned: `■■■■■·····  50%`. No command
/// shows a percentage yet (the wait line shows time instead), so only tests call it.
#[cfg_attr(not(test), allow(dead_code))]
pub fn meter(mode: &Mode, value: u8, cells: usize) -> Line {
    let mut line = meter_cells(mode, value, cells);
    line.push(span(Role::Text, format!(" {:>3}%", value.min(100))));
    line
}

/// Split `cells` among ok/warn/bad counts in proportion, at least one cell per
/// non-zero count, largest remainders first.
pub fn tally_split(counts: [usize; 3], cells: usize) -> [usize; 3] {
    let total: usize = counts.iter().sum();
    if total == 0 || cells == 0 {
        return [0; 3];
    }
    let mut split = [0usize; 3];
    for k in 0..3 {
        split[k] = counts[k] * cells / total;
        if counts[k] > 0 && split[k] == 0 {
            split[k] = 1;
        }
    }
    while split.iter().sum::<usize>() > cells {
        let k = (0..3).max_by_key(|&k| (split[k], 3 - k)).unwrap();
        if split[k] <= 1 {
            break;
        }
        split[k] -= 1;
    }
    let mut order: Vec<usize> = (0..3).filter(|&k| counts[k] > 0).collect();
    order.sort_by_key(|&k| (std::cmp::Reverse((counts[k] * cells) % total), k));
    let mut next = 0;
    while split.iter().sum::<usize>() < cells {
        split[order[next % order.len()]] += 1;
        next += 1;
    }
    split
}

/// A bar of ok/warn/bad cells in the level colors; without color each cell is the
/// level's status mark, so the bar never relies on color alone.
pub fn tally(mode: &Mode, counts: [usize; 3], cells: usize) -> Line {
    let g = mode.g();
    let split = tally_split(counts, cells);
    let parts = [(Role::Low, g.ok), (Role::Mid, g.warn), (Role::High, g.bad)];
    let mut line = Line::new();
    for (k, (role, mark)) in parts.iter().enumerate() {
        if split[k] > 0 {
            let glyph = if mode.colored() { g.cell } else { mark };
            line.push(span(*role, glyph.repeat(split[k])));
        }
    }
    line
}

/// `label  ■■■■■■  3/4 word`: the bar takes what the room leaves, up to 20 cells,
/// and is left out under 5 cells. The count always prints; when it does not fit
/// beside the label it moves to a second line, indented two cells.
pub fn tally_lines(mode: &Mode, label: Option<&str>, counts: [usize; 3], word: &str, room: usize) -> Vec<Line> {
    let number = format!("{}/{} {word}", counts[0], counts.iter().sum::<usize>());
    match label {
        Some(text) if width(text) + 2 + width(&number) > room => {
            let mut second = vec![span(Role::Text, "  ")];
            second.extend(tally_line(mode, None, counts, word, room.saturating_sub(2)));
            vec![vec![span(Role::Title, text)], second]
        }
        _ => vec![tally_line(mode, label, counts, word, room)],
    }
}

pub fn tally_line(mode: &Mode, label: Option<&str>, counts: [usize; 3], word: &str, room: usize) -> Line {
    let total: usize = counts.iter().sum();
    let number = format!("{}/{total} {word}", counts[0]);
    let mut line = Line::new();
    let mut used = width(&number);
    if let Some(label) = label {
        line.push(span(Role::Title, label));
        line.push(span(Role::Text, "  "));
        used += width(label) + 2;
    }
    let cells = room.saturating_sub(used + 2).min(20);
    if cells >= 5 && total > 0 {
        line.extend(tally(mode, counts, cells));
        line.push(span(Role::Text, "  "));
    }
    line.push(span(Role::Text, number));
    line
}

/// A table column: its header label and whether its cells may wrap at `, `.
#[derive(Clone, Copy, Debug)]
pub struct Col {
    pub label: &'static str,
    pub wrap: bool,
}

pub const fn col(label: &'static str) -> Col {
    Col { label, wrap: false }
}

pub const fn wrap_col(label: &'static str) -> Col {
    Col { label, wrap: true }
}

/// Split `text` at `, ` into lines of at most `max` cells (each but the last keeps its comma).
fn wrap_list(text: &str, max: usize) -> Option<Vec<String>> {
    let items: Vec<&str> = text.split(", ").collect();
    let mut lines: Vec<String> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let piece = if i + 1 < items.len() { format!("{item},") } else { item.to_string() };
        if width(&piece) > max {
            return None;
        }
        match lines.last_mut() {
            Some(last) if width(last) + 1 + width(&piece) <= max => {
                last.push(' ');
                last.push_str(&piece);
            }
            _ => lines.push(piece),
        }
    }
    Some(lines)
}

/// Each `, `-separated item on its own line(s), word-wrapped inside the item.
fn list_items(text: &str, max: usize) -> Vec<String> {
    let items: Vec<&str> = text.split(", ").collect();
    let last = items.len() - 1;
    items
        .iter()
        .enumerate()
        .flat_map(|(i, item)| wrap(&if i < last { format!("{item},") } else { item.to_string() }, max))
        .collect()
}

/// Lay rows out as a table, columns two cells apart, with a header row in the
/// title role when any column has a label. One wrap column may break at `, `
/// when it keeps at least 20 cells. `None` when the table cannot fit `room`:
/// stack the records instead (see [`stack`]).
pub fn grid(cols: &[Col], rows: &[Vec<Line>], room: usize) -> Option<Vec<Line>> {
    let header = cols.iter().any(|c| !c.label.is_empty());
    let mut widths: Vec<usize> = cols
        .iter()
        .enumerate()
        .map(|(c, col)| {
            let cells = rows.iter().filter_map(|r| r.get(c)).map(line_width).max().unwrap_or(0);
            cells.max(if header { width(col.label) } else { 0 })
        })
        .collect();
    let total = |widths: &[usize]| widths.iter().sum::<usize>() + 2 * widths.len().saturating_sub(1);
    let wrap_at = cols.iter().position(|c| c.wrap);
    let mut wrapped: Option<Vec<Vec<String>>> = None;
    if total(&widths) > room {
        let w = wrap_at?;
        let fixed = total(&widths) - widths[w];
        let avail = room.checked_sub(fixed)?;
        if avail < 20.max(width(cols[w].label)) {
            return None;
        }
        let cells: Option<Vec<Vec<String>>> = rows
            .iter()
            .map(|r| {
                let text: String = r.get(w).map(|l| l.iter().map(|s| s.text.as_str()).collect()).unwrap_or_default();
                wrap_list(&text, avail)
            })
            .collect();
        let cells = cells?;
        widths[w] = cells.iter().flatten().map(|l| width(l)).max().unwrap_or(0).max(width(cols[w].label));
        wrapped = Some(cells);
    }
    let last = cols.len().saturating_sub(1);
    let pad = |line: &mut Line, used: usize, c: usize| {
        if c < last {
            line.push(span(Role::Text, " ".repeat(widths[c] - used + 2)));
        }
    };
    let mut out = Vec::new();
    if header {
        let mut line = Line::new();
        for (c, col) in cols.iter().enumerate() {
            line.push(span(Role::Title, col.label));
            pad(&mut line, width(col.label), c);
        }
        out.push(line);
    }
    for (r, row) in rows.iter().enumerate() {
        let extra = wrapped.as_ref().map_or(1, |cells| cells[r].len().max(1));
        for k in 0..extra {
            let mut line = Line::new();
            for c in 0..cols.len() {
                let cell: Line = match (&wrapped, wrap_at) {
                    (Some(cells), Some(w)) if w == c => {
                        let role = row.get(c).and_then(|l| l.first()).map_or(Role::Text, |s| s.role);
                        cells[r].get(k).map(|t| vec![span(role, t.clone())]).unwrap_or_default()
                    }
                    _ if k == 0 => row.get(c).cloned().unwrap_or_default(),
                    _ => Line::new(),
                };
                let used = line_width(&cell);
                line.extend(cell);
                pad(&mut line, used, c);
            }
            // Drop trailing padding on continuation lines.
            while line.last().is_some_and(|s| s.text.trim().is_empty()) {
                line.pop();
            }
            out.push(line);
        }
    }
    Some(out)
}

/// One record for the stacked layout: priority-1 fields on the first line, then
/// `label  value` lines.
#[derive(Clone, Debug, Default)]
pub struct Record {
    pub head: Vec<Line>,
    pub fields: Vec<(String, Role, String)>,
}

/// Stack records for narrow terminals so no field is lost: first lines aligned
/// across records when they all fit, else unaligned, else one field per line
/// (later ones indented two cells); other fields indented two cells, labels
/// padded to the longest, values wrapped under their first character.
pub fn stack(records: &[Record], room: usize) -> Vec<Vec<Line>> {
    let heads = records.iter().map(|r| r.head.len()).max().unwrap_or(0);
    let head_w: Vec<usize> =
        (0..heads).map(|c| records.iter().filter_map(|r| r.head.get(c)).map(line_width).max().unwrap_or(0)).collect();
    let aligned = records.iter().all(|r| {
        let n = r.head.len();
        n == 0 || head_w[..n - 1].iter().map(|w| w + 2).sum::<usize>() + line_width(&r.head[n - 1]) <= room
    });
    let label_w = records.iter().flat_map(|r| r.fields.iter()).map(|f| width(&f.0)).max().unwrap_or(0);
    records
        .iter()
        .map(|record| {
            let mut lines = Vec::new();
            let joined: usize =
                record.head.iter().map(line_width).sum::<usize>() + 2 * record.head.len().saturating_sub(1);
            if aligned || joined <= room {
                let mut line = Line::new();
                for (c, cell) in record.head.iter().enumerate() {
                    line.extend(cell.iter().cloned());
                    if c + 1 < record.head.len() {
                        let target = if aligned { head_w[c] } else { line_width(cell) };
                        line.push(span(Role::Text, " ".repeat(target - line_width(cell) + 2)));
                    }
                }
                lines.push(line);
            } else {
                for (c, cell) in record.head.iter().enumerate() {
                    let indent = if c == 0 { 0 } else { 2 };
                    if line_width(cell) + indent <= room || cell.len() != 1 {
                        let mut line = vec![span(Role::Text, " ".repeat(indent))];
                        line.extend(cell.iter().cloned());
                        lines.push(line);
                    } else {
                        for part in wrap(&cell[0].text, room - indent) {
                            lines.push(vec![span(Role::Text, " ".repeat(indent)), span(cell[0].role, part)]);
                        }
                    }
                }
            }
            for (label, role, value) in &record.fields {
                let indent = 2 + label_w + 2;
                let prefix = format!("  {label}{}  ", " ".repeat(label_w - width(label)));
                let avail = room.saturating_sub(indent);
                // Lists break between items first, so a destination stays on one line.
                let parts = if value.contains(", ") {
                    wrap_list(value, avail).unwrap_or_else(|| list_items(value, avail))
                } else {
                    wrap(value, avail)
                };
                for (i, part) in parts.into_iter().enumerate() {
                    let lead = if i == 0 { prefix.clone() } else { " ".repeat(indent) };
                    lines.push(vec![span(Role::Text, lead), span(*role, part)]);
                }
            }
            lines
        })
        .collect()
}

/// A box with the title set into the top border and an optional footer, its
/// sections divided by `├───┤`, sized to the content within the terminal width.
pub fn boxed(mode: &Mode, title: &str, footer: Option<&str>, sections: &[Vec<Line>]) -> String {
    let g = mode.g();
    if mode.width < 30 {
        // No frame: title, records, then the footer as a faint last line.
        let mut out = format!("{}\n", mode.paint(Role::Title, &truncate(title, mode.width, g.ellipsis)));
        for line in sections.iter().flatten() {
            out.push_str(&render_line(mode, line, mode.width).0);
            out.push('\n');
        }
        if let Some(text) = footer {
            out.push_str(&mode.paint(Role::Dim, &truncate(text, mode.width, g.ellipsis)));
            out.push('\n');
        }
        return out;
    }
    let content = sections.iter().flatten().map(line_width).max().unwrap_or(0);
    let title_w = width(title);
    let footer_w = footer.map(width).unwrap_or(0);
    let mut total = (content + 4).max(title_w + 6).max(footer_w + 6);
    total = total.min(mode.width.max(12));
    let inner = total - 4;
    let border = |s: &str| mode.paint(Role::Border, s);
    let notch_line = |left: &str, open: &str, text: &str, close: &str, right: &str| {
        let text = truncate(text, total - 6, g.ellipsis);
        let fill = (total - 5).saturating_sub(width(&text));
        format!(
            "{}{}{}{}\n",
            border(&format!("{left}{}{open}", g.h)),
            mode.paint(Role::Title, &text),
            border(&format!("{close}{}", g.h.repeat(fill))),
            border(right)
        )
    };
    let mut out = notch_line(g.tl, g.open, title, g.close, g.tr);
    for (i, section) in sections.iter().enumerate() {
        if i > 0 {
            out.push_str(&border(&format!("{}{}{}", g.tee_l, g.h.repeat(total - 2), g.tee_r)));
            out.push('\n');
        }
        for line in section {
            let (text, used) = render_line(mode, line, inner);
            out.push_str(&format!(
                "{} {}{} {}\n",
                border(g.v),
                text,
                " ".repeat(inner.saturating_sub(used)),
                border(g.v)
            ));
        }
    }
    match footer {
        Some(text) => out.push_str(&notch_line(g.bl, g.foot_open, text, g.foot_close, g.br)),
        None => {
            out.push_str(&border(&format!("{}{}{}", g.bl, g.h.repeat(total - 2), g.br)));
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(tier: Tier, glyphs: Glyphs) -> Mode {
        Mode { styled: true, tier, glyphs, width: 60 }
    }

    fn env_none(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn styled_16_color_unicode_box_has_escape_and_notch() {
        let out = boxed(&mode(Tier::C16, Glyphs::Unicode), "status", None, &[vec![vec![span(Role::Text, "hello")]]]);
        assert!(out.contains("\x1b["));
        assert!(out.contains("╭─┐"));
    }

    #[test]
    fn ascii_glyphs_are_ascii_only() {
        let m = mode(Tier::C16, Glyphs::Ascii);
        let out = boxed(&m, "status", Some("2 rules"), &[vec![status(&m, Level::Bad, "down")], vec![]]);
        assert!(out.chars().all(|c| (c as u32) < 0x80), "{out}");
    }

    #[test]
    fn narrow_boxes_never_overflow_or_panic() {
        let sections = [
            vec![
                vec![
                    span(Role::Text, "DOMAIN"),
                    span(Role::Text, "  "),
                    span(Role::Dim, "example-long-domain-name.com"),
                ],
                vec![span(Role::Text, "ADDRESSES  "), span(Role::Dim, "hello,support,billing")],
            ],
            vec![vec![span(Role::Text, "DEST_EMAIL  "), span(Role::Dim, "someone@example.com")]],
        ];
        for glyphs in [Glyphs::Ascii, Glyphs::Unicode] {
            for width_limit in 1..=40 {
                let m = Mode { styled: true, tier: Tier::None, glyphs, width: width_limit };
                let out = boxed(&m, "configuration", Some("2 sections"), &sections);
                let rows: Vec<usize> = out.lines().map(width).collect();
                let framed = width_limit >= 30;
                assert!(
                    rows.iter().all(|w| *w <= width_limit && (!framed || *w == rows[0])),
                    "width {width_limit}:\n{out}"
                );
            }
        }
        for max in 0..4 {
            assert!(width(&truncate("example", max, "...")) <= max);
            assert!(width(&truncate("example", max, "…")) <= max);
        }
    }

    #[test]
    fn hostile_text_never_prints_raw_escape() {
        let hostile = "evil\x1b[31m\tname";
        let plain = clean(hostile, true);
        assert!(!plain.contains('\x1b'));
        assert_eq!(format!("a\t{plain}\tc").split('\t').count(), 3);
        let m = mode(Tier::None, Glyphs::Unicode);
        let styled = boxed(&m, &clean(hostile, false), None, &[vec![vec![span(Role::Text, clean(hostile, false))]]]);
        assert!(!styled.contains('\x1b'));
    }

    #[test]
    fn tier_none_has_no_escapes_but_keeps_frames() {
        let m = mode(Tier::None, Glyphs::Unicode);
        let out = boxed(&m, "t", None, &[vec![status(&m, Level::Ok, "ok")]]);
        assert!(!out.contains('\x1b'));
        assert!(out.contains('╭'));
    }

    #[test]
    fn detection_rules() {
        let plain = Mode::detect(&Env { get: env_none }, false, false, false, None);
        assert!(!plain.styled);
        fn forced(key: &str) -> Option<String> {
            match key {
                "FORCE_COLOR" => Some("1".into()),
                "TERM" => Some("xterm-256color".into()),
                "LANG" => Some("C.UTF-8".into()),
                _ => None,
            }
        }
        let m = Mode::detect(&Env { get: forced }, false, false, false, None);
        assert!(m.styled);
        assert_eq!(m.tier, Tier::C256);
        assert_eq!(m.glyphs, Glyphs::Unicode);
        assert!(!Mode::detect(&Env { get: forced }, true, true, false, None).styled, "JSON stdout is always plain");
        assert_eq!(Mode::detect(&Env { get: forced }, true, false, true, None).tier, Tier::None);
        fn dumb(key: &str) -> Option<String> {
            (key == "TERM").then(|| "dumb".into())
        }
        assert!(!Mode::detect(&Env { get: dumb }, true, false, false, None).styled);
    }

    #[test]
    fn btop_256_conversion() {
        assert_eq!(to_256((0x55, 0x6d, 0x59)), 16 + 36 * 2 + 6 * 2 + 2);
        assert_eq!(to_256((0x30, 0x30, 0x30)), 232 + 4);
    }

    #[test]
    fn meter_half_without_color() {
        let m = mode(Tier::None, Glyphs::Unicode);
        let text: String = meter(&m, 50, 10).iter().map(|s| s.text.as_str()).collect();
        assert_eq!(text, "■■■■■····· 50%".replacen(" 50%", "  50%", 1));
        let ascii: String = meter(&mode(Tier::None, Glyphs::Ascii), 50, 10).iter().map(|s| s.text.as_str()).collect();
        assert_eq!(ascii, "#####.....  50%");
    }

    #[test]
    fn meter_colors_follow_the_gradient() {
        let m = mode(Tier::True, Glyphs::Unicode);
        let cells = meter_cells(&m, 100, 10);
        assert_eq!(cells.first().unwrap().role, Role::Grad(10));
        assert_eq!(cells.last().unwrap().role, Role::Grad(100));
        assert_eq!(gradient(0), LOW);
        assert_eq!(gradient(50), MID);
        assert_eq!(gradient(100), HIGH);
        assert!(m.sgr(Role::Grad(100)).contains("38;2;220;76;76"));
        assert_eq!(mode(Tier::C16, Glyphs::Unicode).sgr(Role::Grad(20)), "\x1b[92m");
        assert_eq!(mode(Tier::C16, Glyphs::Unicode).sgr(Role::Grad(50)), "\x1b[93m");
        assert_eq!(mode(Tier::C16, Glyphs::Unicode).sgr(Role::Grad(90)), "\x1b[91m");
    }

    #[test]
    fn tally_keeps_every_nonzero_count_visible() {
        assert_eq!(tally_split([8, 2, 1], 20), [14, 4, 2]);
        assert_eq!(tally_split([99, 0, 1], 20), [19, 0, 1]);
        assert_eq!(tally_split([1, 1, 0], 8), [4, 4, 0]);
        assert_eq!(tally_split([0, 0, 0], 8), [0, 0, 0]);
        for counts in [[3, 0, 0], [1, 5, 9], [0, 0, 7], [50, 1, 1]] {
            for cells in 5..=20 {
                let split = tally_split(counts, cells);
                assert_eq!(split.iter().sum::<usize>(), cells, "{counts:?} {cells}");
                assert!((0..3).all(|k| (counts[k] > 0) == (split[k] > 0)), "{counts:?} {cells} {split:?}");
            }
        }
        let none: String =
            tally(&mode(Tier::None, Glyphs::Unicode), [1, 1, 1], 6).iter().map(|s| s.text.as_str()).collect();
        assert_eq!(none, "●●▲▲✗✗");
        let ascii: String =
            tally(&mode(Tier::None, Glyphs::Ascii), [1, 1, 1], 6).iter().map(|s| s.text.as_str()).collect();
        assert_eq!(ascii, "++!!xx");
    }

    #[test]
    fn tally_line_drops_the_bar_but_never_the_count() {
        let m = mode(Tier::None, Glyphs::Unicode);
        let text = |room| {
            tally_line(&m, Some("rules"), [3, 0, 1], "enabled", room)
                .iter()
                .map(|s| s.text.as_str())
                .collect::<String>()
        };
        assert_eq!(text(80), format!("rules  {}  3/4 enabled", "●".repeat(15) + &"✗".repeat(5)));
        assert_eq!(text(20), "rules  3/4 enabled");
    }

    #[test]
    fn grid_wraps_lists_then_gives_up() {
        let rows = vec![vec![
            vec![span(Role::Text, "contact@example.com")],
            vec![span(Role::Text, "pending@example.org (unverified), ghost@example.io")],
            vec![span(Role::Text, "disabled")],
        ]];
        let cols = [col("address"), wrap_col("forwards to"), col("state")];
        let text = |lines: Vec<Line>| {
            lines.iter().map(|l| l.iter().map(|s| s.text.as_str()).collect::<String>()).collect::<Vec<_>>()
        };
        let wide = text(grid(&cols, &rows, 100).unwrap());
        assert_eq!(wide.len(), 2);
        assert!(wide[0].starts_with("address") && wide[0].contains("forwards to"));
        let wrapped = text(grid(&cols, &rows, 66).unwrap());
        assert_eq!(wrapped.len(), 3, "{wrapped:?}");
        assert!(wrapped.iter().all(|l| width(l) <= 66));
        assert!(wrapped[1].contains("(unverified),") && wrapped[2].trim() == "ghost@example.io");
        assert!(grid(&cols, &rows, 40).is_none());
    }

    #[test]
    fn stack_aligns_then_splits() {
        let rec = |a: &str, b: &str| Record {
            head: vec![vec![span(Role::Text, a)], vec![span(Role::Text, b)]],
            fields: vec![("to".into(), Role::Text, "x@example.com, y@example.com".into())],
        };
        let text = |blocks: Vec<Vec<Line>>| {
            blocks
                .into_iter()
                .flatten()
                .map(|l| l.iter().map(|s| s.text.as_str()).collect::<String>())
                .collect::<Vec<_>>()
        };
        let out = text(stack(&[rec("a@example.com", "● on"), rec("long@example.com", "✗ off")], 36));
        assert_eq!(out[0], "a@example.com     ● on");
        assert_eq!(out[1], "  to  x@example.com, y@example.com");
        let out = text(stack(&[rec("a-very-long-address@example.com", "● on")], 24));
        assert!(out.iter().all(|l| width(l) <= 24), "{out:?}");
        assert_eq!(out[1], "ple.com");
        assert_eq!(out[2], "  ● on");
        assert!(out.iter().any(|l| l.ends_with("y@example.com")), "{out:?}");
    }

    #[test]
    fn stacked_lists_start_each_item_on_a_line() {
        let rec = Record {
            head: vec![vec![span(Role::Text, "contact@example.com")]],
            fields: vec![(
                "to".into(),
                Role::Text,
                "pending@example.org (unverified), ghost@example.io (unregistered)".into(),
            )],
        };
        let out: Vec<String> =
            stack(&[rec], 36).concat().iter().map(|l| l.iter().map(|s| s.text.as_str()).collect()).collect();
        assert_eq!(
            out,
            vec![
                "contact@example.com",
                "  to  pending@example.org",
                "      (unverified),",
                "      ghost@example.io",
                "      (unregistered)"
            ]
        );
        assert_eq!(
            wrap_words("see https://example.com/a-very-long-path now", 10),
            vec!["see", "https://example.com/a-very-long-path", "now"]
        );
    }

    #[test]
    fn wrap_breaks_long_words_and_keeps_the_rest_whole() {
        assert_eq!(wrap("one two three four", 9), vec!["one two", "three", "four"]);
        assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
        assert_eq!(wrap("日本語", 1), vec!["日", "本", "語"]);
        assert_eq!(truncate_left("/home/user/.config/cmail/.env", 12, "…"), "…/cmail/.env");
    }

    #[test]
    fn frameless_below_30_columns() {
        let m = Mode { styled: true, tier: Tier::None, glyphs: Glyphs::Unicode, width: 24 };
        let out = boxed(&m, "example.com status", Some("3 rules"), &[vec![vec![span(Role::Text, "zone  ● active")]]]);
        assert_eq!(out, "example.com status\nzone  ● active\n3 rules\n");
    }

    #[test]
    fn wide_text_is_measured_in_cells() {
        let m = mode(Tier::None, Glyphs::Unicode);
        let out = boxed(&m, "t", None, &[vec![vec![span(Role::Text, "日本")]]]);
        let widths: Vec<usize> = out.lines().map(width).collect();
        assert!(widths.windows(2).all(|w| w[0] == w[1]), "{out}");
    }
}
