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
use crate::ui::Ui;
use cmail::program::{can_be_for_another, Program};
use std::path::{Path, PathBuf};

/// The configuration file and domain of this run, and how messages name this program, so that a command
/// they suggest is for the same file and domain. In the split layout they name the domain with --domain. For
/// single files they name the file with --config, unless the command finds it without, and the domain only
/// if the file is not for it.
pub fn select(cli: &cli::Cli) -> (Source, Program) {
    let Global { config: chosen, domain, .. } = &cli.global;
    if let Some(Command::Domains { .. }) = &cli.command {
        return (config::default_path().into(), "cmail".into()); // it manages the files there, whatever file is chosen
    }
    let chosen = chosen.as_deref();
    let path = match domain {
        Some(domain) if !config::is_chosen(chosen) => domain_file(cli.command.as_ref(), domain),
        _ => config::resolve_path(chosen),
    };
    let source = Source { path, domain: domain.clone() };
    if let Ok(place @ Place::Split { .. }) = source.place() {
        // Without a valid domain, `DOMAIN` is for the user to fill in.
        let domain = split_domain(cli.command.as_ref(), &source, &place).unwrap_or_else(|| "DOMAIN".into());
        let name = format!("{} --domain {domain}", split_name(chosen, Some(&domain), &place));
        return (source, Program::for_split(name, place.path().into()));
    }
    let program = single_file(cli.command.as_ref(), chosen, &source);
    (source, program)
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

/// Refuse a command that needs the settings of a domain that has no file.
fn require_file(ui: &Ui, command: &Command, source: &Source, chosen: bool) -> Result<()> {
    let needed = matches!(
        command,
        Command::SendAs
            | Command::Sending { .. }
            | Command::Notify(_)
            | Command::Config { command: Some(ConfigCommand::Show | ConfigCommand::Check | ConfigCommand::Set { .. }) }
    );
    match (&source.domain, source.place()) {
        (Some(domain), Ok(Place::File(path)))
            if needed && config::is_own_file(&path) && !config::exists_or_link(&path) =>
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

/// Name the exported variables that go before a domain's file: with several domains, one that is meant
/// for another domain is easy to miss.
fn warn_exported(ui: &Ui, command: Option<&Command>, source: &Source) {
    let overrides = match command {
        Some(Command::Setup(args)) => setup::overrides(source.domain.clone(), args),
        Some(Command::Domains { .. } | Command::Completion { .. } | Command::App { .. }) => return,
        Some(Command::Config {
            command: Some(ConfigCommand::Init | ConfigCommand::Set { .. } | ConfigCommand::Path),
        }) => return,
        _ if !config::exists_or_link(&source.path) => return,
        _ => source.overrides(),
    };
    let default_for =
        |domain: &String| source.path == config::default_path() && config::saved_for(&source.path, domain);
    if !config::is_own_file(&source.path) && !source.domain.as_ref().is_some_and(default_for) {
        return;
    }
    let names = config::exported(&source.path, &overrides);
    if !names.is_empty() {
        let (are, them) = if names.len() == 1 { ("is", "it") } else { ("are", "them") };
        ui.warn(&format!(
            "{} {are} exported and used instead of the value in {}; unset {them} to use that file alone",
            names.join(", "),
            source.path.display()
        ));
    }
}

/// Name the settings that cmail ignores in a split `.env`, whatever the command does with the others.
fn warn_ignored(ui: &Ui, command: Option<&Command>, source: &Source) {
    if matches!(command, Some(Command::Completion { .. } | Command::App { .. })) {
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

pub fn dispatch(ctx: &Context<'_>, ui: &Ui, invocation: &Invocation, path: Source) -> Result<()> {
    let command = invocation.cli.command.as_ref();
    let chosen = config::is_chosen(invocation.cli.global.config.as_deref());
    command.map_or(Ok(()), |command| require_file(ui, command, &path, chosen))?;
    warn_exported(ui, command, &path);
    warn_ignored(ui, command, &path);
    let Some(command) = command else { return status::default_list(ctx, ui, path) };
    match command {
        Command::Setup(args) => {
            let file_note = path.domain.as_deref().filter(|_| !chosen).and_then(|domain| file_note(&path.path, domain));
            setup::setup(ctx, ui, path, invocation.cli.global.config.is_some(), file_note, args)
        }
        Command::Status => status::status(ctx, ui, path),
        Command::List => status::list(ctx, ui, path),
        Command::Forward(args) => forward::forward(ctx, path, args, &ui.options.program),
        Command::Doctor { offline } => doctor::doctor(ctx, ui, path, invocation.cli.global.config.as_deref(), *offline),
        Command::SendAs => setup::send_as(path).and_then(|guide| setup::guide(ctx, ui, guide)),
        Command::Sending { command: Some(SendingCommand::Enable(args)) } => sending::enable(ctx, ui, path, args),
        Command::Sending { command: None } => Ok(()),
        Command::Notify(args) => notify::notify(ctx, ui, path, args),
        Command::Config { command: Some(sub) } => config_cmd::run(ui, sub, path),
        Command::Config { command: None } => Ok(()),
        Command::Domains { command: Some(sub) } => domains::run(ctx, ui, sub, &path.path),
        Command::Domains { command: None } => Ok(()),
        Command::App { install_launcher } => {
            if *install_launcher {
                app::install_launcher()
            } else {
                app::launch(invocation.cli.global.config.as_deref())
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
