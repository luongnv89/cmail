//! `cmail status` and `cmail list`: read-only reports of Cloudflare state.

use crate::cloudflare::{describe_targets, Cf};
use crate::config::{Config, Source};
use crate::context::Context;
use crate::error::{config_error, Input, Problem, Result, Step};
use crate::output::{envelope, record};
use crate::style::{
    self, boxed, clean, col, grid, span, stack, status as mark, wrap_col, Level, Line, Mode, Record, Role,
};
use crate::ui::Ui;
use cmail::program::Program;
use serde_json::Value;

fn load(source: Source, ui: &Ui) -> Result<(Config, Cf)> {
    let overrides = source.overrides();
    let config = Config::load(source.path, &overrides)?;
    if config.get("DOMAIN").is_empty() || config.get("CLOUDFLARE_API_TOKEN").is_empty() {
        return config_error(missing(&config, &ui.options.program).next("; ", "run ").step(Step::Setup).and(" first"));
    }
    let mut cf = Cf::new(&config)?;
    cf.set_cmail(&ui.options.program);
    Ok((config, cf))
}

/// What is missing: only the token, in the file it belongs in, when there is a domain and that file, and no variable
/// hides it. The words for both say that a file does not exist.
fn missing(config: &Config, cmail: &Program) -> Problem {
    const TOKEN: &str = "CLOUDFLARE_API_TOKEN";
    let hidden = std::env::var_os(TOKEN).is_some() || cmail.missing_file(TOKEN).is_some();
    if config.get("DOMAIN").is_empty() || hidden {
        return Problem::with(Input::DomainAndToken, "are required");
    }
    Problem::new(format!("{TOKEN} is not set in {}", config.path.display()))
}

fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn matched(rule: &Value) -> String {
    let matchers = rule["matchers"].as_array().cloned().unwrap_or_default();
    if matchers.iter().any(|m| m["type"] == "all") {
        "catch-all".into()
    } else {
        matchers.first().and_then(|m| m["value"].as_str()).unwrap_or("custom matcher").to_string()
    }
}

fn cell(role: Role, value: &str) -> Line {
    vec![span(role, clean(value, false))]
}

pub fn status(ctx: &Context<'_>, ui: &Ui, source: Source) -> Result<()> {
    let (config, cf) = load(source, ui)?;
    let zone = cf.zone_id_for_domain(ctx, &config)?;
    let data = cf.status_data(ctx, &zone, config.get("DOMAIN"))?;
    if ui.options.json {
        ui.print(&envelope("status", data));
    } else {
        ui.print(&render_status(&ui.options.out, &data));
    }
    Ok(())
}

