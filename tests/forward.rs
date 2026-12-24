//! `forward` driven by scripted answers, in this process and without a terminal. What it prints
//! at a terminal is covered by tests/cli_test.py.

#[allow(dead_code)] // this file needs only part of it
mod support;

use cmail::config::Source;
use cmail::error::{Error, Part, Result, Step};
use cmail::forward::{Action, Forward, Request, Rerun};
use cmail::prompt::{confirm_typed, Progress, Prompts, Wait, Waited};
use serde_json::{json, Value};
use support::{Answer, Commands, Fixture, Layout, Scripted, LAYOUTS};

const ZONE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ACCOUNT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const CONFIG: &str =
    "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN=synthetic-token\n";
const QUESTION: &str = "confirm: Change where hello@example.com forwards?";

fn rule(destination: &str) -> Value {
    json!({
        "id": "r1", "name": "fwd hello@example.com", "enabled": true, "priority": 3,
        "matchers": [{"type": "literal", "field": "to", "value": "hello@example.com"}],
        "actions": [{"type": "forward", "value": [destination]}],
    })
}

/// hello@example.com forwards to owner@example.net; `changed` is what the rule reads after a write.
fn fixture(layout: Layout, config: &str, changed: &str) -> Fixture {
    let fixture = Fixture::with(layout, config);
    let rules = format!("/zones/{ZONE}/email/routing/rules");
    let addresses = format!("/accounts/{ACCOUNT}/email/routing/addresses");
    let verified = "2026-01-01T00:00:00Z";
    fixture.route("GET /zones?name=example.com", json!([{"id": ZONE, "name": "example.com"}]));
    fixture.route(
        &format!("GET /zones/{ZONE}"),
        json!({"id": ZONE, "name": "example.com", "status": "active", "account": {"id": ACCOUNT}}),
    );
    fixture.route(&format!("GET {rules}?per_page=50&page=1"), json!([rule("owner@example.net")]));
    fixture.route(&format!("PUT {rules}/r1"), rule(changed));
    fixture.route(&format!("GET {rules}/r1"), rule(changed));
    fixture.route(
        &format!("GET {addresses}?per_page=50&page=1"),
        json!([
            {"email": "owner@example.net", "verified": verified},
            {"email": "work@example.org", "verified": verified},
            {"email": "home@example.org", "verified": verified},
        ]),
    );
    fixture.route(&format!("POST {addresses}"), json!({"email": "new@example.org", "verified": null}));
    fixture
}

fn forward(fixture: &Fixture, action: Action, prompts: &dyn Prompts) -> Result<()> {
    let request = Request { address: "hello".into(), domain: None, action, cmail: "cmail".into() };
    Forward::load(fixture.source(), request)?.run(prompts)
}

