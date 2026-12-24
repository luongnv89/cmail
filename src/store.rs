//! The settings of every domain, in one file without secrets: `domains.json` beside `.env`.
//!
//! The parsed JSON document stays the source of truth, so a save keeps what this version does not
//! know: other fields, the order of all of them, and records it cannot read. A problem in one record
//! leaves the other domains usable. Errors name a domain and a field but never a value, because a
//! token may have been pasted in the wrong place.

use crate::config::{
    accepted, address_list, domain_valid, field_valid, format_saved, local_valid, parse_saved, read_regular,
    replace_file, token_name_byte, value_of,
};
use crate::error::{config_error, die, hinted, Input, Problem, Result, Step};
use crate::forward::quoted;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// The largest file cmail reads or writes: 1 MiB.
const MAX_BYTES: usize = 1 << 20;

/// Each field that names a token, with the key of the shared token that the domain then does not use.
pub const TOKEN_FIELDS: [(&str, &str); 3] =
    [("token", "CLOUDFLARE_API_TOKEN"), ("sending_token", "CF_SENDING_TOKEN"), ("godaddy_token", "GDDY_PAT")];

/// The key in `.env` of the token `name` that a domain uses instead of the `shared` one.
pub(crate) fn named_key(shared: &str, name: &str) -> String {
    format!("{shared}__{}", name.to_ascii_uppercase())
}

/// Names for a token of `domain`, the first choice first.
fn names_for(domain: &str) -> impl Iterator<Item = String> {
    let base = domain.replace(['.', '-'], "_");
    std::iter::once(base.clone()).chain((2..).map(move |number| format!("{base}_{number}")))
}

/// Whether every byte of `name` can be in the name of a token, as `domains.json` has it.
pub fn token_name_valid(name: &str) -> bool {
    name.bytes().all(token_name_byte)
}

/// The tokens in the configuration file of one domain, to be matched with those in `.env`. It has no `Debug`, so
/// that no message can hold one.
pub struct FileTokens {
    /// Names are made from it. `default` for a file without a domain.
    domain: String,
    has_domain: bool,
    /// In the order of [`TOKEN_FIELDS`]; empty when the file has none.
    tokens: [String; 3],
}

impl FileTokens {
    /// Those among the assignments `saved` of the file for `domain`. Named tokens are not used in such a file.
    pub fn new(domain: &str, saved: &[(String, String)]) -> FileTokens {
        let tokens = TOKEN_FIELDS.map(|(_, shared)| value_of(saved, shared).to_string());
        FileTokens { domain: domain.to_ascii_lowercase(), has_domain: true, tokens }
    }

    /// The same for a file that is for no domain.
    pub fn without_domain(saved: &[(String, String)]) -> FileTokens {
        FileTokens { has_domain: false, ..FileTokens::new("default", saved) }
    }
}

/// Which token of one kind a domain uses once the tokens of its file are matched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenUse {
    /// None: neither the file nor `.env` has one.
    NotSet,
    /// The shared one, which is the same as the one in the file.
    SharedSame,
    /// The one in the file, which becomes the shared one because there was none.
    SharedSet,
    /// The shared one, although the file has none.
    SharedInherited,
    /// Its own one, under this name. It is `added` to `.env`, or there already.
    Named { name: String, added: bool },
}

impl TokenUse {
    /// The name for the record of the domain; `None` when it uses the shared token.
    pub fn name(&self) -> Option<&str> {
        match self {
            TokenUse::Named { name, .. } => Some(name),
            _ => None,
        }
    }

    /// The same for the user, without the token; `shared` is the key of the shared one.
    pub fn sentence(&self, shared: &str) -> String {
        let used = match self {
            TokenUse::NotSet => "not set".into(),
            TokenUse::SharedSame => "the shared token, the same as in the file".into(),
            TokenUse::SharedSet => "now the shared token, for every domain without one of its own".into(),
            TokenUse::SharedInherited => "the shared token, because the file has none".into(),
            TokenUse::Named { name, added: true } => format!("{}, added to .env", named_key(shared, name)),
            TokenUse::Named { name, added: false } => format!("{}, which .env has already", named_key(shared, name)),
        };
        format!("{shared}: {used}")
    }
}

/// What [`match_tokens`] found. It has no `Debug` either.
pub struct Matched {
    changes: Vec<(String, String)>,
    uses: Vec<[TokenUse; 3]>,
}

impl Matched {
    /// The tokens to save in `.env` by key, each new there or empty until now.
    pub fn changes(&self) -> &[(String, String)] {
        &self.changes
    }

    /// Which tokens the domain of each file uses then, in the order of the files and of [`TOKEN_FIELDS`].
    pub fn uses(&self) -> &[[TokenUse; 3]] {
        &self.uses
    }
}

/// Give the domain of each file the tokens it has there, each kind apart. The first one becomes the shared token if
/// `saved`, the assignments in `.env`, has none. One that differs from the shared token is saved under a name made
/// from the domain. A token that is saved is never replaced. A key that is `named` by a record but missing in
/// `.env` is not used either: the domain of that record would get the token too.
pub fn match_tokens(saved: &[(String, String)], named: &HashSet<String>, files: &[FileTokens]) -> Matched {
    let first = |kind: usize| files.iter().map(|file| file.tokens[kind].as_str()).find(|token| !token.is_empty());
    match_with(saved, saved.iter().cloned().collect(), named, files, std::array::from_fn(first), false)
}

/// [`match_tokens`] for all files of the old layout, where `saved` are the assignments in the default file, so
/// that each domain has the same tokens as before. A record cannot say that a domain has no token, so a kind has a
/// shared token only if every domain has one of that kind: the one in `saved`, else the one in the most files.
/// Files with the same token share its name too.
pub fn match_all_tokens(saved: &[(String, String)], files: &[FileTokens]) -> Matched {
    let mut now: HashMap<String, String> = saved.iter().cloned().collect();
    let shared = std::array::from_fn(|kind| {
        if files.iter().any(|file| file.has_domain && file.tokens[kind].is_empty()) {
            now.remove(TOKEN_FIELDS[kind].1);
            return None;
        }
        let uses = |token: &str| files.iter().filter(|file| file.tokens[kind] == token).count();
        let tokens = files.iter().map(|file| file.tokens[kind].as_str()).filter(|token| !token.is_empty());
        tokens.rev().max_by_key(|token| uses(token)) // the last maximum, so the first in the order of the files
    });
    match_with(saved, now, &HashSet::new(), files, shared, true)
}

/// The tokens `now` are the ones in `saved` that can be used. When there is no shared one of a kind, the one in
/// `new_shared` becomes it. With `one_name`, files with the same token use it under one name.
fn match_with(
    saved: &[(String, String)],
    mut now: HashMap<String, String>,
    named: &HashSet<String>,
    files: &[FileTokens],
    new_shared: [Option<&str>; 3],
    one_name: bool,
) -> Matched {
    let mut changes = Vec::new();
    let mut save = |now: &mut HashMap<String, String>, key: String, token: &str| {
        now.insert(key.clone(), token.to_string());
        changes.push((key, token.to_string()));
    };
    let mut uses: Vec<[TokenUse; 3]> = Vec::new();
    for (index, file) in files.iter().enumerate() {
        let used = std::array::from_fn(|kind| {
            let (shared, token) = (TOKEN_FIELDS[kind].1, file.tokens[kind].as_str());
            if token.is_empty() {
                return TokenUse::NotSet;
            }
            match now.get(shared).map_or("", String::as_str) {
                "" if new_shared[kind] == Some(token) => {
                    save(&mut now, shared.to_string(), token);
                    return TokenUse::SharedSet;
                }
                same if same == token => return TokenUse::SharedSame,
                _ => {}
            }
            let same = files[..index].iter().position(|other| other.tokens[kind] == token);
            if let Some(before) = same.filter(|_| one_name) {
                return uses[before][kind].clone();
            }
            let usable = |name: &String| {
                let key = named_key(shared, name);
                now.get(&key).map_or(!named.contains(&key), |there| there == token)
            };
            let name = names_for(&file.domain).find(usable).expect("there are more numbers than names");
            let key = named_key(shared, &name);
            let added = !saved.iter().any(|(there, _)| *there == key);
            if !now.contains_key(&key) {
                save(&mut now, key, token);
            }
            TokenUse::Named { name, added }
        });
        uses.push(used);
    }
    // Only now, because a later file may have set the shared token.
    for used in uses.iter_mut().flat_map(|uses| uses.iter_mut().zip(TOKEN_FIELDS)) {
        let (used, (_, shared)) = used;
        if *used == TokenUse::NotSet && now.get(shared).is_some_and(|token| !token.is_empty()) {
            *used = TokenUse::SharedInherited;
        }
    }
    Matched { changes, uses }
}

