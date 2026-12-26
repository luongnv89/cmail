//! The Domains screen: every configured domain, its setup state, its Cloudflare zone and Email
//! Routing, and what needs attention.
//!
//! The domains are those in `domains.json`, or in the configuration file, and in the files in `domains/` beside it, as
//! `cmail domains list` shows them, one row each. The zone and routing words are those of
//! `cmail status`. A domain whose Cloudflare data cannot be read shows why in its own row, and the
//! others still show. The screen only reads.

use crate::kept::{self, Part};
use crate::runner::{describe_for, sentence_for, with_hints};
use crate::site::{Home, Site};
use crate::theme::{toned, Tone};
use crate::State;
use cmail::cloudflare::{nonempty_str, Cf};
use cmail::context::Context;
use cmail::domains::{Entry, State as Setup};
use cmail::error::{die, Error, Problem, Result, Step};
use eframe::egui;
use egui::accesskit::Role;

/// What one Cloudflare read gave.
#[derive(Clone, Debug, PartialEq)]
pub enum Lookup<T> {
    /// Not read: the file cannot be used to read Cloudflare, or the read it depends on failed.
    Skipped,
    Found(T),
    /// Why the read failed.
    Failed(String),
}

/// Email Routing of a zone: whether it is enabled, and Cloudflare's status, `unknown` when it gave none.
#[derive(Clone, Debug, PartialEq)]
pub struct Routing {
    pub enabled: bool,
    pub status: String,
}

/// One configuration file, as `cmail domains list` lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// `(no domain)` when the default file has no valid `DOMAIN`.
    pub domain: String,
    /// The default file, rather than a domain's own.
    pub default: bool,
    pub setup: Setup,
    /// Why the setup is not ready; empty when it is.
    pub problem: String,
    /// The zone's status, such as `active` or `pending`.
    pub zone: Lookup<String>,
    pub routing: Lookup<Routing>,
}

impl Row {
    pub fn name(&self) -> String {
        if self.default {
            format!("{} (default)", self.domain)
        } else {
            self.domain.clone()
        }
    }

    pub fn zone_text(&self) -> String {
        match &self.zone {
            Lookup::Skipped => "not read".into(),
            Lookup::Found(status) => status.clone(),
            Lookup::Failed(_) => "could not read".into(),
        }
    }

    pub fn routing_text(&self) -> String {
        match &self.routing {
            Lookup::Skipped => "not read".into(),
            Lookup::Found(Routing { enabled, status }) => {
                format!("{} ({status})", if *enabled { "enabled" } else { "disabled" })
            }
            Lookup::Failed(_) => "could not read".into(),
        }
    }

    /// What needs attention, as `cmail domains list` and `cmail status` would mark it: a file that
    /// is not ready, a zone that is not active, routing that is disabled, and every failed read.
    ///
    /// An unused file needs nothing: the default file serves its domain, and that file has a row of
    /// its own. Its reason still shows, in [`Row::attention_text`].
    pub fn attention(&self) -> Vec<String> {
        let mut attention = Vec::new();
        if !self.problem.is_empty() && self.setup != Setup::Unused {
            attention.push(self.problem.clone());
        }
        match &self.zone {
            Lookup::Found(status) if status != "active" => attention.push(format!("the zone is {status}")),
            Lookup::Failed(reason) => attention.push(reason.clone()),
            _ => {}
        }
        match &self.routing {
            Lookup::Found(Routing { enabled: false, .. }) => attention.push("Email Routing is disabled".into()),
            Lookup::Failed(reason) => attention.push(reason.clone()),
            _ => {}
        }
        attention
    }

