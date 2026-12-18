//! `cmail sending enable` at a terminal; the command itself is [`cmail::sending`].

use crate::cli::{self, SendingEnableArgs};
use crate::config::Source;
use crate::context::Context;
use crate::error::{usage, Result};
use crate::output::{checks_json, checks_text, envelope};
use crate::term;
use crate::ui::Ui;
use cmail::sending::{Dmarc, DmarcState, Enable, Plan};
use serde_json::{json, Value};

/// Without a terminal in auto mode: the Send-as question has no answer either.
const NON_TTY_AUTO: &str = "sending enable requires terminal input: it may ask about Gmail Send-as (pass --dmarc none or --dmarc reject) and asks you to confirm; run it interactively, or add --dry-run to preview";

/// Without a terminal after an explicit --dmarc: only the confirmation is left to answer.
const NON_TTY: &str =
    "sending enable requires terminal input to confirm the change — run it in a terminal, or add --dry-run";

pub fn enable(ctx: &Context<'_>, ui: &Ui, source: Source, args: &SendingEnableArgs) -> Result<()> {
    let dmarc = match args.dmarc {
        cli::Dmarc::Auto => Dmarc::Auto,
        cli::Dmarc::Monitor => Dmarc::Monitor,
        cli::Dmarc::Reject => Dmarc::Reject,
    };
    let enable = Enable::load(source, dmarc)?.with_cmail(&ui.options.program);
    if args.dry_run || enable.dry_run() {
        print_plan(ui, &enable.plan(ctx)?);
        return Ok(());
    }
    // Same order as setup: refuse what cannot finish before any provider or DNS call.
    if ui.options.json {
        return usage("JSON sending enable output requires --dry-run");
    }
    if !term::stdin_is_tty() {
        return usage(if dmarc == Dmarc::Auto { NON_TTY_AUTO } else { NON_TTY });
    }
    enable.run_in(ctx)
}

fn print_plan(ui: &Ui, plan: &Plan) {
    let Plan { domain, dmarc, actions } = plan;
    if ui.options.json {
        let blockers: Vec<&str> = actions.iter().filter(|a| a.state == "blocked").map(|a| a.message.as_str()).collect();
        let domain = if domain.is_empty() { Value::Null } else { json!(domain) };
        let dmarc = match dmarc {
            None => Value::Null,
            Some(DmarcState::Present { policy, record }) => {
                json!({"state": "present", "policy": policy, "record": record})
            }
            Some(DmarcState::Missing) => json!({"state": "missing", "policy": null, "record": null}),
        };
        let data = json!({"dry_run": true, "domain": domain, "dmarc": dmarc, "actions": checks_json(actions),
                          "blockers": blockers});
        ui.print(&envelope("sending enable", data));
    } else {
        let title = match domain.as_str() {
            "" => "Read-only Email Sending plan (DOMAIN not set)".to_string(),
            _ => format!("Read-only Email Sending plan for {domain}"),
        };
        ui.print(&checks_text(&ui.options.out, &title, actions, None));
    }
}
