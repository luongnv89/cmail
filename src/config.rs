//! Literal private configuration. User content is parsed, never evaluated.
//!
//! Precedence: CLI options > environment variables > config file > defaults.
//! The file is `KEY=value` lines with shell-style quoting, mode 600, owned by
//! the user, and never a symlink. Writes replace it by a same-directory rename.
//!
//! A domain may have a file of its own, `domains/<domain>.env` beside the default file. With
//! `domains.json` beside it, a file named `.env` holds only tokens: the split layout ([`Place`]). Each
//! setting keeps its name from [`KEYS`] there, and [`Config`] reads and saves it in the right file.
//! Any program may write to a file at any time, so every change holds a lock from reading it to the
//! rename ([`Locked`]).

use crate::context::Context;
use crate::error::{about, config_error, die, hinted, Error, Input, Problem, Result, Step};
use crate::forward::quoted;
use crate::store::{named_key, shown, Record, Store};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub const KEYS: [&str; 13] = [
    "DOMAIN",
    "DEST_EMAIL",
    "ADDRESSES",
    "NOTIFY_FROM",
    "SAVED_INBOXES",
    "CLOUDFLARE_API_TOKEN",
    "CF_SENDING_TOKEN",
    "REGISTRAR",
    "GDDY_ENV",
    "GDDY_PAT",
    "CF_ZONE_ID",
    "CF_ACCOUNT_ID",
    "DRY_RUN",
];

/// A file with every setting of one domain.
pub const TEMPLATE: &str = include_str!("../.env.example");

/// A file with tokens only, for the domains in `domains.json` beside it.
pub const SECRETS_TEMPLATE: &str = include_str!("../secrets.env.example");

/// Whether a file may set `key`: one of [`KEYS`], or a named token.
pub fn key_valid(key: &str) -> bool {
    KEYS.contains(&key) || is_named_token(key)
}

pub fn is_secret(key: &str) -> bool {
    matches!(key, "CLOUDFLARE_API_TOKEN" | "CF_SENDING_TOKEN" | "GDDY_PAT") || is_named_token(key)
}

/// Whether `key` is a secret with a name after it, such as `CF_SENDING_TOKEN__CLIENT`: a token for the
/// domains that name it. These are not in [`KEYS`], so cmail reads them from files only, never from
/// the environment.
pub(crate) fn is_named_token(key: &str) -> bool {
    let name_valid = |name: &str| {
        !name.is_empty() && name.bytes().all(|b| !b.is_ascii_lowercase() && token_name_byte(b.to_ascii_lowercase()))
    };
    key.split_once("__").is_some_and(|(shared, name)| is_secret(shared) && name_valid(name))
}

/// A byte of a token's name as `domains.json` has it; the key in `.env` has the name in uppercase.
pub(crate) fn token_name_byte(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
}

fn nonempty_env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

/// The file the user chose, if any, as it was given.
pub fn chosen_path(cli: Option<&str>) -> Option<String> {
    cli.map(str::to_string).or_else(|| nonempty_env("CMAIL_CONFIG")).or_else(|| nonempty_env("ENV_FILE"))
}

/// Whether the user chose a file, with `--config` or the environment.
pub fn is_chosen(cli: Option<&str>) -> bool {
    chosen_path(cli).is_some()
}

/// `--config` > `CMAIL_CONFIG` > `ENV_FILE` > `${XDG_CONFIG_HOME:-~/.config}/cmail/.env`.
/// Relative paths resolve against the working directory. Empty values count as unset.
pub fn resolve_path(cli: Option<&str>) -> PathBuf {
    chosen_path(cli).map_or_else(default_path, |path| absolute(PathBuf::from(path)))
}

/// The file used when the user chooses none: `${XDG_CONFIG_HOME:-~/.config}/cmail/.env`.
pub fn default_path() -> PathBuf {
    let base = nonempty_env("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(nonempty_env("HOME").unwrap_or_else(|| "/".into())).join(".config"));
    absolute(base.join("cmail").join(".env"))
}

/// The environment variable that chooses a file instead of the default one, if any.
pub fn chosen_by() -> Option<&'static str> {
    ["CMAIL_CONFIG", "ENV_FILE"].into_iter().find(|name| nonempty_env(name).is_some())
}

fn absolute(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        std::env::current_dir().map(|dir| dir.join(&path)).unwrap_or(path)
    }
}

/// Where the settings of a domain are. [`Place::at`] says which place a path means.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Place {
    /// One file with every setting and token.
    File(PathBuf),
    /// The split layout: the tokens in `env`, and the settings of each domain in `domains.json` beside
    /// it. `domain` is the one the path was for, if it was for one.
    Split { env: PathBuf, domain: Option<String> },
}

impl Place {
    /// The place that `path` means. The path of a domain's own file still means that domain once the
    /// file is gone and `domains.json` has the domain, so scripts that name the file keep working.
    pub fn at(path: &Path) -> Result<Place> {
        if store_path(path).is_some() {
            return Ok(Place::Split { env: path.to_path_buf(), domain: None });
        }
        if let Some((env, domain)) = parse_own_path(path).filter(|_| !exists_or_link(path)) {
            if store_beside(&env)?.is_some_and(|store| store.has(&domain)) {
                return Ok(Place::Split { env, domain: Some(domain) });
            }
        }
        Ok(Place::File(path.to_path_buf()))
    }

    /// The file that holds the tokens, and in a single file everything else too.
    pub fn path(&self) -> &Path {
        match self {
            Place::File(path) | Place::Split { env: path, .. } => path,
        }
    }

    /// The file that holds the settings of the domain.
    pub fn settings_path(&self) -> PathBuf {
        match self {
            Place::File(path) => path.clone(),
            Place::Split { env, .. } => env.with_file_name(STORE_NAME),
        }
    }

    /// The domain that [`Config::read`] uses in the split layout when the options give `given`: that one,
    /// else an exported `DOMAIN`, else the one the path is for. Lowercase; `None` for a single file.
    pub fn domain(&self, given: Option<&str>) -> Option<String> {
        let Place::Split { domain: of_path, .. } = self else { return None };
        let exported = || std::env::var_os("DOMAIN").map(|domain| domain.to_string_lossy().into_owned());
        let given = given.filter(|domain| !domain.is_empty()).map(str::to_string);
        let domain = given.or_else(exported).or_else(|| of_path.clone())?;
        (!domain.is_empty()).then(|| domain.to_ascii_lowercase())
    }
}

const STORE_NAME: &str = "domains.json";

/// `domains.json` beside `path`, if there is one and `path` is named `.env`. One that cannot be read
/// counts too: its error must show, instead of `.env` being read as a single file.
fn store_path(path: &Path) -> Option<PathBuf> {
    let store = path.with_file_name(STORE_NAME);
    (path.file_name() == Some(".env".as_ref()) && exists_or_link(&store)).then_some(store)
}

/// The content of `domains.json` beside `path` in the split layout; `None` when `path` is a single file.
pub fn store_beside(path: &Path) -> Result<Option<Store>> {
    store_path(path).map(|store| Store::read(&store)).transpose()
}

/// For `<dir>/domains/<domain>.env`, `<dir>/.env` and the lowercase domain.
fn parse_own_path(path: &Path) -> Option<(PathBuf, String)> {
    let directory = path.parent().filter(|directory| directory.file_name() == Some("domains".as_ref()))?;
    let domain = path.file_name()?.to_str()?.strip_suffix(".env")?.to_ascii_lowercase();
    Some((directory.with_file_name(".env"), domain))
}

/// The `.env` and the domain that the path of a domain's own file stood for, when the file is gone and the
/// `domains.json` beside that `.env` does not have the domain either, such as after `cmail domains remove`.
pub fn removed_domain(path: &Path) -> Option<(PathBuf, String)> {
    let (env, domain) = parse_own_path(path).filter(|(_, domain)| domain_valid(domain) && !exists_or_link(path))?;
    let store = store_beside(&env).ok()??;
    (!store.has(&domain)).then_some((env, domain))
}

/// Where the settings of `domain` belong when the user chose no file: in the default file if it is for
/// this domain, or for none yet, and otherwise in the domain's own file, which may not exist. In the
/// split layout the default file stands for every domain.
pub fn home_path(domain: &str) -> PathBuf {
    home_path_in(&default_path(), domain)
}

/// [`home_path`] with `default` as the default file, such as the one a program was given to use.
pub fn home_path_in(default: &Path, domain: &str) -> PathBuf {
    match store_beside(default) {
        Ok(None) => {}
        // A file in domains/ is not hidden by domains.json: it stays in use until its domain is there.
        Ok(Some(store)) if !store.has(domain) => {
            let own = domain_path(default, domain).filter(|path| exists_or_link(path));
            return own.unwrap_or_else(|| default.to_path_buf());
        }
        // Reading the default file reports a domains.json that cannot be read.
        _ => return default.to_path_buf(),
    }
    if let Some(own) = own_file(default, domain) {
        return own;
    }
    let of_another = read_file(default).is_ok_and(|saved| {
        let saved = value_of(&saved, "DOMAIN");
        !saved.is_empty() && !saved.eq_ignore_ascii_case(domain)
    });
    domain_path(default, domain).filter(|_| of_another).unwrap_or_else(|| default.to_path_buf())
}

/// Whether `path` is in `domains/` beside the default file.
pub fn is_own_file(path: &Path) -> bool {
    path.parent() == Some(&default_path().with_file_name("domains"))
}

/// Where `domain` is configured apart from the default file: `domains/<domain>.env` beside it, lowercase.
/// `None` when it is not a domain name, so no other path can be named.
pub fn domain_path(default: &Path, domain: &str) -> Option<PathBuf> {
    let name = format!("{}.env", domain.to_ascii_lowercase());
    domain_valid(domain).then(|| default.with_file_name("domains").join(name))
}

/// The domain's own file if it exists. A default file for the same domain goes first: it is what
/// cmail uses without a domain, and existing setups have only that.
fn own_file(default: &Path, domain: &str) -> Option<PathBuf> {
    let own = domain_path(default, domain).filter(|path| exists_or_link(path))?;
    (!saved_for(default, domain)).then_some(own)
}

/// Whether the file at `path` is readable and has this `DOMAIN`, which a split `.env` never does.
pub fn saved_for(path: &Path, domain: &str) -> bool {
    store_path(path).is_none()
        && read_file(path).is_ok_and(|saved| value_of(&saved, "DOMAIN").eq_ignore_ascii_case(domain))
}

/// A configuration file, and the domain to use it for when that is given apart from it.
#[derive(Clone, Debug)]
pub struct Source {
    pub path: PathBuf,
    pub domain: Option<String>,
}

impl From<PathBuf> for Source {
    fn from(path: PathBuf) -> Source {
        Source { path, domain: None }
    }
}

impl Source {
    pub fn place(&self) -> Result<Place> {
        Place::at(&self.path)
    }

    pub fn overrides(&self) -> Overrides {
        Overrides { domain: self.domain.clone(), ..Overrides::default() }
    }
}

/// The environment variables that change what a file says in a run with these overrides, by name. In the
/// split layout, those that replace a value that is saved for the domain of the run: not a default, and not
/// `DRY_RUN`, which is never saved there.
pub fn exported(path: &Path, overrides: &Overrides) -> Vec<&'static str> {
    let Ok(used) = Config::read(path.into(), overrides) else { return Vec::new() };
    let stored = used.chosen.as_ref().map(|_| used.reread().ok().flatten().unwrap_or_default());
    let domain = used.chosen.as_ref().map(|chosen| chosen.name.clone()).or(overrides.domain.clone());
    let Ok(saved) = Config::merge(path.into(), unset(), &Overrides { domain, ..overrides.clone() }) else {
        return Vec::new();
    };
    let replaced = |key: &str| {
        used.get(key) != saved.get(key)
            && stored.as_ref().is_none_or(|stored: &Settings| !value_of(stored, key).is_empty())
    };
    KEYS.into_iter().filter(|key| std::env::var_os(key).is_some() && replaced(key)).collect()
}

/// The value of `key` among a file's assignments; empty when it has none.
pub fn value_of<'a>(saved: &'a [(String, String)], key: &str) -> &'a str {
    saved.iter().find(|(k, _)| k == key).map(|(_, value)| value.as_str()).unwrap_or_default()
}

/// The settings that `saved` has a value for and that do not belong in a file with only tokens, by name.
pub fn domain_settings(saved: &[(String, String)]) -> Vec<&'static str> {
    KEYS.into_iter().filter(|key| !is_secret(key) && !value_of(saved, key).is_empty()).collect()
}

/// The settings that cmail ignores in a split `.env`, by name. An older cmail may have saved them there.
/// None when the file cannot be read, which every command that uses it reports.
pub fn ignored(place: &Place) -> Vec<&'static str> {
    match place {
        Place::File(_) => Vec::new(),
        Place::Split { env, .. } => read_file(env).map(|saved| domain_settings(&saved)).unwrap_or_default(),
    }
}

/// Values given on the command line (setup, list, forward), or typed into the desktop app.
#[derive(Default, Clone, Debug)]
pub struct Overrides {
    pub domain: Option<String>,
    pub destination: Option<String>,
    pub addresses: Option<String>,
    pub registrar: Option<String>,
    /// A Cloudflare API token held only in memory until setup has checked and saved it.
    pub token: Option<String>,
    /// The GoDaddy environment and token a domain was chosen with, so the setup run uses the same ones.
    /// A single file is saved with both, an empty token included. A token that is shared, or named for the
    /// domain, is never changed by them.
    pub godaddy_env: Option<String>,
    pub godaddy_pat: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub path: PathBuf,
    /// Every one of [`KEYS`], and the named tokens of the file.
    values: HashMap<String, Option<String>>,
    /// The domain whose settings these are, in the split layout only.
    chosen: Option<Chosen>,
    /// The answers that setup has not saved yet, while it does not know the domain.
    held: Option<Held>,
}

/// Answers given to setup that are only in memory, because it does not know yet which domain they are for.
#[derive(Clone, Debug)]
struct Held {
    /// Their keys, in the order they were given.
    keys: Vec<String>,
    /// Whether they go to a new `domains.json`, with their domain as the first one.
    fresh: bool,
}

/// The domain that is used in the split layout.
#[derive(Clone, Debug)]
struct Chosen {
    /// Lowercase; empty when none was given.
    name: String,
    /// Its settings when they were read, empty once this run has added it; `None` when `domains.json` does
    /// not have it.
    record: Option<Record>,
}

impl Chosen {
    /// Each shared token that the domain does not use, with the key in `.env` of the one it uses instead.
    fn named_tokens(&self) -> impl Iterator<Item = (&'static str, String)> + '_ {
        self.record.iter().flat_map(Record::named_tokens)
    }

    /// The key in `.env` that has the domain's value of the token `key`.
    fn token_key(&self, key: &str) -> String {
        self.named_tokens().find(|(shared, _)| *shared == key).map_or(key.to_string(), |(_, named)| named)
    }
}

/// What `env` and `store` say for `domain`, under the names a single file has. Read `store` first: a save
/// replaces `.env` first, so a record never names a token that this does not see yet.
fn read_split(env: &Path, store: &Store, domain: &str) -> Result<(Settings, Chosen)> {
    // The error names the file, because the settings are in the other one.
    let read = || read_private(env).and_then(|bytes| parse(&bytes)).map_err(|error| about(error, env.display()));
    split_settings(store, domain, || if exists_or_link(env) { read() } else { Ok(Vec::new()) })
}

/// [`read_split`] with `read_env` for the assignments in `.env`.
fn split_settings(
    store: &Store,
    domain: &str,
    read_env: impl FnOnce() -> Result<Settings>,
) -> Result<(Settings, Chosen)> {
    let name = domain.to_ascii_lowercase();
    let record = if name.is_empty() { None } else { store.record(&name)? };
    let chosen = Chosen { name, record };
    let mut saved = read_env()?;
    saved.retain(|(key, _)| is_secret(key)); // [`ignored`] names the others
    for (shared, named) in chosen.named_tokens() {
        let token = value_of(&saved, &named).to_string(); // empty if missing, never the shared one
        saved.retain(|(key, _)| key != shared);
        saved.push((shared.into(), token));
    }
    if let Some(record) = &chosen.record {
        saved.push(("DOMAIN".into(), chosen.name.clone()));
        saved.extend(record.settings().map(|(key, value)| (key.to_string(), value)));
    }
    Ok((saved, chosen))
}

/// Settings by name, in file order.
type Settings = Vec<(String, String)>;

/// What the files of `place` say for `domain`, without the environment or defaults, and in the split layout
/// what a save needs. Without `domain`, for the one that the path of `place` is for.
fn read_saved(place: &Place, domain: Option<&str>) -> Result<(Settings, Option<LockedSplit>)> {
    let path = place.path();
    let Some(store) = store_beside(path)? else { return Ok((read_file(path)?, None)) };
    let of_path = match place {
        Place::Split { domain, .. } => domain.as_deref(),
        Place::File(_) => None,
    };
    let (saved, chosen) = read_split(path, &store, domain.or(of_path).unwrap_or_default())?;
    Ok((saved, Some(LockedSplit { store, chosen })))
}

fn no_domain<T>() -> Result<T> {
    let message = "is required, because domains.json has the settings of each domain; nothing was saved";
    config_error(Problem::with(Input::Domain, message))
}

fn no_record<T>(domain: &str) -> Result<T> {
    config_error(
        Problem::new(format!("{domain} is not in domains.json; nothing was saved"))
            .next("; ", "to add it, run ")
            .step(Step::Setup)
            .and(" for that domain"),
    )
}

fn domain_is_fixed<T>() -> Result<T> {
    config_error("DOMAIN cannot be changed: domains.json has the settings of each domain; nothing was saved")
}

/// Every setting without a value.
fn unset() -> HashMap<String, Option<String>> {
    KEYS.into_iter().map(|key| (key.to_string(), None)).collect()
}

/// Whether anything has this name, a broken symlink included.
pub fn exists_or_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn printable(byte: u8) -> bool {
    (0x20..=0x7e).contains(&byte)
}

/// One raw assignment word to its literal value, with shell quoting rules but
/// no expansions, commands, or unquoted shell syntax.
pub fn literal(raw: &[u8], number: usize) -> Result<String> {
    #[derive(PartialEq)]
    enum Quote {
        None,
        Single,
        Double,
    }
    let unsupported = || config_error(format!("line {number}: unsupported character"));
    let mut state = Quote::None;
    let mut out = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        let ch = raw[i];
        i += 1;
        if !(printable(ch) || ch == b'\t') {
            return unsupported();
        }
        if state == Quote::Single {
            if ch == b'\'' {
                state = Quote::None;
            } else {
                out.push(ch);
            }
            continue;
        }
        match ch {
            b'\\' => {
                let Some(&next) = raw.get(i) else {
                    return config_error(format!("line {number}: dangling escape"));
                };
                i += 1;
                if !(printable(next) || next == b'\t') {
                    return unsupported();
                }
                if state == Quote::Double && !matches!(next, b'\\' | b'"' | b'$' | b'`') {
                    out.push(b'\\');
                }
                out.push(next);
            }
            b'"' => state = if state == Quote::Double { Quote::None } else { Quote::Double },
            b'\'' => {
                if state == Quote::Double {
                    out.push(ch);
                } else {
                    state = Quote::Single;
                }
            }
            b'$' | b'`' => {
                return config_error(
                    Problem::new(format!("line {number}: expansions/commands are not allowed"))
                        .next("; ", "use literal KEY=value assignments"),
                )
            }
            _ => {
                if state == Quote::None && b" \t;&|<>()~*?[]{}".contains(&ch) {
                    return config_error(
                        Problem::new(format!("line {number}: quote spaces and remove shell syntax"))
                            .next("; ", "use literal KEY=value assignments"),
                    );
                }
                out.push(ch);
            }
        }
    }
    if state != Quote::None {
        return config_error(
            Problem::new(format!("line {number}: invalid quoting")).next("; ", "check shell assignment syntax"),
        );
    }
    Ok(String::from_utf8(out).expect("printable ASCII"))
}

