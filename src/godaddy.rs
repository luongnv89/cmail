//! GoDaddy automation through the external `gddy` CLI (opt-in: REGISTRAR=godaddy).

use crate::config::{self, Config};
use crate::context::{Context, Nameservers, SETUP_STEPS};
use crate::error::{config_error, die, Problem, Result, Step};
use crate::find_tool;
use crate::prompt::confirm_typed;
use crate::setup::check_inbox;
use serde_json::Value;
use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// How a gddy call's output is wired.
#[derive(Clone, Copy)]
pub enum Io {
    /// Capture stdout; discard stderr.
    Capture,
    /// Capture stdout; show stderr.
    CaptureShowErrors,
    /// Show stdout on stderr (results stay pipeable).
    ToStderr,
    /// Discard everything.
    Silent,
}

/// Run `gddy ARGS --timeout Ns` with GDDY_ENV and GDDY_PAT exported; gddy is found with
/// [`find_tool`]. Login waits up to --wait-timeout; everything else uses --timeout. A login wait
/// the user stops ends gddy at once; every other call runs to its end.
pub fn gddy(ctx: &Context<'_>, config: &Config, args: &[&str], io: Io) -> (bool, String) {
    let Some(program) = find_tool(ctx, "gddy") else { return (false, String::new()) };
    let login = args.len() >= 2 && args[0] == "auth" && args[1] == "login";
    let timeout = if login { ctx.wait_timeout } else { ctx.timeout as u64 };
    let mut command = Command::new(program);
    command.args(args).arg("--timeout").arg(format!("{timeout}s")).env("GDDY_ENV", config.get("GDDY_ENV"));
    if !config.get("GDDY_PAT").is_empty() {
        command.env("GDDY_PAT", config.get("GDDY_PAT"));
    }
    if !ctx.tool_dirs.is_empty() {
        // A gddy started as `#!/usr/bin/env python3` looks for its interpreter there too.
        let path = std::env::var_os("PATH").unwrap_or_default();
        let dirs = std::env::split_paths(&path).chain(ctx.tool_dirs.iter().cloned());
        if let Ok(joined) = std::env::join_paths(dirs) {
            command.env("PATH", joined);
        }
    }
    if ctx.capture_tool_output {
        return run_captured(ctx, &mut command, io, login);
    }
    let (stdout, stderr) = match io {
        Io::Capture => (Stdio::piped(), Stdio::null()),
        Io::CaptureShowErrors => (Stdio::piped(), Stdio::inherit()),
        Io::ToStderr => (Stdio::from(std::io::stderr()), Stdio::inherit()),
        Io::Silent => (Stdio::null(), Stdio::null()),
    };
    match command.stdout(stdout).stderr(stderr).output() {
        Ok(output) => (output.status.success(), String::from_utf8_lossy(&output.stdout).into_owned()),
        Err(_) => (false, String::new()),
    }
}

