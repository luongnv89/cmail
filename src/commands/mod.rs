//! One module per command; `dispatch` routes the parsed invocation.

mod app;
mod config_cmd;
mod doctor;
mod domains;
mod forward;
mod notify;
mod sending;
mod setup;
mod status;

use crate::cli::{self, Command, ConfigCommand, Global, Invocation, SendingCommand, Shell};
use crate::config::{self, Config, Overrides, Place, Source};
use crate::context::Context;
use crate::error::{config_error, Problem, Result, Step};
use crate::term;
use crate::ui::Ui;
use cmail::program::{can_be_for_another, Program};
use cmail::store::{shown, Store};
use std::path::{Path, PathBuf};

/// What [`select`] found for a run.
pub struct Selected {
    pub source: Source,
    pub program: Program,
    /// Why the command has no domain although it needs one.
    pub domain: Result<()>,
}

/// The configuration file and domain of this run, and how messages name this program, so that a command
/// they suggest is for the same file and domain. In the split layout they name the domain with --domain. For
/// single files they name the file with --config, unless the command finds it without, and the domain only
/// if the file is not for it.
pub fn select(cli: &cli::Cli) -> Selected {
    let selected = |source, program| Selected { source, program, domain: Ok(()) };
    let Global { config: chosen, domain, .. } = &cli.global;
    if let Some(Command::Domains { .. } | Command::Config { command: Some(ConfigCommand::Migrate { .. }) }) =
        &cli.command
    {
        return selected(config::default_path().into(), "cmail".into()); // it manages the files there, whatever file is chosen
    }
    let chosen = chosen.as_deref();
    let path = match domain {
        Some(domain) if !config::is_chosen(chosen) => domain_file(cli.command.as_ref(), domain),
        _ => config::resolve_path(chosen),
    };
    let mut source = Source { path, domain: domain.clone() };
    if let Ok(place @ Place::Split { .. }) = source.place() {
        let implied = if source.domain.is_none() { implied_domain(&place) } else { Ok(None) };
        // Without a valid domain, `DOMAIN` is for the user to fill in.
        let named = split_domain(cli.command.as_ref(), &source, &place)
            .or_else(|| implied.as_ref().ok()?.clone().filter(|domain| config::domain_valid(domain)));
        let shown = named.as_deref().unwrap_or("DOMAIN");
        let name = format!("{} --domain {shown}", split_name(chosen, Some(shown), &place));
        let program = Program::for_split(name, shared_name(chosen, &place), place.path().into(), named);
        let domain = match implied {
            _ if !needs_domain(cli.command.as_ref()) => Ok(()),
            Ok(None) => Ok(()), // one is given, or the command says that there is none
            Ok(implied) => {
                source.domain = implied;
                Ok(())
            }
            Err(error) => Err(error),
        };
        return Selected { source, program, domain };
    }
    let program = single_file(cli.command.as_ref(), chosen, &source);
    selected(source, program)
}

/// The domain of a run in the split layout without --domain when no `DOMAIN` is exported either: the one that
/// the path is for, else the default or the only one in domains.json. `None` when a `DOMAIN` is exported,
/// whatever it is, and when there is no domain.
fn implied_domain(place: &Place) -> Result<Option<String>> {
    let Place::Split { env, domain: of_path } = place else { return Ok(None) };
    if std::env::var_os("DOMAIN").is_some_and(|domain| !domain.is_empty()) {
        return Ok(None);
    }
    if of_path.is_some() {
        return Ok(of_path.clone());
    }
    match config::store_beside(env) {
        Ok(Some(store)) => store.implied_domain(),
        _ => Ok(None), // the command reports a file that it cannot read
    }
}

/// Whether the command is for one domain in the split layout. A token that `config set` saves without a domain
/// is the shared one, never one that the default domain names; and no command saves `DOMAIN` or `DRY_RUN` there.
fn needs_domain(command: Option<&Command>) -> bool {
    match command {
        Some(Command::Config { command: Some(ConfigCommand::Set { key, .. }) }) => {
            !config::is_secret(key) && !matches!(key.as_str(), "DOMAIN" | "DRY_RUN")
        }
        Some(Command::Config { command: Some(ConfigCommand::Init | ConfigCommand::Path) }) => false,
        Some(Command::Domains { .. } | Command::Completion { .. } | Command::App { .. }) => false,
        _ => true,
    }
}

