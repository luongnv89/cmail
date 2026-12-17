//! `cmail config init|show|check|set|path`.

use crate::cli::ConfigCommand;
use crate::config::{self, Config, Source, KEYS};
use crate::error::{config_error, usage, Error, Result};
use crate::output::{check, envelope, record};
use crate::style::{self, boxed, clean, col, grid, span, status, Level, Line, Mode, Role};
use crate::term;
use crate::ui::Ui;
use cmail::forward::quoted;
use serde_json::{Map, Value};

pub fn run(ui: &Ui, command: &ConfigCommand, source: Source) -> Result<()> {
    if source.domain.as_ref().is_some_and(|domain| !config::domain_valid(domain)) {
        return config_error("DOMAIN has an invalid value"); // before it can name the wrong file
    }
    match command {
        ConfigCommand::Init => init(ui, &source),
        ConfigCommand::Show => show(ui, source),
        ConfigCommand::Check => check_ready(ui, source),
        ConfigCommand::Set { key, value, stdin } => set(ui, source, key, value.as_deref(), *stdin),
        ConfigCommand::Path => {
            ui.print(&source.path.display().to_string());
            Ok(())
        }
    }
}

fn init(ui: &Ui, source: &Source) -> Result<()> {
    let path = source.path.display().to_string();
    if !config::init(&source.path, source.domain.as_deref())? {
        ui.print(&format!("Configuration already exists: {path}"));
        return Ok(());
    }
    let setup = match &source.domain {
        None => "cmail setup".into(),
        Some(domain) if config::home_path(domain) == source.path => {
            format!("cmail setup --domain {}", domain.to_ascii_lowercase())
        }
        Some(_) => format!("cmail --config {} setup", quoted(&path)), // --domain alone would find another file
    };
    ui.print(&format!("Created private configuration: {path}\nNext: {setup}"));
    Ok(())
}

fn show(ui: &Ui, source: Source) -> Result<()> {
    let config = Config::load(source.path.clone(), &source.overrides())?;
    let c = &ui.options;
    let mut settings = Map::new();
    let mut secrets = Map::new();
    let mut rows: Vec<Vec<Line>> = Vec::new();
    let mut plain = vec![record(&["path", &config.path.display().to_string()])];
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
        plain.push(record(&[key, &value]));
        // Secrets carry only "set" or "empty", never the value.
        let state = if secret && value == "empty" { "" } else { value.as_str() };
        rows.push(vec![vec![span(Role::Title, key)], setting_cell(&c.out, key, state, secret)]);
    }
    if c.json {
        let data =
            serde_json::json!({"path": config.path.display().to_string(), "settings": settings, "secrets": secrets});
        ui.print(&envelope("config show", data));
    } else if c.out.styled {
        let home = std::env::var("HOME").unwrap_or_default();
        ui.print(&render_show(&c.out, &rows, &shown_path(&config.path.display().to_string(), &home)));
    } else {
        ui.print(&plain.join("\n"));
    }
    Ok(())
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
                let text: String = value.iter().map(|s| s.text.as_str()).collect();
                let role = value.last().map_or(Role::Text, |s| s.role);
                for part in style::wrap(text.trim_start(), room.saturating_sub(2)) {
                    lines.push(vec![span(Role::Text, "  "), span(role, part)]);
                }
            }
        }
        lines
    });
    let footer = style::truncate_left(path, style::label_room(mode), mode.g().ellipsis);
    boxed(mode, "cmail config", Some(&footer), &[body])
}

fn check_ready(ui: &Ui, source: Source) -> Result<()> {
    let cmail = &ui.options.program;
    let ready = Config::load(source.path.clone(), &source.overrides()).and_then(|config| config.ready());
    let checks = match &ready {
        Ok(()) => {
            let next = format!("Use {cmail} setup --dry-run to inspect provider state.");
            vec![check("config", "pass", "configuration ready", &next)]
        }
        Err(error) => {
            if let Error::Config(message) = error {
                ui.print_config_error(message);
            }
            vec![check(
                "config",
                "fail",
                "configuration invalid or incomplete",
                &format!("Correct the fields reported on stderr, then rerun {cmail} config check."),
            )]
        }
    };
    ui.print_checks("config check", "cmail config check", &checks);
    ready.map_err(|_| Error::Exit(3))
}

fn set(ui: &Ui, source: Source, key: &str, value: Option<&str>, stdin: bool) -> Result<()> {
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
    if value.len() > 4096 {
        return config_error("value exceeds 4096 bytes");
    }
    if !value.is_empty() && !config::field_valid(key, &value) {
        return config_error(format!("{key} has invalid input"));
    }
    // Compare a new DOMAIN with the saved one, as errors name the zone ID it clears.
    let mut config = Config::read(source.path.clone(), &source.overrides())?;
    if let Ok(saved) = config::read_file(&config.path) {
        config.put("DOMAIN", config::value_of(&saved, "DOMAIN"));
        if let Some(domain) = source.domain {
            return set_for(ui, config, &domain.to_ascii_lowercase(), key, &value);
        }
    }
    config.set(key, &value)?;
    ui.print(&format!("Updated {key} (value hidden)."));
    Ok(())
}

/// Update a setting of `domain` only. A file without a `DOMAIN` becomes the file of this one, so that the
/// setting is not taken for another domain's later.
fn set_for(ui: &Ui, mut config: Config, domain: &str, key: &str, value: &str) -> Result<()> {
    let locked = config.lock()?;
    let saved = locked.get("DOMAIN");
    if !saved.is_empty() && !saved.eq_ignore_ascii_case(domain) {
        let path = config.path.display();
        return config_error(format!("{path} is for {saved}, not for {domain}; nothing was saved"));
    }
    if saved.is_empty() && key != "DOMAIN" {
        let zone = (key != "CF_ZONE_ID").then_some(("CF_ZONE_ID", ""));
        let changes: Vec<_> = zone.into_iter().chain([("DOMAIN", domain), (key, value)]).collect();
        config.save(locked, &changes)?;
    } else {
        drop(locked); // set takes the lock itself
        config.set(key, value)?;
    }
    ui.print(&format!("Updated {key} (value hidden)."));
    Ok(())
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
}