/// [`gddy`] for a program without a terminal: what it would show on stderr goes to `ctx.note`
/// line by line as it comes, so a sign-in link shows while login still waits for it.
///
/// It ends once gddy has exited, not when its output ends: a program gddy leaves running, such as
/// a browser it opened, can hold the output open long after. What comes within [`AFTER_EXIT`] of
/// the exit is still taken; the readers are left to finish on their own.
///
/// `cancellable` marks a wait that changes nothing, such as the sign-in: when the user stops the
/// run, gddy is killed and reaped at once instead of waiting out its timeout. A call that changes
/// something, such as a purchase, is never killed mid-flight.
fn run_captured(ctx: &Context<'_>, command: &mut Command, io: Io, cancellable: bool) -> (bool, String) {
    let (stdout, stderr) = match io {
        Io::Capture => (Stdio::piped(), Stdio::null()),
        Io::CaptureShowErrors | Io::ToStderr => (Stdio::piped(), Stdio::piped()),
        Io::Silent => (Stdio::null(), Stdio::null()),
    };
    let Ok(mut child) = command.stdin(Stdio::null()).stdout(stdout).stderr(stderr).spawn() else {
        return (false, String::new());
    };
    let (send, received) = channel();
    if let Some(out) = child.stdout.take() {
        let send = send.clone();
        match io {
            Io::ToStderr => std::thread::spawn(move || send_lines(out, &send)),
            _ => std::thread::spawn(move || send_bytes(out, &send)),
        };
    }
    if let Some(err) = child.stderr.take() {
        let send = send.clone();
        std::thread::spawn(move || send_lines(err, &send));
    }
    drop(send);
    let (mut captured, mut exited, mut until) = (Vec::new(), None, None);
    loop {
        if cancellable && ctx.prompts.cancelled() {
            // The user stopped the wait: end gddy now rather than wait out its timeout.
            let _ = child.kill();
            let _ = child.wait();
            return (false, String::from_utf8_lossy(&captured).into_owned());
        }
        let wait = until.map_or(POLL, |until: Instant| until.saturating_duration_since(Instant::now()).min(POLL));
        match received.recv_timeout(wait) {
            Ok(Output::Line(line)) => ctx.note(&line),
            Ok(Output::Bytes(bytes)) => captured.extend(bytes),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if exited.is_none() {
            exited = match child.try_wait() {
                Ok(Some(status)) => Some(status.success()),
                Ok(None) => None,
                Err(_) => Some(false),
            };
            if exited.is_some() {
                until = Some(Instant::now() + AFTER_EXIT);
            }
        }
        if until.is_some_and(|until| Instant::now() >= until) {
            break;
        }
    }
    let ok = exited.unwrap_or_else(|| child.wait().is_ok_and(|status| status.success()));
    (ok, String::from_utf8_lossy(&captured).into_owned())
}

/// How often [`run_captured`] looks whether gddy has exited.
const POLL: Duration = Duration::from_millis(50);
/// How long [`run_captured`] still takes output once gddy has exited.
const AFTER_EXIT: Duration = Duration::from_millis(500);

/// What a reader of gddy's output sends.
enum Output {
    /// A line to show.
    Line(String),
    /// Part of the output to return.
    Bytes(Vec<u8>),
}

/// Send what `stream` has, as it comes, until it ends.
fn send_bytes(mut stream: impl Read, send: &Sender<Output>) {
    let mut buffer = [0; 8192];
    while let Ok(read @ 1..) = stream.read(&mut buffer) {
        let _ = send.send(Output::Bytes(buffer[..read].to_vec()));
    }
}

/// Send each line of `stream` that is not blank, until it ends.
fn send_lines(stream: impl Read, send: &Sender<Output>) {
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line).is_ok_and(|read| read > 0) {
        let text = String::from_utf8_lossy(&line);
        if !text.trim().is_empty() {
            let _ = send.send(Output::Line(text.trim_end().to_string()));
        }
        line.clear();
    }
}

/// A live (unexpired) gddy login exists for the selected environment.
pub fn auth_available(ctx: &Context<'_>, config: &Config) -> bool {
    let (_, out) = gddy(ctx, config, &["auth", "status", "--json"], Io::Capture);
    serde_json::from_str::<Value>(&out).is_ok_and(|v| {
        v["data"].as_array().is_some_and(|items| {
            items.iter().any(|i| i["env"].as_str() == Some(config.get("GDDY_ENV")) && i["expired"] == false)
        })
    })
}

pub fn ensure_auth(ctx: &Context<'_>, config: &Config) -> Result<()> {
    let env = config.get("GDDY_ENV").to_string();
    ctx.step(&format!("GoDaddy authentication ({env})"));
    ctx.check()?;
    if !config.get("GDDY_PAT").is_empty() {
        ctx.done("GDDY_PAT set — using PAT");
        return Ok(());
    }
    if !auth_available(ctx, config) {
        ctx.info("no valid credential — starting OAuth (a browser window will open)");
        ctx.check()?;
        let (ok, _) = gddy(ctx, config, &["auth", "login", "--env", &env], Io::ToStderr);
        ctx.check()?;
        if !ok {
            return die(Problem::new("gddy auth login failed")
                .next(" — ", format!("check network/browser access and the correct GoDaddy account; retry gddy auth login --env {env}, then re-run "))
                .step(Step::Setup)
                .and(format!(". If using a PAT, renew/recreate it for {env} and update GDDY_PAT privately (never paste it into logs)")));
        }
    }
    ctx.done("gddy authenticated");
    Ok(())
}