    /// The Needs attention cell.
    pub fn attention_text(&self) -> String {
        match self.attention() {
            attention if !attention.is_empty() => attention.join("; "),
            _ if self.problem.is_empty() => "nothing".into(),
            _ => format!("nothing ({})", self.problem),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Overview {
    pub rows: Vec<Row>,
}

impl Overview {
    pub fn summary(&self) -> String {
        let needing = self.rows.iter().filter(|row| !row.attention().is_empty()).count();
        let domains = if self.rows.len() == 1 { "domain" } else { "domains" };
        let needs = if needing == 1 { "needs" } else { "need" };
        format!("{} {domains}, {needing} {needs} attention", self.rows.len())
    }
}

/// Every configured domain, with the files that are not used. An error says what is missing when there is none.
pub fn entries(home: &Home) -> Result<Vec<Entry>> {
    let entries = home.entries()?;
    if entries.is_empty() {
        // No file at all: say what the addresses screen says.
        crate::list::required(&home.site()?.config()?)?;
    }
    Ok(entries)
}

impl Part for Row {
    type Screen = Overview;

    fn join(parts: &[(&Site, Option<&Row>)]) -> State<Overview> {
        let rows = kept::all(parts).map(|rows| rows.into_iter().cloned().collect());
        rows.map_or(State::Loading, |rows| State::Loaded(Overview { rows }))
    }
}

/// Put `fresh` rows in place of the rows of the same domains. A file that is not used keeps its row: it can have the
/// name of the domain that is used instead.
pub fn merge<'a>(rows: impl Iterator<Item = &'a mut Row>, fresh: &[Row]) {
    for row in rows.filter(|row| row.setup != Setup::Unused) {
        if let Some(new) = fresh.iter().find(|new| new.name() == row.name()) {
            row.clone_from(new);
        }
    }
}

/// Each domain `wanted` picks by name among those that the screen reads Cloudflare for, read as [`row`] reads
/// them. The others are not read.
pub fn reread(ctx: &Context<'_>, home: &Home, wanted: impl Fn(&str) -> bool) -> Result<Vec<Row>> {
    let entries = home.entries()?;
    let readable = |entry: &&Entry| matches!(entry.state, Setup::Ready | Setup::Incomplete) && !entry.domain.is_empty();
    Ok(entries.iter().filter(readable).filter(|entry| wanted(&entry.domain)).map(|entry| row(ctx, entry)).collect())
}

/// The setup state, zone and routing of one domain. One that cannot be read says why in its own row.
pub fn row(ctx: &Context<'_>, entry: &Entry) -> Row {
    let (zone, routing) = read(ctx, entry);
    Row {
        domain: if entry.domain.is_empty() { "(no domain)".into() } else { entry.domain.clone() },
        default: entry.default,
        setup: entry.state,
        problem: entry.problem.as_ref().map(|problem| sentence_for(entry, problem)).unwrap_or_default(),
        zone,
        routing,
    }
}

/// The zone and routing of a file that can read Cloudflare. Routing is read only once the zone is
/// known to be the file's `DOMAIN`, so it is never another zone's; a routing read that fails
/// still leaves the zone's status. A read that fails keeps the hints the run reported for it,
/// such as the token permission to add, as the CLI prints them.
fn read(ctx: &Context<'_>, entry: &Entry) -> (Lookup<String>, Lookup<Routing>) {
    if !matches!(entry.state, Setup::Ready | Setup::Incomplete) {
        return (Lookup::Skipped, Lookup::Skipped);
    }
    let config = match entry.config() {
        Ok(config) => config,
        Err(error) => return (Lookup::Failed(describe_for(entry, &error)), Lookup::Skipped),
    };
    // A file without a domain or token is incomplete, and its setup problem says so.
    if crate::list::required(&config).is_err() {
        return (Lookup::Skipped, Lookup::Skipped);
    }
    let mark = ctx.warnings_mark();
    let found = Cf::new(&config).and_then(|cf| Ok((cf.zone_id_for_domain(ctx, &config)?, cf)));
    let (id, cf) = match found {
        Ok(found) => found,
        Err(error) => return (failed(ctx, mark, entry, &error), Lookup::Skipped),
    };
    match zone(ctx, &cf, &id, config.get("DOMAIN")) {
        Ok(status) => {
            let routing = match routing(ctx, &cf, &id) {
                Ok(routing) => Lookup::Found(routing),
                Err(error) => failed(ctx, mark, entry, &error),
            };
            (Lookup::Found(status), routing)
        }
        Err(error) => (failed(ctx, mark, entry, &error), Lookup::Skipped),
    }
}

/// A read that failed, with the hints the run reported for it since `mark`.
fn failed<T>(ctx: &Context<'_>, mark: usize, entry: &Entry, error: &Error) -> Lookup<T> {
    Lookup::Failed(with_hints(ctx, mark, describe_for(entry, error)))
}

/// The zone's status, checked as `cmail status` checks it.
fn zone(ctx: &Context<'_>, cf: &Cf, id: &str, domain: &str) -> Result<String> {
    let zone = cf.get(ctx, &format!("/zones/{id}"))?;
    let zone = &zone["result"];
    match zone["status"].as_str().filter(|_| zone["name"].as_str() == Some(domain)) {
        Some(status) => Ok(status.to_string()),
        None => die(Problem::new("zone does not match DOMAIN or returned malformed data")
            .next("; ", "check ")
            .step(Step::Settings)
            .and(" and the Cloudflare dashboard")),
    }
}

fn routing(ctx: &Context<'_>, cf: &Cf, id: &str) -> Result<Routing> {
    let routing = cf.get(ctx, &format!("/zones/{id}/email/routing"))?;
    let Some(enabled) = routing["result"]["enabled"].as_bool() else {
        return die("Cloudflare returned invalid Email Routing state");
    };
    let status = nonempty_str(&routing["result"]["status"]).unwrap_or("unknown").to_string();
    Ok(Routing { enabled, status })
}

/// Draw the loaded screen: a table of every configured domain.
pub fn view(ui: &mut egui::Ui, overview: &Overview) {
    ui.label("Each configuration file that cmail domains list shows, with its zone and Email Routing.");
    ui.add_space(8.0);
    // Grid cells do not wrap; what needs attention gets the width the other columns leave.
    let wrapped = |ui: &egui::Ui, text: &str, width: f32| {
        egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Wrap), width, egui::TextStyle::Body)
    };
    let width = |text: &str| wrapped(ui, text, f32::INFINITY).size().x;
    let widest = |title: &str, texts: Vec<String>| texts.iter().map(|text| width(text)).fold(width(title), f32::max);
    let rows = &overview.rows;
    let fixed = widest("Domain", rows.iter().map(Row::name).collect())
        + widest("Setup", rows.iter().map(|row| row.setup.as_str().to_string()).collect())
        + widest("Zone", rows.iter().map(Row::zone_text).collect())
        + widest("Email Routing", rows.iter().map(Row::routing_text).collect());
    let attention_width = (ui.available_width() - fixed - 4.0 * 24.0).max(160.0);
    let grid = egui::Grid::new("domains").num_columns(5).spacing([24.0, 8.0]);
    grid.show(ui, |ui| {
        ui.ctx().accesskit_node_builder(ui.unique_id(), |node| {
            node.set_role(Role::Table);
            node.set_label("Configured domains");
            node.set_row_count(rows.len() + 1);
            node.set_column_count(5);
        });
        let titles = ["Domain", "Setup", "Zone", "Email Routing", "Needs attention"]
            .map(|title| crate::theme::strong(title).into());
        crate::table_row(ui, 0, Role::ColumnHeader, titles);
        for (index, row) in rows.iter().enumerate() {
            // What needs attention is amber; "nothing" is gray.
            let attention = row.attention_text();
            let tone = if attention.starts_with("nothing") { Tone::Quiet } else { Tone::Warn };
            let attention = egui::RichText::new(attention).color(tone.color());
            let cells = [
                row.name().into(),
                toned(row.setup.as_str()).into(),
                toned(row.zone_text()).into(),
                toned(row.routing_text()).into(),
                crate::theme::wrapped(ui, attention, attention_width).into(),
            ];
            crate::table_row(ui, index + 1, Role::Cell, cells);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kept::tests::read_all;
    use crate::runner::tests::{cloudflare, serving, Reply};
    use crate::tests::{environment, Silent, TempDir};
    use serde_json::json;
    use std::collections::HashMap;

    /// The Domains screen of `home`.
    fn load(ctx: &Context<'_>, home: &Home) -> std::result::Result<Overview, String> {
        read_all(entries(home), |entry| super::row(ctx, entry))
    }

    fn row(setup: Setup, problem: &str, zone: Lookup<String>, routing: Lookup<Routing>) -> Row {
        Row { domain: "example.com".into(), default: false, setup, problem: problem.into(), zone, routing }
    }

    fn found(status: &str) -> Lookup<String> {
        Lookup::Found(status.into())
    }

    fn routing(enabled: bool) -> Lookup<Routing> {
        Lookup::Found(Routing { enabled, status: "ready".into() })
    }

    #[test]
    fn what_needs_attention_follows_cmail_status_and_domains_list() {
        let healthy = row(Setup::Ready, "", found("active"), routing(true));
        assert_eq!(healthy.attention(), Vec::<String>::new());
        assert_eq!((healthy.zone_text(), healthy.routing_text()), ("active".into(), "enabled (ready)".into()));
        assert_eq!(healthy.attention_text(), "nothing");
        for (zone, said) in [("pending", "the zone is pending"), ("moved", "the zone is moved")] {
            assert_eq!(row(Setup::Ready, "", found(zone), routing(true)).attention(), [said]);
        }
        let disabled = row(Setup::Ready, "", found("active"), routing(false));
        assert_eq!(disabled.routing_text(), "disabled (ready)");
        assert_eq!(disabled.attention(), ["Email Routing is disabled"]);
        let incomplete = row(Setup::Incomplete, "DEST_EMAIL is required", found("active"), routing(false));
        assert_eq!(incomplete.attention_text(), "DEST_EMAIL is required; Email Routing is disabled");
        let failed = row(Setup::Ready, "", Lookup::Failed("zone «x» failed".into()), Lookup::Skipped);
        assert_eq!((failed.zone_text(), failed.routing_text()), ("could not read".into(), "not read".into()));
        assert_eq!(failed.attention(), ["zone «x» failed"]);
        let routing_failed = row(Setup::Ready, "", found("active"), Lookup::Failed("routing failed".into()));
        assert_eq!(routing_failed.attention(), ["routing failed"]);
        let invalid = row(Setup::Invalid, "DOMAIN is other.example", Lookup::Skipped, Lookup::Skipped);
        assert_eq!(invalid.attention(), ["DOMAIN is other.example"]);
    }

    #[test]
    fn an_unused_file_is_listed_with_its_reason_but_needs_nothing() {
        let unused = row(Setup::Unused, "the default file is used instead", Lookup::Skipped, Lookup::Skipped);
        assert_eq!(unused.attention(), Vec::<String>::new());
        assert_eq!(unused.attention_text(), "nothing (the default file is used instead)");
        let overview = Overview { rows: vec![unused] };
        assert_eq!(overview.summary(), "1 domain, 0 need attention");
    }

    #[test]
    fn the_summary_counts_the_domains_that_need_attention() {
        let rows = vec![
            row(Setup::Ready, "", found("active"), routing(true)),
            row(Setup::Ready, "", found("pending"), routing(true)),
            row(Setup::Invalid, "it is not valid", Lookup::Skipped, Lookup::Skipped),
        ];
        assert_eq!(Overview { rows: rows[..2].to_vec() }.summary(), "2 domains, 1 needs attention");
        assert_eq!(Overview { rows }.summary(), "3 domains, 2 need attention");
    }

    /// The rows as the screen shows them: name, setup, zone, routing and what needs attention.
    fn shown(overview: &Overview) -> Vec<[String; 5]> {
        let cells = |row: &Row| {
            [row.name(), row.setup.as_str().into(), row.zone_text(), row.routing_text(), row.attention_text()]
        };
        overview.rows.iter().map(cells).collect()
    }

    /// Every file domains list shows becomes a row, from a loopback Cloudflare. A zone or routing
    /// read that fails, or a file that cannot be used, stays in its own row.
    #[test]
    fn every_configured_domain_is_listed_and_a_failing_one_does_not_hide_the_others() {
        let _environment = environment();
        let id = |c: char| c.to_string().repeat(32);
        let mut routes = HashMap::new();
        let zone = |name: &str, status: &str| json!({"id": "z", "name": name, "status": status});
        let enabled = |enabled: bool| json!({"enabled": enabled, "status": "ready"});
        // example.com is healthy; example.dev's routing and example.org's zone answer 500;
        // example.net's zone is another domain's; example.app's routing gives no state;
        // example.io is incomplete, its zone pending and its routing disabled; example.biz has no
        // token; example.xyz has no saved zone, and looking it up answers 500.
        routes.insert(format!("GET /zones/{}", id('a')), zone("example.com", "active"));
        routes.insert(format!("GET /zones/{}/email/routing", id('a')), enabled(true));
        routes.insert(format!("GET /zones/{}", id('b')), zone("example.dev", "active"));
        routes.insert(format!("GET /zones/{}", id('d')), zone("other.example", "active"));
        routes.insert(format!("GET /zones/{}/email/routing", id('d')), enabled(true));
        routes.insert(format!("GET /zones/{}", id('f')), zone("example.app", "active"));
        routes.insert(format!("GET /zones/{}/email/routing", id('f')), json!({"status": "ready"}));
        routes.insert(format!("GET /zones/{}", id('e')), zone("example.io", "pending"));
        routes.insert(format!("GET /zones/{}/email/routing", id('e')), json!({"enabled": false}));
        let (url, requests) = cloudflare(routes);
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
        let private = |name: &str, text: &str| {
            use std::os::unix::fs::PermissionsExt;
            let own = directory.0.join("domains").join(format!("{name}.env"));
            std::fs::write(&own, text).unwrap();
            std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        private("example.com", &settings("example.com", 'a'));
        private("example.dev", &settings("example.dev", 'b'));
        private("example.org", &settings("example.org", 'c'));
        private("example.net", &settings("example.net", 'd'));
        private("example.app", &settings("example.app", 'f'));
        private(
            "example.io",
            &format!("DOMAIN=example.io\nCLOUDFLARE_API_TOKEN=synthetic-token\nCF_ZONE_ID={}\n", id('e')),
        );
        private("broken.example", "DOMAIN=other.example\n");
        private("example.biz", "DOMAIN=example.biz\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\n");
        private(
            "example.xyz",
            "DOMAIN=example.xyz\nDEST_EMAIL=owner@example.net\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN=synthetic-token\n",
        );
        let overview = load(&Context::new(&Silent), &path.into()).unwrap();
        let http_500 = |path: &str| {
            format!(
                "Cloudflare API error: GET {path} (HTTP 500): non-JSON response: unexpected request\nCloudflare service error — check https://www.cloudflarestatus.com/ and retry later; inspect the dashboard first if a write was attempted"
            )
        };
        // example.net is another domain's file, which the Settings screen does not edit.
        let mismatch = format!(
            "zone does not match DOMAIN or returned malformed data; check the settings for example.net in the configuration file {} and the Cloudflare dashboard",
            directory.0.join("domains").join("example.net.env").display()
        );
        let expected = [
            ["example.com (default)", "ready", "active", "enabled (ready)", "nothing"],
            [
                "broken.example",
                "invalid",
                "not read",
                "not read",
                "DOMAIN is other.example, but the file name is for another domain",
            ],
            ["example.app", "ready", "active", "could not read", "Cloudflare returned invalid Email Routing state"],
            ["example.biz", "incomplete", "not read", "not read", "CLOUDFLARE_API_TOKEN is required"],
            [
                "example.com",
                "unused",
                "not read",
                "not read",
                "nothing (the default file is for this domain and is used instead)",
            ],
            [
                "example.dev",
                "ready",
                "active",
                "could not read",
                &http_500(&format!("/zones/{}/email/routing", id('b'))),
            ],
            [
                "example.io",
                "incomplete",
                "pending",
                "disabled (unknown)",
                "DEST_EMAIL is required; the zone is pending; Email Routing is disabled",
            ],
            ["example.net", "ready", "could not read", "not read", &mismatch],
            ["example.org", "ready", "could not read", "not read", &http_500(&format!("/zones/{}", id('c')))],
            ["example.xyz", "ready", "could not read", "not read", &http_500("/zones?name=example.xyz")],
        ];
        assert_eq!(shown(&overview), expected.map(|row| row.map(String::from)));
        assert_eq!(overview.summary(), "10 domains, 8 need attention");
        let requests = requests.lock().unwrap();
        assert!(requests.iter().all(|request| request.starts_with("GET ")), "{requests:?}");
        assert!(requests.iter().all(|request| !request.contains("example.biz")), "{requests:?}");
        // Routing is never read from a zone that failed, or that is another domain's.
        for zone in [id('c'), id('d')] {
            assert!(!requests.contains(&format!("GET /zones/{zone}/email/routing")), "{requests:?}");
        }
    }

    /// Each domain in domains.json is a row with its own zone, although they share one file; a problem names
    /// what can fix it: the Settings screen for the default domain, else the domain and its own token. The recheck reads one again without the other.
    #[test]
    fn domains_in_domains_json_are_read_one_by_one() {
        let _environment = environment();
        let id = |c: char| c.to_string().repeat(32);
        let zone = |name: &str| json!({"id": "z", "name": name, "status": "active"});
        let (url, requests) = cloudflare(HashMap::from([
            (format!("GET /zones/{}", id('a')), zone("example.com")),
            (format!("GET /zones/{}/email/routing", id('a')), json!({"enabled": true, "status": "ready"})),
            (format!("GET /zones/{}", id('b')), zone("other.example")),
        ]));
        std::env::set_var("CMAIL_CF_API", url);
        let directory = TempDir::new();
        let private = |name: &str, text: &str| {
            use std::os::unix::fs::PermissionsExt;
            let path = directory.0.join(name);
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            path
        };
        let env = private(".env", "CLOUDFLARE_API_TOKEN=shared\nCLOUDFLARE_API_TOKEN__CLIENT=client\n");
        let record = |zone: char| json!({"destination": "me@example.net", "addresses": ["hello"], "zone_id": id(zone)});
        let mut named = record('b');
        named["token"] = "client".into();
        let store = json!({"version": 1, "default": "example.com", "domains":
            {"example.com": record('a'), "example.org": named, "example.net": {"token": "lost"}}});
        let store = private("domains.json", &store.to_string());
        std::fs::create_dir(directory.0.join("domains")).unwrap();
        private("domains/example.org.env", "DOMAIN=example.org\n");
        let mut overview = load(&Context::new(&Silent), &env.clone().into()).unwrap();
        let mismatch = format!(
            "zone does not match DOMAIN or returned malformed data; check the settings for example.org in the configuration file {} and the Cloudflare dashboard",
            store.display()
        );
        let lost = "CLOUDFLARE_API_TOKEN__LOST is not set in .env, and domains.json names it for example.net; add the token there, or correct its name in domains.json";
        let expected = [
            ["example.com (default)", "ready", "active", "enabled (ready)", "nothing"],
            ["example.org", "ready", "could not read", "not read", &mismatch],
            ["example.net", "invalid", "not read", "not read", lost],
            [
                "example.org",
                "unused",
                "not read",
                "not read",
                "nothing (domains.json has this domain and is used instead)",
            ],
        ];
        assert_eq!(shown(&overview), expected.map(|row| row.map(String::from)));
        let entries = Home::from(env.clone()).entries().unwrap();
        let token = |entry: &Entry| entry.config().unwrap().get("CLOUDFLARE_API_TOKEN").to_string();
        assert_eq!((token(&entries[0]), token(&entries[1])), ("shared".into(), "client".into()));
        let rejected = Problem::new("rejected").next("; ", "replace ").step(Step::Set("CLOUDFLARE_API_TOKEN"));
        let on_settings = "rejected; replace CLOUDFLARE_API_TOKEN on the Settings screen".to_string();
        let words = format!(
            "rejected; replace CLOUDFLARE_API_TOKEN__CLIENT for example.org in the configuration file {}",
            env.display()
        );
        assert_eq!([&entries[0], &entries[1]].map(|entry| sentence_for(entry, &rejected)), [on_settings, words]);

        requests.lock().unwrap().clear();
        let read = reread(&Context::new(&Silent), &env.into(), |domain| domain != "example.org").unwrap();
        assert_eq!(read.iter().map(|row| row.domain.as_str()).collect::<Vec<_>>(), ["example.com"]);
        assert!(requests.lock().unwrap().iter().all(|request| !request.contains(&id('b'))));

        // A fresh row takes the place of the one for the domain, never of the file that is not used.
        let fresh = Row { zone: Lookup::Found("active".into()), ..overview.rows[1].clone() };
        merge(overview.rows.iter_mut(), &[fresh]);
        assert_eq!((overview.rows[1].zone_text(), overview.rows[3].setup), ("active".into(), Setup::Unused));
    }

    /// A domain whose Cloudflare read is refused shows the token-permission hint the CLI prints
    /// for the same failure, in its own row; the other domains still load.
    #[test]
    fn a_refused_read_shows_the_token_permission_hint_and_the_other_domains_still_load() {
        let _environment = environment();
        let id = |c: char| c.to_string().repeat(32);
        let refused = Reply::Status(
            403,
            json!({"success": false, "errors": [{"code": 10000, "message": "Authentication error"}]}),
        );
        let routes = HashMap::from([
            // example.com's zone read and example.net's routing read are refused; example.org is healthy.
            (format!("GET /zones/{}", id('a')), vec![refused.clone()]),
            (
                format!("GET /zones/{}", id('b')),
                vec![Reply::Result(json!({"id": "z", "name": "example.net", "status": "active"}))],
            ),
            (format!("GET /zones/{}/email/routing", id('b')), vec![refused]),
            (
                format!("GET /zones/{}", id('c')),
                vec![Reply::Result(json!({"id": "z", "name": "example.org", "status": "active"}))],
            ),
            (
                format!("GET /zones/{}/email/routing", id('c')),
                vec![Reply::Result(json!({"enabled": true, "status": "ready"}))],
            ),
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
        let private = |name: &str, text: &str| {
            use std::os::unix::fs::PermissionsExt;
            let own = directory.0.join("domains").join(format!("{name}.env"));
            std::fs::write(&own, text).unwrap();
            std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        private("example.net", &settings("example.net", 'b'));
        private("example.org", &settings("example.org", 'c'));

        let overview = load(&Context::new(&Silent), &path.into()).unwrap();
        let detail = "[{\"code\":10000,\"message\":\"Authentication error\"}]";
        let expected = [
            [
                "example.com (default)",
                "ready",
                "could not read",
                "not read",
                &format!(
                    "Cloudflare API error: GET /zones/{} (HTTP 403): {detail}\ncheck Zone Resources includes example.com; grant Zone > Zone > Read",
                    id('a')
                ),
            ],
            [
                "example.net",
                "ready",
                "active",
                "could not read",
                &format!(
                    "Cloudflare API error: GET /zones/{}/email/routing (HTTP 403): {detail}\ncheck token access to this zone and grant Zone > Zone Settings > Edit",
                    id('b')
                ),
            ],
            ["example.org", "ready", "active", "enabled (ready)", "nothing"],
        ];
        assert_eq!(shown(&overview), expected.map(|row| row.map(String::from)));
        assert_eq!(overview.summary(), "3 domains, 2 need attention");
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

    /// A default file with no valid DOMAIN is listed as `(no domain)`, with its setup state and reason.
    #[test]
    fn a_default_file_without_a_valid_domain_is_listed_as_no_domain() {
        let directory = TempDir::new();
        // No DOMAIN at all: the file is incomplete, and says what is missing.
        let path = directory.config("DEST_EMAIL=owner@example.net\n");
        let overview = load(&Context::new(&Silent), &path.into()).unwrap();
        assert_eq!(overview.rows.len(), 1);
        let listed = &overview.rows[0];
        assert_eq!(listed.domain, "(no domain)");
        assert_eq!(listed.name(), "(no domain) (default)");
        assert_eq!(listed.setup, Setup::Incomplete);
        assert_eq!(listed.problem, "DOMAIN is required");
        assert_eq!((listed.zone_text(), listed.routing_text()), ("not read".into(), "not read".into()));
        // An invalid DOMAIN value: the file is invalid, and says why.
        let path = directory.config("DOMAIN=invalid\nDEST_EMAIL=owner@example.net\n");
        let overview = load(&Context::new(&Silent), &path.into()).unwrap();
        assert_eq!(overview.rows.len(), 1);
        let listed = &overview.rows[0];
        assert_eq!(listed.domain, "(no domain)");
        assert_eq!(listed.name(), "(no domain) (default)");
        assert_eq!(listed.setup, Setup::Invalid);
        assert_eq!(listed.problem, "DOMAIN has an invalid value");
    }

    /// A zone mismatch names the file that can fix it: the Settings screen for the default file,
    /// which it edits, and the domain's own file for another domain's, which it does not.
    #[test]
    fn a_zone_mismatch_names_the_file_that_can_be_fixed() {
        let _environment = environment();
        let id = |c: char| c.to_string().repeat(32);
        let zone = |name: &str| json!({"id": "z", "name": name, "status": "active"});
        // Both files saved a zone ID whose zone is another domain's.
        let routes = HashMap::from([
            (format!("GET /zones/{}", id('a')), zone("other.example")),
            (format!("GET /zones/{}", id('b')), zone("other.example")),
        ]);
        let (url, _) = cloudflare(routes);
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
        let other = directory.0.join("domains").join("example.net.env");
        std::fs::write(&other, settings("example.net", 'b')).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o600)).unwrap();

        let overview = load(&Context::new(&Silent), &path.into()).unwrap();
        let rows = shown(&overview);
        assert_eq!(rows.len(), 2, "{rows:?}");
        // The default file: the Settings screen edits it, so it is named.
        assert_eq!(rows[0][0], "example.com (default)");
        assert_eq!(
            rows[0][4],
            "zone does not match DOMAIN or returned malformed data; check the Settings screen and the Cloudflare dashboard"
        );
        // Another domain's file: the Settings screen does not edit it, so its own file is named.
        assert_eq!(rows[1][0], "example.net");
        let expected = format!(
            "zone does not match DOMAIN or returned malformed data; check the settings for example.net in the configuration file {} and the Cloudflare dashboard",
            other.display()
        );
        assert_eq!(rows[1][4], expected);
        assert!(!rows[1][4].contains("Settings screen"));
    }
}
