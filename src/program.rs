//! How commands to run next name this program, so that each one is for the file and domain of this run.

use crate::config::{domain_valid, exists_or_link, read_file, value_of};
use std::fmt;
use std::path::PathBuf;

/// The name of this program in a command to run: `cmail`, with the options that choose the same file and
/// domain again. It displays as that name. A run can create its file or save its domain there, so the name
/// follows what is in the file when it is shown.
#[derive(Clone, Debug)]
pub struct Program {
    /// Without a domain that is still to be added.
    name: String,
    file: Option<SingleFile>,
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

impl<T: Into<String>> From<T> for Program {
    /// Always this name.
    fn from(name: T) -> Program {
        Program { name: name.into(), file: None }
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
            Some(SingleFile { domain: Some(domain), path, .. })
                if saved_domain(path).is_some_and(|saved| !saved.eq_ignore_ascii_case(domain)) =>
            {
                write!(f, " --domain {domain}")
            }
            _ => Ok(()),
        }
    }
}

/// The DOMAIN in the file at `path`, empty without one or without a file; `None` when it cannot be read.
fn saved_domain(path: &std::path::Path) -> Option<String> {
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
        Program { name, file: Some(SingleFile { path, domain, own }) }
    }

    /// Whether the name is only `cmail`: a command needs no option to be for the file and domain of this run.
    pub fn is_bare(&self) -> bool {
        self.to_string() == "cmail"
    }

    /// The name without a domain to add, for a command that names the domain itself.
    pub fn without_domain(&self) -> &str {
        &self.name
    }

    /// The name for `config set`, which refuses --domain on a file that is for another domain. The setting
    /// belongs in the file all the same: the run used what is in it.
    pub fn for_set(&self) -> String {
        match &self.file {
            Some(file) if saved_domain(&file.path).is_some_and(|saved| !saved.is_empty()) => self.name.clone(),
            _ => self.to_string(),
        }
    }

    /// Why `config set` cannot save a setting for this run until setup has created the file, if it cannot.
    pub fn missing_file(&self) -> Option<String> {
        let SingleFile { path, domain, own } = self.file.as_ref()?;
        match (own, domain) {
            (Some(own), Some(domain)) if !exists_or_link(own) => Some(format!("{domain} has no configuration file")),
            (None, _) if !exists_or_link(path) => Some(format!("{} does not exist", path.display())),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::init;

    #[test]
    fn the_name_follows_what_is_in_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a b.env");
        let named = |domain, own| Program::for_file("cmail --config F".into(), path.clone(), domain, own);
        let (plain, org) = (named(None, None), named(Some("Example.org"), None));
        let missing = format!("{} does not exist", path.display());
        assert_eq!((plain.to_string(), plain.missing_file()), ("cmail --config F".into(), Some(missing.clone())));
        assert_eq!(
            (org.to_string(), org.missing_file()),
            ("cmail --config F --domain example.org".into(), Some(missing))
        );
        assert_eq!(named(Some("a b"), None).to_string(), "cmail --config F --domain DOMAIN");

        // Once the file is there and for the domain, --config says it all.
        init(&path, Some("example.org")).unwrap();
        for program in [&plain, &org] {
            assert_eq!((program.to_string(), program.missing_file()), ("cmail --config F".into(), None));
            assert_eq!((program.for_set(), program.without_domain()), ("cmail --config F".into(), "cmail --config F"));
        }
        // In a file for another domain, only config set must leave the domain out.
        let com = named(Some("example.com"), None);
        assert_eq!(
            (com.to_string(), com.for_set()),
            ("cmail --config F --domain example.com".into(), "cmail --config F".into())
        );
        let standing_in = named(Some("example.com"), Some(dir.path().join("own.env")));
        assert_eq!(standing_in.missing_file().as_deref(), Some("example.com has no configuration file"));
        assert_eq!(Program::from("cmail").to_string(), "cmail");
    }
}
