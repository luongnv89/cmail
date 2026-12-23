//! What the errors of the core carry, read by a program that is not the command line: it shows the
//! message and the next step apart and has its own names for what it offers.

#[path = "support/probe.rs"]
mod probe;
#[allow(dead_code)] // this file needs only part of it
mod support;

use cmail::config::Overrides;
use cmail::context::Context;
use cmail::error::{Error, Input, Step, Words};
use cmail::forward::{Action, Forward, Request};
use cmail::notify::{Notify, Options};
use cmail::send_as::SendAs;
use cmail::sending::{Dmarc, Enable};
use cmail::setup::{Setup, Stopped};
use probe::Probe;
use serde_json::json;
use support::{Answer, Fixture, Scripted, LAYOUTS};

const ZONE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// A desktop window: buttons and fields, no commands and no options.
struct Window;

impl Words for Window {
    fn step(&self, step: &Step) -> String {
        match step {
            Step::Setup | Step::AnswerSetup => "Set up".into(),
            Step::EnableSending | Step::AnswerSending | Step::StartSending => "Turn on sending".into(),
            Step::Settings | Step::CreateSettings => "Settings".into(),
            Step::Set(key) => format!("Settings > {key}"),
            Step::SetValue(key, _) => format!("Settings > {key}"),
            Step::Forward(rerun) => format!("Change {}", rerun.address),
            Step::ForwardEach => "Change each address".into(),
            Step::VerifyInbox => "Inboxes".into(),
            Step::Migrate => "the Migrate button".into(),
            Step::DefaultDomain => "choose a default".into(),
            Step::Give(input) => format!("fill in {}", self.input(*input)),
        }
    }

    fn input(&self, input: Input) -> String {
        format!("[{input:?}]")
    }
}

/// The exit code, the message and the next step as the window shows them.
fn shown(error: Error) -> (i32, String, Option<String>) {
    let problem = error.problem().expect("the core leaves nothing unsaid");
    let (message, next) = (problem.message_in(&Window), problem.next_in(&Window));
    for text in [Some(&message), next.as_ref()].into_iter().flatten() {
        for word in ["cmail ", "--", "terminal", "stdin"] {
            assert!(!text.contains(word), "{word:?} is for the command line only: {text}");
        }
    }
    (error.code(), message, next)
}

fn forward(fixture: &Fixture, address: &str, action: Action) -> Error {
    let request = Request { address: address.into(), domain: None, action, cmail: "cmail".into() };
    Forward::load(fixture.source(), request)
        .and_then(|forward| forward.run(&Scripted::new([])))
        .expect_err("nothing is configured or answered")
}

#[test]
fn a_wrong_input_is_named_by_the_program() {
    for layout in LAYOUTS {
        let error = Options::new(None, Some("nobody".into()), None).unwrap_err();
        assert_eq!(error.problem().unwrap().input, Some(Input::Recipient));
        assert_eq!(shown(error), (2, "[Recipient] must be an email address such as you@example.net".into(), None));

        let fixture = Fixture::with(layout, "DOMAIN=example.com\nCLOUDFLARE_API_TOKEN=synthetic-token\n");
        for (address, action, message, next) in [
            (
                "not an address",
                Action::Switch,
                "[Address] must be a local part such as hello, or hello@example.com",
                None,
            ),
            (
                "hello",
                Action::Destination("x".into()),
                "[Destination] must be an email address such as you@example.net",
                None,
            ),
            ("hello", Action::Save("x".into()), "[SavedInbox] must be an email address such as you@example.net", None),
            ("hello@example.org", Action::Switch, "hello@example.org is not on example.com", Some("fill in [Domain]")),
        ] {
            assert_eq!(shown(forward(&fixture, address, action)), (2, message.into(), next.map(String::from)));
        }
        assert_eq!(fixture.requests(), 0);
    }
}