pub fn render_status(mode: &Mode, data: &Value) -> String {
    let zone_status = text(&data["zone"]["status"]);
    let enabled = data["routing"]["enabled"] == true;
    let routing = text(&data["routing"]["status"]);
    let destinations = data["destinations"].as_array().cloned().unwrap_or_default();
    let rules = data["rules"].as_array().cloned().unwrap_or_default();
    let on_off = |v: bool| if v { "enabled" } else { "disabled" };
    if !mode.styled {
        let mut lines = vec![
            record(&["zone", &text(&data["zone"]["name"]), &zone_status]),
            record(&["routing", &routing, on_off(enabled)]),
        ];
        for d in &destinations {
            let state = if d["verified"] == true { "verified" } else { "unverified" };
            lines.push(record(&["destination", &text(&d["email"]), state]));
        }
        for r in &rules {
            lines.push(record(&[
                "rule",
                &matched(r),
                &describe_targets(&r["actions"], false),
                on_off(r["enabled"] == true),
            ]));
        }
        return lines.join("\n");
    }
    let zone_level = match zone_status.as_str() {
        "active" => Level::Ok,
        "pending" | "initializing" => Level::Warn,
        _ => Level::Bad,
    };
    let room = style::room(mode);
    let routing_level = if enabled { Level::Ok } else { Level::Bad };
    let zone_id = text(&data["zone"]["id"]);
    let overview = grid(
        &[col(""), col(""), col("")],
        &[
            vec![
                cell(Role::Title, "zone"),
                mark(mode, zone_level, &clean(&zone_status, false)),
                cell(Role::Dim, &zone_id),
            ],
            vec![cell(Role::Title, "routing"), mark(mode, routing_level, on_off(enabled)), cell(Role::Dim, &routing)],
        ],
        room,
    )
    .unwrap_or_else(|| {
        flat(stack(
            &[
                Record {
                    head: vec![cell(Role::Title, "zone"), mark(mode, zone_level, &clean(&zone_status, false))],
                    fields: vec![("id".into(), Role::Dim, clean(&zone_id, false))],
                },
                Record {
                    head: vec![cell(Role::Title, "routing"), mark(mode, routing_level, on_off(enabled))],
                    fields: vec![("status".into(), Role::Dim, clean(&routing, false))],
                },
            ],
            room,
        ))
    });

    let verified = destinations.iter().filter(|d| d["verified"] == true).count();
    let mut dest =
        style::tally_lines(mode, Some("destinations"), [verified, destinations.len() - verified, 0], "verified", room);
    let dest_rows: Vec<Vec<Line>> = destinations
        .iter()
        .map(|d| {
            let ok = d["verified"] == true;
            vec![
                cell(Role::Text, &text(&d["email"])),
                mark(mode, if ok { Level::Ok } else { Level::Warn }, if ok { "verified" } else { "unverified" }),
            ]
        })
        .collect();
    if dest_rows.is_empty() {
        dest.push(cell(Role::Dim, "none"));
    } else {
        dest.extend(grid(&[col("address"), col("state")], &dest_rows, room).unwrap_or_else(|| {
            flat(stack(&dest_rows.iter().map(|r| Record { head: r.clone(), fields: vec![] }).collect::<Vec<_>>(), room))
        }));
    }

    let on = rules.iter().filter(|r| r["enabled"] == true).count();
    let mut rule_lines = style::tally_lines(mode, Some("rules"), [on, 0, rules.len() - on], "enabled", room);
    let rule_rows: Vec<(Line, String, Line)> = rules
        .iter()
        .map(|r| {
            let on = r["enabled"] == true;
            (
                cell(Role::Text, &matched(r)),
                clean(&describe_targets(&r["actions"], false), false),
                mark(mode, if on { Level::Ok } else { Level::Bad }, on_off(on)),
            )
        })
        .collect();
    if rule_rows.is_empty() {
        rule_lines.push(cell(Role::Dim, "none"));
    } else {
        rule_lines.extend(forwarding(&rule_rows, room));
    }
    let footer = format!(
        "{}{sep}{} enabled{sep}{}",
        style::count(rules.len(), "rule", "rules"),
        on,
        style::count(destinations.len(), "destination", "destinations"),
        sep = mode.g().sep
    );
    boxed(mode, &clean(&text(&data["zone"]["name"]), false), Some(&footer), &[overview, dest, rule_lines])
}

/// Join stacked records into one section.
fn flat(records: Vec<Vec<Line>>) -> Vec<Line> {
    records.into_iter().flatten().collect()
}

/// `address  forwards to  state` rows as a table, when it fits `room`.
fn forwarding_table(rows: &[(Line, String, Line)], room: usize) -> Option<Vec<Line>> {
    let table: Vec<Vec<Line>> =
        rows.iter().map(|(a, to, s)| vec![a.clone(), vec![span(Role::Text, to.clone())], s.clone()]).collect();
    grid(&[col("address"), wrap_col("forwards to"), col("state")], &table, room)
}

