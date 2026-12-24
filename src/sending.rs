//! `cmail sending enable`: onboard DOMAIN to Cloudflare Email Sending with a
//! separate sending-only token, without letting Cloudflare publish `p=reject`
//! over a domain that other services still send as.
//!
//! Every `/email/sending/*` call uses CF_SENDING_TOKEN; CLOUDFLARE_API_TOKEN is
//! never sent there. DMARC is read over public DNS (DoH) only; cmail never
//! writes DNS records.
//!
//! `Enable::load` reads the configuration, then `Enable::run_in` or `Enable::plan` does the work, so
//! a program can refuse in between (the command line does, without a terminal).

use crate::cloudflare::{
    codes_text, nonempty_str, sending_hint, setup_first, stop, transport_reason, warn_transport, ApiError, Cf, Failure,
    ListError, TOKEN_RESOURCES,
};
use crate::config::{value_of, Config, Source, TokenChoice};
use crate::context::Context;
use crate::error::{config_error, die, usage, Error, Problem, Result, Step};
use crate::output::{check, Check};
use crate::program::Program;
use crate::prompt::link_note;
use crate::setup::{save_new_token, warn_if_exported};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

/// Public DNS-over-HTTPS JSON endpoint; tests point CMAIL_DOH_URL at a loopback fixture.
const DOH: &str = "https://cloudflare-dns.com/dns-query";

/// Consecutive unreadable DoH answers the none-mode wait rides out before it stops.
const DOH_RETRIES: u32 = 3;

/// How the reason ends when a domain has more than one DMARC record: the lookup worked, and the user has to act.
const SEVERAL_RECORDS: &str = "DMARC records — receivers ignore them all; keep exactly one";

const NONE_EXPLANATION: &str = "Gmail \"Send mail as\" delivers through Google's servers, which can't sign with your domain's Cloudflare DKIM key, and your SPF only lists Cloudflare. That mail fails DMARC alignment; with p=reject receivers would bounce it. p=none only monitors. After Gmail removes third-party Send-as (January 2027), you can raise it to p=quarantine or p=reject.";

/// What to do when `_dmarc.DOMAIN` has no record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dmarc {
    /// Ask whether the user sends as @DOMAIN from Gmail or another service.
    Auto,
    /// The user adds `p=none` by hand; wait for it before onboarding.
    Monitor,
    /// Cloudflare adds `p=reject`.
    Reject,
}

/// What public DNS says about `_dmarc.DOMAIN`.
#[derive(Debug, PartialEq)]
pub enum DmarcState {
    Present { policy: Option<String>, record: String },
    Missing,
}

/// What onboarding will do about DMARC.
#[derive(Clone, Copy, PartialEq)]
enum Outcome {
    /// An existing record stays; Cloudflare keeps it unchanged.
    Keep,
    /// No record and the user accepts Cloudflare's `p=reject`.
    Reject,
    /// No record and the user must add `p=none` by hand first.
    AddNone,
}

/// A request that Cloudflare refused while DOMAIN is not onboarded; nothing was printed about it yet.
struct Refused {
    method: &'static str,
    path: String,
    error: ApiError,
}

/// `cmail sending enable` with its configuration loaded; nothing has been sent or saved yet.
pub struct Enable {
    config: Config,
    dmarc: Dmarc,
    /// How hints name this program.
    cmail: Program,
}

/// What onboarding would do, from a run that changed nothing.
#[derive(Debug)]
pub struct Plan {
    /// Empty when it is not configured.
    pub domain: String,
    /// `None` when the record was not looked up.
    pub dmarc: Option<DmarcState>,
    pub actions: Vec<Check>,
}

impl Enable {
    pub fn load(source: impl Into<Source>, dmarc: Dmarc) -> Result<Enable> {
        let source = source.into();
        Ok(Enable { config: Config::load(source.path.clone(), &source.overrides())?, dmarc, cmail: "cmail".into() })
    }

    /// How hints name this program: `cmail` unless the caller passes another name, such as
    /// `cmail --domain example.com`, so a hint run as printed is for the same domain.
    pub fn with_cmail(mut self, cmail: impl Into<Program>) -> Enable {
        self.cmail = cmail.into();
        self
    }

    /// True when the configuration allows only the read-only plan (`DRY_RUN=1`).
    pub fn dry_run(&self) -> bool {
        self.config.get("DRY_RUN") == "1"
    }

    /// Onboard DOMAIN, after the questions and one confirmation.
    pub fn run_in(self, ctx: &Context<'_>) -> Result<()> {
        if self.dry_run() {
            let problem = Problem::new("DRY_RUN=1 allows only the read-only plan");
            return usage(problem.next("; ", "set DRY_RUN=0 to enable sending"));
        }
        let (mut config, cmail) = (self.config, self.cmail);
        let domain = config.get("DOMAIN").to_string();
        let zone = config.get("CF_ZONE_ID").to_string();
        require_sending_token(&config).map_err(|error| add_domain_first(error, &config))?;
        if domain.is_empty() || zone.is_empty() {
            let problem = Problem::new("DOMAIN and CF_ZONE_ID are required");
            return config_error(problem.next(" — ", "run ").step(Step::Setup).and(" first"));
        }
        let given = config.get("CF_SENDING_TOKEN").to_string();
        if given.is_empty() {
            ensure_token(ctx, &mut config, &domain, &zone, &cmail, TokenChoice::Ask)
                .map_err(|error| add_domain_first(error, &config))?;
        }
        let (mut dmarc, mut approved) = (self.dmarc, None);
        loop {
            let mut cf = Cf::sending(&config)?; // again after a refusal, as the token may be another one
            cf.set_cmail(&cmail);
            let saved = config.get("CF_SENDING_TOKEN") != given;
            let Some(refused) = enable(ctx, &cf, &zone, &domain, &mut dmarc, &mut approved, saved)? else {
                return Ok(());
            };
            after_refusal(ctx, &mut config, &cf, &zone, refused)?;
        }
    }

