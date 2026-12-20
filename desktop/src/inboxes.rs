//! The Inboxes screen: the destination inboxes of every configured domain, grouped by the
//! Cloudflare account that owns the domain. Cloudflare keeps destination addresses per account, so
//! one verification covers every domain in that account.
//!
//! The domains are the configuration file and the domain files in `domains/` beside it, as
//! `cmail domains list` shows them. The screen only reads: it registers and verifies nothing.

use crate::runner::{describe, describe_with, with_hints, AppWords, FileWords};
use cmail::cloudflare::{destination, destination_state, nonempty_str, Cf};
use cmail::config::Config;
use cmail::context::Context;
use cmail::domains::{self, Entry, State as FileState};
use cmail::error::{die, Error, Problem, Result, Step};
use eframe::egui;
use egui::accesskit::Role;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct Inbox {
    pub email: String,
    /// `verified`, `unverified` or `unregistered`, the words of `cmail list`.
    pub state: &'static str,
    /// The addresses that forward to it, such as `hello@example.com`; empty when none does.
    pub used_by: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    pub id: String,
    /// Empty when Cloudflare gave none.
    pub name: String,
    /// The configured domains this account owns.
    pub domains: Vec<String>,
    pub inboxes: Vec<Inbox>,
}

impl Account {
    pub fn title(&self) -> String {
        match self.name.as_str() {
            "" => format!("Cloudflare account {}", self.id),
            name => format!("Cloudflare account {name} ({})", self.id),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Inboxes {
    pub accounts: Vec<Account>,
    /// Each configured domain that could not be loaded, and why.
    pub skipped: Vec<(String, String)>,
}

impl Inboxes {
    pub fn summary(&self) -> String {
        let count = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        let inboxes = self.accounts.iter().map(|account| account.inboxes.len()).sum();
        let mut summary =
            format!("{} in {}", count(inboxes, "inbox", "inboxes"), count(self.accounts.len(), "account", "accounts"));
        if !self.skipped.is_empty() {
            summary += &format!(", {} not loaded", count(self.skipped.len(), "domain", "domains"));
        }
        summary
    }
}

/// What one domain adds: its account and its routing rules.
struct Zone {
    domain: String,
    account: String,
    account_name: String,
    rules: Vec<Value>,
    catch_all: Value,
}

/// A problem in the words of the file that can fix it: Settings edits only the default file.
fn sentence_for(entry: &Entry, problem: &Problem) -> String {
    if entry.default {
        problem.sentence(&AppWords)
    } else {
        problem.sentence(&FileWords::new(&entry.path))
    }
}

fn describe_for(entry: &Entry, error: &Error) -> String {
    if entry.default {
        describe(error)
    } else {
        describe_with(error, &FileWords::new(&entry.path))
    }
}

/// Every configured domain's inboxes, by account. A domain that cannot be loaded is named with the
/// reason and the hints its read reported, such as the token permission to add, and the others
/// still show.
pub fn load(ctx: &Context<'_>, path: PathBuf) -> Result<Inboxes> {
    let entries = domains::list(&path)?;
    if entries.is_empty() {
        // No file at all: say what the addresses screen says.
        crate::list::required(&Config::saved(path)?)?;
    }
    let (mut zones, mut skipped, mut destinations) = (Vec::new(), Vec::new(), HashMap::new());
    for entry in entries {
        let name = if entry.domain.is_empty() { entry.path.display().to_string() } else { entry.domain.clone() };
        match entry.state {
            FileState::Unused => continue,
            FileState::Invalid => {
                let reason = entry
                    .problem
                    .as_ref()
                    .map_or_else(|| "the file is not valid".into(), |problem| sentence_for(&entry, problem));
                skipped.push((name, reason));
                continue;
            }
            FileState::Ready | FileState::Incomplete => {}
        }
        let mark = ctx.warnings_mark();
        match zone(ctx, &entry.path, &mut destinations) {
            Ok(zone) => zones.push(zone),
            Err(error) => skipped.push((name, with_hints(ctx, mark, describe_for(&entry, &error)))),
        }
    }
    Ok(group(zones, &destinations, skipped))
}

/// One domain's account and rules. Its account's inboxes go into `destinations`, read once per account.
fn zone(ctx: &Context<'_>, path: &Path, destinations: &mut HashMap<String, Vec<Value>>) -> Result<Zone> {
    let config = Config::saved(path.to_path_buf())?;
    crate::list::required(&config)?;
    let domain = config.get("DOMAIN").to_string();
    let cf = Cf::new(&config)?;
    let id = cf.zone_id_for_domain(ctx, &config)?;
    let zone = cf.get(ctx, &format!("/zones/{id}"))?;
    let zone = &zone["result"];
    let account = nonempty_str(&zone["account"]["id"]).filter(|_| zone["name"].as_str() == Some(domain.as_str()));
    let Some(account) = account else {
        return die(Problem::new("zone does not match DOMAIN or returned malformed data")
            .next("; ", "check ")
            .step(Step::Settings)
            .and(" and the Cloudflare dashboard"));
    };
    if !destinations.contains_key(account) {
        destinations.insert(account.to_string(), cf.addresses(ctx, account, None)?);
    }
    let rules = cf.rules(ctx, &id)?;
    let catch_all = cf.get(ctx, &format!("/zones/{id}/email/routing/rules/catch_all"))?["result"].clone();
    let account_name = zone["account"]["name"].as_str().unwrap_or_default().to_string();
    Ok(Zone { domain, account: account.to_string(), account_name, rules, catch_all })
}

/// Group the inboxes by account: every inbox the account has, then every one a rule forwards to.
fn group(zones: Vec<Zone>, destinations: &HashMap<String, Vec<Value>>, skipped: Vec<(String, String)>) -> Inboxes {
    // By account ID, then each inbox by its lowercase address: Cloudflare matches them without case.
    let mut accounts: BTreeMap<String, (Account, BTreeMap<String, Inbox>)> = BTreeMap::new();
    for zone in zones {
        let listed = destinations.get(&zone.account).map(Vec::as_slice).unwrap_or_default();
        let (account, inboxes) = accounts.entry(zone.account.clone()).or_insert_with(|| {
            let account = Account { id: zone.account.clone(), name: String::new(), domains: vec![], inboxes: vec![] };
            let mut inboxes = BTreeMap::new();
            for email in listed.iter().filter_map(|d| d["email"].as_str()) {
                inboxes.entry(email.to_ascii_lowercase()).or_insert_with(|| inbox(listed, email));
            }
            (account, inboxes)
        });
        if account.name.is_empty() {
            account.name = zone.account_name.clone();
        }
        account.domains.push(zone.domain.clone());
        let rules = zone.rules.iter().filter(|rule| !matchers(rule).iter().any(|m| m["type"] == "all"));
        let catch_all = zone.catch_all.is_object().then(|| (&zone.catch_all, format!("catch-all of {}", zone.domain)));
        for (rule, address) in rules.map(|rule| (rule, address(rule))).chain(catch_all) {
            let user = if rule["enabled"] == true { address } else { format!("{address} (disabled)") };
            for email in forwards(rule) {
                let inbox = inboxes.entry(email.to_ascii_lowercase()).or_insert_with(|| inbox(listed, email));
                if !inbox.used_by.contains(&user) {
                    inbox.used_by.push(user.clone());
                }
            }
        }
    }
    let mut accounts: Vec<Account> = accounts
        .into_values()
        .map(|(mut account, inboxes)| {
            account.domains.sort();
            account.inboxes = inboxes.into_values().collect();
            account.inboxes.iter_mut().for_each(|inbox| inbox.used_by.sort());
            account
        })
        .collect();
    accounts.sort_by_key(|account| (account.name.to_lowercase(), account.id.clone()));
    Inboxes { accounts, skipped }
}

/// An inbox as the account lists it; one it does not list is unregistered.
fn inbox(listed: &[Value], email: &str) -> Inbox {
    let email = destination(listed, email).and_then(|d| d["email"].as_str()).unwrap_or(email);
    Inbox { email: email.to_string(), state: destination_state(listed, email), used_by: vec![] }
}

fn matchers(rule: &Value) -> &[Value] {
    rule["matchers"].as_array().map(Vec::as_slice).unwrap_or_default()
}

/// The address a rule is for, in the words of the Addresses screen.
fn address(rule: &Value) -> String {
    let literal = matchers(rule).iter().find(|m| m["type"] == "literal" && m["field"] == "to");
    match literal.and_then(|m| m["value"].as_str()) {
        Some(address) => address.to_string(),
        None => format!("custom matcher ({})", rule["name"].as_str().unwrap_or("")),
    }
}

/// Every inbox the rule's forward actions send to.
fn forwards(rule: &Value) -> impl Iterator<Item = &str> {
    let actions = rule["actions"].as_array().map(Vec::as_slice).unwrap_or_default();
    actions
        .iter()
        .filter(|action| action["type"] == "forward")
        .flat_map(|action| action["value"].as_array().map(Vec::as_slice).unwrap_or_default())
        .filter_map(Value::as_str)
}

/// Draw the loaded screen: each account with its domains and a table of its inboxes, then the
/// domains that could not be loaded.
pub fn view(ui: &mut egui::Ui, inboxes: &Inboxes) {
    ui.label("Cloudflare keeps inboxes per account: one verification covers every domain in that account.");
    for account in &inboxes.accounts {
        ui.add_space(8.0);
        crate::subheading(ui, &account.title());
        ui.label(format!("Domains: {}", account.domains.join(", ")));
        if account.inboxes.is_empty() {
            ui.label("No inboxes");
        } else {
            table(ui, account);
        }
    }
    if !inboxes.skipped.is_empty() {
        ui.add_space(8.0);
        crate::subheading(ui, "Not loaded");
        for (domain, reason) in &inboxes.skipped {
            ui.label(format!("{domain}: {reason}"));
        }
    }
}

fn table(ui: &mut egui::Ui, account: &Account) {
    let wrapped = |ui: &egui::Ui, text: &str, width: f32| {
        egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Wrap), width, egui::TextStyle::Body)
    };
    let width = |text: &str| wrapped(ui, text, f32::INFINITY).size().x;
    let mono = |text: &str| crate::theme::width(ui, crate::theme::mono(text));
    let emails = account.inboxes.iter().map(|inbox| mono(&inbox.email)).fold(width("Inbox"), f32::max);
    let used_width = (ui.available_width() - emails - width("unregistered") - 2.0 * 24.0).max(120.0);
    let grid = egui::Grid::new(("inboxes", &account.id)).num_columns(3).spacing([24.0, 8.0]);
    grid.show(ui, |ui| {
        ui.ctx().accesskit_node_builder(ui.unique_id(), |node| {
            node.set_role(Role::Table);
            node.set_label(format!("Inboxes of {}", account.title()));
            node.set_row_count(account.inboxes.len() + 1);
            node.set_column_count(3);
        });
        let titles = ["Inbox", "Status", "Used by"].map(|title| crate::theme::strong(title).into());
        crate::table_row(ui, 0, Role::ColumnHeader, titles);
        for (index, inbox) in account.inboxes.iter().enumerate() {
            let used = if inbox.used_by.is_empty() { "no address".to_string() } else { inbox.used_by.join(", ") };
            let used = crate::theme::wrapped(ui, crate::theme::toned(used), used_width).into();
            let (email, state) = (crate::theme::mono(&inbox.email).into(), crate::theme::toned(inbox.state).into());
            crate::table_row(ui, index + 1, Role::Cell, [email, state, used]);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::tests::{cloudflare, serving, Reply};
    use crate::tests::{environment, Silent, TempDir};
    use serde_json::json;

    const ONE: &str = "11111111111111111111111111111111";
    const TWO: &str = "22222222222222222222222222222222";

    fn rule(address: &str, enabled: bool, destinations: &[&str]) -> Value {
        json!({
            "id": address, "name": format!("fwd {address}"), "enabled": enabled,
            "matchers": [{"type": "literal", "field": "to", "value": address}],
            "actions": [{"type": "forward", "value": destinations}],
        })
    }

    fn zone(domain: &str, account: &str, rules: Vec<Value>, catch_all: Value) -> Zone {
        let account_name = if account == ONE { "Personal" } else { "" }.to_string();
        Zone { domain: domain.into(), account: account.into(), account_name, rules, catch_all }
    }

    fn verified(email: &str) -> Value {
        json!({"email": email, "verified": "2026-01-01T00:00:00Z"})
    }

    /// An account as the screen shows it: its title, its domains and each inbox's address, state and users.
    type Shown = (String, Vec<String>, Vec<(String, &'static str, Vec<String>)>);

    fn shown(inboxes: &Inboxes) -> Vec<Shown> {
        let inbox = |i: &Inbox| (i.email.clone(), i.state, i.used_by.clone());
        inboxes.accounts.iter().map(|a| (a.title(), a.domains.clone(), a.inboxes.iter().map(inbox).collect())).collect()
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|text| text.to_string()).collect()
    }

    #[test]
    fn inboxes_are_grouped_by_account_with_their_state_and_users() {
        let destinations = HashMap::from([
            (
                ONE.to_string(),
                vec![
                    verified("Owner@Example.net"),
                    json!({"email": "pending@example.org", "verified": null}),
                    verified("spare@example.net"),
                ],
            ),
            (TWO.to_string(), vec![verified("owner@example.net")]),
        ]);
        let zones = vec![
            zone(
                "example.com",
                ONE,
                vec![
                    rule("hello@example.com", true, &["owner@example.net"]),
                    rule("old@example.com", false, &["owner@example.net", "pending@example.org"]),
                    json!({"name": "odd", "enabled": true, "matchers": [{"type": "literal", "field": "subject", "value": "x"}],
                           "actions": [{"type": "forward", "value": ["ghost@example.io"]}]}),
                    json!({"enabled": true, "matchers": [{"type": "all"}], "actions": [{"type": "forward", "value": ["ignored@example.io"]}]}),
                    json!({"id": "w", "enabled": true, "matchers": [{"type": "literal", "field": "to", "value": "bot@example.com"}],
                           "actions": [{"type": "worker", "value": ["parser"]}]}),
                ],
                json!({"enabled": true, "matchers": [{"type": "all"}], "actions": [{"type": "forward", "value": ["owner@example.net"]}]}),
            ),
            zone("example.org", ONE, vec![rule("team@example.org", true, &["OWNER@example.net"])], Value::Null),
            zone("example.dev", TWO, vec![rule("me@example.dev", true, &["owner@example.net"])], Value::Null),
        ];
        let inboxes = group(zones, &destinations, vec![]);
        assert_eq!(
            shown(&inboxes),
            [
                (
                    format!("Cloudflare account {TWO}"),
                    strings(&["example.dev"]),
                    vec![("owner@example.net".into(), "verified", strings(&["me@example.dev"]))]
                ),
                (
                    format!("Cloudflare account Personal ({ONE})"),
                    strings(&["example.com", "example.org"]),
                    vec![
                        ("ghost@example.io".into(), "unregistered", strings(&["custom matcher (odd)"])),
                        (
                            "Owner@Example.net".into(),
                            "verified",
                            strings(&[
                                "catch-all of example.com",
                                "hello@example.com",
                                "old@example.com (disabled)",
                                "team@example.org"
                            ])
                        ),
                        ("pending@example.org".into(), "unverified", strings(&["old@example.com (disabled)"])),
                        ("spare@example.net".into(), "verified", vec![]),
                    ]
                ),
            ]
        );
        assert_eq!(inboxes.summary(), "5 inboxes in 2 accounts");
    }

    #[test]
    fn the_summary_counts_domains_not_loaded() {
        let skipped = vec![("example.net".to_string(), "it failed".to_string())];
        let inboxes = group(vec![zone("example.com", TWO, vec![], Value::Null)], &HashMap::new(), skipped);
        assert_eq!(inboxes.summary(), "0 inboxes in 1 account, 1 domain not loaded");
    }

    /// Two domain files in one account and one in another, from a loopback Cloudflare: each
    /// account's inboxes are read once.
    #[test]
    fn every_configured_domain_is_loaded_and_its_account_read_once() {
        let _environment = environment();
        let zones = [
            ("example.com", "a".repeat(32), ONE),
            ("example.org", "b".repeat(32), ONE),
            ("example.dev", "c".repeat(32), TWO),
        ];
        let mut routes = HashMap::new();
        for (domain, id, account) in &zones {
            routes.insert(
                format!("GET /zones/{id}"),
                json!({"id": id, "name": domain, "account": {"id": account, "name": "Work"}}),
            );
            let local = format!("hello@{domain}");
            routes.insert(
                format!("GET /zones/{id}/email/routing/rules?per_page=50&page=1"),
                json!([rule(&local, true, &["owner@example.net"])]),
            );
            routes.insert(format!("GET /zones/{id}/email/routing/rules/catch_all"), Value::Null);
        }
        for account in [ONE, TWO] {
            routes.insert(
                format!("GET /accounts/{account}/email/routing/addresses?per_page=50&page=1"),
                json!([verified("owner@example.net")]),
            );
        }
        let (url, requests) = cloudflare(routes);
        std::env::set_var("CMAIL_CF_API", url);
        let directory = TempDir::new();
        let settings = |(domain, id, _): &(&str, String, &str)| {
            format!("DOMAIN={domain}\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN=synthetic-token\nCF_ZONE_ID={id}\n")
        };
        let path = directory.config(&settings(&zones[0]));
        std::fs::create_dir(directory.0.join("domains")).unwrap();
        let private = |name: &str, text: &str| {
            use std::os::unix::fs::PermissionsExt;
            let own = directory.0.join("domains").join(format!("{name}.env"));
            std::fs::write(&own, text).unwrap();
            std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        for zone in &zones[1..] {
            private(zone.0, &settings(zone));
        }
        // A file that cannot be used is named, and the others still load.
        private("broken.example", "DOMAIN=other.example\n");
        let inboxes = load(&Context::new(&Silent), path).unwrap();
        let used = |names: &[&str]| names.iter().map(|d| format!("hello@{d}")).collect::<Vec<_>>();
        assert_eq!(
            shown(&inboxes),
            [
                (
                    format!("Cloudflare account Work ({ONE})"),
                    strings(&["example.com", "example.org"]),
                    vec![("owner@example.net".into(), "verified", used(&["example.com", "example.org"]))]
                ),
                (
                    format!("Cloudflare account Work ({TWO})"),
                    strings(&["example.dev"]),
                    vec![("owner@example.net".into(), "verified", used(&["example.dev"]))]
                ),
            ]
        );
        assert_eq!(inboxes.skipped.len(), 1, "{:?}", inboxes.skipped);
        assert_eq!(inboxes.skipped[0].0, "broken.example");
        let requests = requests.lock().unwrap();
        assert!(requests.iter().all(|request| request.starts_with("GET ")), "{requests:?}");
        for account in [ONE, TWO] {
            let reads = requests.iter().filter(|request| request.contains(&format!("/accounts/{account}/"))).count();
            assert_eq!(reads, 1, "{account}: {requests:?}");
        }
    }

    /// A domain whose Cloudflare read is refused is named with the token-permission hint the CLI
    /// prints for the same failure; the other domains still load.
    #[test]
    fn a_refused_read_names_the_token_permission_hint_and_the_other_domains_still_load() {
        let _environment = environment();
        let id = |c: char| c.to_string().repeat(32);
        let refused = Reply::Status(
            403,
            json!({"success": false, "errors": [{"code": 10000, "message": "Authentication error"}]}),
        );
        let routes = HashMap::from([
            // example.com's zone read is refused; example.org is healthy.
            (format!("GET /zones/{}", id('a')), vec![refused]),
            (
                format!("GET /zones/{}", id('b')),
                vec![Reply::Result(
                    json!({"id": id('b'), "name": "example.org", "account": {"id": ONE, "name": "Work"}}),
                )],
            ),
            (
                format!("GET /accounts/{ONE}/email/routing/addresses?per_page=50&page=1"),
                vec![Reply::Result(json!([verified("owner@example.net")]))],
            ),
            (format!("GET /zones/{}/email/routing/rules?per_page=50&page=1", id('b')), vec![Reply::Result(json!([]))]),
            (format!("GET /zones/{}/email/routing/rules/catch_all", id('b')), vec![Reply::Result(Value::Null)]),
        ]);
        let (url, _, _) = serving(routes);
        std::env::set_var("CMAIL_CF_API", url);
        let directory = TempDir::new();
        let settings = |domain: &str, zone: char| {
            format!(
                "DOMAIN={domain}\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN=synthetic-token\nCF_ZONE_ID={}\n",
                id(zone)
            )
        };
        let path = directory.config(&settings("example.com", 'a'));
        std::fs::create_dir(directory.0.join("domains")).unwrap();
        let own = directory.0.join("domains").join("example.org.env");
        std::fs::write(&own, settings("example.org", 'b')).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o600)).unwrap();

        let inboxes = load(&Context::new(&Silent), path).unwrap();
        assert_eq!(
            shown(&inboxes),
            [(
                format!("Cloudflare account Work ({ONE})"),
                strings(&["example.org"]),
                vec![("owner@example.net".into(), "verified", vec![])],
            )]
        );
        let detail = "[{\"code\":10000,\"message\":\"Authentication error\"}]";
        let reason = format!(
            "Cloudflare API error: GET /zones/{} (HTTP 403): {detail}\ncheck Zone Resources includes example.com; grant Zone > Zone > Read",
            id('a')
        );
        assert_eq!(inboxes.skipped, [("example.com".to_string(), reason)]);
    }

    #[test]
    fn a_zone_mismatch_names_the_file_that_can_be_fixed() {
        let _environment = environment();
        let directory = TempDir::new();
        let settings = |domain: &str, id: &str| {
            format!("DOMAIN={domain}\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN=synthetic-token\nCF_ZONE_ID={id}\n")
        };
        let default_id = "a".repeat(32);
        let other_id = "b".repeat(32);
        let path = directory.config(&settings("example.com", &default_id));
        let folder = directory.0.join("domains");
        std::fs::create_dir(&folder).unwrap();
        let other = folder.join("example.org.env");
        std::fs::write(&other, settings("example.org", &other_id)).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o600)).unwrap();

        let routes = HashMap::from([
            (
                format!("GET /zones/{default_id}"),
                json!({"id": default_id, "name": "wrong.example", "account": {"id": ONE, "name": "Work"}}),
            ),
            (
                format!("GET /zones/{other_id}"),
                json!({"id": other_id, "name": "wrong.example", "account": {"id": ONE, "name": "Work"}}),
            ),
        ]);
        let (url, _) = cloudflare(routes);
        std::env::set_var("CMAIL_CF_API", url);

        let inboxes = load(&Context::new(&Silent), path).unwrap();
        assert_eq!(inboxes.skipped.len(), 2, "{:?}", inboxes.skipped);
        assert_eq!(inboxes.skipped[0].0, "example.com");
        assert_eq!(
            inboxes.skipped[0].1,
            "zone does not match DOMAIN or returned malformed data; check the Settings screen and the Cloudflare dashboard"
        );
        assert_eq!(inboxes.skipped[1].0, "example.org");
        let expected = format!(
            "zone does not match DOMAIN or returned malformed data; check the configuration file {} and the Cloudflare dashboard",
            other.display()
        );
        assert_eq!(inboxes.skipped[1].1, expected);
        assert!(!inboxes.skipped[1].1.contains("Settings screen"));
    }

    #[test]
    fn a_missing_file_says_what_is_required() {
        let directory = TempDir::new();
        let error = load(&Context::new(&Silent), directory.0.join("missing.env")).unwrap_err();
        assert_eq!(
            describe(&error),
            "DOMAIN and CLOUDFLARE_API_TOKEN on the Settings screen are required; run setup on the Setup screen first"
        );
    }

    /// A missing token names the file that can fix it: the Settings screen for the default file,
    /// which it edits, and the domain's own file for another domain's, which it does not.
    #[test]
    fn a_missing_token_names_the_file_that_can_be_fixed() {
        let _environment = environment();
        let directory = TempDir::new();
        let path = directory.config("DOMAIN=example.com\n");
        let folder = directory.0.join("domains");
        std::fs::create_dir(&folder).unwrap();
        let other = folder.join("example.org.env");
        std::fs::write(&other, "DOMAIN=example.org\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o600)).unwrap();

        let inboxes = load(&Context::new(&Silent), path).unwrap();
        assert_eq!(inboxes.skipped.len(), 2, "{:?}", inboxes.skipped);
        assert_eq!(inboxes.skipped[0].0, "example.com");
        assert_eq!(
            inboxes.skipped[0].1,
            "DOMAIN and CLOUDFLARE_API_TOKEN on the Settings screen are required; run setup on the Setup screen first"
        );
        assert_eq!(inboxes.skipped[1].0, "example.org");
        let expected = format!(
            "DOMAIN and CLOUDFLARE_API_TOKEN in the configuration file {} are required; run setup on the Setup screen first",
            other.display()
        );
        assert_eq!(inboxes.skipped[1].1, expected);
        assert!(!inboxes.skipped[1].1.contains("Settings screen"));
    }
}
