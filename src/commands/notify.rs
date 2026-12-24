//! `cmail notify` on the command line; the command itself is [`cmail::notify`].

use crate::cli::NotifyArgs;
use crate::config::Source;
use crate::context::Context;
use crate::error::{usage, Error, Result};
use crate::output::envelope;
use crate::term;
use crate::ui::Ui;
use cmail::notify::{Notify, Options};
use serde_json::json;

/// Largest message body read from stdin, in bytes (well under Cloudflare's 25 MiB).
const MAX_BODY: usize = 256 * 1024;

pub fn notify(ctx: &Context<'_>, ui: &Ui, source: Source, args: &NotifyArgs) -> Result<()> {
    // Arguments first (exit 2), then the body (exit 3), then configuration (exit 3):
    // each refusal comes before any provider request.
    if args.stdin && term::stdin_is_tty() {
        let command = ui.whole(&format!("echo done | {} notify --stdin", ui.options.program));
        return usage(format!("--stdin needs piped input, such as: {command}"));
    }
    let options = Options::new(args.subject.clone(), args.to.clone(), args.from.clone())?;
    let text = match &args.message {
        Some(message) => message.clone(),
        None => read_body(ui)?,
    };
    let message = Notify::load(source, options, text)?.with_cmail(&ui.options.program);
    let sent = message.run_in(ctx)?;
    if ui.options.json {
        let data = json!({"message_id": sent.message_id, "delivered": sent.delivered, "queued": sent.queued});
        ui.print(&envelope("notify", data));
    } else {
        let id = sent.message_id.as_deref().unwrap_or("unknown");
        ui.print(&format!("sent (message_id {id}) to {}", message.recipient()));
    }
    Ok(())
}

/// The message from stdin: UTF-8 text without NUL, at most MAX_BODY bytes once one
/// trailing line ending (LF, or CRLF as a unit) is dropped.
fn read_body(ui: &Ui) -> Result<String> {
    // Up to two bytes may be dropped, so reading one more keeps any oversize input above the cap.
    let mut bytes = term::read_stdin_bytes(MAX_BODY + 3);
    if bytes.ends_with(b"\r\n") {
        bytes.truncate(bytes.len() - 2);
    } else if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    // Still exit 3 (invalid input), but the config hint would point at the wrong thing.
    let invalid = || {
        ui.print_input_error(
            &format!("stdin must be UTF-8 text without NUL, at most {MAX_BODY} bytes; nothing was sent"),
            Some(&format!("pipe plain UTF-8 text without NUL bytes, at most {MAX_BODY} bytes")),
        );
        Err(Error::Exit(3))
    };
    if bytes.len() > MAX_BODY || bytes.contains(&0) {
        return invalid();
    }
    String::from_utf8(bytes).or_else(|_| invalid())
}
