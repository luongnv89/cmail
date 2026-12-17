//! `cmail domains`: the configuration files on this computer, the default one and one for each further
//! domain in `domains/` beside it. Nothing here contacts a provider or reads the environment.

use crate::config::{self, Config};
use crate::context::Context;
use crate::error::{config_error, die, usage, Error, Problem, Result};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// One configuration file.
#[derive(Clone, Debug)]
pub struct Entry {
    /// Lowercase; empty when the default file has no valid `DOMAIN`.
    pub domain: String,
    pub path: PathBuf,
    /// The default file, which commands use without a domain.
    pub default: bool,
    pub state: State,
    /// Why the state is not [`State::Ready`].
    pub problem: Option<Problem>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// It has every required setting.
    Ready,
    /// A required setting is empty.
    Incomplete,
    /// Commands would refuse it, or it is for another domain than its name says.
    Invalid,
    /// The default file is for the same domain and goes first.
    Unused,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Ready => "ready",
            State::Incomplete => "incomplete",
            State::Invalid => "invalid",
            State::Unused => "unused",
        }
    }
}

/// The default file, if it exists, then every domain's own file by name. A file that cannot be used
/// is listed with the reason.
pub fn list(default: &Path) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    if config::exists_or_link(default) {
        let (domain, state, problem) = state_of(default, None);
        entries.push(Entry { domain, path: default.to_path_buf(), default: true, state, problem });
    }
    let directory = default.with_file_name("domains");
    let names: BTreeSet<String> = match fs::read_dir(&directory) {
        Ok(files) => files
            .filter_map(|file| file.ok()?.file_name().to_str()?.strip_suffix(".env").map(str::to_ascii_lowercase))
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeSet::new(),
        Err(_) => {
            return die(Problem::new(format!("could not read {}", directory.display()))
                .next(" — ", "check the directory permissions"))
        }
    };
    let main = entries.first().map(|entry| entry.domain.clone()).unwrap_or_default();
    for name in names {
        // Commands look for the lowercase name only, so another spelling may not exist for them.
        let Some(path) = config::domain_path(default, &name).filter(|path| config::exists_or_link(path)) else {
            continue;
        };
        let (domain, state, problem) = if name == main {
            (name, State::Unused, Some("the default file is for this domain and is used instead".into()))
        } else {
            state_of(&path, Some(&name))
        };
        entries.push(Entry { domain, path, default: false, state, problem });
    }
    Ok(entries)
}

/// The domain, state and problem of one file. `named` is the domain in its file name.
fn state_of(path: &Path, named: Option<&str>) -> (String, State, Option<Problem>) {
    let invalid = |domain: &str, problem| (named.unwrap_or(domain).to_string(), State::Invalid, Some(problem));
    let reason = |error: Error| error.problem().cloned().unwrap_or_else(|| "unreadable".into());
    let config = match Config::saved(path.to_path_buf()) {
        Ok(config) => config,
        Err(error) => return invalid("", reason(error)),
    };
    let saved = Some(config.get("DOMAIN")).filter(|domain| config::domain_valid(domain)).unwrap_or_default();
    if let Err(error) = config.validate() {
        return invalid(saved, reason(error));
    }
    if named.is_some_and(|named| !saved.is_empty() && saved != named) {
        return invalid(saved, format!("DOMAIN is {saved}, but the file name is for another domain").into());
    }
    let domain = named.unwrap_or(saved).to_string();
    match config.ready() {
        Ok(()) => (domain, State::Ready, None),
        Err(error) => (domain, State::Incomplete, Some(reason(error))),
    }
}

/// The file that commands use for this domain, if it has one.
fn configured(default: &Path, domain: &str) -> Option<PathBuf> {
    if config::saved_for(default, domain) {
        return Some(default.to_path_buf());
    }
    config::domain_path(default, domain).filter(|path| config::exists_or_link(path))
}

