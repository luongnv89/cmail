//! The Inboxes screen: the destination inboxes of every configured domain, grouped by the
//! Cloudflare account that owns the domain. Cloudflare keeps destination addresses per account, so
//! one verification covers every domain in that account. With a domain selected in the sidebar, only
//! its account shows, with the addresses of that domain.
//!
//! The domains are those in `domains.json`, or in the configuration file, and in the files in `domains/` beside it, as
//! `cmail domains list` shows them. The screen only reads: it registers and verifies nothing.

use crate::kept::{self, Part};
use crate::list;
use crate::runner::{describe_for, locked, with_hints};
use crate::site::Site;
use crate::State;
use cmail::cloudflare::{destination, destination_state, nonempty_str, Cf};
use cmail::context::Context;
use cmail::domains::Entry;
use cmail::error::{die, Error, Problem, Result, Step};
use eframe::egui;
use egui::accesskit::Role;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// What forwards to an inbox.
#[derive(Clone, Debug, PartialEq)]
pub struct User {
    /// The domain it is of, which its name does not always tell.
    pub domain: String,
    /// The address, such as `hello@example.com`, or what the rule is for when that is no single address.
    pub name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Inbox {
    pub email: String,
    /// `verified`, `unverified` or `unregistered`, the words of `cmail list`.
    pub state: &'static str,
    /// By name; empty when nothing forwards to it.
    pub used_by: Vec<User>,
}

impl Inbox {
    /// What forwards to it, as the screen shows it. None when nothing does.
    pub fn users(&self) -> Option<String> {
        let mut names: Vec<&str> = self.used_by.iter().map(|user| user.name.as_str()).collect();
        names.dedup(); // custom matchers of two domains can have the same name
        (!names.is_empty()).then(|| names.join(", "))
    }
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

    /// The account of `domain` with every inbox it has, each used only by the addresses of that domain. An inbox that
    /// is not registered there shows only if the domain itself forwards to it.
    fn of(&self, domain: &str) -> Option<Inboxes> {
        let is_its = |account: &&Account| account.domains.iter().any(|name| name == domain);
        let mut account = self.accounts.iter().find(is_its)?.clone();
        account.inboxes.iter_mut().for_each(|inbox| inbox.used_by.retain(|user| user.domain == domain));
        account.inboxes.retain(|inbox| inbox.state != "unregistered" || !inbox.used_by.is_empty());
        Some(Inboxes { accounts: vec![account], skipped: vec![] })
    }
}

/// What the screen shows while `selected` is the domain in the sidebar, or None for all of them.
pub fn shown<'a>(state: &'a State<Inboxes>, selected: Option<&str>) -> State<Cow<'a, Inboxes>> {
    let every = match state {
        State::Loading => return State::Loading,
        State::Failed(error) => return State::Failed(error.clone()),
        State::Loaded(every) => every,
    };
    let Some(domain) = selected else { return State::Loaded(Cow::Borrowed(every)) };
    if let Some(own) = every.of(domain) {
        return State::Loaded(Cow::Owned(own));
    }
    match every.skipped.iter().find(|(name, _)| name == domain) {
        Some((name, reason)) => State::Failed(format!("{name}: {reason}")),
        None => State::Loading, // it is not listed yet
    }
}

/// What one domain adds: its account and its routing rules.
#[derive(Clone)]
struct Zone {
    domain: String,
    account: String,
    account_name: String,
    rules: Vec<Value>,
    catch_all: Value,
}

/// The inboxes that an account has, and when they were read: a domain read later than another one of the same account
/// knows better.
#[derive(Clone)]
struct Listed {
    at: Instant,
    destinations: Arc<Vec<Value>>,
}

/// The inboxes of one account, once a domain has read them.
type OnceRead = Arc<Mutex<Option<Listed>>>;

/// The inboxes of each account, read once for all the domains that are loaded together.
#[derive(Clone, Default)]
pub struct Accounts(Arc<Mutex<HashMap<String, OnceRead>>>);

