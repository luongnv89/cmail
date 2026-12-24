//! `cmail setup`: guided receiving setup in nine steps, and its read-only plan.
//!
//! `Setup::load` reads the configuration, then `Setup::run_in` or `Setup::plan` does the work, so
//! a program can refuse in between (the command line does, without a terminal). Every step looks at
//! what is already there first, so a rerun skips what an earlier run finished.

use crate::cloudflare::{nonempty_str, Cf, TokenName, NEW_ZONE_RESOURCES, TOKEN_RESOURCES};
use crate::config::{self, value_of, Config, NewToken, Overrides, TokenChoice};
use crate::context::{Context, Nameservers, Trail, SETUP_STEPS};
use crate::domains;
use crate::error::{config_error, die, usage, Error, Input, Problem, Result, Step};
use crate::find_tool;
use crate::godaddy::{self, normalize_nameservers, Io};
use crate::output::{check, Check};
use crate::program::Program;
use crate::prompt::link_note;
use crate::store::shown;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const TOKEN: &str = "CLOUDFLARE_API_TOKEN";

/// What setup beside `domains.json` offers when the token cannot see the domain, for a sentence.
pub const ZONE_CHOICES: &str =
    "add the domain to Cloudflare, check again after giving the token access to it, or use another token for it";

/// Setup with its configuration loaded; nothing has been sent or saved yet.
pub struct Setup {
    /// The path given for this run. It may name a domain, which the path of `config` may not.
    path: PathBuf,
    config: Config,
    /// Values given for this run, which it saves.
    overrides: Overrides,
    /// How commands to run next name this program.
    cmail: Program,
    /// Whether a first domain goes to a new `domains.json`.
    may_start: bool,
}

/// Why a run stopped before the end.
#[derive(Debug)]
pub enum Stopped {
    /// The configuration file could no longer be read when step 2 loaded it again.
    Unreadable(Error),
    Failed(Error),
}

impl From<Error> for Stopped {
    fn from(error: Error) -> Stopped {
        Stopped::Failed(error)
    }
}

/// What setup would do, from a run that changed nothing.
#[derive(Debug)]
pub struct Plan {
    pub domain: String,
    pub destination: String,
    pub registrar: String,
    pub actions: Vec<Check>,
}

impl Setup {
    pub fn load(path: PathBuf, overrides: Overrides) -> Result<Setup> {
        let config = Config::load(path.clone(), &overrides)?;
        Ok(Setup { config, path, overrides, cmail: "cmail".into(), may_start: false })
    }

    /// Whether the file is at the default location, where a first domain goes to a new `domains.json`. Otherwise,
    /// and unless the caller says so, setup saves to one file.
    pub fn at_default(mut self, at_default: bool) -> Setup {
        self.may_start = at_default;
        self
    }

