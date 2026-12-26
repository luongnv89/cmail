//! The domains the app works on, and where the settings of each one are.
//!
//! [`Home`] is what the app was opened on, with every configured domain: a screen that shows them all takes it.
//! [`Site`] is one domain and the place of its settings: a screen for one domain takes that, and a change keeps the
//! one it was started on. The name of a domain comes from `cmail domains list`, from the settings or from the
//! user, never from the name of a file, so a screen works the same with `domains.json` and with a file for each
//! domain.
//!
//! Nothing here reads the environment: exported settings do not count in the app.

use cmail::config::{self, Config, Place, Source};
use cmail::domains::{self, Entry};
use cmail::error::{die, Result};
use cmail::forward::quoted;
use cmail::program::Program;
use std::path::{Path, PathBuf};

/// What the app was opened on: the file given with --config, or the default one, and the domains configured there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Home {
    file: PathBuf,
    /// The file was given, so a fresh start creates only that one.
    chosen: bool,
    /// The domain selected in the sidebar, by name, as its settings can move to `domains.json`. None for all of them,
    /// or while there is none.
    selected: Option<String>,
}

/// One domain, by name, and where its settings are.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Site {
    /// Lowercase; empty while the app's file has no valid domain yet.
    domain: String,
    place: Place,
}

impl From<PathBuf> for Home {
    /// The file that the user chose.
    fn from(file: PathBuf) -> Home {
        Home { file, chosen: true, selected: None }
    }
}

impl Home {
    /// The `chosen` file, else the default one.
    pub fn new(chosen: Option<PathBuf>) -> Home {
        chosen.map_or_else(|| Home { file: config::default_path(), chosen: false, selected: None }, Home::from)
    }

    /// The app's file. With `domains.json` beside it, it holds only the tokens.
    pub fn file(&self) -> &Path {
        &self.file
    }

    /// The domain selected in the sidebar.
    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Select a configured domain, or all of them.
    pub fn select(&mut self, domain: Option<String>) {
        self.selected = domain;
    }

    /// Whether setup of `site` may create `domains.json` for a first domain, as `cmail setup` decides it: only on
    /// the default file, never on a file that a domain has beside it.
    pub fn may_start(&self, site: &Site) -> bool {
        !self.chosen && site.file() == config::default_path()
    }

    /// Every configured domain, as `cmail domains list` lists them. The path of a file whose domain has moved to
    /// `domains.json` stands for that domain only.
    pub fn entries(&self) -> Result<Vec<Entry>> {
        match Place::at(&self.file)? {
            Place::Split { env, domain: Some(domain) } => {
                let mut entries = domains::list(&env)?;
                entries.retain(|entry| entry.is_record() && entry.domain == domain);
                Ok(entries)
            }
            _ => domains::list(&self.file),
        }
    }

    /// The domain of the screens that show one: the one selected, else [`Home::own_site`].
    pub fn site(&self) -> Result<Site> {
        self.selected.as_ref().map_or_else(|| self.own_site(), |domain| Ok(self.site_of(domain)))
    }

    /// The domain that commands use without one: the one that the app's file is for, else the default or the only
    /// one in `domains.json`. Its name is empty when there is none yet. An error lists the domains when
    /// `domains.json` has several and no default.
    fn own_site(&self) -> Result<Site> {
        match Place::at(&self.file)? {
            Place::File(path) => {
                let saved = Config::saved(path.clone()).map(|saved| saved.get("DOMAIN").to_string());
                let domain = saved.ok().filter(|domain| config::domain_valid(domain)).unwrap_or_default();
                Ok(Site { domain, place: Place::File(path) })
            }
            Place::Split { env, domain: Some(domain) } => Ok(Site::in_split(env, domain)),
            Place::Split { env, domain: None } => {
                let implied = config::store_beside(&env)?.map_or(Ok(None), |store| store.implied_domain())?;
                Ok(Site::in_split(env, implied.unwrap_or_default()))
            }
        }
    }

    /// [`Home::site`], else the app's file for no domain.
    pub fn site_if_any(&self) -> Site {
        self.site().unwrap_or_else(|_| self.shared())
    }

    /// [`Home::site_if_any`], whichever domain is selected.
    pub fn own_site_if_any(&self) -> Site {
        self.own_site().unwrap_or_else(|_| self.shared())
    }

    /// The app's file for no domain: with `domains.json`, the shared tokens.
    pub fn shared(&self) -> Site {
        let place = Place::at(&self.file).unwrap_or_else(|_| Place::File(self.file.clone()));
        Site { domain: String::new(), place }
    }

