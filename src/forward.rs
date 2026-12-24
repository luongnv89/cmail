//! `cmail forward ADDRESS`: change where one address forwards, to a typed inbox
//! (`--destination`) or to one saved for it earlier (`--save`).
//!
//! `Forward::load` reads the configuration, then `Forward::run` does the work, so a program can
//! refuse in between (the command line does, without a terminal).

use crate::cloudflare::{destination, destination_state, nonempty_str, rules_for, unset_first, Cf};
use crate::config::{self, Config, Locked, Overrides, Source};
use crate::context::Context;
use crate::error::{config_error, die, usage, Error, Input, Problem, Result, Step};
use crate::prompt::Prompts;
use serde_json::{json, Value};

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
    /// The domain, when it is not the configured one. Commands to run next name it, so leave it out when
    /// `cmail` names it already and give it in the [`Source`] instead.
    pub domain: Option<String>,
    pub action: Action,
    /// How messages name the program: `cmail`, with the `--config` or `--domain` that a command needs.
    pub cmail: String,
}

/// A change to where one address forwards, for running it again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rerun {
    pub address: String,
    /// The domain, when it is not the configured one.
    pub domain: Option<String>,
    pub action: Action,
}

impl Rerun {
    /// The command line for it. Inboxes to forward to are quoted for the shell, and a leading
    /// `-` needs the `=` form.
    pub fn command(&self, cmail: &str) -> String {
        let option = match &self.action {
            Action::Destination(inbox) if inbox.starts_with('-') => format!(" --destination={}", quoted(inbox)),
            Action::Destination(inbox) => format!(" --destination {}", quoted(inbox)),
            Action::Save(inbox) => format!(" --save {inbox}"),
            Action::Switch => String::new(),
        };
        let on_domain = self.domain.as_ref().map(|d| format!(" --domain {d}")).unwrap_or_default();
        format!("{cmail} forward {}{option}{on_domain}", self.address)
    }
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

/// Whether the core would edit the rule for `address`: exactly one rule names it, as a single
/// literal "to" matcher with one forward to one destination, created through the API. The list
/// data carries this verdict, so a caller never offers a change the core would refuse.
pub(crate) fn changeable(rules: &[Value], address: &str) -> bool {
    matches!(editable(rules, address), RuleState::Editable { .. })
}

/// `value` as one shell word.
pub fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// What every part of one run needs: who to tell, and what a next step reruns.
struct Run<'a> {
    ctx: &'a Context<'a>,
    address: &'a str,
    domain: Option<&'a str>,
}

impl Run<'_> {
    fn rerun(&self, action: Action) -> Rerun {
        Rerun { address: self.address.to_string(), domain: self.domain.map(str::to_string), action }
    }
}

fn current_target(address: &str, old: &str, enabled: bool, unchanged: bool) -> String {
    if !enabled {
        return format!("the disabled rule for {address} still points to {old}");
    }
    let status = if unchanged { " is unchanged and" } else { "" };
    format!("{address}{status} still forwards to {old}")
}

/// What the user must do before `--save` can take effect, if anything: text, and the step that ends it.
fn save_blocked(config: &Config) -> Option<(String, Option<Step>)> {
    if std::env::var_os("SAVED_INBOXES").is_some() {
        return Some(("unset SAVED_INBOXES in the environment (it overrides the configuration file)".into(), None));
    }
    let path = config.settings_path();
    if config.is_unconfigured() {
        let add = format!("add {} to {} with ", config.get("DOMAIN"), path.display());
        return Some((add, Some(Step::Setup)));
    }
    if !config::exists_or_link(&path) {
        let create = format!("create the configuration file {} with ", path.display());
        return Some((create, Some(Step::CreateSettings)));
    }
    None
}

/// Continue the next step of `problem` with what blocks saving, up to `after`.
fn unblock(problem: Problem, blocked: Option<(String, Option<Step>)>, after: &str) -> Problem {
    match blocked {
        Some((text, Some(step))) => problem.and(text).step(step).and(after),
        Some((text, None)) => problem.and(text).and(after),
        None => problem,
    }
}

/// The warning that `old` is not saved for the address: how to save it, with what blocks saving
/// first. The steps are typed, so each program names them itself.
fn not_saved(config: &Config, run: &Run<'_>, old: &str) -> Problem {
    let problem =
        Problem::new(format!("{old} is not saved for {}. To switch back without typing it again, ", run.address));
    let save = Step::Forward(run.rerun(Action::Save(old.to_string())));
    match save_blocked(config) {
        Some((text, Some(step))) => problem.and(text).step(step).and(", then run: ").step(save),
        Some((text, None)) => problem.and(text).and(", then run: ").step(save),
        None => problem.and("run: ").step(save),
    }
}