/// Check the file is private, then parse every assignment (no evaluation).
pub fn read_file(path: &Path) -> Result<Vec<(String, String)>> {
    parse(&read_private(path)?).map_err(|error| hinted(error, format!("correct {}", path.display())))
}

/// The content of a file that only the user can read.
pub(crate) fn read_private(path: &Path) -> Result<Vec<u8>> {
    let shown = path.display().to_string();
    let (bytes, mode) = read_owned(path).map_err(|error| hinted(error, format!("check {shown}")))?;
    if mode != 0o600 {
        let problem = Problem::new("selected config must have mode 600 (chmod 600 on the selected file)");
        return config_error(problem.hint(format!("chmod 600 {}", quoted(&shown))));
    }
    Ok(bytes)
}

/// The content and the mode of a regular file the user owns, whatever its mode is.
pub fn read_owned(path: &Path) -> Result<(Vec<u8>, u32)> {
    match read_regular(path, u64::MAX) {
        Some(read) => Ok(read),
        None => config_error("selected config must be a readable user-owned regular file, not a symlink"),
    }
}

/// At most `max` bytes and the mode of a regular file the user owns; `None` for anything else. The checks
/// are on the open file, so no other program can put a different one in its place after them.
pub(crate) fn read_regular(path: &Path, max: u64) -> Option<(Vec<u8>, u32)> {
    // Without O_NONBLOCK, opening a FIFO waits for a writer.
    let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK;
    let file = fs::OpenOptions::new().read(true).custom_flags(flags).open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(max).read_to_end(&mut bytes).ok()?;
    Some((bytes, meta.mode() & 0o7777))
}

/// Every assignment in the content of a configuration file.
pub fn parse(bytes: &[u8]) -> Result<Vec<(String, String)>> {
    if bytes.len() > 65536 {
        return config_error("selected config exceeds 64 KiB");
    }
    if bytes.contains(&0) {
        return config_error("selected config contains unsupported controls");
    }
    let mut seen = Vec::new();
    let mut assignments = Vec::new();
    let text = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    if bytes.is_empty() {
        return Ok(assignments);
    }
    for (index, line) in text.split(|&b| b == b'\n').enumerate() {
        let number = index + 1;
        if line.ends_with(b"\r") {
            let problem = Problem::new(format!("line {number}: Windows line endings (CRLF)"));
            return config_error(problem.next("; ", "save the file with LF line endings"));
        }
        if line.iter().any(|&b| b != b'\t' && (b < 0x20 || b == 0x7f)) {
            return config_error(format!("line {number}: unsupported controls"));
        }
        let start = line.iter().position(|&b| b != b' ' && b != b'\t').unwrap_or(line.len());
        let end = line.iter().rposition(|&b| b != b' ' && b != b'\t').map_or(start, |p| p + 1);
        let line = &line[start..end.max(start)];
        if line.is_empty() || line[0] == b'#' {
            continue;
        }
        let eq = line.iter().position(|&b| b == b'=');
        let key_ok = eq.is_some_and(|eq| {
            let key = &line[..eq];
            !key.is_empty()
                && (key[0].is_ascii_uppercase() || key[0] == b'_')
                && key.iter().all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        });
        let Some(eq) = eq.filter(|_| key_ok) else {
            return config_error(format!("line {number}: use NAME=value, no spaces around '='"));
        };
        let key = String::from_utf8_lossy(&line[..eq]).to_string();
        if !key_valid(&key) {
            return config_error(format!("line {number}: unsupported key"));
        }
        if seen.contains(&key) {
            return config_error(format!("line {number}: duplicate {key} assignment"));
        }
        let value = literal(&line[eq + 1..], number)?;
        seen.push(key.clone());
        assignments.push((key, value));
    }
    Ok(assignments)
}

pub fn domain_valid(value: &str) -> bool {
    if value.len() > 253 || !value.contains('.') || value.ends_with('.') {
        return false;
    }
    let labels: Vec<&str> = value.split('.').collect();
    let label_ok = |l: &&str| {
        let b = l.as_bytes();
        !b.is_empty()
            && b.len() <= 63
            && b[0].is_ascii_alphanumeric()
            && b[b.len() - 1].is_ascii_alphanumeric()
            && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
    };
    let last = labels.last().unwrap();
    labels.iter().all(label_ok) && (2..=63).contains(&last.len()) && last.bytes().all(|c| c.is_ascii_alphabetic())
}

pub fn local_valid(value: &str) -> bool {
    let b = value.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_alphanumeric()
        && b.iter().all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(c))
        // RFC 5321 dot-atom: dots only between atoms; Cloudflare rejects the rest.
        && !value.ends_with('.')
        && !value.contains("..")
}

/// Split ADDRESSES into trimmed local parts (spaces only, as the setup always did).
pub fn address_list(value: &str) -> Vec<String> {
    value.split(',').map(|item| item.trim_matches(' ').to_string()).filter(|item| !item.is_empty()).collect()
}

fn email_valid(value: &str) -> bool {
    value.split_once('@').is_some_and(|(local, domain)| local_valid(local) && domain_valid(domain))
}

/// Whether `value` looks like an email address at all. Looser than `email_valid`, which
/// limits what the configuration can hold: a Cloudflare destination may also have other
/// characters in the local part (o'brien@example.net) or an internationalized domain.
pub fn email_shaped(value: &str) -> bool {
    let local_char = |c: char| match c {
        _ if c.is_ascii() => c.is_ascii_alphanumeric() || ".!#$%&'*+-/=?^_`{|}~".contains(c),
        _ => !c.is_whitespace() && !c.is_control(),
    };
    let label_char = |c: char| c.is_ascii_alphanumeric() || c == '-' || (!c.is_ascii() && local_char(c));
    value.split_once('@').is_some_and(|(local, domain)| {
        !local.is_empty()
            && local.chars().all(local_char)
            && domain.contains('.')
            && domain.split('.').all(|label| !label.is_empty() && label.chars().all(label_char))
    })
}

pub fn contains_email(list: &[String], email: &str) -> bool {
    list.iter().any(|item| item.eq_ignore_ascii_case(email))
}

/// Split SAVED_INBOXES (`address:inbox,inbox` entries separated by one space) into each
/// address and its inboxes; `None` when malformed. No email can hold a separator.
pub fn parse_saved(value: &str) -> Option<Vec<(String, Vec<String>)>> {
    let mut entries: Vec<(String, Vec<String>)> = Vec::new();
    if value.is_empty() {
        return Some(entries);
    }
    for entry in value.split(' ') {
        let (address, list) = entry.split_once(':')?;
        if !email_valid(address) || entries.iter().any(|(a, _)| a.eq_ignore_ascii_case(address)) {
            return None;
        }
        let mut inboxes: Vec<String> = Vec::new();
        for inbox in list.split(',') {
            if !email_valid(inbox) || contains_email(&inboxes, inbox) {
                return None;
            }
            inboxes.push(inbox.to_string());
        }
        entries.push((address.to_string(), inboxes));
    }
    Some(entries)
}

pub fn format_saved(entries: &[(String, Vec<String>)]) -> String {
    entries.iter().map(|(address, inboxes)| format!("{address}:{}", inboxes.join(","))).collect::<Vec<_>>().join(" ")
}

pub fn field_valid(key: &str, value: &str) -> bool {
    match key {
        "DOMAIN" => domain_valid(value),
        "DEST_EMAIL" => email_valid(value),
        "ADDRESSES" => {
            if value.starts_with(',') || value.ends_with(',') || value.contains(",,") {
                return false;
            }
            let items: Vec<&str> = value.split(',').map(|i| i.trim_matches(' ')).collect();
            let mut seen = Vec::new();
            for item in &items {
                if !local_valid(item) || seen.contains(item) {
                    return false;
                }
                seen.push(item);
            }
            !items.is_empty()
        }
        "NOTIFY_FROM" => local_valid(value),
        "SAVED_INBOXES" => !value.is_empty() && parse_saved(value).is_some(),
        "REGISTRAR" => matches!(value, "manual" | "godaddy"),
        "GDDY_ENV" => matches!(value, "prod" | "ote"),
        "CF_ACCOUNT_ID" | "CF_ZONE_ID" => value.len() == 32 && value.bytes().all(|c| c.is_ascii_hexdigit()),
        "DRY_RUN" => matches!(value, "0" | "1"),
        _ => is_secret(key) && value.bytes().all(printable),
    }
}

/// What `key` takes, for a hint after a value that [`field_valid`] refuses; `None` for a key that no file has.
pub fn accepted(key: &str) -> Option<&'static str> {
    Some(match key {
        "DOMAIN" => "a domain name such as example.com, without https:// or a path",
        "DEST_EMAIL" => "an email address such as you@example.net, with only letters, digits and . _ + - before the @",
        "ADDRESSES" => "local parts separated by commas, such as hello,contact, each once and without @DOMAIN",
        "NOTIFY_FROM" => "one local part, such as alerts, without @DOMAIN",
        "SAVED_INBOXES" => "ADDRESS:INBOX,INBOX entries separated by one space, all of them full email addresses",
        "REGISTRAR" => "manual or godaddy",
        "GDDY_ENV" => "prod or ote",
        "CF_ZONE_ID" | "CF_ACCOUNT_ID" => "an ID of 32 hexadecimal digits, from the Cloudflare dashboard",
        "DRY_RUN" => "0 or 1",
        _ if is_secret(key) => "a token in printable ASCII characters, without tabs",
        _ => return None,
    })
}

/// A setting with a value that is not valid: `what` says so after its name. The value is never shown.
fn refused(key: &str, what: &str) -> Problem {
    let problem = Problem::new(format!("{key} {what}"));
    match accepted(key) {
        Some(accepted) => problem.hint(format!("{key} takes {accepted}")),
        None => problem,
    }
}

impl Config {
    /// Merge environment > file > defaults, then apply CLI overrides. Only file
    /// problems fail here; field checks are in [`Config::validate`].
    pub fn read(path: PathBuf, overrides: &Overrides) -> Result<Config> {
        let exported = |key| std::env::var_os(key).map(|v| v.to_string_lossy().into_owned());
        Config::merge(path, KEYS.into_iter().map(|key| (key.to_string(), exported(key))).collect(), overrides)
    }

    /// What the file itself says, with defaults but without the environment.
    pub fn saved(path: PathBuf) -> Result<Config> {
        Config::merge(path, unset(), &Overrides::default())
    }

    /// [`Config::saved`] for a domain in the split layout, with its tokens in `env`. Not by the path of its own
    /// file, which can still be there.
    pub fn saved_in_split(env: PathBuf, domain: &str) -> Result<Config> {
        Config::merge(env, unset(), &Overrides { domain: Some(domain.to_string()), ..Overrides::default() })
    }

    /// What `domain` has when a single file for it, or for none, holds `saved`. With defaults, but without the
    /// environment.
    pub(crate) fn of_file(saved: Settings, domain: &str) -> Config {
        let overrides = Overrides { domain: Some(domain.to_string()), ..Overrides::default() };
        Config::assemble(PathBuf::new(), unset(), &overrides, saved, None)
    }

    /// The same in the split layout, when `.env` holds `env` and `domains.json` holds `store`.
    pub(crate) fn of_split(env: Settings, store: &Store, domain: &str) -> Result<Config> {
        let (saved, chosen) = split_settings(store, domain, || Ok(env))?;
        let overrides = Overrides { domain: Some(domain.to_string()), ..Overrides::default() };
        Ok(Config::assemble(PathBuf::new(), unset(), &overrides, saved, Some(chosen)))
    }

    fn merge(path: PathBuf, mut values: HashMap<String, Option<String>>, overrides: &Overrides) -> Result<Config> {
        let place = Place::at(&path)?;
        let path = place.path().to_path_buf();
        if let Place::Split { domain: Some(domain), .. } = place {
            values.entry("DOMAIN".into()).or_default().get_or_insert(domain);
        }
        let current = values.get("DOMAIN").cloned().flatten().unwrap_or_default();
        let domain = overrides.domain.clone().filter(|domain| !domain.is_empty()).unwrap_or(current.clone());
        if !current.is_empty() && !domain.eq_ignore_ascii_case(&current) {
            values.insert("CF_ZONE_ID".into(), None); // an exported one is not for the domain in the options
        }
        let (saved, chosen) = if let Some(store) = store_beside(&path)? {
            let (saved, chosen) = read_split(&path, &store, &domain)?;
            (saved, Some(chosen))
        } else if exists_or_link(&path) {
            (read_file(&path)?, None)
        } else {
            (Vec::new(), None)
        };
        Ok(Config::assemble(path, values, overrides, saved, chosen))
    }

    /// Put `saved`, the defaults and the options around `values`, those of the environment.
    fn assemble(
        path: PathBuf,
        mut values: HashMap<String, Option<String>>,
        overrides: &Overrides,
        saved: Settings,
        chosen: Option<Chosen>,
    ) -> Config {
        let of_file = || value_of(&saved, "DOMAIN").to_string();
        let file_domain = chosen.as_ref().map_or_else(of_file, |chosen| chosen.name.clone());
        for (key, value) in saved {
            values.entry(key).or_default().get_or_insert(value);
        }
        let mut config = Config { path, values, chosen, held: None };
        for (key, default) in [("GDDY_ENV", "prod"), ("ADDRESSES", "hello"), ("DRY_RUN", "0")] {
            if !config.is_set(key) {
                config.put(key, default);
            }
        }
        if config.get("REGISTRAR").is_empty() {
            config.put("REGISTRAR", "manual");
        }
        for (key, value) in [
            ("REGISTRAR", &overrides.registrar),
            ("DOMAIN", &overrides.domain),
            ("DEST_EMAIL", &overrides.destination),
            ("ADDRESSES", &overrides.addresses),
            ("CLOUDFLARE_API_TOKEN", &overrides.token),
        ] {
            if let Some(value) = value.as_ref().filter(|v| !v.is_empty()) {
                config.put(key, value);
            }
        }
        // The GoDaddy pair travels together, so the run uses exactly the environment and token the
        // domain was chosen with: an empty token override hides a saved one, because the domain was
        // chosen without a token.
        if let Some(env) = overrides.godaddy_env.as_ref().filter(|v| !v.is_empty()) {
            config.put("GDDY_ENV", env);
        }
        if let Some(pat) = &overrides.godaddy_pat {
            config.put("GDDY_PAT", pat);
        }
        // A domain override must never reuse a zone ID belonging to the saved domain.
        let domain = config.get("DOMAIN").to_ascii_lowercase();
        if !domain.is_empty() {
            config.put("DOMAIN", &domain);
        }
        let file_domain = file_domain.to_ascii_lowercase();
        if !file_domain.is_empty() && domain != file_domain {
            config.put("CF_ZONE_ID", "");
        }
        config
    }

    /// Read and validate (the old `config_load`).
    pub fn load(path: PathBuf, overrides: &Overrides) -> Result<Config> {
        let config = Config::read(path, overrides)?;
        config.validate()?;
        Ok(config)
    }

    pub fn get(&self, key: &str) -> &str {
        self.values.get(key).and_then(|v| v.as_deref()).unwrap_or("")
    }

    pub fn is_set(&self, key: &str) -> bool {
        self.values.get(key).is_some_and(Option::is_some)
    }

