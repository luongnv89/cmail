//! Cloudflare REST API client for zones, Email Routing and Email Sending.
//!
//! Every failure explains what to check next and never prints the token.

use crate::config::Config;
use crate::context::Context;
use crate::error::{die, Problem, Result, Step};
use crate::program::Program;
use serde_json::{json, Map, Value};
use std::time::Duration;

pub const API: &str = "https://api.cloudflare.com/client/v4";

pub struct Cf {
    token: String,
    /// The other configured Cloudflare token, redacted too though this client never sends it.
    other_secret: String,
    base: String,
    domain: String,
    /// How hints name this program.
    cmail: Program,
    /// [`Config::is_unconfigured`]: hints say to run setup first instead of setting something.
    unconfigured: bool,
    /// How errors name the token. Only setup, which may use one that is not saved, says it.
    token_name: Option<TokenName>,
    /// Where CLOUDFLARE_API_TOKEN of this run comes from, for the advice when Cloudflare does not accept it.
    source: TokenName,
}

/// Which accounts and domains a token should cover, for the step that creates it. `.env.example` and
/// `secrets.env.example` say the same.
pub(crate) const TOKEN_RESOURCES: &str = "\
Account Resources: Include -> <the account that owns your domain>
     Zone Resources: one row for each domain that uses this token (recommended)
       Include -> Specific zone -> <your domain>
     When you add a domain that uses this token, update the token: add a row for
     it and keep the others. The token itself stays the same.
     Simpler but wider: Include -> All zones from an account -> <that account>
       It covers every domain of that account, also those you add later.
     Never choose All accounts or All zones.";

/// What only CLOUDFLARE_API_TOKEN needs besides [`TOKEN_RESOURCES`].
pub(crate) const NEW_ZONE_RESOURCES: &str = "\
To let cmail add a domain to Cloudflare, choose All zones from an account:
     a row cannot name a domain that is not there yet.";

/// Which CLOUDFLARE_API_TOKEN a client sends, as errors name it: never its value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TokenName {
    /// The one saved under this key.
    Key(String),
    /// The one in the environment.
    Exported,
    /// One that the user gave in this run and that no file has.
    Unsaved,
}

impl std::fmt::Display for TokenName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TokenName::Key(key) => f.write_str(key),
            TokenName::Exported => f.write_str("the exported CLOUDFLARE_API_TOKEN"),
            TokenName::Unsaved => f.write_str("the new token, which is not saved yet"),
        }
    }
}

/// A Cloudflare answer that was not a success: HTTP status, `errors[].code` values, redacted detail.
#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub codes: Vec<i64>,
    pub detail: String,
}

impl ApiError {
    /// Whether Cloudflare does not accept the token at all, so that no permission can help: HTTP 401, a header it
    /// cannot read (6003), or 403 with this message, as its code (9109) also stands for missing access.
    fn token_rejected(&self) -> bool {
        self.status == 401
            || self.codes.contains(&6003)
            || self.detail.to_ascii_lowercase().contains("invalid access token")
    }

    /// Whether another token, or more access for this one, may fix a refused Email Sending call. Neither helps
    /// when the account may not send at all: not entitled (10105), or sending disabled or paused (10203, 10207).
    pub(crate) fn token_may_fix(&self) -> bool {
        matches!(self.status, 401 | 403) && !self.codes.iter().any(|code| matches!(code, 10105 | 10203 | 10207))
    }
}

/// Why a call produced no answer: Cloudflare said no, or the request never completed
/// (the [`transport_reason`]; for a write, its outcome is unknown).
#[derive(Debug)]
pub enum Failure {
    Api(ApiError),
    Transport(String),
}

/// Why the paged sending-subdomain list is unavailable.
#[derive(Debug)]
pub enum ListError {
    /// A page request failed; `path` is that page's request path.
    Failed { path: String, failure: Failure },
    /// Cloudflare answered, but not with a usable list.
    Malformed(String),
}

/// Base URL: the real API, or (tests only) `CMAIL_CF_API` on https or loopback http.
fn base_url() -> Result<String> {
    match std::env::var("CMAIL_CF_API").ok().filter(|v| !v.is_empty()) {
        None => Ok(API.to_string()),
        Some(url) => {
            let loopback =
                ["http://127.0.0.1:", "http://localhost:", "http://[::1]:"].iter().any(|p| url.starts_with(p));
            if url.starts_with("https://") || loopback {
                Ok(url.trim_end_matches('/').to_string())
            } else {
                die("CMAIL_CF_API must be an https:// URL or a loopback http:// URL")
            }
        }
    }
}

/// Stop with the status and redacted detail of a failed call that was already explained.
pub(crate) fn stop<T>(method: &str, path: &str, error: ApiError) -> Result<T> {
    let ApiError { status, detail, .. } = error;
    die(format!("Cloudflare API error: {method} {path} (HTTP {status}): {detail}"))
}

/// jq truthiness: everything except null and false.
pub fn truthy(value: &Value) -> bool {
    !matches!(value, Value::Null | Value::Bool(false))
}

pub fn nonempty_str(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty())
}

fn whole_number(value: &Value) -> Option<u64> {
    let f = value.as_f64()?;
    (f >= 0.0 && f.fract() == 0.0).then_some(f as u64)
}

/// Hint for a failed `/email/sending/` call: Cloudflare's documented codes first, then a generic
/// message that names the HTTP status and code, so an unknown answer is never mistaken for a known one.
/// HTTP 401 with any other code is a rejected token.
/// `cmail` is how the hint names this program. With `first` ([`setup_first`]) it says to run setup before a
/// setting is changed.
pub fn sending_hint(status: u16, codes: &[i64], domain: &str, cmail: &Program, first: Option<&str>) -> String {
    // Whatever the code, HTTP 401 says that Cloudflare does not accept the token.
    let rejected = || documented_sending_hint(status, &[10101], domain, cmail, first).filter(|_| status == 401);
    documented_sending_hint(status, codes, domain, cmail, first).or_else(rejected).unwrap_or_else(|| {
        let code = codes_text(codes);
        let mut hint = format!(
            "Cloudflare answered HTTP {status} with {code}, which cmail does not recognise for Email Sending — see https://developers.cloudflare.com/email-service/reference/troubleshooting/"
        );
        if status == 403 {
            hint.push_str(&format!("; check CF_SENDING_TOKEN is active and grants Email Sending · Edit for {domain}"));
        }
        hint
    })
}