    /// How commands to run next name this program: `cmail` unless the caller passes another name, such as
    /// `cmail --domain example.com`, so a command run as printed is for the same domain.
    pub fn with_cmail(mut self, cmail: impl Into<Program>) -> Setup {
        self.cmail = cmail.into();
        self
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// True when the configuration allows only the read-only plan (`DRY_RUN=1`).
    pub fn dry_run(&self) -> bool {
        self.config.get("DRY_RUN") == "1"
    }

    /// Say so when an exported `DOMAIN` chose another domain than the one the file is for, whose settings stay as
    /// they are. A domain given for this run needs no warning: the file becomes that one's.
    fn warn_other_domain(&self, ctx: &Context<'_>) {
        let given = self.overrides.domain.as_ref().is_some_and(|domain| !domain.is_empty());
        if let Some(saved) = self.config.other_domain().filter(|_| !given) {
            let (domain, path) = (self.config.get("DOMAIN"), self.config.path.display());
            ctx.warn(format!(
                "setup is for {domain}, because DOMAIN is exported; {path} is for {saved}, and its inbox, addresses, registrar and zone ID stay as they are: those for {domain} are used in this run only and not saved — to set up {saved}, unset DOMAIN"
            ));
        }
    }

    /// Run the nine steps and return the configuration they saved.
    pub fn run_in(self, ctx: &Context<'_>) -> std::result::Result<Config, Stopped> {
        if self.dry_run() {
            let problem = Problem::new("DRY_RUN=1 allows only the read-only setup plan");
            usage(problem.next("; ", "set DRY_RUN=0 to run setup"))?;
        }
        let godaddy = self.config.registrar() == "godaddy";
        self.warn_other_domain(ctx);
        ctx.info("Setting up RECEIVING: your custom addresses will forward to an inbox you already use.");
        let cmail = &self.cmail;
        ctx.note(format!("Sending is optional and not part of this setup ({cmail} send-as, only if you want it)."));
        ctx.step_of(1, SETUP_STEPS, "Dependencies");
        if godaddy {
            if find_tool(ctx, "gddy").is_none() {
                die(Problem::new("gddy missing").next(" — ", gddy_install_hint(ctx)).step(Step::Setup))?;
            }
            ctx.done("gddy present");
        } else {
            ctx.done("no external tools needed in manual registrar mode");
        }
        ctx.check()?;
        ctx.step_of(2, SETUP_STEPS, "Configuration");
        let env = &self.config.path;
        let fresh = self.may_start && domains::is_fresh(env);
        // Nothing is saved for a domain that is still to be asked for, not even an empty file.
        if config::exists_or_link(env) || !(fresh || self.config.get("DOMAIN").is_empty()) {
            config::ensure_file(ctx, env)?;
        }
        let mut config = Config::load(self.path, &self.overrides).map_err(Stopped::Unreadable)?;
        config.hold(fresh)?;
        let given = &self.overrides;
        // The GoDaddy environment and token the domain was chosen with are saved so a single file agrees
        // with the file it was chosen from on every later run too. A shared token stays as it is.
        let godaddy_env = given.godaddy_env.as_ref().filter(|env| !env.is_empty());
        for (key, value) in [
            ("REGISTRAR", given.registrar.as_ref()),
            ("DEST_EMAIL", given.destination.as_ref()),
            ("ADDRESSES", given.addresses.as_ref()),
            ("GDDY_ENV", godaddy_env),
            ("GDDY_PAT", given.godaddy_pat.as_ref()),
        ] {
            if let Some(value) = value {
                config.answer(ctx, key, value)?;
            }
        }
        if config.get("DOMAIN").is_empty() {
            config.check_saveable()?; // before the user answers anything
        } else {
            check_inbox(config.get("DEST_EMAIL"), config.get("DOMAIN"))?;
            config.settle(ctx, given.domain.as_ref().is_some_and(|domain| !domain.is_empty()))?;
        }
        // Collect what we're building early, so all prompts happen up front.
        require(ctx, &mut config, "DEST_EMAIL", "email address to receive forwarded mail (any provider)")?;
        require(ctx, &mut config, "ADDRESSES", "addresses to create, comma-separated (e.g. hello,contact,me)")?;
        // The domain that may be bought next is saved, and so is what later steps create (CF_ZONE_ID); find out
        // now that they cannot be, not after.
        config.check_saveable()?;
        if godaddy {
            // Opt-in registrar automation; the only path that can offer a domain purchase.
            godaddy::ensure_auth(ctx, &config)?;
            ctx.check()?;
            godaddy::pick_domain(ctx, &mut config)?;
        } else {
            // Default: an existing domain at any registrar; no gddy or GoDaddy login.
            require(ctx, &mut config, "DOMAIN", "domain you already own, at any registrar (e.g. example.com)")?;
        }
        let mut cf = Cf::new(&config)?;
        cf.set_cmail(cmail);
        ctx.check()?;
        // A token typed for this run is saved once Cloudflare says it is active, or once it sees the domain if it
        // would replace another one.
        let given = self.overrides.token.as_deref().is_some_and(|token| !token.is_empty());
        let waiting = ensure_token(ctx, &mut config, &mut cf, given)?;
        ctx.check()?;
        let (zone, nameservers) = zone_ensure(ctx, &mut config, &mut cf, waiting)?;
        config.set_zone_id(&zone)?;
        ctx.check()?;
        if godaddy {
            ctx.reached_nameservers(Nameservers::Update);
            godaddy::set_nameservers(ctx, &config, &nameservers)?;
        } else {
            ctx.reached_nameservers(Nameservers::Manual); // instructions only: cmail never changes delegation here
            manual_delegation(ctx, &config, &cf, &zone)?;
        }
        ctx.check()?;
        wait_active(ctx, &cf, &zone, &nameservers)?;
        ctx.check()?;
        email_enable(ctx, &cf, &zone)?;
        ctx.check()?;
        destination_ensure(ctx, &config, &cf, &zone)?;
        ctx.check()?;
        rules_ensure(ctx, &config, &cf, &zone)?;
        Ok(config)
    }

    /// Read-only setup plan: no authentication flows, writes, prompts, or browser calls.
    pub fn plan(&self, ctx: &Context<'_>) -> Result<Plan> {
        let config = &self.config;
        config.ready()?;
        self.warn_other_domain(ctx);
        let mut cf = Cf::new(config)?;
        cf.set_cmail(&self.cmail);
        let given = self.overrides.token.as_deref().is_some_and(|token| !token.is_empty());
        cf.set_token_name(Origin::of(config, given)?.token_name(config));
        let (domain, dest) = (config.get("DOMAIN").to_string(), config.get("DEST_EMAIL").to_string());
        let registrar = config.registrar().to_string();
        let mut actions: Vec<Check> = Vec::new();
        let mut act =
            |name: &str, state: &str, message: &str, next: &str| actions.push(check(name, state, message, next));
        act(
            "config",
            "planned",
            "Setup will save explicit settings and discovered resource IDs in private configuration.",
            "",
        );
        // Each read is recorded under the step that makes it in a real run, so that a failure names that step.
        ctx.step_silently("Cloudflare API token");
        let token = cf.get(ctx, "/user/tokens/verify")?;
        let Some(state) = token["result"]["status"].as_str() else { return die("Cloudflare token status missing") };
        if state != "active" {
            return die(Problem::new("Cloudflare token is not active").next("; ", "replace it locally before setup"));
        }
        act("cloudflare", "ready", "Cloudflare token active; read access is checked below.", "");
        // gddy can start OAuth even during reads when scopes are missing; only a
        // supplied PAT guarantees a read-only GoDaddy check.
        let mut current: Vec<String> = Vec::new();
        if registrar != "godaddy" {
            act(
                "registrar",
                "ready",
                "Manual registrar mode: no GoDaddy access or gddy needed; you update nameservers at your registrar.",
                "",
            );
        } else if !config.get("GDDY_PAT").is_empty() {
            ctx.step_silently("Dependencies");
            if find_tool(ctx, "gddy").is_none() {
                return die(Problem::new("gddy missing").next("; ", "install it before checking GoDaddy domain access"));
            }
            ctx.step_silently(&format!("GoDaddy: point {domain} nameservers at Cloudflare"));
            let env = config.get("GDDY_ENV").to_string();
            let (ok, out) =
                godaddy::gddy(ctx, config, &["domain", "get", &domain, "--env", &env, "--json"], Io::Capture);
            if ok {
                match godaddy::current_nameservers(&out) {
                    Some(list) => current = list,
                    None => {
                        return die(
                            Problem::new("GoDaddy returned invalid nameservers").next("; ", "check domain access")
                        )
                    }
                }
                act("godaddy", "ready", "GoDaddy domain ownership and nameservers readable.", "");
            } else {
                act(
                    "godaddy",
                    "blocked",
                    "GoDaddy domain ownership could not be verified.",
                    "Check the account, domain ownership, PAT, and connectivity; preview never purchases domains.",
                );
            }
        } else {
            act(
                "godaddy",
                "blocked",
                "GoDaddy delegation check requires an existing PAT for a guaranteed read-only preview.",
                "Set GDDY_PAT privately, or check current nameservers in the dashboard. Guided setup supports browser OAuth.",
            );
        }
        ctx.step_silently(&format!("Cloudflare zone: {domain}"));
        let listing = cf.get(ctx, &format!("/zones?name={domain}"))?;
        let named: Option<Vec<&Value>> = listing["result"]
            .as_array()
            .map(|zones| zones.iter().filter(|z| z["name"].as_str() == Some(&domain)).collect());
        let zone_id = match named.as_deref() {
            Some([]) => String::new(),
            Some([zone]) => zone["id"].as_str().unwrap_or("").to_string(),
            _ => return die("Cloudflare returned an invalid or ambiguous zone list"),
        };
        let (mut account, mut desired, mut zone_state, mut enabled, mut rules) =
            (String::new(), Vec::new(), String::new(), false, Vec::new());
        if !zone_id.is_empty() {
            let zone = cf.get(ctx, &format!("/zones/{zone_id}"))?;
            let z = &zone["result"];
            if z["name"].as_str() != Some(&domain)
                || !z["status"].is_string()
                || nonempty_str(&z["account"]["id"]).is_none()
            {
                return die("Cloudflare zone does not match DOMAIN or returned malformed data");
            }
            account = z["account"]["id"].as_str().unwrap().to_string();
            desired = match valid_nameservers(&zone) {
                Some(list) => normalize_nameservers(&list),
                None => return die("Cloudflare assigned nameservers missing"),
            };
            zone_state = z["status"].as_str().unwrap().to_string();
            act("zone", "ready", "Reuse the existing Cloudflare zone.", "");
            ctx.step_silently("Enable Cloudflare Email Routing");
            let routing = cf.get(ctx, &format!("/zones/{zone_id}/email/routing"))?;
            enabled = match routing["result"]["enabled"].as_bool() {
                Some(enabled) => enabled,
                None => return die("Cloudflare returned invalid Email Routing state"),
            };
            ctx.step_silently("Forwarding addresses");
            rules = cf.rules(ctx, &zone_id)?;
        } else {
            if !config.get("CF_ACCOUNT_ID").is_empty() {
                account = config.get("CF_ACCOUNT_ID").to_string();
            } else {
                let accounts = cf.get(ctx, "/accounts")?;
                let Some(list) = accounts["result"].as_array() else {
                    return die("Cloudflare returned invalid accounts");
                };
                if list.len() == 1 {
                    account = match nonempty_str(&list[0]["id"]) {
                        Some(id) => id.to_string(),
                        None => return die("Cloudflare account ID missing"),
                    };
                } else {
                    act(
                        "account",
                        "blocked",
                        "Select the intended Cloudflare account.",
                        "Set CF_ACCOUNT_ID from the dashboard; token resource access still applies.",
                    );
                }
            }
            let fresh = self.may_start && domains::is_fresh(&config.path);
            if fresh || config.token_key(TOKEN).is_some() {
                let message =
                    format!("{domain} was not found with {}. Setup asks before it creates a zone.", cf.token_name());
                act("zone", "planned", &message, &format!("Choose when setup asks: {ZONE_CHOICES}."));
            } else {
                act("zone", "planned", "Create a Cloudflare zone and fetch its assigned nameservers.", "");
            }
        }
        if registrar != "godaddy" {
            if zone_state == "active" {
                act("nameservers", "ready", "Zone active on Cloudflare; no registrar change needed.", "");
            } else if !zone_id.is_empty() {
                act(
                    "nameservers",
                    "manual",
                    &format!("Set these Cloudflare nameservers at your registrar: {}.", desired.join(", ")),
                    "Update nameservers at your registrar after copying web, MX, TXT, and other records into Cloudflare and turning off DNSSEC.",
                );
            } else {
                act(
                    "nameservers",
                    "manual",
                    "Setup creates the zone and prints the nameservers to set at your registrar.",
                    "Update nameservers at your registrar when setup prints them; copy existing DNS records and turn off DNSSEC first.",
                );
            }
        } else if !desired.is_empty() && current == desired {
            act("nameservers", "ready", "Delegation already matches Cloudflare; skip the update.", "");
        } else {
            act(
                "nameservers",
                "confirmation",
                "Review existing DNS records, then confirm the full nameserver replacement if needed.",
                "Migrate web, MX, TXT, DNSSEC, and other service records before changing delegation.",
            );
        }
        if zone_state == "active" {
            act("activation", "ready", "Zone currently active; setup rechecks activation after delegation.", "");
        } else {
            act("activation", "wait", "Wait for Cloudflare zone activation after delegation.", "");
        }
        if enabled {
            act("routing", "ready", "Email Routing enabled; skip activation.", "");
        } else {
            act("routing", "planned", "Enable Email Routing after reviewing existing mail DNS records.", "");
        }
        if is_on(&dest, &domain) {
            act(
                "destination",
                "blocked",
                &format!("{}.", own_inbox(&dest, &domain)),
                "Use an inbox on another domain that you can already open.",
            );
        } else if !account.is_empty() {
            ctx.step_silently(&format!("Destination address: {dest}"));
            let destinations = cf.addresses(ctx, &account, None)?;
            let found = destinations.iter().find(|d| d["email"].as_str() == Some(&dest));
            match found {
                Some(d) if nonempty_str(&d["verified"]).is_some() => {
                    act("destination", "ready", "Destination already verified.", "")
                }
                Some(_) => act(
                    "destination",
                    "manual",
                    "Reuse the pending destination; wait for its verification link.",
                    "Click the Cloudflare link in the receiving inbox.",
                ),
                None => act(
                    "destination",
                    "manual",
                    "Register the destination; wait for its verification link.",
                    "Click the Cloudflare link in the receiving inbox.",
                ),
            }
        } else {
            act(
                "destination",
                "blocked",
                "Destination registration cannot be inspected until the account is selected.",
                "Set CF_ACCOUNT_ID and rerun the preview.",
            );
        }
        for local in config.addresses() {
            let address = format!("{local}@{domain}");
            let matches = exact_matches(&rules, &address);
            if matches.is_empty() {
                act(&address, "planned", &format!("Create forwarding to {dest}."), "");
            } else if rule_is_ready(&matches, &address, &dest) {
                act(&address, "ready", "Existing enabled forwarding rule matches; skip creation.", "");
            } else {
                act(
                    &address,
                    "blocked",
                    "An existing disabled or conflicting rule requires attention.",
                    "Enable/correct the rule in Cloudflare; setup never overwrites conflicting rules.",
                );
            }
        }
        act("delivery", "manual", "Send from a different mailbox to verify receiving after setup.", "");
        Ok(Plan { domain, destination: dest, registrar, actions })
    }
}

/// Where a stopped run got to and what to do about it, for recovery guidance. Never holds failed
/// commands or values: they may contain credentials.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recovery {
    /// The step the run stopped at, or `startup`.
    pub step: String,
    /// What to do about it, starting `Next:`.
    pub next: String,
    /// What the run may have done to the domain's nameservers.
    pub dns: &'static str,
}

