//! `sending enable` driven by scripted answers, in this process and without a terminal. What it
//! prints at a terminal is covered by tests/sending_test.py.

#[allow(dead_code)] // this file needs only part of it
mod support;

use cmail::config::Source;
use cmail::context::Context;
use cmail::error::{Error, Result};
use cmail::sending::{Dmarc, DmarcState, Enable};
use serde_json::{json, Value};
use support::{refused, write_private, Answer, Commands, Fixture, Layout, Scripted, LAYOUTS};

const CONFIG: &str =
    "DOMAIN=example.com\nCF_ZONE_ID=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nCLOUDFLARE_API_TOKEN=main-token\n";
const SUBDOMAINS: &str = "/zones/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/email/sending/subdomains";
const DMARC: &str = "GET /dns-query?name=_dmarc.example.com&type=TXT";
const SEND_AS: &str = "confirm: Do you send as @example.com from Gmail (cmail send-as) or any other service?";

fn missing() -> Value {
    json!({"Status": 3})
}

fn monitoring() -> Value {
    json!({"Status": 0, "Answer": [{"type": 16, "data": "\"v=DMARC1; p=none;\""}]})
}

/// example.com is not onboarded until the POST, and has no DMARC record.
fn fixture(layout: Layout, config: &str) -> Fixture {
    let fixture = Fixture::with(layout, config);
    fixture.route(&format!("GET {SUBDOMAINS}?per_page=50&page=1"), json!([]));
    fixture.route(&format!("POST {SUBDOMAINS}"), json!({"tag": "t1", "name": "example.com", "enabled": true}));
    fixture.route(&format!("GET {SUBDOMAINS}/t1/dns"), json!([{"type": "MX", "name": "cf-bounce.example.com"}]));
    fixture.route_raw(DMARC, [missing()]);
    fixture
}

fn enable(fixture: &Fixture, dmarc: Dmarc, prompts: &Scripted) -> Result<()> {
    Enable::load(fixture.source(), dmarc)?.run_in(&Context::new(prompts))
}

#[test]
fn onboarding_asks_for_a_token_then_waits_for_the_dmarc_record() {
    for layout in LAYOUTS {
        let fixture = fixture(layout, CONFIG);
        let onboarded = json!([{"tag": "t1", "name": "example.com", "enabled": true}]);
        // The new token is tried on the list first, then the list is read before and after the POST.
        fixture.route_each(&format!("GET {SUBDOMAINS}?per_page=50&page=1"), [json!([]), json!([]), onboarded]);
        fixture.route_raw(DMARC, [missing(), missing(), monitoring()]);
        let prompts =
            Scripted::new([Answer::Typed("main-token"), Answer::Typed("sending-token"), Answer::Yes, Answer::Yes]);
        enable(&fixture, Dmarc::Auto, &prompts).unwrap();

        let said = prompts.transcript();
        let kinds = ["ask", "confirm", "open", "wait:", "done"];
        let exchange: Vec<&str> =
            said.iter().map(String::as_str).filter(|line| kinds.iter().any(|kind| line.starts_with(kind))).collect();
        assert_eq!(
            exchange,
            [
                "open: https://dash.cloudflare.com/profile/api-tokens",
                "ask secret: paste Cloudflare sending token", // the main token is refused
                "ask secret: paste Cloudflare sending token",
                "done: sending token verified and saved to your config",
                SEND_AS,
                "wait: _dmarc record 15s",
                "wait: _dmarc record 15s",
                "done: _dmarc.example.com found — Cloudflare keeps an existing DMARC record unchanged",
                "confirm: Onboard example.com to Cloudflare Email Sending?",
            ]
        );
        assert!(
            said.iter().any(|line| line.starts_with("result: Email Sending enabled for example.com\n")),
            "{said:?}"
        );
        assert!(said.iter().all(|line| !line.contains("main-token") && !line.contains("sending-token")), "{said:?}");
        assert_eq!(fixture.writes(), [(format!("POST {SUBDOMAINS}"), json!({"name": "example.com"}))]);
        assert_eq!(fixture.saved("CF_SENDING_TOKEN"), "sending-token", "{layout:?}");
    }
}