impl Accounts {
    /// Those of `account`, read with the token of the domain that asks first. When that fails, the next domain tries.
    fn inboxes(&self, ctx: &Context<'_>, cf: &Cf, account: &str) -> Result<Listed> {
        let once: OnceRead = Arc::clone(locked(&self.0).entry(account.to_string()).or_default());
        let mut listed = locked(&once); // the others of this account wait here, and read nothing
        if let Some(listed) = &*listed {
            return Ok(listed.clone());
        }
        let at = Instant::now();
        let read = Listed { at, destinations: Arc::new(cf.addresses(ctx, account, None)?) };
        Ok(listed.insert(read).clone())
    }
}

/// A part of what was read, or why it could not be, with the hints that the read reported, such as the token permission
/// to add.
type Hinted<T> = std::result::Result<T, String>;

/// One domain's rules and the inboxes of its account. Its token can be refused one and not the other.
pub struct Found {
    account: String,
    zone: Hinted<Zone>,
    listed: Hinted<Listed>,
}

/// What reading one domain gave; an error when not even its account is known.
pub type Read = Hinted<Found>;

/// The domain of `entry`, from Cloudflare. `accounts` is shared by the domains that are loaded with it.
pub fn read(ctx: &Context<'_>, entry: &Entry, accounts: &Accounts) -> Read {
    if let Some(reason) = list::invalid(entry) {
        return Err(reason);
    }
    let hinted = |mark: usize, error: Error| with_hints(ctx, mark, describe_for(entry, &error));
    let mark = ctx.warnings_mark();
    let owned = owned(ctx, entry).map_err(|error| hinted(mark, error))?;
    let mark = ctx.warnings_mark();
    let listed = accounts.inboxes(ctx, &owned.cf, &owned.account).map_err(|error| hinted(mark, error));
    let mark = ctx.warnings_mark();
    let account = owned.account.clone();
    let zone = zone(ctx, owned).map_err(|error| hinted(mark, error));
    Ok(Found { account, zone, listed })
}

/// The domains to read again for a reload of `site`: every one that is in its account, or can be as its account is not
/// known. The token of any of them can be the one that lists the inboxes.
pub fn sharing(parts: &HashMap<Site, Read>, site: &Site) -> Vec<Site> {
    let account = |read: &Read| read.as_ref().ok().map(|found| found.account.clone());
    let own = parts.get(site).and_then(account);
    let can_share = |read: &Read| account(read).is_none_or(|account| Some(account) == own);
    parts.iter().filter(|(_, read)| can_share(read)).map(|(site, _)| site.clone()).collect()
}

impl Part for Read {
    type Screen = Inboxes;

    /// A domain that could not be read is named, and the others still show. One whose token cannot list the inboxes of
    /// its account shows those that the token of another domain there has listed.
    fn join(parts: &[(&Site, Option<&Read>)]) -> State<Inboxes> {
        let Some(reads) = kept::all(parts) else { return State::Loading };
        let mut listed: HashMap<String, Listed> = HashMap::new();
        for found in reads.iter().filter_map(|read| read.as_ref().ok()) {
            let Ok(own) = &found.listed else { continue };
            let newest = listed.entry(found.account.clone()).or_insert_with(|| own.clone());
            if own.at > newest.at {
                *newest = own.clone();
            }
        }
        let (mut zones, mut skipped) = (Vec::new(), Vec::new());
        for ((site, _), read) in parts.iter().zip(reads) {
            let zone = read.as_ref().map_err(String::clone).and_then(|found| match &found.listed {
                Err(reason) if !listed.contains_key(&found.account) => Err(reason.clone()),
                _ => found.zone.clone(),
            });
            match zone {
                Ok(zone) => zones.push(zone),
                Err(reason) => skipped.push((site.name(), reason)),
            }
        }
        let destinations = listed.into_iter().map(|(account, listed)| (account, listed.destinations.to_vec()));
        State::Loaded(group(zones, &destinations.collect(), skipped))
    }
}

/// The zone of a domain and the account that owns it.
struct Owned {
    cf: Cf,
    domain: String,
    id: String,
    account: String,
    account_name: String,
}

