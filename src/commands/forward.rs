//! `cmail forward ADDRESS`: change where one address forwards, to a typed inbox
//! (`--destination`) or to one saved for it earlier (`--save`).

use crate::cli::ForwardArgs;
use crate::cloudflare::{destination, destination_state, nonempty_str, rules_for, Cf};
use crate::config::{self, Config, Overrides};
use crate::error::{config_error, die, usage, Error, Result};
use crate::{output, term, ui};
use serde_json::{json, Value};
use std::path::PathBuf;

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

fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

struct Hints<'a> {
    cmail: String,
    address: &'a str,
    domain: Option<&'a str>,
}

impl Hints<'_> {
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

fn save_steps(config: &Config, hints: &Hints<'_>, inbox: &str) -> String {
    let command = hints.forward(&format!(" --save {inbox}"));
    match save_blocked(config, &hints.cmail) {
        Some(step) => format!("{step}, then run: {command}"),
        None => format!("run: {command}"),
    }
}

/// How to return to an inbox the configuration cannot hold.
fn unsavable(inbox: &str, hints: &Hints<'_>) -> String {
    format!("{inbox} cannot be saved. To return to it, run: {}", hints.destination(inbox))
}

/// `--save`: keep `inbox` for this address, and `old` too, so switching back never
/// needs typing. Built from the file, not the merged settings, so other entries survive.
fn save(
    config: &mut Config,
    destinations: &[Value],
    address: &str,
    old: &str,
    enabled: bool,
    inbox: &str,
    hints: &Hints<'_>,
) -> Result<()> {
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
        output::print(&format!("{inbox} is already saved for {address}; nothing changed."));
        if !old_savable {
            ui::warn(&unsavable(old, hints));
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
    output::print(&format!("Saved inboxes for {address}: {}", list.join(", ")));
    if !old_savable {
        ui::warn(&unsavable(old, hints));
    }
    if inboxes.iter().all(|i| i.eq_ignore_ascii_case(old)) {
        output::print(&format!("Save another inbox to switch to: {}", hints.forward(" --save EMAIL")));
        return Ok(());
    }
    if !inbox.eq_ignore_ascii_case(old) {
        output::print(&match destination_state(destinations, inbox) {
            "verified" => format!("{inbox} is verified."),
            state if !enabled => {
                format!("{inbox} is {state} in Cloudflare. Switching to it explains how to verify it.")
            }
            state => format!(
                "{inbox} is {state} in Cloudflare. Switching to it explains how to verify it; until then mail keeps going to {old}."
            ),
        });
    }
    output::print(&format!("Switch with: {}", hints.forward("")));
    Ok(())
}

/// Show the saved inboxes and return the one to switch to: the only other one, or a
/// choice by number. The list is part of the prompt, so it prints with --quiet too.
fn choose(
    config: &Config,
    destinations: &[Value],
    address: &str,
    old: &str,
    enabled: bool,
    hints: &Hints<'_>,
) -> Result<String> {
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
            save_steps(config, hints, "EMAIL")
        ));
    }
    let unsaved = if config::contains_email(&saved, old) { "" } else { ", not saved" };
    let label = if enabled { "active" } else { "configured, rule disabled" };
    let mut list = format!(
        "Saved inboxes for {address}:\n  *  {old} ({}), {label}{unsaved}\n",
        destination_state(destinations, old)
    );
    for (index, inbox) in others.iter().enumerate() {
        let mark = if others.len() == 1 { "  ".to_string() } else { format!("{})", index + 1) };
        list.push_str(&format!("  {mark} {inbox} ({})\n", destination_state(destinations, inbox)));
    }
    ui::always(&list);
    if let [only] = others.as_slice() {
        return Ok(only.to_string());
    }
    match ui::choose(&format!("Which inbox should {address} forward to?"), others.len()) {
        Some(number) => Ok(others[number - 1].clone()),
        None => die(format!(
            "no saved inbox chosen — nothing was changed; {}",
            current_target(address, old, enabled, false)
        )),
    }
}

