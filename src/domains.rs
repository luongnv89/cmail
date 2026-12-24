//! `cmail domains`: the configuration files on this computer, the default one and one for each further
//! domain in `domains/` beside it. In the split layout, the domains in `domains.json`: each goes before a
//! file for it in `domains/`, and a file for another domain is still used. Nothing here contacts a provider
//! or reads the environment.

use crate::config::{self, Config, Place};
use crate::context::Context;
use crate::error::{about, config_error, die, usage, Error, Problem, Result, Step};
use crate::forward::quoted;
use crate::store::{match_tokens, FileTokens, Record, Store, TokenUse, TOKEN_FIELDS};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// One domain: a configuration file, or a record in `domains.json`.
#[derive(Clone, Debug)]
pub struct Entry {
    /// Lowercase; empty when the default file has no valid `DOMAIN`. The name of a record that is not a domain
    /// name is as the file has it.
    pub domain: String,
    /// The file with the settings: `domains.json` for each of its records.
    pub path: PathBuf,
    /// Where the settings and tokens are read from.
    pub place: Place,
    /// Commands use it without a domain.
    pub default: bool,
    pub state: State,
    /// Why the state is not [`State::Ready`].
    pub problem: Option<Problem>,
    /// Each field of the record that names a token, with that name. The domain uses the shared token for the
    /// others. Always empty for a file, which has its own tokens.
    pub tokens: Vec<(&'static str, String)>,
}

impl Entry {
    fn file(path: PathBuf, default: bool, (domain, state, problem): (String, State, Option<Problem>)) -> Entry {
        Entry { domain, place: Place::File(path.clone()), path, default, state, problem, tokens: Vec::new() }
    }

    /// Whether it is in `domains.json`, rather than a file of its own.
    pub fn is_record(&self) -> bool {
        matches!(self.place, Place::Split { .. })
    }