#[test]
fn a_no_or_no_answer_onboards_nothing() {
    for layout in LAYOUTS {
        let question =
            "confirm: Onboard example.com to Cloudflare Email Sending (Cloudflare adds v=DMARC1; p=reject;)?";
        for answers in [vec![Answer::No, Answer::No], vec![]] {
            let fixture = fixture(layout, &format!("{CONFIG}CF_SENDING_TOKEN=sending-token\n"));
            let prompts = Scripted::new(answers);
            let result = enable(&fixture, Dmarc::Auto, &prompts);
            assert!(matches!(&result, Err(Error::Fail(message)) if message.starts_with("cancelled")), "{result:?}");
            let said = prompts.transcript();
            assert!(said.iter().any(|line| line == SEND_AS), "{said:?}");
            assert_eq!(said.last().unwrap(), question);
            assert_eq!(fixture.writes(), []);
        }

        // A no after a token was pasted keeps the token, and says so.
        for (config, token) in
            [(CONFIG, "the sending token is saved, but "), (&format!("{CONFIG}CF_SENDING_TOKEN=sending-token\n"), "")]
        {
            let fixture = fixture(layout, config);
            let answers = [Answer::Typed("sending-token"), Answer::No].into_iter().skip(usize::from(token.is_empty()));
            assert_eq!(
                failure(enable(&fixture, Dmarc::Reject, &Scripted::new(answers))),
                format!(
                    "cancelled — nothing was changed at Cloudflare; {token}example.com is not onboarded for sending"
                )
            );
            assert_eq!((fixture.writes(), fixture.saved("CF_SENDING_TOKEN")), (vec![], "sending-token".into()));
        }

        // Without a token there is nothing to go on with, and none is saved.
        let fixture = fixture(layout, CONFIG);
        let before = fixture.files();
        let result = enable(&fixture, Dmarc::Auto, &Scripted::new([]));
        assert!(matches!(&result, Err(Error::Fail(message)) if message.starts_with("no token input")), "{result:?}");
        assert_eq!((fixture.requests(), fixture.files()), (0, before));
    }
}

#[test]
fn the_plan_asks_nothing_and_changes_nothing() {
    for layout in LAYOUTS {
        let config = format!("{CONFIG}CF_SENDING_TOKEN=sending-token\nDRY_RUN=1\n");
        let fixture = fixture(layout, &config);
        let before = fixture.files();
        let load = || Enable::load(fixture.source(), Dmarc::Monitor).unwrap();
        assert!(load().dry_run());
        let prompts = Scripted::new([]);
        let plan = load().plan(&Context::new(&prompts)).unwrap();
        assert_eq!(prompts.transcript(), Vec::<String>::new());
        assert_eq!((plan.domain.as_str(), plan.dmarc), ("example.com", Some(DmarcState::Missing)));
        let states: Vec<_> = plan.actions.iter().map(|action| (action.name.as_str(), action.state.as_str())).collect();
        assert_eq!(states, [("token", "ready"), ("sending", "planned"), ("records", "planned"), ("dmarc", "blocked")]);

        // A program that forgets to check is refused: DRY_RUN=1 never onboards.
        let read = fixture.requests();
        let result = load().run_in(&Context::new(&Scripted::new([])));
        assert!(matches!(result, Err(Error::Usage(_))), "{result:?}");
        assert_eq!((fixture.requests(), fixture.writes(), fixture.files()), (read, vec![], before));
    }
}

const LIST: &str = "GET /zones/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/email/sending/subdomains?per_page=50&page=1";
/// The key of the sending token that only example.com uses.
const OWN: &str = "CF_SENDING_TOKEN__EXAMPLE_COM";
const ONBOARD: &str = "confirm: Onboard example.com to Cloudflare Email Sending (Cloudflare adds v=DMARC1; p=reject;)?";
const PASTE: &str = "ask secret: paste Cloudflare sending token";
const CHOICE: &str = "choose: Cloudflare refused CF_SENDING_TOKEN for example.com. What do you want to do? [Check again, once the token has access to example.com | Use another token for example.com only]";
const REPLACE: &str = "confirm: replace CF_SENDING_TOKEN with the new token? 2 domains use it: other.example, example.com. The new token needs access to each of them. No keeps that token and saves the new one for example.com only";

