//! The look of the app in one place: its colours, type, spacing and the states of its widgets.
//!
//! It follows the cmail website (`docs/assets/styles.css`): black text on white, one gray for
//! what is secondary, and green only for what is active or selected, never as a fill or as text
//! on white. Regions are separated by space and 1 px lines; only dialogs and menus, which float
//! above the window, have a shadow.

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Response, RichText, Shadow,
    Stroke, TextStyle, Visuals,
};
use std::sync::Arc;

// The website's four colours: --ink, --paper, --muted and --accent.
pub const TEXT: Color32 = Color32::from_rgb(0x00, 0x00, 0x00);
pub const SURFACE: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);
/// Secondary text, 4.8:1 on white, and the border of a control.
pub const MUTED: Color32 = Color32::from_rgb(0x6B, 0x72, 0x80);
/// Active or selected only: the screen shown, a choice made.
pub const ACCENT: Color32 = Color32::from_rgb(0x22, 0xC5, 0x5E);
/// Error text. The usual #EF4444 is 3.8:1 on white, below AA; this red is 6.5:1.
pub const DANGER: Color32 = Color32::from_rgb(0xB9, 0x1C, 0x1C);
/// Warning text: the website's --warn, 5.0:1 on white (#F59E0B would be 2.1:1).
pub const WARNING: Color32 = Color32::from_rgb(0xB4, 0x53, 0x09);
/// Lines between rows and regions: the gray at 35% on white. They carry no information of their
/// own, so they stay quieter than a control's border.
pub const LINE: Color32 = Color32::from_rgb(0xCB, 0xCE, 0xD2);
/// The highlight behind selected text: the gray at 25% on white, under black text at 14:1.
const SELECTION: Color32 = Color32::from_rgb(0xDA, 0xDC, 0xDF);
/// The highlight behind selected text on the black banner: under white text at 7.6:1, and
/// 2.8:1 against the black band so the selection still shows.
const SELECTION_ON_BLACK: Color32 = Color32::from_rgb(0x4B, 0x55, 0x63);

/// One radius for buttons, fields, menus and dialogs.
pub const RADIUS: u8 = 6;
/// How far a black button's ring reaches past its rect: the 3 px gap plus the 2 px stroke.
/// A clip rect grown by this much keeps the whole ring in view at a scroll viewport's edge.
const RING_REACH: f32 = 3.0 + 2.0;
/// The spacing scale is multiples of 4: 4, 8, 12, 16, 24, 32.
pub const GAP: f32 = 8.0;

const DISPLAY: &str = "display";
const SEMIBOLD: &str = "semibold";

/// Source Serif 4 Display for headings echoes the website's Iowan Old Style; IBM Plex Sans
/// (400 and 600) carries everything else, and IBM Plex Mono shows what one copies: addresses,
/// DNS records, commands. All three are under the SIL Open Font License (assets/fonts).
fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let faces: [(&str, &'static [u8]); 4] = [
        ("plex-sans", include_bytes!("../assets/fonts/IBMPlexSans-Regular.ttf")),
        ("plex-sans-semibold", include_bytes!("../assets/fonts/IBMPlexSans-SemiBold.ttf")),
        ("plex-mono", include_bytes!("../assets/fonts/IBMPlexMono-Regular.ttf")),
        ("source-serif-display", include_bytes!("../assets/fonts/SourceSerif4Display-Regular.ttf")),
    ];
    for (name, bytes) in faces {
        fonts.font_data.insert(name.to_owned(), Arc::new(FontData::from_static(bytes)));
    }
    // egui's own fonts stay behind each face, for the symbols and scripts Plex does not cover.
    let fallback = |first: &str, family: FontFamily| {
        let mut list = vec![first.to_owned()];
        list.extend(FontDefinitions::default().families.get(&family).cloned().unwrap_or_default());
        list
    };
    let sans = fallback("plex-sans", FontFamily::Proportional);
    let semibold = fallback("plex-sans-semibold", FontFamily::Proportional);
    let display = fallback("source-serif-display", FontFamily::Proportional);
    let mono = fallback("plex-mono", FontFamily::Monospace);
    fonts.families.insert(FontFamily::Proportional, sans);
    fonts.families.insert(FontFamily::Monospace, mono);
    fonts.families.insert(FontFamily::Name(SEMIBOLD.into()), semibold);
    fonts.families.insert(FontFamily::Name(DISPLAY.into()), display);
    fonts
}

