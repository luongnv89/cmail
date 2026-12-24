//! `cmail doctor`: read-only configuration, tool, and authentication checks.

use super::{split_domain, split_name};
use crate::config::{self, Config, Place, Source};
use crate::context::Context;
use crate::error::{Error, Result, Step};
use crate::output::{check, Check};
use crate::ui::Ui;
use cmail::doctor::{checks, Next};

/// The command that creates the file of this run, which does not exist. `chosen` is the file given with --config.
pub(super) fn create_command(ui: &Ui, source: &Source, chosen: Option<&str>) -> String {
    match (&source.place(), &source.domain) {
        // The tokens are for every domain, so this command works without one.
        (Ok(place @ Place::Split { .. }), _) if split_domain(None, source, place).is_none() => {
            format!("{} config init", split_name(chosen, None, place))
        }
        (Ok(Place::Split { .. }), _) => format!("{} config init", ui.options.program),
        _ if config::is_chosen(chosen) && ui.options.program.without_domain() != "cmail" => {
            format!("{} config init", ui.options.program)
        }
        (_, Some(domain)) => format!("cmail config init --domain {}", domain.to_ascii_lowercase()),
        (_, None) => "cmail config init".into(),
    }
}

/// `domain` is why the configuration cannot be used for a domain, if so. `chosen` is the file given with
/// --config, if any.
pub fn doctor(
    ctx: &Context<'_>,
    ui: &Ui,
    source: Source,
    domain: Result<()>,
    chosen: Option<&str>,
    offline: bool,
) -> Result<()> {
    let registrar = std::env::var("REGISTRAR").ok().filter(|r| !r.is_empty()).unwrap_or_else(|| "manual".into());
    let place = source.place();
    let exists = place.as_ref().map_or(true, |place| config::exists_or_link(place.path()));
    // The file of a domain that was removed is missing too, but creating it again is not what to do next.
    let removed = domain.is_err() && matches!(place, Ok(Place::File(_)));
    let config =
        (exists || removed).then(|| domain.and_then(|()| Config::read(source.path.clone(), &source.overrides())));
    let no_domain = matches!(&config, Some(Ok(config)) if config.get("DOMAIN").is_empty() && config.validate().is_ok());
    let report = checks(ctx, config, &registrar, offline)?;
    let mut rows: Vec<Check> = Vec::new();
    for row in &report.rows {
        let next = match &row.next {
            None => String::new(),
            Some(Next::CreateSettings) => format!("Run {}.", create_command(ui, &source, chosen)),
            // Setup adds the domain: in the split layout no other setting can be saved before that.
            Some(Next::CorrectSettings(problem)) if no_domain => {
                let cmail = &ui.options.program;
                ui.print_config_error(&problem.clone().next("; ", "run ").step(Step::Setup).and(" first"));
                format!("Run {cmail} setup, then {cmail} config check.")
            }
            Some(Next::CorrectSettings(problem)) => {
                ui.print_config_error(problem);
                format!("Run {} config check.", ui.options.program)
            }
            Some(Next::Text(text)) => text.to_string(),
        };
        rows.push(check(row.name, row.state, row.message, &next));
    }
    ui.print_checks("doctor", "cmail doctor", &rows);
    if report.invalid {
        Err(Error::Exit(3))
    } else if report.failed {
        Err(Error::Exit(1))
    } else {
        Ok(())
    }
}
