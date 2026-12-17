//! `cmail setup` and `cmail send-as` at a terminal; the commands themselves are [`cmail::setup`]
//! and [`cmail::send_as`]. How results look and what to do after a stop are worded here.

use crate::cli::SetupArgs;
use crate::config::{Config, Overrides, Source};
use crate::context::{Context, Nameservers, Trail};
use crate::error::{config_error, die, usage, Error, Result};
use crate::output::{self, checks_json, checks_text, envelope};
use crate::style::{boxed, clean, span, table, Role};
use crate::term;
use crate::ui::Ui;
use cmail::send_as::SendAs;
use cmail::setup::{Plan, Setup, Stopped};
use serde_json::json;
use std::sync::Arc;

/// Printed once when setup stops early, including interrupts. Never holds
/// failed commands or values: they may contain credentials.
fn recovery(trail: &Trail) -> String {
    let step = trail.step();
    let next = if step.starts_with("Dependencies") {
        "Next: install the missing tool using your OS package manager; check network/sudo access and PATH.".to_string()
    } else if step.starts_with("Configuration") {
        "Next: set DOMAIN, DEST_EMAIL and ADDRESSES with cmail config set (a bare domain such as example.com; local parts only, e.g. hello,contact). Keep the config private.".into()
    } else if step.starts_with("GoDaddy authentication") {
        let env = std::env::var("GDDY_ENV").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "prod".into());
        format!("Next: run gddy auth login --env {env} and complete browser consent; replace an expired GDDY_PAT in your config if using a PAT.")
    } else if step.starts_with("Choose domain") {
        "Next: check the domain is in the correct GoDaddy account/environment. Check orders before retrying a purchase; set DOMAIN in your config once owned.".into()
    } else if step.starts_with("Cloudflare API token") {
        "Next: open https://dash.cloudflare.com/profile/api-tokens. Replace an invalid/expired CLOUDFLARE_API_TOKEN in your config; for network/service errors, fix connectivity before changing the token.".into()
    } else if step.starts_with("Cloudflare zone:") {
        "Next: check token Account Resources and Zone Resources at https://dash.cloudflare.com/profile/api-tokens. For account discovery problems, set CF_ACCOUNT_ID from the dashboard in your config; this does not grant permissions.".into()
    } else if step.starts_with("Registrar nameservers") {
        "Next: at your domain registrar, replace ALL nameservers with the Cloudflare-assigned ones (Cloudflare > domain > Overview). Copy needed DNS records into Cloudflare and turn off DNSSEC first.".into()
    } else if step.starts_with("GoDaddy: point") {
        "Next: open GoDaddy > domain > DNS > Nameservers and compare with Cloudflare > domain > Overview. If an update failed, verify its outcome before retrying.".into()
    } else if step.starts_with("Waiting for zone activation") {
        "Next: compare the nameservers at your domain registrar with those on Cloudflare Overview. Wait for propagation (up to 24–48 hours); an API/auth failure is not propagation.".into()
    } else if step.starts_with("Enable Cloudflare Email Routing") {
        "Next: open Cloudflare > domain > Email > Email Routing. Check token Zone Settings:Edit and DNS conflicts; do not remove existing mail-provider records blindly.".into()
    } else if step.starts_with("Destination address:") {
        "Next: check the destination Inbox/Spam and click Cloudflare's verification link. Resend missing/expired links from Email Routing > Destination addresses; token needs Account > Email Routing Addresses > Edit.".into()
    } else if step.starts_with("Forwarding addresses") {
        "Next: open Cloudflare > domain > Email > Email Routing > Routing rules. Check enabled rules point to DEST_EMAIL and token has Zone > Email Routing Rules > Edit. Earlier rules may already exist.".into()
    } else {
        "Next: check the error above, configuration file permissions and required tools.".into()
    };
    let dns = match trail.nameservers() {
        Nameservers::Update => "Nameserver step was reached; delegation may already have changed. No rollback was attempted.",
        Nameservers::Manual => "cmail never changes nameservers in manual registrar mode; only changes you made at your registrar apply. No rollback was attempted.",
        Nameservers::NotReached => "This run has not attempted a nameserver update. Earlier resources/configuration may have been saved.",
    };
    format!(
        "\nSetup stopped at: {step}\n    {next}\n    {dns}\n    After fixing the cause, rerun cmail setup. Use cmail status to inspect saved Cloudflare state; never share your config or tokens.\nElapsed time: {}\n",
        output::elapsed(trail.elapsed_seconds())
    )
}

/// The recovery guide of this run. Its commands need --config for a domain's own file.
fn stopped(trail: &Trail, ui: &Ui) -> String {
    let guide = recovery(trail);
    match ui.options.program.as_str() {
        "cmail" => guide,
        program => {
            format!("{guide}This domain has its own configuration file. In the commands above, use: {program}\n")
        }
    }
}