/// How to recover from a run that stopped where `trail` says. It can be read on another thread
/// while the run is interrupted.
pub fn recovery(trail: &Trail) -> Recovery {
    let step = trail.step();
    let next = if step.starts_with("Dependencies") {
        "Next: install the missing tool using your OS package manager; check network/sudo access and PATH.".to_string()
    } else if step.starts_with("Configuration") {
        "Next: set DOMAIN, DEST_EMAIL and ADDRESSES with cmail config set (a bare domain such as example.com; local parts only, e.g. hello,contact). Keep the config private.".into()
    } else if step.starts_with("GoDaddy authentication") {
        let env = std::env::var("GDDY_ENV").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "prod".into());
        format!("Next: run gddy auth login --env {env} and complete browser consent; replace an expired GDDY_PAT in your config if using a PAT.")
    } else if step.starts_with("Choose domain") {
        "Next: check the domain is in the correct GoDaddy account/environment. Check orders before retrying a purchase; set DOMAIN in your config once owned.".into()
    } else if step.starts_with("Cloudflare API token") {
        "Next: open https://dash.cloudflare.com/profile/api-tokens. Replace an invalid/expired CLOUDFLARE_API_TOKEN in your config; for network/service errors, fix connectivity before changing the token.".into()
    } else if step.starts_with("Cloudflare zone:") {
        "Next: check token Account Resources and Zone Resources at https://dash.cloudflare.com/profile/api-tokens. For account discovery problems, set CF_ACCOUNT_ID from the dashboard in your config; this does not grant permissions.".into()
    } else if step.starts_with("Registrar nameservers") {
        "Next: at your domain registrar, replace ALL nameservers with the Cloudflare-assigned ones (Cloudflare > domain > Overview). Copy needed DNS records into Cloudflare and turn off DNSSEC first.".into()
    } else if step.starts_with("GoDaddy: point") {
        "Next: open GoDaddy > domain > DNS > Nameservers and compare with Cloudflare > domain > Overview. If an update failed, verify its outcome before retrying.".into()
    } else if step.starts_with("Waiting for zone activation") {
        "Next: compare the nameservers at your domain registrar with those on Cloudflare Overview. Wait for propagation (up to 24–48 hours); an API/auth failure is not propagation.".into()
    } else if step.starts_with("Enable Cloudflare Email Routing") {
        "Next: open Cloudflare > domain > Email > Email Routing. Check token Zone Settings:Edit and DNS conflicts; do not remove existing mail-provider records blindly.".into()
    } else if step.starts_with("Destination address:") {
        "Next: check the destination Inbox/Spam and click Cloudflare's verification link. Resend missing/expired links from Email Routing > Destination addresses; token needs Account > Email Routing Addresses > Edit.".into()
    } else if step.starts_with("Forwarding addresses") {
        "Next: open Cloudflare > domain > Email > Email Routing > Routing rules. Check enabled rules point to DEST_EMAIL and token has Zone > Email Routing Rules > Edit. Earlier rules may already exist.".into()
    } else {
        "Next: check the error above, configuration file permissions and required tools.".into()
    };
    let dns = match trail.nameservers() {
        Nameservers::Update => "Nameserver step was reached; delegation may already have changed. No rollback was attempted.",
        Nameservers::Manual => "cmail never changes nameservers in manual registrar mode; only changes you made at your registrar apply. No rollback was attempted.",
        Nameservers::NotReached => "This run has not attempted a nameserver update. Earlier resources/configuration may have been saved.",
    };
    Recovery { step, next, dns }
}

