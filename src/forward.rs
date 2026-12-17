//! `cmail forward ADDRESS`: change where one address forwards, to a typed inbox
//! (`--destination`) or to one saved for it earlier (`--save`).
//!
//! `Forward::load` reads the configuration, then `Forward::run` does the work, so a program can
//! refuse in between (the command line does, without a terminal).

use crate::cloudflare::{destination, destination_state, nonempty_str, rules_for, Cf};
use crate::config::{self, Config, Overrides};
use crate::error::{config_error, die, usage, Error, Result};
use crate::prompt::{Progress, Prompts};
use serde_json::{json, Value};
use std::path::PathBuf;

/// What to do with the address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Forward it to this inbox.
    Destination(String),
    /// Save this inbox and the current one; no rule changes.
    Save(String),
    /// Forward it to another saved inbox.
    Switch,
}

#[derive(Clone, Debug)]
pub struct Request {
    /// A local part (`hello`) or a full address.
    pub address: String,
    /// The domain, when it is not the configured one.
    pub domain: Option<String>,
    pub action: Action,
    /// How messages name the program: `cmail`, or `cmail --config FILE`.
    pub cmail: String,
}

/// A request with its configuration loaded and checked; nothing has been sent yet.
pub struct Forward {
    request: Request,
    config: Config,
    domain: String,
}

enum RuleState<'a> {
    Missing,
    Unsupported,
    Editable { rule: &'a Value, current: String, enabled: bool },
}

/// Only one literal "to" rule with a single forward to one destination is edited.
fn editable<'a>(rules: &'a [Value], address: &str) -> RuleState<'a> {
    let matches = rules_for(rules, address);
    match matches.as_slice() {
        [] => RuleState::Missing,
        [rule] => {
            let matchers = rule["matchers"].as_array().map(Vec::as_slice).unwrap_or_default();
            let actions = rule["actions"].as_array().map(Vec::as_slice).unwrap_or_default();
            let literal = matches!(matchers, [m] if m["type"] == "literal" && m["field"] == "to");
            let target = match actions {
                [a] if a["type"] == "forward" => match a["value"].as_array().map(Vec::as_slice) {
                    Some([dest]) => nonempty_str(dest).map(str::to_string),
                    _ => None,
                },
                _ => None,
            };
            let source = rule.get("source").and_then(Value::as_str).unwrap_or("api");
            match target {
                Some(current) if literal && source == "api" => {
                    RuleState::Editable { rule, current, enabled: rule["enabled"] == true }
                }
                _ => RuleState::Unsupported,
            }
        }
        _ => RuleState::Unsupported,
    }
}

/// `value` as one shell word.
pub fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// What every part of one run needs: who to tell, and the command to rerun.
struct Run<'a> {
    prompts: &'a dyn Prompts,
    cmail: &'a str,
    address: &'a str,
    domain: Option<&'a str>,
}

impl Run<'_> {
    fn warn(&self, message: &str) {
        self.prompts.progress(Progress::Warn(message));
    }

    fn note(&self, message: &str) {
        self.prompts.progress(Progress::Note(message));
    }

    fn done(&self, message: &str) {
        self.prompts.progress(Progress::Done(message));
    }

    fn text(&self, text: &str) {
        self.prompts.progress(Progress::Text(text));
    }

    fn result(&self, text: &str) {
        self.prompts.progress(Progress::Result(text));
    }

    fn forward(&self, option: &str) -> String {
        let on_domain = self.domain.map(|d| format!(" --domain {d}")).unwrap_or_default();
        format!("{} forward {}{option}{on_domain}", self.cmail, self.address)
    }

    /// The `--destination` command, quoted for the shell. A leading `-` needs the `=` form.
    fn destination(&self, inbox: &str) -> String {
        let separator = if inbox.starts_with('-') { '=' } else { ' ' };
        self.forward(&format!(" --destination{separator}{}", quoted(inbox)))
    }
}

fn current_target(address: &str, old: &str, enabled: bool, unchanged: bool) -> String {
    if !enabled {
        return format!("the disabled rule for {address} still points to {old}");
    }
    let status = if unchanged { " is unchanged and" } else { "" };
    format!("{address}{status} still forwards to {old}")
}

