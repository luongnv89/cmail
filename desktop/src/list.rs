//! The data behind the window: the addresses `cmail list` reports, and the inboxes saved for
//! each one, loaded in this process.
//!
//! Only the configuration file counts: exported settings are dropped when the app starts, and
//! [`Config::saved`] ignores the environment too.

use cmail::cloudflare::Cf;
use cmail::config::Config;
use cmail::context::Context;
use cmail::error::{config_error, die, Input, Problem, Result, Step};
use serde_json::Value;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub address: String,
    pub target: String,
    pub enabled: bool,
}

/// An address the Addresses screen can choose to change: where it forwards and what is saved for it.
#[derive(Clone, Debug, PartialEq)]
pub struct Forwarding {
    pub address: String,
    /// Each inbox it forwards to, with `verified`, `unverified` or `unregistered`.
    pub inboxes: Vec<(String, String)>,
    /// The inboxes saved for it in SAVED_INBOXES, to switch between.
    pub saved: Vec<String>,
    /// Whether the core would edit its rule; a no is marked in the panel and not offered.
    pub changeable: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Listing {
    pub domain: String,
    pub rows: Vec<Row>,
    /// None when the domain has no catch-all rule.
    pub catch_all: Option<Row>,
    /// Each address a rule names, once. The catch-all and custom matchers name none.
    pub addresses: Vec<Forwarding>,
}

impl Listing {
    pub fn enabled(&self) -> usize {
        self.rows.iter().filter(|row| row.enabled).count()
    }
}

/// Every address of the domain in the configuration file at `path`, from Cloudflare.
pub fn load(ctx: &Context<'_>, path: PathBuf) -> Result<Listing> {
    let config = Config::saved(path)?;
    required(&config)?;
    let cf = Cf::new(&config)?;
    let zone = cf.zone_id_for_domain(ctx, &config)?;
    let data = cf.list_data(ctx, &zone, config.get("DOMAIN"))?;
    let mut listing = listing(&data).or_else(|_| die("Cloudflare returned a list this app does not understand"))?;
    for forwarding in &mut listing.addresses {
        forwarding.saved = config.saved_inboxes(&forwarding.address);
    }
    Ok(listing)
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
                saved: Vec::new(),
                // The core always sends the verdict; a list without it fails closed.
                changeable: rule["changeable"] == true,
            });
        }
    }
    Ok(Listing { domain, rows, catch_all, addresses })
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
        assert!(listing.addresses.iter().all(|f| f.saved.is_empty()), "saved inboxes come from the file");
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

    #[test]
    fn a_file_without_a_domain_or_token_says_what_is_missing_even_with_both_exported() {
        let _environment = crate::tests::environment();
        std::env::set_var("DOMAIN", "exported.example");
        std::env::set_var("CLOUDFLARE_API_TOKEN", "exported-token");
        let directory = crate::tests::TempDir::new();
        for text in ["", "DOMAIN=example.com\n", "CLOUDFLARE_API_TOKEN=synthetic-token\n"] {
            let path = directory.config(text);
            let prompts = crate::tests::Silent;
            let error = load(&Context::new(&prompts), path).unwrap_err();
            assert_eq!(
                crate::runner::describe(&error),
                "DOMAIN and CLOUDFLARE_API_TOKEN in the configuration file are required; run setup on the Setup screen first",
                "{text:?}"
            );
            assert_eq!(error.code(), 3);
        }
        crate::drop_exported_settings();
    }

    #[test]
    fn the_cli_crate_has_no_gui_dependency() {
        let lock = include_str!("../../Cargo.lock");
        for name in ["egui", "eframe", "winit", "accesskit", "glow", "cmail-app"] {
            assert!(!lock.contains(&format!("name = \"{name}\"")), "{name} is in the CLI's Cargo.lock");
        }
    }
}
