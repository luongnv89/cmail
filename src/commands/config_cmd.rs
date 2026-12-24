//! `cmail config init|show|check|set|migrate|path`.

use super::doctor::create_command;
use super::unconfigured;
use crate::cli::ConfigCommand;
use crate::config::{self, Config, Place, Source, TokenSet, KEYS};
use crate::context::Context;
use crate::error::{config_error, usage, Error, Problem, Result, Step};
use crate::output::{check, envelope, record};
use crate::style::{self, boxed, clean, col, grid, span, status, Level, Line, Mode, Role};
use crate::term;
use crate::ui::Ui;
use cmail::domains;
use cmail::forward::quoted;
use cmail::migrate;
use cmail::program::Program;
use cmail::store::shown;
use serde_json::{json, Map, Value};
use std::path::Path;

/// `domain` is why the configuration cannot be used for a domain, if so, for the command that checks it.
/// `chosen` is the file given with --config, if any.
pub fn run(ui: &Ui, command: &ConfigCommand, source: Source, domain: Result<()>, chosen: Option<&str>) -> Result<()> {
    if source.domain.as_ref().is_some_and(|domain| !config::domain_valid(domain)) {
        return domain.and(config_error("DOMAIN has an invalid value")); // before it can name the wrong file
    }
    match command {
        ConfigCommand::Init => init(ui, &source, chosen.is_some()),
        ConfigCommand::Show => show(ui, source, chosen),
        ConfigCommand::Check => check_ready(ui, source, domain, chosen),
        ConfigCommand::Set { key, value, stdin, name } => {
            set(ui, source, key, value.as_deref(), *stdin, name.as_deref())
        }
        ConfigCommand::Path => {
            let place = source.place()?;
            let path = place.path().display().to_string();
            if ui.options.json {
                ui.print(&envelope("config path", json!({"path": path, "domains_path": domains_path(&place)})));
            } else {
                ui.print(&path);
            }
            Ok(())
        }
        ConfigCommand::Migrate { .. } => unreachable!("dispatch runs it, because it is not for one file"),
    }
}

/// Change the files at the default location to the new layout, or with `dry_run` only show how.
pub fn migrate(ctx: &Context<'_>, ui: &Ui, default: &Path, dry_run: bool, yes: bool) -> Result<()> {
    if !dry_run && !yes && !term::stdin_is_tty() {
        return usage("config migrate asks before it changes files — run it in a terminal, or add --yes or --dry-run");
    }
    if let Some(name) = config::chosen_by() {
        ui.warn(&format!("{name} is set, so other commands use the file it names instead of these"));
    }
    if domains::is_fresh(default) {
        ui.print("No domain is configured yet, so there is nothing to migrate.\nNext: cmail config init");
        return Ok(());
    }
    let plan = migrate::plan(default)?;
    let lines = plan.lines("to see one first, add --dry-run to a command", "cmail domains import").join("\n");
    if dry_run || plan.is_empty() {
        ui.print(&lines);
        return Ok(());
    }
    ui.always(&format!("{lines}\n\n"));
    let done = plan.run(ctx, yes)?;
    let (store, count) = (default.with_file_name("domains.json"), done.domains.len());
    let (store, env, backup) = (store.display(), default.display(), done.backup.display());
    ui.print(&match done.moved {
        Some(moved) => {
            format!("Moved {} to {store}. The tokens are in {env}.", style::count(moved, "domain", "domains"))
        }
        None => format!("Removed what was left of the old files. {store} has the settings."),
    });
    match &done.default_domain {
        Some(domain) => ui.print(&format!("The default domain is {domain}.")),
        None if count > 1 => ui.print("There is no default domain; to choose one, run: cmail domains default DOMAIN"),
        None => {}
    }
    ui.print(&format!(
        "The old files are in {backup}. They hold your tokens: delete them once you no longer need them."
    ));
    if done.is_whole {
        ui.print(&format!("To go back to cmail 0.8.0, run: {}", way_back(default, &done.backup)));
    }
    Ok(())
}

/// What [`way_back`] runs, with the directory, the name of the backup in it, and the files to copy from there.
const WAY_BACK: &str = concat!(
    r#"set -e; cd "$1"; backup=$2; shift 2; "#,
    r#"if test -e "$backup/domains.json" || test -e "$backup/env-with-domains-json"; "#,
    r#"then echo "$backup was used to go back already; nothing was changed" >&2; exit 1; fi; "#,
    r#"mkdir -p domains; mv domains.json "$backup/domains.json"; mv .env "$backup/env-with-domains-json"; "#,
    r#"for file; do if test -e "$file"; "#,
    r#"then echo "kept $file, which was saved since; the older one is in $backup" >&2; "#,
    r#"else cp "$backup/$file" "$file"; fi; done"#
);