    /// Read-only plan: no token flow, writes, prompts, browser or waits. Missing settings
    /// are blocked checks (exit 0, like setup's plan); each lookup runs only when its inputs exist.
    pub fn plan(&self, ctx: &Context<'_>) -> Result<Plan> {
        let (config, cmail) = (&self.config, &self.cmail);
        let (domain, zone) = (config.get("DOMAIN"), config.get("CF_ZONE_ID"));
        require_sending_token(config).map_err(|error| add_domain_first(error, config))?;
        let mut actions: Vec<Check> = Vec::new();
        let mut act =
            |name: &str, state: &str, message: &str, next: &str| actions.push(check(name, state, message, next));
        let missing: Vec<&str> = [("DOMAIN", domain), ("CF_ZONE_ID", zone)]
            .into_iter()
            .filter_map(|(key, value)| value.is_empty().then_some(key))
            .collect();
        if !missing.is_empty() {
            let verb = if missing.len() == 1 { "is" } else { "are" };
            act(
                "config",
                "blocked",
                &format!("{} {verb} not set.", missing.join(" and ")),
                &format!("Run {cmail} setup first."),
            );
        }
        let mut enabled = None;
        let token = !config.get("CF_SENDING_TOKEN").is_empty();
        if token {
            act("token", "ready", "CF_SENDING_TOKEN is set, separate from CLOUDFLARE_API_TOKEN.", "");
        } else {
            let next = match setup_first(config.is_unconfigured(), domain, cmail, "CF_SENDING_TOKEN") {
                Some(_) => format!("Run {cmail} setup first."),
                None => format!(
                    "Run {cmail} sending enable in a terminal to create one, or {} config set CF_SENDING_TOKEN --stdin.",
                    cmail.for_set("CF_SENDING_TOKEN")
                ),
            };
            act("token", "blocked", "CF_SENDING_TOKEN is not set.", &next);
        }
        if !token {
            act("sending", "manual", "Not checked: Email Sending state needs CF_SENDING_TOKEN.", "");
        } else if !missing.is_empty() {
            act("sending", "manual", "Not checked: Email Sending state needs DOMAIN and CF_ZONE_ID.", "");
        } else {
            let mut cf = Cf::sending(config)?;
            cf.set_cmail(cmail);
            let entries = match list_before_write(ctx, &cf, zone)? {
                Ok(entries) => entries,
                Err(Refused { method, path, error }) if error.status == 401 && !error.codes.contains(&10103) => {
                    ctx.note(format!("Cloudflare answered {method} {path} with HTTP 401: {}", error.detail));
                    let grants = format!("one that is active and grants Email Sending · Edit for {domain}");
                    let problem = Problem::new("Cloudflare refused CF_SENDING_TOKEN")
                        .next(" — ", format!("save {grants} with "))
                        .step(Step::Set("CF_SENDING_TOKEN"));
                    return Err(add_domain_first(Error::Fail(problem), config));
                }
                Err(Refused { method, path, error }) => return cf.fail(ctx, method, &path, error),
            };
            let state = find(&entries, domain).map_err(unchanged)?.map(|(_, enabled)| enabled);
            enabled = Some(state == Some(true));
            if state == Some(true) {
                act("sending", "ready", &format!("sending already enabled for {domain}"), "");
            } else {
                act("sending", "planned", &format!("Onboard {domain} to Cloudflare Email Sending."), "");
            }
        }
        let mut dmarc = None;
        if domain.is_empty() {
            act("dmarc", "manual", "Not checked: the _dmarc lookup needs DOMAIN.", "");
        } else if enabled != Some(true) {
            act(
                "records",
                "planned",
                &format!(
                    "Cloudflare adds MX and SPF TXT on cf-bounce.{domain} and DKIM TXT on cf-bounce._domainkey.{domain}."
                ),
                "",
            );
            let state = lookup_dmarc(ctx, domain)?;
            match &state {
                DmarcState::Present { policy, .. } => {
                    act(
                        "dmarc",
                        "ready",
                        &format!(
                            "_dmarc.{domain} exists ({}) — Cloudflare keeps an existing DMARC record unchanged.",
                            policy_text(policy)
                        ),
                        "",
                    );
                }
                DmarcState::Missing => {
                    match self.dmarc {
                        Dmarc::Reject => act(
                            "dmarc",
                            "planned",
                            &format!("Cloudflare adds v=DMARC1; p=reject; and mail other services send as @{domain} will bounce."),
                            "",
                        ),
                        Dmarc::Monitor => act(
                            "dmarc",
                            "blocked",
                            &format!("_dmarc.{domain} is missing; none mode never onboards until it exists."),
                            "Add TXT _dmarc v=DMARC1; p=none; in Cloudflare DNS, then rerun.",
                        ),
                        Dmarc::Auto => act(
                            "dmarc",
                            "manual",
                            &format!("_dmarc.{domain} is missing; a real run asks whether you send as @{domain} elsewhere."),
                            "Pass --dmarc none or --dmarc reject to decide now.",
                        ),
                    }
                }
            }
            dmarc = Some(state);
        }
        Ok(Plan { domain: domain.to_string(), dmarc, actions })
    }
}

