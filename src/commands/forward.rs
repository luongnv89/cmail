//! `cmail forward ADDRESS`: change where one address forwards, to a typed inbox
//! (`--destination`) or to one saved for it earlier (`--save`).

use crate::cli::ForwardArgs;
use crate::cloudflare::{nonempty_str, rules_for, Cf};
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

/// The account's destination entry for `email`, if it is registered.
fn registered<'a>(destinations: &'a [Value], email: &str) -> Option<&'a Value> {
    destinations.iter().find(|d| d["email"].as_str().is_some_and(|e| e.eq_ignore_ascii_case(email)))
}

/// The same words `cmail list` uses.
fn state(destinations: &[Value], email: &str) -> &'static str {
    match registered(destinations, email) {
        None => "unregistered",
        Some(d) if d["verified"].is_null() => "unverified",
        Some(_) => "verified",
    }
}

/// What the user must do before `--save` can take effect, if anything.
fn save_blocked(config: &Config) -> Option<String> {
    if std::env::var_os("SAVED_INBOXES").is_some() {
        return Some("unset SAVED_INBOXES in the environment (it overrides the configuration file)".into());
    }
    if std::fs::symlink_metadata(&config.path).is_err() {
        return Some(format!("create the configuration file {} with cmail config init", config.path.display()));
    }
    None
}

fn save_steps(config: &Config, command: &str) -> String {
    match save_blocked(config) {
        Some(step) => format!("{step}, then run: {command}"),
        None => format!("run: {command}"),
    }
}

/// How to return to an inbox the configuration cannot hold, quoted for the shell.
fn unsavable(inbox: &str, command: &dyn Fn(&str) -> String) -> String {
    let quoted = format!("'{}'", inbox.replace('\'', "'\\''"));
    format!("{inbox} cannot be saved. To return to it, run: {}", command(&format!(" --destination {quoted}")))
}

/// `--save`: keep `inbox` for this address, and `old` too, so switching back never
/// needs typing. Built from the file, not the merged settings, so other entries survive.
fn save(
    config: &mut Config,
    destinations: &[Value],
    address: &str,
    old: &str,
    inbox: &str,
    command: &dyn Fn(&str) -> String,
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
    if config::contains_email(inboxes, inbox) {
        output::print(&format!("{inbox} is already saved for {address}; nothing changed."));
        return Ok(());
    }
    *key = address.to_ascii_lowercase();
    let old_savable = config::field_valid("DEST_EMAIL", old);
    if old_savable && !config::contains_email(inboxes, old) {
        inboxes.push(old.to_string());
    }
    if !config::contains_email(inboxes, inbox) {
        inboxes.push(inbox.to_string());
    }
    let inboxes = inboxes.clone();
    if config.set("SAVED_INBOXES", &config::format_saved(&entries)).is_err() {
        return die(format!(
            "could not save the inbox in {} — check file permissions and disk space; nothing was changed",
            config.path.display()
        ));
    }
    let list: Vec<String> =
        inboxes.iter().map(|i| if i.eq_ignore_ascii_case(old) { format!("{i} (active)") } else { i.clone() }).collect();
    output::print(&format!("Saved inboxes for {address}: {}", list.join(", ")));
    if !old_savable {
        ui::warn(&unsavable(old, command));
    }
    if inboxes.iter().all(|i| i.eq_ignore_ascii_case(old)) {
        output::print(&format!("Save another inbox to switch to: {}", command(" --save EMAIL")));
        return Ok(());
    }
    if !inbox.eq_ignore_ascii_case(old) {
        output::print(&match state(destinations, inbox) {
            "verified" => format!("{inbox} is verified."),
            state => format!(
                "{inbox} is {state} in Cloudflare. Switching to it explains how to verify it; until then mail keeps going to {old}."
            ),
        });
    }
    output::print(&format!("Switch with: {}", command("")));
    Ok(())
}