/// The command that brings the files in `backup` back. The new files go there first, because they can have tokens and
/// domains by then that nothing else has. For the same reason nothing is overwritten, whenever the command runs: it
/// stops before any change if `backup` has new files already, and a file that is in domains/ by then stays, because
/// cmail 0.8.0 saved it after the migration. Its older copy is still in `backup`.
///
/// It is one command with quoted words, because fish has another syntax than sh for the rest.
fn way_back(default: &Path, backup: &Path) -> String {
    let own = std::fs::read_dir(backup.join("domains")).into_iter().flatten().flatten();
    let own = own.map(|file| format!("domains/{}", file.file_name().to_string_lossy()));
    let mut files: Vec<String> = own.filter(|name| name.ends_with(".env")).collect();
    files.sort();
    if backup.join(".env").exists() {
        files.insert(0, ".env".into());
    }
    let directory = default.parent().unwrap_or(Path::new("/")).display().to_string();
    let name = backup.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let words: Vec<String> = [directory, name].iter().chain(&files).map(|word| quoted(word)).collect();
    format!("sh -c {} sh {}", quoted(WAY_BACK), words.join(" "))
}

/// The path of `domains.json`; `None` for a single file.
fn domains_path(place: &Place) -> Option<String> {
    matches!(place, Place::Split { .. }).then(|| place.settings_path().display().to_string())
}

/// Whether a run is at the default location, where a fresh start creates both files. `chosen`: --config gave the
/// file, which then is one file even there.
pub fn at_default(source: &Source, chosen: bool) -> bool {
    !chosen && source.path == config::default_path()
}

/// Create both files on a fresh start in the default location, unless --config names it; else one file.
fn init(ui: &Ui, source: &Source, chosen: bool) -> Result<()> {
    if at_default(source, chosen) {
        if let Some(created) = domains::init(&source.path, source.domain.as_deref())? {
            let created: Vec<String> = created.iter().map(|path| path.display().to_string()).collect();
            // cmail setup needs a domain here, so the command has one, or a place for it.
            let domain = source.domain.as_ref().map_or("DOMAIN".into(), |domain| domain.to_ascii_lowercase());
            let created = created.join(" and ");
            ui.print(&format!("Created private configuration: {created}\nNext: cmail setup --domain {domain}"));
            return Ok(());
        }
    }
    let place = source.place()?;
    let path = place.path().display().to_string();
    if !config::init(place.path(), source.domain.as_deref())? {
        // Nothing is created for a domain in the split layout, so say what adds it.
        let next = unconfigured(source).map(|_| format!("\nNext: {} setup", ui.options.program)).unwrap_or_default();
        let kept = kept_for(ui, &place, source.domain.as_deref())?;
        ui.print(&format!("Configuration already exists: {path}{next}{kept}"));
        return Ok(());
    }
    let setup = match &source.domain {
        _ if matches!(place, Place::Split { .. }) => format!("{} setup", ui.options.program),
        None => format!("{} setup", ui.options.program),
        Some(domain)
            if config::home_path(domain) == source.path
                && (config::chosen_by().is_none() || config::resolve_path(None) == source.path) =>
        {
            format!("cmail setup --domain {}", domain.to_ascii_lowercase())
        }
        // --domain alone would find another file.
        Some(domain) => {
            let name = format!("cmail --config {}", quoted(&path));
            format!("{} setup", Program::for_file(name, place.path().into(), Some(domain), None))
        }
    };
    ui.print(&format!("Created private configuration: {path}\nNext: {setup}"));
    Ok(())
}

/// What `config init` says of a single file that is there already and is not for the `domain` that was given.
fn kept_for(ui: &Ui, place: &Place, domain: Option<&str>) -> Result<String> {
    let (Place::File(path), Some(domain)) = (place, domain) else { return Ok(String::new()) };
    let (saved, domain) = (config::read_file(path)?, domain.to_ascii_lowercase());
    Ok(match config::value_of(&saved, "DOMAIN") {
        "" => {
            let cmail = ui.options.program.without_domain();
            format!("\nIt has no DOMAIN and was not changed. To use it for {domain}, run: {cmail} config set DOMAIN {domain}")
        }
        saved if saved.eq_ignore_ascii_case(&domain) => String::new(),
        saved => format!("\nIt is for {saved}, not for {domain}, and was not changed."),
    })
}

