//! One module per command; `dispatch` routes the parsed invocation.

mod config_cmd;
mod doctor;
mod domains;
mod forward;
mod notify;
mod sending;
mod setup;
mod status;

use crate::cli::{self, Command, Invocation, SendingCommand, Shell};
use crate::config;
use crate::context::Context;
use crate::error::Result;
use crate::ui::Ui;
use std::path::PathBuf;

/// The configuration file of this run, and how messages name this program. They repeat --config for
/// a domain's own file, because the same command without it would use the default file; a file the
/// user chose is repeated only by forward.
pub fn select(cli: &cli::Cli) -> (PathBuf, String) {
    if let Some(Command::Domains { .. }) = &cli.command {
        return (config::default_path(), "cmail".into()); // it manages the files there, whatever file is chosen
    }
    let chosen = cli.global.config.as_deref();
    let with = |path: &str| format!("cmail --config {}", cmail::forward::quoted(path));
    let domain = match &cli.command {
        Some(Command::Setup(args)) => args.domain.as_deref(),
        Some(Command::List { domain }) => domain.as_deref(),
        Some(Command::Forward(args)) => args.domain.as_deref(),
        _ => None,
    };
    if let Some(own) = domain.and_then(|domain| config::resolve_domain(chosen, domain)) {
        let program = with(&own.display().to_string());
        return (own, program);
    }
    let program = match (&cli.command, chosen) {
        (Some(Command::Forward(_)), Some(path)) => with(path),
        _ => "cmail".into(),
    };
    (config::resolve_path(chosen), program)
}

pub fn dispatch(ctx: &Context<'_>, ui: &Ui, invocation: &Invocation, path: PathBuf) -> Result<()> {
    let Some(command) = &invocation.cli.command else { return status::default_list(ctx, ui, path) };
    match command {
        Command::Setup(args) => setup::setup(ctx, ui, path, args),
        Command::Status => status::status(ctx, ui, path),
        Command::List { domain } => status::list(ctx, ui, path, domain.clone()),
        Command::Forward(args) => forward::forward(ctx, path, args, &ui.options.program),
        Command::Doctor { offline } => doctor::doctor(ctx, ui, path, *offline),
        Command::SendAs => setup::send_as(path).and_then(|guide| setup::guide(ctx, &guide)),
        Command::Sending { command: Some(SendingCommand::Enable(args)) } => sending::enable(ctx, ui, path, args),
        Command::Sending { command: None } => Ok(()),
        Command::Notify(args) => notify::notify(ctx, ui, path, args),
        Command::Config { command: Some(sub) } => config_cmd::run(ui, sub, path),
        Command::Config { command: None } => Ok(()),
        Command::Domains { command: Some(sub) } => domains::run(ctx, ui, sub, &path),
        Command::Domains { command: None } => Ok(()),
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
