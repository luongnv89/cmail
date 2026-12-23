//! `notify` in this process and without a terminal. It asks nothing, so no test scripts an answer.
//! What it prints is covered by tests/notify_test.py.

#[allow(dead_code)] // this file needs only part of it
mod support;

use cmail::config::Source;
use cmail::context::Context;
use cmail::error::{Error, Result};
use cmail::notify::{Notify, Options, Sent};
use serde_json::{json, Value};
use support::{Commands, Fixture, Layout, Scripted, LAYOUTS};

const CONFIG: &str = "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN=main-token\n\
CF_SENDING_TOKEN=sending-token\nCF_ZONE_ID=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nCF_ACCOUNT_ID=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n";
const ACCOUNT: &str = "/accounts/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn fixture(layout: Layout, verified: Value) -> Fixture {
    let fixture = Fixture::with(layout, CONFIG);
    fixture.route(
        &format!("GET {ACCOUNT}/email/routing/addresses?per_page=50&page=1"),
        json!([{"email": "owner@example.net", "verified": verified}]),
    );
    fixture.route(
        "GET /zones/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/email/sending/subdomains?per_page=50&page=1",
        json!([{"tag": "t1", "name": "example.com", "enabled": true}]),
    );
    fixture.route(
        &format!("POST {ACCOUNT}/email/sending/send"),
        json!({"message_id": "m1", "delivered": ["owner@example.net"], "queued": []}),
    );
    fixture
}

/// The result, and everything the run said or asked.
fn notify(fixture: &Fixture, text: &str) -> (Result<Sent>, Vec<String>) {
    let prompts = Scripted::new([]);
    let options = Options::new(None, None, None).unwrap();
    let result = Notify::load(fixture.source(), options, text.into())
        .and_then(|message| message.run_in(&Context::new(&prompts)));
    (result, prompts.transcript())
}

#[test]
fn a_message_is_sent_without_a_question() {
    for layout in LAYOUTS {
        let fixture = fixture(layout, json!("2026-01-01T00:00:00Z"));
        let (result, said) = notify(&fixture, "backup done");
        let delivered = vec!["owner@example.net".to_string()];
        assert_eq!(result.unwrap(), Sent { message_id: Some("m1".into()), delivered, queued: vec![] });
        assert_eq!(said, Vec::<String>::new());
        let message = json!({"from": "hello@example.com", "to": ["owner@example.net"], "subject": "cmail notification",
                             "text": "backup done"});
        assert_eq!(fixture.writes(), [(format!("POST {ACCOUNT}/email/sending/send"), message)]);
    }
}

#[test]
fn nothing_is_sent_to_an_unverified_inbox_or_without_text() {
    for layout in LAYOUTS {
        let fixture = fixture(layout, json!(null));
        let (result, said) = notify(&fixture, "backup done");
        assert!(matches!(&result, Err(Error::Config(message)) if message.contains("not verified yet")), "{result:?}");
        assert_eq!((said, fixture.writes()), (vec![], vec![]));

        let read = fixture.requests();
        let (result, _) = notify(&fixture, " \n");
        assert!(
            matches!(&result, Err(Error::Config(message)) if message.starts_with("the message is empty")),
            "{result:?}"
        );
        assert_eq!(fixture.requests(), read);
    }
}

#[test]
fn options_are_refused_before_anything_is_read() {
    let some = |text: &str| Some(text.to_string());
    for (subject, to, from) in [
        (some("two\nlines"), None, None),
        (some(" "), None, None),
        (None, some("not an address"), None),
        (None, None, some("hello@example.com")),
    ] {
        let result = Options::new(subject, to, from);
        assert!(matches!(result, Err(Error::Usage(_))), "{result:?}");
    }
}

/// The command line refuses such a domain before this; another program may not.
#[test]
fn a_domain_that_is_not_configured_says_to_run_setup_first() {
    let new = |fixture: &Fixture| Source { domain: Some("new.example".into()), ..fixture.source() };
    let token = "CF_SENDING_TOKEN=sending-token\n";
    for (config, problem) in [
        (CONFIG.replace(token, ""), "CF_SENDING_TOKEN is not set"),
        (
            CONFIG.replace(token, "CF_SENDING_TOKEN=main-token\n"),
            "CF_SENDING_TOKEN must be a separate sending-only token, not CLOUDFLARE_API_TOKEN",
        ),
        (CONFIG.into(), "no recipient"),
    ] {
        let fixture = Fixture::with(Layout::Split, &config);
        let options = Options::new(None, None, None).unwrap();
        let error = Notify::load(new(&fixture), options, "backup done".into())
            .and_then(|message| message.run_in(&Context::new(&Scripted::new([]))))
            .unwrap_err();
        let expected = format!("{problem}, and new.example is not in domains.json — run cmail setup first");
        assert_eq!(error.problem().unwrap().sentence(&Commands), expected);
        assert_eq!(fixture.requests(), 0);
    }
}
