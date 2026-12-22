//! The Send as screen: the steps of `cmail send-as` as a checklist, for sending from your custom
//! address in Gmail, under Google's notice that it removes third-party "Send as" from January 2027.
//! The steps come from the core, so they are the ones `cmail send-as` prints. The screen only reads
//! the configuration file: it changes nothing and opens nothing.

use crate::addresses::program;
use cmail::config::Config;
use cmail::error::Result;
use cmail::send_as::{Guide, SendAs, LINKS};
use eframe::egui;
use std::path::Path;

/// Google's notice, as the README and docs/setup.md give it. The Send as screen draws it in every
/// state, so a guide that fails to load still shows it.
pub const NOTICE: &str = "Google has announced it will remove third-party \"Send as\" starting January 2027. \
     Check Google's help before relying on it: https://support.google.com/mail/answer/22370. \
     Receiving through Cloudflare forwarding is separate.";

/// The guide for the configuration file at `path`. It needs the settings receiving needs.
pub fn load(path: &Path) -> Result<Guide> {
    Ok(SendAs::check(Config::saved(path.to_path_buf())?)?.with_cmail(program(path)).guide())
}

/// What the screen says above the guide.
pub fn summary(guide: &Guide) -> String {
    format!("Send as {} from Gmail ({})", guide.address, guide.gmail)
}

/// The steps and checks that have been ticked. It lives outside the guide, so a reload keeps it.
#[derive(Default)]
pub struct Ticks(Vec<bool>);

/// An item's lines as one text: a line the guide wraps joins the one before it, a line it indents
/// further stays a line of its own, and the spaces that line up columns in a terminal go. Other spaces
/// stay: they can be in the path of a command.
pub fn reflow(lines: &[String]) -> String {
    let mut shown: Vec<String> = Vec::new();
    for line in lines {
        let words = match line.split_once(" : ").filter(|_| line.starts_with(' ')) {
            Some((name, value)) => format!("{} : {}", name.trim(), value.trim()),
            None => line.trim().to_string(),
        };
        match shown.last_mut() {
            Some(last) if !line.starts_with(' ') => *last = format!("{last} {words}"),
            _ => shown.push(words),
        }
    }
    shown.join("\n")
}

/// Draw the guide in the order `cmail send-as` prints it, with a box to tick for each step in
/// Gmail and each check. The January 2027 notice is drawn around it, in every state, by the screen.
pub fn view(ui: &mut egui::Ui, guide: &Guide, ticks: &mut Ticks) {
    for paragraph in &guide.before {
        ui.label(reflow(paragraph));
    }
    ticks.0.resize(guide.steps.len() + guide.verify.items.len(), false);
    let (steps, checks) = ticks.0.split_at_mut(guide.steps.len());
    crate::subheading(ui, "Steps in Gmail");
    for (index, (step, ticked)) in guide.steps.iter().zip(steps).enumerate() {
        tick(ui, ticked, format!("{}. {}", index + 1, reflow(step)));
    }
    ui.label(&guide.repeat);
    ui.label("Open these pages in your browser:");
    for link in LINKS {
        ui.label(link);
    }
    crate::subheading(ui, &guide.blocked.heading);
    for item in &guide.blocked.items {
        ui.label(reflow(item));
    }
    crate::subheading(ui, &guide.verify.heading);
    for (item, ticked) in guide.verify.items.iter().zip(checks) {
        tick(ui, ticked, reflow(item));
    }
}