    /// `site` after a change to its settings: DOMAIN in the app's own file can name another domain now, and an import can
    /// have added the first one.
    pub fn after_change(&self, site: &Site) -> Site {
        let own = self.own_site_if_any();
        let was_in_own_file = !site.is_split() && own.file() == site.file();
        if !site.domain.is_empty() && !was_in_own_file {
            return site.clone();
        }
        // An import can also have added files beside an app's file that does not exist: the first of them goes on. A
        // domain whose file is gone has no other name.
        if site.domain.is_empty() && !config::exists_or_link(&own.settings_path()) {
            if let Some(first) = self.entries().ok().as_ref().and_then(|entries| entries.first()) {
                return first.into();
            }
        }
        own
    }

    /// Whether the Settings screen edits the settings of `site`: those of the domain it shows, or the app's own file
    /// while that is for no domain yet.
    pub fn is_on_settings(&self, site: &Site) -> bool {
        let is_empty_file = |shown: &Site| shown.domain.is_empty() && !shown.is_split() && shown.place == site.place;
        self.site().is_ok_and(|shown| shown == *site || is_empty_file(&shown))
    }

    /// The domain that the app's file is for, by itself. None when it is for none, or for those in `domains.json`.
    pub fn own_domain(&self) -> Option<String> {
        match Place::at(&self.file).ok()? {
            Place::Split { domain, .. } => domain,
            Place::File(_) => Some(self.own_site().ok()?.domain).filter(|domain| !domain.is_empty()),
        }
    }

    /// The domain named `domain`, configured or not, where `cmail --domain` finds its settings or would put them.
    pub fn site_of(&self, domain: &str) -> Site {
        let domain = domain.to_ascii_lowercase();
        let path = config::home_path_in(&self.file, &domain);
        match Place::at(&path) {
            Ok(Place::Split { env, .. }) => Site::in_split(env, domain),
            _ => Site { domain, place: Place::File(path) },
        }
    }
}

impl From<&Entry> for Site {
    fn from(entry: &Entry) -> Site {
        Site { domain: entry.domain.clone(), place: entry.place.clone() }
    }
}

impl Site {
    fn in_split(env: PathBuf, domain: String) -> Site {
        let of_place = Some(domain.clone()).filter(|domain| !domain.is_empty());
        Site { domain, place: Place::Split { env, domain: of_place } }
    }

    pub fn domain(&self) -> &str {
        &self.domain
    }

    /// How the window names it: by its file while it has no domain name.
    pub fn name(&self) -> String {
        if self.domain.is_empty() {
            self.file().display().to_string()
        } else {
            self.domain.clone()
        }
    }

    /// Whether the settings are in `domains.json`, with the tokens apart in `.env`.
    pub fn is_split(&self) -> bool {
        matches!(self.place, Place::Split { .. })
    }

    /// The file with the tokens, and in a single file every setting.
    pub fn file(&self) -> &Path {
        self.place.path()
    }

    /// The file with the settings of the domain.
    pub fn settings_path(&self) -> PathBuf {
        self.place.settings_path()
    }

    /// An error when the settings are not where they were when this was made, such as after `cmail config migrate`:
    /// a token that was this domain's own can be shared by then.
    pub fn check_place(&self) -> Result<()> {
        let is_split = matches!(Place::at(self.file())?, Place::Split { .. });
        if is_split == self.is_split() {
            return Ok(());
        }
        die("another program has moved the settings; nothing was saved — press Reload first")
    }

    /// What is saved for the domain, with defaults but without the environment.
    pub fn config(&self) -> Result<Config> {
        match &self.place {
            Place::File(path) => Config::saved(path.clone()),
            Place::Split { env, .. } => Config::saved_in_split(env.clone(), &self.domain),
        }
    }

    /// What a core operation on the domain loads its settings from.
    pub fn source(&self) -> Source {
        let domain = Some(self.domain.clone()).filter(|domain| !domain.is_empty());
        Source { path: self.file().to_path_buf(), domain }
    }

    /// How the core's messages name cmail: with this file and, when the file does not tell it, this domain, so that
    /// a command they give works in a terminal.
    pub fn program(&self) -> Program {
        let (name, path) = (program(self.file()), self.file().to_path_buf());
        let domain = self.source().domain;
        match &self.place {
            Place::File(path) if *path == config::default_path() => name.into(),
            Place::File(_) => Program::for_file(name, path, domain.as_deref(), None),
            Place::Split { .. } => {
                let shown = domain.as_deref().unwrap_or("DOMAIN"); // for the user to fill in
                Program::for_split(format!("{name} --domain {shown}"), name, path, domain)
            }
        }
    }
}