/// The settings of one domain. `None` is a field the file does not have; an empty value is kept as it
/// is and means the same, as in `.env`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Record {
    pub destination: Option<String>,
    pub addresses: Option<Vec<String>>,
    pub notify_from: Option<String>,
    /// Each full address with its inboxes, in saved order.
    pub saved_inboxes: Option<Vec<(String, Vec<String>)>>,
    pub registrar: Option<String>,
    pub godaddy_env: Option<String>,
    pub zone_id: Option<String>,
    pub account_id: Option<String>,
    /// The names of the tokens in `.env` to use instead of the shared ones, never the tokens.
    pub token: Option<String>,
    pub sending_token: Option<String>,
    pub godaddy_token: Option<String>,
}

/// The content of `domains.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct Store {
    root: Map<String, Value>,
}

impl Default for Store {
    fn default() -> Store {
        Store::new()
    }
}

impl Store {
    /// A store without domains.
    pub fn new() -> Store {
        Store { root: Map::from_iter([("version".to_string(), Value::from(1))]) }
    }

    /// Check the file is private, then parse it.
    pub fn read(path: &Path) -> Result<Store> {
        let Some((bytes, mode)) = read_regular(path, MAX_BYTES as u64 + 1) else {
            let problem = Problem::new("domains.json must be a readable user-owned regular file, not a symlink");
            return config_error(problem.hint(format!("check {}", path.display())));
        };
        if mode != 0o600 {
            let problem = Problem::new("domains.json must have mode 600").next("; ", "run chmod 600 on it");
            return config_error(problem.hint(format!("chmod 600 {}", quoted(&path.display().to_string()))));
        }
        Store::parse(&bytes)
    }

    /// Only problems with the whole file fail here; [`Store::record`] and [`Store::default_domain`]
    /// report the others.
    pub fn parse(bytes: &[u8]) -> Result<Store> {
        if bytes.len() > MAX_BYTES {
            return config_error("domains.json exceeds 1 MiB");
        }
        let root = match serde_json::from_slice(bytes) {
            Ok(Value::Object(root)) => root,
            Ok(_) => return config_error("domains.json must hold one JSON object"),
            // The error's own text may quote the file.
            Err(error) => {
                let (line, column) = (error.line(), error.column());
                return config_error(format!("domains.json: line {line}, column {column}: invalid JSON"));
            }
        };
        if root.get("version").and_then(Value::as_u64) != Some(1) {
            return config_error(
                Problem::new("domains.json has no \"version\" this cmail supports")
                    .next("; ", "update cmail, or correct the version"),
            );
        }
        if let Some(line) = repeated_key(bytes) {
            return config_error(
                Problem::new(format!("domains.json: line {line}: a name is used twice in one object"))
                    .next("; ", "keep only one of them"),
            );
        }
        let mut store = Store { root };
        match store.root.get_mut("domains") {
            None => {}
            Some(Value::Object(domains)) => {
                let mut lowercase = Map::new();
                for (key, record) in std::mem::take(domains) {
                    let domain = key.to_ascii_lowercase();
                    if lowercase.contains_key(&domain) {
                        return config_error(
                            Problem::new(format!("domains.json has {domain:?} twice, in different case"))
                                .next("; ", "keep only one of them"),
                        );
                    }
                    lowercase.insert(domain, record);
                }
                *domains = lowercase;
            }
            Some(_) => return config_error("domains.json: \"domains\" must be an object"),
        }
        Ok(store)
    }

    /// The content of the file, unless it is one that [`Store::read`] would refuse.
    pub fn body(&self) -> Result<Vec<u8>> {
        let mut body = serde_json::to_vec_pretty(&self.root).expect("JSON values with text keys");
        body.push(b'\n');
        if body.len() > MAX_BYTES {
            return config_error("domains.json would exceed 1 MiB; nothing was saved");
        }
        Ok(body)
    }

    /// Replace the file at `path`. The caller must hold the lock on its directory from reading the
    /// file to the end of this: taking it here again would wait for the caller's own lock.
    pub fn write(&self, path: &Path) -> Result<()> {
        if replace_file(path, &self.body()?).is_err() {
            return die(Problem::new("could not save domains.json")
                .next(" — ", "check file/directory permissions and disk space"));
        }
        Ok(())
    }

    /// Every configured domain in lowercase, in file order, with those [`Store::record`] refuses.
    pub fn domains(&self) -> impl Iterator<Item = &str> {
        self.records().into_iter().flat_map(|records| records.keys().map(String::as_str))
    }

    /// Whether `domain` is configured, in any case, even with a record that [`Store::record`] refuses.
    pub fn has(&self, domain: &str) -> bool {
        self.domains().any(|configured| configured.eq_ignore_ascii_case(domain))
    }

    /// The settings of `domain`; `None` when it is not configured.
    pub fn record(&self, domain: &str) -> Result<Option<Record>> {
        let domain = domain.to_ascii_lowercase();
        let Some(value) = self.records().and_then(|records| records.get(&domain)) else { return Ok(None) };
        check_domain(&domain)?;
        let record = Record::from_json(&domain, value)?;
        record.check(&domain)?;
        Ok(Some(record))
    }

    /// Add `domain`, or change its settings and keep its unknown fields. If this fails, nothing changed.
    pub fn put(&mut self, domain: &str, record: &Record) -> Result<()> {
        let domain = domain.to_ascii_lowercase();
        check_domain(&domain)?;
        // Before the conversion to JSON, where an address saved twice would replace the first one.
        record.check(&domain)?;
        let mut domains = self.records().cloned().unwrap_or_default();
        let Value::Object(fields) = domains.entry(domain.as_str()).or_insert_with(|| Map::new().into()) else {
            return not_an_object(&domain);
        };
        for (name, value) in record.to_json() {
            match value {
                Some(value) => fields.insert(name.to_string(), value),
                None => fields.shift_remove(name), // remove would move the last field here
            };
        }
        self.root.insert("domains".to_string(), domains.into());
        Ok(())
    }

    /// Add `domain` with the settings in `record`; without any, it uses the shared tokens. When the file names no
    /// default domain, the one that commands use until now becomes it, or `domain` if it is the first: with two
    /// domains and no default, commands would stop to ask which one. Returns the default domain that this wrote, if
    /// any.
    pub fn add(&mut self, domain: &str, record: &Record) -> Result<Option<String>> {
        let used = match self.default_domain() {
            Ok(None) => self.implied_domain().unwrap_or(None).or((self.domains().count() == 0).then(|| domain.into())),
            _ => None,
        };
        self.put(domain, record)?;
        match used.filter(|used| domain_valid(used)) {
            Some(used) => self.set_default(&used).map(Some),
            None => Ok(None),
        }
    }

    /// Delete the record of `domain`, even one that [`Store::record`] refuses; false when there is none. The
    /// default domain is none afterwards if it was this one.
    pub fn remove(&mut self, domain: &str) -> bool {
        let is_default = matches!(self.default_domain(), Ok(Some(default)) if default.eq_ignore_ascii_case(domain));
        let Some(Value::Object(domains)) = self.root.get_mut("domains") else { return false };
        // Not remove, which would move the last domain here.
        let removed = domains.shift_remove(&domain.to_ascii_lowercase()).is_some();
        if removed && is_default {
            self.root.shift_remove("default");
        }
        removed
    }