/// The domain of this run, if it is valid, in the split layout when domains.json does not have it.
fn unconfigured(source: &Source) -> Option<String> {
    let place = source.place().ok()?;
    let domain = place.domain(source.domain.as_deref()).filter(|domain| config::domain_valid(domain))?;
    let store = config::store_beside(place.path()).ok()??;
    (!store.has(&domain)).then_some(domain)
}

/// How messages name this program for a run on a single file. `option` is the file given with --config.
fn single_file(command: Option<&Command>, option: Option<&str>, source: &Source) -> Program {
    let (path, domain) = (&source.path, source.domain.as_deref());
    let chosen = config::chosen_path(option);
    // The file for the domain when none is chosen.
    let home = domain.map_or_else(config::default_path, config::home_path);
    // A variable that chooses the file can be for this run only, so a command must find the file with it and
    // without it. Once the file is for the domain, the name has no --domain to find it by.
    let found = [&home, &config::default_path(), &config::resolve_path(None)].into_iter().all(|found| found == path)
        && !domain.is_some_and(|domain| can_be_for_another(path, domain));
    let named_always = option.is_some() && matches!(command, Some(Command::Forward(_)));
    let own = domain.is_some() && config::is_own_file(path);
    let name = match &chosen {
        Some(_) if !found || named_always => without_domain(chosen.as_deref()),
        None if own => without_domain(Some(&path.display().to_string())),
        _ => "cmail".into(),
    };
    let unchanged = name == "cmail" || named_always;
    if domain.is_none() && *path == config::default_path() && unchanged {
        return Program::for_default_file(name);
    }
    let stands_in = chosen.is_none() && home != *path;
    Program::for_file(name, path.clone(), domain, stands_in.then_some(home))
}

/// How messages name this program in the split layout, before the `domain` they add. `option` is the file
/// given with --config. A file that a variable chooses is named unless the command also finds the same tokens
/// without the variable. So is the file when `domain` alone would find one in domains/ that is still there for
/// a domain that is not in domains.json.
fn split_name(option: Option<&str>, domain: Option<&str>, place: &Place) -> String {
    let home = domain.map_or_else(config::default_path, config::home_path);
    if option.is_none() && home == place.path() {
        return without_domain(None);
    }
    let path = config::chosen_path(option).unwrap_or_else(|| place.path().display().to_string());
    without_domain(Some(&path))
}

/// How messages name this program in the split layout for a command that is for no domain. The path of a domain's
/// file means that domain, so the `.env` is named instead. `option` is the file given with --config.
fn shared_name(option: Option<&str>, place: &Place) -> String {
    let env = place.path();
    if option.is_none() && env == config::default_path() && env == config::resolve_path(None) {
        return without_domain(None);
    }
    let of_domain = matches!(place, Place::Split { domain: Some(_), .. });
    let chosen = config::chosen_path(option).filter(|_| !of_domain);
    without_domain(Some(&chosen.unwrap_or_else(|| env.display().to_string())))
}

/// How messages name this program with the file `chosen`, if any, and no domain.
fn without_domain(chosen: Option<&str>) -> String {
    match chosen {
        None => "cmail".into(),
        Some(path) if path.starts_with('-') => format!("cmail --config={}", cmail::forward::quoted(path)),
        Some(path) => format!("cmail --config {}", cmail::forward::quoted(path)),
    }
}

/// The domain that suggested commands name in the split layout; `None` when the run has none that is valid.
fn split_domain(command: Option<&Command>, source: &Source, place: &Place) -> Option<String> {
    let given = match (command, place) {
        // config set goes by the path before an exported DOMAIN; the other commands do not.
        (Some(Command::Config { command: Some(ConfigCommand::Set { .. }) }), Place::Split { domain, .. }) => {
            source.domain.as_ref().or(domain.as_ref())
        }
        _ => source.domain.as_ref(),
    };
    let domain = place.domain(given.map(String::as_str));
    domain.filter(|domain| config::domain_valid(domain))
}