/// How to get gddy found: on PATH, or in one of the run's tool directories when it has any.
fn gddy_install_hint(ctx: &Context<'_>) -> String {
    let install =
        "Install manually: https://developer.godaddy.com/en/docs/api-users/cli/set-up; check GitHub/network access, ";
    if ctx.tool_dirs.is_empty() {
        return format!("{install}add ~/.local/bin to PATH, then re-run ");
    }
    let dirs: Vec<String> = ctx.tool_dirs.iter().map(|dir| dir.display().to_string()).collect();
    format!("{install}put it in {} or on PATH, then re-run ", dirs.join(", "))
}

fn is_on(inbox: &str, domain: &str) -> bool {
    inbox.rsplit_once('@').is_some_and(|(_, of)| of.eq_ignore_ascii_case(domain))
}

/// Why an inbox on the domain itself is refused: Email Routing takes over the mail of the whole domain, so a rule
/// would forward to an address that has no mailbox.
fn own_inbox(inbox: &str, domain: &str) -> String {
    format!("{inbox} is on {domain}, whose mail is to be forwarded, so it cannot be the inbox that receives it")
}

pub(crate) fn check_inbox(inbox: &str, domain: &str) -> Result<()> {
    if !is_on(inbox, domain) {
        return Ok(());
    }
    config_error(
        Problem::new(own_inbox(inbox, domain))
            .next(" — ", "to use one on another domain that you can already open, ")
            .step(Step::Give(Input::Destination))
            .and(" and rerun ")
            .step(Step::Setup),
    )
}

fn require(ctx: &Context<'_>, config: &mut Config, key: &str, prompt: &str) -> Result<()> {
    if !config.get(key).is_empty() {
        return Ok(());
    }
    let domain = config.get("DOMAIN");
    let wrong = |value: &str| {
        let accepted = config::accepted(key).unwrap_or_default();
        let own = || (key == "DEST_EMAIL" && is_on(value, domain)).then(|| own_inbox(value, domain));
        (!config::field_valid(key, value)).then(|| format!("that is not valid: enter {accepted}")).or_else(own)
    };
    let Some(value) = ctx.prompts.ask_valid(prompt, &wrong) else {
        return die(Problem::new(format!("{key} input unavailable"))
            .next(" — ", "run ")
            .step(Step::AnswerSetup)
            .and(format!(", or set {key} in your private config first")));
    };
    if value.is_empty() {
        return die(Problem::new(format!("{key} is required"))
            .next(" — ", "enter a non-empty value when re-running ")
            .step(Step::Setup)
            .and(format!(", or set {key} in your private config first; do not share secret values")));
    }
    if !config::field_valid(key, &value) {
        return if key == "DOMAIN" {
            config_error("DOMAIN must be a domain name without a scheme or path")
        } else {
            config_error(format!("{key} has an invalid value"))
        };
    }
    match key {
        "DEST_EMAIL" => check_inbox(&value, domain)?,
        "DOMAIN" => check_inbox(config.get("DEST_EMAIL"), &value)?,
        _ => {}
    }
    config.answer(ctx, key, &value)
}

/// Where the Cloudflare token of a run comes from.
#[derive(Clone, Copy, PartialEq)]
enum Origin {
    /// The file: writing it back could undo one saved in the meantime.
    Saved,
    /// The environment, for this run.
    Exported,
    /// The user typed it for this run.
    Typed,
}

impl Origin {
    /// `given`: the token was typed for this run, so it is not in the file yet. Beside `domains.json` it counts
    /// as saved if the domain has the same one there.
    fn of(config: &Config, given: bool) -> Result<Origin> {
        if config.token_key(TOKEN).is_some() && saved_token(config)? == config.get(TOKEN) {
            return Ok(Origin::Saved);
        }
        Ok(match std::env::var_os(TOKEN) {
            _ if given => Origin::Typed,
            Some(_) => Origin::Exported,
            None => Origin::Saved,
        })
    }

    /// How errors name the token. A single file has only one.
    fn token_name(self, config: &Config) -> TokenName {
        match (config.token_key(TOKEN), self) {
            (None, _) => TokenName::Key(TOKEN.into()),
            (Some(key), Origin::Saved) => TokenName::Key(key),
            (Some(_), Origin::Exported) => TokenName::Exported,
            (Some(_), Origin::Typed) => TokenName::Unsaved,
        }
    }
}

/// The token that the files have for the domain now; empty when there is none.
fn saved_token(config: &Config) -> Result<String> {
    Ok(value_of(&config.reread()?.unwrap_or_default(), TOKEN).to_string())
}