/// The path of the file of this run, if it does not exist.
fn missing_file(source: &Source) -> Option<String> {
    let place = source.place().ok()?;
    (!config::exists_or_link(place.path())).then(|| place.path().display().to_string())
}

fn show(ui: &Ui, source: Source, chosen: Option<&str>) -> Result<()> {
    let config = Config::load(source.path.clone(), &source.overrides())?;
    if let Some(path) = missing_file(&source) {
        ui.warn(&format!("{path} does not exist; to create it, run {}", create_command(ui, &source, chosen)));
    }
    let c = &ui.options;
    let mut settings = Map::new();
    let mut secrets = Map::new();
    let mut rows: Vec<Vec<Line>> = Vec::new();
    let domains_path = domains_path(&Place::at(&config.path)?);
    let mut plain = vec![record(&["path", &config.path.display().to_string()])];
    plain.extend(domains_path.iter().map(|path| record(&["domains_path", path])));
    let mut tokens = Map::new();
    for key in KEYS {
        let (value, secret) = if config::is_secret(key) {
            let state = if config.get(key).is_empty() { "empty" } else { "set" };
            secrets.insert(key.into(), Value::from(state));
            (state.to_string(), true)
        } else {
            let value = config::public_value(&config, key);
            settings.insert(key.into(), Value::from(value.clone()));
            (value, false)
        };
        // Secrets carry only "set" or "empty", never the value.
        let state = if secret && value == "empty" { "" } else { value.as_str() };
        let mut cell = setting_cell(&c.out, key, state, secret);
        if let Some(used) = config.token_key(key).filter(|_| secret) {
            let used = TokenUsed::of(key, used);
            plain.push(record(&[key, &value, used.shown()]));
            cell.push(span(Role::Dim, format!(", {}", used.shown())));
            tokens.insert(key.into(), used.json());
        } else {
            plain.push(record(&[key, &value]));
        }
        rows.push(vec![vec![span(Role::Title, key)], cell]);
    }
    if c.json {
        let mut data = json!({"path": config.path.display().to_string(), "settings": settings, "secrets": secrets});
        if let Some(path) = domains_path {
            data["domains_path"] = path.into();
            data["tokens"] = tokens.into();
        }
        ui.print(&envelope("config show", data));
    } else if c.out.styled {
        let home = std::env::var("HOME").unwrap_or_default();
        let mut path = shown_path(&config.path.display().to_string(), &home);
        if domains_path.is_some() {
            path += " and domains.json";
        }
        ui.print(&render_show(&c.out, &rows, &path));
    } else {
        ui.print(&plain.join("\n"));
    }
    Ok(())
}

/// Which token a domain uses for one of the shared ones, in the split layout.
enum TokenUsed {
    Shared,
    /// The one with this key in `.env`.
    Named(String),
    /// One in the environment, which goes before those in `.env`.
    Exported,
}

impl TokenUsed {
    /// For the shared token `key`, when the domain uses the one saved as `used`.
    fn of(key: &str, used: String) -> TokenUsed {
        match used {
            _ if std::env::var_os(key).is_some() => TokenUsed::Exported,
            used if used == key => TokenUsed::Shared,
            used => TokenUsed::Named(used),
        }
    }

    fn shown(&self) -> &str {
        match self {
            TokenUsed::Shared => "shared",
            TokenUsed::Named(key) => key,
            TokenUsed::Exported => "exported",
        }
    }

    /// The name is as in `domains.json`.
    fn json(&self) -> Value {
        let name = match self {
            TokenUsed::Named(key) => key.split_once("__").map(|(_, name)| name.to_ascii_lowercase()),
            _ => None,
        };
        let source = if name.is_some() { "named" } else { self.shown() };
        json!({"source": source, "name": name})
    }
}

/// Keys `cmail config check` requires.
const REQUIRED: [&str; 5] = ["DOMAIN", "DEST_EMAIL", "ADDRESSES", "CLOUDFLARE_API_TOKEN", "GDDY_ENV"];