/// The file for `domain`. If it has none, commands that only look at Cloudflare or change a rule there
/// use the token in the default file, and so does a preview of setup, which creates no file.
fn domain_file(command: Option<&Command>, domain: &str) -> PathBuf {
    let home = config::home_path(domain);
    let any_token = match command {
        None | Some(Command::List | Command::Status | Command::Forward(_)) => true,
        Some(Command::Setup(args)) => {
            let default = || Config::read(config::default_path(), &Overrides::default());
            args.dry_run || default().is_ok_and(|config| config.get("DRY_RUN") == "1")
        }
        _ => false,
    };
    if any_token && !config::exists_or_link(&home) {
        return config::default_path();
    }
    home
}

/// Whether the command does nothing without the settings of a domain.
fn needs_settings(command: &Command) -> bool {
    matches!(
        command,
        Command::SendAs
            | Command::Sending { .. }
            | Command::Notify(_)
            | Command::Config { command: Some(ConfigCommand::Show | ConfigCommand::Check | ConfigCommand::Set { .. }) }
    )
}

/// Refuse a --domain that is not a domain name, before it can name the wrong file. Setup has its own words for it.
fn refuse_wrong_domain(command: Option<&Command>, given: Option<&str>) -> Result<()> {
    match given.filter(|domain| !config::domain_valid(domain) && !matches!(command, Some(Command::Setup(_)))) {
        None => Ok(()),
        Some(domain) => {
            let problem = Problem::new("DOMAIN has an invalid value");
            config_error(problem.next("; ", format!("give --domain a domain name such as example.com, not {domain:?}")))
        }
    }
}

/// Refuse the path of the file that a domain had, once the domain is not in domains.json either. A script can
/// name it long after the domain was removed, so the error says which domain that was. `option` is the file
/// given with --config.
fn refuse_removed(ui: &Ui, command: Option<&Command>, source: &Source, option: Option<&str>) -> Result<()> {
    let Some((env, domain)) = config::removed_domain(&source.path) else { return Ok(()) };
    let given = source.domain.is_some();
    let exported = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    // A run that finds everything it needs in the environment and the options needs no file.
    let refused = match command {
        None | Some(Command::List | Command::Status | Command::Forward(_)) => {
            !exported("CLOUDFLARE_API_TOKEN") || !(given || exported("DOMAIN"))
        }
        Some(Command::Doctor { .. } | Command::Config { command: Some(ConfigCommand::Set { .. }) }) => true,
        Some(command) => needs_settings(command) && (given || !exported("DOMAIN")),
    };
    if !refused {
        return Ok(());
    }
    let problem =
        Problem::new(format!("{} does not exist, and {domain} is not in domains.json", source.path.display()));
    let add = format!("--domain {domain} setup");
    let program = shared_name(option, &Place::Split { env, domain: Some(domain) });
    config_error(problem.next(" — ", format!("to add it, run {}", ui.whole(&format!("{program} {add}")))))
}

/// Refuse a command that needs the settings of a domain that has no file.
fn require_file(ui: &Ui, command: &Command, source: &Source, chosen: bool) -> Result<()> {
    match (&source.domain, source.place()) {
        (Some(domain), Ok(Place::File(path)))
            if needs_settings(command) && config::is_own_file(&path) && !config::exists_or_link(&path) =>
        {
            let domain = domain.to_ascii_lowercase();
            let problem = Problem::new(format!("{domain} has no configuration file"));
            if chosen {
                let problem = problem.next(" — ", "create it with ").step(Step::CreateSettings);
                return config_error(problem.and(", or run ").step(Step::Setup));
            }
            let [add, setup] = [format!("cmail domains add {domain}"), format!("cmail setup --domain {domain}")];
            let next = format!("create it with {}, or run {}", ui.whole(&add), ui.whole(&setup));
            config_error(problem.next(" — ", next))
        }
        _ => Ok(()),
    }
}