/// Show the saved inboxes and return the one to switch to: the only other one, or a
/// choice by number. The list is part of the prompt, so it prints with --quiet too.
fn choose(
    config: &Config,
    destinations: &[Value],
    address: &str,
    old: &str,
    command: &dyn Fn(&str) -> String,
) -> Result<String> {
    let saved = config.saved_inboxes(address);
    let others: Vec<&String> = saved.iter().filter(|i| !i.eq_ignore_ascii_case(old)).collect();
    if others.is_empty() {
        return usage(format!(
            "{address} forwards to {old} and has no other saved inbox. To save one, {}",
            save_steps(config, &command(" --save EMAIL"))
        ));
    }
    let unsaved = if config::contains_email(&saved, old) { "" } else { ", not saved" };
    let mut list =
        format!("Saved inboxes for {address}:\n  *  {old} ({}), active{unsaved}\n", state(destinations, old));
    for (index, inbox) in others.iter().enumerate() {
        let mark = if others.len() == 1 { "  ".to_string() } else { format!("{})", index + 1) };
        list.push_str(&format!("  {mark} {inbox} ({})\n", state(destinations, inbox)));
    }
    ui::always(&list);
    if let [only] = others.as_slice() {
        return Ok(only.to_string());
    }
    match ui::choose(&format!("Which inbox should {address} forward to?"), others.len()) {
        Some(number) => Ok(others[number - 1].clone()),
        None => die(format!("no saved inbox chosen — nothing was changed; {address} still forwards to {old}")),
    }
}