/// A setting's value with its state: required and set `● value`, required and
/// empty `✗ missing`, optional and empty `— not set (optional)`, else the value.
fn setting_cell(mode: &Mode, key: &str, value: &str, secret: bool) -> Line {
    let required = REQUIRED.contains(&key);
    if value.is_empty() {
        return if required {
            status(mode, Level::Bad, "missing")
        } else {
            vec![span(Role::Dim, format!("{} not set (optional)", mode.g().empty))]
        };
    }
    let shown = clean(value, false);
    if required || secret {
        status(mode, Level::Ok, &shown)
    } else {
        vec![span(Role::Text, format!("  {shown}"))]
    }
}

/// `~` for the home directory, so the file name is what the footer keeps.
pub(super) fn shown_path(path: &str, home: &str) -> String {
    let path = clean(path, false);
    match path.strip_prefix(home) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => format!("~{rest}"),
        _ => path,
    }
}

/// [`style::wrap`] without leading spaces, for a line whose spans keep their roles.
fn wrap_line(line: &Line, max: usize) -> Vec<Line> {
    let text: String = line.iter().map(|s| s.text.as_str()).collect();
    // Wrapping only leaves out spaces, so each character it keeps is the next such one of the line.
    let mut chars = line.iter().flat_map(|s| s.text.chars().map(|ch| (s.role, ch)));
    let mut role_of = |kept: char| chars.find(|(_, ch)| *ch == kept).map_or(Role::Text, |(role, _)| role);
    let mut lines = Vec::new();
    for part in style::wrap(text.trim_start(), max) {
        let mut spans = Line::new();
        for ch in part.chars() {
            let role = role_of(ch);
            match spans.last_mut() {
                Some(last) if last.role == role => last.text.push(ch),
                _ => spans.push(span(role, ch)),
            }
        }
        lines.push(spans);
    }
    lines
}

fn render_show(mode: &Mode, rows: &[Vec<Line>], path: &str) -> String {
    let room = style::room(mode);
    // Too narrow for two columns: each key on its own line, its value indented below.
    let body = grid(&[col(""), col("")], rows, room).unwrap_or_else(|| {
        let mut lines = Vec::new();
        for row in rows {
            lines.push(row[0].clone());
            let value = &row[1];
            if style::line_width(value) + 2 <= room {
                let mut line = vec![span(Role::Text, "  ")];
                line.extend(value.iter().cloned());
                lines.push(line);
            } else {
                for part in wrap_line(value, room.saturating_sub(2)) {
                    let mut line = vec![span(Role::Text, "  ")];
                    line.extend(part);
                    lines.push(line);
                }
            }
        }
        lines
    });
    let footer = style::truncate_left(path, style::label_room(mode), mode.g().ellipsis);
    boxed(mode, "cmail config", Some(&footer), &[body])
}

fn check_ready(ui: &Ui, source: Source, domain: Result<()>, chosen: Option<&str>) -> Result<()> {
    let cmail = &ui.options.program;
    // As in doctor: the file of a domain that was removed is not to be created again.
    let missing = missing_file(&source).filter(|_| domain.is_ok());
    let read = domain.and_then(|()| Config::read(source.path.clone(), &source.overrides()));
    let mut problems = match &read {
        Ok(config) => config.problems(),
        Err(error) => error.problem().into_iter().cloned().collect(),
    };
    // As in doctor: setup adds the domain, and asks for what else is missing.
    let no_domain = read.as_ref().is_ok_and(|config| config.get("DOMAIN").is_empty() && config.validate().is_ok());
    let next = format!("then rerun {cmail} config check.");
    let row = if read.is_ok() && problems.is_empty() {
        let next = format!("Use {cmail} setup --dry-run to inspect provider state.");
        check("config", "pass", "configuration ready", &next)
    } else if let Some(path) = missing {
        let create = create_command(ui, &source, chosen);
        let why = problems.first().map(|why| format!("{why}, and ")).unwrap_or_default();
        let problem = Problem::new(format!("{why}{path} does not exist"));
        ui.print_config_error(&problem.next("; ", format!("to create it, run {create}")));
        check("config", "fail", "configuration missing", &format!("Run {create}, {next}"))
    } else {
        let reasons: Vec<String> = problems.iter().map(|problem| ui.worded(problem)).collect();
        let message = format!("configuration invalid or incomplete: {}", reasons.join("; "));
        let next = if no_domain {
            problems[0] = problems[0].clone().next("; ", "run ").step(Step::Setup).and(" first");
            format!("Run {cmail} setup, {next}")
        } else {
            format!("Correct what the message names, {next}")
        };
        ui.print_config_errors(&problems);
        check("config", "fail", &message, &next)
    };
    let ready = row.state == "pass";
    ui.print_checks("config check", "cmail config check", &[row]);
    if ready {
        Ok(())
    } else {
        Err(Error::Exit(3))
    }
}

