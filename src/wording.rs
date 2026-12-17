//! How the command line names what an error tells the user to do or correct: commands and options.

use cmail::config::is_secret;
use cmail::error::{Input, Step, Words};

/// The words of a run started as this: `cmail`, or `cmail --config FILE`.
pub struct Commands<'a>(pub &'a str);

impl Words for Commands<'_> {
    fn step(&self, step: &Step) -> String {
        let cmail = self.0;
        match step {
            Step::Setup => format!("{cmail} setup"),
            Step::AnswerSetup => format!("{cmail} setup in an interactive terminal"),
            Step::EnableSending => format!("{cmail} sending enable"),
            Step::AnswerSending => format!("{cmail} sending enable in an interactive terminal"),
            Step::StartSending => format!("{cmail} sending enable in a terminal"),
            Step::Settings => format!("{cmail} config"),
            Step::CreateSettings => format!("{cmail} config init"),
            Step::Set(key) if is_secret(key) => format!("{cmail} config set {key} --stdin"),
            Step::Set(key) => {
                format!("{cmail} config set {key} {}", if *key == "DEST_EMAIL" { "EMAIL" } else { "VALUE" })
            }
            Step::Forward(rerun) => rerun.command(cmail),
            Step::VerifyInbox => format!("{cmail} forward or {cmail} setup"),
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
    use cmail::error::Problem;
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
            (Step::VerifyInbox, "cmail forward or cmail setup"),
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
            assert_eq!(Commands("cmail").step(&step), words);
        }
        assert_eq!(Commands("cmail --config 'a b'").step(&Step::Setup), "cmail --config 'a b' setup");
    }

    #[test]
    fn the_next_step_stands_inside_the_message() {
        let problem = Problem::new("inbox not verified").next(" — ", "click the link, then rerun ").step(Step::Setup);
        let problem = problem.and(" after that").then(". The inbox is kept");
        assert_eq!(
            problem.sentence(&Commands("cmail")),
            "inbox not verified — click the link, then rerun cmail setup after that. The inbox is kept"
        );
        assert_eq!(problem.message, "inbox not verified. The inbox is kept");

        let problem = Problem::with(Input::Destination, "must be an email address");
        assert_eq!(problem.sentence(&Commands("cmail")), "--destination must be an email address");
        assert_eq!(Problem::new("cancelled").sentence(&Commands("cmail")), "cancelled");
    }
}