/// `file_note` says which file a domain without one gets; it prints once nothing refuses the run.
pub fn setup(ctx: &Context<'_>, ui: &Ui, source: Source, file_note: Option<String>, args: &SetupArgs) -> Result<()> {
    ctx.step_silently("Configuration file");
    let trail = Arc::clone(ctx.trail());
    ui.on_interrupt(Some(Box::new(move |ui| ui.always(&stopped(&trail, ui)))));
    let result = run(ctx, ui, source, file_note, args);
    ui.on_interrupt(None);
    match result {
        Ok(()) => Ok(()),
        Err(error @ Error::Usage(_)) => Err(error),
        Err(error) => {
            let code = ui.report(&error);
            ctx.text(&stopped(ctx.trail(), ui));
            Err(Error::Exit(if matches!(code, 2 | 3 | 130 | 143) { code } else { 1 }))
        }
    }
}

/// What the options of this run replace in the configuration.
pub fn overrides(domain: Option<String>, args: &SetupArgs) -> Overrides {
    Overrides {
        domain,
        destination: args.destination.clone(),
        addresses: args.addresses.clone(),
        registrar: args.registrar.map(|r| r.as_str().to_string()),
    }
}

/// The configuration cannot be read: say why, then what to correct.
fn unreadable(ctx: &Context<'_>, ui: &Ui, error: &Error, advice: &str) -> Result<()> {
    ui.report(error);
    ctx.text(advice);
    Err(Error::Exit(3))
}

fn run(ctx: &Context<'_>, ui: &Ui, source: Source, file_note: Option<String>, args: &SetupArgs) -> Result<()> {
    let setup = match Setup::load(source.path, overrides(source.domain, args)) {
        Ok(setup) => setup,
        Err(error) => {
            let advice = "cmail: could not load config; correct the selected private configuration.\n";
            return unreadable(ctx, ui, &error, advice);
        }
    };
    if args.dry_run || setup.dry_run() {
        file_note.iter().for_each(|text| ui.log(text));
        print_plan(ctx, ui, &setup.plan(ctx)?);
        return Ok(());
    }
    if ui.options.json {
        return usage("JSON setup output requires --dry-run");
    }
    if !term::stdin_is_tty() {
        return usage("setup requires terminal input; run it interactively, or use setup --dry-run in scripts");
    }
    let config = setup.config();
    if config.registrar() == "godaddy" && ui.options.no_browser && config.get("GDDY_PAT").is_empty() {
        return config_error("--no-browser setup requires an existing GDDY_PAT to prevent automatic GoDaddy OAuth");
    }
    file_note.iter().for_each(|text| ui.log(text));
    let config = match setup.run_in(ctx) {
        Ok(config) => config,
        Err(Stopped::Failed(error)) => return Err(error),
        Err(Stopped::Unreadable(error)) => {
            let advice = "cmail: could not load config; use literal NAME=value assignments and valid shell assignment syntax, without sharing secrets; re-run cmail setup.\n";
            return unreadable(ctx, ui, &error, advice);
        }
    };
    Screen { ctx, ui }.summary(&config);
    Ok(())
}

/// Where the closing summary goes.
struct Screen<'a> {
    ctx: &'a Context<'a>,
    ui: &'a Ui,
}

impl Screen<'_> {
    fn summary(&self, config: &Config) {
        let (domain, dest) = (config.get("DOMAIN"), config.get("DEST_EMAIL"));
        let addresses = config.addresses();
        let first = addresses.first().cloned().unwrap_or_default();
        let elapsed = output::elapsed(self.ctx.trail().elapsed_seconds());
        let mode = self.ui.options.out;
        if mode.styled {
            let rows: Vec<_> = addresses
                .iter()
                .map(|a| {
                    vec![
                        vec![span(Role::Text, clean(&format!("{a}@{domain}"), false))],
                        vec![span(Role::Dim, mode.g().arrow)],
                        vec![span(Role::Text, clean(dest, false))],
                    ]
                })
                .collect();
            print!(
                "\n{}",
                boxed(&mode, "Receiving is set up", Some(&format!("Elapsed time: {elapsed}")), &[table(&rows)])
            );
        } else {
            let mut text = String::from("\nReceiving is set up\n");
            for a in &addresses {
                text.push_str(&format!("  {a}@{domain} -> {dest}\n"));
            }
            text.push_str(&format!("\nElapsed time: {elapsed}\n"));
            print!("{text}");
        }
        println!(
        "Test it: from a DIFFERENT mailbox (not {dest}), send to {first}@{domain} and check delivery (including Spam)."
    );
        let cmail = &self.ui.options.program;
        println!("Delivery is not verified automatically. Sending is optional: {cmail} send-as");
    }
}