/// How to return to an inbox the configuration cannot hold.
fn unsavable(inbox: &str, run: &Run<'_>) -> Problem {
    Problem::new(format!("{inbox} cannot be saved. To return to it, run: "))
        .step(Step::Forward(run.rerun(Action::Destination(inbox.to_string()))))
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
    let path = config.settings_path().display().to_string();
    let waiting = || run.ctx.waiting(&format!("waiting for another program to finish saving {path}"));
    let locked = config.lock_or_wait(waiting)?; // until the new list is saved, so no other save is lost
    let Some(mut entries) = config::parse_saved(locked.get("SAVED_INBOXES")) else {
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
        drop(locked);
        run.ctx.result(format!("{inbox} is already saved for {address}; nothing changed."));
        if !old_savable {
            run.ctx.warn(unsavable(old, run));
        }
        return Ok(());
    }
    *key = address.to_ascii_lowercase();
    let inboxes = inboxes.clone();
    if config.save(locked, &[("SAVED_INBOXES", &config::format_saved(&entries))]).is_err() {
        return die(Problem::new(format!("could not save the inbox in {path}"))
            .next(" — ", "check file permissions and disk space")
            .then("; nothing was changed"));
    }
    let label = if enabled { "active" } else { "configured, rule disabled" };
    let list: Vec<String> = inboxes
        .iter()
        .map(|i| if i.eq_ignore_ascii_case(old) { format!("{i} ({label})") } else { i.clone() })
        .collect();
    run.ctx.result(format!("Saved inboxes for {address}: {}", list.join(", ")));
    if !old_savable {
        run.ctx.warn(unsavable(old, run));
    }
    if inboxes.iter().all(|i| i.eq_ignore_ascii_case(old)) {
        run.ctx.result(
            Problem::new("Save another inbox to switch to: ")
                .step(Step::Forward(run.rerun(Action::Save("EMAIL".into())))),
        );
        return Ok(());
    }
    if !inbox.eq_ignore_ascii_case(old) {
        run.ctx.result(&match destination_state(destinations, inbox) {
            "verified" => format!("{inbox} is verified."),
            state if !enabled => {
                format!("{inbox} is {state} in Cloudflare. Switching to it explains how to verify it.")
            }
            state => format!(
                "{inbox} is {state} in Cloudflare. Switching to it explains how to verify it; until then mail keeps going to {old}."
            ),
        });
    }
    run.ctx.result(Problem::new("Switch with: ").step(Step::Forward(run.rerun(Action::Switch))));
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
        let problem = Problem::new(format!("{target} and has no other saved inbox")).next(". ", "To save one, ");
        let save = Step::Forward(run.rerun(Action::Save("EMAIL".into())));
        return usage(unblock(problem, save_blocked(config), ", then ").and("run: ").step(save));
    }
    let unsaved = if config::contains_email(&saved, old) { "" } else { ", not saved" };
    let label = if enabled { "active" } else { "configured, rule disabled" };
    run.ctx.text(&format!(
        "Saved inboxes for {address}:\n  *  {old} ({}), {label}{unsaved}\n",
        destination_state(destinations, old)
    ));
    let options: Vec<String> =
        others.iter().map(|inbox| format!("{inbox} ({})", destination_state(destinations, inbox))).collect();
    if let ([only], [option]) = (others.as_slice(), options.as_slice()) {
        run.ctx.text(&format!("     {option}\n"));
        return Ok(only.to_string());
    }
    let chosen = run.ctx.prompts.choose(&format!("Which inbox should {address} forward to?"), &options);
    match chosen.and_then(|index| others.get(index)) {
        Some(inbox) => Ok(inbox.to_string()),
        None => die(format!(
            "no saved inbox chosen — nothing was changed; {}",
            current_target(address, old, enabled, false)
        )),
    }
}

impl Forward {
    pub fn load(source: impl Into<Source>, request: Request) -> Result<Forward> {
        let Source { path, domain } = source.into();
        let overrides = Overrides { domain: request.domain.clone().or(domain), ..Overrides::default() };
        let config = Config::load(path, &overrides)?;
        let domain = config.get("DOMAIN").to_string();
        if domain.is_empty() || config.get("CLOUDFLARE_API_TOKEN").is_empty() {
            return config_error(
                Problem::with(Input::DomainAndToken, "are required").next("; ", "run ").step(Step::Setup).and(" first"),
            );
        }
        Ok(Forward { request, config, domain })
    }