fn listed(entries: Value) -> Value {
    json!({"success": true, "result": entries})
}

fn enabled() -> Value {
    listed(json!([{"tag": "t1", "name": "example.com", "enabled": true}]))
}

/// [`fixture`] with a saved token, for which each list of the subdomains gives the next of `lists`.
fn with_token(layout: Layout, lists: impl IntoIterator<Item = Value>) -> Fixture {
    let fixture = fixture(layout, &format!("{CONFIG}CF_SENDING_TOKEN=shared-token\n"));
    fixture.route_raw(LIST, lists);
    fixture
}

/// What a run said, which never has a token, and how it ended.
fn told(fixture: &Fixture, dmarc: Dmarc, prompts: Scripted) -> (Result<()>, Vec<String>) {
    let result = enable(fixture, dmarc, &prompts);
    let said = prompts.transcript();
    for token in ["main-token", "shared-token", "bad-token", "own-token", "saved-token", "exported-token"] {
        assert!(said.iter().all(|line| !line.contains(token)), "{said:?}");
    }
    (result, said)
}

fn questions(said: &[String]) -> Vec<&str> {
    let asked = |line: &&str| ["ask", "choose", "confirm"].iter().any(|kind| line.starts_with(kind));
    said.iter().map(String::as_str).filter(asked).collect()
}

fn failure(result: Result<()>) -> String {
    let Err(Error::Fail(problem)) = result else { panic!("{result:?}") };
    problem.sentence(&Commands)
}

#[test]
fn a_refused_token_is_checked_again_once_it_has_access() {
    let fixture = with_token(Layout::Split, [refused(403, 10102), refused(401, 10101), enabled()]);
    let before = fixture.files();
    let (result, said) = told(&fixture, Dmarc::Auto, Scripted::new([Answer::Pick(0), Answer::Pick(0)]));
    result.unwrap();
    assert_eq!(questions(&said), [CHOICE, CHOICE]);
    let how = "warn: to give CF_SENDING_TOKEN access to example.com, edit the token at https://dash.cloudflare.com/profile/api-tokens: add a row for example.com under Zone Resources and keep the others. The token itself stays the same";
    // Only the 403 is about access: a token that Cloudflare rejects (401) needs more than that.
    assert_eq!(said.iter().filter(|line| *line == how).count(), 1, "{said:?}");
    assert!(said.iter().position(|line| line == how) < said.iter().position(|line| line == CHOICE), "{said:?}");
    assert_eq!(said.last().unwrap(), "result: sending already enabled for example.com");
    assert_eq!((fixture.tokens(), fixture.files()), (vec!["shared-token".to_string(); 3], before));
}

#[test]
fn a_token_replaced_in_env_while_the_choice_is_open_is_the_one_checked_again() {
    // One that was removed leaves the refused one to try, and CLOUDFLARE_API_TOKEN is never sent.
    for (saved, sent) in [
        ("own-token", vec!["shared-token", "own-token"]),
        ("", vec!["shared-token", "shared-token"]),
        ("main-token", vec!["shared-token"]),
    ] {
        let fixture = with_token(Layout::Split, [refused(401, 10101), enabled()]);
        let env = format!("CLOUDFLARE_API_TOKEN=main-token\nCF_SENDING_TOKEN={saved}\n");
        let mut files = fixture.files();
        files.insert(".env".into(), env.clone());
        let path = fixture.env_path();
        let prompts = Scripted::new([Answer::Pick(0)]).before(CHOICE, move || write_private(&path, env.as_bytes()));
        let (result, said) = told(&fixture, Dmarc::Auto, prompts);
        match saved {
            "main-token" => assert!(matches!(result, Err(Error::Config(_))), "{result:?}"),
            _ => result.unwrap(),
        }
        assert_eq!(questions(&said), [CHOICE]);
        assert_eq!((fixture.tokens(), fixture.files()), (sent.into_iter().map(String::from).collect(), files));
    }
}