/// Returns an active token that is not saved yet, because it would replace another one beside `domains.json`.
fn ensure_token(ctx: &Context<'_>, config: &mut Config, cf: &mut Cf, given: bool) -> Result<Option<String>> {
    ctx.step_of(3, SETUP_STEPS, "Cloudflare API token");
    let origin = Origin::of(config, given)?;
    cf.set_token_name(origin.token_name(config));
    let token = config.get(TOKEN).to_string();
    let (token, origin) = match active_token(ctx, config, cf, &token, || paste_token(ctx))? {
        Some(pasted) => (pasted, Origin::Typed),
        None => (token, origin),
    };
    let waiting = if config.token_key(TOKEN).is_some() {
        keep_token(ctx, config, cf, token, origin)?
    } else {
        if origin != Origin::Saved {
            config.set(TOKEN, &token)?;
        }
        ctx.done(&token_saved(config));
        None
    };
    ctx.note("Token is active; account/zone permissions are checked by the following steps.");
    Ok(waiting)
}

/// Check `token`, which `cf` has, and get another one from `paste` until Cloudflare says that it is active. Returns
/// the pasted one, if any; an empty `token` asks at once.
fn active_token(
    ctx: &Context<'_>,
    config: &Config,
    cf: &mut Cf,
    token: &str,
    paste: impl Fn() -> Result<String>,
) -> Result<Option<String>> {
    let mut pasted: Option<String> = None;
    loop {
        if !pasted.as_deref().unwrap_or(token).is_empty() {
            let response = cf.get(ctx, "/user/tokens/verify")?;
            let Some(state) = nonempty_str(&response["result"]["status"]) else {
                return die(Problem::new("Cloudflare returned no token status")
                    .next(" — ", "check https://www.cloudflarestatus.com/ before replacing credentials"));
            };
            if state == "active" {
                return Ok(pasted);
            }
            ctx.warn(format!("token is '{state}' — create an active replacement token"));
        }
        let token = paste()?;
        cf.set_token(&token);
        cf.set_token_name(Origin::Typed.token_name(config));
        pasted = Some(token);
    }
}

/// The permissions of the Cloudflare API token setup needs: scope, group and access, as the dashboard lists them.
pub const TOKEN_PERMISSIONS: [[&str; 3]; 4] = [
    ["Zone", "Zone", "Read (Edit if cmail adds the domain)"],
    ["Zone", "Zone Settings", "Edit"],
    ["Zone", "Email Routing Rules", "Edit"],
    ["Account", "Email Routing Addresses", "Edit"],
];

/// Explain how to create a token and ask for it.
fn ask_token(ctx: &Context<'_>) -> Option<String> {
    let permissions: String = TOKEN_PERMISSIONS
        .iter()
        .map(|[scope, group, access]| format!("       {scope:<7} | {group:<23} | {access}\n"))
        .collect();
    ctx.text(&format!(
        "Cloudflare has no self-service OAuth for scripts — a scoped API token is
needed once. Create it now ({}):

  1. \"Create token\" -> \"Custom token\" -> \"Get started\"
     Token name: any label you will recognise (e.g. cmail)
  2. Permissions (four rows):
{permissions}  3. {TOKEN_RESOURCES}
     {NEW_ZONE_RESOURCES}
  4. Create token, copy it, paste below (input hidden).

",
        link_note(ctx.prompts)
    ));
    ctx.prompts.open_link("https://dash.cloudflare.com/profile/api-tokens");
    ctx.prompts.ask("paste Cloudflare API token", true)
}

/// The token for step 3, which has no other one.
fn paste_token(ctx: &Context<'_>) -> Result<String> {
    let Some(pasted) = ask_token(ctx) else {
        return die(Problem::new("no token input")
            .next(" — ", "run ")
            .step(Step::AnswerSetup)
            .and(" or set CLOUDFLARE_API_TOKEN with ")
            .step(Step::Set("CLOUDFLARE_API_TOKEN")));
    };
    if pasted.is_empty() {
        return die(Problem::new("token required")
            .next(" — ", "create a custom API token at https://dash.cloudflare.com/profile/api-tokens and rerun ")
            .step(Step::Setup));
    }
    Ok(pasted)
}

/// Beside `domains.json`, save an active token if it is the first one there. One that would replace another is
/// returned instead: setup saves it once it sees the domain. An exported one is then only for this run.
fn keep_token(
    ctx: &Context<'_>,
    config: &mut Config,
    cf: &mut Cf,
    token: String,
    origin: Origin,
) -> Result<Option<String>> {
    if origin == Origin::Saved {
        ctx.done(&token_saved(config));
        return Ok(None);
    }
    let saved = saved_token(config)?;
    // An exported token becomes the shared one if there is none, but never a named one.
    let first = saved.is_empty() && (origin == Origin::Typed || config.token_key(TOKEN).as_deref() == Some(TOKEN));
    if first || saved == token {
        if let NewToken::Saved { key, .. } = config.save_token(TOKEN, &token, &TokenChoice::Ask)? {
            ctx.done(&token_saved(config));
            token_is_saved(ctx, cf, &token, key);
            return Ok(None);
        }
    }
    ctx.done("Cloudflare token verified");
    if origin == Origin::Exported {
        ctx.note(format!("This run uses the exported {TOKEN}. It is not saved: .env stays as it is."));
        return Ok(None);
    }
    ctx.note(format!(
        "The new token is not saved yet. Setup saves it once it can see {0} or you choose to add {0} to Cloudflare.",
        config.get("DOMAIN")
    ));
    Ok(Some(token))
}

/// Says that the token is saved, and where: a domain with its own file has it there, not in `.env`.
fn token_saved(config: &Config) -> String {
    match config.path.file_name().filter(|_| config::is_own_file(&config.path)) {
        Some(own) => format!("Cloudflare token verified and saved to domains/{}", own.to_string_lossy()),
        None => "Cloudflare token verified and saved to .env".into(),
    }
}

/// Name the token by its `key` in `.env` from now on, and say so if later commands will not use it.
fn token_is_saved(ctx: &Context<'_>, cf: &mut Cf, token: &str, key: String) {
    warn_if_exported(ctx, TOKEN, token, &key);
    cf.set_token_name(TokenName::Key(key));
}

/// Say so if later commands will not use the `token` saved under `key`, because another value, which can be
/// empty, is exported as `shared`.
pub(crate) fn warn_if_exported(ctx: &Context<'_>, shared: &str, token: &str, key: &str) {
    if std::env::var_os(shared).is_some_and(|exported| exported != *token) {
        ctx.warn(format!(
            "later commands use the exported {shared} instead of {key} in .env, until you unset the exported one"
        ));
    }
}

/// Save the token that [`ensure_token`] or a new answer left `waiting`, if any.
fn save_waiting(ctx: &Context<'_>, config: &mut Config, cf: &mut Cf, waiting: Option<String>) -> Result<()> {
    let Some(token) = waiting else { return Ok(()) };
    let key = save_new_token(ctx, config, TOKEN, &token, TokenChoice::Ask)?;
    ctx.done(&format!("Cloudflare token saved to .env as {key}"));
    token_is_saved(ctx, cf, &token, key);
    Ok(())
}

