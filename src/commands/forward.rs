//! `cmail forward ADDRESS` at a terminal; the command itself is [`cmail::forward`].

use crate::cli::ForwardArgs;
use crate::context::Context;
use crate::error::{usage, Result};
use crate::term;
use cmail::forward::{quoted, Action, Forward, Request};
use std::path::PathBuf;

pub fn forward(ctx: &Context<'_>, path: PathBuf, args: &ForwardArgs, config_arg: Option<&str>) -> Result<()> {
    let action = match (&args.destination, &args.save) {
        (Some(new), _) => Action::Destination(new.clone()),
        (None, Some(inbox)) => Action::Save(inbox.clone()),
        (None, None) => Action::Switch,
    };
    let cmail = match config_arg {
        Some(path) => format!("cmail --config {}", quoted(path)),
        None => "cmail".to_string(),
    };
    let request = Request { address: args.address.clone(), domain: args.domain.clone(), action, cmail };
    let forward = Forward::load(path, request)?;
    // After the configuration errors (exit 3) and before any other check or request.
    if !term::stdin_is_tty() {
        return usage("forward requires terminal input to confirm the change; run it interactively");
    }
    forward.run_in(ctx)
}
