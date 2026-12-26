//! The domain selector: which domain the screens about one domain show.
//!
//! It is in the sidebar, above the screens. With one domain it is only a label; with several it offers all of them or
//! each one. The names come from the configuration files, so Cloudflare is not asked for them.

use crate::site::Home;
use crate::theme;
use cmail::config;
use cmail::domains::State;
use cmail::error::{config_error, Result};
use eframe::egui;

/// The choice of every domain at once.
pub const ALL: &str = "All domains";
/// The selector's name for a screen reader.
pub const NAME: &str = "Domain";
/// The status of a screen that needs one domain while all of them are selected.
pub const ASK: &str = "Choose a domain";

/// The domains to choose from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Domains {
    /// In the order that `cmail domains list` has them.
    names: Vec<String>,
    /// The app's file is there too, without a valid `DOMAIN`: it has settings to correct.
    nameless: bool,
}

impl Domains {
    pub fn read(home: &Home) -> Result<Domains> {
        let entries = home.entries()?;
        let is_name = |name: &str| config::domain_valid(name) && name == name.to_ascii_lowercase();
        let used = entries.iter().filter(|entry| entry.state != State::Unused && is_name(&entry.domain));
        Ok(Domains {
            names: used.map(|entry| entry.domain.clone()).collect(),
            nameless: entries.iter().any(|entry| entry.domain.is_empty()),
        })
    }

    pub fn has(&self, domain: &str) -> bool {
        self.names.iter().any(|name| name == domain)
    }

    /// The domain that there is, when it is the only one.
    pub fn only(&self) -> Option<&str> {
        match self.names.as_slice() {
            [only] if !self.nameless => Some(only),
            _ => None,
        }
    }

    /// Whether the app's file has settings but no valid `DOMAIN`.
    pub fn has_nameless(&self) -> bool {
        self.nameless
    }

    /// Whether there is anything to choose.
    pub fn is_choice(&self) -> bool {
        !self.names.is_empty() && self.only().is_none()
    }

    /// The domain that a screen which can show all of them is about: the one selected in `home`, when there is a
    /// choice. Without one, the screen also has the record that is not offered because its name is not valid.
    pub fn chosen<'a>(&self, home: &'a Home) -> Option<&'a str> {
        home.selected().filter(|_| self.is_choice())
    }

    /// `domain`, as it was given to the app, if it is configured.
    pub fn find(&self, domain: &str) -> Result<String> {
        let name = domain.to_ascii_lowercase();
        if self.has(&name) {
            return Ok(name);
        }
        config_error(match self.names.as_slice() {
            [] => format!("{name} is not configured, and no other domain is"),
            names => format!("{name} is not one of the configured domains: {}", names.join(", ")),
        })
    }
}

/// Draw the selector in the sidebar, with the `selected` domain or all of them; the new choice, once there is one.
pub fn view(ui: &mut egui::Ui, domains: &Domains, selected: Option<&str>) -> Option<Option<String>> {
    if let Some(only) = domains.only() {
        // One line, cut off if it is long: the whole name shows on hover and is what a screen reader gets.
        ui.add(egui::Label::new(egui::RichText::new(only).color(theme::MUTED)).truncate());
        return None;
    }
    if !domains.is_choice() {
        return None;
    }
    let shown = selected.unwrap_or(ALL);
    let room = ui.available_width();
    let widest = domains.names.iter().map(|name| theme::width(ui, name.as_str())).fold(0.0, f32::max);
    // The menu is as wide as the longest name, which wraps only if it does not fit the window.
    let menu = widest.min(ui.ctx().content_rect().width() * 0.7) + 2.0 * ui.spacing().button_padding.x;
    let mut choice = None;
    let combo = egui::ComboBox::from_id_salt("domain").selected_text(shown).width(room).truncate();
    let answer = combo.show_ui(ui, |ui| {
        ui.set_min_width(menu);
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
        let mut option = |name: &str, value: Option<&str>| {
            let option = ui.selectable_label(selected == value, name);
            if option.gained_focus() {
                option.scroll_to_me(None);
            }
            if option.clicked() {
                choice = Some(value.map(str::to_string));
            }
        };
        option(ALL, None);
        domains.names.iter().for_each(|name| option(name, Some(name)));
    });
    let selector = answer.response;
    let is_open = egui::ComboBox::is_open(ui.ctx(), selector.id);
    if choice.is_some() {
        egui::Popup::close_all(ui.ctx());
    }
    // The menu has gone, and an option had the keyboard focus: it goes back where it came from.
    let by_pointer = ui.input(|input| input.pointer.any_click());
    if answer.inner.is_some() && (choice.is_some() || !is_open) && !by_pointer {
        selector.request_focus();
    }
    ui.ctx().accesskit_node_builder(selector.id, |node| {
        node.set_label(NAME);
        // AT-SPI has no value for a combo box, so on Linux a screen reader gets it as the description.
        if cfg!(target_os = "linux") {
            node.set_description(shown);
        }
    });
    let spacing = ui.spacing();
    let room = room - 2.0 * spacing.button_padding.x - spacing.icon_width - spacing.icon_spacing;
    if theme::width(ui, shown) > room {
        selector.on_hover_text(shown); // it is cut off
    }
    choice
}

/// Draw the screen called `heading`, which needs one domain, while all of them are selected, with what `above` draws
/// first; the domain chosen on it, and whether that was from the keyboard.
pub fn ask(
    ui: &mut egui::Ui,
    heading: &str,
    domains: &Domains,
    above: impl FnOnce(&mut egui::Ui),
) -> Option<(String, bool)> {
    let mut chosen = None;
    crate::headline(ui, heading, ASK);
    crate::rule(ui);
    crate::page(ui, heading, |ui| {
        above(ui);
        ui.label(
            "This screen is about one domain. Choose it here, or in the Domain list above the screens on the left:",
        );
        ui.add_space(theme::GAP);
        for name in &domains.names {
            let button = ui.add(egui::Button::new(name.as_str()).wrap());
            if button.gained_focus() {
                button.scroll_to_me(None);
            }
            if button.clicked() {
                chosen = Some((name.clone(), button.has_focus()));
            }
        }
        crate::scroll_with_keys(ui);
    });
    chosen
}