#[test]
fn a_missing_setting_leads_to_where_the_program_sets_it() {
    let fixture = Fixture::new("DEST_EMAIL=owner@example.net\n");
    let path = || fixture.config_path();
    let message = |text: &str| Notify::load(path(), Options::new(None, None, None).unwrap(), text.into());
    assert_eq!(
        shown(forward(&fixture, "hello", Action::Switch)),
        (3, "[DomainAndToken] are required".into(), Some("run Set up first".into()))
    );
    assert_eq!(
        shown(SendAs::load(path()).err().unwrap()),
        (3, "no DOMAIN in config".into(), Some("run Set up first so receiving works".into()))
    );
    assert_eq!(
        shown(message("").err().unwrap()),
        (3, "the message is empty; nothing was sent".into(), Some("fill in [Message]".into()))
    );
    drop(fixture);

    let fixture = Fixture::new("DOMAIN=example.com\n");
    let options = Options::new(None, None, None).unwrap();
    assert_eq!(
        shown(Notify::load(fixture.config_path(), options, "done".into()).err().unwrap()),
        (
            3,
            "CF_SENDING_TOKEN is not set".into(),
            Some("run Turn on sending, or set it with Settings > CF_SENDING_TOKEN".into())
        )
    );
}

#[test]
fn a_question_without_an_answer_says_what_is_missing() {
    let fixture = Fixture::new("CLOUDFLARE_API_TOKEN=synthetic-token\n");
    let prompts = Scripted::new([]);
    let setup = Setup::load(fixture.config_path(), Overrides::default()).unwrap();
    let Err(Stopped::Failed(error)) = setup.run_in(&Context::new(&prompts)) else { panic!("nothing was answered") };
    assert_eq!(
        shown(error),
        (
            1,
            "DEST_EMAIL input unavailable".into(),
            Some("run Set up, or set DEST_EMAIL in your private config first".into())
        )
    );
}

#[test]
fn a_record_still_missing_at_the_time_limit_is_pending() {
    for layout in LAYOUTS {
        let fixture =
            Fixture::with(layout, &format!("DOMAIN=example.com\nCF_ZONE_ID={ZONE}\nCF_SENDING_TOKEN=sending-token\n"));
        fixture.route(&format!("GET /zones/{ZONE}/email/sending/subdomains?per_page=50&page=1"), json!([]));
        fixture.route_raw("GET /dns-query?name=_dmarc.example.com&type=TXT", [json!({"Status": 3})]);
        let prompts = Probe::new([], 1, &|| ());
        let mut ctx = Context::new(&prompts);
        ctx.wait_timeout = 1;
        let error = Enable::load(fixture.source(), Dmarc::Monitor).unwrap().run_in(&ctx).unwrap_err();
        assert!(matches!(error, Error::Pending(3, _)), "{error:?}");
        assert_eq!(
            shown(error),
            (
                3,
                "_dmarc.example.com is still missing after 1s. Nothing was changed".into(),
                Some("add the record, then rerun Turn on sending (public DNS can cache a missing answer for up to 30 minutes)".into())
            )
        );
        // The program shows it: the core did not already say it in a warning.
        let said = prompts.scripted.transcript();
        assert!(said.iter().all(|line| !line.contains("still missing after")), "{said:?}");
        assert_eq!(fixture.writes(), []);
    }
}

#[test]
fn a_failure_after_the_request_was_sent_says_so_and_what_to_check() {
    for layout in LAYOUTS {
        let fixture =
            Fixture::with(layout, &format!("DOMAIN=example.com\nCF_ZONE_ID={ZONE}\nCF_SENDING_TOKEN=sending-token\n"));
        let subdomains = format!("/zones/{ZONE}/email/sending/subdomains");
        fixture.route_each(&format!("GET {subdomains}?per_page=50&page=1"), [json!([]), json!([{"enabled": true}])]);
        fixture.route(&format!("POST {subdomains}"), json!({}));
        fixture.route_raw("GET /dns-query?name=_dmarc.example.com&type=TXT", [json!({"Status": 3})]);
        let prompts = Scripted::new([Answer::Yes]);
        let enable = Enable::load(fixture.source(), Dmarc::Reject).unwrap();
        let (code, message, next) = shown(enable.run_in(&Context::new(&prompts)).unwrap_err());
        assert_eq!(code, 1);
        assert_eq!(
            message,
            "Cloudflare returned a sending subdomain without a name — the onboarding request was sent but its result could not be confirmed"
        );
        assert!(next.unwrap().starts_with("check Compute > Email Service > Email Sending"));
        assert_eq!(fixture.writes().len(), 1);
    }
}
