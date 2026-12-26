//! The data behind the window: the addresses `cmail list` reports for every configured domain, and
//! the inboxes each can forward to, loaded in this process.
//!
//! Only what is saved counts: exported settings are dropped when the app starts, and [`Entry::config`] ignores the
//! environment too.

use crate::kept::Part;
use crate::runner::{describe_for, sentence_for, with_hints};
use crate::site::{Home, Site};
use cmail::cloudflare::{destination_state, Cf};
use cmail::config::Config;
use cmail::context::Context;
use cmail::domains::{Entry, State as FileState};
use cmail::error::{config_error, die, Input, Problem, Result, Step};
use cmail::style::count;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub address: String,
    pub target: String,
    pub enabled: bool,
}

/// An address the Addresses screen can choose to change: where it forwards.
#[derive(Clone, Debug, PartialEq)]
pub struct Forwarding {
    pub address: String,
    /// Each inbox it forwards to, with `verified`, `unverified` or `unregistered`.
    pub inboxes: Vec<(String, String)>,
    /// Whether the core would edit its rule; a no is marked in the panel and not offered.
    pub changeable: bool,
}

/// The addresses of one domain.
#[derive(Clone, Debug, PartialEq)]
pub struct Listing {
    pub domain: String,
    /// The ID of its Cloudflare account. Every domain there shares the inboxes.
    pub account: String,
    pub rows: Vec<Row>,
    /// None when the domain has no catch-all rule.
    pub catch_all: Option<Row>,
    /// Each address a rule names, once. The catch-all and custom matchers name none.
    pub addresses: Vec<Forwarding>,
    /// Every inbox registered in the domain's Cloudflare account, by name, and whether it is verified.
    pub inboxes: Vec<(String, bool)>,
}

impl Listing {
    pub fn enabled(&self) -> usize {
        self.rows.iter().filter(|row| row.enabled).count()
    }

    /// Whether `inbox` was verified in the domain's account when this was read.
    pub fn has_verified(&self, inbox: &str) -> bool {
        self.inboxes.iter().any(|(email, verified)| *verified && email.eq_ignore_ascii_case(inbox))
    }
}

/// The addresses of every configured domain, the default one first, as `cmail domains list` orders them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listings {
    pub domains: Vec<Listing>,
    /// Each configured domain that could not be loaded, and why.
    pub skipped: Vec<(String, String)>,
}

impl Listings {
    /// The domain, when it is the only one configured: then nothing on the screen needs to name it again.
    pub fn only(&self) -> Option<&Listing> {
        match self.domains.as_slice() {
            [listing] if self.skipped.is_empty() => Some(listing),
            _ => None,
        }
    }

    pub fn title(&self) -> String {
        self.only().map_or_else(|| "Addresses".into(), |listing| listing.domain.clone())
    }

    pub fn summary(&self) -> String {
        let rows = self.domains.iter().map(|listing| listing.rows.len()).sum();
        let enabled: usize = self.domains.iter().map(Listing::enabled).sum();
        let addresses = count(rows, "address", "addresses");
        if self.only().is_some() {
            return format!("{addresses}, {enabled} enabled");
        }
        let mut summary =
            format!("{addresses} in {}, {enabled} enabled", count(self.domains.len(), "domain", "domains"));
        if !self.skipped.is_empty() {
            summary += &format!(", {} not loaded", count(self.skipped.len(), "domain", "domains"));
        }
        summary
    }

    /// Every address that can be chosen, with the domain it is listed for.
    pub fn addresses(&self) -> impl Iterator<Item = (&Listing, &Forwarding)> {
        self.domains.iter().flat_map(|listing| listing.addresses.iter().map(move |forwarding| (listing, forwarding)))
    }
}

/// Why the addresses of a domain could not be read.
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    /// The domain, as the window names it.
    name: String,
    /// It is the domain that commands use without one.
    default: bool,
    reason: String,
    /// [`Failure::reason`] with the hints that the read reported, such as the token permission to add.
    hinted: String,
    /// Every line that the load reported.
    lines: Vec<String>,
}