#[test]
fn another_token_after_a_refusal_is_only_for_this_domain() {
    let empty = || listed(json!([]));
    let lists = [refused(403, 10102), refused(403, 10102), empty(), empty(), enabled()];
    let fixture = with_token(Layout::Split, lists);
    let pasted = ["main-token", "bad-token", "own-token"].map(Answer::Typed);
    let answers = [Answer::Pick(1)].into_iter().chain(pasted).chain([Answer::Yes]);
    let (result, said) = told(&fixture, Dmarc::Reject, Scripted::new(answers));
    result.unwrap();
    assert_eq!(questions(&said), [CHOICE, PASTE, PASTE, PASTE, ONBOARD]);
    assert!(said.contains(&format!("done: sending token verified and saved to .env as {OWN}")), "{said:?}");
    // The refused one is not sent again: the new one is tried, then lists, posts and reads back.
    let sent = ["shared-token", "bad-token", "own-token", "own-token", "own-token", "own-token", "own-token"];
    assert_eq!(fixture.tokens(), sent);
    assert_eq!((fixture.saved("CF_SENDING_TOKEN"), fixture.saved(OWN)), ("shared-token".into(), "own-token".into()));
}

#[test]
fn a_refusal_that_no_other_token_can_fix_offers_no_choice() {
    let account = [(403, 10105), (403, 10203), (403, 10207), (429, 971), (500, 10002)];
    let cases = account.map(|(status, code)| (Layout::Split, status, code));
    // A single file has only one token.
    for (layout, status, code) in cases.into_iter().chain([(Layout::File, 403, 10102), (Layout::File, 401, 10101)]) {
        let fixture = with_token(layout, [refused(status, code)]);
        let before = fixture.files();
        let (result, said) = told(&fixture, Dmarc::Auto, Scripted::new([]));
        let error = failure(result);
        assert!(error.starts_with(&format!("Cloudflare API error: {LIST} (HTTP {status}): ")), "{error}");
        assert_eq!((questions(&said), fixture.files()), (vec![], before), "{status} {code}");
    }
}

#[test]
fn a_refused_onboarding_offers_the_choice_and_asks_nothing_twice() {
    let post = format!("POST {SUBDOMAINS}");
    let empty = || listed(json!([]));
    // A token that may only read: it lists the subdomains before and after the request.
    let another = || vec![Answer::Pick(1), Answer::Typed("own-token")];
    for (then, tried, token) in [(vec![Answer::Pick(0)], 0, "shared-token"), (another(), 1, "own-token")] {
        let lists = std::iter::repeat_with(empty).take(3 + tried).chain([enabled()]);
        let fixture = with_token(Layout::Split, lists);
        fixture.route_raw(&post, [refused(403, 10102), listed(json!({}))]);
        let answers = [Answer::No, Answer::Yes].into_iter().chain(then);
        let (result, said) = told(&fixture, Dmarc::Auto, Scripted::new(answers));
        result.unwrap();
        assert_eq!(questions(&said)[..3], [SEND_AS, ONBOARD, CHOICE]);
        assert_eq!(questions(&said).len(), 3 + tried);
        assert_eq!(fixture.writes().len(), 2);
        assert_eq!(fixture.tokens()[3..], vec![token; 4 + tried]);
    }

    // An error counts for nothing once the domain reads back as enabled.
    let fixture = with_token(Layout::Split, [empty(), enabled()]);
    fixture.route_raw(&post, [refused(403, 10102)]);
    let (result, said) = told(&fixture, Dmarc::Reject, Scripted::new([Answer::Yes]));
    result.unwrap();
    assert_eq!((questions(&said), fixture.writes().len()), (vec![ONBOARD], 1));
}

