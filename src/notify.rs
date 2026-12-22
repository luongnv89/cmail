//! `cmail notify`: send a plain-text message through Cloudflare Email Sending to the
//! owner's own verified destination inbox. It never prompts, so cron can run it.
//!
//! The send uses CF_SENDING_TOKEN only. CLOUDFLARE_API_TOKEN (when set) reads the zone,
//! the owning account and the destination list, and is never sent to `/email/sending/*`.
//!
//! `Options::new` checks what the user chose, `Notify::load` adds the text and the configuration, and
//! `Notify::run_in` sends, so a program can read the text in between (the command line reads stdin).

use crate::cloudflare::{codes_text, destination, nonempty_str, send_hint, sending_hint, Cf, ListError};
use crate::config::{self, Config, Source};
use crate::context::Context;
use crate::error::{config_error, die, usage, Error, Input, Part, Problem, Result, Step};
use crate::sending::{failure_text, find, require_sending_token};
use serde_json::{json, Value};

const DEFAULT_SUBJECT: &str = "cmail notification";

/// Cloudflare's subject limit, in characters.
const MAX_SUBJECT: usize = 998;

const FREE_PLAN: &str = "On the Workers Free plan Cloudflare sends only to verified destination addresses";

/// Whether DOMAIN has an enabled Email Sending entry, as far as cmail could tell.
#[derive(Clone, Copy, PartialEq)]
enum Onboarding {
    Enabled,
    Missing,
    Unknown,
}

/// How to send a message, checked; nothing has been read or sent yet.
#[derive(Debug)]
pub struct Options {
    subject: String,
    to: Option<String>,
    from: Option<String>,
}

impl Options {
    /// The default subject, recipient (DEST_EMAIL) and sender (NOTIFY_FROM, else the first address)
    /// apply where nothing is given. `from` is a local part.
    pub fn new(subject: Option<String>, to: Option<String>, from: Option<String>) -> Result<Options> {
        if let Some(to) = &to {
            if !config::field_valid("DEST_EMAIL", to) {
                return usage(Problem::with(Input::Recipient, "must be an email address such as you@example.net"));
            }
        }
        if let Some(from) = &from {
            if !config::local_valid(from) {
                return usage(Problem::with(Input::Sender, "must be a local part such as hello (cmail adds @DOMAIN)"));
            }
        }
        let subject = subject.unwrap_or_else(|| DEFAULT_SUBJECT.into());
        if subject.contains(['\r', '\n', '\u{2028}', '\u{2029}']) {
            return usage(Problem::with(Input::Subject, "must be a single line"));
        }
        if subject.chars().any(|c| c.is_control() && c != '\t') {
            return usage(Problem::with(
                Input::Subject,
                "must be printable text: no control characters other than tab",
            ));
        }
        if subject.trim().is_empty() {
            return usage(Problem::with(Input::Subject, "must not be blank"));
        }
        if subject.chars().count() > MAX_SUBJECT {
            return usage(Problem::with(Input::Subject, format!("must be at most {MAX_SUBJECT} characters")));
        }
        Ok(Options { subject, to, from })
    }
}

/// A message with its configuration loaded and checked; nothing has been sent yet.
pub struct Notify {
    config: Config,
    domain: String,
    from: String,
    to: String,
    subject: String,
    text: String,
    /// How hints name this program: `cmail`, or such as `cmail --domain example.com`.
    cmail: String,
}

/// Cloudflare's answer for a message it delivered or queued.
#[derive(Debug, PartialEq)]
pub struct Sent {
    pub message_id: Option<String>,
    pub delivered: Vec<String>,
    pub queued: Vec<String>,
}

impl Notify {
    pub fn load(source: impl Into<Source>, options: Options, text: String) -> Result<Notify> {
        if text.trim().is_empty() {
            return config_error(
                Problem::new("the message is empty")
                    .next(" — ", "")
                    .step(Step::Give(Input::Message))
                    .then("; nothing was sent"),
            );
        }
        let source = source.into();
        let config = Config::load(source.path.clone(), &source.overrides())?;
        let domain = config.get("DOMAIN").to_string();
        if domain.is_empty() {
            let problem = Problem::new("DOMAIN is required");
            return config_error(problem.next(" — ", "run ").step(Step::Setup).and(" first"));
        }
        let (to, local) = parties(&config, &options).map_err(|error| add_domain_first(error, &config))?;
        let from = format!("{local}@{domain}");
        Ok(Notify { config, domain, from, to, subject: options.subject, text, cmail: "cmail".into() })
    }

    /// How hints name this program: `cmail` unless the caller passes another name, such as
    /// `cmail --domain example.com`, so a hint run as printed is for the same domain.
    pub fn with_cmail(mut self, cmail: &str) -> Notify {
        self.cmail = cmail.to_string();
        self
    }