/// A box to tick, drawn as `ui.checkbox` draws one but beside the first line of its text, so a
/// step of several lines reads as a list item rather than a box floating beside the middle. The
/// whole text is the box's name and, as with `ui.checkbox`, a click on it ticks the box.
fn tick(ui: &mut egui::Ui, ticked: &mut bool, text: String) -> egui::Response {
    let spacing = ui.spacing();
    let (icon, inner, gap, height) =
        (spacing.icon_width, spacing.icon_width_inner, spacing.icon_spacing, spacing.interact_size.y);
    let width = (ui.available_width() - icon - gap).max(0.0);
    let galley = egui::WidgetText::from(text.as_str()).into_galley(
        ui,
        Some(egui::TextWrapMode::Wrap),
        width,
        egui::TextStyle::Button,
    );
    let line = galley.rows.first().map_or(galley.size().y, |row| row.height());
    // A one-line step is as tall as `ui.checkbox`; a longer one keeps that space above its first line.
    let pad = ((height - line) / 2.0).max(0.0);
    let size = egui::vec2(icon + gap + galley.size().x, galley.size().y + 2.0 * pad);
    let (rect, mut response) = ui.allocate_exact_size(size, egui::Sense::click());
    if response.clicked() {
        *ticked = !*ticked;
        response.mark_changed();
    }
    response
        .widget_info(|| egui::WidgetInfo::selected(egui::accesskit::Role::CheckBox, ui.is_enabled(), *ticked, &text));
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact(&response);
        let center = egui::pos2(rect.left() + icon / 2.0, rect.top() + pad + line / 2.0);
        let frame = egui::Rect::from_center_size(center, egui::Vec2::splat(icon));
        let mark = egui::Rect::from_center_size(center, egui::Vec2::splat(inner));
        let painter = ui.painter();
        painter.rect(
            frame.expand(visuals.expansion),
            visuals.corner_radius,
            visuals.bg_fill,
            visuals.bg_stroke,
            egui::StrokeKind::Inside,
        );
        if *ticked {
            let points = vec![
                egui::pos2(mark.left(), mark.center().y),
                egui::pos2(mark.center().x, mark.bottom()),
                egui::pos2(mark.right(), mark.top()),
            ];
            painter.add(egui::Shape::line(points, visuals.fg_stroke));
        }
        painter.galley(egui::pos2(rect.left() + icon + gap, rect.top() + pad), galley, visuals.text_color());
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::describe;
    use crate::tests::{environment, TempDir};
    use crate::{send_as_view, State};
    use cmail::config;
    use egui::accesskit::Role;
    use egui_kittest::kittest::{NodeT, Queryable};
    use egui_kittest::Harness;

    const READY: &str = "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=contact,hello\n";

    fn guide() -> Guide {
        let directory = TempDir::new();
        load(&directory.config(READY)).unwrap()
    }

    fn window(state: State<Guide>) -> Harness<'static, Ticks> {
        let mut harness = crate::theme::harness().build_ui_state(
            move |ui, ticks: &mut Ticks| {
                send_as_view(ui, &state, &mut false, ticks);
            },
            Ticks::default(),
        );
        harness.set_size(egui::vec2(900.0, 1400.0));
        harness.run();
        harness
    }

    #[test]
    fn the_steps_are_those_cmail_send_as_prints_for_this_file() {
        let guide = guide();
        assert_eq!(guide.address, "contact@example.com");
        assert_eq!(guide.gmail, "owner@example.net");
        assert_eq!(guide.steps.len(), 5);
        let text = guide.text();
        assert!(text.contains("  3. Name + your custom address (first of: contact@example.com)\n"), "{text}");
        assert!(text.contains("       Username    : owner@example.net\n"), "{text}");
    }

    #[test]
    fn a_wrapped_line_joins_the_one_before_and_an_indented_one_stays_apart() {
        let guide = guide();
        assert_eq!(
            reflow(&guide.steps[3]),
            "SMTP settings — IMPORTANT, replace what Gmail pre-fills:
SMTP server : smtp.gmail.com
Port : 587
Username : owner@example.net
Password : Google App Password (NOT your Gmail password)
-> Google Account -> Security -> 2-Step Verification
-> App passwords -> generate one for \"Mail\""
        );
        assert_eq!(
            reflow(&guide.steps[4]),
            "Gmail emails a confirmation code to your custom address — it lands back in your Gmail via \
             Cloudflare forwarding. Paste the code."
        );
    }

    /// The item of the guide that gives commands, as the screen shows it.
    fn with_commands(guide: Guide) -> String {
        let window = window(State::Loaded(guide.clone()));
        let item = guide.blocked.items.iter().map(|item| reflow(item)).find(|item| item.contains("cmail")).unwrap();
        window.get_by_label(&item);
        item
    }

    #[test]
    fn commands_name_the_file_of_the_guide_as_it_is() {
        let _environment = environment();
        let directory = TempDir::new();
        let path = directory.0.join("my  mail : it's.env"); // two spaces, and the colon of a column
        std::fs::rename(directory.config(READY), &path).unwrap();
        let cmail = format!(r"cmail --config '{}/my  mail : it'\''s.env'", directory.0.display());
        let item = with_commands(load(&path).unwrap());
        for command in [format!("with {cmail} setup, then"), format!("({cmail} status shows")] {
            assert!(item.contains(&command), "{command}: {item}");
        }
    }

    #[test]
    fn commands_for_the_default_file_name_no_file() {
        let _environment = environment();
        let directory = TempDir::new();
        std::env::set_var("XDG_CONFIG_HOME", &directory.0); // put back when the test ends
        let path = config::default_path();
        std::fs::create_dir(path.parent().unwrap()).unwrap();
        std::fs::rename(directory.config(READY), &path).unwrap();
        let item = with_commands(load(&path).unwrap());
        for command in ["with cmail setup, then", "(cmail status shows"] {
            assert!(item.contains(command), "{command}: {item}");
        }
    }

    #[test]
    fn the_checklist_shows_every_step_check_and_link_of_cmail_send_as() {
        let guide = guide();
        let window = window(State::Loaded(guide.clone()));
        window.get_by_label("Send as");
        window.get_by_label("Send as contact@example.com from Gmail (owner@example.net)");
        for (index, step) in guide.steps.iter().enumerate() {
            let label = format!("{}. {}", index + 1, reflow(step));
            assert_eq!(window.get_by_label(&label).accesskit_node().role(), Role::CheckBox);
        }
        for check in &guide.verify.items {
            assert_eq!(window.get_by_label(&reflow(check)).accesskit_node().role(), Role::CheckBox);
        }
        for paragraph in guide.before.iter().chain(&guide.blocked.items) {
            window.get_by_label(&reflow(paragraph));
        }
        for text in [
            guide.repeat.as_str(),
            "If blocked",
            "Verify from a DIFFERENT mailbox (not owner@example.net)",
            "https://myaccount.google.com/apppasswords",
            "https://mail.google.com/mail/u/0/#settings/accounts",
        ] {
            window.get_by_label(text);
        }
    }

    #[test]
    fn the_january_2027_notice_is_shown_first() {
        let window = window(State::Loaded(guide()));
        assert!(NOTICE.contains("January 2027"));
        let notice = window.get_by_label(NOTICE).rect();
        let first_step = window.query_all_by_role(Role::CheckBox).next().unwrap().rect();
        assert!(notice.bottom() <= first_step.top(), "the notice comes before the steps");
    }

    #[test]
    fn a_box_sits_beside_the_first_line_of_its_step() {
        let guide = guide();
        let window = window(State::Loaded(guide.clone()));
        let label = format!("4. {}", reflow(&guide.steps[3]));
        let step = window.get_by_label(&label).rect();
        assert!(step.height() > 3.0 * 22.0, "step 4 runs over several lines: {step:?}");
        // The box is the 16 pt square painted inside the step's rect.
        let boxes: Vec<egui::Rect> = window
            .output()
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect)
                    if (rect.rect.width() - 16.0).abs() < 3.0 && (rect.rect.height() - 16.0).abs() < 3.0 =>
                {
                    Some(rect.rect)
                }
                _ => None,
            })
            .filter(|rect| step.contains_rect(rect.shrink(2.0)))
            .collect();
        assert_eq!(boxes.len(), 1, "{boxes:?}");
        let top = boxes[0].top() - step.top();
        assert!((0.0..=6.0).contains(&top), "the box is {top} pt below the step's top, beside its first line");
    }

    #[test]
    fn a_step_is_ticked_and_stays_ticked() {
        let guide = guide();
        let mut window = window(State::Loaded(guide.clone()));
        let first = format!("1. {}", reflow(&guide.steps[0]));
        window.get_by_label(&first).click();
        window.run();
        assert_eq!(window.state().0[..2], [true, false]);
        window.get_by_label(&first).click();
        window.run();
        assert!(!window.state().0[0], "a second click unticks it");
    }

    #[test]
    fn a_file_without_what_receiving_needs_says_to_run_setup() {
        let _environment = environment();
        let directory = TempDir::new();
        let error = load(&directory.config("DOMAIN=example.com\nADDRESSES=contact\n")).err().unwrap();
        assert_eq!(
            describe(&error),
            "no DEST_EMAIL in config — run setup on the Setup screen first so receiving works"
        );
        let window = window(State::Failed(describe(&error)));
        window.get_by_label("Could not load the guide");
        window.get_by_label(NOTICE);
        assert_eq!(window.query_all_by_role(Role::CheckBox).count(), 0);
    }

    #[test]
    fn the_notice_shows_while_the_guide_loads() {
        let window = window(State::Loading);
        window.get_by_label(NOTICE);
    }

    #[test]
    fn a_missing_file_says_to_run_setup_and_is_not_created() {
        let _environment = environment();
        let directory = TempDir::new();
        let path = directory.0.join("config.env");
        let error = load(&path).err().unwrap();
        assert_eq!(describe(&error), "no DOMAIN in config — run setup on the Setup screen first so receiving works");
        assert!(!path.exists(), "the screen only reads");
    }
}