/// Refuse CF_SENDING_TOKEN when it is CLOUDFLARE_API_TOKEN: the main token must never reach `/email/sending/*`.
pub(crate) fn require_sending_token(config: &Config) -> Result<()> {
    let main_token = config.get("CLOUDFLARE_API_TOKEN");
    if !main_token.is_empty() && config.get("CF_SENDING_TOKEN") == main_token {
        return config_error(
            Problem::new("CF_SENDING_TOKEN must be a separate sending-only token, not CLOUDFLARE_API_TOKEN")
                .next(" — ", "create one with only Email Sending · Edit and set it with ")
                .step(Step::Set("CF_SENDING_TOKEN")),
        );
    }
    Ok(())
}

/// Until setup adds a domain to `domains.json`, no setting can be saved for it, so an error that says to
/// set one says to run setup first instead.
pub(crate) fn add_domain_first(error: Error, config: &Config) -> Error {
    let domain = config.get("DOMAIN");
    let add = |problem: Problem| match problem.sets() {
        Some(_) if config.is_unconfigured() => problem.setup_first(&format!("{domain} is not in domains.json")),
        _ => problem,
    };
    match error {
        Error::Config(problem) => Error::Config(add(problem)),
        Error::Fail(problem) => Error::Fail(add(problem)),
        error => error,
    }
}

/// Onboard DOMAIN with the token of `cf`, or hand back what Cloudflare refused. `dmarc` and `approved` keep the
/// user's answers, so that another try asks only about what is new. `saved`: this run saved a sending token.
fn enable(
    ctx: &Context<'_>,
    cf: &Cf,
    zone: &str,
    domain: &str,
    dmarc: &mut Dmarc,
    approved: &mut Option<String>,
    saved: bool,
) -> Result<Option<Refused>> {
    ctx.step(&format!("Cloudflare Email Sending: {domain}"));
    let entries = match list_before_write(ctx, cf, zone)? {
        Ok(entries) => entries,
        Err(refused) => return Ok(Some(refused)),
    };
    if find(&entries, domain).map_err(unchanged)?.is_some_and(|(_, enabled)| enabled) {
        ctx.result(format!("sending already enabled for {domain}"));
        return Ok(None);
    }
    // The spike's order: the records Cloudflare adds first, then the DMARC decision.
    ctx.text(&records_preview(domain));
    let state = lookup_dmarc(ctx, domain)?;
    let mut outcome = match (&state, *dmarc) {
        (DmarcState::Present { .. }, _) => Outcome::Keep,
        (DmarcState::Missing, Dmarc::Reject) => Outcome::Reject,
        (DmarcState::Missing, Dmarc::Monitor) => Outcome::AddNone,
        (DmarcState::Missing, Dmarc::Auto) => {
            ctx.warn(format!("_dmarc.{domain} has no DMARC record"));
            let cmail = cf.cmail();
            if ctx
                .prompts
                .confirm(&format!("Do you send as @{domain} from Gmail ({cmail} send-as) or any other service?"))
            {
                *dmarc = Dmarc::Monitor;
                Outcome::AddNone
            } else {
                *dmarc = Dmarc::Reject;
                Outcome::Reject
            }
        }
    };
    let preview = dmarc_preview(domain, &state, outcome);
    ctx.text(&preview);
    if outcome == Outcome::AddNone {
        ctx.text(&none_instructions(domain));
        let (policy, record) = wait_for_dmarc(ctx, domain)?;
        outcome = Outcome::Keep;
        let found = DmarcState::Present { policy: policy.clone(), record };
        ctx.prompts.outdated(&preview, &dmarc_preview(domain, &found, outcome));
        let policy = policy.map(|policy| policy.to_ascii_lowercase());
        ctx.done(&format!("_dmarc.{domain} found — Cloudflare keeps an existing DMARC record unchanged"));
        let others = format!("mail that Gmail or other services send as @{domain}");
        let risk = match policy.as_deref() {
            Some("none") => None,
            Some("reject") => Some(format!("receivers will bounce {others}")),
            Some("quarantine") => Some(format!("receivers will treat {others} as spam")),
            _ => Some("receivers may ignore the record".into()),
        };
        if let Some(risk) = risk {
            ctx.warn(format!(
                "_dmarc.{domain} has {} instead of p=none: {risk}. To only monitor, answer no, change the record to v=DMARC1; p=none; and rerun",
                policy_text(&policy)
            ));
        }
    }
    let question = if outcome == Outcome::Reject {
        format!("Onboard {domain} to Cloudflare Email Sending (Cloudflare adds v=DMARC1; p=reject;)?")
    } else {
        format!("Onboard {domain} to Cloudflare Email Sending?")
    };
    if approved.as_ref() != Some(&question) {
        if !ctx.prompts.confirm(&question) {
            let token = if saved { "the sending token is saved, but " } else { "" };
            return die(format!(
                "cancelled — nothing was changed at Cloudflare; {token}{domain} is not onboarded for sending"
            ));
        }
        *approved = Some(question);
    }
    ctx.check()?; // another try may ask nothing, so a stop during its reads is seen only here
    onboard(ctx, cf, zone, domain)
}