/// Refuse a command that needs the settings of a domain that is not in domains.json. The commands that only
/// need a token that can read the domain work without them, setup adds the domain, and `config set` says
/// itself that nothing was saved.
fn require_record(command: Option<&Command>, source: &Source) -> Result<()> {
    let needed = matches!(
        command,
        Some(
            Command::SendAs
                | Command::Sending { .. }
                | Command::Notify(_)
                | Command::Doctor { .. }
                | Command::Config { command: Some(ConfigCommand::Show | ConfigCommand::Check) }
        )
    );
    match unconfigured(source).filter(|_| needed) {
        None => Ok(()),
        Some(domain) => {
            let problem = Problem::new(format!("{domain} is not in domains.json"));
            config_error(problem.next(" — ", "run ").step(Step::Setup).and(" first"))
        }
    }
}

/// What setup says when the domain of this run is not in domains.json yet.
fn record_note(source: &Source) -> Option<String> {
    let store = source.place().ok()?.settings_path();
    let store = store.display();
    unconfigured(source).map(|domain| {
        format!("{domain} is not in {store} yet; setup adds it, and does not change the other domains there")
    })
}

/// What setup says when `domain` has no file yet: the file it creates, or the one a preview uses instead.
fn file_note(path: &Path, domain: &str) -> Option<String> {
    let (home, default) = (config::home_path(domain), config::default_path());
    if home == default || config::exists_or_link(&home) {
        return None;
    }
    let (domain, default) = (domain.to_ascii_lowercase(), default.display());
    Some(if path == home {
        format!("{domain} gets its own configuration file; {default} is not changed")
    } else {
        let home = home.display();
        format!("{domain} has no configuration file yet, so this preview uses {default}; cmail --domain {domain} setup creates {home} and asks for the inbox and token")
    })
}

/// Name the exported variables that go before a domain's file, or in the split layout before what is saved for
/// the domain: with several domains, one that is meant for another domain is easy to miss.
fn warn_exported(ui: &Ui, command: Option<&Command>, source: &Source) {
    let Ok(place) = source.place() else { return }; // the command reports it
    let split = matches!(place, Place::Split { .. });
    let overrides = match command {
        Some(Command::Setup(args)) => setup::overrides(source.domain.clone(), args),
        Some(Command::Domains { .. } | Command::Completion { .. } | Command::App { .. }) => return,
        Some(Command::Config {
            command:
                Some(
                    ConfigCommand::Init
                    | ConfigCommand::Set { .. }
                    | ConfigCommand::Migrate { .. }
                    | ConfigCommand::Path,
                ),
        }) => return,
        _ if !split && !config::exists_or_link(&source.path) => return,
        _ => source.overrides(),
    };
    let default_for =
        |domain: &String| source.path == config::default_path() && config::saved_for(&source.path, domain);
    if !split && !config::is_own_file(&source.path) && !source.domain.as_ref().is_some_and(default_for) {
        return;
    }
    if let Some((used, saved)) = replaced_domain(source, &place) {
        ui.warn(&format!(
            "DOMAIN is exported, so {used} is used instead of {saved}; unset it, or choose with --domain"
        ));
    }
    let names = config::exported(&source.path, &overrides);
    if names.is_empty() {
        return;
    }
    let (tokens, settings) = (place.path().to_path_buf(), place.settings_path());
    let mut files: Vec<String> = names
        .iter()
        .map(|name| if config::is_secret(name) { &tokens } else { &settings })
        .map(|p| p.display().to_string())
        .collect();
    files.sort();
    files.dedup();
    let (are, them) = if names.len() == 1 { ("is", "it") } else { ("are", "them") };
    let those = if files.len() == 1 { "that file" } else { "those files" };
    ui.warn(&format!(
        "{} {are} exported and used instead of the value in {}; unset {them} to use {those} alone",
        names.join(", "),
        files.join(" and ")
    ));
}