/// What the user must do before `--save` can take effect, if anything.
fn save_blocked(config: &Config, cmail: &str) -> Option<String> {
    if std::env::var_os("SAVED_INBOXES").is_some() {
        return Some("unset SAVED_INBOXES in the environment (it overrides the configuration file)".into());
    }
    if std::fs::symlink_metadata(&config.path).is_err() {
        return Some(format!("create the configuration file {} with {cmail} config init", config.path.display()));
    }
    None
}

fn save_steps(config: &Config, run: &Run<'_>, inbox: &str) -> String {
    let command = run.forward(&format!(" --save {inbox}"));
    match save_blocked(config, run.cmail) {
        Some(step) => format!("{step}, then run: {command}"),
        None => format!("run: {command}"),
    }
}

/// How to return to an inbox the configuration cannot hold.
fn unsavable(inbox: &str, run: &Run<'_>) -> String {
    format!("{inbox} cannot be saved. To return to it, run: {}", run.destination(inbox))
}

/// `--save`: keep `inbox` for this address, and `old` too, so switching back never
/// needs typing. Built from the file, not the merged settings, so other entries survive.
fn save(
    config: &mut Config,
    destinations: &[Value],
    old: &str,
    enabled: bool,
    inbox: &str,
    run: &Run<'_>,
) -> Result<()> {
    let address = run.address;
    let file = config::read_file(&config.path)?;
    let value = file.iter().find(|(k, _)| k == "SAVED_INBOXES").map(|(_, v)| v.as_str()).unwrap_or_default();
    let Some(mut entries) = config::parse_saved(value) else {
        return config_error("SAVED_INBOXES has an invalid value");
    };
    let index = match entries.iter().position(|(a, _)| a.eq_ignore_ascii_case(address)) {
        Some(index) => index,
        None => {
            entries.push((String::new(), Vec::new()));
            entries.len() - 1
        }
    };
    let (key, inboxes) = &mut entries[index];
    let old_savable = config::field_valid("DEST_EMAIL", old);
    let original_len = inboxes.len();
    if old_savable && !config::contains_email(inboxes, old) {
        inboxes.push(old.to_string());
    }
    if !config::contains_email(inboxes, inbox) {
        inboxes.push(inbox.to_string());
    }
    if inboxes.len() == original_len {
        run.result(&format!("{inbox} is already saved for {address}; nothing changed."));
        if !old_savable {
            run.warn(&unsavable(old, run));
        }
        return Ok(());
    }
    *key = address.to_ascii_lowercase();
    let inboxes = inboxes.clone();
    if config.set("SAVED_INBOXES", &config::format_saved(&entries)).is_err() {
        return die(format!(
            "could not save the inbox in {} — check file permissions and disk space; nothing was changed",
            config.path.display()
        ));
    }
    let label = if enabled { "active" } else { "configured, rule disabled" };
    let list: Vec<String> = inboxes
        .iter()
        .map(|i| if i.eq_ignore_ascii_case(old) { format!("{i} ({label})") } else { i.clone() })
        .collect();
    run.result(&format!("Saved inboxes for {address}: {}", list.join(", ")));
    if !old_savable {
        run.warn(&unsavable(old, run));
    }
    if inboxes.iter().all(|i| i.eq_ignore_ascii_case(old)) {
        run.result(&format!("Save another inbox to switch to: {}", run.forward(" --save EMAIL")));
        return Ok(());
    }
    if !inbox.eq_ignore_ascii_case(old) {
        run.result(&match destination_state(destinations, inbox) {
            "verified" => format!("{inbox} is verified."),
            state if !enabled => {
                format!("{inbox} is {state} in Cloudflare. Switching to it explains how to verify it.")
            }
            state => format!(
                "{inbox} is {state} in Cloudflare. Switching to it explains how to verify it; until then mail keeps going to {old}."
            ),
        });
    }
    run.result(&format!("Switch with: {}", run.forward("")));
    Ok(())
}