/// What reading one domain gave.
pub type Read = std::result::Result<Listing, Failure>;

/// Every domain with addresses to read, as `cmail domains list` lists them. An error says what is missing when there is
/// none.
pub fn entries(home: &Home) -> Result<Vec<Entry>> {
    let mut entries = home.entries()?;
    entries.retain(|entry| entry.state != FileState::Unused);
    if entries.is_empty() {
        required(&home.site()?.config()?)?;
    }
    Ok(entries)
}

/// Every address of the domain of `entry`, from Cloudflare.
pub fn read(ctx: &Context<'_>, entry: &Entry) -> Read {
    let mark = ctx.warnings_mark();
    let read = match invalid(entry) {
        Some(reason) => Err(reason),
        None => one(ctx, &entry.into()).map_err(|error| describe_for(entry, &error)),
    };
    read.map_err(|reason| Failure {
        name: name(entry),
        default: entry.default,
        hinted: with_hints(ctx, mark, reason.clone()),
        reason,
        lines: Vec::new(),
    })
}

impl Part for Read {
    type Screen = Listings;

    /// A domain that could not be read is named with the reason, and the others still show; there is no screen when
    /// none could be.
    fn join(parts: &[&Read]) -> std::result::Result<Listings, String> {
        let (mut listings, mut failures) = (Listings::default(), Vec::new());
        for part in parts {
            match part {
                Ok(listing) => listings.domains.push(listing.clone()),
                Err(failure) => {
                    listings.skipped.push((failure.name.clone(), failure.hinted.clone()));
                    failures.push(failure);
                }
            }
        }
        if !listings.domains.is_empty() || failures.is_empty() {
            return Ok(listings);
        }
        let reasons = match failures.as_slice() {
            // Only the default domain: what is wrong with it is what is wrong with the screen.
            [only] if only.default => vec![only.reason.clone()],
            all => all.iter().map(|failure| format!("{}: {}", failure.name, failure.reason)).collect(),
        };
        let lines = failures.iter().flat_map(|failure| failure.lines.clone());
        Err(reasons.into_iter().chain(lines).collect::<Vec<_>>().join("\n"))
    }

    fn reported(&mut self, lines: Vec<String>) {
        if let Err(failure) = self {
            failure.lines = lines;
        }
    }
}

/// How the window names a configured domain; one without a domain name by its file.
pub fn name(entry: &Entry) -> String {
    if entry.domain.is_empty() {
        entry.path.display().to_string()
    } else {
        entry.domain.clone()
    }
}

/// Why commands would refuse the settings of a configured domain, if they would.
pub fn invalid(entry: &Entry) -> Option<String> {
    let reason = || entry.problem.as_ref().map(|problem| sentence_for(entry, problem));
    (entry.state == FileState::Invalid).then(|| reason().unwrap_or_else(|| "the file is not valid".into()))
}

/// Every address of the domain of `site`.
pub fn one(ctx: &Context<'_>, site: &Site) -> Result<Listing> {
    let config = site.config()?;
    required(&config)?;
    let cf = Cf::new(&config)?;
    let zone = cf.zone_id_for_domain(ctx, &config)?;
    let (data, account, destinations) = cf.list_with_destinations(ctx, &zone, config.get("DOMAIN"))?;
    let mut listing = listing(&data).or_else(|_| die("Cloudflare returned a list this app does not understand"))?;
    (listing.account, listing.inboxes) = (account, registered(&destinations));
    Ok(listing)
}

/// Each inbox of an account once, by name, and whether it is verified.
fn registered(destinations: &[Value]) -> Vec<(String, bool)> {
    let emails = destinations.iter().filter_map(|destination| destination["email"].as_str());
    let mut inboxes: Vec<(String, bool)> =
        emails.map(|email| (email.to_string(), destination_state(destinations, email) == "verified")).collect();
    inboxes.sort_by_key(|(email, _)| email.to_ascii_lowercase());
    inboxes.dedup_by(|a, b| a.0.eq_ignore_ascii_case(&b.0));
    inboxes
}

