//! `cmail setup` and `cmail send-as` at a terminal; the commands themselves are [`cmail::setup`]
//! and [`cmail::send_as`]. How results look and what to do after a stop are worded here.

use super::config_cmd::at_default;
use crate::cli::SetupArgs;
use crate::config::{self, Config, Overrides, Place, Source};
use crate::context::{Context, Trail};
use crate::error::{config_error, die, usage, Error, Input, Problem, Result};
use crate::output::{self, checks_json, checks_text, envelope};
use crate::style::{boxed, clean, span, table, Role};
use crate::term;
use crate::ui::Ui;
use cmail::domains;
use cmail::program::Program;
use cmail::send_as::{SendAs, NOTICE};
use cmail::setup::{self, Plan, Recovery, Setup, Stopped, ZONE_CHOICES};
use serde_json::json;
use std::sync::Arc;

/// Printed once when setup stops early, including interrupts. Never holds
/// failed commands or values: they may contain credentials.
fn recovery(trail: &Trail) -> String {
    recovery_text(trail, setup::recovery(trail), "cmail")
}

/// [`recovery`] for a run whose commands name its file or domain. In the split layout no command changes
/// DOMAIN, none can save a setting in a file that is still to be created, and none should change DOMAIN in a
/// file that may be for another domain. On a fresh start a setting would go to `.env`, which then has a domain.
fn named_recovery(trail: &Trail, cmail: &Program, split: bool) -> String {
    let mut found = setup::recovery(trail);
    if found.step.starts_with("Configuration")
        && (split || cmail.is_doubtful() || cmail.missing_file("DEST_EMAIL").is_some())
    {
        found.next = format!("Next: give the inbox and addresses with {cmail} setup --destination EMAIL --addresses LIST (local parts only, e.g. hello,contact), and correct what the error above names.");
    }
    found.next = found.next.replace("cmail config set", &format!("{} config set", cmail.for_set("DEST_EMAIL")));
    recovery_text(trail, found, &cmail.to_string())
}

fn recovery_text(trail: &Trail, Recovery { step, next, dns }: Recovery, cmail: &str) -> String {
    format!(
        "\nSetup stopped at: {step}\n    {next}\n    {dns}\n    After fixing the cause, rerun {cmail} setup. Use {cmail} status to inspect saved Cloudflare state; never share your config or tokens.\nElapsed time: {}\n",
        output::elapsed(trail.elapsed_seconds())
    )
}

/// The recovery guide of this run, where `layout` says what its commands are for.
fn stopped(trail: &Trail, ui: &Ui, layout: Layout) -> String {
    let program = &ui.options.program;
    let split = matches!(layout, Layout::Split | Layout::Fresh);
    if !split && program.is_bare() && program.missing_file("DEST_EMAIL").is_none() {
        return recovery(trail);
    }
    let guide = named_recovery(trail, program, split);
    match layout {
        Layout::Own => {
            format!("{guide}This domain has its own configuration file. In the commands above, use: {program}\n")
        }
        Layout::Split | Layout::Fresh | Layout::File => guide,
    }
}

/// Where the settings of a setup run are.
#[derive(Clone, Copy, PartialEq)]
enum Layout {
    Split,
    /// Nowhere yet: the first domain creates the split layout.
    Fresh,
    /// The own file of the domain that was given.
    Own,
    /// The default file or a chosen one.
    File,
}

impl Layout {
    fn of(source: &Source, chosen: bool) -> Layout {
        match source.place() {
            Ok(Place::Split { .. }) => Layout::Split,
            _ if at_default(source, chosen) && domains::is_fresh(&source.path) => Layout::Fresh,
            _ if !chosen && source.domain.is_some() && config::is_own_file(&source.path) => Layout::Own,
            _ => Layout::File,
        }
    }
}

