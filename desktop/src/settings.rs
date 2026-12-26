//! The Settings screen: every setting of one domain, changed with the checks of `cmail config set`, and existing
//! files imported as `cmail domains import` imports them. A change is saved for the domain on screen.
//!
//! A token is shown only as set or not set. A new one is typed into a masked field that starts
//! empty and is emptied when it is saved, so the window never holds or shows a token it could read
//! back. Each change asks first; No changes nothing. With `domains.json` a token can be shared, so the question about
//! it says which domains use it.
//!
//! Each setting's field has an id of its own for each domain, and a token field's state, undo history included, is
//! dropped once it closes, so undo in another field never brings a typed token back.

use crate::runner::describe;
use crate::site::{Home, Site};
use cmail::config::{self, TokenSet};
use cmail::context::Context;
use cmail::domains;
use cmail::error::{config_error, die, Result};
use cmail::store::shown;
use eframe::egui;
use egui::accesskit::{Live, Role};
use std::path::PathBuf;

/// One setting as the screen shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Setting {
    pub key: &'static str,
    pub secret: bool,
    /// The value, or `set` or `not set` for a token.
    pub shown: String,
    /// What a change starts with: the value, unless it is a token or redacted.
    pub start: String,
    /// A token of the domain's own beside `domains.json`: it cannot be removed, only replaced.
    pub own_token: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// The domain they are for: a change is saved for it, also when another domain is the default one by then.
    /// With `domains.json`, an import adds to both files instead of copying files.
    pub site: Site,
    /// Every setting; none when the file does not exist.
    pub rows: Vec<Setting>,
    /// What the last change did, or why it did not.
    pub outcome: Option<std::result::Result<Vec<String>, String>>,
    /// The outcome is of an import, so it is shown under Import; else under the settings.
    pub import: bool,
}

impl Settings {
    pub fn summary(&self) -> String {
        if self.rows.is_empty() {
            return "No configuration file yet".into();
        }
        let set = self.rows.iter().filter(|row| row.shown != "not set").count();
        format!("{set} of {} settings set", self.rows.len())
    }

    /// A change was saved.
    pub fn changed(&self) -> bool {
        matches!(self.outcome, Some(Ok(_)))
    }
}

/// Every setting saved for the domain of `site`, as `cmail config show` shows them.
pub fn load(site: Site) -> Result<Settings> {
    if !config::exists_or_link(&site.settings_path()) {
        return Ok(Settings { site, rows: Vec::new(), outcome: None, import: false });
    }
    let config = site.config()?;
    let rows = config::KEYS
        .into_iter()
        .map(|key| {
            let secret = config::is_secret(key);
            let value = if secret { String::new() } else { config::public_value(&config, key) };
            let shown = match (secret, config.get(key).is_empty()) {
                (true, false) => "set".to_string(),
                (_, true) => "not set".to_string(),
                (false, false) => value.clone(),
            };
            let start = if value == "<redacted>" { String::new() } else { value };
            let own_token = secret && config.token_key(key).is_some_and(|used| used != key);
            Setting { key, secret, shown, start, own_token }
        })
        .collect();
    Ok(Settings { site, rows, outcome: None, import: false })
}