/// A file the app can read Cloudflare with: valid, with a domain and a token.
pub fn required(config: &Config) -> Result<()> {
    config.validate()?;
    if config.get("DOMAIN").is_empty() || config.get("CLOUDFLARE_API_TOKEN").is_empty() {
        return config_error(
            Problem::with(Input::DomainAndToken, "are required").next("; ", "run ").step(Step::Setup).and(" first"),
        );
    }
    Ok(())
}

/// The window's rows from the data of `cmail list --format json`.
fn listing(data: &Value) -> std::result::Result<Listing, ()> {
    let domain = data["domain"].as_str().ok_or(())?.to_string();
    let rules = data["addresses"].as_array().ok_or(())?;
    let rows = rules.iter().map(|rule| row(rule, address(rule))).collect();
    let catch_all = &data["catch_all"];
    let catch_all = catch_all.is_object().then(|| row(catch_all, "catch-all".into()));
    let mut addresses: Vec<Forwarding> = Vec::new();
    for rule in rules {
        let Some(address) = rule["address"].as_str() else { continue };
        if !addresses.iter().any(|known| known.address.eq_ignore_ascii_case(address)) {
            addresses.push(Forwarding {
                address: address.to_string(),
                inboxes: inboxes(rule),
                // The core always sends the verdict; a list without it fails closed.
                changeable: rule["changeable"] == true,
            });
        }
    }
    Ok(Listing { domain, account: String::new(), rows, catch_all, addresses, inboxes: Vec::new() })
}

/// Every inbox the rule's forward actions send to, with its state.
fn inboxes(rule: &Value) -> Vec<(String, String)> {
    let actions = rule["actions"].as_array().map(Vec::as_slice).unwrap_or_default();
    let forwards = actions.iter().filter(|action| action["type"] == "forward");
    let destinations =
        forwards.flat_map(|action| action["destinations"].as_array().map(Vec::as_slice).unwrap_or_default());
    let field = |d: &Value, key: &str| d[key].as_str().unwrap_or_default().to_string();
    destinations.map(|d| (field(d, "email"), field(d, "state"))).collect()
}

fn row(rule: &Value, address: String) -> Row {
    Row { address, target: targets(&rule["actions"]), enabled: rule["enabled"] == true }
}

fn address(rule: &Value) -> String {
    match rule["address"].as_str() {
        Some(address) => address.to_string(),
        None => format!("custom matcher ({})", rule["name"].as_str().unwrap_or("")),
    }
}

/// The same words as the CLI's `cmail list` table.
fn targets(actions: &Value) -> String {
    let actions = actions.as_array().map(Vec::as_slice).unwrap_or_default();
    if actions.is_empty() {
        return "no action".into();
    }
    actions.iter().map(target).collect::<Vec<_>>().join("; ")
}