/// Show the saved inboxes and return the one to switch to: the only other one, or a
/// choice by number. The list is part of the prompt, so it prints with --quiet too.
fn choose(config: &Config, destinations: &[Value], old: &str, enabled: bool, run: &Run<'_>) -> Result<String> {
    let address = run.address;
    let saved = config.saved_inboxes(address);
    let others: Vec<&String> = saved.iter().filter(|i| !i.eq_ignore_ascii_case(old)).collect();
    if others.is_empty() {
        let target = if enabled {
            format!("{address} forwards to {old}")
        } else {
            format!("The disabled rule for {address} points to {old}")
        };
        return usage(format!(
            "{target} and has no other saved inbox. To save one, {}",
            save_steps(config, run, "EMAIL")
        ));
    }
    let unsaved = if config::contains_email(&saved, old) { "" } else { ", not saved" };
    let label = if enabled { "active" } else { "configured, rule disabled" };
    run.text(&format!(
        "Saved inboxes for {address}:\n  *  {old} ({}), {label}{unsaved}\n",
        destination_state(destinations, old)
    ));
    let options: Vec<String> =
        others.iter().map(|inbox| format!("{inbox} ({})", destination_state(destinations, inbox))).collect();
    if let ([only], [option]) = (others.as_slice(), options.as_slice()) {
        run.text(&format!("     {option}\n"));
        return Ok(only.to_string());
    }
    let chosen = run.prompts.choose(&format!("Which inbox should {address} forward to?"), &options);
    match chosen.and_then(|index| others.get(index)) {
        Some(inbox) => Ok(inbox.to_string()),
        None => die(format!(
            "no saved inbox chosen — nothing was changed; {}",
            current_target(address, old, enabled, false)
        )),
    }
}

impl Forward {
    pub fn load(path: PathBuf, request: Request) -> Result<Forward> {
        let overrides = Overrides { domain: request.domain.clone(), ..Overrides::default() };
        let config = Config::load(path, &overrides)?;
        let domain = config.get("DOMAIN").to_string();
        if domain.is_empty() || config.get("CLOUDFLARE_API_TOKEN").is_empty() {
            return config_error(format!(
                "a domain (DOMAIN or --domain) and CLOUDFLARE_API_TOKEN are required; run {} setup first",
                request.cmail
            ));
        }
        Ok(Forward { request, config, domain })
    }

    pub fn run(self, prompts: &dyn Prompts) -> Result<()> {
        forward(self, prompts)
    }
}