/// Pick an owned domain, or offer registration of a new one; saves DOMAIN and the answers held until now.
pub fn pick_domain(ctx: &Context<'_>, config: &mut Config) -> Result<()> {
    ctx.step("Choose domain");
    if !config.get("DOMAIN").is_empty() {
        ctx.done(&format!("DOMAIN={} (from config)", config.get("DOMAIN")));
        return Ok(());
    }
    let names = owned_domains(ctx, config)?;
    if !names.is_empty() {
        let mut text = String::from("Your GoDaddy domains:\n");
        for name in &names {
            text.push_str(&format!("  - {name}\n"));
        }
        text.push_str("  - (type any other name to register a new one)\n");
        ctx.text(&text);
    }
    let Some(value) = ctx.prompts.ask("domain to use", false) else {
        return die(Problem::new("domain input unavailable")
            .next(" — ", "run ")
            .step(Step::AnswerSetup)
            .and(", or set DOMAIN in your private config"));
    };
    if value.is_empty() {
        return die(Problem::new("domain required")
            .next(" — ", "set DOMAIN in your private config or enter a domain when re-running ")
            .step(Step::Setup));
    }
    if !config::domain_valid(&value) {
        return config_error("DOMAIN must be a domain name without a scheme or path");
    }
    check_inbox(config.get("DEST_EMAIL"), &value)?; // before the domain is bought or saved
    if !names.contains(&value) {
        register_if_new(ctx, config, &value)?;
    }
    config.answer(ctx, "DOMAIN", &value)
}