/// Save a new token for the domain beside `domains.json`, as [`Config::save_token`] does, and return its key in
/// `.env`. The user is asked before it replaces one that other commands use, unless `choice` is to keep that.
pub(crate) fn save_new_token(
    ctx: &Context<'_>,
    config: &mut Config,
    shared: &str,
    token: &str,
    mut choice: TokenChoice,
) -> Result<String> {
    let domain = config.get("DOMAIN").to_string();
    loop {
        match config.save_token(shared, token, &choice)? {
            NewToken::Saved { key, .. } => return Ok(key),
            // Asked again if another program changed what is in use while the question was open.
            NewToken::InUse { key, users } => {
                let names = shown(&users);
                let used = match users.len() {
                    1 => format!("1 domain uses it: {names}."),
                    count => {
                        format!("{count} domains use it: {names}. The new token needs access to each of them.")
                    }
                };
                let question = format!(
                    "replace {key} with the new token? {used} No keeps that token and saves the new one for {domain} only"
                );
                let replace = ctx.prompts.confirm(&question);
                ctx.check()?;
                // No answer means no too. That approves nothing: no other domain gets another token.
                choice = if replace { TokenChoice::Replace { key, users } } else { TokenChoice::Own };
            }
        }
    }
}

fn valid_nameservers(zone: &Value) -> Option<Vec<String>> {
    let list = zone["result"]["name_servers"].as_array()?;
    if list.len() < 2 || !list.iter().all(|n| nonempty_str(n).is_some()) {
        return None;
    }
    Some(list.iter().map(|n| n.as_str().unwrap().to_string()).collect())
}

/// `waiting` is what [`ensure_token`] returned.
fn zone_ensure(
    ctx: &Context<'_>,
    config: &mut Config,
    cf: &mut Cf,
    waiting: Option<String>,
) -> Result<(String, Vec<String>)> {
    let domain = config.get("DOMAIN").to_string();
    ctx.step_of(4, SETUP_STEPS, &format!("Cloudflare zone: {domain}"));
    let found = if config.token_key(TOKEN).is_some() {
        choose_zone(ctx, config, cf, &domain, waiting)?
    } else {
        let response = cf.get(ctx, &format!("/zones?name={domain}"))?;
        zone_list(&response)?.first().and_then(|zone| nonempty_str(&zone["id"])).map(str::to_string)
    };
    let zone_id = match found {
        Some(id) => {
            ctx.done("zone already exists");
            id
        }
        None => create_zone(ctx, config, cf, &domain)?,
    };
    let zone = cf.get(ctx, &format!("/zones/{zone_id}"))?;
    let Some(nameservers) = valid_nameservers(&zone) else {
        return die(no_nameservers());
    };
    ctx.done(&format!("zone {zone_id} — nameservers: {}", nameservers.join(" ")));
    Ok((zone_id, nameservers))
}

fn zone_list(response: &Value) -> Result<&Vec<Value>> {
    match response["result"].as_array() {
        Some(zones) => Ok(zones),
        None => die("Cloudflare returned an invalid zone list — no zone created or nameservers changed"),
    }
}

/// The zone of `domain`, or `None` once the user chose to create it. Not finding it can also mean that the token
/// cannot see it, so nothing is created without that answer.
fn choose_zone(
    ctx: &Context<'_>,
    config: &mut Config,
    cf: &mut Cf,
    domain: &str,
    mut waiting: Option<String>,
) -> Result<Option<String>> {
    let options = [
        format!("Add {domain} to Cloudflare"),
        format!("Check again, after giving the token access to {domain}"),
        format!("Use another token for {domain}"),
    ];
    loop {
        if let Some(zone) = visible_zone(ctx, cf, domain)? {
            save_waiting(ctx, config, cf, waiting)?;
            return Ok(Some(zone));
        }
        ctx.warn(format!(
            "{domain} was not found with {}. Either it is not on Cloudflare yet, or the token has no access to it. To give it access, edit the token at https://dash.cloudflare.com/profile/api-tokens: add a row for {domain} under Zone Resources and keep the others. The token itself stays the same",
            cf.token_name()
        ));
        match ctx.prompts.choose_one(&format!("what should setup do for {domain}?"), &options) {
            Some(0) => {
                save_waiting(ctx, config, cf, waiting)?; // first, so that a new zone never needs a lost token
                return Ok(None);
            }
            Some(1) => {}
            Some(2) => {
                let unsaved = waiting.is_some();
                let paste = || match ask_token(ctx) {
                    Some(token) if !token.is_empty() => Ok(token),
                    _ => unanswered(ctx, "no other token was given", unsaved),
                };
                if let Some(token) = active_token(ctx, config, cf, "", paste)? {
                    waiting = keep_token(ctx, config, cf, token, Origin::Typed)?;
                }
            }
            _ => return unanswered(ctx, "no choice was made", waiting.is_some()),
        }
    }
}

/// Stop at a question of [`choose_zone`] that got no answer. It never suggests to set the token, which could be the
/// one that other domains use. `unsaved`: whether a new token is lost.
fn unanswered<T>(ctx: &Context<'_>, what: &str, unsaved: bool) -> Result<T> {
    ctx.check()?;
    let lost = if unsaved { ", and the new token was not saved" } else { "" };
    die(Problem::new(format!("{what}, so nothing was created at Cloudflare{lost}"))
        .next(" — ", "run ")
        .step(Step::AnswerSetup)
        .and(format!(" and choose: {ZONE_CHOICES}")))
}

/// The ID of the zone named `domain` if the token can see it. A token that may not read zones cannot.
fn visible_zone(ctx: &Context<'_>, cf: &Cf, domain: &str) -> Result<Option<String>> {
    let path = format!("/zones?name={domain}");
    let response = match cf.call(ctx, "GET", &path, None, None)? {
        Ok(response) => response,
        Err(error) if error.status == 403 => {
            cf.explain(ctx, "GET", &path, &error);
            return Ok(None);
        }
        Err(error) => return cf.fail(ctx, "GET", &path, error),
    };
    let mut named = zone_list(&response)?.iter().filter(|zone| zone["name"].as_str() == Some(domain));
    Ok(named.find_map(|zone| nonempty_str(&zone["id"])).map(str::to_string))
}