fn failure(result: Result<()>) -> String {
    match result {
        Err(Error::Fail(message)) => message.message,
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[test]
fn a_yes_changes_the_rule_and_the_configuration() {
    for layout in LAYOUTS {
        let fixture = fixture(layout, CONFIG, "work@example.org");
        let prompts = Scripted::new([Answer::Yes]);
        forward(&fixture, Action::Destination("work@example.org".into()), &prompts).unwrap();
        assert_eq!(
            prompts.transcript(),
            [
                "text: hello@example.com: owner@example.net -> work@example.org\n",
                QUESTION,
                "done: saved DEST_EMAIL=work@example.org: every configured address now forwards there",
                "result: hello@example.com now forwards to work@example.org (was owner@example.net)",
                "result: Test it: from a DIFFERENT mailbox (not work@example.org), send to hello@example.com and check delivery (including Spam).",
            ]
        );
        let writes = fixture.writes();
        assert_eq!(writes.len(), 1, "{writes:?}");
        assert_eq!(writes[0].0, format!("PUT /zones/{ZONE}/email/routing/rules/r1"));
        assert_eq!(writes[0].1["actions"], json!([{"type": "forward", "value": ["work@example.org"]}]));
        assert_eq!(fixture.saved("DEST_EMAIL"), "work@example.org", "{layout:?}");
        assert_eq!(fixture.saved("ADDRESSES"), "hello");
    }
}

#[test]
fn a_no_or_no_answer_writes_nothing() {
    for layout in LAYOUTS {
        for answers in [vec![Answer::No], vec![]] {
            let fixture = fixture(layout, CONFIG, "work@example.org");
            let before = fixture.files();
            let prompts = Scripted::new(answers);
            let message = failure(forward(&fixture, Action::Destination("work@example.org".into()), &prompts));
            assert_eq!(
                message,
                "cancelled — nothing was changed; hello@example.com still forwards to owner@example.net"
            );
            assert_eq!(prompts.transcript().last().unwrap(), QUESTION);
            assert_eq!(fixture.writes(), []);
            assert_eq!(fixture.files(), before);
        }
    }
}

#[test]
fn an_address_cannot_forward_to_itself() {
    let fixture = fixture(Layout::File, CONFIG, "hello@example.com");
    let itself = || "Hello@example.com".to_string();
    for action in [Action::Destination(itself()), Action::Save(itself())] {
        let result = forward(&fixture, action, &Scripted::new([Answer::Yes]));
        assert!(matches!(result, Err(Error::Usage(message)) if message.message.contains("cannot forward to itself")));
    }
    assert_eq!(fixture.requests(), 0);
}

#[test]
fn an_unregistered_inbox_is_registered_only_after_a_yes() {
    for layout in LAYOUTS {
        let question = "confirm: Register new@example.org and send Cloudflare's verification email to it?";
        let action = || Action::Destination("new@example.org".into());

        let declined = fixture(layout, CONFIG, "new@example.org");
        let prompts = Scripted::new([Answer::No]);
        let message = failure(forward(&declined, action(), &prompts));
        assert_eq!(message, "nothing was changed; hello@example.com still forwards to owner@example.net");
        assert_eq!(prompts.transcript().last().unwrap(), question);
        assert_eq!(declined.writes(), []);
        drop(declined);

        let accepted = fixture(layout, CONFIG, "new@example.org");
        let prompts = Scripted::new([Answer::Yes]);
        let result = forward(&accepted, action(), &prompts);
        let Err(Error::Pending(1, problem)) = &result else { panic!("{result:?}") };
        assert_eq!(
            *problem,
            *"new@example.org registered. hello@example.com is unchanged and still forwards to owner@example.net"
        );
        let rerun = Rerun { address: "hello@example.com".into(), domain: None, action: action() };
        assert_eq!(problem.next.last(), Some(&Part::Step(Step::Forward(rerun))));
        let transcript = prompts.transcript();
        assert_eq!(transcript.last().unwrap(), question);
        assert_eq!(
            accepted.writes(),
            [(format!("POST /accounts/{ACCOUNT}/email/routing/addresses"), json!({"email": "new@example.org"}))]
        );
    }
}

#[test]
fn switching_offers_the_saved_inboxes_as_options() {
    for layout in LAYOUTS {
        let saved =
            format!("{CONFIG}SAVED_INBOXES='hello@example.com:owner@example.net,work@example.org,home@example.org'\n");
        let choice = "choose: Which inbox should hello@example.com forward to? [work@example.org (verified) | home@example.org (verified)]";

        let switched = fixture(layout, &saved, "home@example.org");
        let prompts = Scripted::new([Answer::Pick(1), Answer::Yes]);
        forward(&switched, Action::Switch, &prompts).unwrap();
        let transcript = prompts.transcript();
        assert_eq!(
            transcript[..4],
            [
                "text: Saved inboxes for hello@example.com:\n  *  owner@example.net (verified), active\n",
                choice,
                "text: hello@example.com: owner@example.net -> home@example.org\n",
                QUESTION,
            ]
        );
        assert_eq!(switched.writes()[0].1["actions"][0]["value"], json!(["home@example.org"]));
        drop(switched);

        // No answer, and an index no option has, both choose nothing.
        for answers in [vec![], vec![Answer::Pick(2)]] {
            let fixture = fixture(layout, &saved, "home@example.org");
            let prompts = Scripted::new(answers);
            let message = failure(forward(&fixture, Action::Switch, &prompts));
            assert!(message.starts_with("no saved inbox chosen — nothing was changed"), "{message}");
            assert_eq!(prompts.transcript().last().unwrap(), choice);
            assert_eq!(fixture.writes(), []);
        }
    }
}

#[test]
fn saving_an_inbox_asks_nothing_and_changes_no_rule() {
    for layout in LAYOUTS {
        let fixture = fixture(layout, CONFIG, "work@example.org");
        let prompts = Scripted::new([]);
        forward(&fixture, Action::Save("work@example.org".into()), &prompts).unwrap();
        assert_eq!(
            prompts.transcript(),
            [
                "result: Saved inboxes for hello@example.com: owner@example.net (active), work@example.org",
                "result: work@example.org is verified.",
                "result: Switch with: cmail forward hello@example.com",
            ]
        );
        assert_eq!(fixture.writes(), []);
        let saved = "hello@example.com:owner@example.net,work@example.org";
        assert_eq!(fixture.saved("SAVED_INBOXES"), saved, "{layout:?}");
    }
}

#[test]
fn a_save_keeps_what_another_program_saved_while_it_waited() {
    for layout in LAYOUTS {
        use std::os::fd::AsRawFd;
        let fixture = fixture(layout, CONFIG, "work@example.org");
        let (path, before) = (fixture.source().path, fixture.files());
        // Another program holds the lock, as one that is about to save.
        let other = std::fs::File::open(path.parent().unwrap()).unwrap();
        assert_eq!(unsafe { libc::flock(other.as_raw_fd(), libc::LOCK_EX) }, 0);
        let (waits, waiting) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let save = scope.spawn(|| {
                let prompts = Waits { scripted: Scripted::new([]), waits };
                forward(&fixture, Action::Save("work@example.org".into()), &prompts).unwrap();
            });
            // Wait for the save to say it is waiting for the lock, not for a fixed time.
            let wait = waiting.recv_timeout(std::time::Duration::from_secs(5));
            assert!(
                wait.is_ok_and(|text| text.contains("waiting for another program")),
                "it did not wait for the lock"
            );
            assert!(
                !save.is_finished() && fixture.files() == before,
                "it saved without the lock: {:?}",
                fixture.files()
            );
            fixture.save_as_another_program("NOTIFY_FROM", "alerts");
            fixture.save_as_another_program("SAVED_INBOXES", "hello@example.com:home@example.org");
            drop(other);
            save.join().unwrap();
        });
        let inboxes = "hello@example.com:home@example.org,owner@example.net,work@example.org";
        assert_eq!(
            (fixture.saved("SAVED_INBOXES").as_str(), fixture.saved("NOTIFY_FROM").as_str()),
            (inboxes, "alerts")
        );
    }
}