/// Plex Sans at 600: headings below the page's, column titles, the screen shown.
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

/// The serif of page headings.
pub fn display(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(DISPLAY.into()))
}

/// Text that stands out by weight, such as a column title. egui's `strong()` only darkens the
/// colour, and body text is already black.
pub fn strong(text: impl Into<String>) -> RichText {
    RichText::new(text).font(semibold(13.0)).color(TEXT)
}

/// Install the fonts and the light style. The app has one theme, as the website does.
pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.set_theme(egui::ThemePreference::Light);
    ctx.style_mut_of(egui::Theme::Light, style);
}

fn style(style: &mut egui::Style) {
    // A type scale of 12 / 13 / 15 / 24 at macOS density (13 pt body text, 22 pt controls), so the
    // whole Setup form still fits a 720×420 window; size alone shows the hierarchy.
    style.text_styles = [
        (TextStyle::Small, FontId::proportional(12.0)),
        (TextStyle::Body, FontId::proportional(13.0)),
        // Buttons stay at 400: checkboxes and radio buttons use this style for their labels too,
        // and a checklist in 600 would shout. Buttons are told apart by their border instead.
        (TextStyle::Button, FontId::proportional(13.0)),
        (TextStyle::Monospace, FontId::monospace(12.0)),
        (TextStyle::Heading, display(24.0)),
    ]
    .into();

    let spacing = &mut style.spacing;
    spacing.item_spacing = egui::vec2(GAP, 4.0);
    spacing.button_padding = egui::vec2(10.0, 3.0);
    spacing.interact_size.y = 22.0;
    spacing.window_margin = Margin::same(24);
    spacing.menu_margin = Margin::same(8);
    spacing.indent = 16.0;
    spacing.icon_width = 16.0;
    spacing.icon_width_inner = 9.0;
    spacing.icon_spacing = 8.0;
    let mut scroll = egui::style::ScrollStyle::thin();
    // The handle is drawn in the text colour, faded, so it shows on white without a tint.
    scroll.foreground_color = true;
    scroll.dormant_handle_opacity = 0.25;
    scroll.active_handle_opacity = 0.45;
    scroll.interact_handle_opacity = 0.7;
    scroll.dormant_background_opacity = 0.0;
    scroll.active_background_opacity = 0.0;
    scroll.interact_background_opacity = 0.0;
    spacing.scroll = scroll;

    // State changes only, and short: egui cannot read the system's reduce-motion setting, so
    // what moves (a menu opening, a panel collapsing) is kept to 120 ms.
    style.animation_time = 0.12;
    style.visuals = visuals();
}

fn visuals() -> Visuals {
    let mut visuals = Visuals::light();
    let radius = CornerRadius::same(RADIUS);
    let widget = |stroke: Stroke, expansion: f32| egui::style::WidgetVisuals {
        bg_fill: SURFACE,
        weak_bg_fill: SURFACE,
        bg_stroke: stroke,
        corner_radius: radius,
        fg_stroke: Stroke::new(1.0, TEXT),
        expansion,
    };
    // At rest a control has a 1 px black border on white; hover thickens it; focus and press
    // thicken it and grow the control by 2 px, the ring a keyboard user follows. None of them
    // changes the fill, so text keeps its 21:1 contrast in every state.
    visuals.widgets.noninteractive = widget(Stroke::new(1.0, LINE), 0.0);
    visuals.widgets.inactive = widget(Stroke::new(1.0, TEXT), 0.0);
    visuals.widgets.hovered = widget(Stroke::new(2.0, TEXT), 0.0);
    visuals.widgets.active = widget(Stroke::new(2.0, TEXT), 2.0);
    visuals.widgets.open = widget(Stroke::new(2.0, TEXT), 0.0);

    visuals.override_text_color = None;
    visuals.weak_text_color = Some(MUTED);
    visuals.hyperlink_color = TEXT;
    visuals.warn_fg_color = WARNING;
    visuals.error_fg_color = DANGER;
    visuals.selection.bg_fill = SELECTION;
    visuals.selection.stroke = Stroke::new(2.0, TEXT);
    visuals.text_cursor.stroke = Stroke::new(2.0, TEXT);

    visuals.panel_fill = SURFACE;
    visuals.window_fill = SURFACE;
    visuals.faint_bg_color = SURFACE;
    visuals.extreme_bg_color = SURFACE;
    visuals.text_edit_bg_color = Some(SURFACE);
    visuals.grid.striped = false;

    // Dialogs, menus and tooltips float, so they alone get a shadow, from one token.
    let float = Shadow { offset: [0, 8], blur: 24, spread: 0, color: Color32::from_black_alpha(30) };
    visuals.window_shadow = float;
    visuals.popup_shadow = float;
    visuals.window_stroke = Stroke::new(1.0, TEXT);
    visuals.window_corner_radius = radius;
    visuals.menu_corner_radius = radius;
    visuals.window_highlight_topmost = false;
    visuals
}