fn set(ui: &Ui, source: Source, key: &str, value: Option<&str>, stdin: bool, name: Option<&str>) -> Result<()> {
    let place = source.place()?;
    match &place {
        Place::Split { .. } => refuse_unsaved(ui, key)?,
        Place::File(path) if name.is_some() => {
            let message =
                format!("{} is for one domain, so its tokens have no names; nothing was saved", path.display());
            return config_error(Problem::new(message).next(" — ", "leave out --name to change the token in it"));
        }
        Place::File(_) => {}
    }
    if config::is_secret(key) && !stdin {
        return usage("secret settings require --stdin; pipe from a private source, never pass a token as an argument");
    }
    let value = if stdin {
        if term::stdin_is_tty() {
            return usage("--stdin needs piped input or a private file; use setup for hidden terminal token entry");
        }
        // EOF, NUL, or the size cap ends the read; only one trailing LF is allowed.
        let mut bytes = term::read_stdin_bytes(4098);
        if bytes.contains(&0) || bytes.len() >= 4098 {
            return config_error("stdin must contain one value, without NUL, at most 4096 bytes");
        }
        if bytes.last() == Some(&b'\n') {
            bytes.pop();
        }
        match String::from_utf8(bytes) {
            Ok(value) => value,
            Err(_) => return config_error(format!("{key} has invalid input")),
        }
    } else {
        value.unwrap_or_default().to_string()
    };
    let of_path = match &place {
        Place::Split { domain, .. } => domain.as_deref(),
        Place::File(_) => None,
    };
    // An exported DOMAIN must not send the change to another domain than the one whose path was given.
    let domain = source.domain.as_deref().or(of_path);
    if matches!(place, Place::Split { .. }) && config::is_secret(key) {
        return set_token(ui, place.path(), key, name, domain, &value);
    }
    let read = || Config::read(source.path.clone(), &source.overrides());
    config::set_checked(read, domain, key, &value)?;
    ui.print(&format!("Updated {key} (value hidden)."));
    if config::is_secret(key) && value.is_empty() {
        ui.warn(&cleared(key, &[]));
    }
    Ok(())
}

/// What an empty token did: the command that should have given it can have failed without a word.
fn cleared(key: &str, users: &[String]) -> String {
    let without = match users.len() {
        0 => String::new(),
        1 => format!(", and {} has none now", shown(users)),
        _ => format!(", and these domains have none now: {}", shown(users)),
    };
    format!("the value was empty, so {key} is cleared{without}")
}

/// Refuse the settings that the split layout does not save, and say what to use instead.
fn refuse_unsaved(ui: &Ui, key: &str) -> Result<()> {
    let cmail = &ui.options.program;
    let (message, next) = match key {
        "DOMAIN" => {
            let (add, default) = if cmail.is_managed() {
                ("cmail domains add DOMAIN".into(), format!("run {}", ui.whole("cmail domains default DOMAIN")))
            } else {
                // cmail domains works on the default location only.
                let add = format!("{} --domain DOMAIN setup", cmail.for_no_domain());
                (add, "set \"default\" in domains.json".into())
            };
            (
                "DOMAIN cannot be changed: domains.json has the settings of each domain; nothing was saved",
                format!("to add a domain, run {}; to choose the default one, {default}", ui.whole(&add)),
            )
        }
        "DRY_RUN" => (
            "DRY_RUN is not saved in domains.json; nothing was saved",
            format!(
                "for a preview, add --dry-run to a command, such as {}",
                ui.whole(&format!("{cmail} setup --dry-run"))
            ),
        ),
        _ => return Ok(()),
    };
    config_error(Problem::new(message).next(" — ", next))
}