/// The exported `DOMAIN` of a run in the split layout, and the domain that it replaces: the one that the path is
/// for, or the default one.
fn replaced_domain(source: &Source, place: &Place) -> Option<(String, String)> {
    let Place::Split { env, domain: of_path } = place else { return None };
    let used = place.domain(None).filter(|domain| source.domain.is_none() && config::domain_valid(domain))?;
    let default = || config::store_beside(env).ok()??.default_domain().ok()?;
    let saved = of_path.clone().or_else(default)?;
    (used != saved).then_some((used, saved))
}

/// Name the settings that cmail ignores in a split `.env`, whatever the command does with the others.
fn warn_ignored(ui: &Ui, command: Option<&Command>, source: &Source) {
    let migrates = matches!(command, Some(Command::Config { command: Some(ConfigCommand::Migrate { .. }) }));
    if migrates || matches!(command, Some(Command::Completion { .. } | Command::App { .. })) {
        return;
    }
    let Ok(place) = source.place() else { return }; // the command reports it
    let names = config::ignored(&place);
    if !names.is_empty() {
        let is = if names.len() == 1 { "is" } else { "are" };
        ui.warn(&format!(
            "{} in {} {is} ignored: with domains.json beside it, that file is only for tokens",
            names.join(", "),
            place.path().display()
        ));
    }
}

/// Name the fields in domains.json that cmail does not use for the domain of this run: a misspelled one looks saved.
fn warn_unknown(ui: &Ui, source: &Source) {
    let Ok(place) = source.place() else { return }; // the command reports it
    if let (Some(domain), Ok(Some(store))) =
        (place.domain(source.domain.as_deref()), config::store_beside(place.path()))
    {
        warn_unknown_of(ui, &store, &domain);
    }
}

fn warn_unknown_of(ui: &Ui, store: &Store, domain: &str) {
    for field in store.unknown_fields(domain) {
        let domain = shown(&[domain]);
        ui.warn(&format!("domains.json: {field} of {domain} is not a setting this cmail knows, so it is ignored"));
    }
}

/// Name `cmail config migrate` once a command is done with the files of the old layout. Only for a person at a
/// terminal: cron mails what a job prints, and scripts read it.
fn mention_migration(ui: &Ui, command: Option<&Command>, path: &Path) {
    let default = config::default_path();
    let shown = !ui.options.json && !ui.options.quiet && term::fd_is_tty(2);
    let is_managed = path == default || config::is_own_file(path);
    let unrelated = matches!(
        command,
        Some(
            Command::Completion { .. }
                | Command::App { .. }
                | Command::Config { command: Some(ConfigCommand::Migrate { .. }) }
        )
    );
    if shown && is_managed && !unrelated && cmail::migrate::is_due(&default) {
        ui.note(
            "cmail can keep all domains in one file now, with one token; to see how: cmail config migrate --dry-run",
        );
    }
}

/// Run the command. `domain` is why it has no domain although it needs one, from [`select`].
pub fn dispatch(ctx: &Context<'_>, ui: &Ui, invocation: &Invocation, path: Source, domain: Result<()>) -> Result<()> {
    let file = path.path.clone();
    run(ctx, ui, invocation, path, domain)?;
    mention_migration(ui, invocation.cli.command.as_ref(), &file);
    Ok(())
}