/// The answer for a documented Email Sending failure (a known code, a rate limit or a service
/// error), or None when only the generic message fits.
fn documented_sending_hint(
    status: u16,
    codes: &[i64],
    domain: &str,
    cmail: &Program,
    first: Option<&str>,
) -> Option<String> {
    let known = codes.iter().find_map(|code| match (status, code) {
        (401, 10101) => Some(match first {
            Some(first) => format!(
                "sending token rejected, and {first} — run {cmail} setup first, then replace CF_SENDING_TOKEN with an active token"
            ),
            None => format!(
                "sending token rejected — replace CF_SENDING_TOKEN ({} config set CF_SENDING_TOKEN --stdin) with an active token",
                cmail.for_set("CF_SENDING_TOKEN")
            ),
        }),
        (401, 10103) => Some(
            "Cloudflare says this token type can't send — create a Custom API token (not a Global API Key) with Email Sending · Edit"
                .to_string(),
        ),
        (403, 10102) => Some(format!(
            "sending token lacks permission — grant Email Sending · Edit for the account that owns {domain}, with Zone Resources including {domain}"
        )),
        (403, 10105) => Some(
            "this Cloudflare account is not entitled to Email Sending — check Compute > Email Service in the dashboard"
                .to_string(),
        ),
        (403, 10203 | 10207) => Some(
            "sending is disabled or paused for this account/zone — see Compute > Email Service > Email Sending in the dashboard"
                .to_string(),
        ),
        _ => None,
    });
    if known.is_some() {
        return known;
    }
    if status == 429 {
        return Some("Cloudflare sending limit reached (rate or daily quota) — retry later; new accounts start with a conservative daily quota".into());
    }
    if (500..600).contains(&status) {
        return Some("Cloudflare service error — check https://www.cloudflarestatus.com/ and retry later; inspect the dashboard first if a write was attempted".into());
    }
    None
}

/// The documented answer for a failed `/email/sending/send` to `recipient`: the recipient-specific
/// answers first, then [`sending_hint`]'s documented ones. None means only the generic message fits
/// (use [`sending_hint`] for it). Cloudflare documents no code for a suppressed recipient (only
/// HTTP 400), so suppression is recognised by its message, never by a bare 400.
pub fn send_hint(
    status: u16,
    codes: &[i64],
    detail: &str,
    domain: &str,
    recipient: &str,
    cmail: &Program,
    first: Option<&str>,
) -> Option<String> {
    if status == 403 && codes.contains(&10208) {
        let verify = if cmail.is_bare() {
            "cmail forward/setup or the dashboard".to_string()
        } else {
            format!("{cmail} setup, with {cmail} forward ADDRESS or in the dashboard")
        };
        return Some(format!(
            "{recipient} is not a verified destination address. On the Workers Free plan Cloudflare only sends to verified destinations; verify it with {verify}. Sending to anyone needs Workers Paid (see docs)."
        ));
    }
    if status == 400 && detail.to_ascii_lowercase().contains("suppress") {
        return Some(format!(
            "Cloudflare suppressed {recipient} after a bounce or complaint — check Compute > Email Service > Email Sending > Suppressions; hard bounces expire after 7 days"
        ));
    }
    documented_sending_hint(status, codes, domain, cmail, first)
}

/// `no error code`, `error code 10102`, or `error codes 1000, 1001`.
pub fn codes_text(codes: &[i64]) -> String {
    match codes {
        [] => "no error code".to_string(),
        [code] => format!("error code {code}"),
        _ => format!("error codes {}", codes.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")),
    }
}

/// How [`transport_reason`] begins for a request that reached its time limit.
const NO_ANSWER: &str = "no answer within ";

/// Why a request got no answer: the time limit of `seconds`, or else the kind of the failure.
pub(crate) fn transport_reason(failure: &ureq::Transport, seconds: u64) -> String {
    let mut cause = std::error::Error::source(failure);
    while let Some(error) = cause {
        if error.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut) {
            return format!("{NO_ANSWER}{seconds}s");
        }
        cause = error.source();
    }
    failure.kind().to_string()
}

/// What printed before a transport failure stops a call: the network checklist or, for `reason` a time limit,
/// that limit; plus the unknown-outcome warning for a write.
pub fn warn_transport(ctx: &Context<'_>, method: &str, reason: &str) {
    match reason.strip_prefix(NO_ANSWER) {
        Some(limit) => {
            // A bounded wait shortens the limit, and then the option does not change it.
            let option = ctx.timeout_option.filter(|_| limit == format!("{}s", ctx.timeout.max(1)));
            let more = option.map(|option| format!("; {option} gives each request more time")).unwrap_or_default();
            let again = if method == "GET" { " — try again" } else { "" };
            ctx.warn(format!(
                "Cloudflare did not answer within {limit}{again}{more}. If this goes on, check your connection and https://www.cloudflarestatus.com/"
            ));
        }
        None => ctx.warn("check your connection, DNS, proxy and https://www.cloudflarestatus.com/; this is not evidence of an invalid token"),
    }
    if method != "GET" {
        ctx.warn("the write outcome is unknown — inspect the Cloudflare dashboard before retrying");
    }
}

/// Why `key` cannot be saved for a run until setup has added its domain or its file, if so.
/// `unconfigured` is [`Config::is_unconfigured`].
pub(crate) fn setup_first(unconfigured: bool, domain: &str, cmail: &Program, key: &str) -> Option<String> {
    if unconfigured {
        return Some(format!("{domain} is not in domains.json"));
    }
    cmail.missing_file(key)
}

impl Cf {
    pub fn new(config: &Config) -> Result<Cf> {
        const TOKEN: &str = "CLOUDFLARE_API_TOKEN";
        let exported = std::env::var(TOKEN).is_ok_and(|token| !token.is_empty() && token == config.get(TOKEN));
        let key = || config.token_key(TOKEN).unwrap_or(TOKEN.into());
        Ok(Cf {
            source: if exported { TokenName::Exported } else { TokenName::Key(key()) },
            token: config.get("CLOUDFLARE_API_TOKEN").to_string(),
            other_secret: config.get("CF_SENDING_TOKEN").to_string(),
            base: base_url()?,
            domain: config.get("DOMAIN").to_string(),
            cmail: "cmail".into(),
            unconfigured: config.is_unconfigured(),
            token_name: None,
        })
    }

    /// Client for `/email/sending/*`: it carries CF_SENDING_TOKEN only, never CLOUDFLARE_API_TOKEN.
    pub fn sending(config: &Config) -> Result<Cf> {
        Ok(Cf {
            source: TokenName::Key("CF_SENDING_TOKEN".into()),
            token: config.get("CF_SENDING_TOKEN").to_string(),
            other_secret: config.get("CLOUDFLARE_API_TOKEN").to_string(),
            base: base_url()?,
            domain: config.get("DOMAIN").to_string(),
            cmail: "cmail".into(),
            unconfigured: config.is_unconfigured(),
            token_name: None,
        })
    }

    pub fn set_token(&mut self, token: &str) {
        self.token = token.to_string();
    }

    /// Name the token in the hints after a refused request.
    pub(crate) fn set_token_name(&mut self, name: TokenName) {
        self.token_name = Some(name);
    }

    /// The name from [`Cf::set_token_name`].
    pub(crate) fn token_name(&self) -> String {
        self.token_name.as_ref().map_or("CLOUDFLARE_API_TOKEN".into(), TokenName::to_string)
    }

    /// What to say when the token sees no account that could own `domain`.
    pub(crate) fn no_accounts(&self, domain: &str) -> String {
        let name = self.token_name();
        format!("Cloudflare did not list the accounts with {name}. Its Account Resources must include the account that owns {domain}")
    }

