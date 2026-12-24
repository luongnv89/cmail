//! `cmail domains list|add|import|remove|default`.

use crate::cli::DomainsCommand;
use crate::commands::config_cmd::shown_path;
use crate::commands::warn_unknown_of;
use crate::config::{self, Place};
use crate::context::Context;
use crate::error::{config_error, usage, Error, Input, Problem, Result, Step};
use crate::output::{envelope, record};
use crate::style::{self, boxed, clean, span, stack, status, Level, Mode, Record, Role};
use crate::term;
use crate::ui::Ui;
use crate::wording::Commands;
use cmail::domains::{self, Entry, RemovedRecord, State};
use cmail::forward::quoted;
use cmail::program::Program;
use cmail::store::{shown, TOKEN_FIELDS};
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
            let removed = domains::remove(ctx, default, domain, *yes)?;
            let path = removed.path.display().to_string();
            if let Some(record) = &removed.record {
                removed_record(ui, default, &removed.domain, &path, record);
            } else if ui.options.json {
                let data = json!({"domain": removed.domain, "path": path, "removed": true});
                ui.print(&envelope("domains remove", data));
            } else {
                ui.print(&format!("Deleted {path}. Nothing was changed at Cloudflare."));
            }
            Ok(())
        }
        DomainsCommand::Default { name } => default_domain(ui, default, name.as_deref()),
    }
}

/// Report a domain that is no longer in `domains.json`, at `path`.
fn removed_record(ui: &Ui, default: &Path, domain: &str, path: &str, record: &RemovedRecord) {
    let RemovedRecord { new_default, unused_tokens, file } = record;
    if ui.options.json {
        let data = json!({"domain": domain, "path": path, "removed": true, "new_default": new_default,
                          "unused_tokens": unused_tokens});
        ui.print(&envelope("domains remove", data));
    } else {
        ui.print(&format!("Removed {domain} from {path}. Nothing was changed at Cloudflare."));
        if let Some(new) = new_default {
            ui.print(&format!("The default domain is now {new}."));
        }
        if !unused_tokens.is_empty() {
            let they_are = if unused_tokens.len() == 1 { "it is" } else { "they are" };
            ui.print(&format!(
                "No domain uses {} any more; {they_are} still in {}.",
                unused_tokens.join(" or "),
                default.display()
            ));
        }
    }
    if let Some(file) = file {
        ui.warn(&format!(
            "{} is still there, so {domain} now uses the settings and tokens in it; to delete that file too, run: cmail domains remove {domain}",
            file.display()
        ));
    }
}

/// Show the domain that commands use without one, or change it to `name`.
fn default_domain(ui: &Ui, default: &Path, name: Option<&str>) -> Result<()> {
    let (domain, changed) = match name {
        Some(name) => domains::set_default(default, name)?,
        None => match domains::default_domain(default) {
            Ok(Some(domain)) => (domain, false),
            // Only the other commands take --domain.
            Err(Error::Config(problem)) if problem.input == Some(Input::Domain) => return no_default(default),
            Err(error) => return Err(error),
            Ok(None) => {
                return config_error(
                    Problem::new("domains.json has no domain").next("; ", "add one: cmail domains add DOMAIN"),
                )
            }
        },
    };
    if ui.options.json {
        ui.print(&envelope("domains default", json!({"domain": domain, "changed": changed})));
    } else {
        ui.print(&match name {
            None => domain,
            Some(_) if changed => format!("The default domain is now {domain}."),
            Some(_) => format!("The default domain is {domain} already."),
        });
    }
    Ok(())
}

/// The error of `domains default` when there are several domains and none is the default one.
fn no_default(default: &Path) -> Result<()> {
    let store = config::store_beside(default)?.unwrap_or_default();
    let names = shown(&store.domains().collect::<Vec<_>>());
    let message =
        format!("the other commands need --domain, because domains.json has several domains and no default ({names})");
    config_error(Problem::new(message).next("; ", "to do without it, ").step(Step::DefaultDomain))
}

fn list(ui: &Ui, default: &Path) -> Result<()> {
    let entries = domains::list(default)?;
    let split = matches!(Place::at(default), Ok(Place::Split { .. }));
    if let Ok(Some(store)) = config::store_beside(default) {
        if let Err(error) = store.default_domain() {
            error.problem().into_iter().for_each(|problem| ui.warn(&sentence(problem)));
        }
        store.domains().for_each(|domain| warn_unknown_of(ui, &store, domain));
    }
    if ui.options.json {
        let rows: Vec<_> = entries
            .iter()
            .map(|e| {
                let domain = Some(&e.domain).filter(|domain| !domain.is_empty());
                let mut row = json!({"domain": domain, "state": e.state.as_str(), "default": e.default,
                                     "path": e.path.display().to_string(), "message": message(e)});
                for field in ["token", "sending_token", "godaddy_token"].into_iter().filter(|_| split) {
                    row[field] = json!(e.tokens.iter().find(|(name, _)| *name == field).map(|(_, token)| token));
                }
                row
            })
            .collect();
        ui.print(&envelope("domains list", json!({ "domains": rows })));
    } else if ui.options.out.styled {
        ui.print(&render(&ui.options.out, &entries, split, &std::env::var("HOME").unwrap_or_default()));
    } else if !entries.is_empty() {
        let rows: Vec<String> = entries
            .iter()
            .map(|e| {
                let kind = if e.default { "default" } else { "own" };
                let (path, message, tokens) = (e.path.display().to_string(), message(e), tokens(e));
                let fields = [&e.domain, e.state.as_str(), kind, &path, &message, &tokens];
                record(&fields[..if split { 6 } else { 5 }])
            })
            .collect();
        ui.print(&rows.join("\n"));
    }
    Ok(())
}

