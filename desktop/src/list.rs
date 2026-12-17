//! The data behind the window: `cmail list --format json`, run as a child process.
//!
//! The CLI reads the config and calls Cloudflare; this process never reads the config or a token.

use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub address: String,
    pub target: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Listing {
    pub domain: String,
    pub rows: Vec<Row>,
    /// None when the domain has no catch-all rule.
    pub catch_all: Option<Row>,
}

impl Listing {
    pub fn enabled(&self) -> usize {
        self.rows.iter().filter(|row| row.enabled).count()
    }
}

/// How to run the CLI.
#[derive(Clone, Debug)]
pub struct Cli {
    pub program: PathBuf,
    pub config: Option<PathBuf>,
    /// For checks: the loopback API to use. Nothing else of the environment reaches the CLI then,
    /// because exported settings such as CLOUDFLARE_API_TOKEN win over the config file.
    pub check_api: Option<String>,
}

/// Run the CLI and parse its answer. The error is what the CLI printed, ready to show.
pub fn load(cli: &Cli) -> Result<Listing, String> {
    let mut command = Command::new(&cli.program);
    command.args(["list", "--format", "json"]).stdin(Stdio::null());
    if let Some(config) = &cli.config {
        command.arg("--config").arg(config);
    }
    match &cli.check_api {
        Some(api) => command.env_clear().env("CMAIL_CF_API", api),
        // Forced colors would put escape codes into the message shown in the window.
        None => command.env_remove("FORCE_COLOR").env_remove("CLICOLOR_FORCE"),
    };
    let output = command.output().map_err(|error| format!("could not run {}: {error}", cli.program.display()))?;
    if output.status.success() {
        return parse(&output.stdout);
    }
    let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(if message.is_empty() { format!("cmail list failed ({})", output.status) } else { message })
}

pub fn parse(json: &[u8]) -> Result<Listing, String> {
    let unexpected = || "cmail list returned an answer this app does not understand".to_string();
    let envelope: Value = serde_json::from_slice(json).map_err(|_| unexpected())?;
    if envelope["schema_version"] != 1 || envelope["command"] != "list" {
        return Err(unexpected());
    }
    let data = &envelope["data"];
    let domain = data["domain"].as_str().ok_or_else(unexpected)?.to_string();
    let rows = data["addresses"].as_array().ok_or_else(unexpected)?;
    let rows = rows.iter().map(|rule| row(rule, address(rule))).collect();
    let catch_all = &data["catch_all"];
    let catch_all = catch_all.is_object().then(|| row(catch_all, "catch-all".into()));
    Ok(Listing { domain, rows, catch_all })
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

    pub const SAMPLE: &str = r#"{"schema_version":1,"command":"list","data":{"domain":"example.com","addresses":[
        {"address":"bot@example.com","enabled":true,"actions":[{"type":"worker","value":["parser"]}]},
        {"address":"contact@example.com","enabled":false,"actions":[{"type":"forward","destinations":[
            {"email":"pending@example.org","state":"unverified"},{"email":"ghost@example.io","state":"unregistered"}]}]},
        {"address":"hello@example.com","enabled":true,"actions":[{"type":"forward","destinations":[
            {"email":"owner@example.net","state":"verified"}]}]},
        {"address":null,"name":"odd rule","enabled":true,"actions":[]}],
        "catch_all":{"enabled":false,"actions":[{"type":"drop","value":[]}]}}}"#;

    #[test]
    fn parses_every_address_its_target_and_state() {
        let listing = parse(SAMPLE.as_bytes()).unwrap();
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
    fn a_forward_without_a_destination_is_named() {
        let rule = r#"{"type":"forward","destinations":[]}"#;
        assert_eq!(target(&serde_json::from_str(rule).unwrap()), "forward (no destination)");
        let json = SAMPLE.replace(r#"{"email":"owner@example.net","state":"verified"}"#, "");
        assert_eq!(parse(json.as_bytes()).unwrap().rows[2].target, "forward (no destination)");
    }

    #[test]
    fn a_cli_that_fails_without_a_message_gets_one() {
        let error = load(&Cli { program: "false".into(), config: None, check_api: None }).unwrap_err();
        assert_eq!(error, "cmail list failed (exit status: 1)");
    }

    #[test]
    fn rule_names_keep_quotes_markup_and_non_ascii() {
        let json = SAMPLE.replace("odd rule", r#"Zoë's \"sales\" <b>&amp;</b> 東京"#);
        let listing = parse(json.as_bytes()).unwrap();
        assert_eq!(listing.rows[3].address, r#"custom matcher (Zoë's "sales" <b>&amp;</b> 東京)"#);
    }

    #[test]
    fn rejects_an_answer_it_does_not_know() {
        for text in ["", "{}", "not json", &SAMPLE.replace("\"schema_version\":1", "\"schema_version\":2")] {
            assert!(parse(text.as_bytes()).is_err(), "{text}");
        }
    }

    #[test]
    fn a_missing_cli_is_an_error_to_show() {
        let error = load(&Cli { program: "/does/not/exist/cmail".into(), config: None, check_api: None }).unwrap_err();
        assert!(error.starts_with("could not run /does/not/exist/cmail"), "{error}");
    }

    #[test]
    fn the_cli_crate_has_no_gui_dependency() {
        let lock = include_str!("../../Cargo.lock");
        for name in ["egui", "eframe", "winit", "accesskit", "glow", "cmail-app"] {
            assert!(!lock.contains(&format!("name = \"{name}\"")), "{name} is in the CLI's Cargo.lock");
        }
    }
}
