//! cmail — free custom-domain email with Cloudflare Email Routing.

mod cli;
mod commands;
mod term;
mod terminal;
mod ui;
mod wording;

#[cfg(test)]
#[path = "../tests/support/probe.rs"]
mod probe;
#[cfg(test)]
#[allow(dead_code)] // the unit tests need only part of it
#[path = "../tests/support/mod.rs"]
mod support;

// Modules here reach the shared core as `crate::config`, `crate::context` and so on.
use cmail::{cloudflare, config, context, error, find_in_path, output, style};
use std::sync::Arc;

fn env_value(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

fn run() -> i32 {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    // --no-color must be known before help is rendered; clap validates it later.
    let no_color = args.iter().skip(1).take_while(|a| *a != "--").any(|a| a == "--no-color");
    let env = style::Env { get: env_value };
    let err_mode = style::Mode::detect(&env, term::fd_is_tty(2), false, no_color, term::fd_columns(2));
    let help_mode = style::Mode::detect(&env, term::fd_is_tty(1), false, no_color, term::fd_columns(1));
    let invocation = match cli::parse(args, &help_mode) {
        cli::Parsed::Run(invocation) => invocation,
        cli::Parsed::Done(code, error) => {
            if let Some((message, command)) = error {
                let options = ui::Options {
                    json: false,
                    verbose: false,
                    quiet: false,
                    no_browser: false,
                    command,
                    program: "cmail".into(),
                    err: err_mode,
                    out: style::Mode::plain(),
                };
                return ui::Ui::new(options).report(&error::Error::Usage(message.into()));
            }
            return code;
        }
    };
    let commands::Selected { source, program, domain } = commands::select(&invocation.cli);
    let ui = Arc::new(ui::Ui::new(ui::Options {
        json: invocation.json,
        verbose: invocation.verbose,
        quiet: invocation.quiet,
        no_browser: invocation.cli.global.no_browser,
        command: invocation.command_path.clone(),
        program,
        err: err_mode,
        out: style::Mode::detect(&env, term::fd_is_tty(1), invocation.json, no_color, term::fd_columns(1)),
    }));
    term::install_signal_handlers(Arc::clone(&ui));
    let mut ctx = context::Context::new(&*ui);
    ui.follow(ctx.trail());
    ctx.timeout = invocation.timeout;
    ctx.timeout_option = Some("--timeout");
    match &invocation.cli.command {
        Some(cli::Command::Setup(setup)) => ctx.wait_timeout = setup.wait_timeout,
        Some(cli::Command::Sending { command: Some(cli::SendingCommand::Enable(args)) }) => {
            ctx.wait_timeout = args.wait_timeout
        }
        _ => {}
    }
    match commands::dispatch(&ctx, &ui, &invocation, source, domain) {
        Ok(()) => 0,
        Err(error) => ui.report(&error),
    }
}

fn main() {
    let code = run();
    term::leave_to_signal();
    use std::io::Write;
    let _ = std::io::stdout().flush();
    std::process::exit(code);
}