/// [`Scripted`], telling another thread each time the run waits.
struct Waits {
    scripted: Scripted,
    waits: std::sync::mpsc::Sender<String>,
}

impl Prompts for Waits {
    fn confirm(&self, question: &str) -> bool {
        self.scripted.confirm(question)
    }

    fn type_phrase(&self, question: &str, phrase: &str) -> Option<String> {
        self.scripted.type_phrase(question, phrase)
    }

    fn choose(&self, question: &str, options: &[String]) -> Option<usize> {
        self.scripted.choose(question, options)
    }

    fn ask(&self, question: &str, secret: bool) -> Option<String> {
        self.scripted.ask(question, secret)
    }

    fn pause(&self) -> bool {
        self.scripted.pause()
    }

    fn wait(&self, wait: &Wait<'_>) -> Waited {
        self.scripted.wait(wait)
    }

    fn open_link(&self, url: &str) {
        self.scripted.open_link(url);
    }

    fn progress(&self, event: Progress<'_>) {
        if let Progress::Waiting(text) = event {
            let _ = self.waits.send(text.to_string());
        }
        self.scripted.progress(event);
    }
}

#[test]
fn dest_email_is_not_saved_over_a_configuration_that_changed() {
    for layout in LAYOUTS {
        use std::os::fd::AsRawFd;
        let fixture = fixture(layout, CONFIG, "work@example.org");
        let path = fixture.source().path;
        let other = std::fs::File::open(path.parent().unwrap()).unwrap();
        assert_eq!(unsafe { libc::flock(other.as_raw_fd(), libc::LOCK_EX) }, 0);
        let (waits, waiting) = std::sync::mpsc::channel();
        let (said, changed) = std::thread::scope(|scope| {
            let run = scope.spawn(|| {
                let prompts = Waits { scripted: Scripted::new([Answer::Yes]), waits };
                forward(&fixture, Action::Destination("work@example.org".into()), &prompts).unwrap();
                prompts.scripted.transcript()
            });
            // It waits for the lock only after it has read the configuration it decides from.
            let wait = waiting.recv_timeout(std::time::Duration::from_secs(5));
            assert!(
                wait.is_ok_and(|text| text.contains("waiting for another program")),
                "it did not wait for the lock"
            );
            fixture.save_as_another_program("ADDRESSES", "hello,contact");
            let changed = fixture.files();
            drop(other);
            (run.join().unwrap(), changed)
        });
        // contact@example.com does not forward to the new inbox, so DEST_EMAIL must stay.
        assert_eq!(fixture.files(), changed, "{layout:?}");
        assert_eq!(fixture.saved("ADDRESSES"), "hello,contact");
        assert!(
            said.iter().any(|line| line
                .starts_with("warn: the configuration changed in the meantime, so DEST_EMAIL was not updated")),
            "{said:?}"
        );
    }
}