/// Explain what Cloudflare refused, and return only when it is worth another try: the user gave the token more
/// access, or another token is saved. Only beside `domains.json` can a domain have a token of its own.
fn after_refusal(ctx: &Context<'_>, config: &mut Config, cf: &Cf, zone: &str, refused: Refused) -> Result<()> {
    let Refused { method, path, error } = refused;
    cf.explain(ctx, method, &path, &error);
    let key = match config.token_key("CF_SENDING_TOKEN") {
        Some(key) if error.token_may_fix() && !config.is_unconfigured() => key,
        _ => return stop(method, &path, error),
    };
    let domain = config.get("DOMAIN").to_string();
    // Also if the saved one is the same: the next command would use the exported one again, not a new one.
    if std::env::var_os("CF_SENDING_TOKEN").is_some_and(|exported| !exported.is_empty()) {
        ctx.warn(format!(
            "this run used the exported CF_SENDING_TOKEN, which goes before {key} in .env: unset it, or replace it with a token that has access to {domain}"
        ));
        return stop(method, &path, error);
    }
    // More access does not help a token that Cloudflare rejects (401): the hint above says what to do then.
    if error.status == 403 {
        ctx.warn(format!(
            "to give {key} access to {domain}, edit the token at https://dash.cloudflare.com/profile/api-tokens: add a row for {domain} under Zone Resources and keep the others. The token itself stays the same"
        ));
    }
    let options =
        [format!("Check again, once the token has access to {domain}"), format!("Use another token for {domain} only")];
    let question = format!("Cloudflare refused {key} for {domain}. What do you want to do?");
    let chosen = ctx.prompts.choose(&question, &options);
    ctx.check()?;
    match chosen {
        Some(0) => {
            // The user may have replaced the token meanwhile. If none is saved now, the refused one is tried again.
            let saved = config.reread()?.unwrap_or_default();
            let token = value_of(&saved, "CF_SENDING_TOKEN");
            if !token.is_empty() {
                config.put("CF_SENDING_TOKEN", token);
            }
            require_sending_token(config)
        }
        Some(1) => ensure_token(ctx, config, &domain, zone, cf.cmail(), TokenChoice::Own),
        _ => unanswered(ctx, "no choice was made", &domain),
    }
}

/// Stop at a question of [`after_refusal`] that got no answer. It never suggests to set the token, which could be
/// the one that other domains use.
fn unanswered<T>(ctx: &Context<'_>, what: &str, domain: &str) -> Result<T> {
    ctx.check()?;
    die(Problem::new(format!("{what}, so nothing was changed at Cloudflare"))
        .next(" — ", "run ")
        .step(Step::AnswerSending)
        .and(format!(
            " and choose: check again once the token has access to {domain}, or use another token for {domain} only"
        )))
}

/// POST once, then trust only the read-back: an error counts as success only when
/// Cloudflare then lists DOMAIN with `enabled: true`. Otherwise the refused POST is handed back.
fn onboard(ctx: &Context<'_>, cf: &Cf, zone: &str, domain: &str) -> Result<Option<Refused>> {
    let path = format!("/zones/{zone}/email/sending/subdomains");
    let posted = cf.call(ctx, "POST", &path, Some(&json!({"name": domain})), None)?;
    // From here on the write may have happened: every failure says so, with the POST's own answer.
    let entries = list_after_write(ctx, cf, zone, domain, &posted)?;
    let found = find(&entries, domain).map_err(|reason| Error::Fail(unconfirmed(&reason, &posted)))?;
    if let Err(error) = posted {
        if !found.is_some_and(|(_, enabled)| enabled) {
            return Ok(Some(Refused { method: "POST", path, error }));
        }
        ctx.note(format!(
            "Cloudflare answered HTTP {} to the request, but {domain} now reads back as enabled",
            error.status
        ));
    }
    let Some((entry, true)) = found else {
        return die(Problem::new(format!(
            "Cloudflare accepted the request but {domain} does not read back as enabled for sending"
        ))
        .next(" — ", "check Compute > Email Service > Email Sending in the dashboard before retrying"));
    };
    let mut lines = vec![format!("Email Sending enabled for {domain}")];
    match subdomain_id(entry) {
        None => ctx.warn(
            "Cloudflare returned no usable subdomain id — skipping the DNS record read-back; see Compute > Email Service > Email Sending in the dashboard",
        ),
        Some(id) => {
            // Onboarding is already confirmed; a failed record listing is reported, not fatal.
            let dns = format!("/zones/{zone}/email/sending/subdomains/{id}/dns");
            match cf.attempt(ctx, "GET", &dns, None, None) {
                Err(failure) => ctx.warn(format!(
                    "could not read the DNS records Cloudflare manages for sending ({}) — check DNS > Records in the dashboard",
                    failure_text(&failure)
                )),
                Ok(response) => match response.get("result").and_then(Value::as_array) {
                    None => ctx.warn(
                        "Cloudflare returned no DNS record list for the sending subdomain — check DNS > Records in the dashboard",
                    ),
                    Some(records) => {
                        lines.push("DNS records Cloudflare manages for sending:".into());
                        lines.extend(records.iter().map(record_line));
                    }
                },
            }
        }
    }
    ctx.result(lines.join("\n"));
    ctx.note(format!(
        "DNS can take 5–15 minutes to take effect; then test with {} notify --subject \"cmail test\" \"it works\"",
        cf.cmail()
    ));
    Ok(None)
}

/// A malformed answer before the POST.
fn unchanged(reason: String) -> Error {
    Error::Fail(format!("{reason} — nothing was changed at Cloudflare").into())
}

