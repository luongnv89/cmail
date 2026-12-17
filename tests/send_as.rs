//! `send-as` driven by scripted answers, in this process and without a terminal.

#[allow(dead_code)] // this file needs only part of it
mod support;

use cmail::context::Context;
use cmail::error::Error;
use cmail::send_as::SendAs;
use support::{Answer, Fixture, Scripted};

#[test]
fn the_guide_waits_for_the_user_and_sends_nothing() {
    let fixture = Fixture::new("DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=contact,hello\n");
    for (answers, followed) in [(vec![Answer::Yes], true), (vec![], false)] {
        let prompts = Scripted::new(answers);
        assert_eq!(SendAs::load(fixture.config_path()).unwrap().run_in(&Context::new(&prompts)), followed);
        let said = prompts.transcript();
        assert_eq!(said[0], "step: Send FROM your custom address (optional, manual, ~5 min)");
        assert!(said[1].starts_with("result: Only needed if you want to SEND"), "{said:?}");
        assert!(said[1].contains("Username    : owner@example.net\n"), "{said:?}");
        assert!(said[1].contains("(first of: contact@example.com)\n"), "{said:?}");
        assert_eq!(
            said[2..5],
            [
                "open: https://myaccount.google.com/apppasswords",
                "open: https://mail.google.com/mail/u/0/#settings/accounts",
                "pause",
            ]
        );
        // Only someone who went on is reminded of what is left.
        assert_eq!(said.len(), if followed { 6 } else { 5 }, "{said:?}");
    }
    assert_eq!(fixture.requests(), 0);
}

#[test]
fn receiving_must_be_set_up_first() {
    let fixture = Fixture::new("DOMAIN=example.com\nDEST_EMAIL=\n");
    let result = SendAs::load(fixture.config_path());
    assert!(matches!(result.err(), Some(Error::Config(message)) if message.starts_with("no DEST_EMAIL in config")));
}
