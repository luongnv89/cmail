//! How commands to run next name this program, so that each one is for the file and domain of this run.

use crate::config::{
    default_path, domain_valid, exists_or_link, is_secret, parse, read_file, read_owned, store_beside, value_of,
};
use std::fmt;
use std::path::{Path, PathBuf};

/// The name of this program in a command to run: `cmail`, with the options that choose the same file and
/// domain again. It displays as that name. A run can create its file or save its domain there, so the name
/// follows what is in the file when it is shown.
#[derive(Clone, Debug)]
pub struct Program {
    /// Without a domain that is still to be added.
    name: String,
    file: Option<SingleFile>,
    split: Option<Split>,
    /// The run is on the default file, whose messages stay as they are, line breaks included.
    default_file: bool,
}

/// The single file of a run, for a name that depends on it.
#[derive(Clone, Debug)]
struct SingleFile {
    path: PathBuf,
    /// The domain given with --domain, lowercase; `DOMAIN` for the user to fill in when it is not valid.
    domain: Option<String>,
    /// The own file that this domain would have, when the run uses the default file in its place.
    own: Option<PathBuf>,
}

/// The run in the split layout.
#[derive(Clone, Debug)]
struct Split {
    /// The file for the tokens.
    env: PathBuf,
    /// The domain of the run, if it has one that is valid.
    domain: Option<String>,
    /// The name for a command that is for no domain.
    shared: String,
}

impl<T: Into<String>> From<T> for Program {
    /// Always this name.
    fn from(name: T) -> Program {
        Program { name: name.into(), file: None, split: None, default_file: false }
    }
}

impl From<&Program> for Program {
    fn from(program: &Program) -> Program {
        program.clone()
    }
}

impl fmt::Display for Program {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)?;
        match &self.file {
            Some(file) => match file.run_domain() {
                Some(domain) if !found_in(&file.path, &domain) => write!(f, " --domain {domain}"),
                _ => Ok(()),
            },
            None => Ok(()),
        }
    }
}

impl Split {
    /// Whether the domain uses a token of its own for the shared one `key`.
    fn names_token(&self, key: &str) -> bool {
        let store = store_beside(&self.env).ok().flatten();
        store.zip(self.domain.as_ref()).is_some_and(|(store, domain)| store.token_key(domain, key).is_some())
    }
}

impl SingleFile {
    /// The domain to name: the one given with --domain, else a valid exported DOMAIN, which can be for this run
    /// only. Without --domain, messages for the default file stay as they are.
    fn run_domain(&self) -> Option<String> {
        let exported = || exported_domain().filter(|domain| self.path != default_path() && domain_valid(domain));
        self.domain.clone().or_else(|| exported().map(|domain| domain.to_ascii_lowercase()))
    }
}

/// The exported DOMAIN, which goes before the one in a file, also when it is empty.
fn exported_domain() -> Option<String> {
    std::env::var_os("DOMAIN").map(|domain| domain.to_string_lossy().into_owned())
}

/// Whether no other domain than `domain` is exported.
fn none_exported_but(domain: &str) -> bool {
    exported_domain().is_none_or(|other| other.eq_ignore_ascii_case(domain))
}

/// Whether a run on the file at `path` is for `domain` without --domain, as far as the file tells. The file
/// can be one that a command refuses, and that the user corrects before the next one.
fn found_in(path: &Path, domain: &str) -> bool {
    let saved = saved_domain(path).or_else(|| likely_domain(path));
    saved.is_some_and(|saved| saved.eq_ignore_ascii_case(domain)) && none_exported_but(domain)
}

/// The DOMAIN in a file that `read_file` refuses, whatever its mode and its other lines are. Only for a
/// comparison: nothing from such a file is ever printed or used. `None` without one, or with several.
fn likely_domain(path: &Path) -> Option<String> {
    let (bytes, _) = read_owned(path).ok()?;
    let lines = bytes.split(|&byte| byte == b'\n').filter_map(|line| parse(line).ok());
    let mut domains = lines.flatten().filter(|(key, _)| key == "DOMAIN").map(|(_, value)| value);
    domains.next().filter(|_| domains.next().is_none())
}