pub fn forward(path: PathBuf, args: &ForwardArgs) -> Result<()> {
    let overrides = Overrides { domain: args.domain.clone(), ..Overrides::default() };
    let mut config = Config::load(path, &overrides)?;
    let domain = config.get("DOMAIN").to_string();
    if domain.is_empty() || config.get("CLOUDFLARE_API_TOKEN").is_empty() {
        return config_error(
            "a domain (DOMAIN or --domain) and CLOUDFLARE_API_TOKEN are required; run cmail setup first",
        );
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
    let command = |option: &str| {
        let on_domain = if args.domain.is_some() { format!(" --domain {domain}") } else { String::new() };
        format!("cmail forward {address}{option}{on_domain}")
    };
    if let Some(inbox) = &args.save {
        if !config::field_valid("DEST_EMAIL", inbox) {
            return usage("--save must be an email address such as you@example.net");
        }
        if let Some(step) = save_blocked(&config) {
            return config_error(format!("to save an inbox, {step}"));
        }
    }

    let cf = Cf::new(&config)?;
    let zone_id = cf.zone_id_for_domain(&config)?;
    let zone = cf.get(&format!("/zones/{zone_id}"))?;
    let account = match (&zone["result"]["name"].as_str(), nonempty_str(&zone["result"]["account"]["id"])) {
        (Some(name), Some(account)) if *name == domain => account.to_string(),
        _ => {
            return die(format!(
                "zone {zone_id} is not {domain} or returned malformed data — nothing was changed; check CF_ZONE_ID in cmail config and the Cloudflare dashboard"
            ))
        }
    };
    let rules = cf.rules(&zone_id)?;
    let (rule, old, enabled) = match editable(&rules, &address) {
        RuleState::Missing => {
            return die(format!(
                "{address} has no forwarding rule on {domain} — nothing was changed. Create it first: add {local} to ADDRESSES and run cmail setup"
            ))
        }
        RuleState::Unsupported => {
            return die(format!(
                "{address} has more than one rule, a custom matcher, a Worker-managed rule or an action other than one forward, so cmail will not edit it. Change it in Cloudflare > {domain} > Email > Email Routing > Routing rules. Existing rules were not changed"
            ))
        }
        RuleState::Editable { rule, current, enabled } => (rule.clone(), current, enabled),
    };
    if args.destination.as_ref().is_some_and(|new| old.eq_ignore_ascii_case(new)) {
        output::print(&format!("{address} already forwards to {old}; nothing changed."));
        return Ok(());
    }

    let destinations = cf.addresses(&account, None)?;
    if let Some(inbox) = &args.save {
        return save(&mut config, &destinations, &address, &old, inbox, &command);
    }
    let (new, rerun) = match &args.destination {
        Some(new) => (new.clone(), command(&format!(" --destination {new}"))),
        None => (choose(&config, &destinations, &address, &old, &command)?, command("")),
    };
    let Some(dest) = registered(&destinations, &new) else {
        ui::warn(&format!(
            "{new} is not a Cloudflare destination address yet; Cloudflare forwards only to verified destinations"
        ));
        if !ui::confirm(&format!("Register {new} and send Cloudflare's verification email to it?")) {
            return die(format!("nothing was changed; {address} still forwards to {old}"));
        }
        let response = cf.register_destination(&account, &new)?;
        if response["result"]["email"].as_str().map(str::to_ascii_lowercase) != Some(new.to_ascii_lowercase()) {
            return die(format!(
                "Cloudflare did not confirm registering {new} — check Email Routing > Destination addresses before retrying"
            ));
        }
        ui::warn(&format!(
            "{new} registered — click the Cloudflare verification link in {new}'s inbox (check Spam), then rerun: {rerun}. {address} is unchanged and still forwards to {old}"
        ));
        return Err(Error::Exit(1));
    };
    if dest["verified"].is_null() {
        return die(format!(
            "{new} is registered but not verified yet — click the Cloudflare verification link in {new}'s inbox (check Spam; resend it from Cloudflare > {domain} > Email > Email Routing > Destination addresses), then rerun: {rerun}. {address} is unchanged and still forwards to {old}"
        ));
    }
    let new = dest["email"].as_str().unwrap_or(&new).to_string(); // Cloudflare's spelling

    if !enabled {
        ui::warn(&format!(
            "the rule for {address} is disabled and stays disabled; enable it in Cloudflare > {domain} > Email > Email Routing > Routing rules"
        ));
    }
    eprintln!("{address}: {old} -> {new}");
    if !ui::confirm(&format!("Change where {address} forwards?")) {
        return die(format!("cancelled — nothing was changed; {address} still forwards to {old}"));
    }
    cf.update_rule_forward(&zone_id, &rule, &new)?;
    let switched = args.destination.is_none();
    sync_config(&mut config, &rules, &rule, &address, &new, switched);
    output::print(&format!("{address} now forwards to {new} (was {old})"));
    output::print(&format!(
        "Test it: from a DIFFERENT mailbox (not {new}), send to {address} and check delivery (including Spam)."
    ));
    if switched && !config::contains_email(&config.saved_inboxes(&address), &old) {
        ui::warn(&if config::field_valid("DEST_EMAIL", &old) {
            let steps = save_steps(&config, &command(&format!(" --save {old}")));
            format!("{old} is not saved for {address}. To switch back without typing it again, {steps}")
        } else {
            unsavable(&old, &command)
        });
    }
    Ok(())
}

/// Keep DEST_EMAIL only while it is the one inbox every configured address uses.
/// A switch repeats often, so it gets one short line instead of the full warning.
fn sync_config(config: &mut Config, before: &[Value], changed: &Value, address: &str, dest: &str, switched: bool) {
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
    if !pending.is_empty() {
        let list = pending.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ");
        let shown = if file_dest.is_empty() { "unset" } else { &file_dest };
        if switched {
            ui::note(&format!(
                "DEST_EMAIL stays {shown}; cmail setup stops until every configured address forwards to one inbox"
            ));
            return;
        }
        ui::warn(&format!(
            "DEST_EMAIL in the configuration stays {shown} because these configured addresses forward elsewhere: {list}. cmail setup checks every address against DEST_EMAIL, so it will report them as conflicting until all addresses forward to one inbox (use cmail forward for each)"
        ));
    } else if !file_dest.eq_ignore_ascii_case(dest) {
        config.put("DOMAIN", &file_domain);
        match config.set("DEST_EMAIL", dest) {
            Ok(()) => ui::ok(&format!("saved DEST_EMAIL={dest}: every configured address now forwards there")),
            Err(_) => {
                ui::warn(&format!("could not save DEST_EMAIL={dest}; set it with cmail config set DEST_EMAIL {dest}"))
            }
        }
    }
}