/// The lowercase domain and the path of its own file.
fn named(default: &Path, domain: &str) -> Result<(String, PathBuf)> {
    match config::domain_path(default, domain) {
        Some(path) => Ok((domain.to_ascii_lowercase(), path)),
        None => usage("DOMAIN must be a domain name such as example.com"),
    }
}

/// The file of a domain that [`add`] was asked for.
#[derive(Clone, Debug)]
pub struct Added {
    pub domain: String,
    pub path: PathBuf,
    /// False when the domain already had this file, which is then left as it was.
    pub created: bool,
}

/// Give a domain a file of its own from the template, with only its `DOMAIN` set.
pub fn add(default: &Path, domain: &str) -> Result<Added> {
    let (domain, path) = named(default, domain)?;
    if let Some(path) = configured(default, &domain) {
        config::read_file(&path)?;
        return Ok(Added { domain, path, created: false });
    }
    let body = config::with_settings(config::TEMPLATE.as_bytes(), &[("DOMAIN", &domain)]);
    config::create_files(&[(path.clone(), body)])?;
    Ok(Added { domain, path, created: true })
}

/// One file that [`import`] copied.
#[derive(Clone, Debug)]
pub struct Imported {
    pub source: PathBuf,
    pub domain: String,
    pub path: PathBuf,
    /// The permissions of the source, which is not changed.
    pub mode: u32,
}

/// Copy existing configuration files, each to the own file of its `DOMAIN`. Every file is checked
/// first, and either all are copied or none. A source may have any mode; the copy is private.
pub fn import(default: &Path, sources: &[PathBuf]) -> Result<Vec<Imported>> {
    let mut imported: Vec<Imported> = Vec::new();
    let mut files = Vec::new();
    for source in sources {
        let about = |problem: Problem| problem.about(format!("nothing was imported — {}", source.display()));
        let (bytes, mode, domain) = checked(source).map_err(|error| match error {
            Error::Config(problem) => Error::Config(about(problem)),
            other => other,
        })?;
        let (domain, path) = named(default, &domain)?;
        if let Some(existing) = configured(default, &domain) {
            return die(about(format!("{domain} is already configured in {}", existing.display()).into()));
        }
        if let Some(other) = imported.iter().find(|other| other.domain == domain) {
            return die(about(format!("{} is for {domain} too", other.source.display()).into()));
        }
        files.push((path.clone(), bytes));
        imported.push(Imported { source: source.clone(), domain, path, mode });
    }
    config::create_files(&files)?;
    Ok(imported)
}

/// The content, mode and `DOMAIN` of a file that commands would accept at mode 600.
fn checked(source: &Path) -> Result<(Vec<u8>, u32, String)> {
    let (bytes, mode) = config::read_owned(source)?;
    let saved = config::parse(&bytes)?;
    for (key, value) in &saved {
        if !value.is_empty() && !config::field_valid(key, value) {
            return config_error(format!("{key} has an invalid value"));
        }
    }
    match config::value_of(&saved, "DOMAIN") {
        "" => config_error("DOMAIN is required"),
        domain => Ok((bytes, mode, domain.to_string())),
    }
}

/// Delete the domain's own file, never the default one, and return its path. Unless the user has
/// `approved` it, they are asked first.
pub fn remove(ctx: &Context<'_>, default: &Path, domain: &str, approved: bool) -> Result<PathBuf> {
    let (domain, path) = named(default, domain)?;
    if !config::exists_or_link(&path) {
        if config::saved_for(default, &domain) {
            return die(Problem::new(format!("{domain} is configured in the default file, which was not deleted"))
                .next(" — ", format!("to remove it, delete {} yourself", default.display())));
        }
        return usage(format!("{domain} has no configuration file"));
    }
    let question = format!(
        "Delete {} with its settings and tokens? Nothing changes at Cloudflare: {domain} keeps forwarding mail.",
        path.display()
    );
    if !approved && !ctx.prompts.confirm(&question) {
        return die("cancelled — nothing was deleted");
    }
    config::delete_file(&path)?;
    Ok(path)
}