/// Whether the file at `path` is refused now and can be for another domain than `domain` once it is corrected.
/// Then --domain finds that domain's own file instead of this one.
pub fn can_be_for_another(path: &Path, domain: &str) -> bool {
    let of_another = |saved: String| !saved.is_empty() && !saved.eq_ignore_ascii_case(domain);
    saved_domain(path).is_none() && likely_domain(path).is_none_or(of_another)
}

/// The DOMAIN in the file at `path`, empty without one or without a file; `None` when it cannot be read.
fn saved_domain(path: &Path) -> Option<String> {
    match read_file(path) {
        Ok(saved) => Some(value_of(&saved, "DOMAIN").to_string()),
        Err(_) => (!exists_or_link(path)).then(String::new),
    }
}

impl Program {
    /// The name for a run on the single file at `path`, with the `domain` that was given, if any. `name`
    /// chooses the file. `own` is the file that the domain would have, when `path` only stands in for it.
    pub fn for_file(name: String, path: PathBuf, domain: Option<&str>, own: Option<PathBuf>) -> Program {
        let domain =
            domain.map(|domain| if domain_valid(domain) { domain.to_ascii_lowercase() } else { "DOMAIN".into() });
        Program { file: Some(SingleFile { path, domain, own }), ..name.into() }
    }

    /// The name for a run on the default file, for the domain in it.
    pub fn for_default_file(name: String) -> Program {
        Program { default_file: true, ..name.into() }
    }

    /// Whether a command with this name must stay on one line where a message is wrapped.
    pub fn is_unbroken(&self) -> bool {
        !self.default_file && !self.is_bare()
    }

    /// Whether the name is only `cmail`: a command needs no option to be for the file and domain of this run.
    pub fn is_bare(&self) -> bool {
        self.to_string() == "cmail"
    }

    /// The name without a domain to add, for a command that names the domain itself.
    pub fn without_domain(&self) -> &str {
        &self.name
    }

    /// The name for `config set` of `key`, which refuses --domain on a file that is for another domain. The setting
    /// belongs in the file all the same: the run used what is in it. An exported DOMAIN is not saved with it. In the
    /// split layout it refuses --domain for the shared token too, so only a domain with its own token is named.
    pub fn for_set(&self, key: &str) -> String {
        if let Some(split) = self.split.as_ref().filter(|split| is_secret(key) && !split.names_token(key)) {
            return split.shared.clone();
        }
        // Setup can have created domains.json since.
        let is_split = |file: &SingleFile| store_beside(&file.path).ok().flatten().is_some();
        match &self.file {
            Some(file) if is_secret(key) && is_split(file) => self.name.clone(),
            Some(file) if file.domain.is_none() || saved_domain(&file.path) != Some(String::new()) => self.name.clone(),
            _ => self.to_string(),
        }
    }

    /// The name for a command that is for no domain, in the split layout.
    pub fn for_no_domain(&self) -> String {
        self.split.as_ref().map_or_else(|| self.name.clone(), |split| split.shared.clone())
    }

    /// Whether `config set` could change DOMAIN in a file that is for another domain than the one given,
    /// because the file cannot be read.
    pub fn is_doubtful(&self) -> bool {
        self.file.as_ref().is_some_and(|file| file.domain.is_some() && saved_domain(&file.path).is_none())
    }

    /// The name for a run in the split layout for `domain`, if any, with the tokens in `env`. `shared` is the name
    /// for a command that is for no domain.
    pub fn for_split(name: String, shared: String, env: PathBuf, domain: Option<String>) -> Program {
        Program { split: Some(Split { env, domain, shared }), ..name.into() }
    }

    /// Whether `cmail domains` works on the files of this run: it takes no other file than the default one.
    pub fn is_managed(&self) -> bool {
        self.split.as_ref().is_none_or(|split| split.env == default_path())
    }