/// Create the zone of `domain` in the one account that is configured or visible, and return its ID.
fn create_zone(ctx: &Context<'_>, config: &Config, cf: &Cf, domain: &str) -> Result<String> {
    let mut account = config.get("CF_ACCOUNT_ID").to_string();
    if account.is_empty() {
        let response = cf.get(ctx, "/accounts")?;
        let Some(accounts) = response["result"].as_array() else {
            return die("Cloudflare returned an invalid account list — no zone created or nameservers changed");
        };
        match accounts.len() {
            0 => {
                cf.account_recovery(ctx, domain);
                if config.token_key(TOKEN).is_some() {
                    ctx.warn(cf.no_accounts(domain));
                }
                return die("no Cloudflare account visible to token — no zone created or nameservers changed");
            }
            1 => {}
            _ => {
                ctx.warn("multiple Cloudflare accounts visible; refusing to choose one automatically");
                let listed: String = accounts
                    .iter()
                    .map(|a| format!("  {}: {}\n", a["name"].as_str().unwrap_or(""), a["id"].as_str().unwrap_or("")))
                    .collect();
                ctx.text(&listed);
                cf.account_recovery(ctx, domain);
                return die("set CF_ACCOUNT_ID to the intended account — no zone created or nameservers changed");
            }
        }
        account = match nonempty_str(&accounts[0]["id"]) {
            Some(id) => id.to_string(),
            None => return die("Cloudflare account has no valid ID — no zone created or nameservers changed"),
        };
    }
    if !config::field_valid("CF_ACCOUNT_ID", &account) {
        return die(
            "CF_ACCOUNT_ID must be the 32-character account ID from the Cloudflare dashboard, not the account name",
        );
    }
    ctx.info(&format!("creating zone {domain} in account {account}"));
    let created =
        cf.request(ctx, "POST", "/zones", Some(&json!({"name": domain, "account": {"id": account}})), None)?;
    match nonempty_str(&created["result"]["id"]) {
        Some(id) => Ok(id.to_string()),
        None => {
            die(Problem::new("Cloudflare did not confirm zone creation")
                .next(" — ", "check the dashboard before retrying"))
        }
    }
}

/// What a zone status means while setup waits for Cloudflare to activate the zone. The desktop app
/// reads statuses with the same rule when it rechecks pending domains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activation {
    /// `active`: the nameservers point at Cloudflare.
    Active,
    /// `pending` or `initializing`: the nameserver change has not been seen yet.
    Waiting,
    /// Any other status needs attention in the Cloudflare dashboard.
    Attention,
}

impl Activation {
    pub fn of(status: &str) -> Activation {
        match status {
            "active" => Activation::Active,
            "pending" | "initializing" => Activation::Waiting,
            _ => Activation::Attention,
        }
    }
}

fn zone_status(zone: &Value) -> Result<String> {
    match nonempty_str(&zone["result"]["status"]) {
        Some(status) => Ok(status.to_string()),
        None => die(Problem::new("Cloudflare returned no zone status")
            .next(" — ", "check the domain Overview in the dashboard")),
    }
}

fn no_nameservers() -> Problem {
    Problem::new("Cloudflare returned no valid nameservers")
        .next(" — ", "open the domain Overview in Cloudflare")
        .then("; no nameserver change applied")
}

/// Registrar-independent instructions; cmail never changes delegation here.
fn manual_delegation(ctx: &Context<'_>, config: &Config, cf: &Cf, zone_id: &str) -> Result<()> {
    let domain = config.get("DOMAIN");
    ctx.step_of(5, SETUP_STEPS, &format!("Registrar nameservers: {domain}"));
    let zone = cf.get(ctx, &format!("/zones/{zone_id}"))?;
    let status = zone_status(&zone)?;
    if status == "active" {
        ctx.done("zone already active on Cloudflare — no registrar changes needed");
        return Ok(());
    }
    let Some(nameservers) = valid_nameservers(&zone) else {
        return die(no_nameservers());
    };
    ctx.warn(format!(
        "zone is '{status}' — update the nameservers at your domain registrar yourself (cmail does not change them)"
    ));
    let listed: String = nameservers.iter().map(|n| format!("  {n}\n")).collect();
    let (wait, cmail) = (ctx.wait_timeout, cf.cmail());
    // Printed even with --quiet: the user must act on these instructions.
    ctx.text(&format!(
        "
Cloudflare assigned these nameservers to {domain}:
{listed}
Before switching (services still using the old DNS host stop resolving otherwise):
  1. Copy every DNS record you still need (website A/AAAA/CNAME, MX, TXT such as
     SPF/DKIM/verification, and any others) into Cloudflare > {domain} > DNS.
  2. Turn off DNSSEC at your registrar (remove DS records) before switching;
     re-enable it from Cloudflare after the zone is active.
Then:
  3. Log in to your domain registrar, open the nameserver settings for {domain},
     and replace ALL nameservers with exactly the ones listed above.
  4. Save. cmail now checks Cloudflare activation for up to {wait}s.
     Propagation can take 24–48 hours; if the wait ends first, rerun {cmail} setup.
"
    ));
    Ok(())
}

fn remaining(deadline: Instant) -> u64 {
    deadline.saturating_duration_since(Instant::now()).as_secs_f64().ceil() as u64
}

/// Step 6: check the zone until Cloudflare activates it, for up to `wait_timeout`.
/// Public only for the unit tests in src/commands/setup.rs; programs call [`Setup::run_in`].
#[doc(hidden)]
pub fn wait_active(ctx: &Context<'_>, cf: &Cf, zone_id: &str, nameservers: &[String]) -> Result<()> {
    ctx.step_of(6, SETUP_STEPS, "Waiting for zone activation (nameserver propagation)");
    let limit = ctx.wait_timeout;
    let started = Instant::now();
    let deadline = started + Duration::from_secs(limit);
    let mut status = String::new();
    for _ in 0..limit.div_ceil(20) {
        let left = remaining(deadline);
        if left == 0 {
            break;
        }
        let zone = cf.request(ctx, "GET", &format!("/zones/{zone_id}"), None, Some(left))?;
        status = zone_status(&zone)?;
        match Activation::of(&status) {
            Activation::Active => {
                ctx.done("zone active");
                return Ok(());
            }
            Activation::Waiting => {}
            Activation::Attention => {
                return die(Problem::new(format!("zone status '{status}' needs attention"))
                    .next(" — ", "open the domain Overview in Cloudflare before retrying"))
            }
        }
        let left = remaining(deadline);
        if left == 0 {
            break;
        }
        let delay = left.min(20);
        ctx.waiting(&format!("status: {status} — retrying in {delay}s"));
        ctx.wait("activation", started, &status, delay)?;
    }
    let shown = if nameservers.is_empty() { "see dashboard".to_string() } else { nameservers.join(" ") };
    let compare = format!(
        "compare the nameservers at your domain registrar with Cloudflare Overview nameservers ({shown}). Propagation can take 24–48 hours; rerun "
    );
    die(Problem::new(format!("zone still '{status}' after {limit}s"))
        .next(" — ", compare)
        .step(Step::Setup)
        .and(" once Cloudflare shows Active")
        .then(". Any nameserver change already made stays in place; no rollback was attempted"))
}