    pub fn recipient(&self) -> &str {
        &self.to
    }

    /// Check the recipient and send. It asks nothing.
    pub fn run_in(&self, ctx: &Context<'_>) -> Result<Sent> {
        let Notify { config, domain, from, to, subject, text, cmail } = self;
        let main = match config.get("CLOUDFLARE_API_TOKEN") {
            "" => None,
            _ => {
                let mut cf = Cf::new(config)?;
                cf.set_cmail(cmail);
                Some(cf)
            }
        };
        let zone = match (config.get("CF_ZONE_ID"), &main) {
            (saved, _) if !saved.is_empty() => Some(saved.to_string()),
            (_, Some(cf)) => Some(cf.zone_id_for_domain(ctx, config)?),
            (_, None) => None,
        };
        let account = match (config.get("CF_ACCOUNT_ID"), &main, &zone) {
            (saved, _, _) if !saved.is_empty() => saved.to_string(),
            (_, Some(cf), Some(zone)) => cf.account_for_zone(ctx, zone, "nothing was sent")?,
            _ => {
                return config_error(
                    Problem::new("the Cloudflare account is unknown")
                        .next(" — ", "set CF_ACCOUNT_ID, or CLOUDFLARE_API_TOKEN and CF_ZONE_ID (run ")
                        .step(Step::Setup)
                        .and(")")
                        .then("; nothing was sent"),
                )
            }
        };

        match &main {
            Some(cf) => check_recipient(ctx, cf, &account, to)?,
            None => ctx.warn(format!(
                "CLOUDFLARE_API_TOKEN is not set, so cmail can't check that {to} is a verified destination address; Cloudflare refuses an unverified recipient on the Workers Free plan (HTTP 403, error code 10208)"
            )),
        }

        let mut sending = Cf::sending(config)?;
        sending.set_cmail(cmail);
        let onboarding = onboarding(ctx, &sending, zone.as_deref(), domain)?;
        let path = format!("/accounts/{account}/email/sending/send");
        let payload = json!({"from": from, "to": [to], "subject": subject, "text": text});
        let response = match sending.call(ctx, "POST", &path, Some(&payload), None)? {
            Ok(response) => response,
            Err(error) => {
                match send_hint(error.status, &error.codes, &error.detail, domain, to, cmail) {
                    Some(hint) => ctx.warn(&hint),
                    // Only an answer cmail has no documented hint for can mean "not onboarded".
                    None => {
                        ctx.warn(sending_hint(error.status, &error.codes, domain, cmail));
                        if onboarding == Onboarding::Missing && matches!(error.status, 403 | 404) {
                            ctx.warn(format!("onboard first: {cmail} sending enable"));
                        }
                    }
                }
                return die(format!(
                    "Cloudflare API error: POST {path} (HTTP {} with {}): {}",
                    error.status,
                    codes_text(&error.codes),
                    error.detail
                ));
            }
        };
        sent(&response)
    }
}

/// The recipient and the local part of the sender, once there is a sending token.
fn parties(config: &Config, options: &Options) -> Result<(String, String)> {
    if config.get("CF_SENDING_TOKEN").is_empty() {
        return config_error(
            Problem::new("CF_SENDING_TOKEN is not set")
                .next(" — ", "run ")
                .step(Step::StartSending)
                .and(", or set it with ")
                .step(Step::Set("CF_SENDING_TOKEN")),
        );
    }
    require_sending_token(config)?;
    let to = match &options.to {
        Some(to) => to.clone(),
        None if !config.get("DEST_EMAIL").is_empty() => config.get("DEST_EMAIL").to_string(),
        None => {
            return config_error(
                Problem::new("no recipient")
                    .next(" — ", "")
                    .step(Step::Give(Input::Recipient))
                    .and(", or set DEST_EMAIL (")
                    .step(Step::Set("DEST_EMAIL"))
                    .and(")"),
            )
        }
    };
    let local = match (&options.from, config.get("NOTIFY_FROM"), config.addresses().first()) {
        (Some(from), _, _) => from.clone(),
        (None, from, _) if !from.is_empty() => from.to_string(),
        (None, _, Some(first)) => first.clone(),
        (None, _, None) => {
            return config_error(
                Problem::new("no sender")
                    .next(" — ", "")
                    .step(Step::Give(Input::Sender))
                    .and(", or set NOTIFY_FROM or ADDRESSES"),
            );
        }
    };
    Ok((to, local))
}