    /// Make a configured domain the one to use when none is given, whatever the file names now. Returns it in
    /// lowercase.
    pub fn set_default(&mut self, domain: &str) -> Result<String> {
        let domain = domain.to_ascii_lowercase();
        if !self.has(&domain) {
            return config_error(format!("{domain} is not in domains.json"));
        }
        self.root.insert("default".to_string(), domain.as_str().into());
        Ok(domain)
    }

    /// Each field of `domain` that names a token, with that name, also in a record that [`Store::record`]
    /// refuses. A name that is not valid is left out: it can be a token pasted in the wrong place.
    pub fn token_names(&self, domain: &str) -> Vec<(&'static str, &str)> {
        let record = self.records().and_then(|records| records.get(&domain.to_ascii_lowercase()));
        let name = |field| record?.get(field)?.as_str().filter(|name| !name.is_empty() && token_name_valid(name));
        TOKEN_FIELDS.iter().filter_map(|(field, _)| Some((*field, name(field)?))).collect()
    }

    /// The keys in `.env` of the tokens that [`Store::token_names`] has for `domain`.
    fn token_keys(&self, domain: &str) -> Vec<String> {
        let shared = |field| TOKEN_FIELDS.iter().find(|(name, _)| *name == field).map_or("", |(_, shared)| shared);
        self.token_names(domain).into_iter().map(|(field, name)| named_key(shared(field), name)).collect()
    }

    /// The key in `.env` of the token that `domain` uses instead of the `shared` one; `None` when it uses that.
    pub fn token_key(&self, domain: &str, shared: &str) -> Option<String> {
        let (field, _) = TOKEN_FIELDS.iter().find(|(_, key)| *key == shared)?;
        let (_, name) = self.token_names(domain).into_iter().find(|(named, _)| named == field)?;
        Some(named_key(shared, name))
    }

    /// The domains that use the token with this `key` in `.env`, where `shared` is the key without a name.
    pub fn users_of(&self, shared: &str, key: &str) -> Vec<String> {
        let used = |domain: &&str| self.token_key(domain, shared).as_deref().unwrap_or(shared) == key;
        self.domains().filter(used).map(str::to_string).collect()
    }

    /// A name for a token of `domain` that neither a record nor `saved`, the assignments in `.env`, has yet.
    pub(crate) fn free_token_name(&self, saved: &[(String, String)], shared: &str, domain: &str) -> String {
        let named = self.all_token_keys();
        let taken = |key: String| named.contains(&key) || saved.iter().any(|(there, _)| *there == key);
        names_for(domain).find(|name| !taken(named_key(shared, name))).expect("there are more numbers than names")
    }

    /// The keys in `.env` of the named tokens that any domain uses, whether they are there or not.
    pub fn all_token_keys(&self) -> HashSet<String> {
        self.domains().flat_map(|domain| self.token_keys(domain)).collect()
    }

    /// The keys in `.env` of the named tokens that `domain` uses and no other domain does.
    pub fn tokens_only_for(&self, domain: &str) -> Vec<String> {
        let others = self.domains().filter(|other| !other.eq_ignore_ascii_case(domain));
        let others: HashSet<String> = others.flat_map(|other| self.token_keys(other)).collect();
        self.token_keys(domain).into_iter().filter(|key| !others.contains(key)).collect()
    }

    /// The domain to use when none is given, in lowercase, if the file names one.
    pub fn default_domain(&self) -> Result<Option<String>> {
        let domain = match self.root.get("default") {
            None => return Ok(None),
            Some(Value::String(domain)) if domain.is_empty() => return Ok(None),
            Some(Value::String(domain)) => domain.to_ascii_lowercase(),
            Some(_) => return config_error("domains.json: \"default\" must be text"),
        };
        if !self.has(&domain) {
            return config_error(
                Problem::new("domains.json: \"default\" is not one of its domains")
                    .next("; ", "to correct it, ")
                    .step(Step::DefaultDomain),
            );
        }
        Ok(Some(domain))
    }

    /// The domain to use when none is given: the default one, else the only one. `None` when the file has no
    /// domain; an error that lists them when it has several and no default.
    pub fn implied_domain(&self) -> Result<Option<String>> {
        if let Some(domain) = self.default_domain()? {
            return Ok(Some(domain));
        }
        let domains: Vec<&str> = self.domains().collect();
        if domains.len() < 2 {
            return Ok(domains.first().map(|domain| domain.to_string()));
        }
        let names = shown(&domains);
        let message = format!("is required, because domains.json has several domains and no default ({names})");
        config_error(Problem::with(Input::Domain, message).next("; ", "to do without it, ").step(Step::DefaultDomain))
    }

    /// The fields of `domain` that this version does not use, for a warning. A save keeps them, because another version
    /// may. A name that no version would use is not shown: it can be anything that was pasted in the wrong place.
    pub fn unknown_fields(&self, domain: &str) -> Vec<&str> {
        let record = self.records().and_then(|records| records.get(&domain.to_ascii_lowercase()));
        let known = Record::default().to_json().map(|(name, _)| name);
        let like_a_field = |name: &str| name.len() <= 24 && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
        let names = record.and_then(Value::as_object).into_iter().flat_map(Map::keys).map(String::as_str);
        let unknown = names.filter(|name| !known.contains(name));
        unknown.map(|name| if like_a_field(name) { name } else { "a field" }).collect()
    }

    fn records(&self) -> Option<&Map<String, Value>> {
        self.root.get("domains").and_then(Value::as_object)
    }
}

/// The names of these domains for a message. One that is not a domain name can hold anything, so it is quoted.
pub fn shown(domains: &[impl AsRef<str>]) -> String {
    let shown = |domain: &str| if domain_valid(domain) { domain.to_string() } else { format!("{domain:?}") };
    domains.iter().map(|domain| shown(domain.as_ref())).collect::<Vec<_>>().join(", ")
}

impl Record {
    /// The settings in the assignments `saved` of a single file, with the tokens that `uses` names. An empty value
    /// is kept only where a missing one would get a default.
    pub fn from_file(saved: &[(String, String)], uses: &[TokenUse; 3]) -> Record {
        let [token, sending_token, godaddy_token] = uses.each_ref().map(|used| used.name().map(str::to_string));
        let mut record = Record { token, sending_token, godaddy_token, ..Record::default() };
        for (key, value) in saved {
            if !value.is_empty() || matches!(key.as_str(), "ADDRESSES" | "GDDY_ENV") {
                record.set(key, value); // which has no place for DOMAIN, DRY_RUN and the tokens
            }
        }
        record
    }

    /// The settings under the names they have in a single file, without those the record does not have.
    pub fn settings(&self) -> impl Iterator<Item = (&'static str, String)> {
        [
            ("DEST_EMAIL", self.destination.clone()),
            ("ADDRESSES", self.addresses.as_ref().map(|list| list.join(","))),
            ("NOTIFY_FROM", self.notify_from.clone()),
            ("SAVED_INBOXES", self.saved_inboxes.as_ref().map(|entries| format_saved(entries))),
            ("REGISTRAR", self.registrar.clone()),
            ("GDDY_ENV", self.godaddy_env.clone()),
            ("CF_ZONE_ID", self.zone_id.clone()),
            ("CF_ACCOUNT_ID", self.account_id.clone()),
        ]
        .into_iter()
        .filter_map(|(key, value)| Some((key, value?)))
    }

    /// Change the setting that has the name `key` in a single file, to a value that is valid for it.
    /// False when a record has no such setting.
    pub fn set(&mut self, key: &str, value: &str) -> bool {
        let text = Some(value.to_string());
        match key {
            "DEST_EMAIL" => self.destination = text,
            "ADDRESSES" => self.addresses = Some(address_list(value)),
            "NOTIFY_FROM" => self.notify_from = text,
            "SAVED_INBOXES" => self.saved_inboxes = parse_saved(value),
            "REGISTRAR" => self.registrar = text,
            "GDDY_ENV" => self.godaddy_env = text,
            "CF_ZONE_ID" => self.zone_id = text,
            "CF_ACCOUNT_ID" => self.account_id = text,
            _ => return false,
        }
        true
    }