#[test]
fn a_yes_to_onboarding_is_not_a_yes_to_a_reject_policy() {
    let fixture = with_token(Layout::Split, [listed(json!([]))]);
    fixture.route_raw(&format!("POST {SUBDOMAINS}"), [refused(403, 10102)]);
    fixture.route_raw(DMARC, [monitoring(), missing()]); // the record is gone at the second try
    let (result, said) = told(&fixture, Dmarc::Reject, Scripted::new([Answer::Yes, Answer::Pick(0)]));
    let error = failure(result);
    assert!(error.starts_with("cancelled — nothing was changed"), "{error}");
    assert_eq!(questions(&said), ["confirm: Onboard example.com to Cloudflare Email Sending?", CHOICE, ONBOARD]);
    assert_eq!(fixture.writes().len(), 1);
}

#[test]
fn a_stop_while_a_refused_onboarding_is_tried_again_sends_nothing_more() {
    let fixture = with_token(Layout::Split, [listed(json!([]))]);
    fixture.route_raw(&format!("POST {SUBDOMAINS}"), [refused(403, 10102), listed(json!({}))]);
    // Only the second try finds the record at its first lookup, and says so just before the request.
    fixture.route_raw(DMARC, [missing(), monitoring()]);
    let found = "text:   DMARC: _dmarc.example.com exists (policy p=none) — Cloudflare keeps an existing DMARC record unchanged.\n         v=DMARC1; p=none;\n\n";
    let prompts = Scripted::new([Answer::Yes, Answer::Pick(0)]).stop_after(found);
    let (result, said) = told(&fixture, Dmarc::Monitor, prompts);
    assert!(matches!(result, Err(Error::Cancelled(_))), "{result:?}");
    assert_eq!(questions(&said), ["confirm: Onboard example.com to Cloudflare Email Sending?", CHOICE]);
    assert_eq!((said.last().unwrap().as_str(), fixture.writes().len()), (found, 1));
}

#[test]
fn no_answer_after_a_refusal_changes_nothing_and_says_how_to_go_on() {
    let another = "no other token was given";
    for (answers, what, requests) in [
        (vec![], "no choice was made", 1),
        (vec![Answer::Pick(1)], another, 1),
        (vec![Answer::Pick(1), Answer::Typed("")], another, 1),
        (vec![Answer::Pick(1), Answer::Typed("bad-token")], another, 2), // which Cloudflare refuses too
    ] {
        let fixture = with_token(Layout::Split, [refused(403, 10102)]);
        let before = fixture.files();
        let (result, _) = told(&fixture, Dmarc::Auto, Scripted::new(answers));
        assert_eq!(
            failure(result),
            format!("{what}, so nothing was changed at Cloudflare — run cmail sending enable in an interactive terminal and choose: check again once the token has access to example.com, or use another token for example.com only")
        );
        assert_eq!((fixture.requests(), fixture.files()), (requests, before));
    }
}

#[test]
fn a_stop_while_a_question_about_the_token_is_open_saves_nothing() {
    let another = || vec![Answer::Pick(1), Answer::Typed("own-token")];
    for (exported, answers, question) in [
        (None, vec![Answer::Pick(0)], CHOICE),
        (None, another(), PASTE),
        (None, vec![Answer::Pick(1)], PASTE),
        (Some(""), vec![Answer::Typed("own-token"), Answer::Yes], REPLACE),
    ] {
        let first = if exported.is_some() { enabled() } else { refused(403, 10102) };
        let fixture = with_token(Layout::Split, [first, enabled()]);
        if let Some(value) = exported {
            std::env::set_var("CF_SENDING_TOKEN", value); // the next fixture removes it
        }
        let before = fixture.files();
        let (result, _) = told(&fixture, Dmarc::Auto, Scripted::new(answers).stop_after(question));
        assert!(matches!(result, Err(Error::Cancelled(_))), "{question}: {result:?}");
        assert_eq!((fixture.writes(), fixture.files()), (vec![], before));
    }
}