/// How cmail is named to run on the file at `path`.
pub(crate) fn program(path: &Path) -> String {
    if path == config::default_path() {
        return "cmail".into();
    }
    format!("cmail --config {}", quoted(&path.display().to_string()))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::runner::describe;
    use crate::tests::{environment, TempDir};
    use serde_json::json;

    /// Write a private file in `directory`; its path.
    pub fn private(directory: &TempDir, name: &str, text: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = directory.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        path
    }

    /// The split layout with `tokens` in `.env` and `store` as `domains.json`; the path of its `.env`.
    pub fn split(directory: &TempDir, tokens: &str, store: &serde_json::Value) -> PathBuf {
        private(directory, "domains.json", &store.to_string());
        private(directory, ".env", tokens)
    }

    /// The domain that the app shows once it is opened on the file at `path`.
    pub fn site(path: impl Into<PathBuf>) -> Site {
        Home::from(path.into()).site().unwrap()
    }

    #[test]
    fn hints_name_cmail_with_the_file_unless_it_is_the_default() {
        let _environment = environment();
        assert_eq!(program(&config::default_path()), "cmail");
        let path = Path::new("/home/me/Zoë's \"mail\"/<b>.env");
        assert_eq!(program(path), r#"cmail --config '/home/me/Zoë'\''s "mail"/<b>.env'"#);
    }

    /// A store with example.com and example.org, and `default` if it is not empty.
    fn two(default: &str) -> serde_json::Value {
        let record = |inbox: &str| json!({"destination": inbox, "addresses": ["hello"]});
        let domains = json!({"example.com": record("com@example.net"), "example.org": record("org@example.net")});
        match default {
            "" => json!({"version": 1, "domains": domains}),
            default => json!({"version": 1, "default": default, "domains": domains}),
        }
    }

    #[test]
    fn a_screen_for_one_domain_gets_the_one_the_file_is_for_or_the_default_one() {
        let _environment = environment();
        for (text, domain) in [("DOMAIN=Example.com\n", "example.com"), ("DOMAIN=not a domain\n", ""), ("", "")] {
            let directory = TempDir::new();
            assert_eq!(site(directory.config(text)).domain(), domain, "{text:?}");
        }
        assert_eq!(site("/does/not/exist/cmail.env").domain(), "");
        let none = json!({"version": 1, "domains": {}});
        let only = json!({"version": 1, "domains": {"example.net": {}}});
        for (store, domain, inbox) in
            [(two("example.org"), "example.org", "org@example.net"), (only, "example.net", ""), (none, "", "")]
        {
            let directory = TempDir::new();
            let shown = site(split(&directory, "CLOUDFLARE_API_TOKEN=shared\n", &store));
            assert_eq!((shown.domain(), shown.is_split()), (domain, true));
            let config = shown.config().unwrap();
            assert_eq!((config.get("DEST_EMAIL"), config.get("CLOUDFLARE_API_TOKEN")), (inbox, "shared"), "{store}");
        }
        // Nothing says which one: the error lists them, and the Settings screen still has the shared tokens.
        let directory = TempDir::new();
        let home = Home::from(split(&directory, "CLOUDFLARE_API_TOKEN=shared\n", &two("")));
        let error = describe(&home.site().unwrap_err());
        assert_eq!(
            error,
            "the domain is required, because domains.json has several domains and no default (example.com, example.org); to do without it, set \"default\" in domains.json to one of its domains"
        );
        let shown = home.site_if_any();
        assert_eq!((shown.domain(), shown.config().unwrap().get("CLOUDFLARE_API_TOKEN")), ("", "shared"));
    }

    #[test]
    fn exported_settings_choose_no_domain_and_change_no_value() {
        let _environment = environment();
        let (single, beside) = (TempDir::new(), TempDir::new());
        let file = single.config("DOMAIN=example.com\nDEST_EMAIL=com@example.net\nCLOUDFLARE_API_TOKEN=shared\n");
        let env = split(&beside, "CLOUDFLARE_API_TOKEN=shared\n", &two("example.com"));
        for key in config::KEYS {
            std::env::set_var(key, "exported.example");
        }
        for path in [file, env] {
            let home = Home::from(path);
            for shown in [home.site().unwrap(), home.site_of("example.com"), (&home.entries().unwrap()[0]).into()] {
                assert_eq!(shown.domain(), "example.com");
                let config = shown.config().unwrap();
                let saved = ["DOMAIN", "DEST_EMAIL", "CLOUDFLARE_API_TOKEN"].map(|key| config.get(key));
                assert_eq!(saved, ["example.com", "com@example.net", "shared"]);
            }
        }
    }

    #[test]
    fn a_domain_is_found_by_name_wherever_its_settings_are() {
        let _environment = environment();
        let directory = TempDir::new();
        let default = directory.config("DOMAIN=example.com\n");
        let own = private(&directory, "domains/example.org.env", "DOMAIN=example.org\n");
        let home = Home::from(default.clone());
        assert_eq!(home.site_of("Example.COM"), home.site().unwrap(), "the app's own file");
        assert_eq!(home.site_of("example.org").file(), own);
        assert_eq!(home.site_of("example.org"), Site::from(&home.entries().unwrap()[1]), "as it is listed");
        assert_eq!(home.site_of("new.example").file(), directory.0.join("domains/new.example.env"));

        let beside = TempDir::new();
        let env = split(&beside, "CLOUDFLARE_API_TOKEN=shared\n", &two("example.com"));
        let own = private(&beside, "domains/own.example.env", "DOMAIN=own.example\n");
        let home = Home::from(env.clone());
        assert_eq!(home.site_of("example.com"), home.site().unwrap());
        assert_eq!(home.site_of("example.org"), Site::from(&home.entries().unwrap()[1]), "as it is listed");
        assert!(home.site_of("example.org").is_split() && home.site_of("new.example").is_split());
        assert_eq!(home.site_of("own.example").file(), own, "domains.json does not hide a file that is still used");
    }

    #[test]
    fn a_screen_for_one_domain_gets_the_one_selected() {
        let _environment = environment();
        let (single, beside) = (TempDir::new(), TempDir::new());
        private(&single, "domains/example.org.env", "DOMAIN=example.org\n");
        for path in [single.config("DOMAIN=example.com\n"), split(&beside, "", &two("example.com"))] {
            let mut home = Home::from(path);
            let (own, own_domain) = (home.site().unwrap(), home.own_domain());
            home.select(Some("example.org".into()));
            assert_eq!(home.own_domain(), own_domain, "the app's file is still for that one");
            assert_eq!(
                (home.site().unwrap(), home.site_if_any()),
                (home.site_of("example.org"), home.site_of("example.org"))
            );
            assert_eq!(home.own_site_if_any(), own, "what commands use without a domain");
            // The Settings screen shows the one selected, so Setup and the address dialog send the user there only for it.
            assert!(home.is_on_settings(&home.site_of("example.org")) && !home.is_on_settings(&own));
            assert_eq!(home.after_change(&home.site_of("example.org")).domain(), "example.org");
            home.select(None);
            assert_eq!(home.site().unwrap(), own);
        }
    }

    /// The app opened on the file that a domain had before it moved to `domains.json`.
    #[test]
    fn the_path_of_a_file_that_is_gone_stands_for_its_domain() {
        let _environment = environment();
        let directory = TempDir::new();
        let env = split(&directory, "CLOUDFLARE_API_TOKEN=shared\n", &two("example.com"));
        let home = Home::from(directory.0.join("domains/example.org.env"));
        let names: Vec<String> = home.entries().unwrap().into_iter().map(|entry| entry.domain).collect();
        assert_eq!(names, ["example.org"]);
        let shown = home.site().unwrap();
        assert_eq!((shown.domain(), shown.file()), ("example.org", env.as_path()));
        assert_eq!(home.own_domain().as_deref(), Some("example.org"));
        assert_eq!(Home::from(env).own_domain(), None, "that file is for every domain");
        assert_eq!(shown, home.site_of("example.org"));
        assert_eq!(shown.config().unwrap().get("DEST_EMAIL"), "org@example.net");
    }

    #[test]
    fn commands_name_the_file_and_the_domain_that_it_does_not_tell() {
        let _environment = environment();
        let directory = TempDir::new();
        let file = directory.config("DOMAIN=example.com\n");
        assert_eq!(site(&file).program().to_string(), program(&file));
        let beside = TempDir::new();
        let env = split(&beside, "", &two("example.com"));
        let home = Home::from(env.clone());
        for domain in ["example.com", "example.org"] {
            let named = format!("{} --domain {domain}", program(&env));
            assert_eq!(home.site_of(domain).program().to_string(), named);
        }
    }
}