/// How a status reads. Colour is never the only cue: the word itself says the same.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tone {
    /// Done or fine: black, like the text around it.
    Plain,
    /// Off, empty or not read: gray.
    Quiet,
    /// Waiting on the user or on Cloudflare: amber text.
    Warn,
    /// Failed or blocked: red text.
    Bad,
}

impl Tone {
    pub fn color(self) -> Color32 {
        match self {
            Tone::Plain => TEXT,
            Tone::Quiet => MUTED,
            Tone::Warn => WARNING,
            Tone::Bad => DANGER,
        }
    }
}

/// The tone of a status as the core words it: "fail: …", "pending", "disabled (ready)", "not set".
/// The first word, or the first two for "not …" and "could not …", decides; a word not listed
/// here is plain.
pub fn tone_of(status: &str) -> Tone {
    let head = status.split([':', '(']).next().unwrap_or_default().trim();
    match head {
        "fail" | "failed" | "blocked" | "invalid" | "could not read" => Tone::Bad,
        "warn" | "pending" | "initializing" | "incomplete" | "unverified" | "unregistered" | "manual" => Tone::Warn,
        "disabled" | "not configured" | "not read" | "not set" | "unused" | "skipped" | "nothing" | "no address" => {
            Tone::Quiet
        }
        _ => Tone::Plain,
    }
}

/// A status in its tone, for a table cell or a line.
pub fn toned(status: impl Into<String>) -> RichText {
    let status = status.into();
    let tone = tone_of(&status);
    RichText::new(status).color(tone.color())
}

/// What one copies, such as an address or a setting's name, in Plex Mono.
pub fn mono(text: impl Into<String>) -> RichText {
    RichText::new(text).text_style(TextStyle::Monospace).color(TEXT)
}

/// `text` laid out to wrap at `width`, as a table cell that must not push the next column away.
pub fn wrapped(ui: &egui::Ui, text: impl Into<egui::WidgetText>, width: f32) -> Arc<egui::Galley> {
    text.into().into_galley(ui, Some(egui::TextWrapMode::Wrap), width, TextStyle::Body)
}

/// The text of a field as typed, for [`egui::TextEdit::layouter`]. Plex Sans places a backtick over the letter before
/// it, like an accent, so such marks are drawn in Plex Mono, which does not.
pub fn field_text(ui: &egui::Ui, text: &dyn egui::TextBuffer, _width: f32) -> Arc<egui::Galley> {
    let body = TextStyle::Body.resolve(ui.style());
    let mono = FontId::monospace(body.size);
    let mut job = egui::text::LayoutJob { break_on_newline: false, ..Default::default() };
    for part in text.as_str().split_inclusive(['`', '´', '¨']) {
        let (before, mark) = part.split_at(part.trim_end_matches(['`', '´', '¨']).len());
        for (piece, font) in [(before, &body), (mark, &mono)] {
            if !piece.is_empty() {
                job.append(piece, 0.0, egui::TextFormat::simple(font.clone(), TEXT));
            }
        }
    }
    ui.painter().layout_job(job)
}

/// The width `text` takes on one line.
pub fn width(ui: &egui::Ui, text: impl Into<egui::WidgetText>) -> f32 {
    wrapped(ui, text, f32::INFINITY).size().x
}

/// How wide the first column of a table and its column of long texts are in `room`, when their longest texts take
/// `first` and `long`: a long address then wraps too, instead of pushing the last column out of the window.
pub fn columns(room: f32, first: f32, long: f32) -> (f32, f32) {
    let first = first.min((room - long.min(room / 2.0)).max(180.0));
    (first, (room - first).max(120.0))
}