    pub fn put(&mut self, key: &str, value: &str) {
        self.values.insert(key.to_string(), Some(value.to_string()));
    }

    pub fn registrar(&self) -> &str {
        match self.get("REGISTRAR") {
            "" => "manual",
            other => other,
        }
    }

    pub fn addresses(&self) -> Vec<String> {
        address_list(self.get("ADDRESSES"))
    }

    /// Inboxes saved for one full address, in saved order.
    pub fn saved_inboxes(&self, address: &str) -> Vec<String> {
        let entries = parse_saved(self.get("SAVED_INBOXES")).unwrap_or_default();
        entries
            .into_iter()
            .find(|(a, _)| a.eq_ignore_ascii_case(address))
            .map(|(_, inboxes)| inboxes)
            .unwrap_or_default()
    }

    /// Empty fields are allowed while setup collects input.
    pub fn validate(&self) -> Result<()> {
        match self.invalid().into_iter().next() {
            Some(problem) => config_error(problem),
            None => self.check_tokens(),
        }
    }

    /// Every setting with a value that is not valid for it.
    fn invalid(&self) -> Vec<Problem> {
        let mut named: Vec<&str> = self.values.keys().map(String::as_str).filter(|key| is_named_token(key)).collect();
        named.sort_unstable(); // the same error every time
        let keys = KEYS.into_iter().chain(named);
        let invalid = keys.filter(|key| !self.get(key).is_empty() && !field_valid(key, self.get(key)));
        invalid.map(|key| refused(key, "has an invalid value")).collect()
    }

    /// Every setting that a command needs and that is empty.
    fn required(&self) -> impl Iterator<Item = Problem> + '_ {
        let keys = ["DOMAIN", "DEST_EMAIL", "ADDRESSES", "CLOUDFLARE_API_TOKEN", "GDDY_ENV"];
        keys.into_iter().filter(|key| self.get(key).is_empty()).map(|key| Problem::new(format!("{key} is required")))
    }

    /// Everything that [`Config::ready`] refuses, in the order in which it does.
    pub fn problems(&self) -> Vec<Problem> {
        let token = self.check_tokens().err().and_then(|error| error.problem().cloned());
        self.invalid().into_iter().chain(token).chain(self.required()).collect()
    }

    /// An error if the domain uses a named token that `.env` does not have. The shared one is never used
    /// instead.
    pub fn check_tokens(&self) -> Result<()> {
        let Some(chosen) = &self.chosen else { return Ok(()) };
        match chosen.named_tokens().find(|(shared, named)| self.get(shared).is_empty() && self.get(named).is_empty()) {
            None => Ok(()),
            Some((_, named)) => config_error(
                Problem::new(format!("{named} is not set in .env, and domains.json names it for {}", chosen.name))
                    .next("; ", "add the token there, or correct its name in domains.json"),
            ),
        }
    }

    pub fn ready(&self) -> Result<()> {
        self.validate()?;
        self.required().next().map_or(Ok(()), config_error)
    }

    /// Change one setting in the file, keeping comments and other lines; values are never printed.
    /// A new DOMAIN clears the zone ID saved for the old one. In the split layout DOMAIN can only be the
    /// domain that this is for, which adds it to `domains.json` if it is not there.
    pub fn set(&mut self, key: &str, value: &str) -> Result<()> {
        if !setting_valid(key, value) {
            return config_error("invalid configuration update");
        }
        // Errors name the zone ID for a DOMAIN other than the one this has, as when it was saved first.
        let named = if key == "DOMAIN" && self.get("DOMAIN") != value { "CF_ZONE_ID" } else { key };
        let locked = self.lock_to_save(named)?;
        let new_domain = key == "DOMAIN" && locked.split.is_none() && locked.get("DOMAIN") != value;
        let zone = new_domain.then_some(("CF_ZONE_ID", ""));
        self.save_named(locked, &zone.into_iter().chain([(key, value)]).collect::<Vec<_>>(), named)
    }

    /// Save the zone ID of the domain that this is for, which an exported `DOMAIN` may have chosen. A single
    /// file that names no domain is for this one from now on. One for another domain is not changed: only this
    /// run uses the zone ID then.
    pub fn set_zone_id(&mut self, zone: &str) -> Result<()> {
        const KEY: &str = "CF_ZONE_ID";
        let locked = self.lock_to_save(KEY)?;
        if locked.split.is_none() && locked.get("DOMAIN").is_empty() {
            let domain = self.get("DOMAIN").to_string();
            return self.save(locked, &[("DOMAIN", &domain), (KEY, zone)]);
        }
        self.save_own(locked, &[(KEY, zone)], KEY)
    }

    /// Save settings of the domain that this is for. A single file for another domain is not changed: only this
    /// run uses them then.
    fn save_own(&mut self, locked: Locked, changes: &[(&str, &str)], named: &str) -> Result<()> {
        if locked.is_for_another(self.get("DOMAIN")) {
            changes.iter().for_each(|(key, value)| self.put(key, value));
            return Ok(());
        }
        self.save_named(locked, changes, named)
    }

    /// Keep the answers given from now on in memory until the domain is known, which [`Config::settle`] or a
    /// `DOMAIN` among them says. With `fresh` it becomes the first domain of a new `domains.json`. An error when
    /// `domains.json` has domains and this is for none: the user must say which one, or that it is another.
    pub fn hold(&mut self, fresh: bool) -> Result<()> {
        let unknown = self.chosen.as_ref().is_some_and(|chosen| chosen.name.is_empty());
        if unknown && store_beside(&self.path)?.is_some_and(|store| store.domains().next().is_some()) {
            return no_domain();
        }
        self.held = Some(Held { keys: Vec::new(), fresh });
        Ok(())
    }

    /// Use an answer given to setup, and save it once the domain is known. A `DOMAIN` is that domain.
    pub fn answer(&mut self, ctx: &Context<'_>, key: &str, value: &str) -> Result<()> {
        if !setting_valid(key, value) {
            return config_error("invalid configuration update");
        }
        if key == "DOMAIN" {
            self.put(key, &value.to_ascii_lowercase());
            self.put("CF_ZONE_ID", ""); // one that is saved may be another domain's
            self.save_held(ctx, true, false)?;
            if let Some(saved) = self.other_domain() {
                let (path, domain) = (self.path.display(), self.get("DOMAIN"));
                ctx.warn(format!(
                    "{path} is for {saved}, and keeps its settings; those given for {domain} are not saved"
                ));
            }
            return Ok(());
        }
        if let Some(held) = &mut self.held {
            if !held.keys.iter().any(|there| there == key) {
                held.keys.push(key.to_string());
            }
            self.put(key, value);
            return Ok(());
        }
        let locked = self.lock_to_save(key)?;
        self.save_own(locked, &[(key, value)], key)
    }

    /// Save the answers held so far for the domain that this is for. `given`: the domain was given for this run,
    /// so a single file becomes that domain's, whichever it was for.
    pub fn settle(&mut self, ctx: &Context<'_>, given: bool) -> Result<()> {
        self.save_held(ctx, given, given)
    }

    /// Save the held answers in one write. `named`: a single file without a domain is for this one from now on;
    /// `replace`: so is one for another domain. A GoDaddy token given for this run is not saved beside
    /// `domains.json`, where it would replace the one of every domain.
    fn save_held(&mut self, ctx: &Context<'_>, named: bool, replace: bool) -> Result<()> {
        let Held { keys, fresh } = self.held.take().unwrap_or(Held { keys: Vec::new(), fresh: false });
        let domain = self.get("DOMAIN").to_string();
        let held: Vec<(String, String)> = keys.into_iter().map(|key| (key.clone(), self.get(&key).into())).collect();
        let mut held: Vec<(&str, &str)> = held.iter().map(|(key, value)| (key.as_str(), value.as_str())).collect();
        if fresh {
            return self.save_first(ctx, &domain, &held);
        }
        if held.is_empty() && !named && self.chosen.is_none() {
            return Ok(());
        }
        ensure_file(ctx, &self.path)?;
        if let Some(chosen) = self.chosen.as_mut().filter(|chosen| chosen.name.is_empty()) {
            chosen.name.clone_from(&domain);
        }
        let first = if named { "DOMAIN" } else { held.first().map_or("DOMAIN", |(key, _)| *key) };
        let locked = self.lock_to_save(first)?;
        if let Some(split) = &locked.split {
            // A domain with a token of its own keeps the environment that goes with it too.
            let own_token = split.chosen.token_key("GDDY_PAT") != "GDDY_PAT";
            held.retain(|(key, _)| *key != "GDDY_PAT" && !(own_token && *key == "GDDY_ENV"));
        }
        let mut changes = Vec::new();
        if locked.split.is_some() {
            changes.push(("DOMAIN", domain.as_str())); // which adds the domain if it is not there
        } else if replace || (named && locked.get("DOMAIN").is_empty()) {
            changes.extend([("CF_ZONE_ID", ""), ("DOMAIN", domain.as_str())]); // the zone may be another domain's
        }
        changes.extend(held);
        match changes.is_empty() {
            true => Ok(()),
            false if replace => self.save_named(locked, &changes, first),
            false => self.save_own(locked, &changes, first),
        }
    }

    /// Create `domains.json`, and `.env` if it is not there, with `domain` as the first domain and these settings.
    fn save_first(&mut self, ctx: &Context<'_>, domain: &str, held: &[(&str, &str)]) -> Result<()> {
        let mut record = Record::default();
        let mut tokens = Vec::new();
        for (key, value) in held.iter().copied().filter(|(_, value)| !value.is_empty()) {
            if !record.set(key, value) {
                tokens.push((key, value));
            }
        }
        let Some(created) = crate::domains::start(&self.path, domain, &record)? else {
            let directory = self.path.parent().unwrap_or(Path::new("/")).display();
            let problem = Problem::new(format!("another program saved settings in {directory}; nothing was saved"));
            return config_error(problem.next(" — ", "re-run ").step(Step::Setup).and(format!(" for {domain}")));
        };
        let created: Vec<String> = created.iter().map(|path| path.display().to_string()).collect();
        ctx.info(&format!("created {}", created.join(" and ")));
        self.chosen = Some(Chosen { name: domain.to_string(), record: Some(Record::default()) });
        if tokens.is_empty() {
            return Ok(());
        }
        let locked = self.lock()?;
        tokens.retain(|(key, _)| locked.get(key).is_empty()); // one that is there stays the shared one
        match tokens.is_empty() {
            true => Ok(()),
            false => self.save(locked, &tokens),
        }
    }

    /// The domain that the single file is for, when this is for another one.
    pub fn other_domain(&self) -> Option<String> {
        let saved = self.reread().ok().flatten().filter(|_| self.chosen.is_none())?;
        let (domain, saved) = (self.get("DOMAIN"), value_of(&saved, "DOMAIN"));
        let differs = !domain.is_empty() && !saved.is_empty() && !saved.eq_ignore_ascii_case(domain);
        differs.then(|| saved.to_string())
    }

    /// Check that the settings and tokens can be saved, without changing them: create and remove a file beside
    /// theirs, as a save does. Setup calls this before it changes anything outside cmail, which it must record.
    /// It takes no lock, so another program may still change the files before the next save.
    pub fn check_saveable(&self) -> Result<()> {
        if self.held.is_none() && self.chosen.as_ref().is_some_and(|chosen| chosen.name.is_empty()) {
            return no_domain();
        }
        let checked = try_replace(&self.path).and_then(|()| try_replace(&self.settings_path()));
        if checked.is_err() && !exists_or_link(&self.path) && self.chosen.is_none() {
            return not_created(&self.path);
        }
        if checked.is_err() {
            return die(Problem::new("could not save the configuration")
                .next(" — ", "check file/directory permissions and disk space, then re-run ")
                .step(Step::Setup)
                .and("; nothing was changed at Cloudflare or your registrar"));
        }
        Ok(())
    }

    /// The file that has the settings of the domain, and in a single file the tokens too.
    pub fn settings_path(&self) -> PathBuf {
        match &self.chosen {
            Some(_) => self.path.with_file_name(STORE_NAME),
            None => self.path.clone(),
        }
    }

    /// The key in `.env` of the token that the domain uses for the shared one `key`: `key` itself when it uses
    /// that. `None` in a single file, which has its own tokens.
    pub fn token_key(&self, key: &str) -> Option<String> {
        self.chosen.as_ref().map(|chosen| chosen.token_key(key))
    }

    /// Whether this is for a domain that `domains.json` did not have when it was read, and that this has not
    /// added since, so that no setting can be saved for it. Never in a single file or without a domain.
    pub fn is_unconfigured(&self) -> bool {
        self.chosen.as_ref().is_some_and(|chosen| chosen.record.is_none() && !chosen.name.is_empty())
    }

    /// What is saved for the domain now, for [`value_of`], without the environment or defaults; `None` when
    /// there is no file. This takes no lock, so another program may change it before the next save.
    pub fn reread(&self) -> Result<Option<Settings>> {
        let place = Place::at(&self.path)?;
        if !exists_or_link(&place.settings_path()) {
            return Ok(None);
        }
        read_saved(&place, Some(self.saved_domain())).map(|(saved, _)| Some(saved))
    }

    /// The domain to read and save settings for.
    fn saved_domain(&self) -> &str {
        self.chosen.as_ref().map_or(self.get("DOMAIN"), |chosen| &chosen.name)
    }

    /// Read the files and keep other programs from writing to them until the result is saved or dropped.
    pub fn lock(&self) -> Result<Locked> {
        self.lock_or_wait(|| {})
    }

    /// [`Config::lock`] to save `named`, which the error of a single file names.
    fn lock_to_save(&self, named: &str) -> Result<Locked> {
        match self.lock() {
            // An error about domains.json says what to correct in it.
            Err(Error::Config(_)) if store_path(&self.path).is_none() => {
                let problem = Problem::new(format!("could not save {named}"));
                config_error(problem.next("; ", "check file permissions"))
            }
            locked => locked,
        }
    }

    /// [`Config::lock`], calling `waiting` once, before it waits, if another program holds the lock.
    pub fn lock_or_wait(&self, waiting: impl FnOnce()) -> Result<Locked> {
        Locked::open_for(&self.path, Some(self.saved_domain()), waiting)
    }

    /// Save a new token for the domain in the split layout; `shared` is its key without a name. It replaces a token
    /// that other domains may use only as `choice` says. Both files are changed, or neither.
    pub fn save_token(&mut self, shared: &str, token: &str, choice: &TokenChoice) -> Result<NewToken> {
        check_value(shared, token)?;
        if token.is_empty() {
            return config_error(format!("{shared} must not be empty; nothing was saved"));
        }
        let domain = self.saved_domain();
        let (done, record) = change_split(&self.path, "nothing was saved", |saved, store| {
            place_token(saved, store, domain, (shared, token), choice)
        })?;
        if let (NewToken::Saved { .. }, Some(chosen)) = (&done, &mut self.chosen) {
            chosen.record = Some(record); // which names the token that later saves change
            self.put(shared, token);
        }
        Ok(done)
    }

    /// Save settings chosen from what `locked` read, in one write to each file they belong in.
    pub fn save(&mut self, locked: Locked, changes: &[(&str, &str)]) -> Result<()> {
        let key = changes.last().map_or("", |(key, _)| key); // what the user set, after what follows from it
        self.save_named(locked, changes, key)
    }

    /// [`Config::save`], naming `named` if the write to a single file fails.
    fn save_named(&mut self, locked: Locked, changes: &[(&str, &str)], named: &str) -> Result<()> {
        if !changes.iter().all(|(key, value)| setting_valid(key, value)) {
            return config_error("invalid configuration update");
        }
        let failed = |problem: String| {
            die(Problem::new(problem)
                .next(" — ", "check file/directory permissions and disk space, then re-run ")
                .step(Step::Setup)
                .and("; do not share secret values"))
        };
        let Some(split) = &locked.split else {
            if locked.write(changes).is_err() {
                return failed(format!("could not save {named} in config"));
            }
            changes.iter().for_each(|(key, value)| self.put(key, value));
            return Ok(());
        };
        let names = |changes: &[(&str, &str)]| changes.iter().map(|(key, _)| *key).collect::<Vec<_>>().join(", ");
        let (tokens, settings): (Vec<_>, Vec<_>) = changes.iter().copied().partition(|(key, _)| is_secret(key));
        let body = split.body(&settings)?; // refuses what cannot be saved, before the first write
        if !tokens.is_empty() {
            let keys: Vec<String> = tokens.iter().map(|(key, _)| split.chosen.token_key(key)).collect();
            let renamed: Vec<_> = keys.iter().zip(&tokens).map(|(key, (_, token))| (key.as_str(), *token)).collect();
            if locked.write(&renamed).is_err() {
                return failed(format!("could not save {} in config", names(changes)));
            }
            tokens.iter().for_each(|(key, token)| self.put(key, token));
        }
        if let Some(body) = body {
            if replace_file(&locked.path.with_file_name(STORE_NAME), &body).is_err() {
                let unsaved = names(&settings);
                return failed(if tokens.is_empty() {
                    format!("could not save {unsaved} in domains.json")
                } else {
                    format!("saved {} in .env, but could not save {unsaved} in domains.json", names(&tokens))
                });
            }
            settings.iter().for_each(|(key, value)| self.put(key, value));
            if let Some(chosen) = &mut self.chosen {
                chosen.record.get_or_insert_with(Record::default); // the domain is there now
            }
        }
        Ok(())
    }
}