/// `file_note` says which file a domain without one gets; it prints once nothing refuses the run.
/// `chosen` is whether --config gave the file.
pub fn setup(
    ctx: &Context<'_>,
    ui: &Ui,
    source: Source,
    chosen: bool,
    file_note: Option<String>,
    args: &SetupArgs,
) -> Result<()> {
    check_options(source.domain.as_deref(), args)?;
    ctx.step_silently("Configuration file");
    let trail = Arc::clone(ctx.trail());
    // The run can create the files, so look when it stops.
    let layout = {
        let source = source.clone();
        move || Layout::of(&source, chosen)
    };
    let at_stop = layout.clone();
    ui.on_interrupt(Some(Box::new(move |ui| ui.always(&stopped(&trail, ui, at_stop())))));
    let result = run(ctx, ui, source, chosen, file_note, args);
    ui.on_interrupt(None);
    match result {
        Ok(()) => Ok(()),
        Err(error @ Error::Usage(_)) => Err(error),
        Err(error) => {
            let code = ui.report(&error);
            ctx.text(&stopped(ctx.trail(), ui, layout()));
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
        token: None,
        godaddy_env: None,
        godaddy_pat: None,
    }
}

/// Refuse a value that the configuration cannot hold by the name of its option: the configuration is not wrong.
fn check_options(domain: Option<&str>, args: &SetupArgs) -> Result<()> {
    let wrong = |key: &str, value: Option<&str>| value.is_some_and(|value| !config::field_valid(key, value));
    if wrong("DOMAIN", domain) {
        return usage(Problem::with(Input::Domain, "must be a domain name such as example.com"));
    }
    if wrong("DEST_EMAIL", args.destination.as_deref()) {
        return usage(Problem::with(
            Input::Destination,
            "must be an email address such as you@example.net, with only letters, digits and . _ + - before the @",
        ));
    }
    match args.addresses.as_deref().filter(|list| wrong("ADDRESSES", Some(list))) {
        Some(list) => usage(format!("--addresses {}", addresses_problem(list))),
        None => Ok(()),
    }
}

/// The rule that a list of addresses breaks, for a sentence that begins with the name of the list.
fn addresses_problem(list: &str) -> String {
    let items: Vec<&str> = list.split(',').map(|item| item.trim_matches(' ')).collect();
    if items.contains(&"") {
        return "must be local parts separated by single commas, such as hello,contact".into();
    }
    if let Some(item) = items.iter().find(|item| !config::local_valid(item)) {
        return format!("has \"{item}\", which is not a local part such as hello (cmail adds @DOMAIN): use up to 64 letters, digits and . _ + -, begin with a letter or digit, and put a dot only between other characters");
    }
    let twice = items.iter().enumerate().find(|(at, item)| items[..*at].contains(item));
    format!("has \"{}\" more than once", twice.map_or("an address", |(_, item)| item))
}

/// The configuration cannot be read: say why, then what to correct.
fn unreadable(ctx: &Context<'_>, ui: &Ui, error: &Error, advice: &str) -> Result<()> {
    ui.report(error);
    ctx.text(advice);
    Err(Error::Exit(3))
}

fn run(
    ctx: &Context<'_>,
    ui: &Ui,
    source: Source,
    chosen: bool,
    file_note: Option<String>,
    args: &SetupArgs,
) -> Result<()> {
    let cmail = &ui.options.program;
    let at_default = at_default(&source, chosen);
    let layout = Layout::of(&source, chosen);
    let setup = match Setup::load(source.path, overrides(source.domain, args)) {
        Ok(setup) => setup.with_cmail(cmail).at_default(at_default),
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
        if matches!(layout, Layout::Split | Layout::Fresh) {
            return usage(format!("setup requires terminal input; nothing was created. When the token cannot see the domain, setup asks whether to {ZONE_CHOICES}. Run it interactively, or use setup --dry-run in scripts to look first"));
        }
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
            let advice = format!("cmail: could not load config; use literal NAME=value assignments and valid shell assignment syntax, without sharing secrets; re-run {cmail} setup.\n");
            return unreadable(ctx, ui, &error, &advice);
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
        self.ui.result(&format!(
            "Test it: from a DIFFERENT mailbox (not {dest}), send to {first}@{domain} and check delivery (including Spam)."
        ));
        let cmail = &self.ui.options.program;
        self.ui.result(&format!("Delivery is not verified automatically. Sending is optional: {cmail} send-as"));
    }
}

fn print_plan(ctx: &Context<'_>, ui: &Ui, plan: &Plan) {
    let Plan { domain, destination, registrar, actions } = plan;
    let seconds = ctx.trail().elapsed_seconds();
    if ui.options.json {
        let blocked = actions.iter().filter(|a| a.state == "blocked");
        let blockers: Vec<String> = blocked.map(|a| format!("{}: {}", a.name, a.message)).collect();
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
pub fn guide(ctx: &Context<'_>, ui: &Ui, send_as: SendAs) -> Result<()> {
    if !term::stdin_is_tty() {
        return usage("send-as requires terminal input; run it interactively to follow the manual guide");
    }
    ui.warn(NOTICE);
    let cmail = &ui.options.program;
    if !send_as.with_cmail(cmail).run_in(ctx) {
        let command = ui.whole(&format!("{cmail} send-as"));
        return die(format!("Gmail guide paused without input — finish the manual steps in Gmail settings, then run {command} in an interactive terminal to resume; confirmation and mailbox tests are not automatically verified"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::Probe;
    use crate::support::Fixture;
    use cmail::cloudflare::Cf;
    use cmail::context::Nameservers;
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