fn email_enable(ctx: &Context<'_>, cf: &Cf, zone_id: &str) -> Result<()> {
    ctx.step_of(7, SETUP_STEPS, "Enable Cloudflare Email Routing");
    let routing = cf.get(ctx, &format!("/zones/{zone_id}/email/routing"))?;
    let Some(enabled) = routing["result"]["enabled"].as_bool() else {
        return die("Cloudflare Email Routing settings missing a valid enabled state — no change applied");
    };
    if enabled {
        ctx.done("email routing already enabled");
        return Ok(());
    }
    // https://developers.cloudflare.com/api/resources/email_routing/subresources/dns/methods/create/
    let response = cf.request(ctx, "POST", &format!("/zones/{zone_id}/email/routing/dns"), Some(&json!({})), None)?;
    if response["result"]["enabled"] != true {
        return die(Problem::new("Cloudflare did not confirm Email Routing is enabled")
            .next(" — ", "check the zone in the dashboard"));
    }
    ctx.done("email routing enabled (Cloudflare routing DNS records added and locked)");
    Ok(())
}

/// Step 8: register the destination if needed and wait for the user to click Cloudflare's link.
/// Public only for the unit tests in src/commands/setup.rs; programs call [`Setup::run_in`].
#[doc(hidden)]
pub fn destination_ensure(ctx: &Context<'_>, config: &Config, cf: &Cf, zone_id: &str) -> Result<()> {
    let dest = config.get("DEST_EMAIL");
    let domain = config.get("DOMAIN");
    ctx.step_of(8, SETUP_STEPS, &format!("Destination address: {dest}"));
    let account = cf.account_for_zone(ctx, zone_id, "no destination change applied")?;
    let find = |list: &[Value]| list.iter().find(|d| d["email"].as_str() == Some(dest)).cloned();
    let destination = match find(&cf.addresses(ctx, &account, None)?) {
        Some(found) => {
            if found["verified"].is_null() {
                ctx.warn(format!(
                    "{dest} already registered but unverified — click the existing Cloudflare verification email"
                ));
            }
            found
        }
        None => {
            let response = cf.register_destination(ctx, &account, dest)?;
            let r = &response["result"];
            if r["email"].as_str() != Some(dest) || !(r["verified"].is_null() || nonempty_str(&r["verified"]).is_some())
            {
                return die("Cloudflare did not confirm destination registration");
            }
            ctx.warn(format!("verification email sent to {dest} — click the Cloudflare link"));
            r.clone()
        }
    };
    let mut verified = nonempty_str(&destination["verified"]).is_some();
    if !verified {
        ctx.note(format!("Sign into the {dest} mailbox and check Inbox and Spam for Cloudflare's verification link."));
        ctx.note(format!(
            "Missing or expired link? Open Cloudflare > {domain} > Email > Email Routing > Destination addresses and resend verification."
        ));
        if dest.ends_with("@gmail.com") || dest.ends_with("@googlemail.com") {
            ctx.prompts.open_link("https://mail.google.com/");
        }
        let limit = ctx.wait_timeout;
        let started = Instant::now();
        let deadline = started + Duration::from_secs(limit);
        for _ in 0..limit.div_ceil(15) {
            let left = remaining(deadline);
            if left == 0 {
                break;
            }
            ctx.wait("verification", started, "unverified", left.min(15))?;
            let left = remaining(deadline);
            if left == 0 {
                break;
            }
            verified =
                find(&cf.addresses(ctx, &account, Some(left))?).is_some_and(|d| nonempty_str(&d["verified"]).is_some());
            if verified {
                break;
            }
            ctx.waiting("still unverified — waiting (click the email link)…");
        }
        if !verified {
            return die(Problem::new(format!("{dest} not verified after {limit}s"))
                .next(" — ", "check Inbox/Spam in the correct mailbox, resend an expired/missing link from Cloudflare Email Routing > Destination addresses, then rerun ")
                .step(Step::Setup)
                .and(" after clicking it; to use another inbox, ")
                .step(Step::Give(Input::Destination))
                .and(" and rerun ")
                .step(Step::Setup)
                .then(". The pending destination is kept"));
        }
    }
    ctx.done(&format!("{dest} verified"));
    Ok(())
}

/// Rules whose matchers include exactly `address` (setup compares case-sensitively).
fn exact_matches<'a>(rules: &'a [Value], address: &str) -> Vec<&'a Value> {
    rules
        .iter()
        .filter(|r| r["matchers"].as_array().is_some_and(|ms| ms.iter().any(|m| m["value"].as_str() == Some(address))))
        .collect()
}

fn rule_is_ready(matches: &[&Value], address: &str, dest: &str) -> bool {
    matches!(matches, [r] if r["enabled"] == true
        && r["matchers"] == json!([{"type": "literal", "field": "to", "value": address}])
        && r["actions"] == json!([{"type": "forward", "value": [dest]}]))
}

fn rules_ensure(ctx: &Context<'_>, config: &Config, cf: &Cf, zone_id: &str) -> Result<()> {
    let (domain, dest) = (config.get("DOMAIN"), config.get("DEST_EMAIL"));
    ctx.step_of(9, SETUP_STEPS, &format!("Forwarding addresses ({} -> {dest})", config.get("ADDRESSES")));
    let mut rules = cf.rules(ctx, zone_id)?;
    let mut priority = 0;
    for local in config.addresses() {
        let address = format!("{local}@{domain}");
        let matches = exact_matches(&rules, &address);
        if !matches.is_empty() {
            if !rule_is_ready(&matches, &address, dest) {
                let correct = format!(
                    "open Cloudflare > {domain} > Email > Email Routing > Routing rules and enable/correct it to forward to {dest}, then rerun "
                );
                return die(Problem::new(format!(
                    "{address} has an existing disabled, conflicting, or different forwarding rule"
                ))
                .next(" — ", correct)
                .step(Step::Setup)
                .then(". Existing rules were not overwritten"));
            }
            ctx.done(&format!("{address} already exists"));
            continue;
        }
        ctx.check()?;
        let payload = json!({
            "name": format!("fwd {address}"), "enabled": true, "priority": priority,
            "matchers": [{"type": "literal", "field": "to", "value": address}],
            "actions": [{"type": "forward", "value": [dest]}],
        });
        cf.request(ctx, "POST", &format!("/zones/{zone_id}/email/routing/rules"), Some(&payload), None)?;
        rules.push(payload);
        ctx.done(&format!("{address} -> {dest}"));
        priority += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Activation;

    #[test]
    fn a_zone_is_active_waiting_or_needs_attention() {
        for (status, meant) in [
            ("active", Activation::Active),
            ("pending", Activation::Waiting),
            ("initializing", Activation::Waiting),
            ("moved", Activation::Attention),
            ("", Activation::Attention),
        ] {
            assert_eq!(Activation::of(status), meant, "{status}");
        }
    }
}
