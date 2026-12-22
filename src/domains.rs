//! `cmail domains`: the configuration files on this computer, the default one and one for each further
//! domain in `domains/` beside it. In the split layout a domain in `domains.json` goes before a file for
//! it in `domains/`. Nothing here contacts a provider or reads the environment.

use crate::config::{self, Config, Place};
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
    /// The default file or `domains.json` has the same domain and goes first.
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
    let store = config::store_beside(default)?;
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
        let (domain, state, problem) = if store.as_ref().is_some_and(|store| store.has(&name)) {
            (name, State::Unused, Some("domains.json has this domain and is used instead".into()))
        } else if name == main {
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

/// Whether cmail may create `domains.json` beside the default file for a first domain: only when no
/// domain is configured there yet, because the new file would hide those settings. Any doubt is a no.
pub fn is_fresh(default: &Path) -> bool {
    let no_settings = !config::exists_or_link(default)
        || config::read_file(default).is_ok_and(|saved| config::domain_settings(&saved).is_empty());
    let no_files = match fs::read_dir(default.with_file_name("domains")) {
        Ok(mut files) => files.next().is_none(),
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    };
    no_settings && no_files && matches!(config::store_beside(default), Ok(None))
}

/// The place that commands use for this domain, if it has one. A default file or a `domains.json` that
/// cannot be read may be for this domain, so it is an error.
fn configured(default: &Path, domain: &str) -> Result<Option<Place>> {
    if let Some(store) = config::store_beside(default)? {
        if store.has(domain) {
            return Ok(Some(Place::Split { env: default.to_path_buf(), domain: Some(domain.to_string()) }));
        }
    } else if config::exists_or_link(default) {
        let saved = config::read_file(default).map_err(|error| about(error, default.display()))?;
        if config::value_of(&saved, "DOMAIN").eq_ignore_ascii_case(domain) {
            return Ok(Some(Place::File(default.to_path_buf())));
        }
    }
    Ok(config::domain_path(default, domain).filter(|path| config::exists_or_link(path)).map(Place::File))
}

/// A configuration error that says which of several files it is about.
fn about(error: Error, what: impl std::fmt::Display) -> Error {
    match error {
        Error::Config(problem) => Error::Config(problem.about(what)),
        Error::Fail(problem) => Error::Fail(problem.about(what)),
        other => other,
    }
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
    if let Some(place) = configured(default, &domain)? {
        if let Place::File(path) = &place {
            config::read_file(path).map_err(|error| about(error, path.display()))?;
        }
        return Ok(Added { domain, path: place.settings_path(), created: false });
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
        let (file, bytes) = checked(default, source, &imported)
            .map_err(|error| about(error, format!("nothing was imported — {}", source.display())))?;
        files.push((file.path.clone(), bytes));
        imported.push(file);
    }
    config::create_files(&files)?;
    Ok(imported)
}

/// Where a file goes, and its content. It must be one that commands would accept at mode 600, for a
/// domain that has no file yet.
fn checked(default: &Path, source: &Path, imported: &[Imported]) -> Result<(Imported, Vec<u8>)> {
    let (bytes, mode) = config::read_owned(source)?;
    let saved = config::parse(&bytes)?;
    for (key, value) in &saved {
        if !value.is_empty() && !config::field_valid(key, value) {
            return config_error(format!("{key} has an invalid value"));
        }
    }
    let domain = config::value_of(&saved, "DOMAIN");
    if domain.is_empty() {
        return config_error("DOMAIN is required");
    }
    let (domain, path) = named(default, domain)?;
    if let Some(existing) = configured(default, &domain)? {
        return die(format!("{domain} is already configured in {}", existing.settings_path().display()));
    }
    if let Some(other) = imported.iter().find(|other| other.domain == domain) {
        return die(format!("{} is for {domain} too", other.source.display()));
    }
    Ok((Imported { source: source.to_path_buf(), domain, path, mode }, bytes))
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_start_is_fresh_only_when_no_setting_would_be_hidden() {
        const TOKENS: &str = "DOMAIN=\nCLOUDFLARE_API_TOKEN=token\nGDDY_PAT__CLIENT=client\n";
        for (files, mode, fresh) in [
            (&[][..], 0o600, true),
            (&[(".env", TOKENS)], 0o600, true),
            (&[("work.env", "DOMAIN=example.com\n")], 0o600, true),
            (&[(".env", "DOMAIN=example.com\n")], 0o600, false),
            (&[(".env", "DRY_RUN=1\n")], 0o600, false),
            (&[(".env", TOKENS)], 0o644, false),
            (&[("domains/example.org.env", "")], 0o600, false),
            (&[(".env", TOKENS), ("domains/example.org.env", "")], 0o600, false),
            (&[("domains.json", r#"{"version": 1}"#)], 0o600, false),
            (&[("domains.json", "broken")], 0o600, false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            for (name, body) in files {
                let path = dir.path().join(name);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, body).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            }
            assert_eq!(is_fresh(&dir.path().join(".env")), fresh, "{files:?} {mode:o}");
        }
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("domains")).unwrap();
        assert!(is_fresh(&dir.path().join(".env")), "an empty domains/ holds nothing");
        fs::remove_dir(dir.path().join("domains")).unwrap();
        fs::write(dir.path().join("domains"), "").unwrap();
        assert!(!is_fresh(&dir.path().join(".env")), "domains/ cannot be read");
    }
}