/// Setup's nine steps as a strip of segments: done ones black, the one running green, the rest
/// light. The status line above it says the same in words, so the strip adds no text of its own.
pub fn steps(ui: &mut egui::Ui, current: usize, total: usize) {
    let (gap, height) = (4.0, 4.0);
    let width = ui.available_width().min(480.0);
    // Painted into space, not allocated as a widget: the strip comes and goes with a run, and the
    // widgets after it must keep their ids, and with them the keyboard focus.
    let rect = egui::Rect::from_min_size(ui.cursor().min + egui::vec2(0.0, 4.0), egui::vec2(width, height));
    ui.add_space(height + 8.0);
    let segment = (width - gap * (total as f32 - 1.0)) / total as f32;
    for index in 0..total {
        let left = rect.left() + index as f32 * (segment + gap);
        let cell = egui::Rect::from_min_size(egui::pos2(left, rect.top()), egui::vec2(segment, height));
        let color = match (index + 1).cmp(&current) {
            std::cmp::Ordering::Less => TEXT,
            std::cmp::Ordering::Equal => ACCENT,
            std::cmp::Ordering::Greater => LINE,
        };
        ui.painter().rect_filled(cell, 1.0, color);
    }
}

/// A test window that draws with this theme, as the app does, so tests see the fonts it ships.
#[cfg(test)]
pub fn harness<State>() -> egui_kittest::HarnessBuilder<State> {
    egui_kittest::HarnessBuilder::default().with_theme(egui::Theme::Light).with_context_setup(install)
}

/// The main action of a screen or dialog: black, with white text. Everything else is outlined.
pub fn primary(ui: &mut egui::Ui, text: &str) -> Response {
    primary_enabled(ui, true, text)
}

/// [`primary`], greyed out and inert unless `enabled`.
pub fn primary_enabled(ui: &mut egui::Ui, enabled: bool, text: &str) -> Response {
    let button = egui::Button::new(RichText::new(text).font(semibold(13.0)).color(SURFACE)).fill(TEXT);
    let response = ui.add_enabled(enabled, button);
    // A border on a black fill does not show: hover, focus and press draw the 2 px ring 3 px outside.
    if response.hovered() || response.has_focus() || response.is_pointer_button_down_on() {
        let ring = response.rect.expand(3.0);
        // The ring reaches past the button, beyond a scroll viewport's edge, so paint it through
        // a clip rect grown to fit — but never past the window, which clips it anyway.
        let mut painter = ui.painter().clone();
        painter.set_clip_rect(ui.clip_rect().expand(RING_REACH).intersect(ui.ctx().viewport_rect()));
        painter.rect_stroke(ring, RADIUS + 3, Stroke::new(2.0, TEXT), egui::StrokeKind::Outside);
    }
    response
}

/// Make `ui` draw white on black, for the banner: text and borders turn white, and the
/// focus ring with them, so every control keeps its contrast (21:1).
pub fn invert(ui: &mut egui::Ui) {
    let visuals = ui.visuals_mut();
    visuals.override_text_color = Some(SURFACE);
    for state in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        state.bg_fill = TEXT;
        state.weak_bg_fill = TEXT;
        state.bg_stroke.color = SURFACE;
        state.fg_stroke.color = SURFACE;
    }
    // Selected text is drawn in the selection stroke colour over its fill: white on a dark gray.
    visuals.selection.bg_fill = SELECTION_ON_BLACK;
    visuals.selection.stroke.color = SURFACE;
}

/// The frame of an offer above every screen, which stays there until it is answered: only outlined, so that the black
/// band is left for news.
pub fn offer_frame() -> egui::Frame {
    let line = Stroke::new(1.0, LINE);
    egui::Frame::NONE.stroke(line).corner_radius(CornerRadius::same(RADIUS)).inner_margin(Margin::symmetric(16, 12))
}

/// The frame of the banner above every screen: a black band, the one inverted region.
pub fn banner_frame() -> egui::Frame {
    egui::Frame::NONE.fill(TEXT).corner_radius(CornerRadius::same(RADIUS)).inner_margin(Margin::symmetric(16, 12))
}