fn owned(ctx: &Context<'_>, entry: &Entry) -> Result<Owned> {
    let config = entry.config()?;
    list::required(&config)?;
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
    let (account, account_name) =
        (account.to_string(), zone["account"]["name"].as_str().unwrap_or_default().to_string());
    Ok(Owned { cf, domain, id, account, account_name })
}

/// The rules of a domain.
fn zone(ctx: &Context<'_>, owned: Owned) -> Result<Zone> {
    let Owned { cf, domain, id, account, account_name } = owned;
    let rules = cf.rules(ctx, &id)?;
    let catch_all = cf.get(ctx, &format!("/zones/{id}/email/routing/rules/catch_all"))?["result"].clone();
    Ok(Zone { domain, account, account_name, rules, catch_all })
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
            let name = if rule["enabled"] == true { address } else { format!("{address} (disabled)") };
            let user = User { domain: zone.domain.clone(), name };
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
            account.inboxes.iter_mut().for_each(|inbox| inbox.used_by.sort_by(|a, b| a.name.cmp(&b.name)));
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

/// Draw what [`shown`] gave for `selected`: each account with its domains and a table of its inboxes, then the
/// domains that could not be loaded.
pub fn view(ui: &mut egui::Ui, inboxes: &Inboxes, selected: Option<&str>) {
    // Another domain of the account can use an inbox that the selected one does not.
    let unused = selected.map_or_else(|| "no address".into(), |domain| format!("no address of {domain}"));
    ui.label("Cloudflare keeps inboxes per account: one verification covers every domain in that account.");
    for account in &inboxes.accounts {
        ui.add_space(8.0);
        crate::subheading(ui, &account.title());
        ui.label(format!("Domains: {}", account.domains.join(", ")));
        if account.inboxes.is_empty() {
            ui.label("No inboxes");
        } else {
            table(ui, account, &unused);
        }
    }
    crate::not_loaded(ui, &inboxes.skipped);
}

/// The table of the inboxes of `account`; `unused` stands for the addresses of one that has none.
fn table(ui: &mut egui::Ui, account: &Account, unused: &str) {
    let wrapped = |ui: &egui::Ui, text: &str, width: f32| {
        egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Wrap), width, egui::TextStyle::Body)
    };
    let width = |text: &str| wrapped(ui, text, f32::INFINITY).size().x;
    let mono = |text: &str| crate::theme::width(ui, crate::theme::mono(text));
    let emails = account.inboxes.iter().map(|inbox| mono(&inbox.email)).fold(width("Inbox"), f32::max);
    let used = |inbox: &Inbox| match inbox.users() {
        Some(users) => crate::theme::toned(users),
        None => egui::RichText::new(unused).color(crate::theme::MUTED),
    };
    let users = account.inboxes.iter().map(|inbox| width(used(inbox).text())).fold(0.0, f32::max);
    let room = ui.available_width() - width("unregistered") - 2.0 * 24.0;
    let (email_width, used_width) = crate::theme::columns(room, emails, users);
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
            let used = crate::theme::wrapped(ui, used(inbox), used_width).into();
            let email = crate::theme::wrapped(ui, crate::theme::mono(&inbox.email), email_width).into();
            let state = crate::theme::toned(inbox.state).into();
            crate::table_row(ui, index + 1, Role::Cell, [email, state, used]);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kept::tests::read_all;
    use crate::runner::tests::{cloudflare, serving, Reply};
    use crate::site::Home;
    use crate::tests::{environment, Silent, TempDir};
    use serde_json::json;

    /// The Inboxes screen of `home`.
    fn load(ctx: &Context<'_>, home: &Home) -> std::result::Result<Inboxes, String> {
        let accounts = Accounts::default();
        read_all(list::entries(home), |entry| read(ctx, entry, &accounts))
    }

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
        let inbox = |i: &Inbox| {
            (i.email.clone(), i.state, i.used_by.iter().map(|user| user.name.clone()).collect::<Vec<String>>())
        };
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

    /// After a change only its own domain is read again, and the account's inboxes with it.
    #[test]
    fn an_account_shows_the_inboxes_that_were_read_last() {
        let start = Instant::now();
        let found = |domain: &str, after: u64, inboxes: Vec<Value>| -> Read {
            let listed = Listed { at: start + std::time::Duration::from_secs(after), destinations: Arc::new(inboxes) };
            Ok(Found { account: ONE.into(), zone: Ok(zone(domain, ONE, vec![], Value::Null)), listed: Ok(listed) })
        };
        let old = found("example.com", 0, vec![verified("owner@example.net")]);
        let new = found("example.org", 1, vec![verified("owner@example.net"), verified("new@example.net")]);
        let site = Home::from(std::path::PathBuf::from("cmail.env")).shared();
        for parts in [[&old, &new], [&new, &old]] {
            let State::Loaded(inboxes) = Read::join(&parts.map(|part| (&site, Some(part)))) else { panic!() };
            assert_eq!(inboxes.summary(), "2 inboxes in 1 account");
        }
        let one_unread = [(&site, Some(&old)), (&site, None)];
        assert!(matches!(Read::join(&one_unread), State::Loading), "the accounts show once every domain is read");
    }

    /// The token of a domain was changed, and the new one cannot list the account.
    #[test]
    fn an_account_shows_the_inboxes_that_another_domain_has_listed_before() {
        let found = |domain: &str, listed: Hinted<Listed>| -> Read {
            Ok(Found { account: ONE.into(), zone: Ok(zone(domain, ONE, vec![], Value::Null)), listed })
        };
        let listed = Listed { at: Instant::now(), destinations: Arc::new(vec![verified("owner@example.net")]) };
        let (refused, before) = (found("example.com", Err("refused".into())), found("example.org", Ok(listed)));
        let site = Home::from(std::path::PathBuf::from("cmail.env")).shared();
        for parts in [[&refused, &before], [&before, &refused]] {
            let State::Loaded(inboxes) = Read::join(&parts.map(|part| (&site, Some(part)))) else { panic!() };
            assert_eq!(inboxes.summary(), "1 inbox in 1 account");
            assert_eq!(inboxes.accounts[0].domains, ["example.com", "example.org"]);
        }
        let State::Loaded(inboxes) = Read::join(&[(&site, Some(&refused))]) else { panic!() };
        assert_eq!(inboxes.skipped, [(site.name(), "refused".to_string())]);
    }

    #[test]
    fn a_reload_of_one_domain_reads_every_one_that_can_be_in_its_account() {
        let home = Home::from(std::path::PathBuf::from("/does/not/exist/cmail.env"));
        let found = |domain: &str, account: &str| -> Read {
            let zone = zone(domain, account, vec![], Value::Null);
            Ok(Found { account: account.into(), zone: Ok(zone), listed: Err("refused".into()) })
        };
        let parts = HashMap::from([
            (home.site_of("example.com"), found("example.com", ONE)),
            (home.site_of("example.org"), found("example.org", ONE)),
            (home.site_of("example.dev"), found("example.dev", TWO)),
            (home.site_of("example.net"), Err("no answer".into())),
        ]);
        let again = |domain: &str| {
            let sites = sharing(&parts, &home.site_of(domain));
            let mut names: Vec<String> = sites.iter().map(|site| site.domain().to_string()).collect();
            names.sort();
            names
        };
        assert_eq!(again("example.org"), ["example.com", "example.net", "example.org"]);
        assert_eq!(again("example.dev"), ["example.dev", "example.net"]);
        assert_eq!(again("example.net"), ["example.net"]);
    }

    /// The inboxes of example.com and example.org, which have a token each and share an account: `lists` answers when
    /// its inboxes are asked for, in turn, and `rules` when the rules of example.org are.
    fn two_tokens(lists: Vec<Reply>, rules: Reply) -> (Inboxes, usize) {
        let _environment = environment();
        let mut routes = HashMap::new();
        let inboxes = format!("GET /accounts/{ONE}/email/routing/addresses?per_page=50&page=1");
        for (domain, id, rules) in [
            ("example.com", "a", Reply::Result(json!([rule("hello@example.com", true, &["owner@example.net"])]))),
            ("example.org", "b", rules),
        ] {
            let id = id.repeat(32);
            let zone = json!({"id": id, "name": domain, "account": {"id": ONE, "name": "Work"}});
            routes.insert(format!("GET /zones/{id}"), vec![Reply::Result(zone)]);
            routes.insert(format!("GET /zones/{id}/email/routing/rules?per_page=50&page=1"), vec![rules]);
            routes.insert(format!("GET /zones/{id}/email/routing/rules/catch_all"), vec![Reply::Result(Value::Null)]);
        }
        routes.insert(inboxes.clone(), lists);
        let (url, requests, _) = serving(routes);
        std::env::set_var("CMAIL_CF_API", url);
        let directory = TempDir::new();
        let record = |zone: &str, token: &str| json!({"zone_id": zone.repeat(32), "token": token});
        let store =
            json!({"version": 1, "domains": {"example.com": record("a", "one"), "example.org": record("b", "two")}});
        let tokens = "CLOUDFLARE_API_TOKEN__ONE=synthetic-one\nCLOUDFLARE_API_TOKEN__TWO=synthetic-two\n";
        let env = crate::site::tests::split(&directory, tokens, &store);
        let loaded = load(&Context::new(&Silent), &env.into()).unwrap();
        let asked = requests.lock().unwrap().iter().filter(|request| **request == inboxes).count();
        (loaded, asked)
    }

    #[test]
    fn the_token_of_another_domain_is_tried_before_an_account_is_not_loaded() {
        let refused = || Reply::Status(403, json!({"success": false, "errors": [{"code": 10000, "message": "no"}]}));
        let listed = || Reply::Result(json!([verified("owner@example.net")]));
        let rules = || Reply::Result(json!([rule("team@example.org", true, &["owner@example.net"])]));
        let work = |domains: &[&str], users: &[&str]| -> Shown {
            let inbox = ("owner@example.net".into(), "verified", strings(users));
            (format!("Cloudflare account Work ({ONE})"), strings(domains), vec![inbox])
        };

        let (inboxes, asked) = two_tokens(vec![refused(), listed()], rules());
        let both = work(&["example.com", "example.org"], &["hello@example.com", "team@example.org"]);
        assert_eq!((shown(&inboxes), &inboxes.skipped, asked), (vec![both], &vec![], 2));

        // The other domain helps also when its own rules cannot be read.
        let (inboxes, _) = two_tokens(vec![refused(), listed()], refused());
        assert_eq!(shown(&inboxes), [work(&["example.com"], &["hello@example.com"])]);
        assert_eq!(inboxes.skipped.len(), 1, "{:?}", inboxes.skipped);
        let (name, reason) = &inboxes.skipped[0];
        assert!(name == "example.org" && reason.contains("Email Routing Rules"), "{name}: {reason}");
        assert!(!reason.contains("Email Routing Addresses"), "that was the token of example.com: {reason}");

        // No token can: each domain says what its own one needs.
        let (inboxes, asked) = two_tokens(vec![refused()], rules());
        assert_eq!((inboxes.accounts.len(), asked), (0, 2));
        let names: Vec<&str> = inboxes.skipped.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["example.com", "example.org"]);
        for (name, reason) in &inboxes.skipped {
            assert_eq!(reason.matches("grant Account > Email Routing Addresses").count(), 1, "{name}: {reason}");
        }
    }

    #[test]
    fn a_selected_domain_has_the_inboxes_of_its_account_and_only_its_own_addresses() {
        let odd = |inbox: &str| {
            json!({"name": "odd", "enabled": true, "matchers": [{"type": "literal", "field": "subject", "value": "x"}],
                   "actions": [{"type": "forward", "value": [inbox]}]})
        };
        let zones = vec![
            zone(
                "example.com",
                ONE,
                vec![rule("a@example.com", true, &["one@example.net"]), odd("one@example.net")],
                Value::Null,
            ),
            zone(
                "example.org",
                ONE,
                vec![rule("b@example.org", true, &["one@example.net", "ghost@example.io"]), odd("one@example.net")],
                Value::Null,
            ),
            zone("example.dev", TWO, vec![], Value::Null),
        ];
        let listed = vec![verified("one@example.net"), json!({"email": "two@example.net", "verified": null})];
        let failed = ("example.net".to_string(), "it failed".to_string());
        let state = State::Loaded(group(zones, &HashMap::from([(ONE.to_string(), listed)]), vec![failed]));
        let of = |domain: &str| match super::shown(&state, Some(domain)) {
            State::Loaded(own) => {
                assert_eq!((own.accounts.len(), own.skipped.len()), (1, 0), "{domain}");
                let account = shown(&own).remove(0);
                Ok((account.1, account.2))
            }
            State::Failed(error) => Err(error),
            State::Loading => Err("loading".into()),
        };
        let shared = strings(&["example.com", "example.org"]);
        let one = |users: &[&str]| ("one@example.net".to_string(), "verified", strings(users));
        let two = ("two@example.net".to_string(), "unverified", vec![]);
        let com = vec![one(&["a@example.com", "custom matcher (odd)"]), two.clone()];
        assert_eq!(of("example.com"), Ok((shared.clone(), com)), "ghost@example.io is not in the account");
        let ghost = ("ghost@example.io".to_string(), "unregistered", strings(&["b@example.org"]));
        assert_eq!(of("example.org"), Ok((shared, vec![ghost, one(&["b@example.org", "custom matcher (odd)"]), two])));
        assert_eq!(of("example.dev"), Ok((strings(&["example.dev"]), vec![])));
        assert_eq!(of("example.net"), Err("example.net: it failed".into()));
        assert_eq!(of("new.example"), Err("loading".into()), "it is not listed yet");
        // All of them name a matcher that two domains have once, as before.
        let State::Loaded(every) = super::shown(&state, None) else { panic!() };
        let used = every.accounts.iter().flat_map(|account| &account.inboxes).find(|i| i.email == "one@example.net");
        assert_eq!(used.unwrap().users().as_deref(), Some("a@example.com, b@example.org, custom matcher (odd)"));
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
        let inboxes = load(&Context::new(&Silent), &path.into()).unwrap();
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

        let inboxes = load(&Context::new(&Silent), &path.into()).unwrap();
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

        let inboxes = load(&Context::new(&Silent), &path.into()).unwrap();
        assert_eq!(inboxes.skipped.len(), 2, "{:?}", inboxes.skipped);
        assert_eq!(inboxes.skipped[0].0, "example.com");
        assert_eq!(
            inboxes.skipped[0].1,
            "zone does not match DOMAIN or returned malformed data; check the Settings screen and the Cloudflare dashboard"
        );
        assert_eq!(inboxes.skipped[1].0, "example.org");
        let expected = format!(
            "zone does not match DOMAIN or returned malformed data; check the settings for example.org in the configuration file {} and the Cloudflare dashboard",
            other.display()
        );
        assert_eq!(inboxes.skipped[1].1, expected);
        assert!(!inboxes.skipped[1].1.contains("Settings screen"));
    }

    #[test]
    fn a_missing_file_says_what_is_required() {
        let directory = TempDir::new();
        let error = load(&Context::new(&Silent), &directory.0.join("missing.env").into()).unwrap_err();
        assert_eq!(
            error,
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

        let inboxes = load(&Context::new(&Silent), &path.into()).unwrap();
        assert_eq!(inboxes.skipped.len(), 2, "{:?}", inboxes.skipped);
        assert_eq!(inboxes.skipped[0].0, "example.com");
        assert_eq!(
            inboxes.skipped[0].1,
            "DOMAIN and CLOUDFLARE_API_TOKEN on the Settings screen are required; run setup on the Setup screen first"
        );
        assert_eq!(inboxes.skipped[1].0, "example.org");
        let expected = format!(
            "DOMAIN and CLOUDFLARE_API_TOKEN for example.org in the configuration file {} are required; run setup on the Setup screen first",
            other.display()
        );
        assert_eq!(inboxes.skipped[1].1, expected);
        assert!(!inboxes.skipped[1].1.contains("Settings screen"));
    }
}