    /// Run with the default time limits.
    pub fn run(self, prompts: &dyn Prompts) -> Result<()> {
        self.run_in(&Context::new(prompts))
    }

    pub fn run_in(self, ctx: &Context<'_>) -> Result<()> {
        forward(self, ctx)
    }
}

fn forward(loaded: Forward, ctx: &Context<'_>) -> Result<()> {
    let Forward { request, mut config, domain } = loaded;
    let Request { address: wanted, domain: other_domain, action, cmail } = request;
    let mut local = wanted.clone();
    if let Some((left, right)) = wanted.split_once('@') {
        if right.to_ascii_lowercase() != domain {
            return usage(
                Problem::new(format!("{wanted} is not on {domain}")).next("; ", "").step(Step::Give(Input::Domain)),
            );
        }
        local = left.to_string();
    }
    if !config::local_valid(&local) {
        let message = format!("must be a local part such as hello, or hello@{domain}");
        return usage(Problem::with(Input::Address, message));
    }
    let address = format!("{local}@{domain}");
    let switched = !matches!(action, Action::Destination(_));
    let run = Run { ctx, address: &address, domain: other_domain.as_ref().map(|_| domain.as_str()) };
    const ITSELF: &str = "must be another inbox: an address cannot forward to itself";
    match &action {
        Action::Destination(new) if new.eq_ignore_ascii_case(&address) => {
            return usage(Problem::with(Input::Destination, ITSELF));
        }
        Action::Save(inbox) if inbox.eq_ignore_ascii_case(&address) => {
            return usage(Problem::with(Input::SavedInbox, ITSELF));
        }
        // Looser than --save: an inbox the configuration cannot hold still works here.
        Action::Destination(new) if !config::email_shaped(new) => {
            return usage(Problem::with(Input::Destination, "must be an email address such as you@example.net"));
        }
        Action::Save(inbox) => {
            if !config::field_valid("DEST_EMAIL", inbox) {
                return usage(Problem::with(Input::SavedInbox, "must be an email address such as you@example.net"));
            }
            let blocked = save_blocked(&config);
            if blocked.is_some() {
                return config_error(unblock(Problem::new("to save an inbox").next(", ", ""), blocked, ""));
            }
        }
        _ => {}
    }

    let mut cf = Cf::new(&config)?;
    cf.set_cmail(&cmail);
    let zone_id = cf.zone_id_for_domain(ctx, &config)?;
    let zone = cf.get(ctx, &format!("/zones/{zone_id}"))?;
    let account = match (&zone["result"]["name"].as_str(), nonempty_str(&zone["result"]["account"]["id"])) {
        (Some(name), Some(account)) if *name == domain => account.to_string(),
        _ => {
            return die(Problem::new(format!(
                "zone {zone_id} is not {domain} or returned malformed data — nothing was changed"
            ))
            .next("; ", format!("{}check CF_ZONE_ID in ", unset_first(&zone_id)))
            .step(Step::Settings)
            .and(" and the Cloudflare dashboard"))
        }
    };
    let rules = cf.rules(ctx, &zone_id)?;
    let (rule, old, enabled) = match editable(&rules, &address) {
        RuleState::Missing => {
            return die(Problem::new(format!("{address} has no forwarding rule on {domain} — nothing was changed"))
                .next(". ", format!("Create it first: add {local} to ADDRESSES and run "))
                .step(Step::Setup))
        }
        RuleState::Unsupported => {
            return die(Problem::new(format!(
                "{address} has more than one rule, a custom matcher, a Worker-managed rule or an action other than one forward, so cmail will not edit it"
            ))
            .next(". ", format!("Change it in Cloudflare > {domain} > Email > Email Routing > Routing rules"))
            .then(". Existing rules were not changed"))
        }
        RuleState::Editable { rule, current, enabled } => (rule.clone(), current, enabled),
    };
    let warn_disabled = || {
        run.ctx.warn(format!(
            "the rule for {address} is disabled and stays disabled; enable it in Cloudflare > {domain} > Email > Email Routing > Routing rules"
        ));
    };
    if matches!(&action, Action::Destination(new) if old.eq_ignore_ascii_case(new)) {
        run.ctx.result(if enabled {
            format!("{address} already forwards to {old}; nothing changed.")
        } else {
            format!("The disabled rule for {address} already points to {old}; nothing changed.")
        });
        return Ok(());
    }

    let destinations = cf.addresses(ctx, &account, None)?;
    if switched && !enabled {
        warn_disabled();
    }
    let (new, action) = match &action {
        Action::Save(inbox) => return save(&mut config, &destinations, &old, enabled, inbox, &run),
        Action::Destination(new) => (new.clone(), action.clone()),
        Action::Switch => (choose(&config, &destinations, &old, enabled, &run)?, Action::Switch),
    };
    let rerun = Step::Forward(run.rerun(action));
    let still = current_target(&address, &old, enabled, false);
    let unchanged = current_target(&address, &old, enabled, true);
    let Some(dest) = destination(&destinations, &new) else {
        run.ctx.warn(format!(
            "{new} is not a Cloudflare destination address yet; Cloudflare forwards only to verified destinations"
        ));
        if !ctx.prompts.confirm(&format!("Register {new} and send Cloudflare's verification email to it?")) {
            return die(format!("nothing was changed; {still}"));
        }
        let response = cf.register_destination(ctx, &account, &new)?;
        if response["result"]["email"].as_str().map(str::to_ascii_lowercase) != Some(new.to_ascii_lowercase()) {
            return die(Problem::new(format!("Cloudflare did not confirm registering {new}"))
                .next(" — ", "check Email Routing > Destination addresses before retrying"));
        }
        let link = format!("click the Cloudflare verification link in {new}'s inbox (check Spam), then rerun: ");
        return Err(Error::Pending(
            1,
            Problem::new(format!("{new} registered")).next(" — ", link).step(rerun).then(format!(". {unchanged}")),
        ));
    };
    if dest["verified"].is_null() {
        let link = format!(
            "click the Cloudflare verification link in {new}'s inbox (check Spam; resend it from Cloudflare > {domain} > Email > Email Routing > Destination addresses), then rerun: "
        );
        return die(Problem::new(format!("{new} is registered but not verified yet"))
            .next(" — ", link)
            .step(rerun)
            .then(format!(". {unchanged}")));
    }
    let new = dest["email"].as_str().unwrap_or(&new).to_string(); // Cloudflare's spelling

    if !switched && !enabled {
        warn_disabled();
    }
    run.ctx.text(&format!("{address}: {old} -> {new}\n"));
    let question = if !enabled {
        format!("Change the destination of the disabled rule for {address}?")
    } else {
        format!("Change where {address} forwards?")
    };
    if !ctx.prompts.confirm(&question) {
        return die(format!("cancelled — nothing was changed; {still}"));
    }
    cf.update_rule_forward(ctx, &zone_id, &rule, &new)?;
    sync_config(&mut config, &rules, &rule, &new, switched, &run);
    if !enabled {
        run.ctx
            .result(format!("The disabled rule for {address} now points to {new} (was {old}); it remains disabled."));
    } else {
        run.ctx.result(format!("{address} now forwards to {new} (was {old})"));
        run.ctx.result(format!(
            "Test it: from a DIFFERENT mailbox (not {new}), send to {address} and check delivery (including Spam)."
        ));
    }
    if switched && !config::contains_email(&config.saved_inboxes(&address), &old) {
        if config::field_valid("DEST_EMAIL", &old) {
            run.ctx.warn(not_saved(&config, &run, &old));
        } else {
            run.ctx.warn(unsavable(&old, &run));
        }
    }
    Ok(())
}