fn forward(loaded: Forward, prompts: &dyn Prompts) -> Result<()> {
    let Forward { request, mut config, domain } = loaded;
    let Request { address: wanted, domain: other_domain, action, cmail } = request;
    let mut local = wanted.clone();
    if let Some((left, right)) = wanted.split_once('@') {
        if right.to_ascii_lowercase() != domain {
            return usage(format!("{wanted} is not on {domain}; pass --domain for another domain"));
        }
        local = left.to_string();
    }
    if !config::local_valid(&local) {
        return usage(format!("ADDRESS must be a local part such as hello, or hello@{domain}"));
    }
    let address = format!("{local}@{domain}");
    let switched = !matches!(action, Action::Destination(_));
    let run = Run { prompts, cmail: &cmail, address: &address, domain: other_domain.as_ref().map(|_| domain.as_str()) };
    match &action {
        // Looser than --save: an inbox the configuration cannot hold still works here.
        Action::Destination(new) if !config::email_shaped(new) => {
            return usage("--destination must be an email address such as you@example.net");
        }
        Action::Save(inbox) => {
            if !config::field_valid("DEST_EMAIL", inbox) {
                return usage("--save must be an email address such as you@example.net");
            }
            if let Some(step) = save_blocked(&config, &cmail) {
                return config_error(format!("to save an inbox, {step}"));
            }
        }
        _ => {}
    }

    let mut cf = Cf::new(&config)?;
    cf.set_cmail(&cmail);
    let zone_id = cf.zone_id_for_domain(&config)?;
    let zone = cf.get(&format!("/zones/{zone_id}"))?;
    let account = match (&zone["result"]["name"].as_str(), nonempty_str(&zone["result"]["account"]["id"])) {
        (Some(name), Some(account)) if *name == domain => account.to_string(),
        _ => {
            return die(format!(
                "zone {zone_id} is not {domain} or returned malformed data — nothing was changed; check CF_ZONE_ID in {cmail} config and the Cloudflare dashboard"
            ))
        }
    };
    let rules = cf.rules(&zone_id)?;
    let (rule, old, enabled) = match editable(&rules, &address) {
        RuleState::Missing => {
            return die(format!(
                "{address} has no forwarding rule on {domain} — nothing was changed. Create it first: add {local} to ADDRESSES and run {cmail} setup"
            ))
        }
        RuleState::Unsupported => {
            return die(format!(
                "{address} has more than one rule, a custom matcher, a Worker-managed rule or an action other than one forward, so cmail will not edit it. Change it in Cloudflare > {domain} > Email > Email Routing > Routing rules. Existing rules were not changed"
            ))
        }
        RuleState::Editable { rule, current, enabled } => (rule.clone(), current, enabled),
    };
    let warn_disabled = || {
        run.warn(&format!(
            "the rule for {address} is disabled and stays disabled; enable it in Cloudflare > {domain} > Email > Email Routing > Routing rules"
        ));
    };
    if matches!(&action, Action::Destination(new) if old.eq_ignore_ascii_case(new)) {
        run.result(&format!("{address} already forwards to {old}; nothing changed."));
        return Ok(());
    }

    let destinations = cf.addresses(&account, None)?;
    if switched && !enabled {
        warn_disabled();
    }
    let (new, rerun) = match &action {
        Action::Save(inbox) => return save(&mut config, &destinations, &old, enabled, inbox, &run),
        Action::Destination(new) => (new.clone(), run.destination(new)),
        Action::Switch => (choose(&config, &destinations, &old, enabled, &run)?, run.forward("")),
    };
    let still = current_target(&address, &old, enabled || !switched, false);
    let unchanged = current_target(&address, &old, enabled || !switched, true);
    let Some(dest) = destination(&destinations, &new) else {
        run.warn(&format!(
            "{new} is not a Cloudflare destination address yet; Cloudflare forwards only to verified destinations"
        ));
        if !prompts.confirm(&format!("Register {new} and send Cloudflare's verification email to it?")) {
            return die(format!("nothing was changed; {still}"));
        }
        let response = cf.register_destination(&account, &new)?;
        if response["result"]["email"].as_str().map(str::to_ascii_lowercase) != Some(new.to_ascii_lowercase()) {
            return die(format!(
                "Cloudflare did not confirm registering {new} — check Email Routing > Destination addresses before retrying"
            ));
        }
        run.warn(&format!(
            "{new} registered — click the Cloudflare verification link in {new}'s inbox (check Spam), then rerun: {rerun}. {unchanged}"
        ));
        return Err(Error::Exit(1));
    };
    if dest["verified"].is_null() {
        return die(format!(
            "{new} is registered but not verified yet — click the Cloudflare verification link in {new}'s inbox (check Spam; resend it from Cloudflare > {domain} > Email > Email Routing > Destination addresses), then rerun: {rerun}. {unchanged}"
        ));
    }
    let new = dest["email"].as_str().unwrap_or(&new).to_string(); // Cloudflare's spelling

    if !switched && !enabled {
        warn_disabled();
    }
    run.text(&format!("{address}: {old} -> {new}\n"));
    let question = if switched && !enabled {
        format!("Change the destination of the disabled rule for {address}?")
    } else {
        format!("Change where {address} forwards?")
    };
    if !prompts.confirm(&question) {
        return die(format!("cancelled — nothing was changed; {still}"));
    }
    cf.update_rule_forward(&zone_id, &rule, &new)?;
    sync_config(&mut config, &rules, &rule, &new, switched, &run);
    if switched && !enabled {
        run.result(&format!("The disabled rule for {address} now points to {new} (was {old}); it remains disabled."));
    } else {
        run.result(&format!("{address} now forwards to {new} (was {old})"));
        run.result(&format!(
            "Test it: from a DIFFERENT mailbox (not {new}), send to {address} and check delivery (including Spam)."
        ));
    }
    if switched && !config::contains_email(&config.saved_inboxes(&address), &old) {
        run.warn(&if config::field_valid("DEST_EMAIL", &old) {
            let steps = save_steps(&config, &run, &old);
            format!("{old} is not saved for {address}. To switch back without typing it again, {steps}")
        } else {
            unsavable(&old, &run)
        });
    }
    Ok(())
}