/// A 1 px line under a table row, across the width the table may use.
pub fn row_line(ui: &egui::Ui, row: egui::Rect, color: Color32) {
    let y = row.bottom() + ui.spacing().item_spacing.y / 2.0;
    // A grid reaches past its first and its last cell by the same margin, which is not part of the table.
    let grid = ui.max_rect().x_range();
    let margin = row.left() - grid.min;
    ui.painter().hline(row.left()..=grid.max - margin, y, Stroke::new(1.0, color));
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::kittest::Queryable;

    /// WCAG 2 contrast ratio of two opaque colours.
    fn contrast(a: Color32, b: Color32) -> f32 {
        fn luminance(c: Color32) -> f32 {
            let channel = |v: u8| {
                let s = f32::from(v) / 255.0;
                if s <= 0.04045 {
                    s / 12.92
                } else {
                    ((s + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
        }
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn selected_text_on_the_banner_keeps_its_contrast() {
        let seen = std::rc::Rc::new(std::cell::RefCell::new(None));
        let sink = seen.clone();
        let mut harness = harness().build_ui(move |ui| {
            invert(ui);
            *sink.borrow_mut() = Some(ui.visuals().selection);
        });
        harness.run();
        let selection = seen.borrow().expect("the banner was drawn");
        let ratio = contrast(selection.stroke.color, selection.bg_fill);
        assert!(ratio >= 4.5, "selected banner text is {ratio:.2}:1");
        assert_ne!(selection.bg_fill, TEXT, "the selection must show on the black band");
    }

    #[test]
    fn selected_text_on_white_keeps_its_contrast() {
        let ratio = contrast(TEXT, SELECTION);
        assert!(ratio >= 4.5, "selected text is {ratio:.2}:1");
    }

    #[test]
    fn a_backtick_in_a_text_field_is_drawn_after_its_letter() {
        let mut harness = harness().build_ui_state(
            |ui, drawn: &mut Vec<f32>| {
                let galley = field_text(ui, &"a `x` e´".to_owned(), 400.0);
                *drawn = galley.rows[0].glyphs.iter().map(|glyph| glyph.pos.x).collect();
            },
            Vec::new(),
        );
        harness.run();
        let drawn = harness.state();
        assert_eq!(drawn.len(), 8, "every character is drawn");
        assert!(drawn.is_sorted_by(|left, right| left < right), "a mark is drawn over its letter: {drawn:?}");
    }

    #[test]
    fn a_status_takes_its_tone_from_its_first_words() {
        let cases = [
            ("fail: Cloudflare token check failed", Tone::Bad),
            ("blocked: CF_ZONE_ID is not set.", Tone::Bad),
            ("could not read", Tone::Bad),
            ("pending", Tone::Warn),
            ("unverified", Tone::Warn),
            ("manual: _dmarc.example.com is missing", Tone::Warn),
            ("disabled (ready)", Tone::Quiet),
            ("not set", Tone::Quiet),
            ("not configured", Tone::Quiet),
            ("pass: configuration ready", Tone::Plain),
            ("enabled", Tone::Plain),
            ("active", Tone::Plain),
            ("contact@example.com (disabled)", Tone::Plain),
        ];
        for (status, tone) in cases {
            assert_eq!(tone_of(status), tone, "{status}");
        }
    }

    /// The ring a black button draws around itself, as the pass's paint commands record it:
    /// the ring's rect and the clip rect it was painted through.
    fn ring_paint(shapes: &[egui::epaint::ClippedShape], button: egui::Rect) -> Option<(egui::Rect, egui::Rect)> {
        shapes.iter().find_map(|entry| match &entry.shape {
            egui::Shape::Rect(shape)
                if shape.rect == button.expand(3.0)
                    && shape.stroke == Stroke::new(2.0, TEXT)
                    && shape.stroke_kind == egui::StrokeKind::Outside =>
            {
                Some((shape.rect, entry.clip_rect))
            }
            _ => None,
        })
    }

    #[test]
    fn a_focused_primary_button_at_the_edge_of_a_scroll_area_keeps_its_whole_ring() {
        // A button at the top-left corner of the viewport touches two clip edges at once; one
        // below a gap touches only the left one, as on the Sending screen's scroll area.
        for (name, gap) in [("corner", 0.0), ("left edge", 24.0)] {
            let button = std::rc::Rc::new(std::cell::RefCell::new(None));
            let seen = button.clone();
            let mut harness = harness().build_ui(move |ui| {
                egui::ScrollArea::both().show(ui, |ui| {
                    ui.add_space(gap);
                    *seen.borrow_mut() = Some(primary(ui, "Send").rect);
                });
            });
            harness.run();
            harness.get_by_label("Send").focus();
            harness.run();
            let rect = button.borrow().expect("the button was drawn");
            let (ring, clip) = ring_paint(&harness.output().shapes, rect).expect("the focused button drew its ring");
            let outer = ring.expand(2.0);
            assert!(
                clip.contains_rect(outer),
                "{name}: the focus ring is cut off — it is painted through clip {clip:?}, which does not contain the ring's outer rect {outer:?}"
            );
        }
    }
}