    /// Use the token `name` instead of the `shared` one.
    pub(crate) fn use_token(&mut self, shared: &str, name: &str) {
        let field = match shared {
            "CLOUDFLARE_API_TOKEN" => &mut self.token,
            "CF_SENDING_TOKEN" => &mut self.sending_token,
            "GDDY_PAT" => &mut self.godaddy_token,
            _ => unreachable!("not a shared token"),
        };
        *field = Some(name.to_string());
    }

    /// The key of each shared token that the domain does not use, with the key in `.env` of the one it
    /// uses instead.
    pub fn named_tokens(&self) -> impl Iterator<Item = (&'static str, String)> + '_ {
        let names = [&self.token, &self.sending_token, &self.godaddy_token];
        TOKEN_FIELDS.iter().zip(names).filter_map(|((_, shared), name)| {
            let name = name.as_deref().filter(|name| !name.is_empty())?;
            Some((*shared, named_key(shared, name)))
        })
    }

    /// Check the type of each field; [`Record::check`] checks the values.
    fn from_json(domain: &str, value: &Value) -> Result<Record> {
        let Value::Object(fields) = value else { return not_an_object(domain) };
        let text = |name| read_field(domain, fields, name, "must be text", |v| v.as_str().map(str::to_string));
        Ok(Record {
            destination: text("destination")?,
            addresses: read_field(domain, fields, "addresses", "must be a list of text", text_list)?,
            notify_from: text("notify_from")?,
            saved_inboxes: read_field(
                domain,
                fields,
                "saved_inboxes",
                "must be an object with a list of inboxes for each address",
                |value| value.as_object()?.iter().map(|(a, inboxes)| Some((a.clone(), text_list(inboxes)?))).collect(),
            )?,
            registrar: text("registrar")?,
            godaddy_env: text("godaddy_env")?,
            zone_id: text("zone_id")?,
            account_id: text("account_id")?,
            token: text("token")?,
            sending_token: text("sending_token")?,
            godaddy_token: text("godaddy_token")?,
        })
    }

    /// Every field with its value in the file, in the order of a new record.
    fn to_json(&self) -> [(&'static str, Option<Value>); 11] {
        let text = |value: &Option<String>| value.clone().map(Value::from);
        let saved = |entries: &Vec<(String, Vec<String>)>| {
            entries.iter().map(|(address, inboxes)| (address.clone(), Value::from(inboxes.clone()))).collect()
        };
        [
            ("destination", text(&self.destination)),
            ("addresses", self.addresses.clone().map(Value::from)),
            ("notify_from", text(&self.notify_from)),
            ("saved_inboxes", self.saved_inboxes.as_ref().map(saved).map(Value::Object)),
            ("registrar", text(&self.registrar)),
            ("godaddy_env", text(&self.godaddy_env)),
            ("zone_id", text(&self.zone_id)),
            ("account_id", text(&self.account_id)),
            ("token", text(&self.token)),
            ("sending_token", text(&self.sending_token)),
            ("godaddy_token", text(&self.godaddy_token)),
        ]
    }

    /// Accept what `.env` accepts in the same settings, empty ones included.
    fn check(&self, domain: &str) -> Result<()> {
        let text = |key, value: &Option<String>| value.as_ref().is_none_or(|v| v.is_empty() || field_valid(key, v));
        let name = |value: &Option<String>| value.as_ref().is_none_or(|v| token_name_valid(v));
        let checks = [
            ("destination", text("DEST_EMAIL", &self.destination)),
            ("addresses", self.addresses.as_ref().is_none_or(|list| addresses_valid(list))),
            ("notify_from", text("NOTIFY_FROM", &self.notify_from)),
            ("saved_inboxes", self.saved_inboxes.as_ref().is_none_or(|entries| saved_valid(entries))),
            ("registrar", text("REGISTRAR", &self.registrar)),
            ("godaddy_env", text("GDDY_ENV", &self.godaddy_env)),
            ("zone_id", text("CF_ZONE_ID", &self.zone_id)),
            ("account_id", text("CF_ACCOUNT_ID", &self.account_id)),
            ("token", name(&self.token)),
            ("sending_token", name(&self.sending_token)),
            ("godaddy_token", name(&self.godaddy_token)),
        ];
        match checks.into_iter().find(|(_, valid)| !valid) {
            Some((field, _)) => bad_field(domain, field, "has an invalid value").map_err(|error| match takes(field) {
                Some(accepted) => hinted(error, format!("{field} takes {accepted}")),
                None => error,
            }),
            None => Ok(()),
        }
    }
}

/// What a field takes, for a hint: the same as in `.env`, except for lists and the names of tokens.
fn takes(field: &str) -> Option<&'static str> {
    match field {
        "destination" => accepted("DEST_EMAIL"),
        "addresses" => Some(r#"a list of local parts, such as ["hello", "contact"], each once and without @DOMAIN"#),
        "notify_from" => accepted("NOTIFY_FROM"),
        "registrar" => accepted("REGISTRAR"),
        "godaddy_env" => accepted("GDDY_ENV"),
        "zone_id" | "account_id" => accepted("CF_ZONE_ID"),
        "token" | "sending_token" | "godaddy_token" => {
            Some("the name of a token in .env, in lowercase letters, digits and _, never the token itself")
        }
        _ => None,
    }
}

/// The value of one field if the record has it; `expected` says what is wrong when `read` refuses it.
fn read_field<T>(
    domain: &str,
    fields: &Map<String, Value>,
    name: &str,
    expected: &str,
    read: impl Fn(&Value) -> Option<T>,
) -> Result<Option<T>> {
    match fields.get(name).map(read) {
        None => Ok(None),
        Some(Some(value)) => Ok(Some(value)),
        Some(None) => bad_field(domain, name, expected),
    }
}

fn text_list(value: &Value) -> Option<Vec<String>> {
    value.as_array()?.iter().map(|item| item.as_str().map(str::to_string)).collect()
}

// Each item is checked before the list is joined as in .env, so none can hold a separator.
fn addresses_valid(list: &[String]) -> bool {
    list.is_empty() || (list.iter().all(|item| local_valid(item)) && field_valid("ADDRESSES", &list.join(",")))
}

fn saved_valid(entries: &[(String, Vec<String>)]) -> bool {
    let email = |value: &String| field_valid("DEST_EMAIL", value);
    let each = entries.iter().all(|(address, inboxes)| email(address) && inboxes.iter().all(email));
    entries.is_empty() || (each && field_valid("SAVED_INBOXES", &format_saved(entries)))
}

fn check_domain(domain: &str) -> Result<()> {
    if !domain_valid(domain) {
        return config_error(format!("domains.json: {domain:?} is not a domain name"));
    }
    Ok(())
}

fn not_an_object<T>(domain: &str) -> Result<T> {
    config_error(format!("domains.json: {domain} must be an object"))
}

fn bad_field<T>(domain: &str, field: &str, problem: &str) -> Result<T> {
    config_error(format!("domains.json: {field} of {domain} {problem}"))
}

/// The line of the first name used twice in one object, in text that is valid JSON. `serde_json` keeps
/// only the last value, so a save would delete the others.
fn repeated_key(json: &[u8]) -> Option<usize> {
    let mut objects: Vec<HashSet<String>> = Vec::new();
    let (mut line, mut at) = (1, 0);
    while at < json.len() {
        match json[at] {
            b'\n' => line += 1,
            b'{' => objects.push(HashSet::new()),
            b'}' => drop(objects.pop()),
            b'"' => {
                let start = at;
                at += 1;
                while json[at] != b'"' {
                    at += if json[at] == b'\\' { 2 } else { 1 };
                }
                let is_key = json[at + 1..].iter().find(|b| !b.is_ascii_whitespace()) == Some(&b':');
                if let Some(keys) = objects.last_mut().filter(|_| is_key) {
                    // Decoded, because one name can be escaped in several ways.
                    if serde_json::from_slice(&json[start..=at]).is_ok_and(|key| !keys.insert(key)) {
                        return Some(line);
                    }
                }
            }
            _ => {}
        }
        at += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::path::PathBuf;

    /// Stands for a token pasted in the wrong place: no message may contain it.
    const MARKER: &str = "Pasted-Secret";

    const FULL: &str = r#"{
  "version": 1,
  "default": "example.com",
  "domains": {
    "example.com": {
      "destination": "me@example.net",
      "addresses": [
        "hello",
        "contact"
      ],
      "notify_from": "alerts",
      "saved_inboxes": {
        "hello@example.com": [
          "me@example.net",
          "you@example.org"
        ],
        "contact@example.com": [
          "me@example.net"
        ]
      },
      "registrar": "godaddy",
      "godaddy_env": "ote",
      "zone_id": "0123456789abcdef0123456789abcdef",
      "account_id": "fedcba9876543210fedcba9876543210",
      "token": "client",
      "sending_token": "client_2",
      "godaddy_token": "3"
    }
  }
}
"#;

    fn texts(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    fn full_record() -> Record {
        Record {
            destination: Some("me@example.net".into()),
            addresses: Some(texts(&["hello", "contact"])),
            notify_from: Some("alerts".into()),
            saved_inboxes: Some(vec![
                ("hello@example.com".into(), texts(&["me@example.net", "you@example.org"])),
                ("contact@example.com".into(), texts(&["me@example.net"])),
            ]),
            registrar: Some("godaddy".into()),
            godaddy_env: Some("ote".into()),
            zone_id: Some("0123456789abcdef0123456789abcdef".into()),
            account_id: Some("fedcba9876543210fedcba9876543210".into()),
            token: Some("client".into()),
            sending_token: Some("client_2".into()),
            godaddy_token: Some("3".into()),
        }
    }

    fn parse(text: &str) -> Store {
        Store::parse(text.as_bytes()).unwrap()
    }

    fn file(dir: &Path, text: &str, mode: u32) -> PathBuf {
        let path = dir.join("domains.json");
        fs::write(&path, text).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    /// What `store` writes.
    fn written(store: &Store) -> String {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("domains.json");
        store.write(&path).unwrap();
        fs::read_to_string(path).unwrap()
    }

    /// The message of a configuration error, which never holds the marker.
    fn refused<T: std::fmt::Debug>(result: Result<T>) -> String {
        let error = result.unwrap_err();
        let shown = format!("{error:?}").to_ascii_lowercase();
        assert!(!shown.contains(&MARKER.to_ascii_lowercase()), "{shown}");
        assert_eq!(error.code(), 3, "{error:?}");
        error.problem().unwrap().message.clone()
    }

    #[test]
    fn a_record_has_its_settings_under_the_names_of_a_single_file() {
        let full = full_record();
        let settings: Vec<_> = full.settings().collect();
        let mut copy = Record::default();
        assert_eq!(copy.settings().count(), 0);
        for (key, value) in &settings {
            assert!(field_valid(key, value) && copy.set(key, value), "{key}");
        }
        let names = (full.token.clone(), full.sending_token.clone(), full.godaddy_token.clone());
        assert_eq!(Record { token: names.0, sending_token: names.1, godaddy_token: names.2, ..copy }, full);
        assert!(settings.contains(&(
            "SAVED_INBOXES",
            "hello@example.com:me@example.net,you@example.org contact@example.com:me@example.net".into()
        )));
        let tokens = [
            ("CLOUDFLARE_API_TOKEN", "CLOUDFLARE_API_TOKEN__CLIENT".to_string()),
            ("CF_SENDING_TOKEN", "CF_SENDING_TOKEN__CLIENT_2".to_string()),
            ("GDDY_PAT", "GDDY_PAT__3".to_string()),
        ];
        assert_eq!(full.named_tokens().collect::<Vec<_>>(), tokens);
        for key in ["DOMAIN", "DRY_RUN", "CLOUDFLARE_API_TOKEN", "GDDY_PAT__CLIENT"] {
            assert!(!Record::default().set(key, "x"), "{key}");
        }
    }

    #[test]
    fn a_record_round_trips_with_every_field() {
        let dir = tempfile::tempdir().unwrap();
        let path = file(dir.path(), FULL, 0o600);
        let store = Store::read(&path).unwrap();
        assert_eq!(store.record("example.com").unwrap(), Some(full_record()));
        assert_eq!(store.record("example.org").unwrap(), None);

        let mut new = Store::new();
        new.put("example.com", &full_record()).unwrap();
        new.write(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), FULL.replace("  \"default\": \"example.com\",\n", ""));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o7777, 0o600);
        assert_eq!(Store::read(&path).unwrap().record("example.com").unwrap(), Some(full_record()));
    }

    #[test]
    fn empty_fields_are_accepted_and_kept_apart_from_missing_ones() {
        let mut store = parse(
            r#"{"version": 1, "domains": {"example.com":
                {"destination": "", "addresses": [], "saved_inboxes": {}, "registrar": "", "token": ""}}}"#,
        );
        let record = store.record("example.com").unwrap().unwrap();
        let empty = Record {
            destination: Some(String::new()),
            addresses: Some(Vec::new()),
            saved_inboxes: Some(Vec::new()),
            registrar: Some(String::new()),
            token: Some(String::new()),
            ..Record::default()
        };
        assert_eq!(record, empty);
        let before = written(&store);
        store.put("example.com", &record).unwrap();
        assert_eq!(written(&store), before);
    }