/// Keep DEST_EMAIL only while it is the one inbox every configured address uses.
/// A switch repeats often, so it gets one short line instead of the full warning.
fn sync_config(config: &mut Config, before: &[Value], changed: &Value, dest: &str, switched: bool, run: &Run<'_>) {
    let (address, cmail) = (run.address, run.cmail);
    if std::fs::symlink_metadata(&config.path).is_err() {
        return;
    }
    let Ok(saved) = config::read_file(&config.path) else {
        run.warn("could not reread the configuration; DEST_EMAIL was not updated");
        return;
    };
    let field = |key: &str| saved.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()).unwrap_or_default();
    let (file_domain, file_addresses, file_dest) =
        (field("DOMAIN").to_ascii_lowercase(), field("ADDRESSES"), field("DEST_EMAIL"));
    let domain = config.get("DOMAIN").to_string();
    if file_domain != domain || file_addresses.is_empty() {
        run.note(&format!("configuration not changed: {domain} is not the configured domain with ADDRESSES"));
        return;
    }
    let id = |r: &Value| r.get("id").filter(|v| !v.is_null()).or_else(|| r.get("tag")).cloned();
    let rules: Vec<Value> = before
        .iter()
        .map(|r| {
            let mut r = r.clone();
            if id(&r) == id(changed) {
                r["actions"] = json!([{"type": "forward", "value": [dest]}]);
            }
            r
        })
        .collect();
    let configured: Vec<String> =
        config::address_list(&file_addresses).iter().map(|a| format!("{a}@{domain}").to_ascii_lowercase()).collect();
    if !configured.contains(&address.to_ascii_lowercase()) {
        run.note(&format!("configuration not changed: {address} is not in ADDRESSES"));
        return;
    }
    let pending: Vec<&String> = configured
        .iter()
        .filter(|a| {
            let matches = rules_for(&rules, a);
            let fine = matches!(matches.as_slice(), [r] if {
                let actions = r["actions"].as_array().map(Vec::as_slice).unwrap_or_default();
                matches!(actions, [x] if x["type"] == "forward" && x["value"].as_array().is_some_and(|v| {
                    v.len() == 1 && v[0].as_str().is_some_and(|e| e.eq_ignore_ascii_case(dest))
                }))
            });
            !fine
        })
        .collect();
    let shown = if file_dest.is_empty() { "unset" } else { &file_dest };
    if !pending.is_empty() {
        let list = pending.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ");
        if switched {
            run.note(&format!(
                "DEST_EMAIL stays {shown}; {cmail} setup stops until every configured address forwards to one inbox"
            ));
            return;
        }
        run.warn(&format!(
            "DEST_EMAIL in the configuration stays {shown} because these configured addresses forward elsewhere: {list}. {cmail} setup checks every address against DEST_EMAIL, so it will report them as conflicting until all addresses forward to one inbox (use {cmail} forward for each)"
        ));
    } else if !config::field_valid("DEST_EMAIL", dest) {
        run.warn(&format!(
            "the configuration cannot hold {dest}, so DEST_EMAIL stays {shown}. {cmail} setup needs every configured address to forward to DEST_EMAIL, so it will stop until they forward to an inbox the configuration can hold"
        ));
    } else if !file_dest.eq_ignore_ascii_case(dest) {
        config.put("DOMAIN", &file_domain);
        match config.set("DEST_EMAIL", dest) {
            Ok(()) if switched && changed["enabled"] != true => {
                run.done(&format!("saved DEST_EMAIL={dest}: the rule for {address} remains disabled"))
            }
            Ok(()) => run.done(&format!("saved DEST_EMAIL={dest}: every configured address now forwards there")),
            Err(_) => {
                run.warn(&format!("could not save DEST_EMAIL={dest}; set it with {cmail} config set DEST_EMAIL {dest}"))
            }
        }
    }
}
