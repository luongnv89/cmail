//! `cmail config migrate`: change the layout of v0.8.0, one file for each domain with its settings and tokens, to
//! `.env` with the tokens and `domains.json` with the settings.
//!
//! [`plan`] reads and checks everything and changes nothing. [`Plan::run`] asks, locks the files and does the four
//! steps: copy the files to a backup, add the tokens to `.env`, write `domains.json`, and remove what was moved. The
//! third is the switch: before it the old layout is in use, after it the new one. A run can stop anywhere, so the
//! next one finds out from the files how far it came. Nothing is removed that is not in a backup.

use crate::config::{self, Config, KEYS};
use crate::context::Context;
use crate::domains::{self, State};
use crate::error::{about, config_error, die, Error, Problem, Result, Step};
use crate::store::{match_all_tokens, named_key, shown, FileTokens, Record, Store, TokenUse, TOKEN_FIELDS};
use std::fs;
use std::path::{Path, PathBuf};

const UNCHANGED: &str = "nothing was changed";

/// The name of the backup until it is complete.
const PARTIAL: &str = "backup-partial";

/// In the name of a backup that has only what an earlier run left, not all of the old layout.
const REST: &str = "-rest";

/// The copy in a backup of a `.env` with named tokens as it was, which v0.8.0 would refuse.
const WITH_NAMES: &str = "env-with-named-tokens";

type Settings = Vec<(String, String)>;

/// A file as it is now. It has no `Debug`, so that no message can hold a token.
#[derive(Clone, PartialEq)]
struct Old {
    path: PathBuf,
    /// Lowercase; empty for a default file without one.
    domain: String,
    bytes: Vec<u8>,
    saved: Settings,
}

/// What [`Plan::run`] will do.
pub struct Plan {
    /// The default file.
    env: PathBuf,
    /// Its content, if it exists.
    main: Option<Old>,
    /// The files in `domains/` whose domain is, or will be, in `domains.json`.
    own: Vec<Old>,
    /// The first three steps; `None` when `domains.json` is there already.
    switch: Option<Switch>,
    /// `.env` after the last step; `None` if nothing is removed from it.
    cleaned: Option<Vec<u8>>,
    /// The backup of an earlier run that stopped, if it has all of these files.
    backup: Option<PathBuf>,
    /// Other files beside the default one, with the reason if one cannot be imported.
    others: Vec<(PathBuf, Option<Problem>)>,
    /// What this leaves as it is because its domain is not in `domains.json`.
    kept: Vec<String>,
    /// What the files that an earlier run left have and `domains.json` does not, because one of them was changed.
    changed: Vec<String>,
}

/// The change to the new layout.
struct Switch {
    /// `.env` with the added tokens, and their keys.
    env: Vec<u8>,
    added: Vec<String>,
    store: Store,
    /// Each domain with the index of its file in [`Plan::files`] and its tokens.
    domains: Vec<(String, usize, [TokenUse; 3])>,
    /// The tokens of a default file without a domain.
    of_none: Option<[TokenUse; 3]>,
}

/// What [`Plan::run`] did.
pub struct Done {
    /// The number of domains that were moved to `domains.json`; `None` when an earlier run did that.
    pub moved: Option<usize>,
    /// The domain that commands use without one, if `domains.json` names it.
    pub default_domain: Option<String>,
    pub domains: Vec<String>,
    /// The directory with the copies, which hold tokens.
    pub backup: PathBuf,
    /// Whether the backup has all of the old layout, so that it can be copied back. Else it has only what was removed
    /// now.
    pub is_whole: bool,
}

/// Whether `default` and `domains/` beside it are in the old layout, with something to migrate.
pub fn is_due(default: &Path) -> bool {
    !config::exists_or_link(&default.with_file_name("domains.json")) && !domains::is_fresh(default)
}

/// What to do for the default file and those in `domains/` beside it. A file that commands would refuse is an error.
pub fn plan(default: &Path) -> Result<Plan> {
    let mut plan = match config::store_beside(default)? {
        Some(store) => finish(default, &store)?,
        None => change(default)?,
    };
    plan.others = others(default)?;
    plan.backup = plan.existing_backup();
    Ok(plan)
}

/// An error about one file, before anything was changed.
fn refused(error: Error, path: &Path) -> Error {
    about(error, format!("{UNCHANGED} — {}", path.display()))
}

/// Read a file that must be valid. `named` is the domain in its name, if it is in `domains/`.
fn read_valid(path: &Path, named: Option<&str>) -> Result<Old> {
    let (domain, state, problem) = domains::state_of(path, named);
    if let (State::Invalid, Some(problem)) = (state, problem) {
        return Err(refused(Error::Config(problem), path));
    }
    let read = || {
        let bytes = config::read_private(path)?;
        let saved = config::parse(&bytes)?;
        Ok(Old { path: path.into(), domain, bytes, saved })
    };
    read().map_err(|error| refused(error, path))
}

/// The plan for the old layout.
fn change(default: &Path) -> Result<Plan> {
    let main = config::exists_or_link(default).then(|| read_valid(default, None)).transpose()?;
    let mut own: Vec<Old> = Vec::new();
    for name in domains::own_names(default)? {
        // Commands look for the lowercase name only, which finds another spelling on some file systems.
        let domain = name.to_ascii_lowercase();
        let Some(path) = config::domain_path(default, &domain).filter(|path| config::exists_or_link(path)) else {
            let path = default.with_file_name("domains").join(format!("{name}.env"));
            let problem = Problem::new("its name must be a domain in lowercase and .env");
            return config_error(problem.next("; ", "rename it, or move it to another directory"))
                .map_err(|error| refused(error, &path));
        };
        if !own.iter().any(|old| old.path == path) {
            own.push(read_valid(&path, Some(&domain))?);
        }
    }
    let mut plan = Plan {
        env: default.into(),
        main,
        own,
        switch: None,
        cleaned: None,
        backup: None,
        others: Vec::new(),
        kept: Vec::new(),
        changed: Vec::new(),
    };
    let switch = plan.new_layout().map_err(|error| about(error, UNCHANGED))?;
    let env = config::parse(&switch.env)?;
    plan.cleaned = plan.clean(&switch.env, &env, &switch.store);
    plan.switch = Some(switch);
    Ok(plan)
}