/// What is wrong with a domain; empty when it is ready.
fn message(entry: &Entry) -> String {
    entry.problem.as_ref().map(sentence).unwrap_or_default()
}

fn sentence(problem: &Problem) -> String {
    problem.sentence(&Commands(&"cmail".into()))
}

/// Which tokens a domain uses, in the split layout. A name has no space, so it is never taken for the rest.
fn tokens(entry: &Entry) -> String {
    let named: Vec<String> = entry.tokens.iter().map(|(field, name)| format!("{field}={name}")).collect();
    match entry.is_record() {
        false => "own tokens".into(),
        true if named.is_empty() => "shared tokens".into(),
        true => named.join(" "),
    }
}

/// `split` adds which tokens each domain uses.
fn render(mode: &Mode, entries: &[Entry], split: bool, home: &str) -> String {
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
            if split {
                fields.push(("tokens".into(), Role::Dim, tokens(e)));
            }
            if e.problem.is_some() {
                fields.push(("why".into(), Role::Text, clean(&message(e), false)));
            }
            Record {
                head: vec![
                    vec![span(Role::Text, clean(domain, false))],
                    status(mode, level(e.state), e.state.as_str()),
                ],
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
    let footer = if split {
        style::count(entries.iter().filter(|e| e.state != State::Unused).count(), "domain", "domains")
    } else {
        style::count(entries.len(), "configuration file", "configuration files")
    };
    boxed(mode, "cmail domains", Some(&footer), &sections)
}

fn add(ui: &Ui, default: &Path, domain: &str) -> Result<()> {
    let added = domains::add(default, domain)?;
    let path = added.path.display().to_string();
    if ui.options.json {
        let data = json!({"domain": added.domain, "path": path, "created": added.created});
        ui.print(&envelope("domains add", data));
    } else if added.record && added.created {
        let env = quoted(&default.display().to_string());
        // A file chosen by the environment goes before the default one, but not before --config.
        let cmail = if config::chosen_by().is_some() { format!("cmail --config {env}") } else { "cmail".into() };
        ui.print(&format!("Added {} to {path}. It uses the shared tokens in {}.", added.domain, default.display()));
        if let Some(new) = &added.new_default {
            ui.print(&format!("The default domain is {new}."));
        }
        ui.print(&format!("Next: {cmail} setup --domain {}", added.domain));
    } else if added.record {
        ui.print(&format!("{} is already in {path}", added.domain));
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
    for warning in imported.warnings("to see one first, add --dry-run to a command") {
        ui.warn(&warning);
    }
    if ui.options.json {
        let rows: Vec<_> = imported
            .files
            .iter()
            .map(|file| {
                let mut row = json!({"domain": file.domain, "path": file.path.display().to_string(),
                                     "source": file.source.display().to_string()});
                let uses = file.record.iter().flat_map(|record| record.tokens.iter().zip(TOKEN_FIELDS));
                for (used, (field, _)) in uses {
                    row[field] = json!(used.name());
                }
                row
            })
            .collect();
        let mut data = json!({ "imported": rows });
        if imported.is_split() {
            data["new_default"] = json!(imported.new_default);
            data["new_shared_tokens"] = json!(imported.new_shared_tokens());
        }
        ui.print(&envelope("domains import", data));
    } else {
        ui.print(&imported.lines().join("\n"));
        ui.note(imported.note());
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
            place: Place::File("x".into()),
            default,
            state,
            problem: problem.map(Into::into),
            tokens: Vec::new(),
        };
        let entries = [
            entry("example.com", true, State::Ready, None),
            entry("example.net", false, State::Incomplete, Some("DEST_EMAIL is required")),
            entry("example.org", false, State::Invalid, Some("selected config must have mode 600")),
            entry("", true, State::Unused, Some("the default file is used instead")),
        ];
        for width_now in [80, 40, 24] {
            let mode = Mode { styled: true, tier: Tier::None, glyphs: Glyphs::Unicode, width: width_now };
            let out = render(&mode, &entries, false, "/home/me");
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
        // In the split layout, each domain with its tokens. The name of a record can be any text.
        let split = Place::Split { env: "/home/me/.config/cmail/.env".into(), domain: None };
        let record = |domain: &str, tokens: &[(&'static str, &str)]| Entry {
            place: split.clone(),
            tokens: tokens.iter().map(|(field, name)| (*field, name.to_string())).collect(),
            ..entry(domain, false, State::Ready, None)
        };
        let entries = [
            record("example.com", &[]),
            record("example.org", &[("token", "client"), ("godaddy_token", "client")]),
            record("a\n\u{1b}[31mb", &[]),
            entry("example.org", false, State::Unused, Some("domains.json has this domain")),
            entry("example.net", false, State::Ready, None),
        ];
        for width_now in [80, 40, 24] {
            let mode = Mode { styled: true, tier: Tier::None, glyphs: Glyphs::Unicode, width: width_now };
            let out = render(&mode, &entries, true, "/home/me");
            assert!(out.lines().all(|line| width(line) <= width_now), "{width_now}\n{out}");
            assert!(!out.contains('\u{1b}'), "{out:?}");
            let all: String = out.chars().filter(|c| !c.is_whitespace() && !"│".contains(*c)).collect();
            for field in ["sharedtokens", "token=clientgodaddy_token=client", "owntokens", "4domains"] {
                assert!(all.contains(field), "{width_now} {field}\n{out}");
            }
        }
        let mode = Mode { styled: true, tier: Tier::None, glyphs: Glyphs::Unicode, width: 80 };
        assert!(render(&mode, &[], false, "").contains("cmail domains add DOMAIN"));
    }
}