/// Change a token in the split layout, and say which domains that affects. `domain` is only one that was given:
/// an exported DOMAIN does not make the shared token the one of that domain.
fn set_token(ui: &Ui, env: &Path, key: &str, name: Option<&str>, domain: Option<&str>, value: &str) -> Result<()> {
    match config::set_token(env, key, name, domain, value)? {
        TokenSet::Saved { key: saved, users } => {
            let which = if saved == key { "the shared token" } else { "a named token" };
            let used = match users.len() {
                0 => "no domain uses it yet".into(),
                1 => format!("1 domain uses it: {}", shown(&users)),
                count => format!("{count} domains use it: {}", shown(&users)),
            };
            ui.print(&format!("Updated {saved} (value hidden).\nIt is {which}; {used}."));
            if value.is_empty() {
                ui.warn(&cleared(&saved, &users));
            }
            Ok(())
        }
        TokenSet::Shared { others, free } => {
            let cmail = &ui.options.program;
            let domain = domain.unwrap_or_default().to_ascii_lowercase();
            let too = match others {
                0 => String::new(),
                1 => ", as 1 other domain does".into(),
                count => format!(", as {count} other domains do"),
            };
            let all = ui.whole(&format!("{} config set {key} --stdin", cmail.for_no_domain()));
            let own = ui.whole(&format!("{cmail} config set {key} --name {free} --stdin"));
            config_error(
                Problem::new(format!("{domain} uses the shared {key}{too}; nothing was saved")).next(
                    " — ",
                    format!("to change it for every domain that uses it, run {all}; to give only {domain} a token of its own, run {own}"),
                ),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::{width, Glyphs, Tier};

    fn text(line: &Line) -> String {
        line.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn settings_show_their_state() {
        let m = Mode { styled: true, tier: Tier::None, glyphs: Glyphs::Unicode, width: 80 };
        assert_eq!(text(&setting_cell(&m, "DOMAIN", "example.com", false)), "● example.com");
        assert_eq!(text(&setting_cell(&m, "DEST_EMAIL", "", false)), "✗ missing");
        assert_eq!(text(&setting_cell(&m, "CLOUDFLARE_API_TOKEN", "set", true)), "● set");
        assert_eq!(text(&setting_cell(&m, "NOTIFY_FROM", "", false)), "— not set (optional)");
        assert_eq!(text(&setting_cell(&m, "REGISTRAR", "manual", false)), "  manual");
        assert_eq!(text(&setting_cell(&m, "CF_SENDING_TOKEN", "", true)), "— not set (optional)");
        assert_eq!(text(&setting_cell(&m, "CLOUDFLARE_API_TOKEN", "", true)), "✗ missing");
    }

    #[test]
    fn footer_keeps_the_file_name() {
        assert_eq!(shown_path("/home/me/.config/cmail/.env", "/home/me"), "~/.config/cmail/.env");
        assert_eq!(shown_path("/home/meta/x.env", "/home/me"), "/home/meta/x.env");
        let rows: Vec<Vec<Line>> = KEYS
            .iter()
            .map(|k| vec![vec![span(Role::Title, *k)], vec![span(Role::Text, "owner@example.net")]])
            .collect();
        for w in [80, 40, 24] {
            let m = Mode { styled: true, tier: Tier::None, glyphs: Glyphs::Unicode, width: w };
            let out = render_show(&m, &rows, "/var/folders/vp/a-long-temporary-directory/T/tmp/c.env");
            assert!(out.lines().all(|l| width(l) <= w), "{out}");
            assert!(out.contains("c.env"), "{out}");
            for key in KEYS {
                assert!(out.contains(key), "{w} {key}\n{out}");
            }
        }
    }

    #[test]
    fn a_wrapped_value_keeps_the_role_of_each_part() {
        let shown = |tier| {
            let m = Mode { styled: true, tier, glyphs: Glyphs::Unicode, width: 24 };
            let mut cell = setting_cell(&m, "CF_SENDING_TOKEN", "set", true);
            cell.push(span(Role::Dim, ", CF_SENDING_TOKEN__CLIENT"));
            render_show(&m, &[vec![vec![span(Role::Title, "CF_SENDING_TOKEN")], cell]], "c.env")
        };
        let plain = "  ● set,\n  CF_SENDING_TOKEN__CLIE\n  NT\n";
        assert!(shown(Tier::None).contains(plain), "{}", shown(Tier::None));
        let dim = |text: &str| format!("  \x1b[2m{text}\x1b[0m\n");
        let colored = format!("  \x1b[92m●\x1b[0m set\x1b[2m,\x1b[0m\n{}{}", dim("CF_SENDING_TOKEN__CLIE"), dim("NT"));
        assert!(shown(Tier::C16).contains(&colored), "{:?}", shown(Tier::C16));
    }
}
