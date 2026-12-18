//! Several operations in one process, each with its own context.

#[path = "support/probe.rs"]
mod probe;
#[allow(dead_code)] // this file needs only part of it
mod support;

use cmail::context::{Context, Nameservers};
use cmail::error::{Error, Result};
use cmail::forward::{Action, Forward, Request};
use probe::Probe;
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use support::{Answer, Fixture, Scripted};

const ACCOUNT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn config(domain: &str) -> String {
    format!("DOMAIN={domain}\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN=synthetic-token\n")
}

/// hello@DOMAIN forwards to owner@example.net. Changing it works only when `writable`.
fn routes(fixture: &Fixture, domain: &str, zone: &str, writable: bool) {
    let rules = format!("/zones/{zone}/email/routing/rules");
    let rule = |destination: &str| {
        json!({
            "id": "r1", "enabled": true,
            "matchers": [{"type": "literal", "field": "to", "value": format!("hello@{domain}")}],
            "actions": [{"type": "forward", "value": [destination]}],
        })
    };
    fixture.route(&format!("GET /zones?name={domain}"), json!([{"id": zone, "name": domain}]));
    fixture.route(&format!("GET /zones/{zone}"), json!({"id": zone, "name": domain, "account": {"id": ACCOUNT}}));
    fixture.route(&format!("GET {rules}?per_page=50&page=1"), json!([rule("owner@example.net")]));
    fixture.route(&format!("GET {rules}/r1"), rule("work@example.org"));
    if writable {
        fixture.route(&format!("PUT {rules}/r1"), rule("work@example.org"));
    }
    fixture.route(
        &format!("GET /accounts/{ACCOUNT}/email/routing/addresses?per_page=50&page=1"),
        json!([{"email": "work@example.org", "verified": "2026-01-01T00:00:00Z"}]),
    );
}

/// One `forward` run: its result, what it said, the requests it announced and its final step.
type Outcome = (Result<()>, Vec<String>, Vec<String>, String);

fn forward(path: PathBuf, step: &str, timeout: u32, asked: &dyn Fn()) -> Outcome {
    let prompts = Probe::new([Answer::Yes], 0, asked);
    let mut ctx = Context::new(&prompts);
    ctx.timeout = timeout;
    ctx.step_silently(step);
    let action = Action::Destination("work@example.org".into());
    let request = Request { address: "hello".into(), domain: None, action, cmail: "cmail".into() };
    let result = Forward::load(path, request).and_then(|forward| forward.run_in(&ctx));
    let reached = ctx.trail().step();
    (result, prompts.scripted.transcript(), prompts.requests.into_inner(), reached)
}

#[test]
fn two_operations_at_once_keep_their_own_limits_messages_and_steps() {
    let fixture = Fixture::new(&config("example.com"));
    let other = fixture.config_path().with_file_name("other.env");
    std::fs::copy(fixture.config_path(), &other).unwrap(); // keeps mode 600
    std::fs::write(&other, config("example.org")).unwrap();
    routes(&fixture, "example.com", &"a".repeat(32), true);
    routes(&fixture, "example.org", &"c".repeat(32), false);

    // Both questions are open at the same time, so neither run ends before the other is under way.
    let open = AtomicUsize::new(0);
    let asked = || {
        open.fetch_add(1, Ordering::SeqCst);
        let started = Instant::now();
        while open.load(Ordering::SeqCst) < 2 {
            assert!(started.elapsed() < Duration::from_secs(10), "the other run never asked its question");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let (good, bad) = std::thread::scope(|scope| {
        let good = scope.spawn(|| forward(fixture.config_path(), "first", 5, &asked));
        let bad = scope.spawn(|| forward(other.clone(), "second", 9, &asked));
        (good.join().unwrap(), bad.join().unwrap())
    });

    let (result, said, requests, step) = good;
    result.unwrap();
    assert_eq!(step, "first");
    assert!(said.iter().all(|line| !line.contains("hello@example.org") && !line.starts_with("warn:")), "{said:?}");
    assert!(requests.len() > 4 && requests.iter().all(|line| line.ends_with("(timeout 5s)")), "{requests:?}");

    // The refused write is explained to the run it belongs to, and only there.
    let (result, said, requests, step) = bad;
    assert!(matches!(result, Err(Error::Fail(_))), "{result:?}");
    assert_eq!(step, "second");
    assert!(said.iter().all(|line| !line.contains("hello@example.com")), "{said:?}");
    assert!(said.last().unwrap().starts_with("warn: Cloudflare service error"), "{said:?}");
    assert!(requests.len() > 4 && requests.iter().all(|line| line.ends_with("(timeout 9s)")), "{requests:?}");

    assert!(fixture.config().contains("DEST_EMAIL='work@example.org'"), "{}", fixture.config());
    assert_eq!(std::fs::read_to_string(&other).unwrap(), config("example.org"));
}

#[test]
fn a_new_operation_starts_clean() {
    let prompts = Scripted::new([]);
    let first = Context::new(&prompts);
    first.step_of(5, 9, "GoDaddy: point example.com nameservers at Cloudflare");
    first.reached_nameservers(Nameservers::Update);

    let second = Context::new(&prompts);
    assert_eq!(second.trail().step(), "startup");
    assert_eq!(second.trail().nameservers(), Nameservers::NotReached);
    second.reached_nameservers(Nameservers::Manual);
    assert_eq!(first.trail().nameservers(), Nameservers::Update);
    assert!(first.trail().step().starts_with("GoDaddy: point"));
}

#[test]
fn a_stopped_wait_ends_the_operation() {
    let prompts = Probe::new([], 1, &|| ());
    let ctx = Context::new(&prompts);
    ctx.wait("activation", Instant::now(), "pending", 20).unwrap();
    let error = ctx.wait("activation", Instant::now(), "pending", 20).unwrap_err();
    assert!(matches!(&error, Error::Cancelled(message) if message == "stopped waiting for activation"), "{error:?}");
    assert_eq!(error.code(), 130);
}