/// The same rows as stacked records: `address  state`, then `to  destinations`.
fn forwarding_records(rows: &[(Line, String, Line)]) -> Vec<Record> {
    rows.iter()
        .map(|(a, to, s)| Record {
            head: vec![a.clone(), s.clone()],
            fields: vec![("to".into(), Role::Text, to.clone())],
        })
        .collect()
}

/// The table, or the stacked records joined into one section.
fn forwarding(rows: &[(Line, String, Line)], room: usize) -> Vec<Line> {
    forwarding_table(rows, room).unwrap_or_else(|| flat(stack(&forwarding_records(rows), room)))
}

/// A bare `cmail`: the configured domain's addresses, exactly as `cmail list`.
/// Until DOMAIN and CLOUDFLARE_API_TOKEN are set, text mode shows the help
/// (its "Start here" steps) instead; JSON always gets `list`'s result, and an
/// unreadable configuration is reported by `list` itself.
pub fn default_list(ctx: &Context<'_>, ui: &Ui, source: Source) -> Result<()> {
    if !ui.options.json {
        let configured = Config::read(source.path.clone(), &source.overrides())
            .and_then(|config| config.check_tokens().map(|()| config))
            .map_or(true, |c| !c.get("DOMAIN").is_empty() && !c.get("CLOUDFLARE_API_TOKEN").is_empty());
        if !configured {
            crate::cli::print_help(&ui.options.out);
            return Ok(());
        }
    }
    list(ctx, ui, source)
}

pub fn list(ctx: &Context<'_>, ui: &Ui, source: Source) -> Result<()> {
    let (config, cf) = load(source, ui)?;
    let zone = cf.zone_id_for_domain(ctx, &config)?;
    let data = cf.list_data(ctx, &zone, config.get("DOMAIN"))?;
    if ui.options.json {
        ui.print(&envelope("list", data));
    } else {
        ui.print(&render_list(&ui.options.out, &data));
        if ui.options.out.styled {
            not_forwarding(ctx, &cf, &zone, &data).into_iter().for_each(|problem| ctx.warn(problem));
        }
    }
    Ok(())
}

/// Why no mail is forwarded although the rules are enabled, for a reader of the list. It needs a request that the
/// list itself does not, so a script does not wait for it, and without an answer nothing is said.
fn not_forwarding(ctx: &Context<'_>, cf: &Cf, zone: &str, data: &Value) -> Option<Problem> {
    let domain = text(&data["domain"]);
    match data["zone_status"].as_str() {
        None | Some("active") => {}
        Some(status @ ("pending" | "initializing")) => {
            let problem = Problem::new(format!("no mail is forwarded yet: {domain} is {status} at Cloudflare"));
            return Some(problem.next(" — ", "run ").step(Step::Setup).and(" to finish"));
        }
        Some(status) => {
            let problem = Problem::new(format!("no mail is forwarded: {domain} is {status} at Cloudflare"));
            return Some(problem.next(" — ", "open the domain Overview in the Cloudflare dashboard"));
        }
    }
    let routing = cf.attempt(ctx, "GET", &format!("/zones/{zone}/email/routing"), None, None).ok()?;
    (routing["result"]["enabled"] == false).then(|| {
        let problem = Problem::new(format!("no mail is forwarded: Email Routing is disabled for {domain}"));
        problem.next(" — ", "run ").step(Step::Setup).and(" to enable it")
    })
}