/// Change one setting as `cmail config set` does: `value` must fit and be valid for `key`, then `read`
/// reads the file the program's way. With `domain`, the file must be for that domain, or for none yet:
/// it then becomes this domain's, so the setting is not taken for another domain's later. In the split
/// layout `domain` must be in `domains.json`.
pub fn set_checked(read: impl FnOnce() -> Result<Config>, domain: Option<&str>, key: &str, value: &str) -> Result<()> {
    check_value(key, value)?;
    // Compare a new DOMAIN with the saved one, as errors name the zone ID it clears.
    let mut config = read()?;
    if let Some(chosen) = &mut config.chosen {
        if key == "DOMAIN" {
            return domain_is_fixed();
        }
        if let Some(domain) = domain {
            chosen.name = domain.to_ascii_lowercase();
        }
        return config.set(key, value);
    }
    if let Ok(saved) = read_file(&config.path) {
        config.put("DOMAIN", value_of(&saved, "DOMAIN"));
        if let Some(domain) = domain {
            return set_for(config, &domain.to_ascii_lowercase(), key, value);
        }
    }
    config.set(key, value)
}

/// What to do with a new token when the domain has another one, which [`Config::save_token`] never replaces unasked
/// if other domains may use it too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenChoice {
    /// Save nothing then, and say what is in use, so that the user can be asked.
    Ask,
    /// Replace the one with this key in `.env`, if exactly these domains use it: the user agreed for them only.
    Replace { key: String, users: Vec<String> },
    /// Save it under a new name, for this domain only.
    Own,
}

/// What [`Config::save_token`] did. The key is the one in `.env`, and the domains are those that use it, as
/// [`Store::users_of`] has them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NewToken {
    Saved {
        key: String,
        users: Vec<String>,
    },
    /// Nothing is saved: the domain uses this token, which is another one.
    InUse {
        key: String,
        users: Vec<String>,
    },
}

/// The change for [`Config::save_token`], from the assignments `saved` in `.env`: the token to save there by its key,
/// and the record of `domain` afterwards.
fn place_token(
    saved: &[(String, String)],
    store: &mut Store,
    domain: &str,
    (shared, token): (&str, &str),
    choice: &TokenChoice,
) -> Result<(Settings, (NewToken, Record))> {
    let Some(mut record) = store.record(domain)? else { return no_record(domain) };
    let mut key = store.token_key(domain, shared).unwrap_or(shared.to_string());
    let mut users = store.users_of(shared, &key);
    let there = value_of(saved, &key);
    if there == token {
        return Ok((Vec::new(), (NewToken::Saved { key, users }, record)));
    }
    let agreed = matches!(choice, TokenChoice::Replace { key: told, users: with } if *told == key && *with == users);
    // An empty token is filled for every domain that uses it: none of them works without one.
    let free = there.is_empty() || (key != shared && users.len() == 1);
    if !free && !agreed {
        if *choice != TokenChoice::Own {
            return Ok((Vec::new(), (NewToken::InUse { key, users }, record)));
        }
        let name = store.free_token_name(saved, shared, domain);
        record.use_token(shared, &name);
        store.put(domain, &record)?;
        (key, users) = (named_key(shared, &name), vec![domain.to_string()]);
    }
    Ok((vec![(key.clone(), token.to_string())], (NewToken::Saved { key, users }, record)))
}

/// What [`set_token`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenSet {
    /// The token is saved in `.env` under this key.
    Saved {
        key: String,
        /// The domains that use it, as [`Store::users_of`] has them.
        users: Vec<String>,
    },
    /// Nothing is saved: the domain uses the shared token, as `others` do.
    Shared {
        others: usize,
        /// A name for a token of its own, which neither file has yet.
        free: String,
    },
}

/// Change a token in the split layout as `cmail config set` does: `shared` is its key without a name. With a
/// `name`, change the token of that name, and with a `domain` too make the domain use it. With only a `domain`,
/// change the token that it names, but never the shared one. An empty `token` clears the shared one, or a named one
/// that no domain uses. Both files are changed, or neither.
pub fn set_token(env: &Path, shared: &str, name: Option<&str>, domain: Option<&str>, token: &str) -> Result<TokenSet> {
    check_value(shared, token)?;
    change_split(env, "nothing was saved", |saved, store| {
        let domain = domain.map(str::to_ascii_lowercase);
        if let Some(domain) = &domain {
            let Some(mut record) = store.record(domain)? else { return no_record(domain) };
            if let Some(name) = name {
                record.use_token(shared, name);
                store.put(domain, &record)?;
            }
        }
        let key = match (name, &domain) {
            (Some(name), _) => named_key(shared, name),
            (None, None) => shared.to_string(),
            (None, Some(domain)) => match store.token_key(domain, shared) {
                Some(key) => key,
                None => {
                    let others = store.users_of(shared, shared).iter().filter(|user| *user != domain).count();
                    let free = store.free_token_name(saved, shared, domain);
                    return Ok((Vec::new(), TokenSet::Shared { others, free }));
                }
            },
        };
        let users = store.users_of(shared, &key);
        if token.is_empty() && key != shared && !users.is_empty() {
            let domains = shown(&users);
            return config_error(format!("the token for {domains} must not be empty; nothing was saved"));
        }
        Ok((vec![(key.clone(), token.to_string())], TokenSet::Saved { key, users }))
    })
}

/// Whether `cmail config set` would take `value` for `key`; empty clears a setting.
pub fn check_value(key: &str, value: &str) -> Result<()> {
    if value.len() > 4096 {
        return config_error("value exceeds 4096 bytes");
    }
    if !value.is_empty() && !field_valid(key, value) {
        return config_error(refused(key, "has invalid input"));
    }
    Ok(())
}

/// [`set_checked`] for a file that must be for `domain`.
fn set_for(mut config: Config, domain: &str, key: &str, value: &str) -> Result<()> {
    let locked = config.lock()?;
    let saved = locked.get("DOMAIN");
    if !saved.is_empty() && !saved.eq_ignore_ascii_case(domain) {
        let path = config.path.display();
        return config_error(format!("{path} is for {saved}, not for {domain}; nothing was saved"));
    }
    if saved.is_empty() && key != "DOMAIN" {
        let zone = (key != "CF_ZONE_ID").then_some(("CF_ZONE_ID", ""));
        let changes: Vec<_> = zone.into_iter().chain([("DOMAIN", domain), (key, value)]).collect();
        config.save(locked, &changes)
    } else {
        drop(locked); // set takes the lock itself
        config.set(key, value)
    }
}

fn setting_valid(key: &str, value: &str) -> bool {
    key_valid(key) && (value.is_empty() || field_valid(key, value))
}

/// The configuration files as they are now, which no other cmail program changes while this lives.
/// Change them at most once, from what this read, and never keep it during a question or a request.
pub struct Locked {
    /// The single file, or `.env` in the split layout.
    path: PathBuf,
    saved: Vec<(String, String)>,
    split: Option<LockedSplit>,
    _lock: Option<fs::File>,
}

/// `domains.json` as it is now, and the domain to change in it.
struct LockedSplit {
    store: Store,
    chosen: Chosen,
}

impl LockedSplit {
    /// The content of `domains.json` with these settings changed for the domain, and nothing else; `None`
    /// without any. A domain that is not there is an error even then: a token for it would become the
    /// shared one.
    fn body(&self, changes: &[(&str, &str)]) -> Result<Option<Vec<u8>>> {
        let domain = &self.chosen.name;
        let new_domain = changes.iter().find(|(key, _)| *key == "DOMAIN").map(|(_, value)| value);
        if new_domain.is_some_and(|new| !new.eq_ignore_ascii_case(domain)) {
            return domain_is_fixed();
        }
        if domain.is_empty() {
            return if changes.is_empty() { Ok(None) } else { no_domain() };
        }
        let Some(mut record) = self.chosen.record.clone().or(new_domain.map(|_| Record::default())) else {
            return no_record(domain);
        };
        if changes.is_empty() {
            return Ok(None);
        }
        for (key, value) in changes.iter().filter(|(key, _)| *key != "DOMAIN") {
            if !record.set(key, value) {
                return config_error(
                    Problem::new(format!("{key} is not saved in domains.json; nothing was saved"))
                        .next("; ", "set it in the environment of a run instead"),
                );
            }
        }
        let mut store = self.store.clone();
        if self.chosen.record.is_some() {
            store.put(domain, &record)?;
        } else {
            store.add(domain, &record)?; // the domain that commands use without --domain stays the same
        }
        store.body().map(Some)
    }
}

impl Locked {
    pub fn open(path: &Path) -> Result<Locked> {
        Locked::open_or_wait(path, || {})
    }

    /// [`Locked::open`], calling `waiting` once, before it waits, if another program holds the lock.
    pub fn open_or_wait(path: &Path, waiting: impl FnOnce()) -> Result<Locked> {
        Locked::open_for(path, None, waiting)
    }

    /// [`Locked::open_or_wait`] for `domain`, which only the split layout needs; without one, for the
    /// domain that `path` means.
    fn open_for(path: &Path, domain: Option<&str>, waiting: impl FnOnce()) -> Result<Locked> {
        let place = Place::at(path)?;
        let path = place.path().to_path_buf();
        let _lock = lock_file(&path, "nothing was saved", waiting)?;
        // Another program may have changed the files, or the layout, before the lock was free.
        let (saved, split) = read_saved(&place, domain)?;
        Ok(Locked { path, saved, split, _lock })
    }

    /// The saved value of `key` for the domain, without the environment or defaults; empty when there is
    /// none.
    pub fn get(&self, key: &str) -> &str {
        value_of(&self.saved, key)
    }

    /// Whether this is a single file for another domain than `domain`.
    fn is_for_another(&self, domain: &str) -> bool {
        let saved = self.get("DOMAIN");
        self.split.is_none() && !saved.is_empty() && !saved.eq_ignore_ascii_case(domain)
    }

    /// Change these in the single file, or in `.env`.
    fn write(&self, changes: &[(&str, &str)]) -> std::io::Result<()> {
        write_settings(&self.path, changes)
    }
}

/// How long to wait for another program's write, which takes milliseconds.
const LOCK_WAIT: Duration = Duration::from_secs(10);

/// [`lock_directory`], or an error that says what was left as it was.
fn lock_file(path: &Path, unchanged: &str, waiting: impl FnOnce()) -> Result<Option<fs::File>> {
    lock_directory_or_wait(path, LOCK_WAIT, waiting).or_else(|_| {
        die(Problem::new(format!("another program keeps {} locked", path.display()))
            .next(" — ", "close it or try again later")
            .then(format!("; {unchanged}")))
    })
}

/// Change `domains.json` beside `env`, from what is in it once no other cmail program can write to it. When
/// `change` fails nothing is saved; `unchanged` says so if the lock is not free. Never ask a question in it.
pub(crate) fn change_store<T>(env: &Path, unchanged: &str, change: impl FnOnce(&mut Store) -> Result<T>) -> Result<T> {
    let (_lock, mut store) = lock_store(env, unchanged)?;
    let result = change(&mut store)?;
    store.write(&env.with_file_name(STORE_NAME))?;
    Ok(result)
}

/// The lock on the files beside `env`, and what is in `domains.json` then.
fn lock_store(env: &Path, unchanged: &str) -> Result<(Option<fs::File>, Store)> {
    let lock = lock_file(env, unchanged, || {})?;
    match store_beside(env)? {
        Some(store) => Ok((lock, store)),
        None => config_error(format!("{} is gone; {unchanged}", env.with_file_name(STORE_NAME).display())),
    }
}

/// [`change_store`] for a change with tokens: `change` also gets what is in `env`, and the tokens it returns by key
/// are saved there. Both files are changed, or neither. `env` is first, so that a record never names a token that
/// is not there yet. A file without a change is not written.
pub(crate) fn change_split<T>(
    env: &Path,
    unchanged: &str,
    change: impl FnOnce(&[(String, String)], &mut Store) -> Result<(Settings, T)>,
) -> Result<T> {
    let (_lock, mut store) = lock_store(env, unchanged)?;
    let in_env = |error| about(error, format!("{unchanged} — {}", env.display()));
    let old = exists_or_link(env).then(|| read_private(env)).transpose().map_err(in_env)?;
    let saved = parse(old.as_deref().unwrap_or_default()).map_err(in_env)?;
    let before = store.clone();
    let (tokens, result) = change(&saved, &mut store)?;
    let tokens: Vec<(&str, &str)> = tokens.iter().map(|(key, token)| (key.as_str(), token.as_str())).collect();
    // Check both files before the first write.
    let store_body = (store != before).then(|| store.body()).transpose()?;
    let env_body = with_settings(old.as_deref().unwrap_or(SECRETS_TEMPLATE.as_bytes()), &tokens);
    parse(&env_body).map_err(|error| about(error, format!("{unchanged} — {} with the new tokens", env.display())))?;

    let failed = |problem| die(Problem::new(problem).next(" — ", "check file/directory permissions and disk space"));
    if !tokens.is_empty() {
        let written = if old.is_some() { replace_file(env, &env_body) } else { write_new(env, &env_body) };
        if written.is_err() {
            return failed(format!("could not save .env; {unchanged}"));
        }
    }
    if store_body.is_some_and(|body| replace_file(&env.with_file_name(STORE_NAME), &body).is_err()) {
        return failed(undo_tokens(env, old.as_deref(), &tokens, unchanged));
    }
    Ok(result)
}

/// Put back what was in `env` before `tokens` were saved there, `None` for no file, because `domains.json` could
/// not be saved. The message for the user, which names the tokens that are still there if that fails too.
fn undo_tokens(env: &Path, old: Option<&[u8]>, tokens: &[(&str, &str)], unchanged: &str) -> String {
    let undone = match old {
        _ if tokens.is_empty() => Ok(()),
        Some(old) => replace_file(env, old),
        None => fs::remove_file(env),
    };
    let left = tokens.iter().map(|(key, _)| *key).collect::<Vec<_>>().join(", ");
    match undone {
        Ok(()) => format!("could not save domains.json; {unchanged}"),
        Err(_) => format!("could not save domains.json; {unchanged}, but .env still has the new {left}"),
    }
}

/// Lock the files beside `default` and those in `domains/`, always in this order. While the result lives, use nothing
/// that takes one of these locks: it would wait for this one.
pub(crate) fn lock_layout(default: &Path, unchanged: &str) -> Result<[Option<fs::File>; 2]> {
    let own = default.with_file_name("domains").join("*.env"); // only its directory matters, and the message
    Ok([lock_file(default, unchanged, || {})?, lock_file(&own, unchanged, || {})?])
}

/// Lock the files in the directory of `path` against other cmail programs and threads until the result
/// is dropped. The lock is on the directory, because every write replaces the file itself.
/// skills/cmail-setup/scripts/set_config.py takes the same lock.
fn lock_directory(path: &Path, wait: Duration) -> std::io::Result<Option<fs::File>> {
    lock_directory_or_wait(path, wait, || {})
}

/// [`lock_directory`], calling `waiting` once, the first time it finds the lock held.
fn lock_directory_or_wait(path: &Path, wait: Duration, waiting: impl FnOnce()) -> std::io::Result<Option<fs::File>> {
    // Without a lock, such as on some network file systems, write as cmail always did.
    let Ok(directory) = fs::File::open(path.parent().unwrap_or(Path::new("/"))) else { return Ok(None) };
    let deadline = Instant::now() + wait;
    let mut waiting = Some(waiting);
    while unsafe { libc::flock(directory.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = std::io::Error::last_os_error();
        match error.kind() {
            std::io::ErrorKind::Interrupted => {}
            std::io::ErrorKind::WouldBlock if Instant::now() < deadline => {
                if let Some(waiting) = waiting.take() {
                    waiting();
                }
                std::thread::sleep(Duration::from_millis(10))
            }
            std::io::ErrorKind::WouldBlock => return Err(error),
            _ => return Ok(None),
        }
    }
    Ok(Some(directory))
}

fn temp_path(dir: &Path) -> PathBuf {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    static COUNT: AtomicU32 = AtomicU32::new(0); // threads may write two files at the same instant
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(
        ".cmail-config.{:08x}{:x}.{count}",
        nanos ^ std::process::id().rotate_left(16),
        std::process::id()
    ))
}

/// The content of a file after these changes: its other lines, then each changed setting.
pub fn with_settings(current: &[u8], changes: &[(&str, &str)]) -> Vec<u8> {
    let mut out = without_settings(current, |key| changes.iter().any(|(changed, _)| *changed == key));
    for (key, value) in changes {
        out.extend_from_slice(format!("{key}='{}'\n", value.replace('\'', "'\\''")).as_bytes());
    }
    out
}

/// The content of a file without its assignments to these keys.
pub(crate) fn without_settings(current: &[u8], remove: impl Fn(&str) -> bool) -> Vec<u8> {
    let mut out = Vec::new();
    let body = current.strip_suffix(b"\n").unwrap_or(current);
    if !current.is_empty() {
        for line in body.split(|&b| b == b'\n') {
            let trimmed = line.iter().position(|&b| b != b' ' && b != b'\t').map_or(&line[..0], |p| &line[p..]);
            let key = trimmed.iter().position(|&b| b == b'=').and_then(|end| std::str::from_utf8(&trimmed[..end]).ok());
            if !key.is_some_and(&remove) {
                out.extend_from_slice(line);
                out.push(b'\n');
            }
        }
    }
    out
}

/// Create and remove the kind of file [`replace_file`] replaces `path` with. Its name is unique,
/// so no lock is needed.
fn try_write(path: &Path) -> std::io::Result<()> {
    let tmp = temp_path(path.parent().unwrap_or(Path::new("/")));
    fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    fs::remove_file(&tmp)
}