#[test]
fn a_token_saved_during_the_paste_is_replaced_only_after_a_yes() {
    for (answer, shared, own) in [(Answer::Yes, "own-token", ""), (Answer::No, "saved-token", "own-token")] {
        let fixture = fixture(Layout::Split, CONFIG);
        fixture.route_raw(LIST, [enabled()]);
        let path = fixture.env_path();
        let prompts = Scripted::new([Answer::Typed("own-token"), answer]).before(PASTE, move || {
            write_private(&path, b"CLOUDFLARE_API_TOKEN=main-token\nCF_SENDING_TOKEN=saved-token\n");
        });
        let (result, said) = told(&fixture, Dmarc::Auto, prompts);
        result.unwrap();
        assert_eq!(questions(&said), [PASTE, REPLACE]);
        assert_eq!((fixture.saved("CF_SENDING_TOKEN").as_str(), fixture.saved(OWN).as_str()), (shared, own));
    }
}

#[test]
fn a_refused_exported_token_offers_no_choice() {
    let empty = || listed(json!([]));
    let warning = "warn: this run used the exported CF_SENDING_TOKEN, which goes before CF_SENDING_TOKEN in .env: unset it, or replace it with a token that has access to example.com".to_string();
    for (layout, exported, lists, answers) in [
        (Layout::Split, "exported-token", vec![refused(403, 10102)], vec![]),
        (Layout::Split, "shared-token", vec![refused(403, 10102)], vec![]), // it would hide a new one too
        (Layout::Split, "exported-token", vec![empty()], vec![Answer::Yes]),
        (Layout::File, "exported-token", vec![refused(403, 10102)], vec![]),
    ] {
        let fixture = with_token(layout, lists);
        fixture.route_raw(&format!("POST {SUBDOMAINS}"), [refused(403, 10102)]);
        std::env::set_var("CF_SENDING_TOKEN", exported); // the next fixture removes it
        let before = fixture.files();
        let (result, said) = told(&fixture, Dmarc::Reject, Scripted::new(answers));
        assert!(failure(result).starts_with("Cloudflare API error: "));
        assert!(questions(&said).iter().all(|question| *question == ONBOARD), "{said:?}");
        assert_eq!(said.contains(&warning), layout == Layout::Split, "{said:?}");
        assert!(fixture.tokens().iter().all(|token| token == exported));
        assert_eq!(fixture.files(), before);
    }
}

#[test]
fn the_plan_offers_no_choice_after_a_refusal() {
    let fixture = with_token(Layout::Split, [refused(403, 10102)]);
    let prompts = Scripted::new([]);
    let result = Enable::load(fixture.source(), Dmarc::Auto).unwrap().plan(&Context::new(&prompts));
    assert!(matches!(result, Err(Error::Fail(_))), "{result:?}");
    assert_eq!(questions(&prompts.transcript()), Vec::<&str>::new());
}

/// The command line refuses such a domain before this; another program may not.
#[test]
fn a_domain_that_is_not_configured_says_to_run_setup_first() {
    let load = |fixture: &Fixture| {
        let source = Source { domain: Some("new.example".into()), ..fixture.source() };
        std::env::set_var("CF_ZONE_ID", "c".repeat(32)); // the next fixture removes it
        Enable::load(source, Dmarc::Auto)
    };
    for (token, problem) in [
        ("", "no token input"),
        (
            "CF_SENDING_TOKEN=main-token\n",
            "CF_SENDING_TOKEN must be a separate sending-only token, not CLOUDFLARE_API_TOKEN",
        ),
    ] {
        let fixture = Fixture::with(Layout::Split, &format!("{CONFIG}{token}"));
        let error = load(&fixture).and_then(|enable| enable.run_in(&Context::new(&Scripted::new([])))).unwrap_err();
        let said = error.problem().unwrap().sentence(&Commands);
        assert!(said.starts_with(problem), "{said}");
        assert!(said.ends_with(", and new.example is not in domains.json — run cmail setup first"), "{said}");
    }
    let fixture = Fixture::with(Layout::Split, CONFIG);
    fixture.route_raw("GET /dns-query?name=_dmarc.new.example&type=TXT", [missing()]);
    let plan = load(&fixture).unwrap().plan(&Context::new(&Scripted::new([]))).unwrap();
    let token = plan.actions.iter().find(|action| action.name == "token").unwrap();
    assert_eq!((token.state.as_str(), token.next.as_str()), ("blocked", "Run cmail setup first."));
}
