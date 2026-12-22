//! `cmail domains list|add|import|remove`.

use crate::cli::DomainsCommand;
use crate::commands::config_cmd::shown_path;
use crate::config;
use crate::context::Context;
use crate::error::{usage, Result};
use crate::output::{envelope, record};
use crate::style::{self, boxed, clean, span, stack, status, Level, Mode, Record, Role};
use crate::term;
use crate::ui::Ui;
use crate::wording::Commands;
use cmail::domains::{self, Entry, State};
use cmail::forward::quoted;
use cmail::program::Program;
use serde_json::json;
use std::path::Path;

pub fn run(ctx: &Context<'_>, ui: &Ui, command: &DomainsCommand, default: &Path) -> Result<()> {
    if let Some(name) = config::chosen_by().filter(|_| !matches!(command, DomainsCommand::Remove { .. })) {
        ui.warn(&format!("{name} is set, so other commands use the file it names instead of these"));
    }
    match command {
        DomainsCommand::List => list(ui, default),
        DomainsCommand::Add { name } => add(ui, default, name),
        DomainsCommand::Import { files } => import(ui, default, files),
        DomainsCommand::Remove { name: domain, yes } => {
            if !yes && !term::stdin_is_tty() {
                return usage("domains remove asks before it deletes — run it in a terminal, or add --yes");
            }
            let path = domains::remove(ctx, default, domain, *yes)?.display().to_string();
            let domain = domain.to_ascii_lowercase();
            if ui.options.json {
                ui.print(&envelope("domains remove", json!({"domain": domain, "path": path, "removed": true})));
            } else {
                ui.print(&format!("Deleted {path}. Nothing was changed at Cloudflare."));
            }
            Ok(())
        }
    }
}

fn list(ui: &Ui, default: &Path) -> Result<()> {
    let entries = domains::list(default)?;
    if ui.options.json {
        let rows: Vec<_> = entries
            .iter()
            .map(|e| {
                let domain = Some(&e.domain).filter(|domain| !domain.is_empty());
                json!({"domain": domain, "state": e.state.as_str(), "default": e.default,
                       "path": e.path.display().to_string(), "message": message(e)})
            })
            .collect();
        ui.print(&envelope("domains list", json!({ "domains": rows })));
    } else if ui.options.out.styled {
        ui.print(&render(&ui.options.out, &entries, &std::env::var("HOME").unwrap_or_default()));
    } else if !entries.is_empty() {
        let rows: Vec<String> = entries
            .iter()
            .map(|e| {
                let kind = if e.default { "default" } else { "own" };
                record(&[&e.domain, e.state.as_str(), kind, &e.path.display().to_string(), &message(e)])
            })
            .collect();
        ui.print(&rows.join("\n"));
    }
    Ok(())
}

/// What is wrong with a file; empty when it is ready.
fn message(entry: &Entry) -> String {
    entry.problem.as_ref().map(|problem| problem.sentence(&Commands(&"cmail".into()))).unwrap_or_default()
}

fn render(mode: &Mode, entries: &[Entry], home: &str) -> String {
    let room = style::room(mode);
    let level = |state| match state {
        State::Ready => Level::Ok,
        State::Incomplete | State::Unused => Level::Warn,
        State::Invalid => Level::Bad,
    };
    let records: Vec<Record> = entries
        .iter()
        .map(|e| {
            let domain = if e.domain.is_empty() { "(no domain)" } else { &e.domain };
            let file = shown_path(&e.path.display().to_string(), home);
            let mut fields = vec![("file".into(), Role::Dim, file)];
            if e.default {
                fields.push(("use".into(), Role::Dim, "default, when no domain is given".into()));
            }
            if e.problem.is_some() {
                fields.push(("why".into(), Role::Text, clean(&message(e), false)));
            }
            Record {
                head: vec![vec![span(Role::Text, domain)], status(mode, level(e.state), e.state.as_str())],
                fields,
            }
        })
        .collect();
    let counts = [Level::Ok, Level::Warn, Level::Bad].map(|l| entries.iter().filter(|e| level(e.state) == l).count());
    let mut sections = vec![style::tally_lines(mode, None, counts, "ready", room)];
    if records.is_empty() {
        sections[0].push(vec![span(Role::Dim, "no domains; add one: cmail domains add DOMAIN")]);
    }
    sections.extend(stack(&records, room));
    let footer = style::count(entries.len(), "configuration file", "configuration files");
    boxed(mode, "cmail domains", Some(&footer), &sections)
}