/// A failure after the POST: Cloudflare may already have onboarded DOMAIN (and, in reject mode,
/// published `p=reject`).
fn unconfirmed(reason: &str, posted: &std::result::Result<Value, ApiError>) -> Problem {
    let problem = Problem::new(format!(
        "{reason} — the onboarding request was sent but its result could not be confirmed"
    ))
    .next(" — ", "check Compute > Email Service > Email Sending (and the _dmarc record) in the Cloudflare dashboard before rerunning");
    match posted {
        Ok(_) => problem,
        Err(error) => problem.then(format!(
            " (the onboarding POST itself answered HTTP {} with {})",
            error.status,
            codes_text(&error.codes)
        )),
    }
}

/// The subdomain list before any write. What Cloudflare refused is handed back; any other failure prints its usual
/// hint and stops. Nothing was changed.
fn list_before_write(ctx: &Context<'_>, cf: &Cf, zone: &str) -> Result<std::result::Result<Vec<Value>, Refused>> {
    match cf.sending_subdomains(ctx, zone) {
        Ok(entries) => Ok(Ok(entries)),
        Err(ListError::Failed { path, failure: Failure::Api(error) }) => {
            Ok(Err(Refused { method: "GET", path, error }))
        }
        Err(ListError::Failed { path, failure: Failure::Transport(kind) }) => {
            warn_transport(ctx, "GET", &kind);
            die(format!("Cloudflare request failed: GET {path} ({kind})"))
        }
        Err(ListError::Malformed(reason)) => Err(unchanged(reason)),
    }
}

/// The read-back after the POST: whatever fails, the message says the request was sent
/// ([`unconfirmed`]), because Cloudflare may already have onboarded DOMAIN.
fn list_after_write(
    ctx: &Context<'_>,
    cf: &Cf,
    zone: &str,
    domain: &str,
    posted: &std::result::Result<Value, ApiError>,
) -> Result<Vec<Value>> {
    match cf.sending_subdomains(ctx, zone) {
        Ok(entries) => Ok(entries),
        Err(ListError::Failed { path, failure: Failure::Api(error) }) => {
            ctx.warn(sending_hint(
                error.status,
                &error.codes,
                domain,
                cf.cmail(),
                cf.setup_first("CF_SENDING_TOKEN").as_deref(),
            ));
            let reason = format!("Cloudflare API error: GET {path} (HTTP {}): {}", error.status, error.detail);
            die(unconfirmed(&reason, posted))
        }
        Err(ListError::Failed { path, failure: Failure::Transport(kind) }) => {
            warn_transport(ctx, "GET", &kind);
            die(unconfirmed(&format!("Cloudflare request failed: GET {path} ({kind})"), posted))
        }
        Err(ListError::Malformed(reason)) => die(unconfirmed(&reason, posted)),
    }
}

pub(crate) fn failure_text(failure: &Failure) -> String {
    match failure {
        Failure::Api(error) => format!("HTTP {} with {}", error.status, codes_text(&error.codes)),
        Failure::Transport(kind) => kind.clone(),
    }
}

/// The entry named DOMAIN (case-insensitive) and its enabled state. Missing fields stop
/// rather than being guessed: the error says what is malformed, and the caller adds what was changed.
pub(crate) fn find<'a>(entries: &'a [Value], domain: &str) -> std::result::Result<Option<(&'a Value, bool)>, String> {
    let mut found = None;
    for entry in entries {
        let Some(name) = nonempty_str(&entry["name"]) else {
            return Err("Cloudflare returned a sending subdomain without a name".into());
        };
        if !name.eq_ignore_ascii_case(domain) {
            continue;
        }
        let Some(enabled) = entry["enabled"].as_bool() else {
            return Err(format!("Cloudflare returned the sending subdomain {name} without a valid enabled state"));
        };
        if found.is_none() || enabled {
            found = Some((entry, enabled));
        }
    }
    Ok(found)
}