/// What the user asked the screen to change.
pub enum Action {
    Save { key: &'static str, value: String },
    Import(Vec<PathBuf>),
}

/// Save one setting once the user approves it; then the settings as they are now, with the outcome.
pub fn save(ctx: &Context<'_>, site: Site, key: &'static str, value: String) -> Result<Settings> {
    let saved = set(ctx, &site, key, &value);
    load(site).map(|settings| Settings { outcome: Some(saved.map_err(|error| describe(&error))), ..settings })
}

fn set(ctx: &Context<'_>, site: &Site, key: &'static str, value: &str) -> Result<Vec<String>> {
    config::check_value(key, value)?;
    site.check_place()?;
    let change = match (value.is_empty(), config::is_secret(key)) {
        (true, _) => "Clear",
        (false, true) => "Replace",
        (false, false) => "Change",
    };
    if site.is_split() && config::is_secret(key) {
        return set_token(ctx, site, change, key, value);
    }
    if site.is_split() {
        refuse_unsaved(site, key, value)?;
    }
    let of_domain = match site.domain() {
        domain if site.is_split() && !domain.is_empty() => format!(" for {domain}"),
        _ => String::new(),
    };
    if !ctx.prompts.confirm(&format!("{change} {key}{of_domain} in {}?", site.settings_path().display())) {
        return die("cancelled — nothing was changed");
    }
    site.check_place()?; // again: the question can stay open for long
    config::set_checked(|| site.config(), None, key, value)?;
    Ok(vec![format!("Updated {key} (value hidden).")])
}

/// The core's refusal of a change that `domains.json` never takes, to be shown instead of a question: another DOMAIN,
/// or a setting without a domain to save it for. This saves nothing. DRY_RUN is refused after the question, as the core
/// refuses it only while it saves.
fn refuse_unsaved(site: &Site, key: &str, value: &str) -> Result<()> {
    let saved = site.config()?;
    if saved.token_key(key).is_none() {
        return Ok(()); // domains.json is gone by now, and a single file takes every setting
    }
    match key {
        "DOMAIN" => config::set_checked(|| Ok(saved), None, key, value),
        _ if site.domain().is_empty() => saved.check_saveable(),
        _ => Ok(()),
    }
}

/// Change the token `key` that the domain uses beside `domains.json`: its own if it names one, else the shared one.
/// The question says which domains use it, as they all get the new one.
fn set_token(ctx: &Context<'_>, site: &Site, change: &str, key: &str, value: &str) -> Result<Vec<String>> {
    let store = config::store_beside(site.file())?.unwrap_or_default();
    let named = store.token_key(site.domain(), key);
    let saved = named.as_deref().unwrap_or(key);
    let users = store.users_of(key, saved);
    if named.is_some() && value.is_empty() {
        return config_error(format!("the token for {} must not be empty; nothing was saved", shown(&users)));
    }
    let used = match users.len() {
        0 => "No domain uses it".to_string(),
        1 => format!("Only {} uses it", users[0]),
        count => format!("{count} domains use it: {}", shown(&users)),
    };
    if !ctx.prompts.confirm(&format!("{change} {saved} in {}? {used}", site.file().display())) {
        return die("cancelled — nothing was changed");
    }
    site.check_place()?;
    match config::set_token(site.file(), key, None, named.is_some().then_some(site.domain()), value)? {
        TokenSet::Saved { key, .. } => Ok(vec![format!("Updated {key} (value hidden).")]),
        // Another program changed domains.json since the question: the shared one needs a question of its own.
        TokenSet::Shared { .. } => {
            config_error(format!("{} uses the shared token now; nothing was saved — press Reload first", site.domain()))
        }
    }
}

/// Import configuration files as `cmail domains import` does with the app's file as the default one, once the
/// user approves it; then the settings of `site`, the domain on screen, as they are now, with the outcome.
pub fn import(ctx: &Context<'_>, home: &Home, site: &Site, sources: Vec<PathBuf>) -> Result<Settings> {
    let imported = copy(ctx, &home.own_site_if_any(), &sources);
    let outcome = Some(imported.map_err(|error| describe(&error)));
    load(home.after_change(site)).map(|settings| Settings { outcome, import: true, ..settings })
}

fn copy(ctx: &Context<'_>, site: &Site, sources: &[PathBuf]) -> Result<Vec<String>> {
    let path = site.file();
    for source in sources {
        ctx.info(&source.display().to_string());
    }
    let question = if site.is_split() {
        let store = site.settings_path();
        format!("Add the settings in these files to {} and their tokens to {}?", store.display(), path.display())
    } else {
        let folder = path.with_file_name("domains");
        format!("Copy these files to {}, each to the file of its DOMAIN?", folder.display())
    };
    if !ctx.prompts.confirm(&question) {
        return die("cancelled — nothing was imported");
    }
    let imported = domains::import(path, sources)?;
    let warnings = imported.warnings("to see one first, use Preview on the Setup screen");
    let mut lines: Vec<String> = warnings.iter().map(|warning| format!("Warning: {warning}")).collect();
    lines.extend(imported.lines());
    lines.push(imported.note().into());
    Ok(lines)
}

/// The files typed into the import field, one full path per line.
pub fn paths(typed: &str) -> std::result::Result<Vec<PathBuf>, String> {
    let paths: Vec<PathBuf> = typed.lines().map(str::trim).filter(|line| !line.is_empty()).map(PathBuf::from).collect();
    if paths.is_empty() {
        return Err("Give the full path of at least one file.".into());
    }
    match paths.iter().find(|path| !path.is_absolute()) {
        Some(path) => {
            Err(format!("{} is not a full path; give each file's full path, starting with /.", path.display()))
        }
        None => Ok(paths),
    }
}

/// What has been typed on the screen. It lives outside [`Settings`], so a reload keeps it.
#[derive(Default)]
pub struct Form {
    /// The setting being changed and the value typed for it. A token's field starts empty.
    editing: Option<(&'static str, String)>,
    /// The files to import, one per line.
    import: String,
    /// Why the typed files cannot be imported.
    import_error: Option<String>,
    /// The field for a change has just opened: it gets the keyboard and is scrolled into view.
    focus: bool,
    /// The setting last opened for a change. Its button gets the keyboard back when the field closes.
    opened: Option<&'static str>,
    /// Give that button the keyboard on the next frame.
    refocus: bool,
    /// A change has just ended: scroll its outcome into view.
    reveal: bool,
    /// A change was refused or cancelled and its field stays open: the field gets the keyboard back,
    /// and the refusal is read with it.
    refused: Option<&'static str>,
    /// Give the field the keyboard on the next frame; the outcome is scrolled to instead of the field.
    refocus_field: bool,
    /// The last outcome is not shown any more: another change, or other files to import, came after it.
    dismissed: bool,
    /// An import has just ended: Import gets the keyboard back, or the field when nothing was imported.
    refocus_import: bool,
}

impl Form {
    /// A change ended with `settings`. What was typed for a saved change is done with, the outcome
    /// is scrolled into view, and a setting whose field has closed gets the keyboard back. That
    /// waits until now, so the question asked first could take the keyboard.
    pub fn finished(&mut self, settings: &Settings) {
        if settings.outcome.is_none() {
            return;
        }
        if settings.changed() {
            *self = Form { opened: self.opened, ..Form::default() };
        }
        self.reveal = true;
        self.dismissed = false;
        self.refocus = !settings.import && self.editing.is_none();
        self.refused = if settings.import { None } else { self.editing.as_ref().map(|(key, _)| *key) };
        self.refocus_field = self.refused.is_some();
        self.refocus_import = settings.import;
    }
}

/// The id of the field for `key` of the domain of `site`: each setting of each domain has its own, so no field loads
/// another's state, and undo never brings back what was typed for another domain.
fn field_id(site: &Site, key: &str) -> egui::Id {
    egui::Id::unique(("setting", site, key))
}

/// Draw the settings, the field for a change and the import; the change the user asked for, if any.
pub fn view(ui: &mut egui::Ui, settings: &Settings, form: &mut Form) -> Option<Action> {
    let mut action = None;
    // A token's field keeps nothing once it closes, undo history included.
    for row in settings.rows.iter().filter(|row| row.secret) {
        if form.editing.as_ref().is_none_or(|(key, _)| *key != row.key) {
            ui.ctx().data_mut(|data| data.remove::<egui::text_edit::TextEditState>(field_id(&settings.site, row.key)));
        }
    }
    if settings.rows.is_empty() {
        ui.label("There is no configuration file yet. Run cmail config init in a terminal to create it.");
    } else {
        // Grid cells do not wrap; values get the width the other columns leave, so Change stays in view.
        let wrapped = |ui: &egui::Ui, text: &str, width: f32| {
            egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Wrap), width, egui::TextStyle::Body)
        };
        let width = |text: &str| wrapped(ui, text, f32::INFINITY).size().x;
        let keys = settings.rows.iter().map(|row| width(row.key)).fold(width("Setting"), f32::max);
        let button = width("Replace").max(width("Change")) + 2.0 * ui.spacing().button_padding.x;
        let value_width = (ui.available_width() - keys - button - 2.0 * 24.0).max(160.0);
        egui::Grid::new("settings").num_columns(3).spacing([24.0, 6.0]).show(ui, |ui| {
            ui.ctx().accesskit_node_builder(ui.unique_id(), |node| {
                node.set_role(Role::Table);
                node.set_label("Every setting");
                node.set_row_count(settings.rows.len() + 1);
                node.set_column_count(3);
            });
            let title = |text: &str| crate::theme::strong(text);
            let titles = [title("Setting"), title("Value"), title("Change")];
            row(ui, 0, Role::ColumnHeader, titles.map(|text| move |ui: &mut egui::Ui| ui.label(text)));
            for (index, setting) in settings.rows.iter().enumerate() {
                let verb = if setting.secret { "Replace" } else { "Change" };
                let name = format!("{verb} {}", setting.key);
                let refocus = form.refocus && form.opened == Some(setting.key);
                // After Cancel the button is scrolled to; when a change ends, its outcome is instead.
                let scroll = refocus && !form.reveal;
                // A value is no status: only "not set" reads differently, in gray.
                let tone =
                    if setting.shown == "not set" { crate::theme::Tone::Quiet } else { crate::theme::Tone::Plain };
                let value = egui::RichText::new(setting.shown.as_str()).color(tone.color());
                let value: egui::WidgetText = crate::theme::wrapped(ui, value, value_width).into();
                let mut clicked = false;
                row(
                    ui,
                    index + 1,
                    Role::Cell,
                    [
                        Box::new(|ui: &mut egui::Ui| ui.label(crate::theme::mono(setting.key)))
                            as Box<dyn FnOnce(&mut egui::Ui) -> egui::Response>,
                        Box::new(|ui: &mut egui::Ui| ui.label(value)),
                        Box::new(|ui: &mut egui::Ui| {
                            let button = ui.button(verb);
                            if refocus {
                                button.request_focus();
                            }
                            if scroll {
                                button.scroll_to_me(None);
                            }
                            ui.ctx().accesskit_node_builder(button.id, |node| node.set_label(name.as_str()));
                            clicked = button.clicked();
                            button
                        }),
                    ],
                );
                if clicked {
                    form.refused = None;
                    form.dismissed |= !settings.import;
                    form.editing = Some((setting.key, setting.start.clone()));
                    form.opened = Some(setting.key);
                    form.focus = true;
                }
            }
        });
        form.refocus = false;
    }
    if !settings.import && !form.dismissed {
        outcome(ui, settings, form);
    }
    if !settings.rows.is_empty() {
        if let Some(save) = change(ui, settings, form) {
            action = Some(save);
        }
    }
    ui.add_space(12.0);
    crate::subheading(ui, "Import configuration files");
    let label = ui.label(if settings.site.is_split() {
        "Add the domains in existing .env-* files: their settings to domains.json beside the configuration file, and \
         their tokens to the configuration file. A token becomes the shared one if there is none yet; one that \
         differs from the shared token is saved for its domain only. The files themselves are not changed. Give one \
         full path per line:"
    } else {
        "Copy existing .env-* files, each to the file of its DOMAIN in the domains folder beside the configuration \
         file. The files themselves are not changed. Give one full path per line:"
    });
    let field = ui.add(egui::TextEdit::multiline(&mut form.import).desired_rows(2)).labelled_by(label.id);
    if let Some(error) = &form.import_error {
        // Read out when it appears, and with the field it is about.
        ui.ctx().accesskit_node_builder(field.id, |node| node.set_description(error.as_str()));
        live(ui, error);
    }
    let button = ui.button("Import");
    if std::mem::take(&mut form.refocus_import) {
        if settings.changed() {
            button.request_focus();
        } else {
            field.request_focus();
        }
    }
    if button.clicked() {
        match paths(&form.import) {
            Ok(sources) => {
                form.import_error = None;
                action = Some(Action::Import(sources));
            }
            Err(error) => {
                form.import_error = Some(error);
                form.dismissed |= settings.import;
            }
        }
    }
    if settings.import && !form.dismissed {
        outcome(ui, settings, form);
    }
    action
}