fn run(ctx: &Context<'_>, ui: &Ui, invocation: &Invocation, path: Source, domain: Result<()>) -> Result<()> {
    let command = invocation.cli.command.as_ref();
    let option = invocation.cli.global.config.as_deref();
    let chosen = config::is_chosen(option);
    let wrong = refuse_wrong_domain(command, invocation.cli.global.domain.as_deref());
    let mut domain = wrong.and(domain).and_then(|()| refuse_removed(ui, command, &path, option));
    if let (Ok(()), Some(command)) = (&domain, command) {
        require_file(ui, command, &path, chosen)?;
    }
    warn_exported(ui, command, &path);
    warn_ignored(ui, command, &path);
    domain = domain.and_then(|()| require_record(command, &path));
    // These two show the reason among their checks.
    if !matches!(command, Some(Command::Doctor { .. } | Command::Config { command: Some(ConfigCommand::Check) })) {
        std::mem::replace(&mut domain, Ok(()))?;
    }
    let Some(command) = command else { return status::default_list(ctx, ui, path) };
    match command {
        Command::Setup(args) => {
            let file_note = path.domain.as_deref().filter(|_| !chosen).and_then(|domain| file_note(&path.path, domain));
            let file_note = file_note.or_else(|| record_note(&path));
            setup::setup(ctx, ui, path, invocation.cli.global.config.is_some(), file_note, args)
        }
        Command::Status => status::status(ctx, ui, path),
        Command::List => status::list(ctx, ui, path),
        Command::Forward(args) => forward::forward(ctx, path, args, &ui.options.program),
        Command::Doctor { offline } => {
            doctor::doctor(ctx, ui, path, domain, invocation.cli.global.config.as_deref(), *offline)
        }
        Command::SendAs => setup::send_as(path).and_then(|guide| setup::guide(ctx, ui, guide)),
        Command::Sending { command: Some(SendingCommand::Enable(args)) } => sending::enable(ctx, ui, path, args),
        Command::Sending { command: None } => Ok(()),
        Command::Notify(args) => notify::notify(ctx, ui, path, args),
        Command::Config { command: Some(ConfigCommand::Migrate { dry_run, yes }) } => {
            config_cmd::migrate(ctx, ui, &path.path, *dry_run, *yes)
        }
        Command::Config { command: Some(sub) } => {
            if matches!(sub, ConfigCommand::Show | ConfigCommand::Check) {
                warn_unknown(ui, &path);
            }
            config_cmd::run(ui, sub, path, domain, invocation.cli.global.config.as_deref())
        }
        Command::Config { command: None } => Ok(()),
        Command::Domains { command: Some(sub) } => domains::run(ctx, ui, sub, &path.path),
        Command::Domains { command: None } => Ok(()),
        Command::App { install_launcher } => {
            if *install_launcher {
                app::install_launcher()
            } else {
                app::launch(invocation.cli.global.config.as_deref(), invocation.cli.global.domain.as_deref())
            }
        }
        Command::Completion { shell } => {
            completion(*shell);
            Ok(())
        }
    }
}

/// Completion scripts are generated from the command tree, so they never drift.
fn completion(shell: Shell) {
    use std::io::Write;
    let _ = std::io::stdout().write_all(&completion_script(shell));
}

fn completion_script(shell: Shell) -> Vec<u8> {
    use clap_complete::{generate, shells};
    let mut command = cli::command(&crate::style::Mode::plain());
    let mut out = Vec::new();
    match shell {
        Shell::Bash => generate(shells::Bash, &mut command, "cmail", &mut out),
        Shell::Zsh => generate(shells::Zsh, &mut command, "cmail", &mut out),
        Shell::Fish => {
            generate(shells::Fish, &mut command, "cmail", &mut out);
            out.extend_from_slice(fish_config_keys().as_bytes());
        }
    }
    out
}

/// clap_complete's fish generator omits positional values, so offer the
/// `config set` KEY names until one has been given.
fn fish_config_keys() -> String {
    let keys = config::KEYS.join(" ");
    format!(
        "complete -c cmail -n \"__fish_cmail_using_subcommand config; and __fish_seen_subcommand_from set; \
         and not __fish_seen_subcommand_from {keys}\" -f -a \"{keys}\" -d 'Setting to update'\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fish_completion_offers_config_set_keys_only_before_a_key() {
        let script = String::from_utf8(completion_script(Shell::Fish)).unwrap();
        let line = script
            .lines()
            .find(|line| line.contains("__fish_seen_subcommand_from set; and not"))
            .expect("config set KEY completion line");
        let keys = config::KEYS.join(" ");
        assert!(line.contains(&format!("not __fish_seen_subcommand_from {keys}\"")), "{line}");
        assert!(line.ends_with(&format!("-f -a \"{keys}\" -d 'Setting to update'")), "{line}");
    }
}