/// The path id: `id` when it is a usable string, else `tag` (the documented identifier,
/// at most 32 characters). Either must be a safe path segment.
fn subdomain_id(entry: &Value) -> Option<&str> {
    let usable = |key: &str| {
        entry.get(key).and_then(Value::as_str).filter(|id| {
            (1..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
    };
    usable("id").or_else(|| usable("tag"))
}

fn record_line(record: &Value) -> String {
    let field = |key: &str| match record.get(key) {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => "?".into(),
    };
    let priority = match record.get("priority") {
        Some(Value::Number(n)) => format!(" (priority {n})"),
        _ => String::new(),
    };
    format!("  {:<5} {}  {}{priority}", field("type"), field("name"), field("content"))
}

fn records_preview(domain: &str) -> String {
    format!(
        "\nCloudflare Email Sending adds these DNS records for {domain}:
  MX    cf-bounce.{domain}  route1.mx.cloudflare.net, route2.mx.cloudflare.net, route3.mx.cloudflare.net
  TXT   cf-bounce.{domain}  v=spf1 include:_spf.mx.cloudflare.net ~all  (SPF)
  TXT   cf-bounce._domainkey.{domain}  DKIM public key generated by Cloudflare
"
    )
}

fn dmarc_preview(domain: &str, state: &DmarcState, outcome: Outcome) -> String {
    let dmarc = match (state, outcome) {
        (DmarcState::Present { policy, record }, _) => format!(
            "  DMARC: _dmarc.{domain} exists ({}) — Cloudflare keeps an existing DMARC record unchanged.\n         {record}",
            policy_text(policy)
        ),
        (_, Outcome::Reject) => format!(
            "  DMARC: _dmarc.{domain} is missing, so Cloudflare will add TXT _dmarc v=DMARC1; p=reject;\n         Mail that other services send as @{domain} (such as Gmail Send-as) will then bounce."
        ),
        (_, Outcome::AddNone) => {
            format!("  DMARC: _dmarc.{domain} is missing — add a p=none record by hand first (below)")
        }
        (_, Outcome::Keep) => format!("  DMARC: _dmarc.{domain} — Cloudflare keeps an existing DMARC record unchanged."),
    };
    format!("{dmarc}\n\n")
}

fn policy_text(policy: &Option<String>) -> String {
    match policy {
        Some(policy) => format!("policy p={policy}"),
        None => "no p= policy tag".into(),
    }
}

fn none_instructions(domain: &str) -> String {
    format!(
        "Add this record in Cloudflare > {domain} > DNS > Records > Add record:
  Type: TXT   Name: _dmarc   Content: v=DMARC1; p=none;   TTL: Auto

{NONE_EXPLANATION}

cmail never edits DNS and never onboards while _dmarc is missing in none mode.
Public DNS can cache the missing answer for up to 30 minutes after you add it.

"
    )
}

/// Re-check every 15 s until the record appears or `--wait-timeout` passes (exit 3). The last
/// re-check runs at the deadline, so even `--wait-timeout 1` re-checks once. Up to DOH_RETRIES
/// consecutive unreadable answers are ridden out; only a readable answer showing the record ends
/// the wait, so an error never counts as found (fail closed). Returns the policy and the text of the record.
fn wait_for_dmarc(ctx: &Context<'_>, domain: &str) -> Result<(Option<String>, String)> {
    let limit = ctx.wait_timeout;
    let started = Instant::now();
    let deadline = started + Duration::from_secs(limit);
    ctx.note(format!("waiting for _dmarc.{domain} in public DNS (rechecking every 15s, up to {limit}s)…"));
    let mut errors = 0;
    let mut last_error = None;
    let rounds = limit.div_ceil(15).max(1);
    for round in 0..rounds {
        // Whole seconds left, rounded up: a fraction of a second still earns its re-check.
        let left = deadline.saturating_duration_since(Instant::now()).as_millis().div_ceil(1000) as u64;
        if left == 0 && round > 0 {
            break; // the previous round already re-checked at the deadline
        }
        if left > 0 {
            ctx.wait("_dmarc record", started, "missing", left.min(15))?;
        }
        match read_dmarc(ctx, domain)? {
            Ok(DmarcState::Present { policy, record }) => return Ok((policy, record)),
            Ok(DmarcState::Missing) => {
                errors = 0;
                last_error = None;
                ctx.waiting("_dmarc still missing — waiting…");
            }
            Err(reason) => {
                errors += 1;
                if errors > DOH_RETRIES {
                    return unreadable(domain, &reason);
                }
                // Only promise a retry when another re-check will actually run.
                let retry = round + 1 < rounds && Instant::now() < deadline;
                let next = if retry { "retrying" } else { "no time left to retry" };
                ctx.warn(format!(
                    "could not read _dmarc.{domain} from public DNS ({reason}) ({errors}/{DOH_RETRIES}) — {next}"
                ));
                last_error = Some(reason);
            }
        }
    }
    if let Some(reason) = last_error {
        return unreadable(domain, &reason);
    }
    Err(Error::Pending(
        3,
        Problem::new(format!("_dmarc.{domain} is still missing after {limit}s"))
            .next(" — ", "add the record, then rerun ")
            .step(Step::EnableSending)
            .and(" (public DNS can cache a missing answer for up to 30 minutes)")
            .then(". Nothing was changed"),
    ))
}

/// DoH endpoint: the public resolver, or (tests only) a loopback `http://` URL in CMAIL_DOH_URL.
fn doh_url() -> Result<String> {
    let Some(url) = std::env::var("CMAIL_DOH_URL").ok().filter(|v| !v.is_empty()) else {
        return Ok(DOH.to_string());
    };
    let invalid = || config_error("CMAIL_DOH_URL must be a loopback http:// URL with a port (tests only)");
    let Some(rest) = url.strip_prefix("http://") else { return invalid() };
    let (authority, tail) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    if tail.contains(['?', '#']) {
        return invalid();
    }
    let port = ["127.0.0.1:", "localhost:", "[::1]:"].iter().find_map(|host| authority.strip_prefix(host));
    match port {
        Some(port) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            Ok(url.trim_end_matches('/').to_string())
        }
        _ => invalid(),
    }
}

/// Read `_dmarc.DOMAIN` TXT over DoH with no credential. Any failure stops: an
/// unreadable answer must never pass for "missing" or "present".
fn lookup_dmarc(ctx: &Context<'_>, domain: &str) -> Result<DmarcState> {
    match read_dmarc(ctx, domain)? {
        Ok(state) => Ok(state),
        Err(reason) => unreadable(domain, &reason),
    }
}

fn unreadable<T>(domain: &str, reason: &str) -> Result<T> {
    let next = if reason.ends_with(SEVERAL_RECORDS) {
        format!("delete all but one of the _dmarc TXT records in Cloudflare > {domain} > DNS > Records, then rerun ")
    } else {
        "check your connection and rerun ".into()
    };
    die(Problem::new(format!(
        "could not read _dmarc.{domain} from public DNS ({reason}) — nothing was changed at Cloudflare"
    ))
    .next("; ", next)
    .step(Step::EnableSending))
}

/// One DoH lookup. The outer error is a bad CMAIL_DOH_URL; the inner one an unreadable answer.
fn read_dmarc(ctx: &Context<'_>, domain: &str) -> Result<std::result::Result<DmarcState, String>> {
    let url = format!("{}?name=_dmarc.{domain}&type=TXT", doh_url()?);
    let seconds = (ctx.timeout as u64).max(1);
    ctx.prompts.request(&format!("Request: public DNS TXT _dmarc.{domain} (timeout {seconds}s)"));
    let timeout = Duration::from_secs(seconds);
    let agent = ureq::AgentBuilder::new().timeout_connect(timeout).timeout(timeout).build();
    let answer = match agent.get(&url).set("Accept", "application/dns-json").call() {
        Ok(response) => response.into_string().map_err(|e| e.to_string()),
        Err(ureq::Error::Status(code, _)) => Err(format!("HTTP {code}")),
        Err(ureq::Error::Transport(t)) => Err(transport_reason(&t, seconds)),
    };
    Ok(answer.and_then(|body| parse_doh(&body)))
}

/// DoH JSON (`application/dns-json`): Status 3 or no TXT answer is missing; exactly one
/// `v=DMARC1` TXT record is present; anything else is an error.
fn parse_doh(body: &str) -> std::result::Result<DmarcState, String> {
    let value: Value = serde_json::from_str(body).map_err(|_| "non-JSON DNS answer".to_string())?;
    match value.get("Status").and_then(Value::as_u64) {
        Some(3) => return Ok(DmarcState::Missing),
        Some(0) => {}
        Some(status) => return Err(format!("DNS status {status}")),
        None => return Err("DNS answer without a status".into()),
    }
    let answers = match value.get("Answer") {
        None | Some(Value::Null) => return Ok(DmarcState::Missing),
        Some(Value::Array(answers)) => answers,
        Some(_) => return Err("malformed DNS answer list".into()),
    };
    let mut records = Vec::new();
    for answer in answers.iter().filter(|a| a.get("type").and_then(Value::as_u64) == Some(16)) {
        let Some(data) = answer.get("data").and_then(Value::as_str) else {
            return Err("TXT answer without data".into());
        };
        let text = txt_text(data);
        if is_dmarc(&text) {
            records.push(text);
        }
    }
    match records.len() {
        0 => Ok(DmarcState::Missing),
        1 => {
            let record = records.remove(0);
            Ok(DmarcState::Present { policy: policy(&record), record })
        }
        n => Err(format!("{n} {SEVERAL_RECORDS}")),
    }
}

/// Join a TXT record's character-strings: `"a" "b"` → `ab`; unquoted data is taken as is.
fn txt_text(data: &str) -> String {
    let data = data.trim();
    if !data.starts_with('"') {
        return data.to_string();
    }
    let mut out = String::new();
    let mut chars = data.chars();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' if quoted => out.extend(chars.next()),
            _ if quoted => out.push(c),
            _ => {}
        }
    }
    out
}