    #[test]
    fn changing_one_domain_keeps_unknown_fields_the_order_and_other_records() {
        let before = r#"{
  "note": "<b>\"été\"</b> \\ 日本",
  "domains": {
    "broken.example": {
      "token": 7,
      "zone_id": "short"
    },
    "example.com": {
      "color": {
        "z": 1,
        "a": [
          null,
          {
            "deep": true
          }
        ]
      },
      "zone_id": "0123456789abcdef0123456789abcdef",
      "notify_from": "alerts",
      "destination": "me@example.net",
      "label": "last"
    },
    "text.example": "not a record"
  },
  "version": 1
}
"#;
        let mut store = parse(before);
        let mut record = store.record("example.com").unwrap().unwrap();
        record.destination = Some("you@example.org".into());
        record.zone_id = None;
        store.put("example.com", &record).unwrap();
        let after = before
            .replace("      \"zone_id\": \"0123456789abcdef0123456789abcdef\",\n", "")
            .replace("me@example.net", "you@example.org");
        assert_eq!(written(&store), after);
    }

    #[test]
    fn a_domain_is_lowercase_whatever_its_case_in_the_file() {
        let mut store = parse(
            r#"{"version": 1, "domains": {"b.example": {}, "Example.COM": {"notify_from": "alerts"}, "a.example": {}}}"#,
        );
        assert_eq!(store.domains().collect::<Vec<_>>(), ["b.example", "example.com", "a.example"]);
        let record = store.record("EXAMPLE.com").unwrap().unwrap();
        assert_eq!(record.notify_from.as_deref(), Some("alerts"));
        store.put("Example.Com", &record).unwrap();
        store.put("New.Example", &record).unwrap();
        assert_eq!(store.domains().collect::<Vec<_>>(), ["b.example", "example.com", "a.example", "new.example"]);
    }

    #[test]
    fn two_spellings_of_one_domain_are_refused() {
        let text = r#"{"version": 1, "domains": {"example.com": {}, "Example.com": {}}}"#;
        assert_eq!(refused(Store::parse(text.as_bytes())), "domains.json has \"example.com\" twice, in different case");
    }

    #[test]
    fn a_name_used_twice_in_one_object_is_refused_with_its_line() {
        for (line, text) in [
            // The same name with one letter escaped.
            (4, "{\"version\": 1, \"domains\": {\n\"example.com\": {},\n\"a.example\": {},\n\"\\u0065xample.com\": {}}}"),
            (3, "{\"version\": 1, \"domains\": {\"example.com\": {\n\"token\": \"a\",\n\"token\": \"b\"}}}"),
            (2, "{\"version\": 1, \"other\": [{\"a\": \"\\\\\", \"b\": {\"a\": 1},\n\"a\": 2}]}"),
        ] {
            assert_eq!(
                refused(Store::parse(text.as_bytes())),
                format!("domains.json: line {line}: a name is used twice in one object")
            );
        }
        // Not the same object, or not a name.
        parse(r#"{"version": 1, "x": [{"a": "a"}, {"a": "a:\"a\":"}, "a", "a"], "a": {"a": {"a": "x"}}}"#);
    }

    #[test]
    fn a_bad_record_names_its_domain_and_field_and_leaves_the_others_usable() {
        const TEXT: &str = "must be text";
        const LIST: &str = "must be a list of text";
        const SAVED: &str = "must be an object with a list of inboxes for each address";
        const INVALID: &str = "has an invalid value";
        for (field, value, problem) in [
            ("destination", r#""Pasted-Secret""#, INVALID),
            ("destination", "null", TEXT),
            ("addresses", r#""Pasted-Secret""#, LIST),
            ("addresses", r#"["hello", 7, "Pasted-Secret"]"#, LIST),
            ("addresses", r#"["Pasted-Secret@example.com"]"#, INVALID),
            ("addresses", r#"["a,b"]"#, INVALID),
            ("addresses", r#"[" hello"]"#, INVALID),
            ("addresses", r#"[""]"#, INVALID),
            ("addresses", r#"["Pasted-Secret", "Pasted-Secret"]"#, INVALID),
            ("notify_from", r#""Pasted-Secret@""#, INVALID),
            ("notify_from", r#"["Pasted-Secret"]"#, TEXT),
            ("saved_inboxes", r#"["Pasted-Secret"]"#, SAVED),
            ("saved_inboxes", r#"{"a@example.com": "Pasted-Secret"}"#, SAVED),
            ("saved_inboxes", r#"{"Pasted-Secret": ["me@example.net"]}"#, INVALID),
            ("saved_inboxes", r#"{"a@example.com": []}"#, INVALID),
            ("saved_inboxes", r#"{"a@example.com": ["me@example.net,you@example.net"]}"#, INVALID),
            ("saved_inboxes", r#"{"a@example.com": ["me@example.net", "ME@example.net"]}"#, INVALID),
            ("saved_inboxes", r#"{"a@example.com": ["me@example.net"], "A@example.com": ["me@example.net"]}"#, INVALID),
            ("registrar", r#""Pasted-Secret""#, INVALID),
            ("godaddy_env", r#""Pasted-Secret""#, INVALID),
            ("zone_id", r#""Pasted-Secret""#, INVALID),
            ("zone_id", "7", TEXT),
            ("account_id", r#""Pasted-Secret""#, INVALID),
            ("token", r#""Pasted-Secret""#, INVALID),
            ("token", r#"{"Pasted-Secret": 1}"#, TEXT),
            ("sending_token", r#""Pasted-Secret""#, INVALID),
            ("godaddy_token", r#""Pasted-Secret""#, INVALID),
        ] {
            let store = parse(&format!(
                r#"{{"version": 1, "domains": {{"bad.example": {{"{field}": {value}}}, "good.example": {{"token": "x_1"}}}}}}"#
            ));
            let expected = format!("domains.json: {field} of bad.example {problem}");
            assert_eq!(refused(store.record("bad.example")), expected, "{value}");
            assert_eq!(store.domains().collect::<Vec<_>>(), ["bad.example", "good.example"]);
            assert_eq!(store.record("good.example").unwrap().unwrap().token.as_deref(), Some("x_1"), "{value}");
        }
    }

    #[test]
    fn a_record_that_is_no_object_or_has_no_domain_name_leaves_the_others_usable() {
        let store =
            parse(r#"{"version": 1, "domains": {"bad.example": "Pasted-Secret", "a\nb": {}, "good.example": {}}}"#);
        assert_eq!(refused(store.record("bad.example")), "domains.json: bad.example must be an object");
        assert_eq!(refused(store.record("a\nb")), r#"domains.json: "a\nb" is not a domain name"#);
        assert_eq!(store.record("good.example").unwrap(), Some(Record::default()));
    }

    #[test]
    fn broken_json_gives_the_line_and_column_but_not_the_content() {
        for (place, text) in [
            ("line 3, column 14", "{\n  \"version\": 1,\n  \"default\": Pasted-Secret\n}"),
            ("line 2, column 17", "{\"version\": 1,\n\"Pasted-Secret\" \"Pasted-Secret\"}"),
        ] {
            assert_eq!(refused(Store::parse(text.as_bytes())), format!("domains.json: {place}: invalid JSON"));
        }
        assert_eq!(refused(Store::parse(br#"["Pasted-Secret"]"#)), "domains.json must hold one JSON object");
        let text = br#"{"version": 1, "domains": ["Pasted-Secret"]}"#;
        assert_eq!(refused(Store::parse(text)), "domains.json: \"domains\" must be an object");
    }

    #[test]
    fn only_version_1_is_read() {
        assert_eq!(parse(r#"{"version": 1}"#).domains().count(), 0);
        // The version goes first: another one may give the rest a different meaning.
        for start in ["", r#""version": 0,"#, r#""version": 2,"#, r#""version": "1","#, r#""version": 1.0,"#] {
            let text = format!(r#"{{{start} "domains": ["Pasted-Secret"]}}"#);
            assert_eq!(
                refused(Store::parse(text.as_bytes())),
                "domains.json has no \"version\" this cmail supports",
                "{text}"
            );
        }
    }

    #[test]
    fn only_a_private_regular_file_of_the_user_is_read() {
        const NOT_OWNED: &str = "domains.json must be a readable user-owned regular file, not a symlink";
        let dir = tempfile::tempdir().unwrap();
        let path = file(dir.path(), FULL, 0o600);
        let link = dir.path().join("link");
        symlink(&path, &link).unwrap();
        let fifo = dir.path().join("fifo");
        let name = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        for refused_path in [&link, &fifo, dir.path(), &dir.path().join("missing")] {
            assert_eq!(refused(Store::read(refused_path)), NOT_OWNED, "{}", refused_path.display());
        }
        for mode in [0o644, 0o640, 0o400, 0o700] {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(refused(Store::read(&path)), "domains.json must have mode 600", "{mode:o}");
        }
        // Root's file, which anyone may read: the owner is checked before the mode.
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(refused(Store::read(Path::new("/etc/hosts"))), NOT_OWNED);
        }
    }

    #[test]
    fn a_file_over_1_mib_is_neither_read_nor_written() {
        let dir = tempfile::tempdir().unwrap();
        let padded = |size: usize| format!("{FULL}{}", " ".repeat(size - FULL.len()));
        let path = file(dir.path(), &padded(1_048_576), 0o600);
        assert!(Store::read(&path).unwrap().record("example.com").unwrap().is_some());
        file(dir.path(), &padded(1_048_577), 0o600);
        assert_eq!(refused(Store::read(&path)), "domains.json exceeds 1 MiB");

        file(dir.path(), FULL, 0o600);
        // Fits in one line, but not with the indentation cmail writes.
        let large = parse(&format!(r#"{{"version":1,"x":[{}0]}}"#, "0,".repeat(200_000)));
        assert_eq!(refused(large.write(&path)), "domains.json would exceed 1 MiB; nothing was saved");
        assert_eq!(fs::read_to_string(&path).unwrap(), FULL);
    }

    #[test]
    fn a_save_that_fails_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let error = Store::new().write(&dir.path().join("missing/domains.json")).unwrap_err();
        assert_eq!(error.code(), 1, "{error:?}");
        assert_eq!(error.problem().unwrap().message, "could not save domains.json");
    }

    #[test]
    fn a_default_that_names_no_configured_domain_is_reported() {
        let store = |default: &str| {
            parse(&format!(r#"{{"version": 1, {default} "domains": {{"example.com": {{}}, "bad.example": 7}}}}"#))
        };
        for (default, expected) in [
            ("", None),
            (r#""default": "","#, None),
            (r#""default": "Example.COM","#, Some("example.com")),
            (r#""default": "bad.example","#, Some("bad.example")),
        ] {
            assert_eq!(store(default).default_domain().unwrap().as_deref(), expected, "{default}");
        }
        for (default, message) in [
            (r#""default": "Pasted-Secret","#, "domains.json: \"default\" is not one of its domains"),
            (r#""default": ["Pasted-Secret"],"#, "domains.json: \"default\" must be text"),
            (r#""default": null,"#, "domains.json: \"default\" must be text"),
        ] {
            let store = store(default);
            assert_eq!(refused(store.default_domain()), message);
            assert_eq!(store.record("example.com").unwrap(), Some(Record::default()));
        }
    }

    #[test]
    fn the_only_domain_stands_in_for_a_default_and_several_are_listed() {
        let implied = |default: &str, domains: &str| {
            parse(&format!(r#"{{"version": 1, {default} "domains": {{{domains}}}}}"#)).implied_domain()
        };
        let two = r#""example.com": {}, "Example.org": {}"#;
        for (default, domains, expected) in [
            ("", "", None),
            ("", r#""Example.com": {}"#, Some("example.com")),
            (r#""default": "","#, r#""example.com": {}"#, Some("example.com")),
            (r#""default": "Example.org","#, two, Some("example.org")),
        ] {
            assert_eq!(implied(default, domains).unwrap().as_deref(), expected, "{default} {domains}");
        }
        assert_eq!(parse(r#"{"version": 1}"#).implied_domain().unwrap(), None);
        let several =
            |names: &str| format!("is required, because domains.json has several domains and no default ({names})");
        assert_eq!(refused(implied("", two)), several("example.com, example.org"));
        assert_eq!(refused(implied("", r#""example.com": {}, "a\nb": {}"#)), several(r#"example.com, "a\nb""#));
        // Never the only domain in place of a default that is wrong.
        let wrong = implied(r#""default": "example.net","#, r#""example.com": {}"#);
        assert_eq!(refused(wrong), "domains.json: \"default\" is not one of its domains");
    }

    #[test]
    fn a_removed_domain_leaves_the_others_and_their_order() {
        let text = r#"{"default": "b.example", "version": 1, "domains": {"a.example": 7, "b.example": {}, "c.example": {"x": 1}}, "z": 1}"#;
        let mut store = parse(text);
        assert!(!store.remove("d.example"));
        assert_eq!(written(&store), written(&parse(text)));
        assert!(store.remove("A.example"));
        assert_eq!(store.default_domain().unwrap().as_deref(), Some("b.example"));
        assert_eq!(store.set_default("C.example").unwrap(), "c.example");
        assert_eq!(refused(store.set_default("a.example")), "a.example is not in domains.json");
        let left =
            r#"{"default": "c.example", "version": 1, "domains": {"b.example": {}, "c.example": {"x": 1}}, "z": 1}"#;
        assert_eq!(written(&store), written(&parse(left)));
        // A default that is gone would stop every command.
        assert!(store.remove("c.example"));
        assert_eq!(written(&store), written(&parse(r#"{"version": 1, "domains": {"b.example": {}}, "z": 1}"#)));
    }

    #[test]
    fn a_token_is_only_for_one_domain_when_no_other_record_names_it() {
        let store = parse(
            r#"{"version": 1, "domains": {
                "a.example": {"token": "one", "sending_token": "two", "godaddy_token": "one"},
                "b.example": {"token": "two", "sending_token": "two", "zone_id": 7},
                "c.example": {"token": "Pasted-Secret", "sending_token": 7},
                "d.example": "one"
            }}"#,
        );
        assert_eq!(store.tokens_only_for("A.example"), ["CLOUDFLARE_API_TOKEN__ONE", "GDDY_PAT__ONE"]);
        assert_eq!(store.tokens_only_for("b.example"), ["CLOUDFLARE_API_TOKEN__TWO"]);
        assert_eq!(store.token_names("b.example"), [("token", "two"), ("sending_token", "two")]);
        for domain in ["c.example", "d.example", "e.example"] {
            assert_eq!(store.token_names(domain), [], "{domain}");
        }
    }

    fn assignments(saved: &[(&str, &str)]) -> Vec<(String, String)> {
        saved.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect()
    }

    /// The keys that [`match_tokens`] saves with their tokens, and what each domain uses. The files have these tokens
    /// in the order of [`TOKEN_FIELDS`].
    fn matched(
        env: &[(&str, &str)],
        named: &[&str],
        files: &[(&str, [&str; 3])],
    ) -> (Vec<(String, String)>, Vec<[TokenUse; 3]>) {
        let file = |(domain, tokens): &(&str, [&str; 3])| {
            let saved: Vec<_> = TOKEN_FIELDS.iter().zip(tokens).map(|((_, key), token)| (*key, *token)).collect();
            FileTokens::new(domain, &assignments(&saved))
        };
        let named = named.iter().map(|key| key.to_string()).collect();
        let matched = match_tokens(&assignments(env), &named, &files.iter().map(file).collect::<Vec<_>>());
        (matched.changes().to_vec(), matched.uses().to_vec())
    }

    fn own(name: &str, added: bool) -> TokenUse {
        TokenUse::Named { name: name.into(), added }
    }

    #[test]
    fn a_token_becomes_the_shared_one_only_when_there_is_none() {
        const KEY: &str = "CLOUDFLARE_API_TOKEN";
        for (env, saved, used) in [
            (&[][..], &[(KEY, "new")][..], TokenUse::SharedSet),
            (&[(KEY, "")], &[(KEY, "new")], TokenUse::SharedSet),
            (&[(KEY, "new")], &[], TokenUse::SharedSame),
            (&[(KEY, "old")], &[("CLOUDFLARE_API_TOKEN__EXAMPLE_ORG", "new")], own("example_org", true)),
        ] {
            let (changes, uses) = matched(env, &[], &[("example.org", ["new", "", ""])]);
            assert_eq!(changes, assignments(saved), "{env:?}");
            assert_eq!(uses, [[used, TokenUse::NotSet, TokenUse::NotSet]], "{env:?}");
        }
    }

    #[test]
    fn all_files_share_a_token_only_if_every_domain_has_one_of_that_kind() {
        const KEY: &str = "CLOUDFLARE_API_TOKEN";
        let of = |domain: &str, token: &str| match domain {
            "" => FileTokens::without_domain(&assignments(&[(KEY, token)])),
            domain => FileTokens::new(domain, &assignments(&[(KEY, token)])),
        };
        let [same, set] = [TokenUse::SharedSame, TokenUse::SharedSet];
        for (env, files, saved, uses) in [
            // The one in .env, however many have another.
            (
                "x",
                &[("a.com", "x"), ("b.org", "y"), ("c.net", "y")][..],
                &[("CLOUDFLARE_API_TOKEN__B_ORG", "y")][..],
                vec![same.clone(), own("b_org", true), own("b_org", true)],
            ),
            // Else the one that most have, or the first of those.
            (
                "",
                &[("a.com", "x"), ("b.org", "y"), ("c.net", "y")],
                &[("CLOUDFLARE_API_TOKEN__A_COM", "x"), (KEY, "y")],
                vec![own("a_com", true), set.clone(), same.clone()],
            ),
            (
                "",
                &[("", ""), ("b.org", "x"), ("c.net", "y")],
                &[(KEY, "x"), ("CLOUDFLARE_API_TOKEN__C_NET", "y")],
                vec![TokenUse::SharedInherited, set, own("c_net", true)],
            ),
            // None, if a domain would get it although it has none.
            (
                "x",
                &[("a.com", "x"), ("b.org", ""), ("c.net", "x")],
                &[("CLOUDFLARE_API_TOKEN__A_COM", "x")],
                vec![own("a_com", true), TokenUse::NotSet, own("a_com", true)],
            ),
            (
                "x",
                &[("", "x"), ("b.org", "")],
                &[("CLOUDFLARE_API_TOKEN__DEFAULT", "x")],
                vec![own("default", true), TokenUse::NotSet],
            ),
        ] {
            let files: Vec<_> = files.iter().map(|(domain, token)| of(domain, token)).collect();
            let matched = match_all_tokens(&assignments(&[(KEY, env)]), &files);
            assert_eq!(matched.changes(), assignments(saved));
            assert_eq!(matched.uses().iter().map(|uses| uses[0].clone()).collect::<Vec<_>>(), uses);
            // Once they are saved, the same names are found.
            let env: Vec<_> =
                [(KEY, env)].into_iter().filter(|_| !env.is_empty()).chain(saved.iter().copied()).collect();
            assert!(match_all_tokens(&assignments(&env), &files).changes().is_empty(), "{env:?}");
        }
    }

    #[test]
    fn each_kind_of_token_is_matched_apart() {
        // The same text is another token under another key.
        let env = [("CF_SENDING_TOKEN", "a"), ("GDDY_PAT", "b"), ("GDDY_PAT__EXAMPLE_ORG", "b")];
        let (changes, uses) = matched(&env, &[], &[("example.org", ["c", "a", "a"])]);
        assert_eq!(changes, assignments(&[("CLOUDFLARE_API_TOKEN", "c"), ("GDDY_PAT__EXAMPLE_ORG_2", "a")]));
        assert_eq!(uses, [[TokenUse::SharedSet, TokenUse::SharedSame, own("example_org_2", true)]]);
    }

    #[test]
    fn a_name_made_from_the_domain_never_takes_one_that_is_used() {
        const SHARED: (&str, &str) = ("CLOUDFLARE_API_TOKEN", "shared");
        const FIRST: &str = "CLOUDFLARE_API_TOKEN__A_B_COM";
        const SECOND: &str = "CLOUDFLARE_API_TOKEN__A_B_COM_2";
        for (env, named, name, added) in [
            (&[SHARED][..], &[][..], "a_b_com", true),
            (&[SHARED, (FIRST, "other")], &[], "a_b_com_2", true),
            (&[SHARED, (FIRST, "")], &[], "a_b_com_2", true),
            (&[SHARED, (FIRST, "other")], &[SECOND], "a_b_com_3", true),
            // A record names it, but the token is missing.
            (&[SHARED], &[FIRST], "a_b_com_2", true),
            (&[SHARED], &["CF_SENDING_TOKEN__A_B_COM"], "a_b_com", true),
            // The same token is there from an import before.
            (&[SHARED, (FIRST, "new")], &[FIRST], "a_b_com", false),
            (&[SHARED, (FIRST, "other"), (SECOND, "new")], &[], "a_b_com_2", false),
            (&[SHARED, ("CLOUDFLARE_API_TOKEN__CLIENT", "new")], &[], "a_b_com", true),
        ] {
            let (changes, uses) = matched(env, named, &[("A-b.com", ["new", "", ""])]);
            assert_eq!(uses[0][0], own(name, added), "{env:?} {named:?}");
            let key = named_key(SHARED.0, name);
            let saved = [(key.as_str(), "new")];
            assert_eq!(changes, assignments(&saved[..usize::from(added)]), "{env:?} {named:?}");
        }
        // Several domains of one import give the same name.
        let files =
            [("a-b.com", ["one", "", ""]), ("a.b.com", ["two", "", ""]), ("xn--bcher-kva.com", ["one", "", ""])];
        let (changes, uses) = matched(&[SHARED], &[], &files);
        let xn = "CLOUDFLARE_API_TOKEN__XN__BCHER_KVA_COM";
        assert_eq!(changes, assignments(&[(FIRST, "one"), (SECOND, "two"), (xn, "one")]));
        assert!(changes.iter().all(|(key, _)| crate::config::key_valid(key)));
        let names: Vec<_> = uses.iter().map(|uses| uses[0].name().unwrap()).collect();
        assert_eq!(names, ["a_b_com", "a_b_com_2", "xn__bcher_kva_com"]);
        let (changes, uses) = matched(&[SHARED], &[], &[files[0], ("a.b.com", ["one", "", ""])]);
        assert_eq!(changes, assignments(&[(FIRST, "one")]));
        assert_eq!([&uses[0][0], &uses[1][0]], [&own("a_b_com", true); 2]);
    }

    #[test]
    fn a_file_without_a_token_uses_the_shared_one_that_a_later_file_sets() {
        let files = [("a.example", ["", "", ""]), ("b.example", ["new", "", ""]), ("c.example", ["other", "", "pat"])];
        let (changes, uses) = matched(&[("GDDY_PAT", "pat")], &[], &files);
        let saved = [("CLOUDFLARE_API_TOKEN", "new"), ("CLOUDFLARE_API_TOKEN__C_EXAMPLE", "other")];
        assert_eq!(changes, assignments(&saved));
        assert_eq!(uses[0], [TokenUse::SharedInherited, TokenUse::NotSet, TokenUse::SharedInherited]);
        assert_eq!(uses[1], [TokenUse::SharedSet, TokenUse::NotSet, TokenUse::SharedInherited]);
        assert_eq!(uses[2], [own("c_example", true), TokenUse::NotSet, TokenUse::SharedSame]);
    }

    #[test]
    fn a_record_from_a_file_keeps_an_empty_value_only_where_a_missing_one_gets_a_default() {
        let empty: Vec<_> = crate::config::KEYS.iter().map(|key| (*key, "")).collect();
        let shared = [TokenUse::SharedSame, TokenUse::SharedInherited, TokenUse::NotSet];
        let record = Record::from_file(&assignments(&empty), &shared);
        let kept = Record { addresses: Some(Vec::new()), godaddy_env: Some(String::new()), ..Record::default() };
        assert_eq!(record, kept);

        let mut file: Vec<_> = full_record().settings().collect();
        file.extend([("DOMAIN", "example.com".into()), ("DRY_RUN", "1".into()), ("GDDY_PAT", MARKER.into())]);
        let file: Vec<_> = file.into_iter().map(|(key, value)| (key.to_string(), value)).collect();
        assert_eq!(
            Record::from_file(&file, &[own("client", true), own("client_2", false), own("3", true)]),
            full_record()
        );
    }

    #[test]
    fn the_keys_of_all_records_include_those_of_a_refused_one() {
        let store = parse(
            r#"{"version": 1, "domains": {"a.example": {"token": "one", "zone_id": 7}, "b.example": "one",
                "c.example": {"token": "one", "godaddy_token": "two", "sending_token": "Pasted-Secret"}}}"#,
        );
        let keys = ["CLOUDFLARE_API_TOKEN__ONE", "GDDY_PAT__TWO"].map(String::from);
        assert_eq!(store.all_token_keys(), HashSet::from(keys));
    }

    #[test]
    fn a_refused_change_changes_nothing() {
        let mut store = parse(r#"{"version": 1, "domains": {"example.com": {"token": "a"}, "text.example": "x"}}"#);
        let before = written(&store);
        // As JSON, the second list would replace the first one.
        let entry = |inbox: &str| ("a@example.com".to_string(), texts(&[inbox]));
        let twice = Record {
            saved_inboxes: Some(vec![entry("me@example.net"), entry("you@example.net")]),
            ..Record::default()
        };
        let pasted = Record { token: Some(MARKER.into()), ..Record::default() };
        for (domain, record, message) in [
            ("example.com", &twice, "domains.json: saved_inboxes of example.com has an invalid value"),
            ("new.example", &pasted, "domains.json: token of new.example has an invalid value"),
            ("../example", &Record::default(), "domains.json: \"../example\" is not a domain name"),
            ("text.example", &Record::default(), "domains.json: text.example must be an object"),
        ] {
            assert_eq!(refused(store.put(domain, record)), message);
            assert_eq!(written(&store), before);
        }
    }
}