/// Until setup adds a domain to `domains.json`, no setting can be saved for it, so an error that says to
/// set one says to run setup first instead.
fn add_domain_first(error: Error, config: &Config) -> Error {
    let sets = |problem: &Problem| problem.next.iter().any(|part| matches!(part, Part::Step(Step::Set(_))));
    match error {
        Error::Config(problem) if config.is_unconfigured() && sets(&problem) => {
            let (message, domain) = (problem.message, config.get("DOMAIN"));
            let problem = Problem::new(format!("{message}, and {domain} is not in domains.json"));
            Error::Config(problem.next(" — ", "run ").step(Step::Setup).and(" first"))
        }
        error => error,
    }
}

/// Refuse a recipient Cloudflare would not send to for free, before any send.
fn check_recipient(ctx: &Context<'_>, cf: &Cf, account: &str, to: &str) -> Result<()> {
    let destinations = cf.addresses(ctx, account, None)?;
    match destination(&destinations, to) {
        None => config_error(
            Problem::new(format!("{to} is not a Cloudflare destination address, so nothing was sent. {FREE_PLAN}"))
                .next(": ", "add and verify it with ")
                .step(Step::VerifyInbox)
                .and(", or in the dashboard (Email > Email Routing > Destination addresses), then rerun"),
        ),
        Some(found) if found["verified"].is_null() => {
            let link = format!(
                "click the Cloudflare verification link in {to}'s inbox (check Spam; resend it from Email > Email Routing > Destination addresses), then rerun"
            );
            let message = format!("{to} is registered but not verified yet, so nothing was sent. {FREE_PLAN}");
            config_error(Problem::new(message).next(": ", link))
        }
        Some(_) => Ok(()),
    }
}

/// Advisory only: Cloudflare documents a legacy path for routing-only domains, so the
/// send is tried whatever this finds; the answer only shapes the warnings.
fn onboarding(ctx: &Context<'_>, sending: &Cf, zone: Option<&str>, domain: &str) -> Result<Onboarding> {
    const ANYWAY: &str = "trying the send anyway";
    let Some(zone) = zone else {
        ctx.warn(format!(
            "CF_ZONE_ID is not set, so cmail can't check whether {domain} is onboarded to Email Sending — {ANYWAY}"
        ));
        return Ok(Onboarding::Unknown);
    };
    let entries = match sending.sending_subdomains(ctx, zone) {
        Ok(entries) => entries,
        Err(ListError::Failed { path, failure }) => {
            ctx.warn(format!(
                "couldn't read the Email Sending list (GET {path}: {}) — {ANYWAY}",
                failure_text(&failure)
            ));
            return Ok(Onboarding::Unknown);
        }
        Err(ListError::Malformed(reason)) => {
            ctx.warn(format!("couldn't read the Email Sending list ({reason}) — {ANYWAY}"));
            return Ok(Onboarding::Unknown);
        }
    };
    // `find` stops on a malformed entry; here that only means the state is unknown.
    match find(&entries, domain) {
        Ok(Some((_, true))) => Ok(Onboarding::Enabled),
        Ok(_) => {
            ctx.warn(format!(
                "{domain} is not onboarded to Email Sending — using Cloudflare's legacy routing path; run {} sending enable",
                sending.cmail()
            ));
            Ok(Onboarding::Missing)
        }
        Err(reason) => {
            ctx.warn(format!("couldn't read the Email Sending list: {reason} — {ANYWAY}"));
            Ok(Onboarding::Unknown)
        }
    }
}

/// Success only when Cloudflare reports the message delivered or queued. No field of the
/// answer is assumed present: a missing or mistyped one reads as absent.
fn sent(response: &Value) -> Result<Sent> {
    let result = response.get("result");
    let list = |key: &str| -> Vec<String> {
        result
            .and_then(|r| r.get(key))
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default()
    };
    let message_id = result.and_then(|r| r.get("message_id")).and_then(nonempty_str);
    let (delivered, queued) = (list("delivered"), list("queued"));
    if !delivered.is_empty() || !queued.is_empty() {
        return Ok(Sent { message_id: message_id.map(str::to_string), delivered, queued });
    }
    let suppressed = list("suppressed_recipients");
    if !suppressed.is_empty() {
        return die(Problem::new(format!(
            "Cloudflare suppressed {} after a bounce or complaint, so nothing was delivered",
            suppressed.join(", ")
        ))
        .next(
            " — ",
            "check Compute > Email Service > Email Sending > Suppressions; hard bounces expire after 7 days",
        ));
    }
    let bounced = list("permanent_bounces");
    if !bounced.is_empty() {
        return die(Problem::new(format!(
            "Cloudflare reported a permanent bounce for {}, so nothing was delivered",
            bounced.join(", ")
        ))
        .next(" — ", "check that the address exists and its mailbox accepts mail"));
    }
    die(Problem::new("Cloudflare accepted the request but reported no delivered or queued recipient")
        .next(" — ", "check Compute > Email Service > Email Sending in the dashboard before retrying"))
}