fn target(action: &Value) -> String {
    let kind = action["type"].as_str().unwrap_or("unknown");
    if kind != "forward" {
        let values: Vec<&str> = action["value"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        return format!("{kind} {}", values.join(", ")).trim_end().to_string();
    }
    let destinations = action["destinations"].as_array().map(Vec::as_slice).unwrap_or_default();
    if destinations.is_empty() {
        return "forward (no destination)".into();
    }
    let shown = |d: &Value| format!("{} ({})", d["email"].as_str().unwrap_or(""), d["state"].as_str().unwrap_or(""));
    destinations.iter().map(shown).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::drop_exported_settings;
    use crate::kept::tests::read_all;
    use crate::runner::tests::{recording, ACCOUNT};
    use crate::site::tests::split;
    use crate::tests::{environment, Silent, TempDir};
    use serde_json::json;
    use std::collections::HashMap;
    use std::path::PathBuf;

    /// What `cmail list --format json` puts in `data`. The `changeable` verdicts match what the
    /// core computes for these shapes: a worker action, two destinations and no address are refused.
    pub const SAMPLE: &str = r#"{"domain":"example.com","addresses":[
        {"address":"bot@example.com","enabled":true,"changeable":false,"actions":[{"type":"worker","value":["parser"]}]},
        {"address":"contact@example.com","enabled":false,"changeable":false,"actions":[{"type":"forward","destinations":[
            {"email":"pending@example.org","state":"unverified"},{"email":"ghost@example.io","state":"unregistered"}]}]},
        {"address":"hello@example.com","enabled":true,"changeable":true,"actions":[{"type":"forward","destinations":[
            {"email":"owner@example.net","state":"verified"}]}]},
        {"address":null,"name":"odd rule","enabled":true,"changeable":false,"actions":[]}],
        "catch_all":{"enabled":false,"actions":[{"type":"drop","value":[]}]}}"#;

    /// The screen of a single configured domain.
    impl From<Listing> for Listings {
        fn from(listing: Listing) -> Listings {
            Listings { domains: vec![listing], skipped: Vec::new() }
        }
    }

    /// The Addresses screen of `home`.
    pub fn load(ctx: &Context<'_>, home: &Home) -> std::result::Result<Listings, String> {
        read_all(entries(home), |entry| read(ctx, entry))
    }

    pub fn parse(json: &str) -> Listing {
        listing(&serde_json::from_str(json).unwrap()).unwrap()
    }

    #[test]
    fn parses_every_address_its_target_and_state() {
        let listing = parse(SAMPLE);
        let rows: Vec<_> = listing.rows.iter().map(|r| (r.address.as_str(), r.target.as_str(), r.enabled)).collect();
        assert_eq!(
            rows,
            [
                ("bot@example.com", "worker parser", true),
                ("contact@example.com", "pending@example.org (unverified), ghost@example.io (unregistered)", false),
                ("hello@example.com", "owner@example.net (verified)", true),
                ("custom matcher (odd rule)", "no action", true),
            ]
        );
        assert_eq!((listing.domain.as_str(), listing.enabled()), ("example.com", 3));
        assert_eq!(listing.catch_all, Some(Row { address: "catch-all".into(), target: "drop".into(), enabled: false }));
    }

    #[test]
    fn each_address_a_rule_names_has_its_inboxes_and_their_state() {
        let listing = parse(SAMPLE);
        let shown: Vec<_> = listing.addresses.iter().map(|f| (f.address.as_str(), f.inboxes.clone())).collect();
        let inbox = |email: &str, state: &str| (email.to_string(), state.to_string());
        assert_eq!(
            shown,
            [
                ("bot@example.com", vec![]),
                (
                    "contact@example.com",
                    vec![inbox("pending@example.org", "unverified"), inbox("ghost@example.io", "unregistered")]
                ),
                ("hello@example.com", vec![inbox("owner@example.net", "verified")]),
            ],
            "the catch-all and the custom matcher name no address"
        );
    }

    #[test]
    fn each_address_carries_whether_the_core_would_edit_its_rule() {
        let listing = parse(SAMPLE);
        let shown: Vec<_> = listing.addresses.iter().map(|f| (f.address.as_str(), f.changeable)).collect();
        assert_eq!(
            shown,
            [("bot@example.com", false), ("contact@example.com", false), ("hello@example.com", true)],
            "a worker action and two destinations are refused; one forward to one inbox is not"
        );
    }

    #[test]
    fn an_address_without_the_verdict_reads_as_not_changeable() {
        // The core always sends the verdict, so a list without it fails closed rather than offering.
        let json = SAMPLE.replace(r#""changeable":true,"#, "");
        let listing = parse(&json);
        assert!(listing.addresses.iter().all(|f| !f.changeable), "{listing:?}");
    }

    #[test]
    fn an_address_named_by_two_rules_is_chosen_once() {
        let json = SAMPLE.replace(r#""address":"bot@example.com""#, r#""address":"Hello@example.com""#);
        let listing = parse(&json);
        let addresses: Vec<_> = listing.addresses.iter().map(|f| f.address.as_str()).collect();
        assert_eq!(addresses, ["Hello@example.com", "contact@example.com"]);
        assert_eq!(listing.rows.len(), 4, "the table still shows both rules");
    }

    #[test]
    fn a_forward_without_a_destination_is_named() {
        let rule = r#"{"type":"forward","destinations":[]}"#;
        assert_eq!(target(&serde_json::from_str(rule).unwrap()), "forward (no destination)");
        let json = SAMPLE.replace(r#"{"email":"owner@example.net","state":"verified"}"#, "");
        assert_eq!(parse(&json).rows[2].target, "forward (no destination)");
    }

    #[test]
    fn rule_names_keep_quotes_markup_and_non_ascii() {
        let json = SAMPLE.replace("odd rule", r#"Zoë's \"sales\" <b>&amp;</b> 東京"#);
        assert_eq!(parse(&json).rows[3].address, r#"custom matcher (Zoë's "sales" <b>&amp;</b> 東京)"#);
    }

    #[test]
    fn rejects_data_it_does_not_know() {
        for text in ["{}", "[]", r#"{"domain":"example.com"}"#, r#"{"addresses":[]}"#, r#"{"domain":1,"addresses":[]}"#]
        {
            assert!(listing(&serde_json::from_str(text).unwrap()).is_err(), "{text}");
        }
    }

    /// example.com in the app's file and `own` files in `domains/` beside it, each with its text.
    fn files(directory: &TempDir, own: &[(&str, String)]) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = directory.config(&settings("example.com", 'a'));
        std::fs::create_dir(directory.0.join("domains")).unwrap();
        for (domain, text) in own {
            let file = directory.0.join("domains").join(format!("{domain}.env"));
            std::fs::write(&file, text).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        path
    }

    fn settings(domain: &str, zone: char) -> String {
        let zone = zone.to_string().repeat(32);
        format!(
            "DOMAIN={domain}\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN=synthetic-token\n\
             CF_ZONE_ID={zone}\n"
        )
    }

    /// Cloudflare's answers for `domain`: hello@ forwards to owner@example.net, and there is no catch-all.
    fn zone(domain: &str, zone: char) -> Vec<(String, Value)> {
        let id = zone.to_string().repeat(32);
        let rule = json!({"id": "r1", "name": "fwd", "enabled": true,
            "matchers": [{"type": "literal", "field": "to", "value": format!("hello@{domain}")}],
            "actions": [{"type": "forward", "value": ["owner@example.net"]}]});
        vec![
            (format!("GET /zones/{id}"), json!({"id": id, "name": domain, "account": {"id": ACCOUNT}})),
            (format!("GET /zones/{id}/email/routing/rules?per_page=50&page=1"), json!([rule])),
            (format!("GET /zones/{id}/email/routing/rules/catch_all"), Value::Null),
            (
                format!("GET /accounts/{ACCOUNT}/email/routing/addresses?per_page=50&page=1"),
                json!([
                    {"email": "Waiting@example.net", "verified": null},
                    {"email": "owner@example.net", "verified": "2026-01-01T00:00:00Z"},
                ]),
            ),
        ]
    }

    #[test]
    fn every_configured_domain_is_listed_with_its_inboxes_and_a_broken_one_is_named() {
        let _environment = environment();
        drop_exported_settings();
        let routes: HashMap<_, _> = zone("example.com", 'a').into_iter().chain(zone("example.org", 'c')).collect();
        let (url, requests, _) = recording(routes);
        std::env::set_var("CMAIL_CF_API", url);
        let directory = TempDir::new();
        let own = [
            ("example.org", settings("example.org", 'c')),
            ("broken.example", "DOMAIN=other.example\n".into()),
            // The app's file is for this domain and is used instead: it is neither listed twice nor a failure.
            ("example.com", settings("example.com", 'd')),
        ];
        let listings = load(&Context::new(&Silent), &files(&directory, &own).into()).unwrap();
        let shown: Vec<_> =
            listings.addresses().map(|(listing, f)| (listing.domain.as_str(), f.address.as_str())).collect();
        assert_eq!(shown, [("example.com", "hello@example.com"), ("example.org", "hello@example.org")]);
        for listing in &listings.domains {
            assert_eq!(
                listing.inboxes,
                [("owner@example.net".to_string(), true), ("Waiting@example.net".into(), false)]
            );
        }
        let skipped: Vec<_> = listings.skipped.iter().map(|(domain, _)| domain.as_str()).collect();
        assert_eq!(skipped, ["broken.example"]);
        assert_eq!(listings.title(), "Addresses");
        assert_eq!(listings.summary(), "2 addresses in 2 domains, 2 enabled, 1 domain not loaded");
        assert!(requests.lock().unwrap().iter().all(|request| request.starts_with("GET ")));
    }

    #[test]
    fn a_load_that_reads_no_domain_fails_and_names_each_one() {
        let _environment = environment();
        drop_exported_settings();
        let (url, _, _) = recording(HashMap::new());
        std::env::set_var("CMAIL_CF_API", url);
        let directory = TempDir::new();
        let path = files(&directory, &[("example.org", settings("example.org", 'c'))]);
        let error = load(&Context::new(&Silent), &path.into()).unwrap_err();
        let lines: Vec<_> = error.lines().collect();
        assert_eq!(lines.len(), 2, "{error}");
        assert!(lines[0].starts_with("example.com: ") && lines[1].starts_with("example.org: "), "{error}");
    }

    #[test]
    fn a_file_without_a_domain_or_token_says_what_is_missing_even_with_both_exported() {
        let _environment = crate::tests::environment();
        std::env::set_var("DOMAIN", "exported.example");
        std::env::set_var("CLOUDFLARE_API_TOKEN", "exported-token");
        let directory = crate::tests::TempDir::new();
        for text in ["", "DOMAIN=example.com\n", "CLOUDFLARE_API_TOKEN=synthetic-token\n"] {
            let path = directory.config(text);
            let prompts = crate::tests::Silent;
            let error = load(&Context::new(&prompts), &path.clone().into()).unwrap_err();
            assert_eq!(
                error,
                "DOMAIN and CLOUDFLARE_API_TOKEN on the Settings screen are required; run setup on the Setup screen first",
                "{text:?}"
            );
            assert_eq!(required(&Config::saved(path).unwrap()).unwrap_err().code(), 3);
        }
        crate::drop_exported_settings();
    }

    /// One domain in `domains.json` is what one file was: the screen is about it, also for what is wrong with it.
    #[test]
    fn the_only_domain_in_domains_json_is_listed_as_the_one_of_a_file() {
        let _environment = environment();
        drop_exported_settings();
        let (url, _, _) = recording(zone("example.com", 'a').into_iter().collect());
        std::env::set_var("CMAIL_CF_API", url);
        std::env::set_var("DOMAIN", "exported.example");
        let directory = TempDir::new();
        let record = json!({"destination": "owner@example.net", "addresses": ["hello"], "zone_id": "a".repeat(32)});
        let store = json!({"version": 1, "domains": {"example.com": record}});
        let env = split(&directory, "CLOUDFLARE_API_TOKEN=synthetic-token\n", &store);
        let listings = load(&Context::new(&Silent), &env.clone().into()).unwrap();
        assert_eq!((listings.title(), listings.summary()), ("example.com".into(), "1 address, 1 enabled".into()));

        std::fs::write(&env, "").unwrap();
        let error = load(&Context::new(&Silent), &env.into()).unwrap_err();
        assert_eq!(
            error,
            "DOMAIN and CLOUDFLARE_API_TOKEN on the Settings screen are required; run setup on the Setup screen first"
        );
    }

    #[test]
    fn the_cli_crate_has_no_gui_dependency() {
        let lock = include_str!("../../Cargo.lock");
        for name in ["egui", "eframe", "winit", "accesskit", "glow", "cmail-app"] {
            assert!(!lock.contains(&format!("name = \"{name}\"")), "{name} is in the CLI's Cargo.lock");
        }
    }
}