#[test]
fn an_incomplete_configuration_fails_before_anything_is_asked_or_sent() {
    for layout in LAYOUTS {
        let fixture = fixture(layout, "DOMAIN=example.com\n", "work@example.org");
        let prompts = Scripted::new([]);
        let result = forward(&fixture, Action::Switch, &prompts);
        assert!(matches!(result, Err(Error::Config(_))), "{result:?}");
        assert!(prompts.transcript().is_empty());
        assert_eq!(fixture.requests(), 0);
    }
}

#[test]
fn a_domain_that_is_not_configured_is_added_before_an_inbox_is_saved() {
    let fixture = fixture(Layout::Split, &CONFIG.replace("example.com", "example.org"), "work@example.org");
    let source = || Source { domain: Some("example.com".into()), ..fixture.source() };
    let run = |action, answers: Vec<Answer>| {
        let prompts = Scripted::new(answers);
        // As the command line in this layout: its name for cmail has the domain, so the request does not.
        let request = Request { address: "hello".into(), domain: None, action, cmail: "cmail".into() };
        (Forward::load(source(), request).unwrap().run(&prompts), prompts.transcript())
    };
    let before = fixture.files();
    let store = fixture.source().path.with_file_name("domains.json");
    let (result, said) = run(Action::Save("work@example.org".into()), vec![]);
    let Err(Error::Config(problem)) = result else { panic!("{result:?}") };
    let add = format!("add example.com to {} with cmail setup", store.display());
    assert_eq!(problem.sentence(&Commands), format!("to save an inbox, {add}"));
    assert_eq!((said, fixture.requests()), (vec![], 0));

    // Its rule can still be changed, and what is saved for other domains is not.
    let (result, said) = run(Action::Destination("work@example.org".into()), vec![Answer::Yes]);
    result.unwrap();
    assert!(
        said.iter().any(|line| line.starts_with("note: configuration not changed: example.com is not")),
        "{said:?}"
    );

    // To switch between inboxes, the domain is added first too.
    let (result, _) = run(Action::Switch, vec![]);
    let Err(Error::Usage(problem)) = result else { panic!("{result:?}") };
    let sentence = problem.sentence(&Commands);
    assert!(
        sentence.ends_with(&format!("{add}, then run: cmail forward hello@example.com --save EMAIL")),
        "{sentence}"
    );
    assert_eq!(fixture.files(), before);
}

#[test]
fn dest_email_is_saved_for_the_domain_without_a_token_file() {
    let fixture = fixture(Layout::Split, CONFIG, "work@example.org");
    let source = fixture.source();
    std::fs::remove_file(&source.path).unwrap();
    std::env::set_var("CLOUDFLARE_API_TOKEN", "synthetic-token"); // the next fixture removes it
    let action = Action::Destination("work@example.org".into());
    let request = Request { address: "hello".into(), domain: None, action, cmail: "cmail".into() };
    Forward::load(source, request).unwrap().run(&Scripted::new([Answer::Yes])).unwrap();
    let store = &fixture.files()["domains.json"];
    let domains: Value = serde_json::from_str(store).unwrap();
    assert_eq!(domains["domains"]["example.com"]["destination"], "work@example.org");
    assert_eq!(domains["domains"]["other.example"]["destination"], "other@example.net");
}

#[test]
fn a_typed_approval_needs_the_exact_phrase() {
    let approve = |answers: Vec<Answer>| confirm_typed(&Scripted::new(answers), "Buy it?", "example.com");
    assert!(approve(vec![Answer::Typed("example.com")]));
    for typed in ["yes", "", "Example.com", "example.com "] {
        assert!(!approve(vec![Answer::Typed(typed)]), "{typed:?}");
    }
    assert!(!approve(vec![]));
}