/// Check that a save can create the file at `path`, whose directory may be missing too, or replace it. Nothing is
/// changed.
fn try_replace(path: &Path) -> std::io::Result<()> {
    // The system refuses to replace a file that is marked as not to be changed. It also refuses to open that one,
    // with an error of its own: a file that its mode protects can be replaced.
    let opened = fs::OpenOptions::new().write(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path);
    if let Err(error) = opened {
        if error.raw_os_error() == Some(libc::EPERM) {
            return Err(error);
        }
    }
    let directory = path.ancestors().skip(1).find(|directory| exists_or_link(directory));
    try_write(&directory.unwrap_or(Path::new("/")).join(STORE_NAME))
}

/// Atomically replace settings, for the holder of the lock: the other lines are copied.
fn write_settings(path: &Path, changes: &[(&str, &str)]) -> std::io::Result<()> {
    let (current, _) = read_regular(path, u64::MAX).ok_or(std::io::ErrorKind::InvalidInput)?;
    replace_file(path, &with_settings(&current, changes))
}

/// Atomically replace a file with a private one, for the holder of the lock.
pub(crate) fn replace_file(path: &Path, body: &[u8]) -> std::io::Result<()> {
    let tmp = temp_path(path.parent().unwrap_or(Path::new("/")));
    let result = (|| {
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        file.write_all(body)?;
        file.sync_all()?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

pub(crate) fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

fn create_from_template(path: &Path) -> std::io::Result<()> {
    let _lock = lock_directory(path, LOCK_WAIT)?; // no program may change it before it is complete
    write_new(path, template(path).as_bytes())
}

/// What a new file at `path` holds: only tokens in the split layout.
fn template(path: &Path) -> &'static str {
    if store_path(path).is_some() {
        SECRETS_TEMPLATE
    } else {
        TEMPLATE
    }
}

/// A new private file, for the holder of the lock. It never replaces one, and leaves none if it fails.
fn write_new(path: &Path, body: &[u8]) -> std::io::Result<()> {
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    file.write_all(body).inspect_err(|_| {
        let _ = fs::remove_file(path);
    })
}

/// Create private files that are all in the directory of the first, or none of them. No file is replaced.
pub fn create_files(files: &[(PathBuf, Vec<u8>)]) -> Result<()> {
    create_files_if(files, || true).map(|_| ())
}

/// [`create_files`] if `allowed` still says so once no other cmail program can write there; else false.
pub(crate) fn create_files_if(files: &[(PathBuf, Vec<u8>)], allowed: impl FnOnce() -> bool) -> Result<bool> {
    let parent = files.first().and_then(|(first, _)| first.parent()).unwrap_or(Path::new("/"));
    if fs::symlink_metadata(parent).is_ok_and(|m| m.file_type().is_symlink()) {
        return config_error("configuration parent must not be a symlink");
    }
    create_files_for_setup(files, allowed)
}

/// [`create_files_if`] in a directory that may be a symlink, as setup always accepted.
pub(crate) fn create_files_for_setup(files: &[(PathBuf, Vec<u8>)], allowed: impl FnOnce() -> bool) -> Result<bool> {
    let Some((first, _)) = files.first() else { return Ok(true) };
    let parent = first.parent().unwrap_or(Path::new("/"));
    if create_private_dir(parent).is_err() {
        return die(Problem::new("could not create configuration directory").next("; ", "check permissions"));
    }
    let created = lock_directory(first, LOCK_WAIT).and_then(|_lock| {
        if !allowed() {
            return Ok(false);
        }
        for (done, (path, body)) in files.iter().enumerate() {
            write_new(path, body).inspect_err(|_| {
                for (path, _) in &files[..done] {
                    let _ = fs::remove_file(path);
                }
            })?;
        }
        Ok(true)
    });
    created.or_else(|_| {
        die(Problem::new("could not create configuration")
            .next("; ", "check the selected path and directory permissions"))
    })
}

/// Delete a configuration file whatever it contains; a symlink goes, not what it points to.
pub fn delete_file(path: &Path) -> Result<()> {
    let _lock = lock_file(path, "nothing was deleted", || {})?;
    if fs::remove_file(path).is_err() {
        return die(Problem::new(format!("could not delete {}", path.display()))
            .next(" — ", "check that it still exists and the directory permissions"));
    }
    Ok(())
}

/// Create a private template, for `domain` if given; a split `.env` is for every domain, so it names none.
/// False when there is a file already, which is kept.
pub fn init(path: &Path, domain: Option<&str>) -> Result<bool> {
    if exists_or_link(path) {
        read_file(path)?;
        return Ok(false);
    }
    let domain = domain.filter(|_| store_path(path).is_none()).map(str::to_ascii_lowercase);
    let settings: Vec<(&str, &str)> = domain.iter().map(|domain| ("DOMAIN", domain.as_str())).collect();
    create_files(&[(path.to_path_buf(), with_settings(template(path).as_bytes(), &settings))])?;
    Ok(true)
}

fn not_created<T>(path: &Path) -> Result<T> {
    die(Problem::new(format!("could not create config at {}", path.display()))
        .next(" — ", "check the parent directory is writable, or create it with ")
        .step(Step::CreateSettings)
        .and(", then re-run ")
        .step(Step::Setup))
}

/// Setup-only creation and permission repair (the old `env_init`).
pub fn ensure_file(ctx: &Context<'_>, path: &Path) -> Result<()> {
    if !exists_or_link(path) {
        let created = path.parent().map_or(Ok(()), create_private_dir).map(|_| create_from_template(path));
        match created {
            Ok(Ok(())) => ctx.info(&format!("created {}", path.display())),
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::AlreadyExists => {} // another program was faster
            _ => return not_created(path),
        }
    }
    let meta = fs::symlink_metadata(path);
    if !meta.as_ref().is_ok_and(|m| m.file_type().is_file() && m.uid() == unsafe { libc::geteuid() }) {
        return die("config must be a user-owned regular file, not a symlink");
    }
    if fs::set_permissions(path, fs::Permissions::from_mode(0o600)).is_err() {
        return die(Problem::new(format!("could not secure config at {}", path.display()))
            .next(" — ", "check file ownership/permissions, set chmod 600, then re-run ")
            .step(Step::Setup));
    }
    Ok(())
}

/// Display value of a public setting: long opaque names and anything that
/// contains a secret are shown only as redacted.
pub fn public_value(config: &Config, key: &str) -> String {
    let value = config.get(key);
    let opaque = matches!(key, "ADDRESSES" | "NOTIFY_FROM" | "SAVED_INBOXES") && {
        let mut run = 0;
        value.bytes().any(|b| {
            run = if b.is_ascii_alphanumeric() || b"_+-".contains(&b) { run + 1 } else { 0 };
            run >= 32
        })
    };
    let mut tokens = config.values.iter().filter(|(key, _)| is_secret(key)).filter_map(|(_, token)| token.as_deref());
    let leaks = tokens.any(|token| !token.is_empty() && value.contains(token));
    if opaque || leaks {
        "<redacted>".into()
    } else {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{match_tokens, FileTokens};

    fn lit(raw: &str) -> std::result::Result<String, String> {
        literal(raw.as_bytes(), 1).map_err(|e| format!("{e:?}"))
    }

    #[test]
    fn literal_quoting_matches_shell_rules() {
        assert_eq!(lit("plain").unwrap(), "plain");
        assert_eq!(lit("'a b'").unwrap(), "a b");
        assert_eq!(lit("\"a b\"").unwrap(), "a b");
        assert_eq!(lit("'it'\\''s'").unwrap(), "it's");
        assert_eq!(lit("\"a\\nb\"").unwrap(), "a\\nb");
        assert_eq!(lit("\"a\\\"b\"").unwrap(), "a\"b");
        assert_eq!(lit("\"it's\"").unwrap(), "it's");
        assert_eq!(lit("a\\ b").unwrap(), "a b");
        assert_eq!(lit("'$(x)'").unwrap(), "$(x)");
    }

    #[test]
    fn literal_refuses_shell_syntax() {
        for raw in ["$(touch x)", "`id`", "\"$HOME\"", "a b", "a;b", "a|b", "~", "*", "'open", "end\\", "a\u{7f}"] {
            assert!(lit(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn email_shape_is_looser_than_the_configuration() {
        for good in [
            "o'brien@example.net",
            "Me+tag@Example.org",
            "a_b=c@sub.example.c0m",
            "jürgen@exämple.de",
            "a@xn--p1ai.xn--p1ai",
        ] {
            assert!(email_shaped(good), "{good}");
        }
        for bad in [
            "",
            "new",
            "@example.net",
            "new@",
            "new@example",
            "new@.net",
            "new@example.",
            "new@example..net",
            "new@@example.net",
            "a@example.net,b@example.net",
            "new @example.net",
            "new@exam ple.net",
            "new@example.net\n",
            "<new@example.net>",
            "new@example,net.org",
            "new\u{a0}@example.net",
            "new@example.net/x",
        ] {
            assert!(!email_shaped(bad), "{bad}");
        }
    }

    #[test]
    fn field_validation() {
        assert!(field_valid("DOMAIN", "example.com"));
        assert!(field_valid("DOMAIN", "sub.Example.co"));
        for bad in ["example", "example.", ".example.com", "a..b.com", "-a.com", "a.c0m", "http://a.com", "a.com/x"] {
            assert!(!field_valid("DOMAIN", bad), "{bad}");
        }
        assert!(field_valid("DEST_EMAIL", "me+tag@example.net"));
        assert!(!field_valid("DEST_EMAIL", "me@@example.net"));
        assert!(field_valid("ADDRESSES", "hello, contact"));
        for bad in [",a", "a,", "a,,b", "a,a", "a b"] {
            assert!(!field_valid("ADDRESSES", bad), "{bad}");
        }
        assert!(field_valid("CF_ZONE_ID", &"a".repeat(32)));
        assert!(!field_valid("CF_ZONE_ID", &"g".repeat(32)));
        assert!(!field_valid("GDDY_PAT", "a\tb"));
        assert!(!field_valid("REGISTRAR", "GoDaddy"));
        assert!(field_valid("NOTIFY_FROM", "alerts") && field_valid("NOTIFY_FROM", "a.b+c_d-1"));
        for bad in ["", "alerts@example.com", ".alerts", "a b", "a,b", &"a".repeat(65)] {
            assert!(!field_valid("NOTIFY_FROM", bad), "{bad}");
        }
        assert!(key_valid("NOTIFY_FROM") && !is_secret("NOTIFY_FROM"));
        for bad in [".a", "a.", "a..b"] {
            assert!(!field_valid("NOTIFY_FROM", bad), "{bad}");
            assert!(!field_valid("ADDRESSES", bad), "{bad}");
            assert!(!field_valid("ADDRESSES", &format!("hello, {bad}")), "{bad}");
            assert!(!field_valid("DEST_EMAIL", &format!("{bad}@example.net")), "{bad}");
        }
        for good in ["hello", "first.last", "a+tag", "a-b", "a-", "a_"] {
            assert!(field_valid("NOTIFY_FROM", good), "{good}");
            assert!(field_valid("ADDRESSES", good), "{good}");
            assert!(field_valid("DEST_EMAIL", &format!("{good}@example.net")), "{good}");
        }
    }

    #[test]
    fn saved_inboxes_format() {
        let value = "hello@example.com:me@example.net,work@example.org sales@example.org:me@example.net";
        let entries = parse_saved(value).unwrap();
        assert_eq!(
            entries,
            vec![
                ("hello@example.com".into(), vec!["me@example.net".into(), "work@example.org".into()]),
                ("sales@example.org".into(), vec!["me@example.net".into()]),
            ]
        );
        assert_eq!(format_saved(&entries), value);
        assert_eq!(parse_saved(""), Some(vec![]));
        assert!(field_valid("SAVED_INBOXES", value) && !field_valid("SAVED_INBOXES", ""));
        for bad in [
            "hello@example.com",
            "hello@example.com:",
            ":me@example.net",
            "hello:me@example.net",
            "hello@example.com:me@example.net,",
            "hello@example.com:me@example.net,,work@example.org",
            "hello@example.com:me@example.net, work@example.org",
            "hello@example.com:o'brien@example.net",
            "hello@example.com:me@example.net  sales@example.com:me@example.net",
            "hello@example.com:me@example.net ",
            "hello@example.com:me@example.net,ME@Example.net",
            "hello@example.com:me@example.net Hello@example.com:work@example.org",
        ] {
            assert!(!field_valid("SAVED_INBOXES", bad), "{bad}");
        }
        assert!(key_valid("SAVED_INBOXES") && !is_secret("SAVED_INBOXES"));
    }

    #[test]
    fn local_part_is_a_dot_atom() {
        assert!(!local_valid(".hello"), "leading dot");
        assert!(!local_valid("hello."), "trailing dot");
        assert!(!local_valid("first..last"), "consecutive dots");
        assert!(!local_valid("a...b"), "three dots");
        assert!(!local_valid("a.b."), "trailing dot after a dotted atom");
        assert!(local_valid("first.last") && local_valid("a.b.c") && local_valid("a"), "single dots between atoms");
    }

    fn write_setting(path: &Path, key: &str, value: &str) -> std::io::Result<()> {
        Locked::open(path).unwrap().write(&[(key, value)])
    }

    fn private(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("config");
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        path
    }

    #[test]
    fn read_file_rules() {
        let dir = tempfile::tempdir().unwrap();
        let path = private(dir.path(), "# comment\n  DOMAIN=example.com  \nADDRESSES='a, b'");
        let values = read_file(&path).unwrap();
        assert_eq!(values, vec![("DOMAIN".into(), "example.com".into()), ("ADDRESSES".into(), "a, b".into())]);
        for body in ["DOMAIN = x\n", "UNKNOWN=1\n", "DOMAIN=a.com\nDOMAIN=b.com\n", "DOMAIN=a.com\r\n", "lower=1\n"] {
            let path = private(dir.path(), body);
            assert!(read_file(&path).is_err(), "{body:?}");
        }
        let path = private(dir.path(), "DOMAIN=example.com\n");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_file(&path).is_err());
    }

    #[test]
    fn set_rewrites_one_key_privately() {
        let dir = tempfile::tempdir().unwrap();
        let path = private(
            dir.path(),
            "# keep\nDOMAIN=example.com\nCF_ZONE_ID=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nADDRESSES=hello",
        );
        let mut config = Config { path: path.clone(), values: HashMap::new(), chosen: None, held: None };
        for key in KEYS {
            config.values.insert(key.to_string(), None);
        }
        config.put("DOMAIN", "example.com");
        config.set("GDDY_PAT", "it's secret").unwrap();
        config.set("DOMAIN", "new.example").unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# keep\nADDRESSES=hello\n"), "{text}");
        assert!(text.contains("GDDY_PAT='it'\\''s secret'\n"));
        assert!(text.contains("CF_ZONE_ID=''\n"));
        assert!(text.ends_with("DOMAIN='new.example'\n"));
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let reread = read_file(&path).unwrap();
        assert!(reread.contains(&("GDDY_PAT".into(), "it's secret".into())));
    }

    #[test]
    fn set_checked_refuses_what_config_set_refuses_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let body = "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\n";
        let path = private(dir.path(), body);
        let message = |key: &str, value: &str| {
            let read = || -> Result<Config> { panic!("{key} was read before its value was checked") };
            match set_checked(read, None, key, value) {
                Err(Error::Config(problem)) => problem.message,
                other => panic!("{key}={value:?}: {other:?}"),
            }
        };
        assert_eq!(message("DOMAIN", "bad..example"), "DOMAIN has invalid input");
        assert_eq!(message("DEST_EMAIL", "nope"), "DEST_EMAIL has invalid input");
        assert_eq!(message("GDDY_PAT", "tab\there"), "GDDY_PAT has invalid input");
        assert_eq!(message("CF_ZONE_ID", "zone"), "CF_ZONE_ID has invalid input");
        let long = format!("{}@example.net", "a".repeat(4085));
        assert_eq!(message("DEST_EMAIL", &long), "value exceeds 4096 bytes");
        assert_eq!(fs::read_to_string(&path).unwrap(), body);
    }

    #[test]
    fn set_checked_takes_a_value_of_4096_bytes_and_clears_with_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = private(dir.path(), "DOMAIN=example.com\nGDDY_PAT=old\n");
        let token = "t".repeat(4096);
        set_checked(|| Config::saved(path.clone()), None, "GDDY_PAT", &token).unwrap();
        assert!(read_file(&path).unwrap().contains(&("GDDY_PAT".into(), token)));
        set_checked(|| Config::saved(path.clone()), None, "GDDY_PAT", "").unwrap();
        assert!(read_file(&path).unwrap().contains(&("GDDY_PAT".into(), String::new())));
    }

    #[test]
    fn set_checked_for_a_domain_refuses_another_domains_file_and_claims_one_without() {
        let dir = tempfile::tempdir().unwrap();
        let body = "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\n";
        let path = private(dir.path(), body);
        let refused = set_checked(|| Config::saved(path.clone()), Some("Other.Example"), "DEST_EMAIL", "a@example.org");
        let Err(Error::Config(problem)) = refused else { panic!("expected a refusal, got {refused:?}") };
        let expected = format!("{} is for example.com, not for other.example; nothing was saved", path.display());
        assert_eq!(problem.message, expected);
        assert_eq!(fs::read_to_string(&path).unwrap(), body);
        set_checked(|| Config::saved(path.clone()), Some("EXAMPLE.com"), "DEST_EMAIL", "a@example.org").unwrap();
        assert!(read_file(&path).unwrap().contains(&("DEST_EMAIL".into(), "a@example.org".into())));

        let path = private(dir.path(), "CF_ZONE_ID=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n");
        set_checked(|| Config::saved(path.clone()), Some("Example.NET"), "DEST_EMAIL", "a@example.org").unwrap();
        let saved = read_file(&path).unwrap();
        for (key, value) in [("DOMAIN", "example.net"), ("CF_ZONE_ID", ""), ("DEST_EMAIL", "a@example.org")] {
            assert_eq!(value_of(&saved, key), value, "{key}");
        }
    }

    #[test]
    fn a_save_check_leaves_the_directory_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = private(dir.path(), "DOMAIN=example.com\n");
        let config = Config { path: path.clone(), values: HashMap::new(), chosen: None, held: None };
        config.check_saveable().unwrap();
        let names: Vec<_> = fs::read_dir(dir.path()).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(names, ["config"]);
        assert_eq!(fs::read_to_string(&path).unwrap(), "DOMAIN=example.com\n");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o500)).unwrap();
        let unsaveable = config.check_saveable();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let Err(Error::Fail(problem)) = unsaveable else { panic!("expected a failure, got {unsaveable:?}") };
        assert!(problem.message.starts_with("could not save the configuration"), "{}", problem.message);
    }

    #[test]
    fn concurrent_writes_to_one_file_all_survive() {
        let dir = tempfile::tempdir().unwrap();
        let path = private(dir.path(), "# keep\n");
        std::thread::scope(|scope| {
            for key in ["DOMAIN", "ADDRESSES", "NOTIFY_FROM"] {
                let path = &path;
                scope.spawn(move || {
                    for round in 0..20 {
                        let value = format!("{key}{round}");
                        write_setting(path, key, &value).unwrap();
                        // Only this thread changes this key, so no other write may bring back an old value.
                        let saved = read_file(path).unwrap();
                        assert!(saved.contains(&(key.into(), value)), "{key} {round}: {saved:?}");
                    }
                });
            }
        });
    }

    #[test]
    fn a_domain_file_is_found_by_a_domain_name_only() {
        let dir = tempfile::tempdir().unwrap();
        let default = dir.path().join(".env");
        let own = dir.path().join("domains/example.org.env");
        assert_eq!(domain_path(&default, "Example.ORG"), Some(own.clone()));
        for bad in ["", "..", "../example.org", "a/b.com", "/etc/passwd.com", "example", "example.org/", "a.com\0.io"] {
            assert_eq!(domain_path(&default, bad), None, "{bad:?}");
        }

        assert_eq!(own_file(&default, "example.org"), None); // no file of its own
        fs::create_dir(dir.path().join("domains")).unwrap();
        fs::write(&own, "").unwrap();
        assert_eq!(own_file(&default, "Example.org"), Some(own.clone())); // and no default file either
        let write_default = |body: &str| fs::rename(private(dir.path(), body), &default).unwrap();
        write_default("DOMAIN=example.com\n");
        assert_eq!(own_file(&default, "example.org"), Some(own));
        write_default("DOMAIN=Example.org\n");
        assert_eq!(own_file(&default, "example.org"), None); // the default file has this domain
    }

    #[test]
    fn the_lock_is_waited_for_and_then_given_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = private(dir.path(), "DOMAIN=example.com\n");
        let held = Locked::open(&path).unwrap();
        let started = Instant::now();
        let wait = Duration::from_millis(50);
        assert_eq!(lock_directory(&path, wait).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        assert!(started.elapsed() >= wait);
        drop(held);
        // The OS releases the flock on close, but under load the release can lag the drop;
        // wait for it within a bound rather than assuming it is instant.
        assert!(lock_directory(&path, Duration::from_secs(5)).unwrap().is_some());
    }

    #[test]
    fn waiting_for_the_lock_is_reported_once_and_only_when_it_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let path = private(dir.path(), "DOMAIN=example.com\n");
        let reported = std::cell::Cell::new(0);
        let held = Locked::open(&path).unwrap();
        let wait = Duration::from_millis(50);
        let report = || reported.set(reported.get() + 1);
        assert_eq!(lock_directory_or_wait(&path, wait, report).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        assert_eq!(reported.get(), 1);
        drop(held);
        // The "only when held" half needs a lock that is verifiably free. Any drop-then-
        // re-acquire on this directory races the OS flock release, which under load can lag
        // the drop (the sibling test above documents the lag), so the re-acquire can observe
        // a stale hold and fire `report`. A directory no one has locked has no release in
        // flight, so its acquire cannot observe a hold and `reported` stays 1.
        let free_dir = tempfile::tempdir().unwrap();
        let free_path = private(free_dir.path(), "DOMAIN=example.org\n");
        drop(Locked::open_or_wait(&free_path, report).unwrap());
        assert_eq!(reported.get(), 1);
    }

    #[test]
    fn a_symlink_put_in_place_of_the_file_after_the_lock_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let path = private(dir.path(), "DOMAIN=example.com\n");
        let locked = Locked::open(&path).unwrap();
        let target = dir.path().join("target");
        fs::rename(&path, &target).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(locked.write(&[("DOMAIN", "example.org")]).is_err());
        assert_eq!(fs::read_link(&path).unwrap(), target);
        assert_eq!(fs::read(&target).unwrap(), b"DOMAIN=example.com\n");
    }

    #[test]
    fn a_new_domain_drops_the_zone_saved_for_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let zone = "a".repeat(32);
        let path = private(dir.path(), &format!("DOMAIN=example.com\nCF_ZONE_ID={zone}\n"));
        let mut config = Config::read(path.clone(), &Overrides::default()).unwrap();
        // Another program sets the new domain and its zone first: they belong together, so they stay.
        let other = "b".repeat(32);
        Locked::open(&path).unwrap().write(&[("DOMAIN", "example.org"), ("CF_ZONE_ID", &other)]).unwrap();
        config.set("DOMAIN", "example.org").unwrap();
        assert_eq!(value_of(&read_file(&path).unwrap(), "CF_ZONE_ID"), other);
        config.set("DOMAIN", "example.net").unwrap();
        let saved = read_file(&path).unwrap();
        assert_eq!((value_of(&saved, "DOMAIN"), value_of(&saved, "CF_ZONE_ID")), ("example.net", ""));
    }

    #[test]
    fn redaction() {
        let mut config = Config { path: PathBuf::new(), values: HashMap::new(), chosen: None, held: None };
        for key in KEYS {
            config.values.insert(key.to_string(), None);
        }
        config.put("ADDRESSES", &"a".repeat(40));
        assert_eq!(public_value(&config, "ADDRESSES"), "<redacted>");
        config.put("NOTIFY_FROM", &"x9".repeat(20));
        assert_eq!(public_value(&config, "NOTIFY_FROM"), "<redacted>");
        config.put("NOTIFY_FROM", "alerts");
        assert_eq!(public_value(&config, "NOTIFY_FROM"), "alerts");
        config.put("SAVED_INBOXES", "hello@example.com:me@example.net");
        assert_eq!(public_value(&config, "SAVED_INBOXES"), "hello@example.com:me@example.net");
        config.put("SAVED_INBOXES", &format!("hello@example.com:{}@example.net", "x9".repeat(20)));
        assert_eq!(public_value(&config, "SAVED_INBOXES"), "<redacted>");
        config.put("CLOUDFLARE_API_TOKEN", "tok123");
        config.put("DOMAIN", "tok123.example.com");
        assert_eq!(public_value(&config, "DOMAIN"), "<redacted>");
        config.put("CLOUDFLARE_API_TOKEN", "");
        config.put("CF_SENDING_TOKEN", "send456");
        config.put("DEST_EMAIL", "send456@example.net");
        assert_eq!(public_value(&config, "DEST_EMAIL"), "<redacted>");
    }

    #[test]
    fn sending_token_is_a_secret_key() {
        assert!(key_valid("CF_SENDING_TOKEN") && is_secret("CF_SENDING_TOKEN"));
        assert!(field_valid("CF_SENDING_TOKEN", "abc_DEF-123"));
        assert!(!field_valid("CF_SENDING_TOKEN", "a\tb"));
    }

    #[test]
    fn a_named_token_is_a_secret_key() {
        for good in ["CLOUDFLARE_API_TOKEN__CLIENT", "CF_SENDING_TOKEN__CLIENT_2", "GDDY_PAT__3", "GDDY_PAT___"] {
            assert!(key_valid(good) && is_secret(good), "{good}");
            assert!(field_valid(good, "it's \"<b>\" 1") && !field_valid(good, "a\tb"), "{good}");
            assert!(!KEYS.contains(&good), "{good}");
        }
        // Config::set gets keys that no parser has checked.
        for bad in ["GDDY_PAT__client", "GDDY_PAT__É", "GDDY_PAT__A B", "GDDY_PAT__A=B", "GDDY_PAT__A\n"] {
            assert!(!key_valid(bad) && !is_secret(bad) && !field_valid(bad, "x"), "{bad:?}");
        }
    }

    #[test]
    fn a_key_with_any_other_suffix_is_refused_with_its_line_number() {
        let refused = |line: &str| match parse(format!("DOMAIN=example.com\n{line}=pasted-secret\n").as_bytes()) {
            Err(Error::Config(problem)) => problem.message,
            other => panic!("{line}: {other:?}"),
        };
        for key in [
            "CLOUDFLARE_API_TOKEN__",
            "CLOUDFLARE_API_TOKEN_",
            "CLOUDFLARE_API_TOKEN_CLIENT",
            "CLOUDFLARE_API_TOKENS__CLIENT",
            "__CLIENT",
            "DOMAIN__CLIENT",
            "GDDY_ENV__CLIENT",
        ] {
            assert_eq!(refused(key), "line 2: unsupported key", "{key}");
        }
        for key in ["GDDY_PAT__client", "GDDY_PAT__CLIENT-2", "GDDY_PAT__É"] {
            assert_eq!(refused(key), "line 2: use NAME=value, no spaces around '='", "{key}");
        }
    }

    #[test]
    fn named_tokens_are_read_and_saved_apart_from_the_shared_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = private(dir.path(), "GDDY_PAT=shared\nGDDY_PAT__CLIENT='it'\\''s'\nGDDY_PAT__CLIENT_2=second\n");
        let mut config = Config::saved(path.clone()).unwrap();
        config.validate().unwrap();
        let values = |config: &Config| {
            ["GDDY_PAT", "GDDY_PAT__CLIENT", "GDDY_PAT__CLIENT_2", "CF_SENDING_TOKEN__NEW"]
                .map(|key| config.get(key).to_string())
        };
        assert_eq!(values(&config), ["shared", "it's", "second", ""]);
        config.set("GDDY_PAT__CLIENT", "a 'new' one").unwrap();
        config.set("GDDY_PAT", "other").unwrap();
        config.set("CF_SENDING_TOKEN__NEW", "added").unwrap();
        let expected = ["other", "a 'new' one", "second", "added"];
        assert_eq!(values(&config), expected);
        assert_eq!(values(&Config::saved(path.clone()).unwrap()), expected);
        let before = fs::read(&path).unwrap();
        assert!(config.set("GDDY_PAT__client", "x").is_err() && config.set("DOMAIN__CLIENT", "x").is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn an_invalid_named_token_is_named_without_its_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = private(dir.path(), "GDDY_PAT__B='pasted\tsecret'\nGDDY_PAT__A='pasted\tsecret'\n");
        let Err(Error::Config(problem)) = Config::saved(path).unwrap().validate() else { panic!("expected an error") };
        assert_eq!(problem.message, "GDDY_PAT__A has an invalid value");
    }

    #[test]
    fn the_secrets_template_holds_only_empty_shared_tokens() {
        let shared = ["CLOUDFLARE_API_TOKEN", "CF_SENDING_TOKEN", "GDDY_PAT"];
        assert_eq!(parse(SECRETS_TEMPLATE.as_bytes()).unwrap(), shared.map(|key| (key.to_string(), String::new())));
        // The names it shows as examples can be used as they are.
        let shown: String = SECRETS_TEMPLATE
            .lines()
            .filter_map(|l| l.strip_prefix('#'))
            .filter(|l| l.contains("__"))
            .map(|l| format!("{l}\n"))
            .collect();
        assert_eq!(parse(shown.as_bytes()).unwrap(), shared.map(|key| (format!("{key}__CLIENT"), String::new())));
        // The other template has every setting; SAVED_INBOXES and DRY_RUN only as comments.
        let full = parse(TEMPLATE.as_bytes()).unwrap();
        assert!(KEYS.iter().all(|key| full.iter().any(|(k, _)| k == key) || TEMPLATE.contains(&format!("\n#{key}="))));
    }

    #[test]
    fn a_new_split_env_holds_only_tokens() {
        let dir = tempfile::tempdir().unwrap();
        tree(dir.path(), &[("domains.json", r#"{"version": 1}"#)]);
        let env = dir.path().join(".env");
        assert!(init(&env, Some("example.org")).unwrap());
        assert_eq!(fs::read_to_string(&env).unwrap(), SECRETS_TEMPLATE);
        assert!(ignored(&Place::at(&env).unwrap()).is_empty());
        // Any other file there is a single one, with every setting.
        let single = dir.path().join("single.env");
        assert!(init(&single, Some("Example.org")).unwrap());
        assert!(saved_for(&single, "example.org"));
    }

    #[test]
    fn files_are_created_together_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join("domains").join(name);
        create_files(&[(at("b.env"), b"old".to_vec())]).unwrap();
        // The second file appears after the checks, as another program could make it.
        let files = [(at("a.env"), b"new".to_vec()), (at("b.env"), b"new".to_vec()), (at("c.env"), b"new".to_vec())];
        assert!(create_files(&files).is_err());
        assert!(!exists_or_link(&at("a.env")) && !exists_or_link(&at("c.env")));
        assert_eq!(fs::read(at("b.env")).unwrap(), b"old");
    }

    #[test]
    fn godaddy_overrides_carry_the_environment_and_token_a_domain_was_chosen_with() {
        let dir = tempfile::tempdir().unwrap();
        let path = private(dir.path(), "GDDY_ENV=prod\nGDDY_PAT=file-pat\n");
        let overrides = Overrides {
            godaddy_env: Some("ote".into()),
            godaddy_pat: Some("chosen-pat".into()),
            ..Overrides::default()
        };
        let config = Config::load(path.clone(), &overrides).unwrap();
        assert_eq!((config.get("GDDY_ENV"), config.get("GDDY_PAT")), ("ote", "chosen-pat"));
        // No override: the file's own values, as before.
        let config = Config::load(path, &Overrides::default()).unwrap();
        assert_eq!((config.get("GDDY_ENV"), config.get("GDDY_PAT")), ("prod", "file-pat"));
    }

    #[test]
    fn an_empty_godaddy_token_override_clears_the_files_but_an_empty_environment_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = private(dir.path(), "GDDY_ENV=prod\nGDDY_PAT=file-pat\n");
        let overrides =
            Overrides { godaddy_env: Some(String::new()), godaddy_pat: Some(String::new()), ..Overrides::default() };
        let config = Config::load(path, &overrides).unwrap();
        assert_eq!(config.get("GDDY_ENV"), "prod", "an empty environment override changes nothing");
        assert_eq!(config.get("GDDY_PAT"), "", "an empty token override clears the file's");
    }

    /// Write private files under `dir`, each with its path and content.
    fn tree(dir: &Path, files: &[(&str, &str)]) {
        for (name, body) in files {
            let path = dir.join(name);
            create_private_dir(path.parent().unwrap()).unwrap();
            fs::write(&path, body).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    const STORE: &str = r#"{"version": 1, "domains": {"example.org": {}, "bad.example": "not a record"}}"#;

    #[test]
    fn a_path_means_a_single_file_or_the_split_layout() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let place = |name: &str| Place::at(&at(name)).unwrap();
        let split = |domain: Option<&str>| Place::Split { env: at(".env"), domain: domain.map(str::to_string) };
        let names = [".env", "work.env", "domains/example.org.env", "domains/example.net.env"];
        for name in names {
            assert_eq!(place(name), Place::File(at(name)), "without domains.json, {name}");
        }

        tree(dir.path(), &[("domains.json", STORE)]);
        assert_eq!(place(".env"), split(None), "a missing .env too");
        tree(dir.path(), &names.map(|name| (name, "")));
        assert_eq!(place(".env"), split(None));
        assert_eq!((place(".env").path(), place(".env").settings_path()), (&*at(".env"), at("domains.json")));
        for name in &names[1..] {
            assert_eq!(place(name), Place::File(at(name)), "{name}");
            assert_eq!(place(name).settings_path(), at(name));
        }

        // A domain's own path goes on meaning the domain, unless domains.json does not have it.
        fs::remove_dir_all(at("domains")).unwrap();
        for name in ["domains/example.org.env", "domains/Example.ORG.env"] {
            assert_eq!(place(name), split(Some("example.org")), "{name}");
        }
        assert_eq!(place("domains/bad.example.env"), split(Some("bad.example")));
        for name in ["domains/example.net.env", "domains/example.org", "example.org.env", "other/example.org.env"] {
            assert_eq!(place(name), Place::File(at(name)), "{name}");
        }
        create_private_dir(&at("domains")).unwrap();
        std::os::unix::fs::symlink(at("nowhere"), at("domains/example.org.env")).unwrap();
        assert_eq!(
            place("domains/example.org.env"),
            Place::File(at("domains/example.org.env")),
            "a broken link is there"
        );
    }

    #[test]
    fn a_place_names_the_domain_that_the_configuration_uses() {
        let _fixture = crate::support::Fixture::new(""); // holds the environment for this test
        let (_dir, env) = two_domains();
        let of_path = domain_path(&env, "example.com").unwrap();
        for (path, given, exported, domain) in [
            (&env, None, None, None),
            (&env, Some("Example.org"), Some("example.com"), Some("example.org")),
            (&env, Some(""), Some("Example.com"), Some("example.com")),
            (&of_path, None, None, Some("example.com")),
            (&of_path, None, Some("example.org"), Some("example.org")),
            (&of_path, None, Some(""), None),
        ] {
            std::env::remove_var("DOMAIN");
            exported.iter().for_each(|value| std::env::set_var("DOMAIN", value));
            assert_eq!(Place::at(path).unwrap().domain(given).as_deref(), domain, "{given:?} {exported:?}");
            let overrides = Overrides { domain: given.map(str::to_string), ..Overrides::default() };
            assert_eq!(Config::read(path.clone(), &overrides).unwrap().get("DOMAIN"), domain.unwrap_or_default());
        }
        std::env::remove_var("DOMAIN");
        assert_eq!(Place::File(env).domain(Some("example.com")), None);
    }

    #[test]
    fn a_store_that_cannot_be_read_is_an_error_and_not_a_single_file() {
        let dir = tempfile::tempdir().unwrap();
        tree(dir.path(), &[("domains.json", STORE), (".env", "DOMAIN=example.com\n"), ("work.env", "")]);
        fs::set_permissions(dir.path().join("domains.json"), fs::Permissions::from_mode(0o644)).unwrap();
        for name in [".env", "domains/example.org.env"] {
            let Err(Error::Config(problem)) = Config::saved(dir.path().join(name)) else { panic!("{name}") };
            assert_eq!(problem.message, "domains.json must have mode 600", "{name}");
        }
        Config::saved(dir.path().join("work.env")).unwrap();
        assert_eq!(home_path_in(&dir.path().join(".env"), "example.org"), dir.path().join(".env"));
    }

    #[test]
    fn a_split_env_gives_only_its_tokens() {
        const FULL: &str = "DOMAIN=example.com\nDEST_EMAIL=not-an-email\nADDRESSES=contact\nNOTIFY_FROM=alerts\n\
            SAVED_INBOXES=a@example.com:me@example.net\nREGISTRAR=godaddy\nGDDY_ENV=ote\n\
            CF_ZONE_ID=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nCF_ACCOUNT_ID=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\nDRY_RUN=1\n\
            CLOUDFLARE_API_TOKEN=token\nCF_SENDING_TOKEN=sending\nGDDY_PAT=pat\nGDDY_PAT__CLIENT=client\n";
        let dir = tempfile::tempdir().unwrap();
        tree(dir.path(), &[("domains.json", STORE), (".env", FULL), ("work.env", FULL)]);
        let single = Config::saved(dir.path().join("work.env")).unwrap();
        for (key, value) in parse(FULL.as_bytes()).unwrap() {
            assert_eq!(single.get(&key), value);
        }
        let env = dir.path().join(".env");
        let old = dir.path().join("domains/example.org.env");
        for (path, domain) in [(&env, ""), (&old, "example.org")] {
            let config = Config::saved(path.clone()).unwrap();
            config.validate().unwrap();
            assert_eq!(config.path, env);
            let expected = [
                ("DOMAIN", domain),
                ("DEST_EMAIL", ""),
                ("ADDRESSES", "hello"),
                ("NOTIFY_FROM", ""),
                ("SAVED_INBOXES", ""),
                ("REGISTRAR", "manual"),
                ("GDDY_ENV", "prod"),
                ("CF_ZONE_ID", ""),
                ("CF_ACCOUNT_ID", ""),
                ("DRY_RUN", "0"),
                ("CLOUDFLARE_API_TOKEN", "token"),
                ("CF_SENDING_TOKEN", "sending"),
                ("GDDY_PAT", "pat"),
                ("GDDY_PAT__CLIENT", "client"),
            ];
            for (key, value) in expected {
                assert_eq!(config.get(key), value, "{key} of {}", path.display());
            }
            let ignored = ignored(&Place::at(path).unwrap());
            assert_eq!(ignored, KEYS.into_iter().filter(|key| !is_secret(key)).collect::<Vec<_>>());
        }
        assert!(ignored(&Place::at(&dir.path().join("work.env")).unwrap()).is_empty());
        // The template's empty settings are not worth a warning.
        tree(dir.path(), &[(".env", "DOMAIN=\nDEST_EMAIL=''\nCLOUDFLARE_API_TOKEN=token\n")]);
        assert!(ignored(&Place::at(&env).unwrap()).is_empty());
    }

    /// Two domains with fields that cmail does not know, before, between and after those it does.
    const TWO: &str = r#"{
  "note": "kept",
  "version": 1,
  "default": "example.com",
  "domains": {
    "example.com": {
      "destination": "com@example.net",
      "color": {"b": 1, "a": 2},
      "addresses": ["hello", "contact"],
      "zone_id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    },
    "example.org": {
      "sending_token": "client",
      "destination": "org@example.net",
      "zone_id": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
      "note": null
    }
  }
}"#;
    const TOKENS: &str = "# mine\nCLOUDFLARE_API_TOKEN=shared\nCF_SENDING_TOKEN=sending\nGDDY_PAT=pat\n\
        CF_SENDING_TOKEN__CLIENT=client\nDEST_EMAIL=ignored@example.net\n";

    /// A directory in the split layout with [`TWO`] and [`TOKENS`], and the path of its `.env`.
    fn two_domains() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        tree(dir.path(), &[("domains.json", TWO), (".env", TOKENS)]);
        let env = dir.path().join(".env");
        (dir, env)
    }

    fn for_domain(domain: &str) -> Overrides {
        Overrides { domain: Some(domain.into()), ..Overrides::default() }
    }

    /// The configuration of a domain, as the files have it.
    fn saved_as(env: &Path, domain: &str) -> Config {
        Config::merge(env.to_path_buf(), unset(), &for_domain(domain)).unwrap()
    }

    fn config_problem<T: std::fmt::Debug>(result: Result<T>) -> Problem {
        match result {
            Err(Error::Config(problem)) => problem,
            other => panic!("expected a configuration error, got {other:?}"),
        }
    }

    #[test]
    fn a_saved_setting_changes_only_its_own_file_and_domain() {
        let (dir, env) = two_domains();
        let store = dir.path().join("domains.json");
        let json = |body: &str| serde_json::from_str::<serde_json::Value>(body).unwrap();
        for (key, value, field, saved) in [
            ("DEST_EMAIL", "new@example.net", "destination", r#""new@example.net""#),
            ("ADDRESSES", "hello, info", "addresses", r#"["hello", "info"]"#),
            ("NOTIFY_FROM", "alerts", "notify_from", r#""alerts""#),
            (
                "SAVED_INBOXES",
                "b@example.com:me@example.net a@example.com:me@example.net,you@example.org",
                "saved_inboxes",
                r#"{"b@example.com": ["me@example.net"], "a@example.com": ["me@example.net", "you@example.org"]}"#,
            ),
            ("REGISTRAR", "godaddy", "registrar", r#""godaddy""#),
            ("GDDY_ENV", "ote", "godaddy_env", r#""ote""#),
            ("CF_ZONE_ID", "cccccccccccccccccccccccccccccccc", "zone_id", r#""cccccccccccccccccccccccccccccccc""#),
            (
                "CF_ACCOUNT_ID",
                "dddddddddddddddddddddddddddddddd",
                "account_id",
                r#""dddddddddddddddddddddddddddddddd""#,
            ),
            ("ADDRESSES", "", "addresses", "[]"),
            ("NOTIFY_FROM", "", "notify_from", r#""""#),
        ] {
            fs::write(&store, TWO).unwrap();
            let mut config = saved_as(&env, "Example.COM");
            config.set(key, value).unwrap();
            assert_eq!(config.get(key), value, "{key}");
            assert_eq!(saved_as(&env, "example.com").get(key), value.replace(", ", ","), "{key}");
            let mut expected = json(TWO);
            expected["domains"]["example.com"][field] = json(saved);
            // Compared as text, because the order of the fields must be kept too.
            let expected = serde_json::to_string_pretty(&expected).unwrap() + "\n";
            assert_eq!(fs::read_to_string(&store).unwrap(), expected, "{key}");
            assert_eq!(fs::metadata(&store).unwrap().mode() & 0o777, 0o600);
            assert_eq!(fs::read_to_string(&env).unwrap(), TOKENS, "{key}");
        }
        fs::write(&store, TWO).unwrap();
        for (domain, key, saved_key) in [
            ("example.com", "CLOUDFLARE_API_TOKEN", "CLOUDFLARE_API_TOKEN"),
            ("example.com", "CF_SENDING_TOKEN", "CF_SENDING_TOKEN"),
            ("example.org", "CF_SENDING_TOKEN", "CF_SENDING_TOKEN__CLIENT"), // the shared one is not its own
            ("example.org", "GDDY_PAT", "GDDY_PAT"),
            ("", "CF_SENDING_TOKEN__CLIENT", "CF_SENDING_TOKEN__CLIENT"),
        ] {
            fs::write(&env, TOKENS).unwrap();
            let mut config = saved_as(&env, domain);
            config.set(key, "it's new").unwrap();
            assert_eq!((config.get(key), saved_as(&env, domain).get(key)), ("it's new", "it's new"), "{key}");
            let others = |body: &str| -> Vec<String> {
                let prefix = format!("{saved_key}=");
                body.lines().filter(|line| !line.starts_with(&prefix)).map(str::to_string).collect()
            };
            let now = fs::read_to_string(&env).unwrap();
            assert_eq!(others(&now), others(TOKENS), "{key} of {domain}");
            assert!(now.ends_with(&format!("{saved_key}='it'\\''s new'\n")), "{key} of {domain}: {now}");
            assert_eq!(fs::read_to_string(&store).unwrap(), TWO, "{key} of {domain}");
        }
    }

    #[test]
    fn options_go_before_the_environment_the_files_and_the_defaults() {
        let (_dir, env) = two_domains();
        let read = |exported: &[(&str, &str)], overrides: &Overrides| {
            let mut values = unset();
            values.extend(exported.iter().map(|(key, value)| (key.to_string(), Some(value.to_string()))));
            Config::merge(env.clone(), values, overrides).unwrap()
        };
        let options = Overrides {
            destination: Some("option@example.net".into()),
            token: Some("option".into()),
            ..for_domain("example.com")
        };
        let exported = [("DEST_EMAIL", "exported@example.net"), ("CLOUDFLARE_API_TOKEN", "exported")];
        for (exported, overrides, email, token) in [
            (&exported[..], &options, "option@example.net", "option"),
            (&exported, &for_domain("example.com"), "exported@example.net", "exported"),
            (&[], &for_domain("example.com"), "com@example.net", "shared"),
            (&[("DEST_EMAIL", "")], &for_domain("example.com"), "", "shared"), // exported empty is set
        ] {
            let config = read(exported, overrides);
            assert_eq!((config.get("DEST_EMAIL"), config.get("CLOUDFLARE_API_TOKEN")), (email, token));
        }
        let config = read(&[], &for_domain("example.org"));
        let defaults = ["ADDRESSES", "GDDY_ENV", "REGISTRAR", "DRY_RUN"].map(|key| config.get(key));
        assert_eq!(defaults, ["hello", "prod", "manual", "0"]);

        // The option goes before an exported DOMAIN, whose zone is never used for the other domain.
        let zones = ["a", "b", "e"].map(|letter| letter.repeat(32));
        let of_com = [("DOMAIN", "Example.com"), ("CF_ZONE_ID", zones[2].as_str())];
        for (exported, overrides, domain, zone) in [
            (&of_com[..], &Overrides::default(), "example.com", &zones[2]),
            (&of_com, &for_domain("example.com"), "example.com", &zones[2]),
            (&of_com, &for_domain("example.org"), "example.org", &zones[1]),
            (&of_com[..1], &Overrides::default(), "example.com", &zones[0]),
        ] {
            let config = read(exported, overrides);
            assert_eq!((config.get("DOMAIN"), config.get("CF_ZONE_ID")), (domain, zone.as_str()));
        }
    }

    #[test]
    fn a_domain_uses_the_tokens_it_names_and_never_the_shared_ones_instead() {
        for (key, field) in
            [("CLOUDFLARE_API_TOKEN", "token"), ("CF_SENDING_TOKEN", "sending_token"), ("GDDY_PAT", "godaddy_token")]
        {
            let dir = tempfile::tempdir().unwrap();
            let env = dir.path().join(".env");
            let store = format!(
                r#"{{"version": 1, "domains": {{"example.com": {{"{field}": ""}}, "example.org": {{"{field}": "client_2"}}}}}}"#
            );
            tree(dir.path(), &[("domains.json", &store), (".env", &format!("{key}=shared\n{key}__CLIENT_2=own\n"))]);
            assert_eq!(saved_as(&env, "example.com").get(key), "shared", "an empty name is none");
            let config = saved_as(&env, "example.org");
            config.validate().unwrap();
            assert_eq!(config.get(key), "own");
            assert_eq!(config.lock().unwrap().get(key), "own");

            for missing in ["", &format!("{key}__CLIENT_2=\n"), &format!("{key}__CLIENT=other\n")] {
                fs::write(&env, format!("{key}=shared\n{missing}")).unwrap();
                saved_as(&env, "example.com").validate().unwrap();
                let config = saved_as(&env, "example.org");
                assert_eq!(config.get(key), "", "{missing}");
                let message = format!("{key}__CLIENT_2 is not set in .env, and domains.json names it for example.org");
                for result in [config.validate(), config.ready()] {
                    assert_eq!(config_problem(result).message, message);
                }
                // A token for this run goes before the files, so none is missing.
                let exported = unset().into_iter().chain([(key.to_string(), Some("exported".to_string()))]).collect();
                let config = Config::merge(env.clone(), exported, &for_domain("example.org")).unwrap();
                config.validate().unwrap();
                assert_eq!(config.get(key), "exported");
                // Saving the domain's token corrects it.
                set_checked(|| Ok(saved_as(&env, "example.org")), Some("example.org"), key, "new").unwrap();
                let config = saved_as(&env, "example.org");
                config.validate().unwrap();
                assert_eq!((config.get(key), saved_as(&env, "example.com").get(key)), ("new", "shared"));
            }
        }
    }

    #[test]
    fn concurrent_saves_of_two_domains_and_a_token_all_survive() {
        let (_dir, env) = two_domains();
        std::thread::scope(|scope| {
            for (domain, key) in
                [("example.com", "NOTIFY_FROM"), ("example.org", "NOTIFY_FROM"), ("example.org", "CF_SENDING_TOKEN")]
            {
                let env = &env;
                scope.spawn(move || {
                    let mut config = saved_as(env, domain); // read once, so each save must reread the files
                    for round in 0..20 {
                        let value = format!("{domain}-{round}");
                        config.set(key, &value).unwrap();
                        assert_eq!(saved_as(env, domain).get(key), value);
                    }
                });
            }
        });
        let com = saved_as(&env, "example.com");
        let org = saved_as(&env, "example.org");
        assert_eq!((com.get("NOTIFY_FROM"), com.get("DEST_EMAIL")), ("example.com-19", "com@example.net"));
        assert_eq!((org.get("NOTIFY_FROM"), org.get("DEST_EMAIL")), ("example.org-19", "org@example.net"));
        assert_eq!((org.get("CF_SENDING_TOKEN"), com.get("CF_SENDING_TOKEN")), ("example.org-19", "sending"));
    }

    #[test]
    fn a_save_that_fails_halfway_says_what_was_saved() {
        let changes = [("DEST_EMAIL", "new@example.net"), ("GDDY_PAT", "new"), ("NOTIFY_FROM", "alerts")];
        let failure = |result: Result<()>| match result {
            Err(Error::Fail(problem)) => problem.message.clone(),
            other => panic!("expected a failure, got {other:?}"),
        };
        // The second file cannot be replaced: a directory is in its place.
        let (dir, env) = two_domains();
        let (store, aside) = (dir.path().join("domains.json"), dir.path().join("aside"));
        let mut config = saved_as(&env, "example.com");
        let locked = config.lock().unwrap();
        fs::rename(&store, &aside).unwrap();
        fs::create_dir(&store).unwrap();
        let message = failure(config.save(locked, &changes));
        assert_eq!(message, "saved GDDY_PAT in .env, but could not save DEST_EMAIL, NOTIFY_FROM in domains.json");
        assert_eq!((config.get("GDDY_PAT"), config.get("DEST_EMAIL")), ("new", "com@example.net"));
        fs::remove_dir(&store).unwrap();
        fs::rename(&aside, &store).unwrap();
        let now = saved_as(&env, "example.com");
        assert_eq!((now.get("GDDY_PAT"), now.get("DEST_EMAIL")), ("new", "com@example.net"));
        assert_eq!(fs::read_to_string(&store).unwrap(), TWO);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2, "no temporary file is left");
        // Saving again finishes it.
        let locked = config.lock().unwrap();
        config.save(locked, &changes).unwrap();
        assert_eq!(saved_as(&env, "example.com").get("DEST_EMAIL"), "new@example.net");

        // The first file cannot be replaced: nothing is saved.
        let (dir, env) = two_domains();
        let mut config = saved_as(&env, "example.com");
        let locked = config.lock().unwrap();
        fs::rename(&env, dir.path().join("aside")).unwrap();
        let message = failure(config.save(locked, &changes));
        assert_eq!(message, "could not save DEST_EMAIL, GDDY_PAT, NOTIFY_FROM in config");
        assert_eq!((config.get("GDDY_PAT"), config.get("DEST_EMAIL")), ("pat", "com@example.net"));
        assert_eq!(fs::read_to_string(dir.path().join("domains.json")).unwrap(), TWO);
    }

    #[test]
    fn a_new_token_replaces_one_that_others_use_only_as_the_user_chose() {
        const KEY: &str = "CLOUDFLARE_API_TOKEN";
        let (com, org) = ("example.com".to_string(), "example.org".to_string());
        let both = vec![com.clone(), org.clone()];
        let replace = |key: &str, users: &[String]| TokenChoice::Replace { key: key.into(), users: users.to_vec() };
        let (dir, env) = two_domains();
        let files =
            || (fs::read_to_string(&env).unwrap(), fs::read_to_string(dir.path().join("domains.json")).unwrap());
        let before = files();
        let save = |token: &str, choice: TokenChoice| saved_as(&env, "example.com").save_token(KEY, token, &choice);
        // The same token is there already.
        let same = NewToken::Saved { key: KEY.into(), users: both.clone() };
        for choice in [TokenChoice::Ask, TokenChoice::Own] {
            assert_eq!(save("shared", choice).unwrap(), same);
        }
        // The user must be told exactly what is replaced.
        let in_use = NewToken::InUse { key: KEY.into(), users: both.clone() };
        for choice in [TokenChoice::Ask, replace(KEY, &both[..1]), replace("CLOUDFLARE_API_TOKEN__CLIENT", &both)] {
            assert_eq!(save("new", choice).unwrap(), in_use);
        }
        assert!(config_problem(save("", TokenChoice::Own)).contains("must not be empty"));
        config_problem(saved_as(&env, "example.net").save_token(KEY, "new", &TokenChoice::Own));
        assert_eq!(files(), before);
        assert_eq!(save("new", replace(KEY, &both)).unwrap(), same);
        assert_eq!(saved_as(&env, "example.org").get(KEY), "new");

        // Under a name of its own, which later saves change too.
        let mut config = saved_as(&env, "example.com");
        let own = NewToken::Saved { key: "CLOUDFLARE_API_TOKEN__EXAMPLE_COM".into(), users: vec![com] };
        assert_eq!(config.save_token(KEY, "own", &TokenChoice::Own).unwrap(), own);
        assert_eq!(config.get(KEY), "own");
        config.set(KEY, "later").unwrap();
        // Nobody else uses it, so nobody is asked.
        assert_eq!(config.save_token(KEY, "last", &TokenChoice::Ask).unwrap(), own);
        assert_eq!((saved_as(&env, "example.com").get(KEY), saved_as(&env, "example.org").get(KEY)), ("last", "new"));
    }

    #[test]
    fn a_new_token_fills_an_empty_one_and_a_named_one_in_use_is_not_replaced() {
        const KEY: &str = "CF_SENDING_TOKEN";
        let named = r#"{"version": 1, "domains": {"a.example": {"sending_token": "client"}, "b.example": {"sending_token": "client"}, "c.example": {}}}"#;
        let dir = tempfile::tempdir().unwrap();
        tree(dir.path(), &[("domains.json", named)]);
        let env = dir.path().join(".env");
        let save =
            |domain: &str, token: &str| saved_as(&env, domain).save_token(KEY, token, &TokenChoice::Ask).unwrap();
        let both = || (format!("{KEY}__CLIENT"), vec!["a.example".to_string(), "b.example".to_string()]);
        let (key, users) = both();
        assert_eq!(save("a.example", "first"), NewToken::Saved { key, users });
        let (key, users) = both();
        assert_eq!(save("b.example", "second"), NewToken::InUse { key, users });
        assert_eq!(save("c.example", "shared"), NewToken::Saved { key: KEY.into(), users: vec!["c.example".into()] });
        let tokens = ["a.example", "b.example", "c.example"].map(|domain| saved_as(&env, domain).get(KEY).to_string());
        assert_eq!(tokens, ["first", "first", "shared"]);
    }

    #[test]
    fn a_new_token_that_cannot_be_named_for_its_domain_is_not_kept() {
        let (dir, env) = two_domains();
        let (store_path, aside) = (dir.path().join("domains.json"), dir.path().join("aside"));
        let result = change_split(&env, "nothing was saved", |saved, store| {
            // A directory in place of domains.json, once it has been read, cannot be replaced.
            fs::rename(&store_path, &aside).unwrap();
            fs::create_dir(&store_path).unwrap();
            place_token(saved, store, "example.com", ("CLOUDFLARE_API_TOKEN", "value-1"), &TokenChoice::Own)
        });
        let Err(Error::Fail(problem)) = result else { panic!("expected a failure") };
        assert_eq!(problem.message, "could not save domains.json; nothing was saved");
        assert_eq!(
            (fs::read_to_string(&env).unwrap(), fs::read_to_string(&aside).unwrap()),
            (TOKENS.into(), TWO.into())
        );
    }

    /// Add example.net with this Cloudflare token to the files beside `env`, after `before`, which gets the store.
    fn import_net(env: &Path, token: &str, before: impl FnOnce(&mut Store)) -> Result<()> {
        change_split(env, "nothing was imported", |saved, store| {
            before(store);
            let file = [("CLOUDFLARE_API_TOKEN".to_string(), token.to_string())];
            let matched = match_tokens(saved, &store.all_token_keys(), &[FileTokens::new("example.net", &file)]);
            store.add("example.net", &Record::from_file(&file, &matched.uses()[0]))?;
            Ok((matched.changes().to_vec(), ()))
        })
    }

    #[test]
    fn an_import_that_fails_halfway_puts_the_tokens_back() {
        for tokens in [Some(TOKENS), None] {
            let (dir, env) = two_domains();
            if tokens.is_none() {
                fs::remove_file(&env).unwrap();
            }
            let (store, aside) = (dir.path().join("domains.json"), dir.path().join("aside"));
            // A directory in place of domains.json, once it has been read, cannot be replaced.
            let result = import_net(&env, "new", |_| {
                fs::rename(&store, &aside).unwrap();
                fs::create_dir(&store).unwrap();
            });
            let Err(Error::Fail(problem)) = result else { panic!("expected a failure, got {result:?}") };
            assert_eq!(problem.message, "could not save domains.json; nothing was imported");
            assert_eq!(fs::read_to_string(&env).ok().as_deref(), tokens);
            fs::remove_dir(&store).unwrap();
            fs::rename(&aside, &store).unwrap();
            let files = 1 + usize::from(tokens.is_some());
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), files, "no temporary file is left");
            // Trying again works, and .env starts from the template if there is none.
            import_net(&env, "new", |_| {}).unwrap();
            assert_eq!(saved_as(&env, "example.net").get("CLOUDFLARE_API_TOKEN"), "new");
            let shared = tokens.map_or("new", |_| "shared");
            assert_eq!(saved_as(&env, "example.com").get("CLOUDFLARE_API_TOKEN"), shared);
            assert!(fs::read_to_string(&env).unwrap().starts_with(tokens.map_or("# cmail tokens.", |_| "# mine\n")));
            assert_eq!(fs::metadata(&env).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn tokens_that_cannot_be_put_back_are_named_without_their_values() {
        const NEW: [(&str, &str); 2] = [("CLOUDFLARE_API_TOKEN__EXAMPLE_NET", "value-1"), ("GDDY_PAT", "value-2")];
        let undo = |env: &Path, old: Option<&str>, tokens: &[(&str, &str)]| {
            undo_tokens(env, old.map(str::as_bytes), tokens, "nothing was imported")
        };
        for old in [Some(TOKENS), None] {
            let dir = tempfile::tempdir().unwrap();
            let env = dir.path().join(".env");
            fs::write(&env, with_settings(old.unwrap_or_default().as_bytes(), &NEW)).unwrap();
            assert_eq!(undo(&env, old, &NEW), "could not save domains.json; nothing was imported");
            assert_eq!(fs::read_to_string(&env).ok().as_deref(), old);
            // A directory in place of .env can be neither replaced nor removed as a file.
            let _ = fs::remove_file(&env);
            fs::create_dir(&env).unwrap();
            assert_eq!(
                undo(&env, old, &NEW),
                "could not save domains.json; nothing was imported, but .env still has the new \
                 CLOUDFLARE_API_TOKEN__EXAMPLE_NET, GDDY_PAT"
            );
            // Without a new token there is nothing to put back.
            assert_eq!(undo(&env, old, &[]), "could not save domains.json; nothing was imported");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "no temporary file is left");
        }
    }

    #[test]
    fn an_import_that_cannot_save_its_tokens_leaves_domains_json_alone() {
        for exists in [true, false] {
            let (dir, env) = two_domains();
            if !exists {
                fs::remove_file(&env).unwrap();
            }
            // A directory in place of .env, once it has been read, can be neither replaced nor created.
            let result = import_net(&env, "new", |_| {
                if exists {
                    fs::rename(&env, dir.path().join("aside")).unwrap();
                }
                fs::create_dir(&env).unwrap();
            });
            let Err(Error::Fail(problem)) = result else { panic!("expected a failure, got {result:?}") };
            assert_eq!(problem.message, "could not save .env; nothing was imported");
            assert_eq!(fs::read_to_string(dir.path().join("domains.json")).unwrap(), TWO);
            let files = 2 + usize::from(exists);
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), files, "no temporary file is left");
        }
    }

    #[test]
    fn files_that_are_no_longer_allowed_under_the_lock_are_not_created() {
        let dir = tempfile::tempdir().unwrap();
        let files = [".env", "domains.json"].map(|name| (dir.path().join(name), b"new".to_vec()));
        assert!(!create_files_if(&files, || false).unwrap());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        assert!(create_files_if(&files, || true).unwrap());
        // One that is there already is kept, and the other is not left behind.
        fs::remove_file(&files[0].0).unwrap();
        assert!(create_files_if(&files, || true).is_err());
        assert_eq!((files[0].0.exists(), files[1].0.exists()), (false, true));
    }

    #[test]
    fn an_import_without_a_new_token_leaves_env_alone() {
        let (_dir, env) = two_domains();
        let file = fs::metadata(&env).unwrap().ino();
        import_net(&env, "shared", |_| {}).unwrap();
        assert_eq!(fs::metadata(&env).unwrap().ino(), file, "it was replaced");
        fs::remove_file(&env).unwrap();
        import_net(&env, "", |store| assert!(store.remove("example.net"))).unwrap();
        assert!(!env.exists());
        assert_eq!(saved_as(&env, "example.net").get("DOMAIN"), "example.net");
    }

    #[test]
    fn an_import_that_cannot_be_saved_is_refused_before_the_first_write() {
        let large_store = format!(r#"{{"version":1,"x":[{}0]}}"#, "0,".repeat(200_000)); // too large once indented
        let large_env = format!("{TOKENS}#{}\n", "x".repeat(65_536 - TOKENS.len() - 2));
        for (tokens, store, mode, message) in [
            (TOKENS, large_store.as_str(), 0o600, "domains.json would exceed 1 MiB; nothing was saved"),
            (&large_env, TWO, 0o600, "nothing was imported — ENV with the new tokens: selected config exceeds 64 KiB"),
            (
                TOKENS,
                TWO,
                0o644,
                "nothing was imported — ENV: selected config must have mode 600 (chmod 600 on the selected file)",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let env = dir.path().join(".env");
            tree(dir.path(), &[(".env", tokens), ("domains.json", store)]);
            fs::set_permissions(&env, fs::Permissions::from_mode(mode)).unwrap();
            let problem = config_problem(import_net(&env, "new", |_| {}));
            assert_eq!(problem.message, message.replace("ENV", &env.display().to_string()));
            assert_eq!(fs::read_to_string(&env).unwrap(), tokens);
            assert_eq!(fs::read_to_string(dir.path().join("domains.json")).unwrap(), store);
        }
        // Another program removed domains.json while this one waited for the lock.
        let dir = tempfile::tempdir().unwrap();
        tree(dir.path(), &[(".env", TOKENS)]);
        let gone = format!("{} is gone; nothing was imported", dir.path().join("domains.json").display());
        assert_eq!(config_problem(import_net(&dir.path().join(".env"), "new", |_| {})).message, gone);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_setting_without_a_place_is_refused_before_anything_is_saved() {
        let (dir, env) = two_domains();
        let fixed = "DOMAIN cannot be changed: domains.json has the settings of each domain; nothing was saved";
        let none = "is required, because domains.json has the settings of each domain; nothing was saved";
        for (domain, key, value, message) in [
            ("example.com", "DRY_RUN", "1", "DRY_RUN is not saved in domains.json; nothing was saved"),
            ("example.com", "DOMAIN", "example.org", fixed),
            ("example.com", "DOMAIN", "", fixed),
            ("", "DOMAIN", "example.net", fixed),
            ("", "DEST_EMAIL", "a@example.net", none),
            ("example.net", "DEST_EMAIL", "a@example.net", "example.net is not in domains.json; nothing was saved"),
            // They would become the shared ones.
            ("example.net", "CLOUDFLARE_API_TOKEN", "x", "example.net is not in domains.json; nothing was saved"),
            ("example.net", "CF_SENDING_TOKEN", "x", "example.net is not in domains.json; nothing was saved"),
            ("example.net", "GDDY_PAT", "x", "example.net is not in domains.json; nothing was saved"),
        ] {
            let mut config = saved_as(&env, domain);
            // The token could be saved, but goes with the refused setting.
            let locked = config.lock().unwrap();
            let problem = config_problem(config.save(locked, &[("GDDY_PAT", "new"), (key, value)]));
            assert_eq!(problem.message, message, "{key} for {domain:?}");
            let checked = set_checked(|| Ok(saved_as(&env, domain)), None, key, value);
            assert_eq!(config_problem(checked).message, message, "{key} for {domain:?}");
            assert_eq!(fs::read_to_string(&env).unwrap(), TOKENS);
            assert_eq!(fs::read_to_string(dir.path().join("domains.json")).unwrap(), TWO);
        }
        // An error in domains.json is shown as it is.
        let broken = TWO.replace(r#""org@example.net""#, "7");
        let config = saved_as(&env, "example.org");
        fs::write(dir.path().join("domains.json"), broken).unwrap();
        let problem = config_problem(config.clone().set("NOTIFY_FROM", "alerts"));
        assert_eq!(problem.message, "domains.json: destination of example.org must be text");
        saved_as(&env, "example.com").set("NOTIFY_FROM", "alerts").unwrap(); // the other domain is usable
    }

    #[test]
    fn setup_adds_the_domain_that_it_is_for() {
        let (_dir, env) = two_domains();
        let prompts = crate::support::Scripted::new([]);
        let ctx = Context::new(&prompts);
        let problem = config_problem(saved_as(&env, "").hold(false));
        assert_eq!(problem.input, Some(Input::Domain));
        assert_eq!(config_problem(saved_as(&env, "").check_saveable()).input, Some(Input::Domain));
        let mut config = saved_as(&env, "Example.NET");
        config.check_saveable().unwrap();
        config.hold(false).unwrap();
        config.settle(&ctx, false).unwrap();
        config.answer(&ctx, "DEST_EMAIL", "net@example.net").unwrap();
        config.settle(&ctx, false).unwrap(); // which changes nothing now
        assert_eq!(saved_as(&env, "example.net").get("DEST_EMAIL"), "net@example.net");
        for domain in ["example.com", "example.org"] {
            assert!(!saved_as(&env, domain).get("CF_ZONE_ID").is_empty(), "{domain}");
        }
        assert_eq!(fs::read_to_string(&env).unwrap(), TOKENS);
    }

    #[test]
    fn a_save_goes_where_the_layout_is_when_the_lock_is_free() {
        let dir = tempfile::tempdir().unwrap();
        let env = dir.path().join(".env");
        let body = "DOMAIN=example.com\nDEST_EMAIL=old@example.net\n";
        tree(dir.path(), &[(".env", body)]);
        let mut config = Config::saved(env.clone()).unwrap();
        tree(dir.path(), &[("domains.json", TWO)]);
        config.set("DEST_EMAIL", "new@example.net").unwrap();
        assert_eq!(fs::read_to_string(&env).unwrap(), body);
        assert_eq!(saved_as(&env, "example.com").get("DEST_EMAIL"), "new@example.net");

        // The lock is on the directory of both files for the old path of a domain too.
        let old = dir.path().join("domains/example.org.env");
        let locked = Locked::open(&old).unwrap();
        assert_eq!(locked.get("DEST_EMAIL"), "org@example.net");
        assert!(lock_directory(&env, Duration::ZERO).is_err());
        drop(locked);
        // Without .env, the settings of a domain can still be read and saved.
        fs::remove_file(&env).unwrap();
        Config::saved(old.clone()).unwrap().set("NOTIFY_FROM", "alerts").unwrap();
        assert_eq!(Config::saved(old).unwrap().get("NOTIFY_FROM"), "alerts");
        assert!(!env.exists());
    }

    #[test]
    fn domains_json_hides_no_file_of_a_domain_it_does_not_have() {
        let dir = tempfile::tempdir().unwrap();
        let env = dir.path().join(".env");
        let own = |domain: &str| dir.path().join(format!("domains/{domain}.env"));
        let home = |domain: &str| home_path_in(&env, domain);
        let files =
            [(".env", "DOMAIN=example.com\n"), ("domains/example.org.env", ""), ("domains/example.net.env", "")];
        tree(dir.path(), &files);
        for (domain, path) in
            [("example.com", &env), ("example.org", &own("example.org")), ("new.example", &own("new.example"))]
        {
            assert_eq!(&home(domain), path, "without domains.json, {domain}");
        }
        assert!(saved_for(&env, "example.com"));

        tree(dir.path(), &[("domains.json", STORE)]);
        for (domain, path) in [
            ("example.net", &own("example.net")),
            ("example.org", &env), // domains.json has it
            ("Example.ORG", &env),
            ("new.example", &env),
            ("example.com", &env),
        ] {
            assert_eq!(&home(domain), path, "with domains.json, {domain}");
        }
        assert!(!saved_for(&env, "example.com"), "that DOMAIN is ignored");
    }
}