/// The domains of the GoDaddy account, sorted.
pub fn owned_domains(ctx: &Context<'_>, config: &Config) -> Result<Vec<String>> {
    let env = config.get("GDDY_ENV").to_string();
    let (ok, out) = gddy(ctx, config, &["domain", "list", "--env", &env, "--json"], Io::Capture);
    if !ok {
        return die(Problem::new("could not list GoDaddy domains")
            .next(" — ", format!("check network, account access and gddy auth login --env {env}; renew GDDY_PAT privately if used. Check domains in the GoDaddy dashboard or run gddy domain list --env {env} --json, then re-run "))
            .step(Step::Setup));
    }
    let names: Option<Vec<String>> = serde_json::from_str::<Value>(&out).ok().and_then(|v| {
        v["data"].as_array().map(|items| {
            let mut names: Vec<String> = items
                .iter()
                .filter_map(|i| {
                    i["domain"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .or_else(|| i["name"].as_str().filter(|s| !s.is_empty()))
                })
                .map(str::to_string)
                .collect();
            names.sort();
            names
        })
    });
    let Some(names) = names else {
        return die(Problem::new("could not read GoDaddy domain list")
            .next(" — ", format!("check gddy domain list --env {env} --json and your GoDaddy dashboard; update gddy if its response format changed, then re-run "))
            .step(Step::Setup));
    };
    Ok(names)
}

/// Buy `domain` unless the account already has it: only after a yes, the quote shown, and the
/// name typed back exactly.
pub fn register_if_new(ctx: &Context<'_>, config: &Config, domain: &str) -> Result<()> {
    let env = config.get("GDDY_ENV").to_string();
    if gddy(ctx, config, &["domain", "get", domain, "--env", &env], Io::Silent).0 {
        return Ok(());
    }
    ctx.warn(format!(
        "could not confirm {domain} in your GoDaddy account — check the dashboard, network and authentication before considering a purchase"
    ));
    if !gddy(ctx, config, &["domain", "available", domain, "--env", &env], Io::ToStderr).0 {
        return die(Problem::new(format!("could not check availability for {domain}"))
            .next(" — ", format!("check network, gddy auth login --env {env} and the GoDaddy dashboard, then re-run "))
            .step(Step::Setup)
            .and("; do not purchase until ownership/availability is clear"));
    }
    if !ctx.prompts.confirm("attempt registration via gddy now? (charges your GoDaddy account)") {
        return die(Problem::new("registration declined")
            .next(" — ", format!("check whether you already own {domain} in GoDaddy; register it if needed, then set DOMAIN and re-run "))
            .step(Step::Setup));
    }
    let (ok, out) =
        gddy(ctx, config, &["domain", "quote", domain, "--env", &env, "--json", "--fields", "all"], Io::Capture);
    if !ok {
        return die(Problem::new("quote failed")
            .next(" — ", format!("check network, authentication for {env} and domain availability. Check GoDaddy orders and domain ownership before retrying any purchase; once resolved, re-run "))
            .step(Step::Setup));
    }
    let quote: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
    let d = &quote["data"];
    let nonempty = |v: &Value| v.as_str().is_some_and(|s| !s.is_empty());
    let agreements_ok = d["requiredAgreements"].as_array().is_some_and(|list| {
        list.iter().all(|a| nonempty(&a["title"]) && a["url"].as_str().is_some_and(|u| u.starts_with("https://")))
    });
    let valid = d["domain"].as_str() == Some(domain)
        && d["available"] == true
        && nonempty(&d["price"])
        && nonempty(&d["currency"])
        && agreements_ok
        && nonempty(&d["quoteToken"]);
    if !valid {
        return die(Problem::new("quote missing price, token, or agreement title/link")
            .next("; ", "inspect gddy domain quote before purchasing"));
    }
    let token = d["quoteToken"].as_str().unwrap().to_string();
    let mut summary = serde_json::Map::new();
    for key in ["domain", "price", "currency", "period", "renewalPrice", "fees", "requiredAgreements"] {
        summary.insert(key.into(), d.get(key).cloned().unwrap_or(Value::Null));
    }
    ctx.text(&format!("{}\n", serde_json::to_string_pretty(&Value::Object(summary)).unwrap_or_default()));
    if !confirm_typed(
        ctx.prompts,
        &format!("purchase {domain} at the quoted price, including fees, and accept the displayed agreements?"),
        domain,
    ) {
        return die(Problem::new("purchase declined — no purchase requested")
            .next("; ", "check GoDaddy orders/domain ownership, then re-run ")
            .step(Step::Setup)
            .and(" when ready"));
    }
    let args = ["domain", "purchase", "--quote-token", &token, "--agree", "--confirm", "--env", &env];
    if !gddy(ctx, config, &args, Io::Silent).0 {
        return die(Problem::new("purchase failed — the outcome may be uncertain")
            .next("; ", format!("check GoDaddy orders, billing and domain ownership BEFORE retrying purchase to avoid duplicate charges. Check network/authentication for {env}; if purchased, set DOMAIN and re-run "))
            .step(Step::Setup)
            .and("; otherwise resolve the order or contact GoDaddy support first"));
    }
    ctx.done(&format!("registered {domain}"));
    Ok(())
}

pub fn normalize_nameservers(list: &[String]) -> Vec<String> {
    let mut out: Vec<String> = list.iter().map(|n| n.to_ascii_lowercase().trim_end_matches('.').to_string()).collect();
    out.sort();
    out.dedup();
    out
}

/// Current GoDaddy nameservers, normalized; `None` when unreadable.
pub fn current_nameservers(json: &str) -> Option<Vec<String>> {
    let v: Value = serde_json::from_str(json).ok()?;
    let list = v["data"]["nameServers"].as_array()?;
    if list.is_empty() || !list.iter().all(|n| n.as_str().is_some_and(|s| !s.is_empty())) {
        return None;
    }
    Some(normalize_nameservers(&list.iter().map(|n| n.as_str().unwrap().to_string()).collect::<Vec<_>>()))
}

/// Point the domain at Cloudflare after an explicit confirmation; skip when it already does.
pub fn set_nameservers(ctx: &Context<'_>, config: &Config, nameservers: &[String]) -> Result<()> {
    let domain = config.get("DOMAIN").to_string();
    let env = config.get("GDDY_ENV").to_string();
    ctx.step_of(5, SETUP_STEPS, &format!("GoDaddy: point {domain} nameservers at Cloudflare"));
    let (ok, out) = gddy(ctx, config, &["domain", "get", &domain, "--env", &env, "--json"], Io::CaptureShowErrors);
    if !ok {
        return die(Problem::new("could not verify current nameservers — no change applied")
            .next("; ", format!("check network, account access and gddy auth login --env {env}. Check GoDaddy dashboard > domain > DNS > Nameservers, or gddy domain get {domain} --env {env} --json, then re-run "))
            .step(Step::Setup));
    }
    let Some(current) = current_nameservers(&out) else {
        return die(Problem::new("could not read current nameservers — no change applied")
            .next("; ", format!("inspect GoDaddy dashboard > domain > DNS > Nameservers, or gddy domain get {domain} --env {env} --json. Check/update gddy for response-format issues, then re-run "))
            .step(Step::Setup));
    };
    let desired = normalize_nameservers(nameservers);
    let listed = nameservers.join(" ");
    if current == desired {
        ctx.done(&format!("nameservers already point at Cloudflare: {listed} — skipping update"));
        return Ok(());
    }
    ctx.note(format!("current nameservers: {}", serde_json::to_string(&current).unwrap_or_default()));
    ctx.note(format!("desired nameservers: {}", serde_json::to_string(&desired).unwrap_or_default()));
    ctx.warn(format!(
        "this replaces ALL nameservers for {domain} — copy existing DNS records (web, mail/MX, TXT and other services) to Cloudflare first or those services may break"
    ));
    // DRY_RUN=1 never reaches this step: setup then runs the read-only plan instead.
    let mut args: Vec<&str> = vec!["domain", "nameservers", "set"];
    for ns in nameservers {
        args.push("--nameserver");
        args.push(ns);
    }
    args.extend([domain.as_str(), "--env", env.as_str()]);
    // Until the user agrees nothing is sent, so after a No or an interrupt here the nameservers are as they were.
    ctx.reached_nameservers(Nameservers::NotReached);
    if !ctx.prompts.confirm("apply nameserver change") {
        return die(Problem::new("aborted before nameserver change")
            .next(" — ", "migrate existing DNS records to Cloudflare, then re-run ")
            .step(Step::Setup)
            .and(" when ready"));
    }
    ctx.reached_nameservers(Nameservers::Update);
    if !gddy(ctx, config, &args, Io::Silent).0 {
        return die(Problem::new("nameserver update failed — it may still have applied")
            .next("; ", format!("check GoDaddy dashboard > domain > DNS > Nameservers or gddy domain get {domain} --env {env} --json against the desired nameservers above. Check network/authentication and domain permissions/locks; once resolved, re-run "))
            .step(Step::Setup)
            .and(" (matching nameservers skip the write)"));
    }
    ctx.done(&format!(
        "nameservers set: {listed} (change submitted) — allow DNS propagation; verify in the GoDaddy dashboard or with gddy domain get {domain} --env {env} --json"
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::{Progress, Prompts, Wait, Waited};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    /// Prompts that answer nothing and read a cancel flag the test sets, as the app does.
    struct Stop(Arc<AtomicBool>);

    impl Prompts for Stop {
        fn confirm(&self, _: &str) -> bool {
            false
        }
        fn type_phrase(&self, _: &str, _: &str) -> Option<String> {
            None
        }
        fn choose(&self, _: &str, _: &[String]) -> Option<usize> {
            None
        }
        fn ask(&self, _: &str, _: bool) -> Option<String> {
            None
        }
        fn pause(&self) -> bool {
            false
        }
        fn wait(&self, _: &Wait<'_>) -> Waited {
            Waited::Elapsed
        }
        fn open_link(&self, _: &str) {}
        fn progress(&self, _: Progress<'_>) {}
        fn cancelled(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }

    #[test]
    fn nameserver_normalization() {
        let got =
            current_nameservers(r#"{"data":{"nameServers":["Bob.NS.cloudflare.com.","alice.ns.cloudflare.com"]}}"#);
        assert_eq!(got, Some(vec!["alice.ns.cloudflare.com".into(), "bob.ns.cloudflare.com".into()]));
        assert_eq!(current_nameservers(r#"{"data":{"nameServers":[]}}"#), None);
        assert_eq!(current_nameservers("not json"), None);
    }

    #[test]
    fn a_cancelled_sign_in_wait_ends_gddy_at_once() {
        let stopped = Arc::new(AtomicBool::new(true));
        let stop = Stop(Arc::clone(&stopped));
        let ctx = Context::new(&stop);
        let mut command = Command::new("sh");
        command.arg("-c").arg("sleep 30");
        let started = Instant::now();
        let (ok, _) = run_captured(&ctx, &mut command, Io::Capture, true);
        assert!(!ok, "a killed sign-in did not succeed");
        assert!(started.elapsed() < Duration::from_secs(5), "the kill took {:?}", started.elapsed());
    }

    #[test]
    fn a_call_that_changes_something_runs_to_its_end_even_when_cancelled() {
        let stopped = Arc::new(AtomicBool::new(true));
        let stop = Stop(Arc::clone(&stopped));
        let ctx = Context::new(&stop);
        let mut command = Command::new("sh");
        command.arg("-c").arg("sleep 1");
        let started = Instant::now();
        let (ok, _) = run_captured(&ctx, &mut command, Io::Capture, false);
        assert!(ok, "a call that changes something is never killed mid-flight");
        assert!(started.elapsed() >= Duration::from_secs(1), "the call was cut short at {:?}", started.elapsed());
    }
}