/// The plan after a run that stopped, or for what an older cmail has saved since: remove what is not used any more.
fn finish(default: &Path, store: &Store) -> Result<Plan> {
    let read = |path: PathBuf, domain: &str| -> Result<Old> {
        let (bytes, _) = config::read_owned(&path).map_err(|error| refused(error, &path))?;
        let saved = config::parse(&bytes).unwrap_or_default(); // commands do not use this file
        Ok(Old { path, domain: domain.into(), bytes, saved })
    };
    let main = if config::exists_or_link(default) {
        config::read_file(default).map_err(|error| refused(error, default))?;
        let mut main = read(default.into(), "")?;
        main.domain = config::value_of(&main.saved, "DOMAIN").to_ascii_lowercase();
        Some(main)
    } else {
        None
    };
    let mut plan = Plan {
        env: default.into(),
        main,
        own: Vec::new(),
        switch: None,
        cleaned: None,
        backup: None,
        others: Vec::new(),
        kept: Vec::new(),
        changed: Vec::new(),
    };
    for name in domains::own_names(default)? {
        let domain = name.to_ascii_lowercase();
        let path = config::domain_path(default, &domain).filter(|path| config::exists_or_link(path));
        let Some(path) = path.filter(|path| plan.own.iter().all(|old| old.path != *path)) else { continue };
        if store.has(&domain) {
            plan.own.push(read(path, &domain)?);
        } else {
            plan.kept.push(format!("{}, because {domain} is not in domains.json and uses it", plan.name(&path)));
        }
    }
    if let Some(main) = &plan.main {
        if !main.domain.is_empty() && !store.has(&main.domain) {
            let names = config::domain_settings(&main.saved).join(", ");
            plan.kept.push(format!("{names} in .env, because {} is not in domains.json", shown(&[&main.domain])));
        } else {
            plan.cleaned = plan.clean(&main.bytes, &main.saved, store);
        }
    }
    // Without settings in .env, only shared tokens are left to remove. An earlier run has done that with the settings
    // if the backup has some; a token that is there now was set since.
    let has_settings =
        |env: &Path| config::read_file(env).is_ok_and(|saved| !config::domain_settings(&saved).is_empty());
    if !has_settings(default) && plan.existing_backup().is_some_and(|backup| has_settings(&backup.join(".env"))) {
        plan.cleaned = None;
    }
    let env = plan.cleaned.as_ref().or(plan.main.as_ref().map(|main| &main.bytes));
    let env = env.map_or(Ok(Vec::new()), |env| config::parse(env))?;
    let changed = plan.sources().into_iter().filter_map(|(_, old)| {
        let used = Config::of_split(env.clone(), store, &old.domain).ok().filter(|_| store.has(&old.domain))?;
        let mut names = differences(&Config::of_file(config::parse(&old.bytes).ok()?, &old.domain), &used);
        names.retain(|key| !config::value_of(&old.saved, key).is_empty()); // else the backup does not have it either
        let is_not_used = "because domains.json has other settings for";
        (!names.is_empty())
            .then(|| format!("{} in {}, {is_not_used} {}", names.join(", "), plan.name(&old.path), old.domain))
    });
    plan.changed = changed.collect();
    Ok(plan)
}

/// The other files beside the default one that can be the configuration of a domain.
fn others(default: &Path) -> Result<Vec<(PathBuf, Option<Problem>)>> {
    let directory = default.parent().unwrap_or(Path::new("/"));
    let Ok(files) = fs::read_dir(directory) else { return Ok(Vec::new()) };
    let mut others: Vec<PathBuf> = files
        .filter_map(|file| Some(file.ok()?.path()))
        .filter(|path| path.file_name().is_some_and(|name| name != ".env" && name.to_string_lossy().ends_with(".env")))
        .filter(|path| !path.is_dir())
        .collect();
    others.sort();
    let reason = |path: &Path| domains::check_importable(default, path).err()?.problem().cloned();
    Ok(others.into_iter().map(|path| (path.clone(), reason(&path))).collect())
}

/// The settings that a domain does not have as before, by name. `DRY_RUN` is not one of them: it is not saved.
fn differences(before: &Config, after: &Config) -> Vec<&'static str> {
    let differs = |key: &&str| match *key {
        "DRY_RUN" => false,
        "ADDRESSES" => before.addresses() != after.addresses(), // spaces do not count
        key => before.get(key) != after.get(key),
    };
    KEYS.into_iter().filter(differs).collect()
}

/// An error unless `domain` has the same settings and tokens in the new layout as in its file, which holds `saved`.
fn check_same(domain: &str, saved: &Settings, env: &Settings, store: &Store) -> Result<()> {
    let after = Config::of_split(env.clone(), store, domain)?;
    after.check_tokens()?;
    let differ = differences(&Config::of_file(saved.clone(), domain), &after);
    if !differ.is_empty() {
        return die(format!("{domain} would not have the same {} as before", differ.join(", ")));
    }
    Ok(())
}

impl Plan {
    /// Whether there is nothing to do.
    pub fn is_empty(&self) -> bool {
        self.switch.is_none() && self.cleaned.is_none() && self.own.is_empty()
    }

    /// Whether `domains.json` is still to be created. Otherwise only what an earlier run left is removed.
    pub fn is_switch(&self) -> bool {
        self.switch.is_some()
    }

    /// Every file, the default one first if it is for a domain or for none.
    fn files(&self) -> impl Iterator<Item = &Old> {
        self.main.iter().chain(&self.own)
    }

    /// Whether the default file is for the same domain as this file in `domains/`, and so goes first.
    fn is_unused(&self, own: &Old) -> bool {
        self.main.as_ref().is_some_and(|main| main.domain == own.domain)
    }

    /// The domains that the files are for, each with the index of its file in [`Plan::files`].
    fn sources(&self) -> Vec<(usize, &Old)> {
        let own = self.main.iter().count();
        let used = |(index, old): &(usize, &Old)| !old.domain.is_empty() && (*index < own || !self.is_unused(old));
        self.files().enumerate().filter(used).collect()
    }

    /// The content of both files in the new layout. The settings and tokens of every domain are the same then, or
    /// this is an error.
    fn new_layout(&self) -> Result<Switch> {
        let none = Vec::new();
        let saved = self.main.as_ref().map_or(&none, |main| &main.saved);
        let without_domain = self.main.as_ref().filter(|main| main.domain.is_empty());
        let sources = self.sources();
        // The file without a domain is last, so that a token it has in common gets its name from a domain.
        let tokens = sources.iter().map(|(_, old)| FileTokens::new(&old.domain, &old.saved));
        let tokens = tokens.chain(without_domain.map(|main| FileTokens::without_domain(&main.saved)));
        let matched = match_all_tokens(saved, &tokens.collect::<Vec<_>>());
        let uses = matched.uses();
        let of_none = uses.get(sources.len()).cloned();

        let mut store = Store::new();
        let mut domains = Vec::new();
        for ((index, old), uses) in sources.iter().zip(uses) {
            store.put(&old.domain, &Record::from_file(&old.saved, uses))?;
            domains.push((old.domain.clone(), *index, uses.clone()));
        }
        if let Some(main) = self.main.as_ref().filter(|main| !main.domain.is_empty()) {
            store.set_default(&main.domain)?;
        }
        let changes: Vec<(&str, &str)> = matched.changes().iter().map(|(key, token)| (&**key, &**token)).collect();
        let current = self.main.as_ref().map_or(config::SECRETS_TEMPLATE.as_bytes(), |main| &main.bytes);
        let env = config::with_settings(current, &changes);
        let added = changes.iter().map(|(key, _)| key.to_string()).collect();
        config::parse(&env).map_err(|error| about(error, ".env with the new tokens"))?;
        store.body()?; // refuses one that is too large
        let switch = Switch { env, added, store, domains, of_none };
        self.check(&switch.env, &switch.store, |old| Ok(old.saved.clone()))?;
        Ok(switch)
    }

    /// An error unless every domain has the same settings and tokens as before, once `env` is cleaned. `before` gives
    /// what a file had.
    fn check(&self, env: &[u8], store: &Store, before: impl Fn(&Old) -> Result<Settings>) -> Result<()> {
        let saved = config::parse(env)?;
        let cleaned = self.clean(env, &saved, store).map_or(Ok(saved), |cleaned| config::parse(&cleaned))?;
        self.sources().into_iter().try_for_each(|(_, old)| check_same(&old.domain, &before(old)?, &cleaned, store))
    }

    /// `.env` without what the last step removes: the settings, and each shared token that is there twice because
    /// not every domain has one of that kind. `None` if there is nothing to remove.
    fn clean(&self, env: &[u8], saved: &Settings, store: &Store) -> Option<Vec<u8>> {
        let twice = self.shared_twice(saved, store);
        if twice.is_empty() && config::domain_settings(saved).is_empty() {
            return None;
        }
        let is_setting = |key: &str| KEYS.contains(&key) && !config::is_secret(key);
        Some(config::without_settings(env, |key| is_setting(key) || twice.contains(&key)))
    }