fn is_dmarc(text: &str) -> bool {
    let text = text.trim_start();
    text.get(..8).is_some_and(|tag| tag.eq_ignore_ascii_case("v=DMARC1"))
        && text[8..].chars().next().is_none_or(|c| c == ';' || c.is_whitespace())
}

fn policy(record: &str) -> Option<String> {
    record.split(';').skip(1).find_map(|tag| {
        let (key, value) = tag.split_once('=')?;
        (key.trim().eq_ignore_ascii_case("p") && !value.trim().is_empty()).then(|| value.trim().to_string())
    })
}

/// Guided creation of the sending-only token. A candidate is accepted only after the
/// subdomain list answers with it; nothing else uses it before then. Beside `domains.json`, `choice` says what to do
/// with the token that the domain uses already: `Own` keeps it, after Cloudflare refused it for this domain.
fn ensure_token(
    ctx: &Context<'_>,
    config: &mut Config,
    domain: &str,
    zone: &str,
    cmail: &Program,
    choice: TokenChoice,
) -> Result<()> {
    ctx.step("Cloudflare sending token");
    ctx.text(&format!(
        "Email Sending needs its own Cloudflare API token, separate from CLOUDFLARE_API_TOKEN
(that token keeps its four receiving permissions). Create it now ({}):

  1. \"Create token\" -> \"Custom token\" -> \"Get started\"
     Token name: any label you will recognise (e.g. cmail sending)
  2. Permissions (one row):
       Email Sending · Edit
  3. {TOKEN_RESOURCES}
  4. Create token, copy it, paste below (input hidden).

",
        link_note(ctx.prompts)
    ));
    ctx.prompts.open_link("https://dash.cloudflare.com/profile/api-tokens");
    let path = format!("/zones/{zone}/email/sending/subdomains?per_page=50&page=1");
    loop {
        let pasted = ctx.prompts.ask("paste Cloudflare sending token", true);
        if choice == TokenChoice::Own && pasted.as_deref().unwrap_or_default().is_empty() {
            return unanswered(ctx, "no other token was given", domain);
        }
        let Some(pasted) = pasted else {
            return die(Problem::new("no token input")
                .next(" — ", "run ")
                .step(Step::AnswerSending)
                .and(" or set it with ")
                .step(Step::Set("CF_SENDING_TOKEN")));
        };
        if pasted.is_empty() {
            return die(Problem::new("token required")
                .next(" — ", "create a sending-only token at https://dash.cloudflare.com/profile/api-tokens and rerun ")
                .step(Step::EnableSending));
        }
        if pasted == config.get("CLOUDFLARE_API_TOKEN") {
            ctx.warn("that is CLOUDFLARE_API_TOKEN — create a separate token with only Email Sending · Edit");
            continue;
        }
        let mut cf = Cf::sending(config)?;
        cf.set_token(&pasted);
        cf.set_cmail(cmail);
        match cf.call(ctx, "GET", &path, None, None)? {
            Ok(_) => {
                if config.token_key("CF_SENDING_TOKEN").is_none() {
                    config.set("CF_SENDING_TOKEN", &pasted)?;
                    ctx.done("sending token verified and saved to your config");
                    return Ok(());
                }
                ctx.check()?;
                let key = save_new_token(ctx, config, "CF_SENDING_TOKEN", &pasted, choice)?;
                if key == "CF_SENDING_TOKEN" {
                    ctx.done("sending token verified and saved to your config");
                } else {
                    ctx.done(&format!("sending token verified and saved to .env as {key}"));
                }
                warn_if_exported(ctx, "CF_SENDING_TOKEN", &pasted, &key);
                return Ok(());
            }
            Err(error) if error.status == 401 || error.status == 403 => {
                ctx.warn(sending_hint(
                    error.status,
                    &error.codes,
                    domain,
                    cmail,
                    cf.setup_first("CF_SENDING_TOKEN").as_deref(),
                ));
            }
            Err(error) => return cf.fail(ctx, "GET", &path, error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn present(policy: &str, record: &str) -> DmarcState {
        DmarcState::Present { policy: Some(policy.into()), record: record.into() }
    }

    #[test]
    fn a_stopped_dmarc_wait_reads_no_dns() {
        let _fixture = crate::support::Fixture::new(""); // holds the environment for this test
        std::env::set_var("CMAIL_DOH_URL", "not a loopback URL"); // a lookup would fail with Error::Config
        let prompts = crate::probe::Probe::new([], 0, &|| ());
        let result = wait_for_dmarc(&Context::new(&prompts), "example.com");
        std::env::remove_var("CMAIL_DOH_URL");
        assert!(matches!(result, Err(Error::Cancelled(_))), "{result:?}");
    }

    #[test]
    fn doh_answers_decide_missing_or_present() {
        let txt = |data: &str| json!({"Status": 0, "Answer": [{"type": 16, "data": data}]}).to_string();
        assert_eq!(parse_doh(&txt("\"v=DMARC1; p=none;\"")), Ok(present("none", "v=DMARC1; p=none;")));
        assert_eq!(
            parse_doh(&txt("\"v=DMARC1; \" \"p=quarantine\"")),
            Ok(present("quarantine", "v=DMARC1; p=quarantine"))
        );
        assert_eq!(parse_doh(&txt("\"V=dmarc1;P=Reject\"")), Ok(present("Reject", "V=dmarc1;P=Reject")));
        assert_eq!(parse_doh(&txt("\"v=spf1 -all\"")), Ok(DmarcState::Missing));
        assert_eq!(parse_doh(&txt("\"v=DMARC10; p=none\"")), Ok(DmarcState::Missing));
        assert_eq!(parse_doh(r#"{"Status":3}"#), Ok(DmarcState::Missing));
        assert_eq!(parse_doh(r#"{"Status":0}"#), Ok(DmarcState::Missing));
        let cname = json!({"Status": 0, "Answer": [{"type": 5, "data": "dmarc.provider.example."}]}).to_string();
        assert_eq!(parse_doh(&cname), Ok(DmarcState::Missing));
        let chased =
            json!({"Status": 0, "Answer": [{"type": 5, "data": "x."}, {"type": 16, "data": "\"v=DMARC1; p=none\""}]});
        assert_eq!(parse_doh(&chased.to_string()), Ok(present("none", "v=DMARC1; p=none")));
    }

    #[test]
    fn doh_failures_are_never_missing() {
        let two = json!({"Status": 0, "Answer": [{"type": 16, "data": "\"v=DMARC1; p=none\""},
                                                  {"type": 16, "data": "\"v=DMARC1; p=reject\""}]});
        for body in [r#"{"Status":2}"#, "<html>", r#"{"Answer":[]}"#, r#"{"Status":0,"Answer":{}}"#, &two.to_string()] {
            assert!(parse_doh(body).is_err(), "{body}");
        }
        assert!(parse_doh(r#"{"Status":0,"Answer":[{"type":16}]}"#).is_err());
    }

    #[test]
    fn subdomain_id_prefers_id_then_tag() {
        assert_eq!(subdomain_id(&json!({"id": "abc", "tag": "t1"})), Some("abc"));
        assert_eq!(subdomain_id(&json!({"tag": "t1"})), Some("t1"));
        assert_eq!(subdomain_id(&json!({"id": 123, "tag": "t1"})), Some("t1"));
        assert_eq!(subdomain_id(&json!({"id": "../x", "tag": "t1"})), Some("t1"));
        assert_eq!(subdomain_id(&json!({"id": "", "tag": "t1"})), Some("t1"));
        assert_eq!(subdomain_id(&json!({"tag": "a".repeat(32)})), Some("a".repeat(32).as_str()));
        assert_eq!(subdomain_id(&json!({"tag": "a".repeat(33)})), None);
        assert_eq!(subdomain_id(&json!({"id": "../x"})), None);
        assert_eq!(subdomain_id(&json!({"name": "example.com"})), None);
    }

    #[test]
    fn missing_record_fields_print_placeholders() {
        assert_eq!(record_line(&json!({})), "  ?     ?  ?");
        assert_eq!(
            record_line(
                &json!({"type": "MX", "name": "cf-bounce.example.com", "content": "route1.mx.cloudflare.net", "priority": 10})
            ),
            "  MX    cf-bounce.example.com  route1.mx.cloudflare.net (priority 10)"
        );
    }
}