    /// Why setup goes before a `config set` of `key` for this run, if so: the file for it does not exist yet. In the
    /// split layout `config set` would create `.env`, but only setup also checks the tokens that belong there.
    pub fn missing_file(&self, key: &str) -> Option<String> {
        let missing = |path: &Path| (!exists_or_link(path)).then(|| format!("{} does not exist", path.display()));
        if let Some(split) = &self.split {
            return missing(&split.env).filter(|_| is_secret(key));
        }
        match self.file.as_ref()? {
            SingleFile { own: Some(own), domain: Some(domain), .. } => {
                (!exists_or_link(own)).then(|| format!("{domain} has no configuration file"))
            }
            SingleFile { path, .. } => missing(path),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::init;

    #[test]
    fn the_name_follows_what_is_in_the_file() {
        let _fixture = crate::support::Fixture::new(""); // no exported DOMAIN during this test
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a b.env");
        let named = |domain, own| Program::for_file("cmail --config F".into(), path.clone(), domain, own);
        let (plain, org) = (named(None, None), named(Some("Example.org"), None));
        let missing = format!("{} does not exist", path.display());
        assert_eq!(
            (plain.to_string(), plain.missing_file("DEST_EMAIL")),
            ("cmail --config F".into(), Some(missing.clone()))
        );
        assert_eq!(
            (org.to_string(), org.missing_file("DEST_EMAIL")),
            ("cmail --config F --domain example.org".into(), Some(missing))
        );
        assert_eq!(named(Some("a b"), None).to_string(), "cmail --config F --domain DOMAIN");

        // Once the file is there and for the domain, --config says it all.
        init(&path, Some("example.org")).unwrap();
        for program in [&plain, &org] {
            assert_eq!((program.to_string(), program.missing_file("DEST_EMAIL")), ("cmail --config F".into(), None));
            assert_eq!(
                (program.for_set("DEST_EMAIL"), program.without_domain()),
                ("cmail --config F".into(), "cmail --config F")
            );
        }
        // In a file for another domain, only config set must leave the domain out.
        let com = named(Some("example.com"), None);
        assert_eq!(
            (com.to_string(), com.for_set("DEST_EMAIL")),
            ("cmail --config F --domain example.com".into(), "cmail --config F".into())
        );
        let standing_in = named(Some("example.com"), Some(dir.path().join("own.env")));
        assert_eq!(standing_in.missing_file("DEST_EMAIL").as_deref(), Some("example.com has no configuration file"));
        assert_eq!(Program::from("cmail").to_string(), "cmail");

        // In the split layout only a token needs .env.
        let env = dir.path().join(".env");
        let split = |domain: &str| {
            let name = format!("cmail --domain {domain}");
            Program::for_split(name, "cmail".into(), env.clone(), Some(domain.into()))
        };
        let org = split("example.org");
        assert!(org.missing_file("CF_SENDING_TOKEN").is_some_and(|why| why.ends_with("/.env does not exist")));
        assert_eq!(org.missing_file("CF_ACCOUNT_ID"), None);

        // config set refuses --domain for the shared token, so only a domain that names its own one is named.
        let store = r#"{"version": 1, "domains": {"example.com": {}, "example.org": {"sending_token": "client"}}}"#;
        std::fs::write(dir.path().join("domains.json"), store).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o600);
        std::fs::set_permissions(dir.path().join("domains.json"), mode).unwrap();
        for (domain, key, name) in [
            ("example.org", "CF_SENDING_TOKEN", "cmail --domain example.org"),
            ("example.org", "CLOUDFLARE_API_TOKEN", "cmail"),
            ("example.org", "DEST_EMAIL", "cmail --domain example.org"),
            ("example.com", "CF_SENDING_TOKEN", "cmail"),
            ("example.net", "CF_SENDING_TOKEN", "cmail"),
        ] {
            assert_eq!(split(domain).for_set(key), name, "{key} for {domain}");
        }
        // A run that began on a fresh start is in the split layout once setup has created domains.json.
        let first = Program::for_file("cmail".into(), env.clone(), Some("example.com"), None);
        assert_eq!(first.for_set("CLOUDFLARE_API_TOKEN"), "cmail");
        assert_eq!(first.for_set("DEST_EMAIL"), "cmail --domain example.com");
    }
}