pub fn forward(path: PathBuf, args: &ForwardArgs, config_arg: Option<&str>) -> Result<()> {
    let cmail = match config_arg {
        Some(path) => format!("cmail --config {}", quoted(path)),
        None => "cmail".to_string(),
    };
    let overrides = Overrides { domain: args.domain.clone(), ..Overrides::default() };
    let mut config = Config::load(path, &overrides)?;
    let domain = config.get("DOMAIN").to_string();
    if domain.is_empty() || config.get("CLOUDFLARE_API_TOKEN").is_empty() {
        return config_error(format!(
            "a domain (DOMAIN or --domain) and CLOUDFLARE_API_TOKEN are required; run {cmail} setup first"
        ));
    }
    if !term::stdin_is_tty() {
        return usage("forward requires terminal input to confirm the change; run it interactively");
    }
    let mut local = args.address.clone();
    if let Some((left, right)) = args.address.split_once('@') {
        if right.to_ascii_lowercase() != domain {
            return usage(format!("{} is not on {domain}; pass --domain for another domain", args.address));
        }
        local = left.to_string();
    }
    if !config::local_valid(&local) {
        return usage(format!("ADDRESS must be a local part such as hello, or hello@{domain}"));
    }
    let address = format!("{local}@{domain}");
    let switched = args.destination.is_none();
    let hints =
        Hints { cmail: cmail.clone(), address: &address, domain: args.domain.as_ref().map(|_| domain.as_str()) };
    // Looser than --save: an inbox the configuration cannot hold still works here.
    if args.destination.as_ref().is_some_and(|new| !config::email_shaped(new)) {
        return usage("--destination must be an email address such as you@example.net");
    }
    if let Some(inbox) = &args.save {
        if !config::field_valid("DEST_EMAIL", inbox) {
            return usage("--save must be an email address such as you@example.net");
        }
        if let Some(step) = save_blocked(&config, &hints.cmail) {
            return config_error(format!("to save an inbox, {step}"));
        }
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
        ui::warn(&format!(
            "the rule for {address} is disabled and stays disabled; enable it in Cloudflare > {domain} > Email > Email Routing > Routing rules"
        ));
    };
    if args.destination.as_ref().is_some_and(|new| old.eq_ignore_ascii_case(new)) {
        output::print(&format!("{address} already forwards to {old}; nothing changed."));
        return Ok(());
    }

    let destinations = cf.addresses(&account, None)?;
    if switched && !enabled {
        warn_disabled();
    }
    if let Some(inbox) = &args.save {
        return save(&mut config, &destinations, &address, &old, enabled, inbox, &hints);
    }
    let (new, rerun) = match &args.destination {
        Some(new) => (new.clone(), hints.destination(new)),
        None => (choose(&config, &destinations, &address, &old, enabled, &hints)?, hints.forward("")),
    };
    let still = current_target(&address, &old, enabled || !switched, false);
    let unchanged = current_target(&address, &old, enabled || !switched, true);
    let Some(dest) = destination(&destinations, &new) else {
        ui::warn(&format!(
            "{new} is not a Cloudflare destination address yet; Cloudflare forwards only to verified destinations"
        ));
        if !ui::confirm(&format!("Register {new} and send Cloudflare's verification email to it?")) {
            return die(format!("nothing was changed; {still}"));
        }
        let response = cf.register_destination(&account, &new)?;
        if response["result"]["email"].as_str().map(str::to_ascii_lowercase) != Some(new.to_ascii_lowercase()) {
            return die(format!(
                "Cloudflare did not confirm registering {new} — check Email Routing > Destination addresses before retrying"
            ));
        }
        ui::warn(&format!(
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
    eprintln!("{address}: {old} -> {new}");
    let question = if switched && !enabled {
        format!("Change the destination of the disabled rule for {address}?")
    } else {
        format!("Change where {address} forwards?")
    };
    if !ui::confirm(&question) {
        return die(format!("cancelled — nothing was changed; {still}"));
    }
    cf.update_rule_forward(&zone_id, &rule, &new)?;
    sync_config(&mut config, &rules, &rule, &address, &new, switched, &cmail);
    if switched && !enabled {
        output::print(&format!(
            "The disabled rule for {address} now points to {new} (was {old}); it remains disabled."
        ));
    } else {
        output::print(&format!("{address} now forwards to {new} (was {old})"));
        output::print(&format!(
            "Test it: from a DIFFERENT mailbox (not {new}), send to {address} and check delivery (including Spam)."
        ));
    }
    if switched && !config::contains_email(&config.saved_inboxes(&address), &old) {
        ui::warn(&if config::field_valid("DEST_EMAIL", &old) {
            let steps = save_steps(&config, &hints, &old);
            format!("{old} is not saved for {address}. To switch back without typing it again, {steps}")
        } else {
            unsavable(&old, &hints)
        });
    }
    Ok(())
}

/// Keep DEST_EMAIL only while it is the one inbox every configured address uses.
/// A switch repeats often, so it gets one short line instead of the full warning.
fn sync_config(
    config: &mut Config,
    before: &[Value],
    changed: &Value,
    address: &str,
    dest: &str,
    switched: bool,
    cmail: &str,
) {
    if std::fs::symlink_metadata(&config.path).is_err() {
        return;
    }
    let Ok(saved) = config::read_file(&config.path) else {
        ui::warn("could not reread the configuration; DEST_EMAIL was not updated");
        return;
    };
    let field = |key: &str| saved.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()).unwrap_or_default();
    let (file_domain, file_addresses, file_dest) =
        (field("DOMAIN").to_ascii_lowercase(), field("ADDRESSES"), field("DEST_EMAIL"));
    let domain = config.get("DOMAIN").to_string();
    if file_domain != domain || file_addresses.is_empty() {
        ui::note(&format!("configuration not changed: {domain} is not the configured domain with ADDRESSES"));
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
        ui::note(&format!("configuration not changed: {address} is not in ADDRESSES"));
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
            ui::note(&format!(
                "DEST_EMAIL stays {shown}; {cmail} setup stops until every configured address forwards to one inbox"
            ));
            return;
        }
        ui::warn(&format!(
            "DEST_EMAIL in the configuration stays {shown} because these configured addresses forward elsewhere: {list}. {cmail} setup checks every address against DEST_EMAIL, so it will report them as conflicting until all addresses forward to one inbox (use {cmail} forward for each)"
        ));
    } else if !config::field_valid("DEST_EMAIL", dest) {
        ui::warn(&format!(
            "the configuration cannot hold {dest}, so DEST_EMAIL stays {shown}. {cmail} setup needs every configured address to forward to DEST_EMAIL, so it will stop until they forward to an inbox the configuration can hold"
        ));
    } else if !file_dest.eq_ignore_ascii_case(dest) {
        config.put("DOMAIN", &file_domain);
        match config.set("DEST_EMAIL", dest) {
            Ok(()) if switched && changed["enabled"] != true => {
                ui::ok(&format!("saved DEST_EMAIL={dest}: the rule for {address} remains disabled"))
            }
            Ok(()) => ui::ok(&format!("saved DEST_EMAIL={dest}: every configured address now forwards there")),
            Err(_) => {
                ui::warn(&format!("could not save DEST_EMAIL={dest}; set it with {cmail} config set DEST_EMAIL {dest}"))
            }
        }
    }
}