    /// Explain how to give the token access to the account of `domain`, or to set its ID.
    pub(crate) fn account_recovery(&self, ctx: &Context<'_>, domain: &str) {
        let (cmail, token) = (&self.cmail, self.token_name());
        let add = match self.setup_first("CF_ACCOUNT_ID") {
            Some(first) => format!(
                "Copy its Account ID (not Zone ID) from the dashboard.
     {first}, so run {cmail} setup first,
     then add the ID to your config as setup says."
            ),
            None => format!(
                "Copy its Account ID (not Zone ID) from the dashboard and add it to your config:
       {} config set CF_ACCOUNT_ID <32-character account ID>",
                cmail.for_set("CF_ACCOUNT_ID")
            ),
        };
        let replace = match &self.token_name {
            Some(TokenName::Exported) => "export it as CLOUDFLARE_API_TOKEN".to_string(),
            Some(TokenName::Unsaved) => "use it instead of this new one".to_string(),
            Some(TokenName::Key(_)) | None => format!("update {token} in your config"),
        };
        ctx.text(&format!(
            "To unlock account discovery:
  1. Open https://dash.cloudflare.com/profile/api-tokens and edit the token in use:
     {token}.
     An active token is not proof of account/zone access. Under Account Resources,
     include the account that owns {domain} (not All accounts) and keep the others
     that this token needs. Under Zone Resources, add a row for {domain}
     (Specific zone) and keep the others or, to let cmail add it, include All
     zones from that account. Zone lookup needs Zone > Zone > Read; zone creation
     needs Zone > Zone > Edit. Destination registration needs
     Account > Email Routing Addresses > Edit.
  2. Open https://dash.cloudflare.com/ and select the intended account/domain.
     {add}
     This skips account listing; it does NOT grant zone read/create permissions.
     If the domain already exists but was not found, fix its token scope first.
  3. If you create a replacement token, {replace}
     (do not share it), then rerun {cmail} setup.
"
        ));
    }

    /// What to do about a token that Cloudflare does not accept at all.
    fn rejected_hint(&self) -> String {
        let active = "an active API token from https://dash.cloudflare.com/profile/api-tokens";
        match self.token_name.as_ref().unwrap_or(&self.source) {
            TokenName::Unsaved => format!(
                "token rejected: the new token is not saved, and the tokens in .env stay as they are. Run {} setup again with {active}",
                self.cmail
            ),
            TokenName::Exported => {
                format!("token rejected: unset the exported CLOUDFLARE_API_TOKEN, or replace it with {active}")
            }
            TokenName::Key(key) => format!("token rejected: replace {key} in your config with {active}"),
        }
    }

    pub fn set_cmail(&mut self, cmail: impl Into<Program>) {
        self.cmail = cmail.into();
    }

    /// How hints name this program.
    pub fn cmail(&self) -> &Program {
        &self.cmail
    }

    /// Why setup must run before `key` is changed, if it must.
    pub(crate) fn setup_first(&self, key: &str) -> Option<String> {
        setup_first(self.unconfigured, &self.domain, &self.cmail, key)
    }

    fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        seconds: u64,
    ) -> std::result::Result<(u16, String), String> {
        let timeout = Duration::from_secs(seconds.max(1));
        let agent = ureq::AgentBuilder::new().timeout_connect(timeout).timeout(timeout).build();
        let request = agent
            .request(method, &format!("{}{path}", self.base))
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Content-Type", "application/json");
        let response = match body {
            Some(body) => request.send_string(&body.to_string()),
            None => request.call(),
        };
        match response {
            Ok(r) => Ok((r.status(), r.into_string().unwrap_or_default())),
            Err(ureq::Error::Status(code, r)) => Ok((code, r.into_string().unwrap_or_default())),
            Err(ureq::Error::Transport(t)) => Err(transport_reason(&t, seconds.max(1))),
        }
    }

    /// True only for an active token; errors are silent (doctor reports them).
    pub fn token_valid(&self, ctx: &Context<'_>) -> bool {
        if self.token.is_empty() {
            return false;
        }
        match self.send("GET", "/user/tokens/verify", None, ctx.timeout as u64) {
            Ok((200..=299, body)) => serde_json::from_str::<Value>(&body)
                .is_ok_and(|v| v.pointer("/result/status").and_then(Value::as_str) == Some("active")),
            _ => false,
        }
    }

    pub fn get(&self, ctx: &Context<'_>, path: &str) -> Result<Value> {
        self.request(ctx, "GET", path, None, None)
    }

    /// One API call with shared diagnostics. `limit` shortens the timeout for bounded waits.
    pub fn request(
        &self,
        ctx: &Context<'_>,
        method: &str,
        path: &str,
        body: Option<&Value>,
        limit: Option<u64>,
    ) -> Result<Value> {
        match self.call(ctx, method, path, body, limit)? {
            Ok(value) => Ok(value),
            Err(error) => self.fail(ctx, method, path, error),
        }
    }

    /// One API call that hands a Cloudflare error back instead of printing it.
    /// Transport failures still stop here: their outcome is unknown, so no caller may treat them as answers.
    pub fn call(
        &self,
        ctx: &Context<'_>,
        method: &str,
        path: &str,
        body: Option<&Value>,
        limit: Option<u64>,
    ) -> Result<std::result::Result<Value, ApiError>> {
        match self.attempt(ctx, method, path, body, limit) {
            Ok(value) => Ok(Ok(value)),
            Err(Failure::Api(error)) => Ok(Err(error)),
            Err(Failure::Transport(kind)) => {
                warn_transport(ctx, method, &kind);
                die(format!("Cloudflare request failed: {method} {path} ({kind})"))
            }
        }
    }

    /// One API call that prints nothing and hands back every failure, transport included, for
    /// callers that must explain a failure in their own context (such as after a write).
    pub fn attempt(
        &self,
        ctx: &Context<'_>,
        method: &str,
        path: &str,
        body: Option<&Value>,
        limit: Option<u64>,
    ) -> std::result::Result<Value, Failure> {
        let configured = ctx.timeout as u64;
        let seconds = limit.map_or(configured, |l| l.min(configured));
        ctx.prompts.request(&format!("Request: Cloudflare {method} {path} (timeout {configured}s)"));
        let _writing = (method != "GET").then(|| ctx.writing());
        let sent = self.send(method, path, body, seconds);
        if method != "GET" && !matches!(sent, Ok((..=499, _))) {
            ctx.trail().set_outcome_unknown(true);
        }
        let (status, body) = sent.map_err(Failure::Transport)?;
        let parsed: Option<Value> = serde_json::from_str(&body).ok();
        let success = parsed.as_ref().is_some_and(|v| v.get("success") == Some(&Value::Bool(true)));
        if (200..300).contains(&status) && success {
            return Ok(parsed.unwrap());
        }
        let detail = self.error_detail(&body, parsed.as_ref());
        let codes = parsed
            .as_ref()
            .and_then(|v| v.get("errors"))
            .and_then(Value::as_array)
            .map(|errors| errors.iter().filter_map(|e| e.get("code").and_then(Value::as_i64)).collect())
            .unwrap_or_default();
        Err(Failure::Api(ApiError { status, codes, detail }))
    }

    /// The redacted, length-capped description of a failed answer. Tokens are replaced before any
    /// cut, so a token that straddles a cut can never leave a prefix behind. The longer token goes
    /// first, so one that contains the other can never leave a tail behind.
    fn error_detail(&self, body: &str, parsed: Option<&Value>) -> String {
        let mut secrets = [&self.token, &self.other_secret];
        secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
        let redact = |text: String| {
            secrets
                .iter()
                .filter(|secret| !secret.is_empty())
                .fold(text, |text, secret| text.replace(secret.as_str(), "[redacted]"))
        };
        let detail = match parsed {
            _ if body.is_empty() => "empty response body".to_string(),
            Some(v) => match v.get("errors") {
                Some(errors) if truthy(errors) => errors.to_string(),
                _ => v.to_string(),
            },
            None => format!("non-JSON response: {}", redact(body.to_string()).chars().take(500).collect::<String>()),
        };
        redact(detail).chars().take(1000).collect()
    }

    /// Print the hint for a failed call and stop with its status and redacted detail.
    pub fn fail<T>(&self, ctx: &Context<'_>, method: &str, path: &str, error: ApiError) -> Result<T> {
        self.explain(ctx, method, path, &error);
        stop(method, path, error)
    }

    /// Print the hint for a failed call, for a caller that can go on after it.
    pub(crate) fn explain(&self, ctx: &Context<'_>, method: &str, path: &str, error: &ApiError) {
        let ApiError { status, codes, .. } = error;
        let status = *status;
        let domain = if self.domain.is_empty() { "your domain" } else { &self.domain };
        let route = path.split('?').next().unwrap_or(path);
        if route.contains("/email/sending/") {
            // Sending routes use their own token and table; the receive-token hints below would mislead.
            ctx.warn(sending_hint(status, codes, domain, &self.cmail, self.setup_first("CF_SENDING_TOKEN").as_deref()));
            return;
        }
        let rejected = error.token_rejected();
        if rejected || status == 403 {
            // No permission helps a token that Cloudflare does not accept at all.
            if rejected || route == "/user/tokens/verify" {
                ctx.warn(self.rejected_hint());
                if self.token_name.is_none() && self.source != TokenName::Exported {
                    ctx.warn(
                        Problem::new("a rejected token has expired, was deleted or is mistyped")
                            .next(" — ", "save the new one with ")
                            .step(Step::Set("CLOUDFLARE_API_TOKEN")),
                    );
                }
            } else if route.starts_with("/accounts/") && route.contains("/email/routing/addresses") {
                ctx.warn("check token access to this account and grant Account > Email Routing Addresses > Edit");
            } else if route.starts_with("/zones/") && route.contains("/email/routing/rules") {
                ctx.warn("check token access to this zone and grant Zone > Email Routing Rules > Edit");
            } else if route.starts_with("/zones/") && route.contains("/email/routing") {
                ctx.warn("check token access to this zone and grant Zone > Zone Settings > Edit");
            } else if route == "/accounts" {
                self.account_recovery(ctx, domain);
            } else if route == "/zones" && method == "POST" {
                ctx.warn(format!(
                    "this token cannot see {domain}. If it is already on Cloudflare, add a row under Zone Resources, Include -> Specific zone -> {domain}, keep the others, and check that Account Resources includes its owning account. Only to let cmail add it, grant Zone > Zone > Edit with Zone Resources: All zones from that account"
                ));
            } else if route == "/zones" || route.starts_with("/zones/") {
                ctx.warn(format!("check Zone Resources includes {domain}; grant Zone > Zone > Read"));
            } else {
                ctx.warn(format!("check token resource access and permissions for {path}"));
            }
            match &self.token_name {
                Some(_) if route == "/accounts" && !rejected => ctx.warn(self.no_accounts(domain)),
                Some(name) => ctx.warn(format!("Cloudflare refused this request with {name}")),
                None => {}
            }
        }
        if route.starts_with("/zones/") && route.ends_with("/email/routing/dns") {
            ctx.warn(format!(
                "open Cloudflare > {domain} > Email > Email Routing; check conflicting MX/TXT records. Do not delete an existing mail provider's records without planning the migration"
            ));
        }
        if status == 429 {
            ctx.warn(format!("Cloudflare rate limit reached — wait before rerunning {} setup", self.cmail));
        } else if (500..600).contains(&status) {
            ctx.warn("Cloudflare service error — check https://www.cloudflarestatus.com/ and retry later; inspect the dashboard first if a write was attempted");
        }
    }

    /// Every Email Sending subdomain of a zone, across all pages. Nothing is printed: the
    /// caller explains a failure, because what it means depends on whether a write already went out.
    pub fn sending_subdomains(&self, ctx: &Context<'_>, zone: &str) -> std::result::Result<Vec<Value>, ListError> {
        let mut records = Vec::new();
        let mut page = 1u64;
        loop {
            if page > 1000 {
                return Err(ListError::Malformed(
                    "sending-subdomain listing exceeded 1000 pages — no complete result available".into(),
                ));
            }
            let path = format!("/zones/{zone}/email/sending/subdomains?per_page=50&page={page}");
            let response = match self.attempt(ctx, "GET", &path, None, None) {
                Ok(response) => response,
                Err(failure) => return Err(ListError::Failed { path, failure }),
            };
            let Some(batch) = response.get("result").and_then(Value::as_array).cloned() else {
                return Err(ListError::Malformed(
                    "Cloudflare returned no sending-subdomain list (missing result)".into(),
                ));
            };
            let count = batch.len() as u64;
            records.extend(batch);
            let total = response.pointer("/result_info/total_pages").cloned().unwrap_or(Value::Null);
            let pages =
                if truthy(&total) { whole_number(&total) } else { Some(if count >= 50 { page + 1 } else { page }) };
            let Some(pages) = pages else {
                return Err(ListError::Malformed("Cloudflare returned invalid sending-subdomain pagination".into()));
            };
            if page >= pages {
                break;
            }
            page += 1;
        }
        Ok(records)
    }

    /// Every destination address of an account, across all pages.
    pub fn addresses(&self, ctx: &Context<'_>, account: &str, limit: Option<u64>) -> Result<Vec<Value>> {
        let mut records = Vec::new();
        let mut page = 1u64;
        loop {
            if page > 1000 {
                return die("destination listing exceeded 1000 pages — no complete result available");
            }
            let path = format!("/accounts/{account}/email/routing/addresses?per_page=50&page={page}");
            let response = self.request(ctx, "GET", &path, None, limit)?;
            let batch = match response.get("result").and_then(Value::as_array) {
                Some(batch)
                    if batch.iter().all(|d| {
                        nonempty_str(&d["email"]).is_some()
                            && (d["verified"].is_null() || nonempty_str(&d["verified"]).is_some())
                    }) =>
                {
                    batch.clone()
                }
                _ => return die("Cloudflare returned invalid destination addresses"),
            };
            let count = batch.len();
            records.extend(batch);
            let total = response.pointer("/result_info/total_pages").cloned().unwrap_or(Value::Null);
            let pages =
                if total.is_null() { Some(if count == 50 { page + 1 } else { page }) } else { whole_number(&total) };
            let Some(pages) = pages else { return die("Cloudflare returned invalid destination pagination") };
            if page >= pages {
                break;
            }
            page += 1;
        }
        Ok(records)
    }

    /// Every routing rule of a zone, across all pages.
    pub fn rules(&self, ctx: &Context<'_>, zone: &str) -> Result<Vec<Value>> {
        let mut records = Vec::new();
        let mut page = 1u64;
        loop {
            if page > 1000 {
                return die("forwarding-rule listing exceeded 1000 pages");
            }
            let response = self.get(ctx, &format!("/zones/{zone}/email/routing/rules?per_page=50&page={page}"))?;
            let Some(batch) = response.get("result").and_then(Value::as_array).cloned() else {
                return die("Cloudflare returned invalid forwarding rules — no complete result available");
            };
            let count = batch.len() as u64;
            records.extend(batch);
            let total = response.pointer("/result_info/total_pages").cloned().unwrap_or(Value::Null);
            let pages =
                if truthy(&total) { whole_number(&total) } else { Some(if count >= 50 { page + 1 } else { page }) };
            let Some(pages) = pages else { return die("Cloudflare returned invalid forwarding-rule pagination") };
            if page >= pages {
                break;
            }
            page += 1;
        }
        Ok(records)
    }

    /// The saved CF_ZONE_ID, else the single zone named DOMAIN.
    pub fn zone_id_for_domain(&self, ctx: &Context<'_>, config: &Config) -> Result<String> {
        let saved = config.get("CF_ZONE_ID");
        if !saved.is_empty() {
            return Ok(saved.to_string());
        }
        let domain = config.get("DOMAIN");
        let response = self.get(ctx, &format!("/zones?name={domain}"))?;
        let found: Option<Vec<&Value>> = response
            .get("result")
            .and_then(Value::as_array)
            .map(|zones| zones.iter().filter(|z| z["name"].as_str() == Some(domain)).collect());
        let id = match found.as_deref() {
            Some([zone]) => zone["id"].as_str(),
            _ => None,
        };
        match id {
            Some(id) => Ok(id.to_string()),
            None => die(Problem::new(format!("zone for {domain} not uniquely found"))
                .next("; ", "check Cloudflare token resources and ")
                .step(Step::Setup)),
        }
    }

    /// Owning account of a zone; never assume the first account owns it. `unchanged` says
    /// what the caller has not done yet when the ID is missing.
    pub fn account_for_zone(&self, ctx: &Context<'_>, zone: &str, unchanged: &str) -> Result<String> {
        let response = self.get(ctx, &format!("/zones/{zone}"))?;
        match nonempty_str(&response["result"]["account"]["id"]) {
            Some(account) => Ok(account.to_string()),
            None => die(format!("Cloudflare zone is missing its account ID — {unchanged}")),
        }
    }

    /// Register a destination and send Cloudflare's verification email; never waits.
    pub fn register_destination(&self, ctx: &Context<'_>, account: &str, email: &str) -> Result<Value> {
        self.request(
            ctx,
            "POST",
            &format!("/accounts/{account}/email/routing/addresses"),
            Some(&json!({"email": email})),
            None,
        )
    }

    /// Replace only the forward destination of one rule, then read it back.
    /// PUT replaces the whole rule, so name, matchers, priority and enabled are resent.
    pub fn update_rule_forward(&self, ctx: &Context<'_>, zone: &str, rule: &Value, destination: &str) -> Result<()> {
        let id =
            rule.get("id").filter(|v| truthy(v)).or_else(|| rule.get("tag")).and_then(Value::as_str).filter(|id| {
                (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            });
        let Some(id) = id else { return die("forwarding rule has no usable ID — nothing was changed") };
        let mut payload = Map::new();
        for key in ["name", "matchers", "priority", "enabled"] {
            if let Some(value) = rule.get(key).filter(|v| !v.is_null()) {
                payload.insert(key.into(), value.clone());
            }
        }
        payload.insert("actions".into(), json!([{"type": "forward", "value": [destination]}]));
        let payload = Value::Object(payload);
        let _writing = ctx.writing(); // until it is read back
        self.request(ctx, "PUT", &format!("/zones/{zone}/email/routing/rules/{id}"), Some(&payload), None)?;
        ctx.trail().set_outcome_unknown(true); // until it is read back
        let response = self.get(ctx, &format!("/zones/{zone}/email/routing/rules/{id}"))?;
        let result = &response["result"];
        if result["actions"] != payload["actions"] || result["matchers"] != payload["matchers"] {
            let domain = if self.domain.is_empty() { "your domain" } else { &self.domain };
            return die(Problem::new(format!(
                "Cloudflare accepted the change but the rule does not read back as forwarding to {destination}"
            ))
            .next(
                " — ",
                format!("open Cloudflare > {domain} > Email > Email Routing > Routing rules and check where the address forwards"),
            ));
        }
        ctx.trail().set_outcome_unknown(false);
        Ok(())
    }

    /// Zone, routing, destination, and rule state for `cmail status`.
    pub fn status_data(&self, ctx: &Context<'_>, zone_id: &str, domain: &str) -> Result<Value> {
        let zone = self.get(ctx, &format!("/zones/{zone_id}"))?;
        let z = &zone["result"];
        if z["name"].as_str() != Some(domain) || !z["status"].is_string() || nonempty_str(&z["account"]["id"]).is_none()
        {
            return die(mismatch("saved zone does not match DOMAIN or returned malformed data", zone_id));
        }
        let account = z["account"]["id"].as_str().unwrap();
        let routing = self.get(ctx, &format!("/zones/{zone_id}/email/routing"))?;
        if !routing["result"]["enabled"].is_boolean() {
            return die("Cloudflare returned invalid Email Routing state");
        }
        let destinations = self.addresses(ctx, account, None)?;
        let rules = self.rules(ctx, zone_id)?;
        let pick = |v: &Value, k: &str| v.get(k).cloned().unwrap_or(Value::Null);
        Ok(json!({
            "zone": {"id": zone_id, "name": z["name"], "status": z["status"], "account_id": account,
                     "nameservers": if truthy(&z["name_servers"]) { z["name_servers"].clone() } else { json!([]) }},
            "routing": {"enabled": routing["result"]["enabled"],
                        "status": if truthy(&routing["result"]["status"]) { routing["result"]["status"].clone() } else { json!("unknown") }},
            "destinations": destinations.iter().map(|d| json!({"email": d["email"], "verified": !d["verified"].is_null(), "verified_at": d["verified"]})).collect::<Vec<_>>(),
            "rules": rules.iter().map(|r| json!({"id": pick(r, "id"), "enabled": pick(r, "enabled"), "matchers": pick(r, "matchers"), "actions": pick(r, "actions")})).collect::<Vec<_>>(),
        }))
    }

    /// Every address on a domain and where it forwards, for `cmail list`.
    pub fn list_data(&self, ctx: &Context<'_>, zone_id: &str, domain: &str) -> Result<Value> {
        self.list_with_destinations(ctx, zone_id, domain).map(|(data, _, _)| data)
    }

    /// [`Cf::list_data`], then the ID of the domain's account and its destination addresses, which it reads too.
    pub fn list_with_destinations(
        &self,
        ctx: &Context<'_>,
        zone_id: &str,
        domain: &str,
    ) -> Result<(Value, String, Vec<Value>)> {
        let zone = self.get(ctx, &format!("/zones/{zone_id}"))?;
        let z = &zone["result"];
        if z["name"].as_str() != Some(domain) || nonempty_str(&z["account"]["id"]).is_none() {
            return die(mismatch("zone does not match DOMAIN or returned malformed data", zone_id));
        }
        let account = z["account"]["id"].as_str().unwrap();
        let destinations = self.addresses(ctx, account, None)?;
        let rules = self.rules(ctx, zone_id)?;
        let catch_all = self.get(ctx, &format!("/zones/{zone_id}/email/routing/rules/catch_all"))?;
        let catch_all = catch_all.get("result").cloned().unwrap_or(Value::Null);
        if !(catch_all.is_null() || catch_all.is_object()) {
            return die("Cloudflare returned an invalid catch-all rule");
        }
        let actions = |rule: &Value| -> Value {
            let list = rule.get("actions").and_then(Value::as_array).cloned().unwrap_or_default();
            Value::Array(
                list.iter()
                    .map(|a| {
                        let kind = if truthy(&a["type"]) { a["type"].clone() } else { json!("unknown") };
                        let value = if truthy(&a["value"]) { a["value"].clone() } else { json!([]) };
                        let mut out = json!({"type": kind, "value": value});
                        if out["type"] == "forward" {
                            let targets: Vec<Value> = out["value"]
                                .as_array()
                                .map(|v| {
                                    v.iter()
                                        .map(|e| {
                                            let state = destination_state(&destinations, e.as_str().unwrap_or(""));
                                            json!({"email": e, "state": state})
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            out["destinations"] = Value::Array(targets);
                        }
                        out
                    })
                    .collect(),
            )
        };
        let matchers = |rule: &Value| rule.get("matchers").and_then(Value::as_array).cloned().unwrap_or_default();
        let rule_id = |rule: &Value| match rule.get("id") {
            Some(id) if truthy(id) => id.clone(),
            _ => rule.get("tag").cloned().unwrap_or(Value::Null),
        };
        let mut addresses: Vec<Value> = rules
            .iter()
            .filter(|r| !matchers(r).iter().any(|m| m["type"] == "all"))
            .map(|r| {
                let address = matchers(r)
                    .iter()
                    .find(|m| m["type"] == "literal" && m["field"] == "to")
                    .map_or(Value::Null, |m| m["value"].clone());
                // The same verdict `cmail forward` refuses with, so a caller never offers the change.
                let changeable = address.as_str().is_some_and(|a| crate::forward::changeable(&rules, a));
                json!({
                    "address": address, "rule_id": rule_id(r),
                    "name": if truthy(&r["name"]) { r["name"].clone() } else { json!("") },
                    "enabled": r["enabled"] == true, "priority": r.get("priority").cloned().unwrap_or(Value::Null),
                    "matchers": Value::Array(matchers(r)), "actions": actions(r),
                    "changeable": changeable,
                })
            })
            .collect();
        addresses.sort_by_key(|a| a["address"].as_str().unwrap_or("~").to_ascii_lowercase());
        let catch_all = if catch_all.is_null() || (matchers_empty_actions(&catch_all) && catch_all["enabled"].is_null())
        {
            Value::Null
        } else {
            json!({"rule_id": rule_id(&catch_all), "enabled": catch_all["enabled"] == true, "actions": actions(&catch_all)})
        };
        let data = json!({"domain": z["name"], "zone_id": zone_id, "zone_status": z["status"], "addresses": addresses, "catch_all": catch_all});
        Ok((data, account.to_string(), destinations))
    }
}

/// The zone is not the configured one: what to check.
fn mismatch(message: &str, zone_id: &str) -> Problem {
    let check = format!("{}check ", unset_first(zone_id));
    Problem::new(message).next("; ", check).step(Step::Settings).and(" and the Cloudflare dashboard")
}

/// What goes before the check of a zone that is not the domain's, when it is the one a variable gives.
pub(crate) fn unset_first(zone_id: &str) -> &'static str {
    match std::env::var("CF_ZONE_ID") {
        Ok(exported) if exported == zone_id => "unset CF_ZONE_ID, which is exported and used for this domain, or ",
        _ => "",
    }
}

/// The account's destination entry for `email`, if it is registered. The last entry wins
/// when Cloudflare lists an address twice, so list, forward and notify always agree.
pub fn destination<'a>(destinations: &'a [Value], email: &str) -> Option<&'a Value> {
    destinations.iter().rev().find(|d| d["email"].as_str().is_some_and(|e| e.eq_ignore_ascii_case(email)))
}

/// Destination state decides whether forwarding actually delivers.
pub fn destination_state(destinations: &[Value], email: &str) -> &'static str {
    match destination(destinations, email) {
        None => "unregistered",
        Some(d) if d["verified"].is_null() => "unverified",
        Some(_) => "verified",
    }
}