/// What the last change did, next to what asked for it; scrolled into view when it has just ended.
fn outcome(ui: &mut egui::Ui, settings: &Settings, form: &mut Form) {
    let lines = match &settings.outcome {
        Some(Ok(lines)) => lines.clone(),
        Some(Err(message)) => vec![format!("Not saved: {message}")],
        None => return,
    };
    let shown = lines.iter().map(|line| live(ui, line).rect).fold(egui::Rect::NOTHING, egui::Rect::union);
    if std::mem::take(&mut form.reveal) {
        ui.scroll_to_rect(shown, None);
    }
}

/// The field for the setting being changed, and Save; the save once the user asks for it.
fn change(ui: &mut egui::Ui, settings: &Settings, form: &mut Form) -> Option<Action> {
    let (key, typed) = form.editing.as_mut()?;
    let key = *key;
    let row = settings.rows.iter().find(|row| row.key == key);
    let (secret, own_token) = row.map_or((false, false), |row| (row.secret, row.own_token));
    ui.add_space(8.0);
    let heading = if secret { format!("Replacing {key}") } else { format!("Changing {key}") };
    crate::subheading(ui, &heading);
    let hint = match (secret, own_token) {
        (true, true) => {
            "Type the new token. It is saved as typed and never shown. The field must not be empty: this domain has a \
             token of its own."
        }
        (true, false) => "Type the new token. It is saved as typed and never shown. An empty field removes the token.",
        (false, _) => "An empty field clears the setting.",
    };
    let label = ui.label(format!("New value of {key}. {hint}"));
    let field = egui::TextEdit::singleline(typed).id(field_id(&settings.site, key)).password(secret);
    let field = ui.add(field).labelled_by(label.id);
    if std::mem::take(&mut form.focus) {
        // egui does not scroll to a field that gets the keyboard; it may open below the window.
        field.request_focus();
        field.scroll_to_me(Some(egui::Align::Center));
    }
    if std::mem::take(&mut form.refocus_field) {
        field.request_focus();
    }
    if let (Some(Err(message)), false, true) = (&settings.outcome, settings.import, form.refused == Some(key)) {
        let refusal = format!("Not saved: {message}");
        ui.ctx().accesskit_node_builder(field.id, |node| node.set_description(refusal.as_str()));
    }
    let entered = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
    let (save, cancel) =
        ui.horizontal(|ui| (crate::theme::primary(ui, "Save").clicked(), ui.button("Cancel").clicked())).inner;
    if cancel {
        form.editing = None;
        form.refocus = true;
        return None;
    }
    if !(save || entered) {
        return None;
    }
    // A token leaves the window at once; a public value stays typed until it is saved.
    let value = if secret { form.editing.take().map(|(_, typed)| typed).unwrap_or_default() } else { typed.clone() };
    Some(Action::Save { key, value })
}

/// A line a screen reader reads out when it appears or changes.
fn live(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let label = ui.label(text);
    ui.ctx().accesskit_node_builder(label.id, |node| node.set_live(Live::Polite));
    label
}

