//! How the command line names what an error tells the user to do or correct: commands and options.

use cmail::config::is_secret;
use cmail::error::{Input, Problem, Step, Words};
use cmail::program::Program;

/// The words of a run started as this.
pub struct Commands<'a>(pub &'a Program);

impl Commands<'_> {
    /// What `problem` says. While the file of this run does not exist, it says so, and setup goes before a setting.
    pub fn sentence(&self, problem: &Problem) -> String {
        self.sentence_in(self, problem)
    }

    /// [`Commands::sentence`] with `words` for what the program offers.
    pub fn sentence_in(&self, words: &dyn Words, problem: &Problem) -> String {
        let needs = (problem.input == Some(Input::DomainAndToken)).then_some("CLOUDFLARE_API_TOKEN");
        match problem.sets().or(needs).and_then(|key| self.0.missing_file(key)) {
            Some(why) => problem.setup_first(&why).sentence(words),
            None => problem.sentence(words),
        }
    }
}

impl Words for Commands<'_> {
    fn step(&self, step: &Step) -> String {
        let cmail = self.0;
        let set = |key: &str| format!("{} config set {key}", cmail.for_set(key));
        // A command that names a file or a domain is whole; the words for the default file stay as they are.
        let address = if cmail.is_unbroken() { " ADDRESS" } else { "" };
        match step {
            Step::Setup => format!("{cmail} setup"),
            Step::AnswerSetup => format!("{cmail} setup in an interactive terminal"),
            Step::EnableSending => format!("{cmail} sending enable"),
            Step::AnswerSending => format!("{cmail} sending enable in an interactive terminal"),
            Step::StartSending => format!("{cmail} sending enable in a terminal"),
            Step::Settings => format!("{cmail} config"),
            Step::CreateSettings => format!("{cmail} config init"),
            Step::Set(key) if is_secret(key) => format!("{} --stdin", set(key)),
            Step::Set(key) => {
                format!("{} {}", set(key), if *key == "DEST_EMAIL" { "EMAIL" } else { "VALUE" })
            }
            Step::SetValue(key, _) if is_secret(key) => format!("{} --stdin", set(key)),
            Step::SetValue(key, value) => format!("{} {value}", set(key)),
            Step::Forward(rerun) if rerun.domain.is_some() => rerun.command(cmail.without_domain()),
            Step::Forward(rerun) => rerun.command(&cmail.to_string()),
            Step::ForwardEach => format!("{cmail} forward{address}"),
            Step::VerifyInbox => format!("{cmail} forward{address} or {cmail} setup"),
            Step::Migrate => format!("{cmail} config migrate"),
            Step::DefaultDomain if cmail.is_managed() => "run cmail domains default DOMAIN".into(),
            Step::DefaultDomain => "set \"default\" in the file to one of its domains".into(),
            Step::Give(Input::Domain) => "pass --domain for another domain".into(),
            Step::Give(Input::Message) => "pass MESSAGE or pipe text to --stdin".into(),
            Step::Give(Input::Recipient) => "pass --to EMAIL".into(),
            Step::Give(Input::Sender) => "pass --from LOCAL".into(),
            Step::Give(input) => format!("pass {}", self.input(*input)),
        }
    }

    fn input(&self, input: Input) -> String {
        match input {
            Input::Address => "ADDRESS",
            Input::Domain => "--domain",
            Input::DomainAndToken => "a domain (DOMAIN or --domain) and CLOUDFLARE_API_TOKEN",
            Input::Destination => "--destination",
            Input::SavedInbox => "--save",
            Input::Message => "MESSAGE",
            Input::Subject => "--subject",
            Input::Recipient => "--to",
            Input::Sender => "--from",
        }
        .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cmail::forward::{Action, Rerun};

    #[test]
    fn every_step_is_a_command_or_an_option() {
        let rerun = |domain: Option<&str>, action| {
            Step::Forward(Rerun { address: "hello@example.com".into(), domain: domain.map(String::from), action })
        };
        for (step, words) in [
            (Step::Setup, "cmail setup"),
            (Step::AnswerSetup, "cmail setup in an interactive terminal"),
            (Step::EnableSending, "cmail sending enable"),
            (Step::AnswerSending, "cmail sending enable in an interactive terminal"),
            (Step::StartSending, "cmail sending enable in a terminal"),
            (Step::Settings, "cmail config"),
            (Step::CreateSettings, "cmail config init"),
            (Step::Set("CF_SENDING_TOKEN"), "cmail config set CF_SENDING_TOKEN --stdin"),
            (Step::Set("DEST_EMAIL"), "cmail config set DEST_EMAIL EMAIL"),
            (Step::SetValue("DEST_EMAIL", "new@example.org".into()), "cmail config set DEST_EMAIL new@example.org"),
            (Step::ForwardEach, "cmail forward"),
            (Step::VerifyInbox, "cmail forward or cmail setup"),
            (Step::Migrate, "cmail config migrate"),
            (Step::DefaultDomain, "run cmail domains default DOMAIN"),
            (Step::Give(Input::Domain), "pass --domain for another domain"),
            (Step::Give(Input::Message), "pass MESSAGE or pipe text to --stdin"),
            (Step::Give(Input::Recipient), "pass --to EMAIL"),
            (Step::Give(Input::Sender), "pass --from LOCAL"),
            (rerun(None, Action::Switch), "cmail forward hello@example.com"),
            (rerun(None, Action::Save("EMAIL".into())), "cmail forward hello@example.com --save EMAIL"),
            (
                rerun(Some("example.com"), Action::Destination("o'brien@example.net".into())),
                r"cmail forward hello@example.com --destination 'o'\''brien@example.net' --domain example.com",
            ),
            (
                rerun(None, Action::Destination("-x@example.net".into())),
                "cmail forward hello@example.com --destination='-x@example.net'",
            ),
        ] {
            assert_eq!(Commands(&"cmail".into()).step(&step), words);
        }
        let named = "cmail --config 'a b'".into();
        for (step, words) in [
            (Step::Setup, "cmail --config 'a b' setup"),
            (Step::ForwardEach, "cmail --config 'a b' forward ADDRESS"),
            (Step::VerifyInbox, "cmail --config 'a b' forward ADDRESS or cmail --config 'a b' setup"),
        ] {
            assert_eq!(Commands(&named).step(&step), words);
        }
    }

    #[test]
    fn the_test_support_wording_matches_the_command_line() {
        // tests/support/mod.rs mirrors this wording for the integration tests, which cannot reach
        // this module; the two must stay equal.
        use crate::support::Commands as Support;
        let rerun = |domain: Option<&str>, action| {
            Step::Forward(Rerun { address: "hello@example.com".into(), domain: domain.map(String::from), action })
        };
        for step in [
            Step::Setup,
            Step::AnswerSetup,
            Step::EnableSending,
            Step::AnswerSending,
            Step::StartSending,
            Step::Settings,
            Step::CreateSettings,
            Step::Set("CF_SENDING_TOKEN"),
            Step::Set("DEST_EMAIL"),
            Step::SetValue("DEST_EMAIL", "new@example.org".into()),
            Step::ForwardEach,
            Step::VerifyInbox,
            Step::Migrate,
            Step::DefaultDomain,
            rerun(None, Action::Switch),
            rerun(None, Action::Save("EMAIL".into())),
            rerun(Some("example.com"), Action::Destination("o'brien@example.net".into())),
            Step::Give(Input::Address),
            Step::Give(Input::Domain),
            Step::Give(Input::DomainAndToken),
            Step::Give(Input::Destination),
            Step::Give(Input::SavedInbox),
            Step::Give(Input::Message),
            Step::Give(Input::Subject),
            Step::Give(Input::Recipient),
            Step::Give(Input::Sender),
        ] {
            assert_eq!(Commands(&"cmail".into()).step(&step), Support.step(&step), "{step:?}");
        }
        for input in [
            Input::Address,
            Input::Domain,
            Input::DomainAndToken,
            Input::Destination,
            Input::SavedInbox,
            Input::Message,
            Input::Subject,
            Input::Recipient,
            Input::Sender,
        ] {
            assert_eq!(Commands(&"cmail".into()).input(input), Support.input(input), "{input:?}");
        }
    }

    #[test]
    fn the_next_step_stands_inside_the_message() {
        let problem = Problem::new("inbox not verified").next(" — ", "click the link, then rerun ").step(Step::Setup);
        let problem = problem.and(" after that").then(". The inbox is kept");
        assert_eq!(
            problem.sentence(&Commands(&"cmail".into())),
            "inbox not verified — click the link, then rerun cmail setup after that. The inbox is kept"
        );
        assert_eq!(problem.message, "inbox not verified. The inbox is kept");

        let problem = Problem::with(Input::Destination, "must be an email address");
        assert_eq!(problem.sentence(&Commands(&"cmail".into())), "--destination must be an email address");
        assert_eq!(Problem::new("cancelled").sentence(&Commands(&"cmail".into())), "cancelled");
    }
}
