//! The Send as screen: the steps of `cmail send-as` as a checklist, for sending from your custom
//! address in Gmail, under Google's notice that it removes third-party "Send as" from January 2027.
//! The steps come from the core, so they are the ones `cmail send-as` prints. The screen only reads
//! the configuration file: it changes nothing and opens nothing.

use cmail::config::Config;
use cmail::error::Result;
use cmail::send_as::{Guide, SendAs, LINKS};
use eframe::egui;
use std::path::Path;

/// Google's notice, as the README and docs/setup.md give it.
pub const NOTICE: &str = "Google has announced it will remove third-party \"Send as\" starting January 2027. \
     Check Google's help before relying on it: https://support.google.com/mail/answer/22370. \
     Receiving through Cloudflare forwarding is separate.";

/// The guide for the configuration file at `path`. It needs the settings receiving needs.
pub fn load(path: &Path) -> Result<Guide> {
    Ok(SendAs::check(Config::saved(path.to_path_buf())?)?.guide())
}

/// What the screen says above the guide.
pub fn summary(guide: &Guide) -> String {
    format!("Send as {} from Gmail ({})", guide.address, guide.gmail)
}

/// The steps and checks that have been ticked. It lives outside the guide, so a reload keeps it.
#[derive(Default)]
pub struct Ticks(Vec<bool>);

/// An item's lines as one text: a line the guide wraps joins the one before it, a line it indents
/// further stays a line of its own, and the spaces that line up columns in a terminal go.
pub fn reflow(lines: &[String]) -> String {
    let mut shown: Vec<String> = Vec::new();
    for line in lines {
        let words = line.split_whitespace().collect::<Vec<_>>().join(" ");
        match shown.last_mut() {
            Some(last) if !line.starts_with(' ') => *last = format!("{last} {words}"),
            _ => shown.push(words),
        }
    }
    shown.join("\n")
}

/// Draw the notice, then the guide in the order `cmail send-as` prints it, with a box to tick for
/// each step in Gmail and each check.
pub fn view(ui: &mut egui::Ui, guide: &Guide, ticks: &mut Ticks) {
    ui.label(egui::RichText::new(NOTICE).strong());
    ui.add_space(8.0);
    for paragraph in &guide.before {
        ui.label(reflow(paragraph));
    }
    ticks.0.resize(guide.steps.len() + guide.verify.items.len(), false);
    let (steps, checks) = ticks.0.split_at_mut(guide.steps.len());
    crate::subheading(ui, "Steps in Gmail");
    for (index, (step, ticked)) in guide.steps.iter().zip(steps).enumerate() {
        ui.checkbox(ticked, format!("{}. {}", index + 1, reflow(step)));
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
        ui.checkbox(ticked, reflow(item));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::describe;
    use crate::tests::{environment, TempDir};
    use crate::{send_as_view, State};
    use egui::accesskit::Role;
    use egui_kittest::kittest::{NodeT, Queryable};
    use egui_kittest::Harness;

    const READY: &str = "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=contact,hello\n";

    fn guide() -> Guide {
        let directory = TempDir::new();
        load(&directory.config(READY)).unwrap()
    }

    fn window(state: State<Guide>) -> Harness<'static, Ticks> {
        let header = crate::tests::header();
        let mut harness = Harness::new_ui_state(
            move |ui, ticks: &mut Ticks| {
                send_as_view(ui, &state, &header, &mut false, ticks);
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
        assert_eq!(window.query_all_by_role(Role::CheckBox).count(), 0);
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
