//! `cmail send-as`: the optional manual guide to sending from a custom address in Gmail.

use crate::config::{Config, Source};
use crate::context::Context;
use crate::error::{config_error, Problem, Result, Step};
use crate::program::Program;

/// The title `cmail send-as` shows above the guide.
pub const TITLE: &str = "Send FROM your custom address (optional, manual, ~5 min)";

/// Google's notice, as the README and docs/setup.md give it. Each program shows it before the guide.
pub const NOTICE: &str = "Google has announced it will remove third-party \"Send as\" starting January 2027. \
     Check Google's help before relying on it: https://support.google.com/mail/answer/22370. \
     Receiving through Cloudflare forwarding is separate.";

/// The pages the guide opens: where to create an App Password, and Gmail's accounts settings.
pub const LINKS: [&str; 2] =
    ["https://myaccount.google.com/apppasswords", "https://mail.google.com/mail/u/0/#settings/accounts"];

/// The guide with its configuration loaded and checked.
pub struct SendAs {
    config: Config,
    /// How the guide names this program.
    cmail: Program,
}

/// Items under a heading, such as what to do when a step is blocked.
#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    pub heading: String,
    /// Each item as the lines `cmail send-as` prints it on.
    pub items: Vec<Vec<String>>,
}

/// What the guide says, for `cmail send-as` to print and the desktop app to show. Each part is kept
/// as the lines `cmail send-as` prints it on; a line after an item's first keeps only the indent it
/// has beyond the item's own.
#[derive(Clone, Debug, PartialEq)]
pub struct Guide {
    /// The custom address to send from: the first of ADDRESSES.
    pub address: String,
    /// The Gmail account that sends it: DEST_EMAIL.
    pub gmail: String,
    /// The paragraphs before the steps.
    pub before: Vec<Vec<String>>,
    /// The numbered steps in Gmail.
    pub steps: Vec<Vec<String>>,
    /// What to do for more addresses.
    pub repeat: String,
    /// What to do when a step is blocked.
    pub blocked: Section,
    /// How to check that sending works.
    pub verify: Section,
}

impl Guide {
    /// The guide as `cmail send-as` prints it.
    pub fn text(&self) -> String {
        let mut parts: Vec<String> = self.before.iter().map(|lines| lines.join("\n")).collect();
        let steps = self.steps.iter().enumerate().map(|(index, lines)| item(&format!("  {}. ", index + 1), lines));
        parts.push(steps.collect::<Vec<_>>().join("\n"));
        parts.push(self.repeat.clone());
        for section in [&self.blocked, &self.verify] {
            let items = section.items.iter().map(|lines| item("  - ", lines));
            parts.push(format!("{}:\n{}", section.heading, items.collect::<Vec<_>>().join("\n")));
        }
        parts.join("\n\n") + "\n"
    }
}

/// An item's lines after `marker`, the lines after the first indented to line up with it.
fn item(marker: &str, lines: &[String]) -> String {
    let indent = format!("\n{}", " ".repeat(marker.len()));
    format!("{marker}{}", lines.join(&indent))
}

fn lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_string).collect()
}

impl SendAs {
    pub fn load(source: impl Into<Source>) -> Result<SendAs> {
        let source = source.into();
        SendAs::check(Config::load(source.path.clone(), &source.overrides())?)
    }

    /// The guide for `config`, once it has what receiving needs.
    pub fn check(config: Config) -> Result<SendAs> {
        for key in ["DOMAIN", "DEST_EMAIL", "ADDRESSES"] {
            if config.get(key).is_empty() {
                return config_error(
                    Problem::new(format!("no {key} in config"))
                        .next(" — ", "run ")
                        .step(Step::Setup)
                        .and(" first so receiving works"),
                );
            }
        }
        Ok(SendAs { config, cmail: "cmail".into() })
    }

    /// How the guide names this program: `cmail` unless the caller passes another name, such as
    /// `cmail --domain example.com`, so a command run as printed is for the same domain.
    pub fn with_cmail(mut self, cmail: impl Into<Program>) -> SendAs {
        self.cmail = cmail.into();
        self
    }

    /// What the guide says for this configuration.
    pub fn guide(&self) -> Guide {
        let SendAs { config, cmail } = self;
        let (dest, domain) = (config.get("DEST_EMAIL"), config.get("DOMAIN"));
        let first = config.addresses().first().cloned().unwrap_or_default();
        Guide {
            address: format!("{first}@{domain}"),
            gmail: dest.to_string(),
            before: vec![
                lines(&format!(
                    "Only needed if you want to SEND from your custom address. Receiving already
works without it. This guide needs {dest} to be a Gmail/Google account
that can use App Passwords."
                )),
                lines(
                    "Automating Gmail aliases needs Google's restricted gmail.settings.* scope
(a verified OAuth app — overkill here). Do it once by hand:",
                ),
            ],
            steps: vec![
                lines("Gmail -> Settings -> See all settings -> \"Accounts and Import\""),
                lines("\"Send mail as\" -> \"Add another email address\""),
                lines(&format!("Name + your custom address (first of: {first}@{domain})")),
                lines(&format!(
                    "SMTP settings — IMPORTANT, replace what Gmail pre-fills:
  SMTP server : smtp.gmail.com
  Port        : 587
  Username    : {dest}
  Password    : Google App Password (NOT your Gmail password)
    -> Google Account -> Security -> 2-Step Verification
       -> App passwords -> generate one for \"Mail\""
                )),
                lines(
                    "Gmail emails a confirmation code to your custom address — it lands
back in your Gmail via Cloudflare forwarding. Paste the code.",
                ),
            ],
            repeat: "Repeat per extra address, or use \"Send mail as\" -> make default.".into(),
            blocked: Section {
                heading: "If blocked".into(),
                items: vec![
                    lines(
                        "App passwords unavailable: enable 2-Step Verification on the SMTP
account. Work/school policy, Advanced Protection or security-key-only
settings may prevent App Passwords; ask your administrator or use an
approved SMTP provider. Do not disable security controls to work around it.",
                    ),
                    lines(
                        "SMTP rejected: check server/port, TLS, the full account username and a
current App Password (not your normal password). If revoked, generate a
new one privately. Check account security alerts or ask your administrator.
Retry \"Add another email address\" after resolving the SMTP issue.",
                    ),
                    lines(&format!(
                        "Confirmation missing: check Spam/All Mail, verify the Cloudflare
destination is confirmed, the address rule points to it, and Email Routing
and DNS/MX are active. Resolve any pending steps with {cmail} setup, then
resend the Gmail confirmation ({cmail} status shows the saved state). Do not mark the alias ready without it."
                    )),
                ],
            },
            verify: Section {
                heading: format!("Verify from a DIFFERENT mailbox (not {dest})"),
                items: vec![
                    lines(&format!("Send to {first}@{domain} and confirm it arrives at {dest}.")),
                    lines(
                        "Send from Gmail using the custom From address to that different mailbox;
check delivery, the From address, Spam and replies back to your alias.",
                    ),
                ],
            },
        }
    }

    /// Show the guide and wait until the user has followed it; false when they did not continue.
    #[must_use]
    pub fn run_in(&self, ctx: &Context<'_>) -> bool {
        ctx.step(TITLE);
        ctx.result(self.guide().text());
        for link in LINKS {
            ctx.prompts.open_link(link);
        }
        let followed = ctx.prompts.pause();
        if followed {
            ctx.note("manual Gmail setup is not automatically verified — complete confirmation and both mailbox tests above; re-open Gmail settings to resume if needed");
        }
        followed
    }
}
