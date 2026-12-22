//! `cmail doctor`: read-only configuration, tool, and authentication checks.

use crate::config::{self, Config, Place, Source};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::output::{check, Check};
use crate::ui::Ui;
use cmail::doctor::{checks, Next};

pub fn doctor(ctx: &Context<'_>, ui: &Ui, source: Source, offline: bool) -> Result<()> {
    let registrar = std::env::var("REGISTRAR").ok().filter(|r| !r.is_empty()).unwrap_or_else(|| "manual".into());
    let place = source.place();
    let exists = place.as_ref().map_or(true, |place| config::exists_or_link(place.path()));
    let config = exists.then(|| Config::read(source.path.clone(), &source.overrides()));
    let report = checks(ctx, config, &registrar, offline)?;
    let mut rows: Vec<Check> = Vec::new();
    for row in &report.rows {
        let next = match &row.next {
            None => String::new(),
            Some(Next::CreateSettings) => match &source.domain {
                _ if matches!(place, Ok(Place::Split { .. })) => format!("Run {} config init.", ui.options.program),
                Some(domain) => format!("Run cmail config init --domain {}.", domain.to_ascii_lowercase()),
                None => "Run cmail config init.".into(),
            },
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