pub fn render_list(mode: &Mode, data: &Value) -> String {
    let addresses = data["addresses"].as_array().cloned().unwrap_or_default();
    let shown = |a: &Value| match a["address"].as_str() {
        Some(address) => address.to_string(),
        None => format!("custom matcher ({})", text(&a["name"])),
    };
    let on_off = |v: bool| if v { "enabled" } else { "disabled" };
    let catch_all = &data["catch_all"];
    if !mode.styled {
        let mut lines: Vec<String> = addresses
            .iter()
            .map(|a| record(&[&shown(a), &describe_targets(&a["actions"], true), on_off(a["enabled"] == true)]))
            .collect();
        lines.push(if catch_all.is_null() {
            record(&["catch-all", "", "not configured"])
        } else {
            record(&["catch-all", &describe_targets(&catch_all["actions"], true), on_off(catch_all["enabled"] == true)])
        });
        return lines.join("\n");
    }
    let room = style::room(mode);
    let on = addresses.iter().filter(|a| a["enabled"] == true).count();
    let rows: Vec<(Line, String, Line)> = addresses
        .iter()
        .map(|a| {
            let on = a["enabled"] == true;
            (
                cell(Role::Text, &shown(a)),
                clean(&describe_targets(&a["actions"], true), false),
                mark(mode, if on { Level::Ok } else { Level::Bad }, on_off(on)),
            )
        })
        .collect();
    let mut sections = Vec::new();
    let mut first = style::tally_lines(mode, None, [on, 0, addresses.len() - on], "enabled", room);
    if rows.is_empty() {
        first.push(cell(Role::Dim, "no addresses"));
        sections.push(first);
    } else if let Some(table) = forwarding_table(&rows, room) {
        first.extend(table);
        sections.push(first);
    } else {
        // Stacked: one section per address, so each record stands apart.
        sections.push(first);
        sections.extend(stack(&forwarding_records(&rows), room));
    }
    let catch_head = Line::from([span(Role::Title, "catch-all")]);
    let catch = if catch_all.is_null() {
        let line = vec![span(Role::Title, "catch-all "), span(Role::Dim, "(any other address): not configured")];
        if style::line_width(&line) <= room {
            vec![line]
        } else {
            flat(stack(&[Record { head: vec![catch_head, cell(Role::Dim, "not configured")], fields: vec![] }], room))
        }
    } else {
        let on = catch_all["enabled"] == true;
        let state = mark(mode, if on { Level::Ok } else { Level::Bad }, on_off(on));
        let to = clean(&describe_targets(&catch_all["actions"], true), false);
        let mut line = vec![span(Role::Title, "catch-all"), span(Role::Text, "  "), span(Role::Text, to.clone())];
        line.push(span(Role::Text, "  "));
        line.extend(state.clone());
        if style::line_width(&line) <= room {
            vec![line]
        } else {
            flat(stack(&[Record { head: vec![catch_head, state], fields: vec![("to".into(), Role::Text, to)] }], room))
        }
    };
    sections.push(catch);
    let title = format!("{} addresses", clean(&text(&data["domain"]), false));
    let footer = format!("{}{}{on} enabled", style::count(addresses.len(), "address", "addresses"), mode.g().sep);
    boxed(mode, &title, Some(&footer), &sections)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::{width, Glyphs, Tier};
    use serde_json::json;

    pub fn strip(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for c in chars.by_ref() {
                    if c == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    /// Text with frames, spaces and line breaks removed, to find wrapped fields.
    pub fn squashed(text: &str) -> String {
        strip(text).chars().filter(|c| !c.is_whitespace() && !"│╭╮╰╯─┐┌┘└├┤".contains(*c)).collect()
    }

    fn sample() -> Value {
        let literal = |v: &str| json!([{"type": "literal", "field": "to", "value": v}]);
        json!({
            "zone": {"id": "a".repeat(32), "name": "example.com", "status": "active"},
            "routing": {"enabled": true, "status": "ready"},
            "destinations": [{"email": "owner@example.net", "verified": true}, {"email": "pending@example.org", "verified": false}],
            "rules": [
                {"enabled": true, "matchers": literal("hello@example.com"), "actions": [{"type": "forward", "value": ["owner@example.net"]}]},
                {"enabled": false, "matchers": literal("contact@example.com"), "actions": [{"type": "forward", "value": ["pending@example.org", "ghost@example.io"]}]},
                {"enabled": true, "matchers": [{"type": "all"}], "actions": [{"type": "drop"}]}
            ]
        })
    }

    #[test]
    fn status_fits_every_width_and_keeps_every_field() {
        for w in [80, 60, 40, 24] {
            for tier in [Tier::True, Tier::None] {
                let mode = Mode { styled: true, tier, glyphs: Glyphs::Unicode, width: w };
                let out = render_status(&mode, &sample());
                for line in strip(&out).lines() {
                    assert!(width(line) <= w, "width {w}: {line:?}\n{}", strip(&out));
                }
                let all = squashed(&out);
                for field in [
                    "a".repeat(32).as_str(),
                    "owner@example.net",
                    "pending@example.org",
                    "ghost@example.io",
                    "hello@example.com",
                    "contact@example.com",
                    "catch-all",
                    "drop",
                    "unverified",
                    "disabled",
                    "ready",
                    "2/3enabled",
                    "1/2verified",
                ] {
                    assert!(all.contains(field), "width {w}: {field} missing\n{}", strip(&out));
                }
            }
        }
    }

    #[test]
    fn status_wide_has_headers_and_narrow_stacks() {
        let wide = strip(&render_status(
            &Mode { styled: true, tier: Tier::None, glyphs: Glyphs::Unicode, width: 80 },
            &sample(),
        ));
        assert!(wide.contains("forwards to"), "{wide}");
        assert!(wide.contains("3 rules · 2 enabled · 2 destinations"), "{wide}");
        let narrow = strip(&render_status(
            &Mode { styled: true, tier: Tier::None, glyphs: Glyphs::Unicode, width: 40 },
            &sample(),
        ));
        assert!(!narrow.contains("forwards to"), "{narrow}");
        assert!(narrow.contains("  to  owner@example.net"), "{narrow}");
    }

    fn list_sample() -> Value {
        let fwd = |dests: &[(&str, &str)]| json!([{"type": "forward", "destinations": dests.iter().map(|(e, s)| json!({"email": e, "state": s})).collect::<Vec<_>>()}]);
        json!({
            "domain": "example.com",
            "addresses": [
                {"address": "bot@example.com", "enabled": true, "actions": [{"type": "worker", "value": ["parser"]}]},
                {"address": "contact@example.com", "enabled": false,
                 "actions": fwd(&[("pending@example.org", "unverified"), ("ghost@example.io", "unregistered")])},
                {"address": "hello@example.com", "enabled": true, "actions": fwd(&[("owner@example.net", "verified")])}
            ],
            "catch_all": {"enabled": false, "actions": fwd(&[("owner@example.net", "verified")])}
        })
    }

    #[test]
    fn list_always_shows_state_and_keeps_every_field() {
        for w in [80, 60, 40, 24] {
            let mode = Mode { styled: true, tier: Tier::C256, glyphs: Glyphs::Unicode, width: w };
            let out = render_list(&mode, &list_sample());
            let plain = strip(&out);
            for line in plain.lines() {
                assert!(width(line) <= w, "width {w}: {line:?}\n{plain}");
            }
            assert!(
                !plain.contains('…') || plain.lines().last().unwrap().contains('…'),
                "width {w}: value cut\n{plain}"
            );
            assert_eq!(plain.matches("● enabled").count(), 2, "width {w}\n{plain}");
            assert_eq!(plain.matches("✗ disabled").count(), 2, "width {w}\n{plain}");
            let all = squashed(&out);
            for field in [
                "bot@example.com",
                "workerparser",
                "pending@example.org(unverified),",
                "ghost@example.io(unregistered)",
                "owner@example.net(verified)",
                "catch-all",
                "2/3enabled",
            ] {
                assert!(all.contains(field), "width {w}: {field}\n{plain}");
            }
        }
    }

    #[test]
    fn plain_status_is_unchanged_records() {
        let out = render_status(&Mode::plain(), &sample());
        assert!(out.starts_with("zone\texample.com\tactive\nrouting\tready\tenabled\n"), "{out}");
        assert!(!out.contains('\x1b'));
    }
}
