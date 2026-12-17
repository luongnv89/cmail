//! The Settings screen: every setting of the configuration file, changed with the checks of
//! `cmail config set`, and existing files imported as `cmail domains import` imports them.
//!
//! A token is shown only as set or not set. A new one is typed into a masked field that starts
//! empty and is emptied when it is saved, so the window never holds or shows a token it could read
//! back. Each change asks first; No changes nothing.

use crate::runner::describe;
use cmail::config::{self, Config};
use cmail::context::Context;
use cmail::domains;
use cmail::error::{die, Result};
use cmail::forward::quoted;
use eframe::egui;
use egui::accesskit::{Live, Role};
use std::path::{Path, PathBuf};

/// One setting as the screen shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Setting {
    pub key: &'static str,
    pub secret: bool,
    /// The value, or `set` or `not set` for a token.
    pub shown: String,
    /// What a change starts with: the value, unless it is a token or redacted.
    pub start: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Every setting; none when the file does not exist.
    pub rows: Vec<Setting>,
    /// What the last change did, or why it did not.
    pub outcome: Option<std::result::Result<Vec<String>, String>>,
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

/// Every setting the file at `path` saves, as `cmail config show` shows them.
pub fn load(path: &Path) -> Result<Settings> {
    if !config::exists_or_link(path) {
        return Ok(Settings { rows: Vec::new(), outcome: None });
    }
    let config = Config::saved(path.to_path_buf())?;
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
            Setting { key, secret, shown, start }
        })
        .collect();
    Ok(Settings { rows, outcome: None })
}