fn print_plan(ctx: &Context<'_>, ui: &Ui, plan: &Plan) {
    let Plan { domain, destination, registrar, actions } = plan;
    let seconds = ctx.trail().elapsed_seconds();
    if ui.options.json {
        let blockers: Vec<&str> = actions.iter().filter(|a| a.state == "blocked").map(|a| a.message.as_str()).collect();
        let data = json!({"dry_run": true, "domain": domain, "destination": destination, "registrar": registrar,
                          "actions": checks_json(actions), "blockers": blockers, "elapsed_seconds": seconds});
        ui.print(&envelope("setup", data));
    } else {
        let mode = ui.options.out;
        let title = format!("Read-only setup plan for {domain} (registrar: {registrar})");
        if mode.styled {
            ui.print(&checks_text(&mode, &title, actions, Some(format!("Elapsed time: {}", output::elapsed(seconds)))));
        } else {
            ui.print(&checks_text(&mode, &title, actions, None));
            ctx.text(&format!("Elapsed time: {}\n", output::elapsed(seconds)));
        }
    }
}

pub fn send_as(source: Source) -> Result<SendAs> {
    SendAs::load(source)
}

/// Follow the guide that [`send_as`] loaded.
pub fn guide(ctx: &Context<'_>, ui: &Ui, send_as: &SendAs) -> Result<()> {
    if !term::stdin_is_tty() {
        return usage("send-as requires terminal input; run it interactively to follow the manual guide");
    }
    if !send_as.run_in(ctx) {
        let cmail = &ui.options.program;
        return die(format!("Gmail guide paused without input — finish the manual steps in Gmail settings, then run {cmail} send-as in an interactive terminal to resume; confirmation and mailbox tests are not automatically verified"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::Probe;
    use crate::support::Fixture;
    use cmail::cloudflare::Cf;
    use cmail::setup::{destination_ensure, wait_active};

    const CONFIG: &str = "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nCLOUDFLARE_API_TOKEN=synthetic-token\n";

    /// A pending zone, and a destination nobody has verified yet.
    fn pending() -> (Fixture, Config, Cf) {
        let fixture = Fixture::new(CONFIG);
        fixture.route("GET /zones/z", json!({"status": "pending", "account": {"id": "acc"}}));
        fixture.route(
            "GET /accounts/acc/email/routing/addresses?per_page=50&page=1",
            json!([{"email": "owner@example.net", "verified": null}]),
        );
        let config = Config::load(fixture.config_path(), &Overrides::default()).unwrap();
        let cf = Cf::new(&config).unwrap();
        (fixture, config, cf)
    }

    #[test]
    fn a_stopped_activation_wait_checks_nothing_more() {
        let (fixture, _, cf) = pending();
        let prompts = Probe::new([], 1, &|| ());
        let ctx = Context::new(&prompts);
        let result = wait_active(&ctx, &cf, "z", &[]);
        assert!(matches!(result, Err(Error::Cancelled(_))), "{result:?}");
        // One check before each of the two waits, none after the second one was stopped.
        assert_eq!(fixture.requests(), 2);
        assert!(recovery(ctx.trail()).starts_with("\nSetup stopped at: Waiting for zone activation"));
    }

    #[test]
    fn a_stopped_verification_wait_checks_nothing_more() {
        let (fixture, config, cf) = pending();
        let prompts = Probe::new([], 1, &|| ());
        let result = destination_ensure(&Context::new(&prompts), &config, &cf, "z");
        assert!(matches!(result, Err(Error::Cancelled(_))), "{result:?}");
        // The zone, the first look at the destination, and one recheck after the first wait.
        assert_eq!(fixture.requests(), 3);
        assert_eq!(fixture.writes(), []);
    }

    #[test]
    fn recovery_describes_its_own_run() {
        let prompts = Probe::new([], 0, &|| ());
        let (manual, godaddy) = (Context::new(&prompts), Context::new(&prompts));
        manual.step_silently("Registrar nameservers: example.com");
        manual.reached_nameservers(Nameservers::Manual);
        godaddy.step_silently("GoDaddy: point example.org nameservers at Cloudflare");
        godaddy.reached_nameservers(Nameservers::Update);
        // Read on another thread, as an interrupt does.
        let read = |trail: Arc<Trail>| std::thread::spawn(move || recovery(&trail)).join().unwrap();
        let (manual, godaddy) = (read(Arc::clone(manual.trail())), read(Arc::clone(godaddy.trail())));
        assert!(manual.contains("stopped at: Registrar nameservers: example.com\n"), "{manual}");
        assert!(manual.contains("cmail never changes nameservers in manual registrar mode"), "{manual}");
        assert!(godaddy.contains("stopped at: GoDaddy: point example.org"), "{godaddy}");
        assert!(godaddy.contains("delegation may already have changed"), "{godaddy}");
    }
}