fn matchers_empty_actions(rule: &Value) -> bool {
    rule.get("actions").and_then(Value::as_array).is_none_or(Vec::is_empty)
}

/// Rules matching `address` (any matcher value, case-insensitive).
pub fn rules_for<'a>(rules: &'a [Value], address: &str) -> Vec<&'a Value> {
    let address = address.to_ascii_lowercase();
    rules
        .iter()
        .filter(|r| {
            r.get("matchers").and_then(Value::as_array).is_some_and(|ms| {
                ms.iter().any(|m| m["value"].as_str().is_some_and(|v| v.to_ascii_lowercase() == address))
            })
        })
        .collect()
}

/// Human-readable targets of a rule's actions.
pub fn describe_targets(actions: &Value, list_style: bool) -> String {
    let actions = actions.as_array().cloned().unwrap_or_default();
    if actions.is_empty() {
        return "no action".into();
    }
    actions
        .iter()
        .map(|a| {
            let kind = a["type"].as_str().unwrap_or("unknown");
            let strings = |v: &Value| -> Vec<String> {
                v.as_array()
                    .map(|v| v.iter().map(|e| e.as_str().unwrap_or("").to_string()).collect())
                    .unwrap_or_default()
            };
            if kind == "forward" {
                if list_style {
                    let dests = a["destinations"].as_array().cloned().unwrap_or_default();
                    if dests.is_empty() {
                        return "forward (no destination)".into();
                    }
                    return dests
                        .iter()
                        .map(|d| {
                            format!("{} ({})", d["email"].as_str().unwrap_or(""), d["state"].as_str().unwrap_or(""))
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                }
                let values = strings(&a["value"]);
                if values.is_empty() {
                    "forward (no destination)".into()
                } else {
                    values.join(", ")
                }
            } else if kind == "drop" && list_style {
                "drop".into()
            } else if a["value"].is_array() {
                format!("{kind} {}", strings(&a["value"]).join(", ")).trim_end().to_string()
            } else {
                kind.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_text() {
        assert_eq!(
            describe_targets(&json!([{"type": "forward", "value": ["a@x.io", "b@x.io"]}]), false),
            "a@x.io, b@x.io"
        );
        assert_eq!(describe_targets(&json!([{"type": "worker", "value": ["parser"]}]), false), "worker parser");
        assert_eq!(describe_targets(&json!([{"type": "drop"}]), false), "drop");
        assert_eq!(describe_targets(&json!([]), false), "no action");
        assert_eq!(describe_targets(&json!([{"type": "forward", "value": []}]), false), "forward (no destination)");
    }

    /// The hints for a configured domain.
    fn sending_hint(status: u16, codes: &[i64], domain: &str, cmail: &str) -> String {
        super::sending_hint(status, codes, domain, &cmail.into(), None)
    }

    fn send_hint(s: u16, codes: &[i64], detail: &str, domain: &str, to: &str, cmail: &str) -> Option<String> {
        super::send_hint(s, codes, detail, domain, to, &cmail.into(), None)
    }

    #[test]
    fn sending_hints_follow_the_error_table() {
        assert!(sending_hint(401, &[10101], "example.com", "cmail")
            .starts_with("sending token rejected — replace CF_SENDING_TOKEN"));
        assert!(sending_hint(401, &[10103], "example.com", "cmail").contains("Email Sending · Edit"));
        assert_eq!(
            sending_hint(403, &[10102], "example.com", "cmail"),
            "sending token lacks permission — grant Email Sending · Edit for the account that owns example.com, with Zone Resources including example.com"
        );
        assert!(sending_hint(403, &[10105], "x", "cmail").contains("not entitled to Email Sending"));
        assert!(sending_hint(403, &[10207], "x", "cmail").starts_with("sending is disabled or paused"));
        assert!(sending_hint(429, &[10004], "x", "cmail").starts_with("Cloudflare sending limit reached"));
        assert!(sending_hint(503, &[10100], "x", "cmail").starts_with("Cloudflare service error"));
        assert!(!sending_hint(429, &[], "x", "cmail").contains("cmail setup"));
    }

    #[test]
    fn a_token_may_fix_a_refusal_unless_the_account_may_not_send() {
        let may_fix =
            |status, codes: &[i64]| ApiError { status, codes: codes.to_vec(), detail: String::new() }.token_may_fix();
        for (status, codes) in [(401, &[10101][..]), (401, &[10103]), (403, &[10102]), (403, &[10777]), (403, &[])] {
            assert!(may_fix(status, codes), "{status} {codes:?}");
        }
        for (status, codes) in
            [(403, &[10105][..]), (403, &[10203]), (403, &[10207]), (403, &[10102, 10105]), (429, &[10102]), (500, &[])]
        {
            assert!(!may_fix(status, codes), "{status} {codes:?}");
        }
    }

    #[test]
    fn the_rejected_token_hint_names_the_program_it_was_given() {
        // Without --config the text is exactly what it always was.
        assert_eq!(
            sending_hint(401, &[10101], "x", "cmail"),
            "sending token rejected — replace CF_SENDING_TOKEN (cmail config set CF_SENDING_TOKEN --stdin) with an active token"
        );
        assert_eq!(
            send_hint(401, &[10101], "", "x", "me@example.net", "cmail --config 'a b'").as_deref(),
            Some("sending token rejected — replace CF_SENDING_TOKEN (cmail --config 'a b' config set CF_SENDING_TOKEN --stdin) with an active token")
        );
    }

    #[test]
    fn the_rejected_token_hint_says_to_run_setup_first_when_no_token_can_be_saved_yet() {
        let first = Some("new.example is not in domains.json");
        let hint = super::sending_hint(401, &[10101], "new.example", &"cmail --domain new.example".into(), first);
        assert_eq!(
            hint,
            "sending token rejected, and new.example is not in domains.json — run cmail --domain new.example setup first, then replace CF_SENDING_TOKEN with an active token"
        );
        let send = super::send_hint(401, &[10101], "", "new.example", "me@example.net", &"cmail".into(), first);
        assert!(send.is_some_and(|hint| hint.contains("run cmail setup first")));
    }

    #[test]
    fn unknown_sending_codes_show_status_and_code() {
        let hint = sending_hint(409, &[1000], "example.com", "cmail");
        assert!(hint.contains("HTTP 409") && hint.contains("error code 1000"), "{hint}");
        assert!(sending_hint(400, &[], "x", "cmail").contains("HTTP 400 with no error code"));
        assert!(sending_hint(400, &[1, 2], "x", "cmail").contains("error codes 1, 2"));
        let hint = sending_hint(403, &[10999], "example.com", "cmail");
        assert!(hint.contains("error code 10999") && hint.contains("Email Sending · Edit"), "{hint}");
    }

    #[test]
    fn send_hints_name_the_recipient_then_follow_the_error_table() {
        let unverified = send_hint(403, &[10208], "", "example.com", "Owner@Example.net", "cmail").unwrap();
        assert!(unverified.starts_with("Owner@Example.net is not a verified destination address."), "{unverified}");
        assert!(unverified.contains("Workers Free plan") && unverified.contains("Workers Paid"), "{unverified}");
        assert!(unverified.contains("; verify it with cmail forward/setup or the dashboard. Sending"), "{unverified}");
        // With a file or a domain in the name, each command is whole.
        let named = send_hint(403, &[10208], "", "example.com", "me@example.net", "cmail --config 'a b'").unwrap();
        let commands = "cmail --config 'a b' setup, with cmail --config 'a b' forward ADDRESS or in the dashboard";
        assert!(named.contains(&format!("; verify it with {commands}. Sending")), "{named}");
        let detail = r#"[{"code":10001,"message":"Recipient is SUPPRESSED"}]"#;
        assert_eq!(
            send_hint(400, &[10001], detail, "example.com", "me@example.net", "cmail").as_deref(),
            Some("Cloudflare suppressed me@example.net after a bounce or complaint — check Compute > Email Service > Email Sending > Suppressions; hard bounces expire after 7 days")
        );
        // A bare 400 (or the suppression word on another status) is not a suppression: no documented answer.
        let schema = r#"[{"code":10001,"message":"email.sending.error.invalid_request_schema"}]"#;
        assert_eq!(send_hint(400, &[10001], schema, "example.com", "me@example.net", "cmail"), None);
        assert!(!send_hint(403, &[10102], "suppressed", "x", "me@example.net", "cmail")
            .unwrap()
            .contains("suppressed me@"));
        // 10208 needs its documented status; every other documented answer is sending_hint's, unchanged.
        assert_eq!(send_hint(401, &[10208], "", "x", "me@example.net", "cmail"), None);
        for (status, codes) in [(401, vec![10101]), (403, vec![10102]), (429, vec![10004]), (503, vec![10100])] {
            assert_eq!(
                send_hint(status, &codes, "", "x", "me@example.net", "cmail"),
                Some(sending_hint(status, &codes, "x", "cmail"))
            );
        }
        assert_eq!(sending_hint(401, &[10000], "x", "cmail"), sending_hint(401, &[10101], "x", "cmail"));
        // Unknown answers have no documented hint; sending_hint gives the generic one.
        for (status, codes) in [(403, vec![10999]), (404, vec![10000]), (418, vec![])] {
            assert_eq!(send_hint(status, &codes, "", "x", "me@example.net", "cmail"), None);
            assert!(sending_hint(status, &codes, "x", "cmail").contains("which cmail does not recognise"));
        }
    }

    #[test]
    fn tokens_are_redacted_before_a_non_json_body_is_cut() {
        let token = "T0ken_".repeat(7);
        let cf = Cf {
            token: token.clone(),
            other_secret: "other-secret-value".into(),
            base: String::new(),
            domain: String::new(),
            cmail: "cmail".into(),
            unconfigured: false,
            token_name: None,
            source: TokenName::Exported,
        };
        // The token starts 10 characters before the 500-character cut, so a cut taken first would keep
        // its first 10 characters.
        let body = format!("{}{token} and other-secret-value {}", "x".repeat(490), "y".repeat(600));
        let detail = cf.error_detail(&body, None);
        assert!(detail.starts_with("non-JSON response: xxx"), "{detail}");
        assert!(!detail.contains(&token[..10]), "token prefix leaked: {detail}");
        assert_eq!(detail, format!("non-JSON response: {}[redacted]", "x".repeat(490)));
        // JSON answers are redacted too.
        let json_body = json!({"success": false, "errors": [{"code": 1, "message": format!("bad {token}")}]});
        let detail = cf.error_detail(&json_body.to_string(), Some(&json_body));
        assert!(detail.contains("bad [redacted]") && !detail.contains(&token[..10]), "{detail}");
    }

    #[test]
    fn a_refused_request_names_the_token_only_when_setup_said_which_it_is() {
        let mut cf = Cf::new(&Config::of_file(Vec::new(), "example.com")).unwrap();
        let said = |cf: &Cf, path: &str, status: u16| {
            let prompts = crate::support::Scripted::new([]);
            cf.explain(
                &Context::new(&prompts),
                "GET",
                path,
                &ApiError { status, codes: vec![], detail: String::new() },
            );
            prompts.transcript()
        };
        let hint = "warn: check token access to this zone and grant Zone > Zone Settings > Edit";
        assert_eq!(said(&cf, "/zones/z/email/routing", 403), [hint]);
        cf.set_token_name(TokenName::Unsaved);
        let named = "warn: Cloudflare refused this request with the new token, which is not saved yet";
        assert_eq!(said(&cf, "/zones/z/email/routing", 403), [hint, named]);
        assert_eq!(said(&cf, "/zones/z/email/routing", 404), Vec::<String>::new());
        let accounts = said(&cf, "/accounts", 403);
        assert_eq!(accounts.last().unwrap(), "warn: Cloudflare did not list the accounts with the new token, which is not saved yet. Its Account Resources must include the account that owns example.com");
    }

    #[test]
    fn a_rejected_token_is_replaced_where_it_comes_from() {
        let from = "an active API token from https://dash.cloudflare.com/profile/api-tokens";
        let replace = |key: &str| format!("warn: token rejected: replace {key} in your config with {from}");
        let key = |key: &str| Some(TokenName::Key(key.into()));
        for (name, hint) in [
            (None, replace("CLOUDFLARE_API_TOKEN")),
            (key("CLOUDFLARE_API_TOKEN"), replace("CLOUDFLARE_API_TOKEN")),
            (key("CLOUDFLARE_API_TOKEN__CLIENT"), replace("CLOUDFLARE_API_TOKEN__CLIENT")),
            (
                Some(TokenName::Exported),
                format!("warn: token rejected: unset the exported CLOUDFLARE_API_TOKEN, or replace it with {from}"),
            ),
            (
                Some(TokenName::Unsaved),
                format!("warn: token rejected: the new token is not saved, and the tokens in .env stay as they are. Run cmail --domain example.com setup again with {from}"),
            ),
        ] {
            let mut cf = Cf::new(&Config::of_file(Vec::new(), "example.com")).unwrap();
            cf.set_cmail("cmail --domain example.com");
            cf.token_name = name;
            let prompts = crate::support::Scripted::new([]);
            let error = ApiError { status: 401, codes: vec![], detail: String::new() };
            cf.explain(&Context::new(&prompts), "GET", "/user/tokens/verify", &error);
            assert_eq!(prompts.transcript()[0], hint);
        }
    }

    #[test]
    fn account_recovery_names_the_token_in_use_and_how_to_replace_it() {
        let key = |key: &str| Some(TokenName::Key(key.into()));
        for (name, token, replace) in [
            (None, "CLOUDFLARE_API_TOKEN", "update CLOUDFLARE_API_TOKEN in your config"),
            (
                key("CLOUDFLARE_API_TOKEN__CLIENT"),
                "CLOUDFLARE_API_TOKEN__CLIENT",
                "update CLOUDFLARE_API_TOKEN__CLIENT in your config",
            ),
            (Some(TokenName::Exported), "the exported CLOUDFLARE_API_TOKEN", "export it as CLOUDFLARE_API_TOKEN"),
            (Some(TokenName::Unsaved), "the new token, which is not saved yet", "use it instead of this new one"),
        ] {
            let mut cf = Cf::new(&Config::of_file(Vec::new(), "example.com")).unwrap();
            cf.token_name = name;
            let prompts = crate::support::Scripted::new([]);
            cf.account_recovery(&Context::new(&prompts), "example.com");
            let said = one_line(&prompts.transcript().join("\n"));
            assert!(said.contains(&format!("edit the token in use: {token}. An active token")), "{said}");
            assert!(
                said.contains(
                    "include the account that owns example.com (not All accounts) and keep the others that this token needs."
                ),
                "{said}"
            );
            assert!(said.contains("add a row for example.com (Specific zone) and keep the others"), "{said}");
            assert!(
                said.contains(&format!("If you create a replacement token, {replace} (do not share it)")),
                "{said}"
            );
        }
    }

    /// The words of `text`, without its line breaks and comment signs.
    fn one_line(text: &str) -> String {
        text.split_whitespace().filter(|word| *word != "#").collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn the_templates_give_the_advice_of_the_token_instructions() {
        use crate::config::{SECRETS_TEMPLATE, TEMPLATE};
        for (template, key, new_zone) in [
            (TEMPLATE, "CLOUDFLARE_API_TOKEN", true),
            (TEMPLATE, "CF_SENDING_TOKEN", false),
            (SECRETS_TEMPLATE, "CLOUDFLARE_API_TOKEN", true),
            (SECRETS_TEMPLATE, "CF_SENDING_TOKEN", false),
        ] {
            let (before, _) = template.split_once(&format!("\n{key}=\n")).unwrap();
            let comment = one_line(before.rsplit("\n\n").next().unwrap());
            assert!(comment.contains(&one_line(TOKEN_RESOURCES)), "{key}: {comment}");
            assert_eq!(comment.contains(&one_line(NEW_ZONE_RESOURCES)), new_zone, "{key}: {comment}");
        }
    }

    #[test]
    fn a_token_inside_the_other_token_leaves_no_tail() {
        let long = "abcdefghijklmnopqrstuvwxyz0123456789ABCD".to_string();
        let short = long[..20].to_string();
        // Either client may hold the shorter token; the longer one must still vanish whole.
        for (token, other_secret) in [(short.clone(), long.clone()), (long.clone(), short.clone())] {
            let empty = String::new;
            let cf = Cf {
                token,
                other_secret,
                base: empty(),
                domain: empty(),
                cmail: "cmail".into(),
                unconfigured: false,
                token_name: None,
                source: TokenName::Exported,
            };
            let detail = cf.error_detail(&format!("echo {long} and {short}"), None);
            assert_eq!(detail, "non-JSON response: echo [redacted] and [redacted]");
        }
    }

    #[test]
    fn rule_matching_is_case_insensitive() {
        let rules = vec![json!({"matchers": [{"value": "Hello@Example.com"}]}), json!({"matchers": [{"type": "all"}]})];
        assert_eq!(rules_for(&rules, "hello@example.com").len(), 1);
    }
}