fn add(ui: &Ui, default: &Path, domain: &str) -> Result<()> {
    let added = domains::add(default, domain)?;
    let path = added.path.display().to_string();
    if ui.options.json {
        let data = json!({"domain": added.domain, "path": path, "created": added.created});
        ui.print(&envelope("domains add", data));
    } else if added.created {
        // A file chosen by the environment goes before --domain, but not before --config. The domain is named
        // while another one is exported.
        let next = match config::chosen_by() {
            Some(_) => {
                let name = format!("cmail --config {}", quoted(&path));
                format!("{} setup", Program::for_file(name, added.path, Some(&added.domain), None))
            }
            None => format!("cmail setup --domain {}", added.domain),
        };
        ui.print(&format!("Created private configuration: {path}\nNext: {next}"));
    } else {
        ui.print(&format!("Configuration already exists: {path}"));
    }
    Ok(())
}

fn import(ui: &Ui, default: &Path, files: &[std::path::PathBuf]) -> Result<()> {
    let imported = domains::import(default, files)?;
    for file in imported.iter().filter(|file| file.mode & 0o077 != 0) {
        let source = file.source.display().to_string();
        ui.warn(&format!(
            "{source} has mode {:o}, so other users may be able to read the tokens in it — delete it, or run: chmod 600 {}",
            file.mode,
            quoted(&source)
        ));
    }
    if ui.options.json {
        let rows: Vec<_> = imported
            .iter()
            .map(|file| {
                json!({"domain": file.domain, "path": file.path.display().to_string(),
                       "source": file.source.display().to_string()})
            })
            .collect();
        ui.print(&envelope("domains import", json!({ "imported": rows })));
    } else {
        let rows: Vec<String> =
            imported.iter().map(|file| format!("Imported {}: {}", file.domain, file.path.display())).collect();
        ui.print(&rows.join("\n"));
        ui.note("These are copies; the original files are unchanged.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::{width, Glyphs, Tier};

    #[test]
    fn the_list_fits_every_width_and_keeps_every_field() {
        let entry = |domain: &str, default, state, problem: Option<&str>| Entry {
            domain: domain.into(),
            path: format!("/home/me/.config/cmail/domains/{domain}.env").into(),
            default,
            state,
            problem: problem.map(Into::into),
        };
        let entries = [
            entry("example.com", true, State::Ready, None),
            entry("example.net", false, State::Incomplete, Some("DEST_EMAIL is required")),
            entry("example.org", false, State::Invalid, Some("selected config must have mode 600")),
            entry("", true, State::Unused, Some("the default file is used instead")),
        ];
        for width_now in [80, 40, 24] {
            let mode = Mode { styled: true, tier: Tier::None, glyphs: Glyphs::Unicode, width: width_now };
            let out = render(&mode, &entries, "/home/me");
            assert!(out.lines().all(|line| width(line) <= width_now), "{width_now}\n{out}");
            let all: String = out.chars().filter(|c| !c.is_whitespace() && !"│".contains(*c)).collect();
            for field in [
                "~/.config/cmail/domains/example.net.env",
                "●ready",
                "incomplete",
                "✗invalid",
                "unused",
                "DEST_EMAILisrequired",
                "musthavemode600",
                "(nodomain)",
                "1/4ready",
            ] {
                assert!(all.contains(field), "{width_now} {field}\n{out}");
            }
        }
        let mode = Mode { styled: true, tier: Tier::None, glyphs: Glyphs::Unicode, width: 80 };
        assert!(render(&mode, &[], "").contains("cmail domains add DOMAIN"));
    }
}
