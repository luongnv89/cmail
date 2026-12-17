//! The Domains screen: every configured domain, its setup state, its Cloudflare zone and Email
//! Routing, and what needs attention.
//!
//! The domains are the configuration file and the domain files in `domains/` beside it, as
//! `cmail domains list` shows them, one row each. The zone and routing words are those of
//! `cmail status`. A domain whose Cloudflare data cannot be read shows why in its own row, and the
//! others still show. The screen only reads.

use crate::runner::{describe, AppWords};
use cmail::cloudflare::{nonempty_str, Cf};
use cmail::config::Config;
use cmail::context::Context;
use cmail::domains::{self, Entry, State as Setup};
use cmail::error::{die, Problem, Result, Step};
use eframe::egui;
use egui::accesskit::Role;
use std::path::PathBuf;

/// What one Cloudflare read gave.
#[derive(Clone, Debug, PartialEq)]
pub enum Lookup<T> {
    /// Not read: the file cannot be used to read Cloudflare, or the read it depends on failed.
    Skipped,
    Found(T),
    /// Why the read failed.
    Failed(String),
}

impl<T> From<Result<T>> for Lookup<T> {
    fn from(result: Result<T>) -> Lookup<T> {
        result.map_or_else(|error| Lookup::Failed(describe(&error)), Lookup::Found)
    }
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

/// Every configured domain with its setup state, zone and routing. A domain that cannot be read
/// says why in its own row, and the others are still read.
pub fn load(ctx: &Context<'_>, path: PathBuf) -> Result<Overview> {
    let entries = domains::list(&path)?;
    if entries.is_empty() {
        // No file at all: say what the addresses screen says.
        crate::list::required(&Config::saved(path)?)?;
    }
    Ok(Overview { rows: entries.iter().map(|entry| row(ctx, entry)).collect() })
}

fn row(ctx: &Context<'_>, entry: &Entry) -> Row {
    let (zone, routing) = read(ctx, entry);
    Row {
        domain: if entry.domain.is_empty() { "(no domain)".into() } else { entry.domain.clone() },
        default: entry.default,
        setup: entry.state,
        problem: entry.problem.as_ref().map(|problem| problem.sentence(&AppWords)).unwrap_or_default(),
        zone,
        routing,
    }
}

/// The zone and routing of a file that can read Cloudflare. Routing is read only once the zone is
/// known to be the file's `DOMAIN`, so it is never another zone's; a routing read that fails
/// still leaves the zone's status.
fn read(ctx: &Context<'_>, entry: &Entry) -> (Lookup<String>, Lookup<Routing>) {
    if !matches!(entry.state, Setup::Ready | Setup::Incomplete) {
        return (Lookup::Skipped, Lookup::Skipped);
    }
    let config = match Config::saved(entry.path.clone()) {
        Ok(config) => config,
        Err(error) => return (Lookup::Failed(describe(&error)), Lookup::Skipped),
    };
    // A file without a domain or token is incomplete, and its setup problem says so.
    if crate::list::required(&config).is_err() {
        return (Lookup::Skipped, Lookup::Skipped);
    }
    let found = Cf::new(&config).and_then(|cf| Ok((cf.zone_id_for_domain(ctx, &config)?, cf)));
    let (id, cf) = match found {
        Ok(found) => found,
        Err(error) => return (Lookup::Failed(describe(&error)), Lookup::Skipped),
    };
    match zone(ctx, &cf, &id, config.get("DOMAIN")) {
        Ok(status) => (Lookup::Found(status), routing(ctx, &cf, &id).into()),
        Err(error) => (Lookup::Failed(describe(&error)), Lookup::Skipped),
    }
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
    let grid = egui::Grid::new("domains").num_columns(5).striped(true).spacing([24.0, 8.0]);
    grid.show(ui, |ui| {
        ui.ctx().accesskit_node_builder(ui.unique_id(), |node| {
            node.set_role(Role::Table);
            node.set_label("Configured domains");
            node.set_row_count(rows.len() + 1);
            node.set_column_count(5);
        });
        let titles = ["Domain", "Setup", "Zone", "Email Routing", "Needs attention"]
            .map(|title| egui::RichText::new(title).strong().into());
        crate::table_row(ui, 0, Role::ColumnHeader, titles);
        for (index, row) in rows.iter().enumerate() {
            let cells = [
                row.name().into(),
                row.setup.as_str().into(),
                row.zone_text().into(),
                row.routing_text().into(),
                wrapped(ui, &row.attention_text(), attention_width).into(),
            ];
            crate::table_row(ui, index + 1, Role::Cell, cells);
        }
    });
}