    /// The shared tokens that no domain is to use: they are saved under a name too, and each domain that would use
    /// one has a file here without a token of that kind. A file that cannot be read may have one.
    fn shared_twice(&self, saved: &Settings, store: &Store) -> Vec<&'static str> {
        let twice = |shared: &&'static str| {
            let token = config::value_of(saved, shared);
            let named = format!("{shared}__");
            let users = store.users_of(shared, shared);
            let lacks =
                |old: &Old| config::parse(&old.bytes).is_ok_and(|saved| config::value_of(&saved, shared).is_empty());
            let has_none = |domain: &String| self.sources().iter().any(|(_, old)| old.domain == *domain && lacks(old));
            !token.is_empty()
                && saved.iter().any(|(key, other)| key.starts_with(&named) && other == token)
                && !users.is_empty()
                && users.iter().all(has_none)
        };
        TOKEN_FIELDS.into_iter().map(|(_, shared)| shared).filter(twice).collect()
    }

    /// The plan for the user, line by line, without a token. `preview` says how to get what `DRY_RUN=1` did, and
    /// `import` is what imports a file when its path follows.
    pub fn lines(&self, preview: &str, import: &str) -> Vec<String> {
        let directory = self.env.parent().unwrap_or(Path::new("/")).display();
        let mut lines = Vec::new();
        if let Some(switch) = &self.switch {
            lines.push(format!("In {directory}, move the settings to domains.json; .env keeps the tokens."));
            lines.extend(self.domain_lines(switch));
            lines.extend(self.dry_run_lines(preview));
        } else {
            let left =
                if self.is_empty() { "there is nothing to migrate" } else { "remove what is left of the old files" };
            lines.push(format!("In {directory}, domains.json is in use already; {left}."));
        }
        section(&mut lines, "Only in the backup:", self.backup_only());
        section(&mut lines, "Steps:", if self.is_empty() { Vec::new() } else { self.steps() });
        section(&mut lines, "Not changed:", self.kept.clone());
        let others = self.others.iter().map(|(path, problem)| match problem {
            None => {
                let quoted = crate::forward::quoted(&path.display().to_string());
                format!("{}; to add it: {import} {quoted}", self.name(path))
            }
            Some(problem) => format!("{}, which cannot be imported: {problem}", self.name(path)),
        });
        section(&mut lines, "Not migrated:", others.collect());
        lines
    }

    /// A file as the plan names it, from the directory of the default file.
    fn name(&self, path: &Path) -> String {
        let directory = self.env.parent().unwrap_or(Path::new("/"));
        path.strip_prefix(directory).unwrap_or(path).display().to_string()
    }

    /// Each domain with its file and tokens, and the default one.
    fn domain_lines(&self, switch: &Switch) -> Vec<String> {
        let mut lines = Vec::new();
        for (domain, index, uses) in &switch.domains {
            let file = self.files().nth(*index).map(|old| self.name(&old.path)).unwrap_or_default();
            lines.push(format!("\n{domain}, from {file}"));
            lines.extend(
                uses.iter().zip(TOKEN_FIELDS).map(|(used, (_, shared))| format!("  {}", used.sentence(shared))),
            );
        }
        lines.push(String::new());
        for (kind, (_, shared)) in TOKEN_FIELDS.into_iter().enumerate() {
            let without = switch.domains.iter().filter(|(_, _, uses)| uses[kind] == TokenUse::NotSet);
            let without: Vec<&str> = without.map(|(domain, _, _)| domain.as_str()).collect();
            let named = switch.of_none.iter().find_map(|uses| uses[kind].name());
            if !without.is_empty() && (named.is_some() || without.len() < switch.domains.len()) {
                lines
                    .push(format!("There is no shared {shared}, because these domains have none: {}", shown(&without)));
            }
            if let Some(name) = named {
                let is_used = switch.domains.iter().any(|(_, _, uses)| uses[kind].name() == Some(name));
                let unused = if is_used { "" } else { ", which no domain uses" };
                lines.push(format!("{shared} in .env becomes {}{unused}", named_key(shared, name)));
            }
        }
        lines.push(match switch.store.default_domain() {
            Ok(Some(domain)) => format!("The default domain is {domain}."),
            _ => "There is no default domain, because .env is for none.".into(),
        });
        lines
    }

    /// A warning for each file whose `DRY_RUN=1` is not kept.
    fn dry_run_lines(&self, preview: &str) -> Vec<String> {
        let used = self.main.iter().chain(self.own.iter().filter(|own| !self.is_unused(own)));
        used.filter(|old| config::value_of(&old.saved, "DRY_RUN") == "1")
            .map(|old| {
                let of = if old.domain.is_empty() { String::new() } else { format!(" of {}", old.domain) };
                let file = self.name(&old.path);
                format!("Warning: {file} has DRY_RUN=1, which is not kept: setup{of} is no longer only a preview — {preview}")
            })
            .collect()
    }

    /// What the new layout does not have.
    fn backup_only(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(main) = self.main.as_ref().filter(|main| main.domain.is_empty()) {
            let names = config::domain_settings(&main.saved);
            if !names.is_empty() {
                lines.push(format!("{} in .env, which is for no domain", names.join(", ")));
            }
        }
        lines.extend(self.changed.iter().cloned());
        for own in self.own.iter().filter(|_| self.is_switch()) {
            let named = own.saved.iter().map(|(key, _)| key.as_str()).filter(|key| config::is_named_token(key));
            let named: Vec<&str> = named.collect();
            let file = self.name(&own.path);
            if self.is_unused(own) {
                lines.push(format!("{file}, because .env is for {} too and is used instead", own.domain));
            } else if !named.is_empty() {
                lines.push(format!("{} in {file}, which no domain uses", named.join(", ")));
            }
        }
        lines
    }

    fn steps(&self) -> Vec<String> {
        let mut steps = vec![match &self.backup {
            Some(backup) => format!("The old files are in {} already; the copies hold your tokens", self.name(backup)),
            None => "Copy the old files to backup-DATE-TIME; the copies hold your tokens".into(),
        }];
        if let Some(switch) = &self.switch {
            if self.main.is_none() {
                steps.push("Create .env".into());
            }
            if !switch.added.is_empty() {
                steps.push(format!("Add to .env: {}", switch.added.join(", ")));
            }
            steps.push("Create domains.json, which is used from then on".into());
        }
        if let Some(left) = self.cleaned.as_ref().and_then(|cleaned| config::parse(cleaned).ok()) {
            let before = self.main.iter().flat_map(|main| &main.saved);
            let gone = before.filter(|(key, value)| !value.is_empty() && !left.iter().any(|(kept, _)| kept == key));
            let gone: Vec<&str> = gone.map(|(key, _)| key.as_str()).collect();
            steps.push(format!("Remove from .env: {}", gone.join(", ")));
        }
        if !self.own.is_empty() {
            let own: Vec<String> = self.own.iter().map(|own| self.name(&own.path)).collect();
            steps.push(format!("Delete {}", own.join(", ")));
        }
        steps.into_iter().enumerate().map(|(index, step)| format!("{}. {step}", index + 1)).collect()
    }

    /// Do it, unless the user says no. With `approved` they are not asked, and when the default file names no domain
    /// there is no default one.
    pub fn run(&self, ctx: &Context<'_>, approved: bool) -> Result<Done> {
        let default_domain = if approved { None } else { self.ask(ctx)? };
        self.apply(default_domain.as_deref(), &mut || Ok(()))
    }

    /// Which domain is the default one if no file says so, and whether to go on.
    fn ask(&self, ctx: &Context<'_>) -> Result<Option<String>> {
        let cancelled = || die(format!("cancelled — {UNCHANGED}"));
        let mut chosen = None;
        if let Some(switch) = self.switch.as_ref().filter(|switch| switch.domains.len() > 1) {
            if matches!(switch.store.default_domain(), Ok(None)) {
                let mut choices: Vec<String> = switch.store.domains().map(String::from).collect();
                choices.push("no default domain".into());
                let question = "Which domain is the default, for commands that name none?";
                let Some(index) = ctx.prompts.choose(question, &choices) else { return cancelled() };
                chosen = switch.domains.get(index).map(|(domain, _, _)| domain.clone());
            }
        }
        if !ctx.prompts.confirm("Change the configuration files like this? Nothing changes at Cloudflare.") {
            return cancelled();
        }
        Ok(chosen)
    }

    /// Whether the files are the same as for `other`.
    fn is_same(&self, other: &Plan) -> bool {
        self.main == other.main && self.own == other.own && self.is_switch() == other.is_switch()
    }

    /// Lock the files, and do the steps if the files are still as planned.
    fn apply(&self, default_domain: Option<&str>, after: &mut dyn FnMut() -> Result<()>) -> Result<Done> {
        let _locks = config::lock_layout(&self.env, UNCHANGED)?;
        // Another program may have changed the files while the user read the plan.
        let now = plan(&self.env)?;
        if !now.is_same(self) {
            return die(Problem::new(format!("the configuration files are not as planned any more; {UNCHANGED}"))
                .next(" — ", "to see the new plan, run ")
                .step(Step::Migrate)
                .and(" again"));
        }
        now.change_files(default_domain, after)
    }

    /// The four steps, for the holder of the locks. `after` is called after each change of a file, and an error from
    /// it stops there: the tests need that to stop a run where a kill would.
    fn change_files(&self, default_domain: Option<&str>, after: &mut dyn FnMut() -> Result<()>) -> Result<Done> {
        let backup = self.backup.clone().map_or_else(|| self.copy_files(), Ok)?;
        after()?;
        let failed = |problem: String| -> Result<()> {
            die(Problem::new(format!("{problem}; the old files are in {}", backup.display()))
                .next(" — ", "check file/directory permissions and disk space, then run ")
                .step(Step::Migrate)
                .and(" again to finish"))
        };
        let path = self.env.with_file_name("domains.json");
        if let Some(switch) = &self.switch {
            let mut store = switch.store.clone();
            if let Some(domain) = default_domain {
                store.set_default(domain)?;
            }
            if self.main.as_ref().is_none_or(|main| main.bytes != switch.env) {
                if config::replace_file(&self.env, &switch.env).is_err() {
                    failed("could not add the tokens to .env, so nothing else was changed".into())?;
                }
                after()?;
            }
            if store.write(&path).is_err() {
                failed("could not create domains.json, so the old files are still in use".into())?;
            }
            self.check_written(&backup, &path)?;
            after()?;
        }
        if let Some(cleaned) = &self.cleaned {
            if config::replace_file(&self.env, cleaned).is_err() {
                failed("domains.json is in use, but could not remove the old settings from .env".into())?;
            }
            after()?;
        }
        for own in &self.own {
            let unchanged = config::read_owned(&own.path).is_ok_and(|(bytes, _)| bytes == own.bytes);
            if !unchanged || fs::remove_file(&own.path).is_err() {
                failed(format!("domains.json is in use, but could not delete {}", own.path.display()))?;
            }
            after()?;
        }
        let store = Store::read(&path)?;
        Ok(Done {
            moved: self.switch.as_ref().map(|switch| switch.domains.len()),
            default_domain: store.default_domain().unwrap_or_default(),
            domains: store.domains().map(String::from).collect(),
            is_whole: is_whole(&backup),
            backup,
        })
    }

    /// Compare what each domain has in the backup with what it has in the new files, before anything is removed.
    /// If that is not the same, the old layout is in use again.
    fn check_written(&self, backup: &Path, path: &Path) -> Result<()> {
        let copy = |old: &Old| config::read_file(&self.copy_path(backup, old));
        let written = || self.check(&config::read_private(&self.env)?, &Store::read(path)?, copy);
        written().map_err(|error| {
            let undone = match fs::remove_file(path) {
                Ok(()) => "the old files are still in use".into(),
                Err(_) => format!("delete {} to use the old files again", path.display()),
            };
            about(error, format!("the new files are not right, and {undone}"))
        })
    }

    /// Where the copy of a file is in `backup`.
    fn copy_path(&self, backup: &Path, old: &Old) -> PathBuf {
        if old.path == self.env {
            backup.join(".env")
        } else {
            backup.join("domains").join(format!("{}.env", old.domain))
        }
    }

    /// Copy the old files to a new directory. It has its name only once it is complete.
    fn copy_files(&self) -> Result<PathBuf> {
        let directory = self.env.parent().unwrap_or(Path::new("/"));
        let partial = directory.join(PARTIAL);
        let copy = || {
            // Copies that a run left when it was stopped, never the only ones.
            if partial.is_dir() && !partial.is_symlink() {
                fs::remove_dir_all(&partial)?;
            }
            config::create_private_dir(&partial.join("domains"))?;
            for old in self.files() {
                let copy = self.copy_path(&partial, old);
                if old.path != self.env || !old.saved.iter().any(|(key, _)| config::is_named_token(key)) {
                    config::replace_file(&copy, &old.bytes)?;
                    continue;
                }
                // v0.8.0 refuses a file with named tokens, so the copy that replaces .env has none.
                config::replace_file(&copy, &config::without_settings(&old.bytes, config::is_named_token))?;
                config::replace_file(&partial.join(WITH_NAMES), &old.bytes)?;
            }
            let name = format!("backup-{}{}", timestamp(), if self.is_switch() { "" } else { REST });
            let names = std::iter::once(name.clone()).chain((2..).map(|number| format!("{name}-{number}")));
            let mut free = names.map(|name| directory.join(name)).filter(|path| !config::exists_or_link(path));
            let backup = free.next().expect("there are more numbers than directories");
            fs::rename(&partial, &backup).map(|()| backup)
        };
        copy().or_else(|_: std::io::Error| {
            let _ = fs::remove_dir_all(&partial);
            die(Problem::new(format!(
                "could not copy the old files to a backup in {}; {UNCHANGED}",
                directory.display()
            ))
            .next(" — ", "check file/directory permissions and disk space"))
        })
    }

    /// The newest backup of a run that stopped, if it has all that this removes. One with all of the old layout goes
    /// first, and before the switch only such a one will do.
    fn existing_backup(&self) -> Option<PathBuf> {
        let is_backup = |path: &PathBuf| {
            path.file_name().is_some_and(|name| name != PARTIAL && name.to_string_lossy().starts_with("backup-"))
        };
        let files = fs::read_dir(self.env.parent()?).ok()?;
        let mut backups: Vec<PathBuf> = files.filter_map(|file| Some(file.ok()?.path())).filter(is_backup).collect();
        backups.sort_by_key(|backup| (is_whole(backup), backup.clone()));
        let fits = |backup: &PathBuf| (is_whole(backup) || !self.is_switch()) && self.is_in(backup);
        backups.into_iter().rev().find(|backup| !self.is_empty() && fits(backup))
    }

    /// Whether each token in `.env` is in a file in `backup`, whatever its key is there. One that is not was set since.
    fn is_every_token_in(&self, backup: &Path) -> bool {
        let env = backup.join(".env");
        let own = domains::own_names(&env).unwrap_or_default();
        let own = own.iter().map(|name| backup.join("domains").join(format!("{name}.env")));
        let files = own.chain([env.clone(), backup.join(WITH_NAMES)]);
        let saved: Settings = files.filter_map(|path| config::read_file(&path).ok()).flatten().collect();
        let mut tokens = self.main.iter().flat_map(|main| &main.saved).filter(|(key, _)| config::is_secret(key));
        tokens.all(|(_, token)| {
            token.is_empty() || saved.iter().any(|(key, copy)| config::is_secret(key) && copy == token)
        })
    }

    /// Whether `backup` has every file in `domains/` as it is now, and what is in `.env`.
    fn is_in(&self, backup: &Path) -> bool {
        let same = |own: &Old| config::read_private(&self.copy_path(backup, own)).is_ok_and(|bytes| bytes == own.bytes);
        // One that was copied back has the files that it replaced, which the next way back would overwrite.
        if !self.own.iter().all(same) || config::exists_or_link(&backup.join("domains.json")) {
            return false;
        }
        let none = Old { path: self.env.clone(), domain: String::new(), bytes: Vec::new(), saved: Vec::new() };
        let now = self.main.as_ref().unwrap_or(&none);
        let copy = config::read_private(&backup.join(".env")).ok();
        let saved = copy.as_ref().and_then(|copy| config::parse(copy).ok()).unwrap_or_default();
        let is_same = |key: &str| config::value_of(&saved, key) == config::value_of(&now.saved, key);
        if !self.is_switch() {
            // The last step removes only settings from .env, and may have done that already.
            return self.cleaned.is_none() || config::domain_settings(&now.saved).into_iter().all(is_same);
        }
        // Only what the second step adds may be new, so that the backup is all of the old layout: named tokens, in
        // a file without a domain also shared ones, and the file itself if there was none.
        let copies = domains::own_names(&backup.join(".env")).map_or(0, |names| names.len());
        let without_tokens = |bytes: &[u8]| config::without_settings(bytes, config::is_secret);
        let rest = copy.as_deref().unwrap_or(config::SECRETS_TEMPLATE.as_bytes());
        let is_added = |key: &str| now.domain.is_empty() && config::value_of(&saved, key).is_empty();
        copies == self.own.len()
            && self.is_every_token_in(backup)
            && (copy.is_some() || copies > 0)
            && (self.main.is_none() || without_tokens(rest) == without_tokens(&now.bytes))
            && TOKEN_FIELDS.iter().all(|(_, shared)| is_same(shared) || is_added(shared))
    }
}