    /// What is saved for it, with defaults but without the environment.
    pub fn config(&self) -> Result<Config> {
        match &self.place {
            Place::File(path) => Config::saved(path.clone()),
            Place::Split { env, .. } => Config::saved_in_split(env.clone(), &self.domain),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// It has every required setting.
    Ready,
    /// A required setting is empty.
    Incomplete,
    /// Commands would refuse it, or it is a file for another domain than its name says.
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

/// The default file, if it exists, or in the split layout every record in file order; then every domain's
/// own file by name. One that cannot be used is listed with the reason.
pub fn list(default: &Path) -> Result<Vec<Entry>> {
    let store = config::store_beside(default)?;
    let mut entries = Vec::new();
    if let Some(store) = &store {
        // No default when the file has several domains and names none, or names one that it does not have.
        let used = store.implied_domain().unwrap_or_default();
        entries.extend(store.domains().map(|domain| of_record(default, store, domain, used.as_deref())));
    } else if config::exists_or_link(default) {
        entries.push(Entry::file(default.to_path_buf(), true, state_of(default, None)));
    }
    let names: BTreeSet<String> = own_names(default)?.iter().map(|name| name.to_ascii_lowercase()).collect();
    let main = entries.first().filter(|_| store.is_none()).map(|entry| entry.domain.clone()).unwrap_or_default();
    for name in names {
        // Commands look for the lowercase name only, so another spelling may not exist for them.
        let Some(path) = config::domain_path(default, &name).filter(|path| config::exists_or_link(path)) else {
            continue;
        };
        let found = if store.as_ref().is_some_and(|store| store.has(&name)) {
            (name, State::Unused, Some("domains.json has this domain and is used instead".into()))
        } else if name == main {
            (name, State::Unused, Some("the default file is for this domain and is used instead".into()))
        } else {
            state_of(&path, Some(&name))
        };
        entries.push(Entry::file(path, false, found));
    }
    Ok(entries)
}

/// The name of each file in `domains/`, as it is there but without `.env`, sorted. Not every one is a domain name.
pub(crate) fn own_names(default: &Path) -> Result<Vec<String>> {
    let directory = default.with_file_name("domains");
    let mut names: Vec<String> = match fs::read_dir(&directory) {
        Ok(files) => {
            files.filter_map(|file| file.ok()?.file_name().to_str()?.strip_suffix(".env").map(str::to_string)).collect()
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(_) => {
            return die(Problem::new(format!("could not read {}", directory.display()))
                .next(" — ", "check the directory permissions"))
        }
    };
    names.sort();
    Ok(names)
}

/// The entry of one record of `store`, beside the default file. `used` is the domain that commands use
/// without one.
fn of_record(default: &Path, store: &Store, domain: &str, used: Option<&str>) -> Entry {
    let place = Place::Split { env: default.to_path_buf(), domain: Some(domain.to_string()) };
    let tokens = store.token_names(domain).into_iter().map(|(field, name)| (field, name.to_string())).collect();
    let mut entry = Entry {
        domain: domain.to_string(),
        path: place.settings_path(),
        place,
        default: used == Some(domain),
        state: State::Ready,
        problem: None,
        tokens,
    };
    // Without a name, the settings would be those of no domain.
    let config = store.record(domain).and_then(|_| entry.config());
    let checked = config.and_then(|config| config.validate().map(|()| config));
    let (state, result) = match checked {
        Ok(config) => (State::Incomplete, config.ready()),
        Err(error) => (State::Invalid, Err(error)),
    };
    if let Err(error) = result {
        (entry.state, entry.problem) = (state, Some(reason(error)));
    }
    entry
}

fn reason(error: Error) -> Problem {
    error.problem().cloned().unwrap_or_else(|| "unreadable".into())
}

/// The domain, state and problem of one file. `named` is the domain in its file name.
pub(crate) fn state_of(path: &Path, named: Option<&str>) -> (String, State, Option<Problem>) {
    let invalid = |domain: &str, problem| (named.unwrap_or(domain).to_string(), State::Invalid, Some(problem));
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

/// On a fresh start, create `domains.json` and the `.env` beside it, which is kept if it is there with tokens. A
/// `domain` becomes the first one. Returns the files that this created; `None` when the start is not fresh.
pub fn init(default: &Path, domain: Option<&str>) -> Result<Option<Vec<PathBuf>>> {
    let mut store = Store::new();
    if let Some(domain) = domain {
        store.add(&domain.to_ascii_lowercase(), &Record::default())?;
    }
    create(default, &store, |files| config::create_files_if(files, || is_fresh(default)))
}

/// [`init`] for setup, with the settings of the first domain. The directory may be a symlink.
pub(crate) fn start(default: &Path, domain: &str, record: &Record) -> Result<Option<Vec<PathBuf>>> {
    let mut store = Store::new();
    store.add(&domain.to_ascii_lowercase(), record)?;
    create(default, &store, |files| config::create_files_for_setup(files, || is_fresh(default)))
}

/// Create the files of a fresh start with `save`, which checks again that it is one.
fn create(
    default: &Path,
    store: &Store,
    save: impl FnOnce(&[(PathBuf, Vec<u8>)]) -> Result<bool>,
) -> Result<Option<Vec<PathBuf>>> {
    if !is_fresh(default) {
        return Ok(None);
    }
    // .env is first: without domains.json the start is still fresh.
    let mut files = vec![(default.with_file_name("domains.json"), store.body()?)];
    if !config::exists_or_link(default) {
        files.insert(0, (default.to_path_buf(), config::SECRETS_TEMPLATE.into()));
    }
    let created = save(&files)?;
    Ok(created.then(|| files.into_iter().map(|(path, _)| path).collect()))
}

/// The place that commands use for this domain, if it has one. A default file or a `domains.json` that
/// cannot be read may be for this domain, so it is an error.
fn configured(default: &Path, domain: &str) -> Result<Option<Place>> {
    if let Some(store) = config::store_beside(default)? {
        return Ok(configured_in(default, &store, domain));
    }
    if config::exists_or_link(default) {
        let saved = config::read_file(default).map_err(|error| about(error, default.display()))?;
        if config::value_of(&saved, "DOMAIN").eq_ignore_ascii_case(domain) {
            return Ok(Some(Place::File(default.to_path_buf())));
        }
    }
    Ok(own_place(default, domain))
}

/// [`configured`] in the split layout, with `store` as `domains.json`.
fn configured_in(default: &Path, store: &Store, domain: &str) -> Option<Place> {
    if store.has(domain) {
        return Some(Place::Split { env: default.to_path_buf(), domain: Some(domain.to_string()) });
    }
    own_place(default, domain)
}

/// The domain's own file, if it exists.
fn own_place(default: &Path, domain: &str) -> Option<Place> {
    config::domain_path(default, domain).filter(|path| config::exists_or_link(path)).map(Place::File)
}

/// The lowercase domain and the path of its own file.
fn named(default: &Path, domain: &str) -> Result<(String, PathBuf)> {
    match config::domain_path(default, domain) {
        Some(path) => Ok((domain.to_ascii_lowercase(), path)),
        None => usage("DOMAIN must be a domain name such as example.com"),
    }
}

/// The settings of a domain that [`add`] was asked for.
#[derive(Clone, Debug)]
pub struct Added {
    pub domain: String,
    /// The domain's own file, or `domains.json`.
    pub path: PathBuf,
    /// False when the domain was already configured there, which is then left as it was.
    pub created: bool,
    /// Whether it is in `domains.json`, so that it uses the shared tokens.
    pub record: bool,
    /// The domain that is the default one because of this: `domains.json` named none before.
    pub new_default: Option<String>,
}

/// Give a domain a file of its own from the template, with only its `DOMAIN` set. In the split layout, give it
/// a record without settings.
pub fn add(default: &Path, domain: &str) -> Result<Added> {
    let (domain, path) = named(default, domain)?;
    if let Some(place) = configured(default, &domain)? {
        if let Place::File(path) = &place {
            config::read_file(path).map_err(|error| about(error, path.display()))?;
        }
        let record = matches!(place, Place::Split { .. });
        return Ok(Added { domain, path: place.settings_path(), created: false, record, new_default: None });
    }
    if config::store_beside(default)?.is_some() {
        let (created, new_default) = config::change_store(default, "nothing was saved", |store| {
            // Another program may have added it.
            Ok(if store.has(&domain) { (false, None) } else { (true, store.add(&domain, &Record::default())?) })
        })?;
        return Ok(Added { domain, path: default.with_file_name("domains.json"), created, record: true, new_default });
    }
    let body = config::with_settings(config::TEMPLATE.as_bytes(), &[("DOMAIN", &domain)]);
    config::create_files(&[(path.clone(), body)])?;
    Ok(Added { domain, path, created: true, record: false, new_default: None })
}

/// What [`import`] did.
#[derive(Clone, Debug)]
pub struct Import {
    /// In the order they were given.
    pub files: Vec<Imported>,
    /// The domain that is the default one because of this: `domains.json` named none before.
    pub new_default: Option<String>,
}

/// One file that [`import`] read.
#[derive(Clone, Debug)]
pub struct Imported {
    pub source: PathBuf,
    pub domain: String,
    /// The domain's own file, or `domains.json`.
    pub path: PathBuf,
    /// The permissions of the source, which is not changed.
    pub mode: u32,
    /// How it became a record, in the split layout; `None` for a copy, which has everything in the source.
    pub record: Option<ImportedRecord>,
}

#[derive(Clone, Debug)]
pub struct ImportedRecord {
    /// In the order of [`TOKEN_FIELDS`].
    pub tokens: [TokenUse; 3],
    /// The source has `DRY_RUN=1`, which a record cannot have.
    pub dry_run: bool,
    /// The keys of the named tokens in the source, which are not in `.env` because of this.
    pub named_tokens: Vec<String>,
}

impl Import {
    /// Whether the files became records in `domains.json`.
    pub fn is_split(&self) -> bool {
        self.files.iter().any(|file| file.record.is_some())
    }

    /// The keys of the shared tokens that were not set before.
    pub fn new_shared_tokens(&self) -> Vec<&'static str> {
        let records = self.files.iter().filter_map(|file| file.record.as_ref());
        let uses = records.flat_map(|record| record.tokens.iter().zip(TOKEN_FIELDS));
        uses.filter(|(used, _)| **used == TokenUse::SharedSet).map(|(_, (_, shared))| shared).collect()
    }

    /// What was imported, line by line: where each domain is and which tokens it uses, never their values.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for file in &self.files {
            lines.push(format!("Imported {}: {}", file.domain, file.path.display()));
            let uses = file.record.iter().flat_map(|record| record.tokens.iter().zip(TOKEN_FIELDS));
            lines.extend(uses.map(|(used, (_, shared))| format!("  {}", used.sentence(shared))));
        }
        lines.extend(self.new_default.iter().map(|new| format!("The default domain is {new}.")));
        lines
    }

    /// What is left where it was.
    pub fn note(&self) -> &'static str {
        if self.is_split() {
            "The original files are unchanged; they still hold their tokens."
        } else {
            "These are copies; the original files are unchanged."
        }
    }

    /// What the user should know about the sources. `preview` says how to get what `DRY_RUN=1` did.
    pub fn warnings(&self, preview: &str) -> Vec<String> {
        let mut warnings = Vec::new();
        for file in &self.files {
            let source = file.source.display().to_string();
            if file.mode & 0o077 != 0 {
                warnings.push(format!(
                    "{source} has mode {:o}, so other users may be able to read the tokens in it — delete it, or run: chmod 600 {}",
                    file.mode,
                    quoted(&source)
                ));
            }
            let Some(record) = &file.record else { continue };
            if record.dry_run {
                warnings.push(format!(
                    "{source} has DRY_RUN=1, which is not imported, so {} is not limited to a preview — {preview}",
                    file.domain
                ));
            }
            if !record.named_tokens.is_empty() {
                warnings.push(format!(
                    "not imported from {source}: {} — if a domain needs a named token, add it to .env yourself",
                    record.named_tokens.join(", ")
                ));
            }
        }
        warnings
    }
}

/// A configuration error about one of the files to import.
fn not_imported(error: Error, source: &Path) -> Error {
    about(error, format!("nothing was imported — {}", source.display()))
}

/// An error if [`import`] would refuse this file.
pub(crate) fn check_importable(default: &Path, source: &Path) -> Result<()> {
    checked(default, source, &[]).map(|_| ())
}

/// Copy existing configuration files, each to the own file of its `DOMAIN`. In the split layout, add a record
/// for each to `domains.json` instead, and its tokens to `.env` as [`match_tokens`] says. Every file is checked
/// first, and either all are imported or none. A source may have any mode; what is written is private.
pub fn import(default: &Path, sources: &[PathBuf]) -> Result<Import> {
    let mut imported: Vec<Imported> = Vec::new();
    let (mut files, mut settings) = (Vec::new(), Vec::new());
    for source in sources {
        let (file, bytes, saved) = checked(default, source, &imported).map_err(|error| not_imported(error, source))?;
        files.push((file.path.clone(), bytes));
        settings.push(saved);
        imported.push(file);
    }
    if config::store_beside(default)?.is_some() {
        return import_records(default, imported, &settings);
    }
    config::create_files(&files)?;
    Ok(Import { files: imported, new_default: None })
}

/// [`import`] in the split layout, for files with these settings.
fn import_records(default: &Path, mut files: Vec<Imported>, settings: &[Vec<(String, String)>]) -> Result<Import> {
    let tokens: Vec<FileTokens> =
        files.iter().zip(settings).map(|(file, saved)| FileTokens::new(&file.domain, saved)).collect();
    let (uses, new_default) = config::change_split(default, "nothing was imported", |env, store| {
        let matched = match_tokens(env, &store.all_token_keys(), &tokens);
        let mut new_default = None;
        for ((file, saved), uses) in files.iter().zip(settings).zip(matched.uses()) {
            // Another program may have added it.
            refuse_configured(&file.domain, configured_in(default, store, &file.domain))
                .map_err(|error| not_imported(error, &file.source))?;
            let default = store.add(&file.domain, &Record::from_file(saved, uses))?;
            new_default = new_default.or(default);
        }
        Ok((matched.changes().to_vec(), (matched.uses().to_vec(), new_default)))
    })?;
    for ((file, saved), tokens) in files.iter_mut().zip(settings).zip(uses) {
        let named = saved.iter().filter(|(key, token)| config::is_named_token(key) && !token.is_empty());
        file.path = default.with_file_name("domains.json");
        file.record = Some(ImportedRecord {
            tokens,
            dry_run: config::value_of(saved, "DRY_RUN") == "1",
            named_tokens: named.map(|(key, _)| key.clone()).collect(),
        });
    }
    Ok(Import { files, new_default })
}

/// An error if the domain has a `place` already.
fn refuse_configured(domain: &str, place: Option<Place>) -> Result<()> {
    match place {
        Some(place) => die(format!("{domain} is already configured in {}", place.settings_path().display())),
        None => Ok(()),
    }
}

/// A file to import, with its content and the assignments in it.
type Checked = (Imported, Vec<u8>, Vec<(String, String)>);

/// Where a file goes without `domains.json`, and what is in it. It must be one that commands would accept at mode
/// 600, for a domain that is not configured yet.
fn checked(default: &Path, source: &Path, imported: &[Imported]) -> Result<Checked> {
    if !config::exists_or_link(source) {
        let problem = Problem::new("the file does not exist");
        return config_error(problem.next("; ", "it must be a readable user-owned regular file"));
    }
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
    refuse_configured(&domain, configured(default, &domain)?)?;
    if let Some(other) = imported.iter().find(|other| other.domain == domain) {
        return die(format!("{} is for {domain} too", other.source.display()));
    }
    Ok((Imported { source: source.to_path_buf(), domain, path, mode, record: None }, bytes, saved))
}

/// What [`remove`] deleted.
#[derive(Clone, Debug)]
pub struct Removed {
    pub domain: String,
    /// The file that is gone, or `domains.json`, which no longer has the domain.
    pub path: PathBuf,
    /// What else changed in the split layout, when the domain was in `domains.json`.
    pub record: Option<RemovedRecord>,
}

#[derive(Clone, Debug)]
pub struct RemovedRecord {
    /// The default domain from now on, when it was the removed one and others are left.
    pub new_default: Option<String>,
    /// The keys of the named tokens in `.env` that no domain uses any more. They are still there.
    pub unused_tokens: Vec<String>,
    /// The domain's own file in `domains/`. `domains.json` went before it, and commands use it from now on.
    pub file: Option<PathBuf>,
}

/// Delete the domain's own file, never the default one. In the split layout, delete its record in
/// `domains.json` if it has one, and never a token. Unless the user has `approved` it, they are asked first,
/// and for a new default domain if it is that one.
pub fn remove(ctx: &Context<'_>, default: &Path, domain: &str, approved: bool) -> Result<Removed> {
    let (domain, path) = named(default, domain)?;
    let store = config::store_beside(default)?;
    if let Some(store) = store.as_ref().filter(|store| store.has(&domain)) {
        let file = Some(path).filter(|path| config::exists_or_link(path));
        let record = Some(remove_record(ctx, default, store, &domain, file, approved)?);
        return Ok(Removed { domain, path: default.with_file_name("domains.json"), record });
    }
    if !config::exists_or_link(&path) {
        if store.is_some() {
            return usage(format!("{domain} is not in domains.json"));
        }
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
    Ok(Removed { domain, path, record: None })
}

/// [`remove`] for a domain in `store`. The lock is not held during the questions, so what they were about is
/// checked again before the file is written.
fn remove_record(
    ctx: &Context<'_>,
    default: &Path,
    store: &Store,
    domain: &str,
    file: Option<PathBuf>,
    approved: bool,
) -> Result<RemovedRecord> {
    let is_default = |store: &Store| matches!(store.default_domain(), Ok(Some(default)) if default == domain);
    let others = |store: &Store| -> Vec<String> {
        store.domains().filter(|other| *other != domain && config::domain_valid(other)).map(String::from).collect()
    };
    let choices = if is_default(store) { others(store) } else { Vec::new() };
    let first = || {
        let problem = Problem::new(format!("{domain} is the default domain; nothing was removed"));
        problem.next(" — ", "to choose another one first, ").step(Step::DefaultDomain)
    };
    let new_default = if choices.is_empty() {
        None
    } else if approved {
        return die(first());
    } else {
        let question = format!("{domain} is the default domain. Which one is the default from now on?");
        match ctx.prompts.choose(&question, &choices).and_then(|index| choices.get(index)) {
            Some(chosen) => Some(chosen.clone()),
            None => return die(first()),
        }
    };
    let mut question =
        format!("Remove {domain} and its settings from {}?", default.with_file_name("domains.json").display());
    if let Some(new) = &new_default {
        question += &format!(" {new} becomes the default domain.");
    }
    if let Some(file) = &file {
        question += &format!(" Commands for {domain} then use the settings and tokens in {}.", file.display());
    }
    question += &format!(" No token is deleted. Nothing changes at Cloudflare: {domain} keeps forwarding mail.");
    if !approved && !ctx.prompts.confirm(&question) {
        return die("cancelled — nothing was removed");
    }
    let (new_default, unused) = config::change_store(default, "nothing was removed", |store| {
        let unused = store.tokens_only_for(domain);
        // A default that another program has changed since is not changed again.
        let new_default = new_default.filter(|_| is_default(store));
        if new_default.is_none() && is_default(store) && !others(store).is_empty() {
            return die(first());
        }
        if let Some(new) = &new_default {
            store.set_default(new)?;
        }
        if !store.remove(domain) {
            return die(format!("another program has removed {domain} from domains.json already"));
        }
        Ok((new_default, unused))
    })?;
    // Say nothing about a token that is not there. One in a file that cannot be read may be.
    let saved = config::read_file(default).ok();
    let is_there = |key: &String| saved.as_ref().is_none_or(|saved| !config::value_of(saved, key).is_empty());
    let unused_tokens = unused.into_iter().filter(is_there).collect();
    Ok(RemovedRecord { new_default, unused_tokens, file })
}

/// The domain that commands use without one, in the split layout: the default one, else the only one. `None`
/// when `domains.json` has no domain.
pub fn default_domain(default: &Path) -> Result<Option<String>> {
    split(default)?.implied_domain()
}

/// Make a domain in `domains.json` the default one, and return it in lowercase; false when it was already.
pub fn set_default(default: &Path, domain: &str) -> Result<(String, bool)> {
    let (domain, path) = named(default, domain)?;
    let store = split(default)?;
    if !store.has(&domain) {
        return config_error(if config::exists_or_link(&path) {
            Problem::new(format!("{domain} is configured in {}, not in domains.json", path.display()))
                .next("; ", "only a domain in domains.json can be the default")
        } else {
            Problem::new(format!("{domain} is not in domains.json")).next("; ", "add it first")
        });
    }
    if matches!(store.default_domain(), Ok(Some(default)) if default == domain) {
        return Ok((domain, false));
    }
    let domain = config::change_store(default, "nothing was saved", |store| store.set_default(&domain))?;
    Ok((domain, true))
}

/// The content of `domains.json`, for a command that only the split layout has.
fn split(default: &Path) -> Result<Store> {
    match config::store_beside(default)? {
        Some(store) => Ok(store),
        None if is_fresh(default) => config_error(
            Problem::new("no domain is configured yet, and there is no domains.json")
                .next("; ", "to create it, run ")
                .step(Step::CreateSettings),
        ),
        None => config_error(
            Problem::new("there is no domains.json, so the default domain is the one in the default file")
                .next("; ", "to choose another one, first run ")
                .step(Step::Migrate),
        ),
    }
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