/// Keep DEST_EMAIL only while it is the one inbox every configured address uses.
/// A switch repeats often, so it gets one short line instead of the full warning.
fn sync_config(config: &mut Config, before: &[Value], changed: &Value, dest: &str, switched: bool, run: &Run<'_>) {
    let address = run.address;
    let saved = match config.reread() {
        Ok(Some(saved)) => saved,
        Ok(None) => return,
        Err(_) => {
            run.ctx.warn("could not reread the configuration; DEST_EMAIL was not updated");
            return;
        }
    };
    let field = |key: &str| config::value_of(&saved, key).to_string();
    let (file_domain, file_addresses, file_dest) =
        (field("DOMAIN").to_ascii_lowercase(), field("ADDRESSES"), field("DEST_EMAIL"));
    let domain = config.get("DOMAIN").to_string();
    if file_domain != domain || file_addresses.is_empty() {
        run.ctx.note(format!("configuration not changed: {domain} is not the configured domain with ADDRESSES"));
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
        run.ctx.note(format!("configuration not changed: {address} is not in ADDRESSES"));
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
            run.ctx.note(
                Problem::new(format!("DEST_EMAIL stays {shown}; "))
                    .step(Step::Setup)
                    .and(" stops until every configured address forwards to one inbox"),
            );
            return;
        }
        run.ctx.warn(
            Problem::new(format!(
                "DEST_EMAIL in the configuration stays {shown} because these configured addresses forward elsewhere: {list}. "
            ))
            .step(Step::Setup)
            .and(
                " checks every address against DEST_EMAIL, so it will report them as conflicting until all addresses forward to one inbox (use ",
            )
            .step(Step::ForwardEach)
            .and(" for each)"),
        );
    } else if !config::field_valid("DEST_EMAIL", dest) {
        run.ctx.warn(
            Problem::new(format!("the configuration cannot hold {dest}, so DEST_EMAIL stays {shown}. "))
                .step(Step::Setup)
                .and(
                    " needs every configured address to forward to DEST_EMAIL, so it will stop until they forward to an inbox the configuration can hold",
                ),
        );
    } else if !file_dest.eq_ignore_ascii_case(dest) {
        // Save it only if what it was decided from is still there.
        let same = |now: &Locked| ["DOMAIN", "ADDRESSES", "DEST_EMAIL"].iter().all(|key| now.get(key) == field(key));
        let path = config.settings_path().display().to_string();
        let waiting = || run.ctx.waiting(&format!("waiting for another program to finish saving {path}"));
        let stored = match config.lock_or_wait(waiting) {
            Ok(now) if !same(&now) => {
                drop(now);
                run.ctx.warn(
                    Problem::new(format!(
                        "the configuration changed in the meantime, so DEST_EMAIL was not updated; if every address in ADDRESSES forwards to {dest}, set it with "
                    ))
                    .step(Step::SetValue("DEST_EMAIL", dest.to_string())),
                );
                return;
            }
            Ok(now) => config.save(now, &[("DEST_EMAIL", dest)]),
            Err(error) => Err(error),
        };
        match stored {
            Ok(()) if changed["enabled"] != true => {
                run.ctx.done(&format!("saved DEST_EMAIL={dest}: the rule for {address} remains disabled"))
            }
            Ok(()) => run.ctx.done(&format!("saved DEST_EMAIL={dest}: every configured address now forwards there")),
            Err(_) => run.ctx.warn(
                Problem::new(format!("could not save DEST_EMAIL={dest}; set it with "))
                    .step(Step::SetValue("DEST_EMAIL", dest.to_string())),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The one rule the core edits: a single literal "to" matcher, one forward to one destination.
    fn rule() -> Value {
        json!({
            "id": "r1", "enabled": true,
            "matchers": [{"type": "literal", "field": "to", "value": "hello@example.com"}],
            "actions": [{"type": "forward", "value": ["owner@example.net"]}],
        })
    }

    #[test]
    fn a_single_api_rule_with_one_forward_is_changeable() {
        // No source reads as the API's, as editable() always has.
        assert!(changeable(&[rule()], "hello@example.com"));
        let mut api = rule();
        api["source"] = json!("api");
        assert!(changeable(&[api], "hello@example.com"));
        // A disabled rule is still edited, with a warning.
        let mut disabled = rule();
        disabled["enabled"] = json!(false);
        assert!(changeable(&[disabled], "hello@example.com"));
        // The address matches case-insensitively, as rules_for always has.
        assert!(changeable(&[rule()], "Hello@Example.com"));
    }

    #[test]
    fn a_rule_the_core_would_refuse_is_not_changeable() {
        // Not created through the API: a Worker-managed rule, or one made in the dashboard.
        for source in ["worker", "dashboard"] {
            let mut managed = rule();
            managed["source"] = json!(source);
            assert!(!changeable(&[managed], "hello@example.com"), "{source}");
        }
        // More than one rule names the address.
        assert!(!changeable(&[rule(), rule()], "hello@example.com"));
        // Several destinations, or an action other than one forward.
        let mut several = rule();
        several["actions"] = json!([{"type": "forward", "value": ["a@example.net", "b@example.net"]}]);
        assert!(!changeable(&[several], "hello@example.com"));
        let mut worker = rule();
        worker["actions"] = json!([{"type": "worker", "value": ["parser"]}]);
        assert!(!changeable(&[worker], "hello@example.com"));
        // A custom matcher rather than one literal "to": a second matcher, or another field.
        let mut two = rule();
        two["matchers"] = json!([
            {"type": "literal", "field": "to", "value": "hello@example.com"},
            {"type": "literal", "field": "from", "value": "x@example.net"},
        ]);
        assert!(!changeable(&[two], "hello@example.com"));
        let mut other_field = rule();
        other_field["matchers"] = json!([{"type": "literal", "field": "from", "value": "hello@example.com"}]);
        assert!(!changeable(&[other_field], "hello@example.com"));
        // No rule names the address.
        assert!(!changeable(&[rule()], "other@example.com"));
        assert!(!changeable(&[], "hello@example.com"));
    }
}