/// One grid row, also a table row for a screen reader, as [`crate::table_row`] draws one; a cell here
/// may hold a button as well as text.
fn row<F: FnOnce(&mut egui::Ui) -> egui::Response>(ui: &mut egui::Ui, index: usize, role: Role, cells: [F; 3]) {
    let row = ui.new_child(egui::UiBuilder::new().accessibility_role(Role::Row)).unique_id();
    let mut bounds = egui::Rect::NOTHING;
    for (column, cell) in cells.into_iter().enumerate() {
        let builder = egui::UiBuilder::new().accessibility_role(role).accessibility_parent(row);
        let cell = ui.scope_builder(builder, cell).response;
        ui.ctx().accesskit_node_builder(cell.id, |node| {
            node.set_row_index(index);
            node.set_column_index(column);
        });
        bounds = bounds.union(cell.rect);
    }
    let line = if role == Role::ColumnHeader { crate::theme::TEXT } else { crate::theme::LINE };
    crate::theme::row_line(ui, bounds, line);
    ui.ctx().accesskit_node_builder(row, |node| {
        node.set_row_index(index);
        node.set_bounds(egui::accesskit::Rect::new(
            bounds.min.x.into(),
            bounds.min.y.into(),
            bounds.max.x.into(),
            bounds.max.y.into(),
        ));
    });
    ui.end_row();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::tests::{done, question};
    use crate::runner::{Answer, Kind, Operation, Workers};
    use crate::site::tests::site;
    use crate::tests::{tree_text, TempDir};
    use crate::{settings_view, State};
    use cmail::config::Config;
    use cmail::forward::quoted;
    use egui_kittest::kittest::{NodeT, Queryable};
    use egui_kittest::Harness;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    const OLD: &str = "synthetic-old-token-41c7";
    const NEW: &str = "synthetic-new-token-8d2b";

    fn file(directory: &TempDir) -> PathBuf {
        directory.config(&format!(
            "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN={OLD}\n\
             CF_ZONE_ID=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n"
        ))
    }

    /// A change run as the window runs it. Its question, if it asks one, gets `answer`.
    fn run(path: &Path, action: Action, answer: Option<Answer>) -> (Option<(Vec<String>, Kind)>, Settings) {
        run_on(site(path), action, answer)
    }

    /// [`run`] with the settings of `site` on screen.
    fn run_on(site: Site, action: Action, answer: Option<Answer>) -> (Option<(Vec<String>, Kind)>, Settings) {
        let operation = Operation::start(&Workers::default(), &egui::Context::default(), move |ctx| match action {
            Action::Save { key, value } => save(ctx, site, key, value),
            Action::Import(sources) => import(ctx, &site.file().to_path_buf().into(), &site, sources),
        });
        let asked = answer.map(|answer| {
            let asked = question(&operation);
            let seen = (asked.shown.clone(), asked.kind.clone());
            asked.answer(answer);
            seen
        });
        (asked, done(&operation).0.unwrap())
    }

    fn save_of(key: &'static str, value: &str) -> Action {
        Action::Save { key, value: value.into() }
    }

    fn outcome(settings: &Settings) -> std::result::Result<Vec<String>, String> {
        settings.outcome.clone().expect("an outcome")
    }

    fn shown(settings: &Settings, key: &str) -> (String, String) {
        let row = settings.rows.iter().find(|row| row.key == key).unwrap();
        (row.shown.clone(), row.start.clone())
    }

    /// The Settings screen with `settings` loaded, and the change it asks for.
    fn window(settings: Settings) -> Harness<'static, (Form, Option<Action>)> {
        window_at(settings, egui::vec2(900.0, 1000.0))
    }

    /// The Settings screen in a window of `size`.
    fn window_at(settings: Settings, size: egui::Vec2) -> Harness<'static, (Form, Option<Action>)> {
        let mut harness = crate::theme::harness().build_ui_state(
            move |ui, (form, change): &mut (Form, Option<Action>)| {
                let (_, asked) = settings_view(ui, &State::Loaded(settings.clone()), &mut false, form);
                if asked.is_some() {
                    *change = asked;
                }
            },
            (Form::default(), None),
        );
        harness.set_size(size).run();
        harness
    }

    #[test]
    fn every_setting_is_shown_and_a_token_only_as_set_or_not_set() {
        let directory = TempDir::new();
        let path = file(&directory);
        let settings = load(site(&path)).unwrap();
        assert_eq!(settings.rows.iter().map(|row| row.key).collect::<Vec<_>>(), config::KEYS);
        assert_eq!(shown(&settings, "DOMAIN"), ("example.com".into(), "example.com".into()));
        assert_eq!(shown(&settings, "CLOUDFLARE_API_TOKEN"), ("set".into(), String::new()));
        assert_eq!(shown(&settings, "GDDY_PAT"), ("not set".into(), String::new()));
        assert_eq!(shown(&settings, "NOTIFY_FROM"), ("not set".into(), String::new()));
        assert_eq!(settings.summary(), "8 of 13 settings set");
        assert!(!format!("{settings:?}").contains(OLD));
        let window = window(settings);
        for text in ["Settings", "8 of 13 settings set", "DOMAIN", "example.com", "Change DOMAIN", "Replace GDDY_PAT"] {
            window.get_by_label(text);
        }
        assert_eq!(window.get_by_label("Settings").accesskit_node().role(), Role::Heading);
        let texts = tree_text(&window);
        assert!(texts.iter().all(|text| !text.contains(OLD)), "{texts:?}");
    }

    #[test]
    fn a_value_with_a_token_in_it_is_neither_shown_nor_offered_for_a_change() {
        let directory = TempDir::new();
        let path = directory.config(&format!("DOMAIN=example.com\nNOTIFY_FROM={}\n", "n".repeat(40)));
        let settings = load(site(&path)).unwrap();
        assert_eq!(shown(&settings, "NOTIFY_FROM"), ("<redacted>".into(), String::new()));
    }

    #[test]
    fn a_missing_file_says_how_to_create_it_and_still_offers_import() {
        let directory = TempDir::new();
        let settings = load(site(directory.0.join("config.env"))).unwrap();
        assert_eq!(settings.rows, []);
        let window = window(settings);
        window.get_by_label("No configuration file yet");
        window.get_by_label("There is no configuration file yet. Run cmail config init in a terminal to create it.");
        window.get_by_label("Import");
    }

    #[test]
    fn a_setting_is_checked_as_config_set_checks_it_and_saved_only_after_yes() {
        let directory = TempDir::new();
        let path = file(&directory);
        let before = std::fs::read_to_string(&path).unwrap();
        for (key, value, error) in [
            ("DOMAIN", "bad..example", "DOMAIN has invalid input"),
            ("DOMAIN", "exämple.com", "DOMAIN has invalid input"),
            ("DEST_EMAIL", "\"owner\"@example.net <b>", "DEST_EMAIL has invalid input"),
            ("REGISTRAR", "namecheap", "REGISTRAR has invalid input"),
            ("ADDRESSES", &"a".repeat(4097), "value exceeds 4096 bytes"),
        ] {
            // Refused before anything is asked: run() would fail on a question.
            let (_, settings) = run(&path, save_of(key, value), None);
            assert_eq!(outcome(&settings), Err(error.to_string()), "{key}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), before, "{key}");
        }
        let question = Kind::Confirm(format!("Change DOMAIN in {}?", path.display()));
        let (asked, settings) = run(&path, save_of("DOMAIN", "example.org"), Some(Answer::No));
        assert_eq!(asked, Some((vec![], question.clone())));
        assert_eq!(outcome(&settings), Err("cancelled — nothing was changed".into()));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before, "No must change nothing");

        let (asked, settings) = run(&path, save_of("DOMAIN", "example.org"), Some(Answer::Yes));
        assert_eq!(asked, Some((vec![], question)));
        assert_eq!(outcome(&settings), Ok(vec!["Updated DOMAIN (value hidden).".into()]));
        assert!(settings.changed());
        assert_eq!(shown(&settings, "DOMAIN").0, "example.org");
        assert_eq!(shown(&settings, "CF_ZONE_ID").0, "not set", "a new DOMAIN clears the zone ID, as with config set");

        let (asked, settings) = run(&path, save_of("DEST_EMAIL", ""), Some(Answer::Yes));
        assert_eq!(asked.unwrap().1, Kind::Confirm(format!("Clear DEST_EMAIL in {}?", path.display())));
        assert_eq!(shown(&settings, "DEST_EMAIL").0, "not set");
    }

    #[test]
    fn a_token_is_replaced_in_a_masked_empty_field_and_never_shown() {
        let directory = TempDir::new();
        let path = file(&directory);
        let no_token = |texts: Vec<String>, when: &str| {
            assert!(texts.iter().all(|text| !text.contains(OLD) && !text.contains(NEW)), "{when}: {texts:?}");
        };
        let mut window = window(load(site(&path)).unwrap());
        no_token(tree_text(&window), "before");
        window.get_by_label("Replace CLOUDFLARE_API_TOKEN").click();
        window.run();
        window.get_by_label("Replacing CLOUDFLARE_API_TOKEN");
        let field = window.get_by_role(Role::PasswordInput);
        assert!(field.accesskit_node().value().unwrap_or_default().is_empty(), "never prefilled");
        field.type_text(NEW);
        window.run();
        no_token(tree_text(&window), "typed");
        window.get_by_label("Save").click();
        window.run();
        assert_eq!(window.query_all_by_role(Role::PasswordInput).count(), 0, "the field goes once saved");
        no_token(tree_text(&window), "after Save");
        let Some(Action::Save { key, value }) = window.state_mut().1.take() else { panic!("Save asked for nothing") };
        assert_eq!((key, value.as_str()), ("CLOUDFLARE_API_TOKEN", NEW));
        assert!(window.state().0.editing.is_none(), "the typed token is not kept");

        let (asked, settings) = run(&path, Action::Save { key, value }, Some(Answer::Yes));
        let (shown_lines, kind) = asked.unwrap();
        assert_eq!(kind, Kind::Confirm(format!("Replace CLOUDFLARE_API_TOKEN in {}?", path.display())));
        no_token(shown_lines, "question");
        assert_eq!(outcome(&settings), Ok(vec!["Updated CLOUDFLARE_API_TOKEN (value hidden).".into()]));
        assert_eq!(config::value_of(&config::read_file(&path).unwrap(), "CLOUDFLARE_API_TOKEN"), NEW);
        no_token(vec![format!("{settings:?}")], "loaded state");
        let window = self::window(settings);
        window.get_by_label("Updated CLOUDFLARE_API_TOKEN (value hidden).");
        no_token(tree_text(&window), "after the reload");

        let bad = format!("{NEW}\t");
        let (_, settings) = run(&path, save_of("CLOUDFLARE_API_TOKEN", &bad), None);
        assert_eq!(outcome(&settings), Err("CLOUDFLARE_API_TOKEN has invalid input".into()));
    }

    #[test]
    fn a_typed_token_cannot_be_read_back_through_undo() {
        let directory = TempDir::new();
        let path = file(&directory);
        let typed = |window: &Harness<'_, (Form, Option<Action>)>| {
            window.state().0.editing.as_ref().map(|(key, typed)| format!("{key}={typed}")).unwrap_or_default()
        };
        let undo = |window: &mut Harness<'_, (Form, Option<Action>)>| {
            window.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
            window.run();
        };
        for close in ["Cancel", "Save", "Change DOMAIN"] {
            let mut window = window(load(site(&path)).unwrap());
            window.get_by_label("Replace CLOUDFLARE_API_TOKEN").click();
            window.run();
            window.get_by_role(Role::PasswordInput).type_text(NEW);
            // Past egui's one second without a change, so the typed token is a point undo goes back to.
            window.run_steps(8);
            window.get_by_label(close).click();
            window.run();
            if close != "Change DOMAIN" {
                window.get_by_label("Change DOMAIN").click();
                window.run();
            }
            undo(&mut window);
            assert!(!typed(&window).contains(NEW), "{close}, then undo in DOMAIN: {}", typed(&window));
            assert!(tree_text(&window).iter().all(|text| !text.contains(NEW)), "{close}: {:?}", tree_text(&window));

            window.get_by_label("Replace CLOUDFLARE_API_TOKEN").click();
            window.run();
            undo(&mut window);
            assert_eq!(typed(&window), "CLOUDFLARE_API_TOKEN=", "{close}, then undo in a new token field");
        }
    }

    #[test]
    fn a_public_value_stays_typed_until_it_is_saved_and_cancel_drops_it() {
        let directory = TempDir::new();
        let mut window = window(load(site(file(&directory))).unwrap());
        window.get_by_label("Change DOMAIN").click();
        window.run();
        let field = window.get_by_role(Role::TextInput);
        assert_eq!(field.accesskit_node().value().as_deref(), Some("example.com"), "starts with the value");
        field.type_text(".au");
        window.run();
        window.get_by_label("Save").click();
        window.run();
        let saved = match &window.state().1 {
            Some(Action::Save { key, value }) => format!("{key}={value}"),
            _ => "none".into(),
        };
        assert_eq!(saved, "DOMAIN=example.com.au");
        assert_eq!(window.get_by_role(Role::TextInput).accesskit_node().value().as_deref(), Some("example.com.au"));
        window.get_by_label("Cancel").click();
        window.run();
        assert_eq!(window.query_all_by_label("Change DOMAIN").count(), 1, "only the button is left");
        assert!(window.state().0.editing.is_none());
    }

    /// The Settings screen as the app draws it: a change that ends replaces the settings, as the app does.
    type App = Harness<'static, (Settings, Form, Option<Action>)>;

    fn app(path: &Path, size: egui::Vec2) -> App {
        let mut harness = crate::theme::harness().build_ui_state(
            move |ui, (settings, form, change): &mut (Settings, Form, Option<Action>)| {
                let loaded = State::Loaded(settings.clone());
                let (_, asked) = settings_view(ui, &loaded, &mut false, form);
                if asked.is_some() {
                    *change = asked;
                }
            },
            (load(site(path)).unwrap(), Form::default(), None),
        );
        harness.set_size(size).run();
        harness
    }

    /// Run the change the screen asked for; its question, if it asks one, gets `answer`.
    fn end(window: &mut App, path: &Path, answer: Option<Answer>) {
        let action = window.state_mut().2.take().expect("a change");
        let (_, settings) = run(path, action, answer);
        let (shown, form, _) = window.state_mut();
        form.finished(&settings);
        *shown = settings;
        window.run();
    }

    const DEFAULT_SIZE: egui::Vec2 = egui::vec2(720.0, 420.0);

    fn in_view(window: &App, label: &str) -> bool {
        let rect = window.get_by_label(label).rect();
        rect.top() >= 0.0 && rect.bottom() <= DEFAULT_SIZE.y && rect.right() <= DEFAULT_SIZE.x
    }

    #[test]
    fn at_the_default_size_a_change_opens_in_view_and_its_outcome_shows_where_it_was_asked() {
        let (directory, sources) = (TempDir::new(), TempDir::new());
        let path = file(&directory);
        let mut window = app(&path, DEFAULT_SIZE);
        window.get_by_label("Change DOMAIN").click();
        window.run();
        let field = window.get_by_role(Role::TextInput).rect();
        assert!(field.top() >= 0.0 && field.bottom() <= DEFAULT_SIZE.y, "the field is out of view: {field:?}");
        assert!(in_view(&window, "Save") && in_view(&window, "Cancel"));
        window.get_by_role(Role::TextInput).type_text("..");
        window.run();
        window.get_by_label("Save").click(); // a click at its middle, so this also checks it is in view
        window.run();
        end(&mut window, &path, None);
        assert!(in_view(&window, "Not saved: DOMAIN has invalid input"), "the refusal is out of view");
        assert!(in_view(&window, "Save"), "the field stays open, so it can be put right");

        window.get_by_role(Role::MultilineTextInput).scroll_to_me();
        window.run();
        let org = source(
            &sources,
            ".env-example.org",
            "DOMAIN=example.org
",
            0o600,
        );
        window.get_by_role(Role::MultilineTextInput).focus();
        window.run();
        window.get_by_role(Role::MultilineTextInput).type_text(&org.display().to_string());
        window.run();
        window.get_by_label("Import").scroll_to_me(); // it ends just below a 720×420 window
        window.run();
        window.get_by_label("Import").click();
        window.run();
        end(&mut window, &path, Some(Answer::Yes));
        assert!(in_view(&window, "These are copies; the original files are unchanged."), "the import's outcome");
        assert_eq!(window.query_all_by_label("Not saved: DOMAIN has invalid input").count(), 0);
    }

    #[test]
    fn long_values_wrap_so_every_change_button_stays_in_the_window() {
        let directory = TempDir::new();
        let addresses = (0..80).map(|n| format!("team{n}")).collect::<Vec<_>>().join(",");
        let path = directory.config(&format!("DOMAIN=example.com\nADDRESSES={addresses}\n"));
        let window = app(&path, DEFAULT_SIZE);
        for key in config::KEYS {
            let verb = if config::is_secret(key) { "Replace" } else { "Change" };
            let button = window.get_by_label(&format!("{verb} {key}")).rect();
            assert!(button.right() <= DEFAULT_SIZE.x - 8.0, "{verb} {key} is cut off: {button:?}");
        }
        let height = |text: &str| window.get_by_label(text).rect().height();
        assert!(height(&addresses) > 1.5 * height("example.com"), "the addresses must wrap");
    }

    #[test]
    fn a_closed_field_gives_the_keyboard_back_to_its_setting() {
        let directory = TempDir::new();
        let path = file(&directory);
        let mut window = app(&path, egui::vec2(900.0, 1000.0));
        window.get_by_label("Change DOMAIN").click();
        window.run();
        window.get_by_label("Cancel").click();
        window.run();
        assert!(window.get_by_label("Change DOMAIN").is_focused(), "after Cancel");

        window.get_by_label("Replace CLOUDFLARE_API_TOKEN").click();
        window.run();
        window.get_by_role(Role::PasswordInput).type_text(NEW);
        window.run();
        window.get_by_label("Save").click();
        window.run();
        // Nothing has the keyboard while the question is asked, so the question can take it.
        assert!(!window.get_by_label("Replace CLOUDFLARE_API_TOKEN").is_focused(), "before the question");
        end(&mut window, &path, Some(Answer::No));
        assert!(window.get_by_label("Replace CLOUDFLARE_API_TOKEN").is_focused(), "after the token's change");

        window.get_by_label("Change DEST_EMAIL").click();
        window.run();
        window.get_by_role(Role::TextInput).type_text(".au");
        window.run();
        window.get_by_label("Save").click();
        window.run();
        end(&mut window, &path, Some(Answer::Yes));
        window.get_by_label("Updated DEST_EMAIL (value hidden).");
        assert_eq!(window.query_all_by_role(Role::TextInput).count(), 0, "the field goes once saved");
        assert!(window.get_by_label("Change DEST_EMAIL").is_focused(), "after a saved change");
    }

    #[test]
    fn a_refused_or_cancelled_change_gives_the_keyboard_back_to_its_open_field() {
        let directory = TempDir::new();
        let path = file(&directory);
        let mut window = app(&path, egui::vec2(900.0, 1000.0));
        window.get_by_label("Change DOMAIN").click();
        window.run();
        window.get_by_role(Role::TextInput).type_text("..");
        window.run();
        window.key_press(egui::Key::Enter);
        window.run();
        end(&mut window, &path, None);
        let field = window.get_by_role(Role::TextInput);
        assert!(field.is_focused(), "after Enter with an invalid value");
        let refusal = "Not saved: DOMAIN has invalid input";
        assert_eq!(field.accesskit_node().description().as_deref(), Some(refusal), "read with the field");

        window.get_by_label("Change DEST_EMAIL").click();
        window.run();
        let field = window.get_by_role(Role::TextInput);
        assert_eq!(field.accesskit_node().description(), None, "the refusal is about another setting");
        assert_eq!(window.query_all_by_label(refusal).count(), 0, "and is not shown beside this one");
        field.type_text(".au");
        window.run();
        window.get_by_label("Save").click();
        window.run();
        end(&mut window, &path, Some(Answer::No));
        let field = window.get_by_role(Role::TextInput);
        assert!(field.is_focused(), "after No on a public value");
        assert_eq!(field.accesskit_node().description().as_deref(), Some("Not saved: cancelled — nothing was changed"));
    }

    #[test]
    fn an_import_gives_the_keyboard_back_to_import_or_to_its_field() {
        let (directory, sources) = (TempDir::new(), TempDir::new());
        let path = file(&directory);
        let org = source(&sources, ".env-example.org", "DOMAIN=example.org\n", 0o600);
        let mut window = app(&path, egui::vec2(900.0, 1000.0));
        window.get_by_role(Role::MultilineTextInput).focus();
        window.run();
        window.get_by_role(Role::MultilineTextInput).type_text(&org.display().to_string());
        window.run();
        window.get_by_label("Import").click();
        window.run();
        end(&mut window, &path, Some(Answer::No));
        assert!(window.get_by_role(Role::MultilineTextInput).is_focused(), "after No, so the files can be put right");

        // An error about other files takes the place of the last outcome.
        let cancelled = "Not saved: cancelled — nothing was imported";
        window.get_by_label(cancelled);
        let typed = std::mem::replace(&mut window.state_mut().1.import, "relative.env".into());
        window.run();
        window.get_by_label("Import").click();
        window.run();
        window.get_by_label_contains("relative.env is not a full path");
        assert_eq!(window.query_all_by_label(cancelled).count(), 0);
        window.state_mut().1.import = typed;
        window.run();

        window.get_by_label("Import").click();
        window.run();
        end(&mut window, &path, Some(Answer::Yes));
        window.get_by_label("These are copies; the original files are unchanged.");
        assert!(window.get_by_label("Import").is_focused(), "after an import");
    }

    #[test]
    fn at_the_default_size_cancel_gives_the_keyboard_back_to_a_button_in_view() {
        let directory = TempDir::new();
        let mut window = app(&file(&directory), DEFAULT_SIZE);
        window.get_by_label("Change DOMAIN").click();
        window.run();
        window.get_by_label("Cancel").click();
        window.run();
        assert!(window.get_by_label("Change DOMAIN").is_focused());
        assert!(in_view(&window, "Change DOMAIN"), "{:?}", window.get_by_label("Change DOMAIN").rect());
    }

    /// A source file at `mode` in a directory of its own.
    fn source(directory: &TempDir, name: &str, text: &str, mode: u32) -> PathBuf {
        let path = directory.0.join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn existing_files_are_imported_after_yes_as_private_copies() {
        let (directory, sources) = (TempDir::new(), TempDir::new());
        let path = file(&directory);
        let text = format!("DOMAIN=example.org\nDEST_EMAIL=owner@example.net\nCLOUDFLARE_API_TOKEN={OLD}\n");
        let org = source(&sources, ".env-example.org", &text, 0o640);
        let net = source(&sources, ".env-example.net", "DOMAIN=example.net\n", 0o600);
        let copy = directory.0.join("domains").join("example.org.env");
        let question = Kind::Confirm(format!(
            "Copy these files to {}, each to the file of its DOMAIN?",
            directory.0.join("domains").display()
        ));

        let (asked, settings) = run(&path, Action::Import(vec![org.clone()]), Some(Answer::No));
        assert_eq!(asked, Some((vec![org.display().to_string()], question.clone())));
        assert_eq!(outcome(&settings), Err("cancelled — nothing was imported".into()));
        assert!(!copy.exists(), "No must import nothing");

        let (asked, settings) = run(&path, Action::Import(vec![org.clone(), net.clone()]), Some(Answer::Yes));
        let (org_shown, net_shown) = (org.display().to_string(), net.display().to_string());
        assert_eq!(asked, Some((vec![org_shown.clone(), net_shown], question)));
        // Only the file others may read is warned about.
        let warning = format!(
            "Warning: {org_shown} has mode 640, so other users may be able to read the tokens in it — \
             delete it, or run: chmod 600 {}",
            quoted(&org_shown)
        );
        let net_copy = directory.0.join("domains").join("example.net.env");
        assert_eq!(
            outcome(&settings),
            Ok(vec![
                warning,
                format!("Imported example.org: {}", copy.display()),
                format!("Imported example.net: {}", net_copy.display()),
                "These are copies; the original files are unchanged.".into(),
            ])
        );
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), text);
        for file in [&copy, &net_copy] {
            assert_eq!(std::fs::metadata(file).unwrap().permissions().mode() & 0o777, 0o600, "{}", file.display());
        }
        assert_eq!(std::fs::metadata(&org).unwrap().permissions().mode() & 0o777, 0o640, "the source is unchanged");
        assert!(settings.changed());
    }

    #[test]
    fn an_import_with_one_file_that_cannot_be_imported_imports_none() {
        let (directory, sources) = (TempDir::new(), TempDir::new());
        let path = file(&directory);
        let good = source(&sources, ".env-example.net", "DOMAIN=example.net\n", 0o600);
        let taken = source(&sources, ".env-example.com", "DOMAIN=example.com\n", 0o600);
        let (_, settings) = run(&path, Action::Import(vec![good, taken.clone()]), Some(Answer::Yes));
        let error = format!(
            "nothing was imported — {}: example.com is already configured in {}",
            taken.display(),
            path.display()
        );
        assert_eq!(outcome(&settings), Err(error));
        assert!(!directory.0.join("domains").join("example.net.env").exists(), "all or none");
    }

    /// The split layout with a shared token `OLD` and one domain; the path of its `.env`.
    fn split(directory: &TempDir) -> PathBuf {
        source(directory, "domains.json", r#"{"version": 1, "domains": {"example.com": {}}}"#, 0o600);
        source(directory, ".env", &format!("CLOUDFLARE_API_TOKEN={OLD}\n"), 0o600)
    }

    #[test]
    fn with_domains_json_an_import_says_which_token_each_domain_uses() {
        let (directory, sources) = (TempDir::new(), TempDir::new());
        let path = split(&directory);
        let store = directory.0.join("domains.json");
        let before = std::fs::read(&store).unwrap();
        let text = format!(
            "DOMAIN=example.org\nDEST_EMAIL=owner@example.net\nDRY_RUN=1\nCLOUDFLARE_API_TOKEN={NEW}\n\
             CF_SENDING_TOKEN={OLD}\nGDDY_PAT__CLIENT={NEW}\n"
        );
        let org = source(&sources, ".env-example.org", &text, 0o640);
        let question = Kind::Confirm(format!(
            "Add the settings in these files to {} and their tokens to {}?",
            store.display(),
            path.display()
        ));

        let (asked, settings) = run(&path, Action::Import(vec![org.clone()]), Some(Answer::No));
        let shown = org.display().to_string();
        assert_eq!(asked, Some((vec![shown.clone()], question.clone())));
        assert_eq!(outcome(&settings), Err("cancelled — nothing was imported".into()));
        assert_eq!(std::fs::read(&store).unwrap(), before, "No must import nothing");

        let (asked, settings) = run(&path, Action::Import(vec![org.clone()]), Some(Answer::Yes));
        assert_eq!(asked, Some((vec![shown.clone()], question)));
        let lines = [
            format!(
                "Warning: {shown} has mode 640, so other users may be able to read the tokens in it — \
                 delete it, or run: chmod 600 {}",
                quoted(&shown)
            ),
            format!(
                "Warning: {shown} has DRY_RUN=1, which is not imported, so example.org is not limited to a preview — \
                 to see one first, use Preview on the Setup screen"
            ),
            format!(
                "Warning: not imported from {shown}: GDDY_PAT__CLIENT — if a domain needs a named token, \
                 add it to .env yourself"
            ),
            format!("Imported example.org: {}", store.display()),
            "  CLOUDFLARE_API_TOKEN: CLOUDFLARE_API_TOKEN__EXAMPLE_ORG, added to .env".into(),
            "  CF_SENDING_TOKEN: now the shared token, for every domain without one of its own".into(),
            "  GDDY_PAT: not set".into(),
            "The default domain is example.com.".into(),
            "The original files are unchanged; they still hold their tokens.".into(),
        ];
        assert_eq!(outcome(&settings), Ok(lines.to_vec()));
        assert!(!directory.0.join("domains").exists(), "nothing is copied");
        assert_eq!(std::fs::read_to_string(&org).unwrap(), text);
        let used = Config::saved_in_split(path, "example.org").unwrap();
        assert_eq!((used.get("CLOUDFLARE_API_TOKEN"), used.get("DEST_EMAIL")), (NEW, "owner@example.net"));
    }

    #[test]
    fn the_import_field_says_where_the_files_go() {
        const COPIED: &str = "Copy existing .env-* files, each to the file of its DOMAIN in the domains folder beside \
            the configuration file. The files themselves are not changed. Give one full path per line:";
        const ADDED: &str = "Add the domains in existing .env-* files: their settings to domains.json beside the \
            configuration file, and their tokens to the configuration file. A token becomes the shared one if there is \
            none yet; one that differs from the shared token is saved for its domain only. The files themselves are not \
            changed. Give one full path per line:";
        let (single, both, no_env) = (TempDir::new(), TempDir::new(), TempDir::new());
        let missing = split(&no_env);
        std::fs::remove_file(&missing).unwrap();
        for (path, said, other) in
            [(file(&single), COPIED, ADDED), (split(&both), ADDED, COPIED), (missing, ADDED, COPIED)]
        {
            let window = window(load(site(&path)).unwrap());
            window.get_by_label(said);
            assert_eq!(window.query_all_by_label(other).count(), 0, "{}", path.display());
        }
    }

    #[test]
    fn files_to_import_are_full_paths_one_per_line() {
        let expected = vec![PathBuf::from("/a/.env-example.org"), PathBuf::from("/b c/.env-zoë.example")];
        assert_eq!(paths("  /a/.env-example.org \n\n/b c/.env-zoë.example\n"), Ok(expected));
        assert_eq!(paths(" \n "), Err("Give the full path of at least one file.".into()));
        assert_eq!(
            paths("/a/.env-x\n.env-example.org"),
            Err(".env-example.org is not a full path; give each file's full path, starting with /.".into())
        );
    }

    #[test]
    fn import_says_what_is_wrong_with_the_typed_files_or_asks_for_them() {
        let directory = TempDir::new();
        let mut window = window(load(site(file(&directory))).unwrap());
        window.get_by_label("Import").click();
        window.run();
        let error = "Give the full path of at least one file.";
        assert_eq!(window.get_by_label(error).accesskit_node().live(), Live::Polite, "read out when it appears");
        let field = window.get_by_role(Role::MultilineTextInput);
        assert_eq!(field.accesskit_node().description().as_deref(), Some(error), "and with the field");
        assert!(window.state().1.is_none());
        window.get_by_role(Role::MultilineTextInput).focus();
        window.run();
        window.get_by_role(Role::MultilineTextInput).type_text("/home/me/.env-example.org");
        window.run();
        window.get_by_label("Import").click();
        window.run();
        assert!(
            matches!(&window.state().1, Some(Action::Import(paths)) if paths == &[PathBuf::from("/home/me/.env-example.org")])
        );
        assert_eq!(window.query_all_by_label("Give the full path of at least one file.").count(), 0);
    }

    /// Save `value` for the domain of `site`; the question it asked.
    fn save_for(site: Site, key: &'static str, value: &str, answer: Answer) -> (Kind, Settings) {
        let (asked, settings) = run_on(site, save_of(key, value), Some(answer));
        (asked.unwrap().1, settings)
    }

    /// example.com, the default domain, and example.net use the shared token, and example.org its own one.
    fn three(directory: &TempDir) -> PathBuf {
        let store = |default: &str| {
            serde_json::json!({"version": 1, "default": default, "domains": {
                "example.com": {"destination": "com@example.net"}, "example.net": {},
                "example.org": {"destination": "org@example.net", "token": "client"}}})
        };
        let tokens = format!("CLOUDFLARE_API_TOKEN={OLD}\nCLOUDFLARE_API_TOKEN__CLIENT={OLD}\n");
        crate::site::tests::split(directory, &tokens, &store("example.com"))
    }

    #[test]
    fn with_domains_json_a_setting_is_saved_for_the_domain_on_screen() {
        let directory = TempDir::new();
        let env = three(&directory);
        let settings = load(site(&env)).unwrap();
        assert_eq!(shown(&settings, "DOMAIN").0, "example.com");
        assert_eq!(shown(&settings, "DEST_EMAIL").0, "com@example.net");
        // Another program changes the default domain while the settings are on screen.
        cmail::domains::set_default(&env, "example.org").unwrap();
        let (asked, settings) = save_for(settings.site, "DEST_EMAIL", "new@example.net", Answer::Yes);
        let store = directory.0.join("domains.json");
        assert_eq!(asked, Kind::Confirm(format!("Change DEST_EMAIL for example.com in {}?", store.display())));
        assert_eq!(outcome(&settings), Ok(vec!["Updated DEST_EMAIL (value hidden).".into()]));
        assert_eq!(shown(&settings, "DEST_EMAIL").0, "new@example.net");
        let saved = |domain| Config::saved_in_split(env.clone(), domain).unwrap().get("DEST_EMAIL").to_string();
        assert_eq!((saved("example.com"), saved("example.org")), ("new@example.net".into(), "org@example.net".into()));
    }

    #[test]
    fn with_domains_json_a_change_that_is_never_saved_is_refused_without_a_question() {
        let fixed = "DOMAIN cannot be changed: domains.json has the settings of each domain; nothing was saved";
        let none = "the domain is required, because domains.json has the settings of each domain; nothing was saved";
        let directory = TempDir::new();
        let env = three(&directory);
        let store = directory.0.join("domains.json");
        let refuse = |site: Site, key: &'static str, value: &str, refused: &str| {
            let before = [&env, &store].map(|path| std::fs::read(path).unwrap());
            let (asked, settings) = run_on(site, save_of(key, value), None);
            assert_eq!((asked, outcome(&settings)), (None, Err(refused.into())), "{key}");
            assert_eq!([&env, &store].map(|path| std::fs::read(path).unwrap()), before, "{key}");
        };
        refuse(site(&env), "DOMAIN", "example.net", fixed);
        // Several domains and no default: the screen has no domain to save a setting for.
        let text = std::fs::read_to_string(&store).unwrap();
        let mut without: serde_json::Value = serde_json::from_str(&text).unwrap();
        without.as_object_mut().unwrap().remove("default");
        std::fs::write(&store, without.to_string()).unwrap();
        let no_domain = Home::from(env.clone()).site_if_any();
        assert_eq!(no_domain.domain(), "");
        let settings = [("DEST_EMAIL", "a@example.net"), ("ADDRESSES", ""), ("DRY_RUN", "1")];
        for (key, value, refused) in
            settings.map(|(key, value)| (key, value, none)).into_iter().chain([("DOMAIN", "example.net", fixed)])
        {
            refuse(no_domain.clone(), key, value, refused);
        }
    }

    #[test]
    fn the_token_field_promises_to_remove_only_a_token_that_can_be_removed() {
        const REMOVES: &str =
            "Type the new token. It is saved as typed and never shown. An empty field removes the token.";
        const OWN: &str =
            "Type the new token. It is saved as typed and never shown. The field must not be empty: this \
            domain has a token of its own.";
        let (single, beside) = (TempDir::new(), TempDir::new());
        let home = Home::from(three(&beside));
        let token = "CLOUDFLARE_API_TOKEN";
        for (site, key, hint) in [
            (site(file(&single)), token, REMOVES),
            (home.site_of("example.com"), token, REMOVES),
            (home.site_of("example.org"), "GDDY_PAT", REMOVES),
            (home.site_of("example.org"), token, OWN),
        ] {
            let domain = site.domain().to_string();
            let mut window = window(load(site).unwrap());
            window.get_by_label(&format!("Replace {key}")).click();
            window.run();
            let said = format!("New value of {key}. {hint}");
            assert!(tree_text(&window).contains(&said), "{domain}, {key}: {:?}", tree_text(&window));
        }
    }

    /// `cmail config migrate` can move the settings while they are on screen. A token of the file is then the shared
    /// one, so it is not replaced before the screen knows that.
    #[test]
    fn a_change_waits_for_a_reload_once_the_settings_have_moved() {
        let moved = "another program has moved the settings; nothing was saved — press Reload first";
        let store = serde_json::json!({"version": 1, "domains": {"example.com": {}, "example.org": {}}});
        let tokens = format!("CLOUDFLARE_API_TOKEN={OLD}\n");
        for own in [false, true] {
            let directory = TempDir::new();
            let env = crate::site::tests::private(&directory, ".env", &format!("DOMAIN=example.org\n{tokens}"));
            let text = format!("DOMAIN=example.com\n{tokens}");
            let file = crate::site::tests::private(&directory, "domains/example.com.env", &text);
            let settings = load(site(if own { &file } else { &env })).unwrap();
            assert!(!settings.site.is_split());
            std::fs::remove_file(&file).unwrap();
            crate::site::tests::split(&directory, &tokens, &store);
            for (key, value) in [("CLOUDFLARE_API_TOKEN", NEW), ("DEST_EMAIL", "new@example.net")] {
                let (asked, settings) = run_on(settings.site.clone(), save_of(key, value), None);
                assert_eq!((asked, outcome(&settings)), (None, Err(moved.into())), "{key}");
            }
            assert_eq!(std::fs::read_to_string(&env).unwrap(), tokens);
        }
    }

    #[test]
    fn with_domains_json_a_token_is_replaced_only_after_a_question_that_says_who_uses_it() {
        let directory = TempDir::new();
        let env = three(&directory);
        let home = Home::from(env.clone());
        let tokens = || {
            let saved = Config::saved(env.clone()).unwrap();
            ["CLOUDFLARE_API_TOKEN", "CLOUDFLARE_API_TOKEN__CLIENT"].map(|key| saved.get(key).to_string())
        };
        let shared =
            format!("Replace CLOUDFLARE_API_TOKEN in {}? 2 domains use it: example.com, example.net", env.display());
        let own = format!("Replace CLOUDFLARE_API_TOKEN__CLIENT in {}? Only example.org uses it", env.display());
        for (domain, question, key, left) in [
            ("example.com", shared, "CLOUDFLARE_API_TOKEN", [NEW, OLD]),
            ("example.org", own, "CLOUDFLARE_API_TOKEN__CLIENT", [NEW, NEW]),
        ] {
            let before = tokens();
            let token = "CLOUDFLARE_API_TOKEN";
            let (asked, settings) = save_for(home.site_of(domain), token, NEW, Answer::No);
            assert_eq!(asked, Kind::Confirm(question));
            assert_eq!(outcome(&settings), Err("cancelled — nothing was changed".into()));
            assert_eq!(tokens(), before);
            let (_, settings) = save_for(home.site_of(domain), token, NEW, Answer::Yes);
            assert_eq!(outcome(&settings), Ok(vec![format!("Updated {key} (value hidden).")]));
            assert_eq!(tokens(), left);
        }
        // A domain that names a token cannot be left without one, as in cmail config set.
        let (asked, settings) = run_on(home.site_of("example.org"), save_of("CLOUDFLARE_API_TOKEN", ""), None);
        assert_eq!(asked, None, "it cannot be done, so it is not asked");
        let refused = "the token for example.org must not be empty; nothing was saved";
        assert_eq!(outcome(&settings), Err(refused.into()));
        assert_eq!(tokens(), [NEW, NEW]);
    }
}
