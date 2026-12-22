//! `cmail forward ADDRESS` at a terminal; the command itself is [`cmail::forward`].

use crate::cli::ForwardArgs;
use crate::config::{Place, Source};
use crate::context::Context;
use crate::error::{usage, Result};
use crate::term;
use cmail::forward::{Action, Forward, Request};
use cmail::program::Program;

pub fn forward(ctx: &Context<'_>, source: Source, args: &ForwardArgs, cmail: &Program) -> Result<()> {
    let action = match (&args.destination, &args.save) {
        (Some(new), _) => Action::Destination(new.clone()),
        (None, Some(inbox)) => Action::Save(inbox.clone()),
        (None, None) => Action::Switch,
    };
    // In the split layout `cmail` names the domain already.
    let domain = source.domain.clone().filter(|_| !matches!(source.place(), Ok(Place::Split { .. })));
    let request = Request { address: args.address.clone(), domain, action, cmail: cmail.to_string() };
    let forward = Forward::load(source, request)?;
    // After the configuration errors (exit 3) and before any other check or request.
    if !term::stdin_is_tty() {
        return usage("forward requires terminal input to confirm the change; run it interactively");
    }
    forward.run_in(ctx)
}