/// Whether this backup has all of the old layout, by its name.
fn is_whole(backup: &Path) -> bool {
    backup.file_name().is_some_and(|name| !name.to_string_lossy().contains(REST))
}

/// Add lines below a title, if there are any.
fn section(lines: &mut Vec<String>, title: &str, rows: Vec<String>) {
    if !rows.is_empty() {
        lines.push(format!("\n{title}"));
        lines.extend(rows.into_iter().map(|row| format!("  {row}")));
    }
}

/// The local time for a name, such as `20261231-235959`.
fn timestamp() -> String {
    let mut time: libc::time_t = 0;
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::time(&mut time);
        libc::localtime_r(&time, &mut local);
    }
    let (year, month) = (local.tm_year + 1900, local.tm_mon + 1);
    format!("{year:04}{month:02}{:02}-{:02}{:02}{:02}", local.tm_mday, local.tm_hour, local.tm_min, local.tm_sec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::{Answer, Scripted};
    use std::cell::Cell;
    use std::collections::{BTreeMap, BTreeSet};
    use std::os::unix::fs::PermissionsExt;

    const NO_DOMAIN: &str =
        "# mine\nDEST_EMAIL=none@example.net\nADDRESSES=hello\nCLOUDFLARE_API_TOKEN=one\nGDDY_PAT=pat\n";

    /// A directory with these private files, and the path of its `.env`.
    fn layout(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        for (name, body) in files {
            write(&directory.path().join(name), body);
        }
        let env = directory.path().join(".env");
        (directory, env)
    }

    fn write(path: &Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn file(domain: &str, tokens: [&str; 3]) -> String {
        let assigned: String =
            TOKEN_FIELDS.iter().zip(tokens).map(|((_, key), token)| format!("{key}={token}\n")).collect();
        format!("DOMAIN={domain}\nDEST_EMAIL='{domain}@example.net'\nADDRESSES='hello, contact'\n{assigned}")
    }

    /// Every kind of token: shared by all, missing in some, and different. A file without `DOMAIN`, one that is not
    /// used, every setting, and one with little.
    fn mixed() -> Vec<(&'static str, String)> {
        let (zone, account) = ("a".repeat(32), "b".repeat(32));
        let settings = format!(
            "NOTIFY_FROM=alerts\nSAVED_INBOXES='hello@a.com:x@example.net,y@example.net contact@a.com:x@example.net'\n\
             REGISTRAR=godaddy\nGDDY_ENV=ote\nCF_ZONE_ID={zone}\nCF_ACCOUNT_ID={account}\nDRY_RUN=1\n"
        );
        vec![
            (".env", format!("# mine\n{}{settings}", file("A.com", ["one", "send", ""]))),
            ("domains/a.com.env", file("a.com", ["unused", "unused", "unused"])),
            ("domains/b.org.env", file("b.org", ["one", "", "pat"])),
            ("domains/c.net.env", file("", ["two", "send", "pat"]).replace("'@example.net'", "c@example.net")),
            ("domains/d.net.env", "ADDRESSES=\nGDDY_ENV=\nCLOUDFLARE_API_TOKEN=one\n".into()),
        ]
    }

    fn old_layout(files: &[(&'static str, String)]) -> (tempfile::TempDir, PathBuf) {
        layout(&files.iter().map(|(name, body)| (*name, body.as_str())).collect::<Vec<_>>())
    }

    /// The settings and tokens of a domain as commands find them, without the environment.
    fn used(env: &Path, domain: &str) -> Vec<String> {
        let path = config::home_path_in(env, domain);
        let config = match config::store_beside(env).unwrap().filter(|_| path == env) {
            Some(_) => Config::saved_in_split(path, domain).unwrap(),
            None => Config::of_file(config::read_file(&path).unwrap(), domain),
        };
        config.validate().unwrap();
        let value = |key: &str| if key == "ADDRESSES" { config.addresses().join(",") } else { config.get(key).into() };
        KEYS.iter().filter(|key| **key != "DRY_RUN").map(|key| format!("{key}={}", value(key))).collect()
    }

    /// Every file below a directory with its content, without backups.
    fn tree(directory: &Path) -> BTreeMap<PathBuf, String> {
        let mut files = BTreeMap::new();
        for entry in fs::read_dir(directory).unwrap().map(|entry| entry.unwrap().path()) {
            let name = PathBuf::from(entry.file_name().unwrap());
            if entry.is_dir() && !name.to_string_lossy().starts_with("backup-") {
                files.extend(tree(&entry).into_iter().map(|(path, body)| (name.join(path), body)));
            } else if entry.is_file() {
                files.insert(name, fs::read_to_string(&entry).unwrap());
            }
        }
        files
    }

    fn backups(env: &Path) -> Vec<PathBuf> {
        let entries = fs::read_dir(env.parent().unwrap()).unwrap().map(|entry| entry.unwrap().path());
        entries.filter(|path| path.file_name().unwrap().to_string_lossy().starts_with("backup-")).collect()
    }

    fn migrate(env: &Path) -> Done {
        plan(env).unwrap().apply(None, &mut || Ok(())).ok().unwrap()
    }

    fn message<T>(result: Result<T>) -> String {
        match result {
            Err(error) => error.problem().unwrap().message.clone(),
            Ok(_) => panic!("expected an error"),
        }
    }

    #[test]
    fn every_domain_keeps_its_settings_and_tokens() {
        let (_directory, env) = old_layout(&mixed());
        let domains = ["a.com", "b.org", "c.net", "d.net"];
        let before = domains.map(|domain| used(&env, domain));
        assert_ne!(before[0], before[1]);
        let done = migrate(&env);
        assert_eq!((done.moved, done.default_domain.as_deref()), (Some(4), Some("a.com")));
        assert_eq!(done.domains, domains);
        assert_eq!(domains.map(|domain| used(&env, domain)), before);
        assert_eq!(
            tree(env.parent().unwrap())[Path::new(".env")],
            "# mine\nCLOUDFLARE_API_TOKEN=one\nGDDY_PAT=\nCF_SENDING_TOKEN__A_COM='send'\nGDDY_PAT__B_ORG='pat'\n\
             CLOUDFLARE_API_TOKEN__C_NET='two'\n"
        );
    }

    #[test]
    fn a_run_can_stop_after_every_change_and_the_next_one_finishes() {
        let no_default = vec![
            ("domains/b.org.env", file("b.org", ["two", "send", "pat"])),
            ("domains/c.net.env", file("c.net", ["one", "send", ""])),
            ("domains/e.net.env", file("e.net", ["two", "", ""])),
        ];
        let mut no_domain = no_default.clone();
        no_domain.push((".env", NO_DOMAIN.into()));
        // Each file, and the four steps; without a default file, there is nothing to clean.
        for (files, changes) in [(mixed(), 4 + 4), (no_default, 3 + 3), (no_domain, 4 + 3)] {
            let (directory, env) = old_layout(&files);
            let original = tree(directory.path());
            let done = migrate(&env);
            let (after, domains) = (tree(directory.path()), done.domains);
            for stops in 0..=changes {
                let (directory, env) = old_layout(&files);
                let before: Vec<_> = domains.iter().map(|domain| used(&env, domain)).collect();
                let left = Cell::new(stops);
                let mut stop = || {
                    left.set(left.get() - 1);
                    if left.get() < 0 {
                        die("stopped")
                    } else {
                        Ok(())
                    }
                };
                let stopped = plan(&env).unwrap().apply(None, &mut stop).is_err();
                assert_eq!(stopped, stops < changes);
                let next = plan(&env).unwrap();
                // Until .env is cleaned, a domain without a token can use one that is still there for the old layout.
                let is_between = !next.is_switch() && next.cleaned.is_some();
                for (domain, before) in domains.iter().zip(&before) {
                    let now = used(&env, domain);
                    let mut differs = now.iter().zip(before).filter(|(now, before)| now != before);
                    assert!(
                        differs.all(|(_, before)| is_between && before.ends_with('=')),
                        "{stops} {domain}: {now:?}"
                    );
                }
                assert!(
                    next.changed.iter().all(|line| line.contains("domains/a.com.env")),
                    "{stops} {:?}",
                    next.changed
                );
                if !next.is_empty() {
                    let done = next.apply(None, &mut || Ok(())).ok().unwrap();
                    assert!(done.is_whole);
                    assert_eq!(backups(&env), [done.backup], "{stops}");
                }
                assert_eq!(tree(directory.path()), after, "{stops}");
                // The first backup is all of the old layout, without a named token.
                assert_eq!(tree(&backups(&env)[0]), original, "{stops}");
                assert!(plan(&env).unwrap().is_empty(), "{stops}");
            }
        }
    }

    #[test]
    fn finishing_keeps_what_was_changed_since_the_switch() {
        let (_directory, env) = old_layout(&mixed());
        let calls = Cell::new(0);
        let mut stop = || {
            calls.set(calls.get() + 1);
            if calls.get() == 3 {
                die("stopped")
            } else {
                Ok(())
            }
        };
        assert_eq!(message(plan(&env).unwrap().apply(None, &mut stop)), "stopped");
        config::change_store(&env, "", |store| {
            let mut record = store.record("b.org")?.unwrap();
            record.set("DEST_EMAIL", "new@example.net");
            store.put("b.org", &record)?;
            store.add("new.net", &Record::default())
        })
        .unwrap();
        // A new shared token, and an old cmail that saved a file for another domain.
        config::set_token(&env, "GDDY_PAT", None, None, "new").unwrap();
        config::set_token(&env, "CF_SENDING_TOKEN", None, None, "changed").unwrap();
        write(&config::domain_path(&env, "later.net").unwrap(), &file("later.net", ["one", "", ""]));
        let plan = plan(&env).unwrap();
        assert!(plan
            .lines("", "")
            .contains(&"  domains/later.net.env, because later.net is not in domains.json and uses it".into()));
        let done = plan.apply(None, &mut || Ok(())).ok().unwrap();
        assert_eq!((done.moved, done.is_whole), (None, true));
        assert!(used(&env, "b.org").contains(&"DEST_EMAIL=new@example.net".to_string()));
        let saved = config::read_file(&env).unwrap();
        assert_eq!(["GDDY_PAT", "CF_SENDING_TOKEN"].map(|key| config::value_of(&saved, key)), ["new", "changed"]);
        let left: Vec<_> = tree(env.parent().unwrap()).into_keys().collect();
        assert_eq!(left, [".env", "domains/later.net.env", "domains.json"].map(PathBuf::from));
    }

    #[test]
    fn settings_for_a_domain_that_is_not_in_domains_json_are_not_removed() {
        let store = r#"{"version": 1, "domains": {"a.com": {}}}"#;
        let (directory, env) = layout(&[(".env", &file("new.org", ["one", "", ""])), ("domains.json", store)]);
        let before = tree(directory.path());
        let left = plan(&env).unwrap();
        assert!(left.is_empty());
        assert!(left
            .lines("", "")
            .contains(&"  DOMAIN, DEST_EMAIL, ADDRESSES in .env, because new.org is not in domains.json".into()));
        assert_eq!(tree(directory.path()), before);
        // What an old cmail saved for one that is there goes to a backup of its own.
        write(&env, &file("a.com", ["one", "", ""]));
        write(&config::domain_path(&env, "a.com").unwrap(), "not a configuration");
        let done = migrate(&env);
        assert_eq!((done.moved, done.is_whole), (None, false));
        assert_eq!(fs::read_to_string(done.backup.join("domains/a.com.env")).unwrap(), "not a configuration");
        assert_eq!(tree(directory.path()).into_keys().collect::<Vec<_>>(), [".env", "domains.json"].map(PathBuf::from));
        assert_eq!(used(&env, "a.com")[5], "CLOUDFLARE_API_TOKEN=one");
    }

    #[test]
    fn a_backup_of_leftovers_is_never_offered_to_restore_the_old_layout() {
        let (_directory, env) = old_layout(&mixed());
        let first = migrate(&env);
        assert!(first.is_whole);
        // An old cmail saves a setting in .env, again after it was cleaned.
        let leave = || write(&env, &format!("{}DEST_EMAIL=new@example.net\n", fs::read_to_string(&env).unwrap()));
        leave();
        let second = migrate(&env);
        leave();
        let third = migrate(&env);
        assert_eq!((second.is_whole, third.is_whole), (false, false));
        assert_eq!(second.backup, third.backup);
        assert_ne!(first.backup, second.backup);
        // A run that stops once it has made such a backup.
        write(&config::domain_path(&env, "b.org").unwrap(), "DEST_EMAIL=old@example.net\n");
        assert!(plan(&env).unwrap().apply(None, &mut || die("stopped")).is_err());
        assert_eq!(backups(&env).len(), 3);
        assert!(!migrate(&env).is_whole);
        assert_eq!(backups(&env).len(), 3);
        // Nor is it one for the old layout.
        fs::remove_file(env.with_file_name("domains.json")).unwrap();
        write(&env, "DEST_EMAIL=new@example.net\n");
        assert_eq!(plan(&env).unwrap().backup, None);
    }

    #[test]
    fn a_backup_without_a_token_that_was_added_since_is_not_used_again() {
        let own = ("domains/b.org.env", file("b.org", ["two", "", ""]));
        let (_directory, env) =
            old_layout(&[own, (".env", "DEST_EMAIL=me@example.net\nCLOUDFLARE_API_TOKEN=\n".into())]);
        let first = plan(&env).unwrap().copy_files().ok().unwrap();
        // The second step adds this one.
        write(&env, "DEST_EMAIL=me@example.net\nCLOUDFLARE_API_TOKEN=two\n");
        assert_eq!(plan(&env).unwrap().backup, Some(first.clone()));
        write(&env, "DEST_EMAIL=me@example.net\nCLOUDFLARE_API_TOKEN=two\nCF_SENDING_TOKEN__CLIENT=named\n");
        assert_eq!(plan(&env).unwrap().backup, None);
        write(&env, "DEST_EMAIL=me@example.net\nCLOUDFLARE_API_TOKEN=nine\nCF_SENDING_TOKEN__CLIENT=named\n");
        let backup = migrate(&env).backup;
        assert_ne!(backup, first);
        let copy = |name: &str| fs::read_to_string(backup.join(name)).unwrap();
        assert_eq!(copy(".env"), "DEST_EMAIL=me@example.net\nCLOUDFLARE_API_TOKEN=nine\n");
        // Named tokens, which v0.8.0 refuses, are not lost either.
        assert!(copy(WITH_NAMES).contains("CF_SENDING_TOKEN__CLIENT=named"));
    }

    #[test]
    fn a_shared_token_that_was_set_after_env_was_cleaned_stays() {
        let files = [(".env", file("a.com", ["one", "", ""])), ("domains/b.org.env", file("b.org", ["", "", ""]))];
        let (_directory, env) = old_layout(&files);
        let calls = Cell::new(0);
        let mut stop = || {
            calls.set(calls.get() + 1);
            if calls.get() == 4 {
                die("stopped")
            } else {
                Ok(())
            }
        };
        assert_eq!(message(plan(&env).unwrap().apply(None, &mut stop)), "stopped");
        assert!(used(&env, "b.org").contains(&"CLOUDFLARE_API_TOKEN=".to_string()));
        config::set_token(&env, "CLOUDFLARE_API_TOKEN", None, None, "one").unwrap();
        migrate(&env);
        assert!(used(&env, "b.org").contains(&"CLOUDFLARE_API_TOKEN=one".to_string()));
        assert!(plan(&env).unwrap().is_empty());
        // A default file with only tokens looks the same before it is cleaned.
        let tokens_only = [(".env", "CLOUDFLARE_API_TOKEN=one\n".to_string()), files[1].clone()];
        let (_directory, env) = old_layout(&tokens_only);
        calls.set(1);
        assert_eq!(message(plan(&env).unwrap().apply(None, &mut stop)), "stopped");
        assert!(config::store_beside(&env).unwrap().is_some());
        migrate(&env);
        assert!(used(&env, "b.org").contains(&"CLOUDFLARE_API_TOKEN=".to_string()));
    }

    #[test]
    fn a_change_in_a_file_that_is_not_used_any_more_is_named() {
        let (_directory, env) = old_layout(&mixed());
        let files = tree(env.parent().unwrap());
        migrate(&env);
        let own = config::domain_path(&env, "b.org").unwrap();
        let body = &files[Path::new("domains/b.org.env")];
        write(&own, body);
        assert!(plan(&env).unwrap().changed.is_empty());
        write(&own, &body.replace("b.org@example.net", "new@example.net").replace("one", "new"));
        let shown = plan(&env).unwrap().lines("", "").join("\n");
        let line =
            "DEST_EMAIL, CLOUDFLARE_API_TOKEN in domains/b.org.env, because domains.json has other settings for b.org";
        assert!(shown.contains(&format!("Only in the backup:\n  {line}\n")), "{shown}");
        assert!(!shown.contains("new"), "{shown}");
        migrate(&env);
        write(&env, &format!("{}DEST_EMAIL=new@example.net\n", fs::read_to_string(&env).unwrap()));
        let shown = plan(&env).unwrap().lines("", "").join("\n");
        assert!(shown.contains("Only in the backup:\n  DEST_EMAIL in .env, which is for no domain\n"), "{shown}");
    }

    #[test]
    fn a_leftover_file_with_only_a_token_has_no_settings_in_the_backup() {
        let (_directory, env) = old_layout(&mixed());
        migrate(&env);
        // An old cmail that saves a token writes only these.
        let cleaned = fs::read_to_string(&env).unwrap();
        write(&env, &format!("{cleaned}CF_ZONE_ID=\nDOMAIN=b.org\n"));
        let shown = plan(&env).unwrap().lines("", "").join("\n");
        assert!(shown.contains("Remove from .env: DOMAIN") && !shown.contains("Only in the backup"), "{shown}");
        write(&env, &cleaned);
        let own = config::domain_path(&env, "b.org").unwrap();
        write(&own, "DOMAIN=b.org\nCF_ZONE_ID=\nCLOUDFLARE_API_TOKEN=new\n");
        let shown = plan(&env).unwrap().lines("", "").join("\n");
        let line = "CLOUDFLARE_API_TOKEN in domains/b.org.env, because domains.json has other settings for b.org";
        assert!(shown.contains(&format!("Only in the backup:\n  {line}\n")), "{shown}");
    }

    #[test]
    fn a_shared_token_stays_when_a_leftover_file_cannot_be_read() {
        let store = r#"{"version": 1, "domains": {"a.com": {"token": "a_com"}, "b.org": {}}}"#;
        let tokens = "CLOUDFLARE_API_TOKEN=one\nCLOUDFLARE_API_TOKEN__A_COM=one\n";
        for (body, left) in [("DOMAIN=b.org\n", "CLOUDFLARE_API_TOKEN__A_COM=one\n"), ("not valid", tokens)] {
            let main = format!("DOMAIN=a.com\n{tokens}");
            let (_directory, env) = layout(&[(".env", &main), ("domains.json", store), ("domains/b.org.env", body)]);
            migrate(&env);
            assert_eq!(fs::read_to_string(&env).unwrap(), left);
        }
    }

    #[test]
    fn a_change_after_the_plan_was_shown_stops_before_any_change() {
        let changes: [&dyn Fn(&Path); 4] = [
            &|env| write(env, &file("a.com", ["other", "", ""])),
            &|env| fs::remove_file(config::domain_path(env, "b.org").unwrap()).unwrap(),
            &|env| write(&config::domain_path(env, "z.org").unwrap(), &file("z.org", ["one", "", ""])),
            &|env| write(&env.with_file_name("domains.json"), r#"{"version": 1}"#),
        ];
        for change in changes {
            let (directory, env) = old_layout(&mixed());
            let shown = plan(&env).unwrap();
            change(&env);
            let before = tree(directory.path());
            let error = message(shown.apply(None, &mut || Ok(())));
            assert_eq!(error, "the configuration files are not as planned any more; nothing was changed");
            assert_eq!((tree(directory.path()), backups(&env)), (before, Vec::new()));
        }
    }

    #[test]
    fn new_files_that_are_not_right_are_not_used() {
        let (directory, env) = old_layout(&mixed());
        let before = tree(directory.path());
        let plan = plan(&env).unwrap();
        let backup = plan.copy_files().ok().unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&backup), mode(&backup.join("domains")), mode(&backup.join(".env"))), (0o700, 0o700, 0o600));
        assert_eq!(tree(&backup), before);
        let switch = plan.switch.as_ref().unwrap();
        write(&env, std::str::from_utf8(&switch.env).unwrap());
        let path = env.with_file_name("domains.json");
        let mut store = switch.store.clone();
        store.write(&path).unwrap();
        plan.check_written(&backup, &path).unwrap();
        for (key, value) in [("DEST_EMAIL", "other@example.net"), ("ADDRESSES", "hello"), ("GDDY_ENV", "ote")] {
            let mut record = switch.store.record("b.org").unwrap().unwrap();
            record.set(key, value);
            store.put("b.org", &record).unwrap();
            store.write(&path).unwrap();
            let error = message(plan.check_written(&backup, &path));
            assert_eq!(
                error,
                format!("the new files are not right, and the old files are still in use: b.org would not have the same {key} as before")
            );
            assert!(!path.exists());
        }
        // A token that a domain did not have counts too.
        store.put("b.org", &switch.store.record("b.org").unwrap().unwrap()).unwrap();
        let mut record = store.record("d.net").unwrap().unwrap();
        record.use_token("GDDY_PAT", "b_org");
        store.put("d.net", &record).unwrap();
        store.write(&path).unwrap();
        assert!(
            message(plan.check_written(&backup, &path)).ends_with("d.net would not have the same GDDY_PAT as before")
        );
    }

    #[test]
    fn the_token_in_most_files_is_shared_when_the_default_file_has_none() {
        let own = [("domains/a.com.env", "one"), ("domains/b.org.env", "two"), ("domains/c.net.env", "two")];
        let own = own.map(|(name, token)| (name, format!("CLOUDFLARE_API_TOKEN={token}\n")));
        for main in [None, Some("DEST_EMAIL=me@example.net\n")] {
            let mut files = own.to_vec();
            files.extend(main.map(|body| (".env", body.to_string())));
            let (_directory, env) = old_layout(&files);
            migrate(&env);
            let saved = config::read_file(&env).unwrap();
            assert_eq!(config::value_of(&saved, "CLOUDFLARE_API_TOKEN"), "two");
            assert_eq!(config::value_of(&saved, "CLOUDFLARE_API_TOKEN__A_COM"), "one");
            assert_eq!(saved.iter().filter(|(_, token)| !token.is_empty()).count(), 2);
        }
    }

    #[test]
    fn a_token_of_a_default_file_without_a_domain_is_kept() {
        let own = [("domains/b.org.env", file("b.org", ["one", "send", ""])), (".env", NO_DOMAIN.to_string())];
        let (_directory, env) = old_layout(&own);
        let shown = plan(&env).unwrap().lines("", "").join("\n");
        assert!(shown.contains("GDDY_PAT in .env becomes GDDY_PAT__DEFAULT, which no domain uses"), "{shown}");
        assert!(shown.contains("There is no shared GDDY_PAT, because these domains have none: b.org"), "{shown}");
        assert!(shown.contains("DEST_EMAIL, ADDRESSES in .env, which is for no domain"), "{shown}");
        // A domain that has the same one gives it its name.
        write(&config::domain_path(&env, "c.net").unwrap(), &file("c.net", ["one", "send", "pat"]));
        let shown = plan(&env).unwrap().lines("", "").join("\n");
        assert!(shown.contains("\nGDDY_PAT in .env becomes GDDY_PAT__C_NET\n"), "{shown}");
        fs::remove_file(config::domain_path(&env, "c.net").unwrap()).unwrap();
        migrate(&env);
        assert_eq!(
            fs::read_to_string(&env).unwrap(),
            "# mine\nCLOUDFLARE_API_TOKEN=one\nCF_SENDING_TOKEN='send'\nGDDY_PAT__DEFAULT='pat'\n"
        );
    }

    #[test]
    fn the_user_chooses_a_default_domain_only_when_no_file_has_one() {
        let two = || {
            vec![
                ("domains/a.com.env", file("a.com", ["one", "", ""])),
                ("domains/b.org.env", file("b.org", ["one", "", ""])),
            ]
        };
        let question =
            "choose: Which domain is the default, for commands that name none? [a.com | b.org | no default domain]";
        let confirm = "confirm: Change the configuration files like this? Nothing changes at Cloudflare.";
        let mut with_main = two();
        with_main.push((".env", file("c.net", ["one", "", ""])));
        for (files, answers, asked, default) in [
            (two(), vec![Answer::Pick(1), Answer::Yes], vec![question, confirm], Some(Some("b.org"))),
            (two(), vec![Answer::Pick(2), Answer::Yes], vec![question, confirm], Some(None)),
            (two(), vec![Answer::Pick(0), Answer::No], vec![question, confirm], None),
            (two(), vec![], vec![question], None),
            (two()[..1].to_vec(), vec![Answer::Yes], vec![confirm], Some(None)),
            (with_main, vec![Answer::Yes], vec![confirm], Some(Some("c.net"))),
        ] {
            let (directory, env) = old_layout(&files);
            let before = tree(directory.path());
            let user = Scripted::new(answers);
            let done = plan(&env).unwrap().run(&Context::new(&user), false);
            assert_eq!(user.transcript(), asked);
            match default {
                Some(default) => assert_eq!(done.ok().unwrap().default_domain.as_deref(), default),
                None => {
                    assert_eq!(message(done), "cancelled — nothing was changed");
                    assert_eq!((tree(directory.path()), backups(&env)), (before, Vec::new()));
                }
            }
        }
        let (_directory, env) = old_layout(&two());
        let nobody = Scripted::new([]);
        let done = plan(&env).unwrap().run(&Context::new(&nobody), true).ok().unwrap();
        assert_eq!((done.default_domain, nobody.transcript()), (None, Vec::new()));
    }

    #[test]
    fn a_backup_is_used_again_only_if_it_has_all_of_the_old_layout() {
        let (_directory, env) = old_layout(&mixed());
        let first = plan(&env).unwrap().copy_files().ok().unwrap();
        assert_eq!(plan(&env).unwrap().backup, Some(first.clone()));
        let original = fs::read_to_string(&env).unwrap();
        let own = config::domain_path(&env, "b.org").unwrap();
        let own_body = fs::read_to_string(&own).unwrap();
        for body in ["DEST_EMAIL=new@example.net", "CF_SENDING_TOKEN=new", "# a comment"] {
            let key = body.split('=').next().unwrap();
            let kept: Vec<&str> = original.lines().filter(|line| !line.starts_with(key)).collect();
            write(&env, &format!("{}\n{body}\n", kept.join("\n")));
            assert_eq!(plan(&env).unwrap().backup, None, "{body}");
        }
        write(&env, &original);
        write(&own, &own_body.replace("pat", "new"));
        assert_eq!(plan(&env).unwrap().backup, None);
        write(&own, &own_body);
        fs::remove_file(config::domain_path(&env, "c.net").unwrap()).unwrap();
        assert_eq!(plan(&env).unwrap().backup, None);
        // A second one, and what a stopped copy left, do not get in the way.
        fs::create_dir_all(env.with_file_name(PARTIAL).join("domains")).unwrap();
        let second = migrate(&env).backup;
        assert_eq!(backups(&env).into_iter().collect::<BTreeSet<_>>(), BTreeSet::from([first, second]));
    }
}