/// What the user asked the screen to change.
pub enum Action {
    Save { key: &'static str, value: String },
    Import(Vec<PathBuf>),
}

/// Save one setting once the user approves it; then the settings as they are now, with the outcome.
pub fn save(ctx: &Context<'_>, path: PathBuf, key: &'static str, value: String) -> Result<Settings> {
    let saved = set(ctx, &path, key, &value);
    load(&path).map(|settings| Settings { outcome: Some(saved.map_err(|error| describe(&error))), ..settings })
}

fn set(ctx: &Context<'_>, path: &Path, key: &'static str, value: &str) -> Result<Vec<String>> {
    config::check_value(key, value)?;
    let change = match (value.is_empty(), config::is_secret(key)) {
        (true, _) => "Clear",
        (false, true) => "Replace",
        (false, false) => "Change",
    };
    if !ctx.prompts.confirm(&format!("{change} {key} in {}?", path.display())) {
        return die("cancelled — nothing was changed");
    }
    config::set_checked(|| Config::saved(path.to_path_buf()), None, key, value)?;
    Ok(vec![format!("Updated {key} (value hidden).")])
}

/// Copy configuration files, each to the file of its DOMAIN in `domains/` beside `path`, once the
/// user approves it; then the settings as they are now, with the outcome.
pub fn import(ctx: &Context<'_>, path: PathBuf, sources: Vec<PathBuf>) -> Result<Settings> {
    let imported = copy(ctx, &path, &sources);
    load(&path).map(|settings| Settings { outcome: Some(imported.map_err(|error| describe(&error))), ..settings })
}

fn copy(ctx: &Context<'_>, path: &Path, sources: &[PathBuf]) -> Result<Vec<String>> {
    for source in sources {
        ctx.info(&source.display().to_string());
    }
    let folder = path.with_file_name("domains");
    let question = format!("Copy these files to {}, each to the file of its DOMAIN?", folder.display());
    if !ctx.prompts.confirm(&question) {
        return die("cancelled — nothing was imported");
    }
    let imported = domains::import(path, sources)?;
    let mut lines = Vec::new();
    for file in imported.iter().filter(|file| file.mode & 0o077 != 0) {
        let source = file.source.display().to_string();
        lines.push(format!(
            "Warning: {source} has mode {:o}, so other users may be able to read the tokens in it — delete it, or run: chmod 600 {}",
            file.mode,
            quoted(&source)
        ));
    }
    lines.extend(imported.iter().map(|file| format!("Imported {}: {}", file.domain, file.path.display())));
    lines.push("These are copies; the original files are unchanged.".into());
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
    /// The field for a change has just opened and gets the keyboard.
    focus: bool,
}

impl Form {
    /// A change was saved: what was typed for it is done with.
    pub fn saved(&mut self) {
        *self = Form::default();
    }
}

/// Draw the settings, the field for a change and the import; the change the user asked for, if any.
pub fn view(ui: &mut egui::Ui, settings: &Settings, form: &mut Form) -> Option<Action> {
    let mut action = None;
    match &settings.outcome {
        Some(Ok(lines)) => lines.iter().for_each(|line| live(ui, line)),
        Some(Err(message)) => live(ui, &format!("Not saved: {message}")),
        None => {}
    }
    if settings.rows.is_empty() {
        ui.label("There is no configuration file yet. Run cmail config init in a terminal to create it.");
    } else {
        egui::Grid::new("settings").num_columns(3).striped(true).spacing([24.0, 6.0]).show(ui, |ui| {
            ui.ctx().accesskit_node_builder(ui.unique_id(), |node| {
                node.set_role(Role::Table);
                node.set_label("Every setting");
                node.set_row_count(settings.rows.len() + 1);
                node.set_column_count(3);
            });
            let title = |text: &str| egui::RichText::new(text).strong();
            let titles = [title("Setting"), title("Value"), title("Change")];
            row(ui, 0, Role::ColumnHeader, titles.map(|text| move |ui: &mut egui::Ui| ui.label(text)));
            for (index, setting) in settings.rows.iter().enumerate() {
                let verb = if setting.secret { "Replace" } else { "Change" };
                let name = format!("{verb} {}", setting.key);
                let mut clicked = false;
                row(
                    ui,
                    index + 1,
                    Role::Cell,
                    [
                        Box::new(|ui: &mut egui::Ui| ui.label(setting.key))
                            as Box<dyn FnOnce(&mut egui::Ui) -> egui::Response>,
                        Box::new(|ui: &mut egui::Ui| ui.label(setting.shown.as_str())),
                        Box::new(|ui: &mut egui::Ui| {
                            let button = ui.button(verb);
                            ui.ctx().accesskit_node_builder(button.id, |node| node.set_label(name.as_str()));
                            clicked = button.clicked();
                            button
                        }),
                    ],
                );
                if clicked {
                    form.editing = Some((setting.key, setting.start.clone()));
                    form.focus = true;
                }
            }
        });
        if let Some(save) = change(ui, settings, form) {
            action = Some(save);
        }
    }
    ui.add_space(12.0);
    crate::subheading(ui, "Import configuration files");
    let label = ui.label(
        "Copy existing .env-* files, each to the file of its DOMAIN in the domains folder beside the configuration \
         file. The files themselves are not changed. Give one full path per line:",
    );
    ui.add(egui::TextEdit::multiline(&mut form.import).desired_rows(2)).labelled_by(label.id);
    if let Some(error) = &form.import_error {
        ui.label(error.as_str());
    }
    if ui.button("Import").clicked() {
        match paths(&form.import) {
            Ok(sources) => {
                form.import_error = None;
                action = Some(Action::Import(sources));
            }
            Err(error) => form.import_error = Some(error),
        }
    }
    action
}

/// The field for the setting being changed, and Save; the save once the user asks for it.
fn change(ui: &mut egui::Ui, settings: &Settings, form: &mut Form) -> Option<Action> {
    let (key, typed) = form.editing.as_mut()?;
    let key = *key;
    let secret = settings.rows.iter().any(|row| row.key == key && row.secret);
    ui.add_space(8.0);
    let heading = if secret { format!("Replacing {key}") } else { format!("Changing {key}") };
    crate::subheading(ui, &heading);
    let hint = if secret {
        "Type the new token. It is saved as typed and never shown. An empty field removes the token."
    } else {
        "An empty field clears the setting."
    };
    let label = ui.label(format!("New value of {key}. {hint}"));
    let field = ui.add(egui::TextEdit::singleline(typed).password(secret)).labelled_by(label.id);
    if std::mem::take(&mut form.focus) {
        field.request_focus();
    }
    let entered = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
    let (save, cancel) = ui.horizontal(|ui| (ui.button("Save").clicked(), ui.button("Cancel").clicked())).inner;
    if cancel {
        form.editing = None;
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
fn live(ui: &mut egui::Ui, text: &str) {
    let id = ui.label(text).id;
    ui.ctx().accesskit_node_builder(id, |node| node.set_live(Live::Polite));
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
    use crate::tests::{header, tree_text, TempDir};
    use crate::{settings_view, State};
    use egui_kittest::kittest::{NodeT, Queryable};
    use egui_kittest::Harness;
    use std::os::unix::fs::PermissionsExt;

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
        let path = path.to_path_buf();
        let operation = Operation::start(&Workers::default(), &egui::Context::default(), move |ctx| match action {
            Action::Save { key, value } => save(ctx, path, key, value),
            Action::Import(sources) => import(ctx, path, sources),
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
        let header = header();
        let mut harness = Harness::new_ui_state(
            move |ui, (form, change): &mut (Form, Option<Action>)| {
                let (_, asked) = settings_view(ui, &State::Loaded(settings.clone()), &header, &mut false, form);
                if asked.is_some() {
                    *change = asked;
                }
            },
            (Form::default(), None),
        );
        harness.set_size(egui::vec2(900.0, 1000.0)).run();
        harness
    }

    #[test]
    fn every_setting_is_shown_and_a_token_only_as_set_or_not_set() {
        let directory = TempDir::new();
        let path = file(&directory);
        let settings = load(&path).unwrap();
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
        let settings = load(&path).unwrap();
        assert_eq!(shown(&settings, "NOTIFY_FROM"), ("<redacted>".into(), String::new()));
    }

    #[test]
    fn a_missing_file_says_how_to_create_it_and_still_offers_import() {
        let directory = TempDir::new();
        let settings = load(&directory.0.join("config.env")).unwrap();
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
        let mut window = window(load(&path).unwrap());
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
    fn a_public_value_stays_typed_until_it_is_saved_and_cancel_drops_it() {
        let directory = TempDir::new();
        let mut window = window(load(&file(&directory)).unwrap());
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
        let mut window = window(load(&file(&directory)).unwrap());
        window.get_by_label("Import").click();
        window.run();
        window.get_by_label("Give the full path of at least one file.");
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
}
