//! Command tree, option rules, help text, and usage errors (exit 2).
//! Parsing happens before configuration, dependency checks, or provider access.

use crate::config::{accepted, is_secret, KEYS};
use crate::style::{Mode, Tier};
use clap::builder::styling::{Ansi256Color, AnsiColor, Color, RgbColor, Style, Styles};
use clap::builder::{NonEmptyStringValueParser, PossibleValuesParser};
use clap::{Args, ColorChoice, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use cmail::store::token_name_valid;

const START_HERE: &str = "\
Start here:
  cmail config init
  cmail doctor --offline
  cmail setup --domain DOMAIN

With no command, cmail lists the configured domain's addresses (cmail list).

Options go before or after the command. Use -- to end option parsing.
Exit codes: 0 success, 1 provider or runtime failure, 2 invalid arguments,
3 invalid configuration or input, 130 interrupted.";

const SETUP_ABOUT: &str = "\
Configure receiving for a domain at any registrar. Run in a terminal.
By default you update nameservers at your registrar yourself; cmail prints them.
With --domain, a further domain gets a configuration file of its own.
Elapsed time includes user input, provider requests, and verification waits.";

const FORWARD_ABOUT: &str = "\
Change where an existing address forwards. Run in a terminal; asks before changing
the rule. ADDRESS is a local part (hello) or LOCAL@DOMAIN. The address and its rule
are kept; only the forwarding destination changes.

  cmail forward hello --destination EMAIL   forward hello to EMAIL
  cmail forward hello --save EMAIL          save EMAIL and the current inbox for hello
  cmail forward hello                       show the saved inboxes and switch

DEST_EMAIL in the configuration is updated only when every configured address
on the configured domain then forwards to EMAIL.";

const SENDING_ENABLE_ABOUT: &str = "\
Onboard DOMAIN to Cloudflare Email Sending with a separate sending-only token
(CF_SENDING_TOKEN). Run in a terminal; shows the DNS records Cloudflare adds and
asks before writing. Needs DOMAIN and CF_ZONE_ID from cmail setup.

cmail never edits DNS. When _dmarc is missing, Cloudflare adds v=DMARC1; p=reject;
and mail sent as @DOMAIN through other services (such as Gmail Send-as) then
bounces. --dmarc none makes you add a p=none record by hand first; cmail waits
for it in public DNS and never onboards while it is missing.";

const DOMAINS_ABOUT: &str = "\
Manage the domains configured on this computer: in domains.json beside the
default configuration file, if it is there, with the tokens in that .env. Else
the default file is for one domain, and each further domain has a file,
~/.config/cmail/domains/<domain>.env. The other commands use a domain with
--domain. Never contacts Cloudflare.";

const DOMAINS_IMPORT_ABOUT: &str = "\
Import existing configuration files, such as .env-example.org from a checkout,
each for its own DOMAIN. All files are checked first, and nothing is imported if
one cannot be. A file need not have mode 600. The original files are not
changed, and no existing configuration is replaced.

Without domains.json, each file is copied to the file for its domain, with mode
600.

With domains.json, the settings go there and the tokens go to .env. A token
becomes the shared one if there is none yet. One that differs from the shared
token is saved under a name made from the domain, and only that domain uses it.
cmail prints which token each domain uses, never its value. DRY_RUN and named
tokens, such as CF_SENDING_TOKEN__CLIENT, are not imported; cmail says so.";

const DOMAINS_REMOVE_ABOUT: &str = "\
Remove a domain from domains.json, with its settings. No token is deleted; cmail
names those that no domain uses any more. For the default domain it asks which
one is the default from then on. A domain with its own configuration file loses
that file, with the tokens saved in it. The default configuration file is never
deleted. Nothing changes at Cloudflare, so the domain keeps forwarding mail.
Asks first; without a terminal, add --yes.";

const DOMAINS_DEFAULT_ABOUT: &str = "\
Print the domain that commands use without --domain, or make DOMAIN that one.
Only with domains.json: without it, the default domain is the one in the default
configuration file.";

const CONFIG_INIT_ABOUT: &str = "\
Create private configuration with mode 600; an existing one is kept. On a fresh
start in the default location that is two files: .env for the tokens and
domains.json beside it for the settings of each domain. With --config, it is one
file with every setting of one domain.";

const CONFIG_MIGRATE_ABOUT: &str = "\
Move the settings of every domain to domains.json, and keep only tokens in the
default .env beside it. For a configuration of cmail 0.8.0 and older: the default
file, and one for each further domain in domains/. Until you do this, cmail uses
those files as before.

Shows what changes and asks first; without a terminal, add --yes. --dry-run only
shows it. The old files are copied to backup-DATE-TIME beside them, with their
tokens; cmail prints how to use them again. Every domain keeps its settings and
tokens. Only DRY_RUN=1 is not kept: add --dry-run to a command instead.

A token becomes the shared one only if every domain has a token of that kind. If
one domain has none, the others get named tokens, so that it does not start to
use one of theirs.

If this is stopped, run it again to finish. Never contacts Cloudflare.";

const CONFIG_SHOW_ABOUT: &str = "\
Show the settings in use for a domain, and whether each token is set, never its
value. With domains.json, also which token the domain uses: the shared one, the
named one, or one that is exported.";

const CONFIG_SET_ABOUT: &str = "\
Update one documented setting atomically; secret keys require --stdin.

With domains.json, a setting is changed for one domain, but a token is the
shared one, for every domain without a token of its own. --name changes a named
token instead, and with --domain that domain uses it from then on:

  cmail config set CF_SENDING_TOKEN --stdin
  cmail --domain example.org config set CF_SENDING_TOKEN --name client --stdin

With --domain and no --name, the token that the domain names is changed. If it
uses the shared one, nothing is saved.";

const APP_ABOUT: &str = "\
Open the desktop app, cmail-app, installed next to cmail or on PATH. It needs a
graphical session; the other commands work without one. The app uses only its
configuration file (--config, else the default file), never exported settings
such as DOMAIN or CLOUDFLARE_API_TOKEN, and asks before it changes it.
With --domain it opens with that configured domain selected, else with the only
one, or with all of them. Another one can be selected in the window.
With --install-launcher (macOS), create a launcher app in ~/Applications that
opens cmail and keeps working across brew upgrades.";

const COMPLETION_ABOUT: &str = "\
Print a completion script. To install it:

bash:
  mkdir -p ~/.local/share/bash-completion/completions
  cmail completion bash > ~/.local/share/bash-completion/completions/cmail
zsh:
  cmail completion zsh > \"${fpath[1]}/_cmail\"
fish:
  mkdir -p ~/.config/fish/completions
  cmail completion fish > ~/.config/fish/completions/cmail.fish";

const NOTIFY_ABOUT: &str = "\
Send a plain-text message through Cloudflare Email Sending to your own verified
destination inbox (default: DEST_EMAIL) from LOCAL@DOMAIN, using CF_SENDING_TOKEN.
Never prompts, so it is safe to run from cron. The default subject is
\"cmail notification\".

On the Workers Free plan Cloudflare sends only to verified destination addresses,
so cmail refuses an unverified or unregistered recipient before sending. That
check needs CLOUDFLARE_API_TOKEN; without it cmail warns and sends anyway.";

#[derive(Parser, Debug)]
#[command(
    name = "cmail",
    version,
    about = "cmail — free custom-domain email with Cloudflare Email Routing",
    after_help = START_HERE,
    propagate_version = true,
    max_term_width = 100
)]
pub struct Cli {
    #[command(flatten)]
    pub global: Global,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Args, Debug)]
#[command(next_help_heading = "Global options")]
pub struct Global {
    /// Select private configuration (default: CMAIL_CONFIG, ENV_FILE, then ~/.config/cmail/.env)
    #[arg(short = 'c', long, global = true, value_name = "PATH", value_parser = NonEmptyStringValueParser::new())]
    pub config: Option<String>,
    /// Domain to use, with its own configuration file if it has one (default: DOMAIN
    /// setting; with domains.json, its default or only domain)
    #[arg(long, global = true, value_name = "DOMAIN", value_parser = NonEmptyStringValueParser::new())]
    pub domain: Option<String>,
    /// Report format (default: CMAIL_FORMAT or text)
    #[arg(short = 'f', long, global = true, value_enum, value_name = "FORMAT")]
    pub format: Option<Format>,
    /// Additional redacted diagnostics
    #[arg(short = 'v', long, global = true, conflicts_with = "quiet")]
    pub verbose: bool,
    /// Suppress routine progress; keep results and errors
    #[arg(short = 'q', long, global = true)]
    pub quiet: bool,
    /// Disable color (also respects NO_COLOR)
    #[arg(long, global = true)]
    pub no_color: bool,
    /// Print links for manual opening instead of launching a browser
    #[arg(long, global = true)]
    pub no_browser: bool,
    /// HTTP request timeout (default: CMAIL_TIMEOUT or 30)
    #[arg(long, global = true, value_name = "SECONDS", value_parser = seconds)]
    pub timeout: Option<u32>,
}

/// The value of an option that is a time limit.
fn seconds(value: &str) -> Result<u32, String> {
    let limit = value.parse().ok().filter(|limit| (1..=999_999).contains(limit));
    limit.ok_or_else(|| "must be a positive integer (at most 999999 seconds)".into())
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Text,
    Json,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Registrar {
    Manual,
    Godaddy,
}

impl Registrar {
    pub fn as_str(self) -> &'static str {
        match self {
            Registrar::Manual => "manual",
            Registrar::Godaddy => "godaddy",
        }
    }
}

/// What to do when `_dmarc.DOMAIN` has no record.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dmarc {
    /// Ask whether you send as @DOMAIN from Gmail or another service
    Auto,
    /// You add v=DMARC1; p=none; by hand; cmail waits for it before onboarding
    #[value(name = "none")]
    Monitor,
    /// Cloudflare adds v=DMARC1; p=reject;
    Reject,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Configure receiving with a guided workflow
    #[command(long_about = SETUP_ABOUT)]
    Setup(SetupArgs),
    /// Inspect zone, routing, destinations, and rules
    #[command(
        long_about = "Read-only Cloudflare zone, routing, destination, and rule report.\nUse --format json for scripts."
    )]
    Status,
    /// List a domain's addresses and where each forwards
    #[command(
        long_about = "Read-only list of every address on a domain, where it forwards, and the catch-all rule.\nUse --format json for scripts."
    )]
    List,
    /// Change where an existing address forwards
    #[command(long_about = FORWARD_ABOUT)]
    Forward(ForwardArgs),
    /// Check configuration, tools, and authentication
    #[command(long_about = "Read-only configuration, tool, and authentication checks. Never installs tools.")]
    Doctor {
        /// Check local tools and configuration without contacting providers
        #[arg(long)]
        offline: bool,
    },
    /// Optional Gmail sending guide: cmail send-as
    #[command(long_about = "Optional manual Gmail sending guide. Requires a terminal and configured receiving.")]
    SendAs,
    /// Free outbound email with Cloudflare Email Sending
    Sending {
        #[command(subcommand)]
        command: Option<SendingCommand>,
    },
    /// Send a plain-text message to your own verified inbox
    #[command(long_about = NOTIFY_ABOUT)]
    Notify(NotifyArgs),
    /// Manage private configuration
    Config {
        #[command(subcommand)]
        command: Option<ConfigCommand>,
    },
    /// Manage the configured domains
    #[command(long_about = DOMAINS_ABOUT)]
    Domains {
        #[command(subcommand)]
        command: Option<DomainsCommand>,
    },
    /// Open the desktop app
    #[command(long_about = APP_ABOUT)]
    App {
        /// Create a launcher app in ~/Applications that opens cmail (macOS)
        #[arg(long)]
        install_launcher: bool,
    },
    /// Print bash, zsh, or fish completions
    #[command(long_about = COMPLETION_ABOUT)]
    Completion {
        #[arg(value_enum)]
        shell: Shell,
    },
}

#[derive(Args, Debug, Default)]
pub struct SetupArgs {
    /// Registrar handling (default: REGISTRAR setting, else manual). godaddy opts in to gddy
    /// automation: nameserver changes need confirmation; domain purchase is offered only in
    /// this mode and needs the domain typed at a terminal
    #[arg(long, value_enum, value_name = "REGISTRAR")]
    pub registrar: Option<Registrar>,
    /// Receiving inbox (default: DEST_EMAIL setting)
    #[arg(long, value_name = "EMAIL", value_parser = NonEmptyStringValueParser::new())]
    pub destination: Option<String>,
    /// Unique comma-separated local parts (default: ADDRESSES setting)
    #[arg(long, value_name = "LIST", value_parser = NonEmptyStringValueParser::new())]
    pub addresses: Option<String>,
    /// Read-only plan; requires existing credentials, never writes
    #[arg(long)]
    pub dry_run: bool,
    /// Limit each activation/verification wait
    #[arg(long, value_name = "SECONDS", default_value_t = 1200, value_parser = |value: &str| seconds(value).map(u64::from))]
    pub wait_timeout: u64,
}

#[derive(Args, Debug)]
pub struct ForwardArgs {
    /// Local part (hello) or LOCAL@DOMAIN
    pub address: String,
    /// New receiving inbox. If Cloudflare has not verified it yet, nothing
    /// changes: cmail offers to send the verification email; rerun after clicking it
    #[arg(long, value_name = "EMAIL", value_parser = NonEmptyStringValueParser::new())]
    pub destination: Option<String>,
    /// Save EMAIL and the current inbox for ADDRESS, to switch between them without typing.
    /// Changes no rule; EMAIL may still be unverified
    #[arg(long, value_name = "EMAIL", conflicts_with = "destination", value_parser = NonEmptyStringValueParser::new())]
    pub save: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum SendingCommand {
    /// Onboard the domain to Cloudflare Email Sending, keeping DMARC safe
    #[command(long_about = SENDING_ENABLE_ABOUT)]
    Enable(SendingEnableArgs),
}

#[derive(Args, Debug)]
pub struct SendingEnableArgs {
    /// When _dmarc is missing: auto asks, none waits for a hand-added p=none record,
    /// reject lets Cloudflare add p=reject
    #[arg(long, value_enum, value_name = "MODE", default_value = "auto")]
    pub dmarc: Dmarc,
    /// Read-only plan; never writes, prompts or opens a browser
    #[arg(long)]
    pub dry_run: bool,
    /// Limit the wait for a hand-added _dmarc record
    #[arg(long, value_name = "SECONDS", default_value_t = 1200, value_parser = |value: &str| seconds(value).map(u64::from))]
    pub wait_timeout: u64,
}

#[derive(Args, Debug)]
pub struct NotifyArgs {
    /// Message text; mutually exclusive with --stdin
    #[arg(value_name = "MESSAGE", conflicts_with = "stdin", value_parser = NonEmptyStringValueParser::new())]
    pub message: Option<String>,
    /// Read the message from standard input (one trailing newline is dropped)
    #[arg(long)]
    pub stdin: bool,
    /// Subject line (default: cmail notification)
    #[arg(long, value_name = "TEXT", value_parser = NonEmptyStringValueParser::new())]
    pub subject: Option<String>,
    /// Recipient; must be a verified destination address (default: DEST_EMAIL setting)
    #[arg(long, value_name = "EMAIL", value_parser = NonEmptyStringValueParser::new())]
    pub to: Option<String>,
    /// Sender local part, sent as LOCAL@DOMAIN (default: NOTIFY_FROM, else the first ADDRESSES entry)
    #[arg(long, value_name = "LOCAL", value_parser = NonEmptyStringValueParser::new())]
    pub from: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum ConfigCommand {
    /// Create private mode-600 configuration; preserve an existing one
    #[command(long_about = CONFIG_INIT_ABOUT)]
    Init,
    /// Show effective public settings and secret presence, never secret values
    #[command(long_about = CONFIG_SHOW_ABOUT)]
    Show,
    /// Check required settings and readiness; incomplete/invalid input exits 3
    Check,
    /// Update one documented setting atomically; secret keys require --stdin
    #[command(long_about = CONFIG_SET_ABOUT)]
    Set {
        /// Setting to update
        #[arg(value_name = "KEY", value_parser = PossibleValuesParser::new(KEYS), long_help = key_help())]
        key: String,
        /// Literal value; mutually exclusive with --stdin
        #[arg(value_name = "VALUE", conflicts_with = "stdin")]
        value: Option<String>,
        /// Read one value from standard input without echoing it
        #[arg(long)]
        stdin: bool,
        /// Change the token with this name, such as client, instead of the shared one; with
        /// --domain, that domain uses it from then on. Only with domains.json
        #[arg(long, value_name = "NAME", value_parser = NonEmptyStringValueParser::new())]
        name: Option<String>,
    },
    /// Move the settings of each domain from its own file to domains.json
    #[command(long_about = CONFIG_MIGRATE_ABOUT)]
    Migrate {
        /// Show what would change, and change nothing
        #[arg(long)]
        dry_run: bool,
        /// Change the files without asking; if the default file names no domain, no domain is the default
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Print the selected configuration path without creating it; JSON adds that of domains.json
    Path,
}

#[derive(Subcommand, Debug)]
pub enum DomainsCommand {
    /// List the domains, whether each is ready, and the default one
    List,
    /// Add a domain, with the shared tokens or a private file of its own; preserve an existing one
    Add {
        /// Domain name, such as example.org
        #[arg(value_name = "DOMAIN", value_parser = NonEmptyStringValueParser::new())]
        name: String,
    },
    /// Import existing configuration files, such as .env-example.org
    #[command(long_about = DOMAINS_IMPORT_ABOUT)]
    Import {
        /// Files to import; each names its domain in DOMAIN
        #[arg(value_name = "FILE", required = true)]
        files: Vec<std::path::PathBuf>,
    },
    /// Remove a domain's configuration; changes nothing at Cloudflare
    #[command(long_about = DOMAINS_REMOVE_ABOUT)]
    Remove {
        /// Domain to remove
        #[arg(value_name = "DOMAIN", value_parser = NonEmptyStringValueParser::new())]
        name: String,
        /// Remove without asking
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Show or change the domain used without --domain
    #[command(long_about = DOMAINS_DEFAULT_ABOUT)]
    Default {
        /// Configured domain to use from now on
        #[arg(value_name = "DOMAIN", value_parser = NonEmptyStringValueParser::new())]
        name: Option<String>,
    },
}

/// Everything commands need from the command line, after cross-option checks.
#[derive(Debug)]
pub struct Invocation {
    pub cli: Cli,
    pub json: bool,
    pub timeout: u32,
    pub verbose: bool,
    pub quiet: bool,
    pub command_path: String,
}

fn rgb(mode: &Mode, rgb: (u8, u8, u8), basic: AnsiColor) -> Option<Color> {
    match mode.tier {
        Tier::True => Some(Color::Rgb(RgbColor(rgb.0, rgb.1, rgb.2))),
        Tier::C256 => Some(Color::Ansi256(Ansi256Color(crate::style::to_256(rgb)))),
        Tier::C16 => Some(Color::Ansi(basic)),
        Tier::None => None,
    }
}

/// Help uses the accent role for flags and commands and the title role for headings.
fn styles(mode: &Mode) -> Styles {
    let accent = Style::new().bold().fg_color(rgb(mode, (0xb5, 0x40, 0x40), AnsiColor::BrightRed));
    Styles::styled()
        .header(Style::new().bold())
        .usage(Style::new().bold())
        .literal(accent)
        .placeholder(Style::new().dimmed())
        .valid(accent)
        .invalid(Style::new().bold().fg_color(rgb(mode, (0xdc, 0x4c, 0x4c), AnsiColor::BrightRed)))
        .error(Style::new().bold().fg_color(rgb(mode, (0xdc, 0x4c, 0x4c), AnsiColor::BrightRed)))
}

pub fn command(stdout: &Mode) -> clap::Command {
    let colored = stdout.styled && stdout.tier != Tier::None;
    Cli::command().styles(styles(stdout)).color(if colored { ColorChoice::Always } else { ColorChoice::Never })
}

/// Top-level help on stdout, for a bare `cmail` before a domain is configured.
pub fn print_help(stdout: &Mode) {
    let _ = command(stdout).print_help();
}

/// What each setting takes, for `config set --help`.
fn key_help() -> String {
    let lines = KEYS.iter().filter_map(|key| Some(format!("\n{key}: {}", accepted(key)?)));
    format!("Setting to update, and what it takes; an empty value clears it\n{}\n", lines.collect::<String>())
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for n in chars.by_ref() {
                if n.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// What a usage error says, in one line: with the missing arguments, the accepted values and the similar names
/// that clap puts on lines of their own, but without its usage and help lines.
fn usage_message(rendered: &str) -> String {
    let details = |line: &&str| !line.starts_with("Usage:") && !line.starts_with("For more information");
    let mut message = String::new();
    for line in rendered.lines().take_while(details).map(str::trim).filter(|line| !line.is_empty()) {
        let (joint, text) = match line.strip_prefix("tip: ") {
            _ if message.is_empty() => ("", line.trim_start_matches("error: ")),
            Some(tip) => (" — ", tip),
            None if message.ends_with(':') || line.starts_with('[') => (" ", line),
            None => (", ", line),
        };
        message.push_str(joint);
        message.push_str(text);
    }
    if message.is_empty() {
        message.push_str("invalid arguments");
    }
    message
}

/// The failing command's path, from clap's usage line ("Usage: cmail config set ...").
fn usage_path(rendered: &str) -> String {
    rendered
        .lines()
        .find_map(|l| l.trim().strip_prefix("Usage: cmail"))
        .map(|rest| {
            rest.split_whitespace()
                .take_while(|w| w.chars().all(|c| c.is_ascii_lowercase() || c == '-') && !w.starts_with('-'))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
}

/// The same from the arguments, for an error without a usage line, such as one about a value.
fn args_path(cmd: &mut clap::Command, words: &[String]) -> String {
    cmd.build(); // so that each command knows the global options
    let (mut current, mut path) = (&*cmd, Vec::new());
    let mut words = words.iter().take_while(|word| *word != "--");
    while let Some(word) = words.next() {
        let takes_value = |found: &dyn Fn(&clap::Arg) -> bool| {
            current.get_arguments().any(|arg| found(arg) && arg.get_action().takes_values())
        };
        if let Some(long) = word.strip_prefix("--") {
            if takes_value(&|arg| arg.get_long() == Some(long)) {
                words.next();
            }
        } else if let Some(shorts) = word.strip_prefix('-') {
            // The rest of the word is the value of the first option that takes one, else the next word is.
            let valued = shorts.char_indices().find(|(_, short)| takes_value(&|arg| arg.get_short() == Some(*short)));
            if valued.is_some_and(|(at, short)| at + short.len_utf8() == shorts.len()) {
                words.next();
            }
        } else if let Some(command) = current.find_subcommand(word) {
            path.push(command.get_name());
            current = command;
        } else {
            break;
        }
    }
    path.join(" ")
}

pub enum Parsed {
    Run(Box<Invocation>),
    /// Help or version printed, or a usage error: (exit code, error message, command path).
    Done(i32, Option<(String, String)>),
}

fn bool_env(key: &str) -> Result<bool, String> {
    match std::env::var(key).unwrap_or_default().as_str() {
        "" | "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(format!("{key} must be 0 or 1")),
    }
}

pub fn parse(args: Vec<std::ffi::OsString>, stdout: &Mode) -> Parsed {
    let mut cmd = command(stdout);
    // `cmail help --help` documents the help command itself.
    let words: Vec<String> = args.iter().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    if words.first().is_some_and(|w| w == "help") && words.iter().any(|w| w == "--help" || w == "-h") {
        cmd.build();
        let _ = cmd.find_subcommand_mut("help").expect("help subcommand").print_help();
        return Parsed::Done(0, None);
    }
    let matches = match cmd.try_get_matches_from_mut(args) {
        Ok(matches) => matches,
        Err(error) => {
            use clap::error::ErrorKind::*;
            if error.kind() == DisplayVersion {
                print!("{}", cmd.render_version()); // clap would name a command, such as cmail-list
                return Parsed::Done(0, None);
            }
            if error.kind() == DisplayHelp {
                let _ = error.print();
                return Parsed::Done(0, None);
            }
            let rendered = strip_ansi(&error.render().to_string());
            let path = match usage_path(&rendered) {
                path if path.is_empty() => args_path(&mut cmd, &words),
                path => path,
            };
            return Parsed::Done(2, Some((usage_message(&rendered), path)));
        }
    };
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(error) => return Parsed::Done(2, Some((strip_ansi(&error.to_string()), String::new()))),
    };
    let mut path = Vec::new();
    let mut current = &matches;
    while let Some((name, sub)) = current.subcommand() {
        path.push(name.to_string());
        current = sub;
    }
    let command_path = path.join(" ");
    let fail = |message: &str| Parsed::Done(2, Some((message.to_string(), command_path.clone())));

    let command = cli.command.as_ref();
    if let Some(Command::Config { command: None }) = command {
        let _ = cmd.find_subcommand_mut("config").expect("config").print_help();
        return Parsed::Done(0, None);
    }
    if let Some(Command::Sending { command: None }) = command {
        let _ = cmd.find_subcommand_mut("sending").expect("sending").print_help();
        return Parsed::Done(0, None);
    }

    if let Some(Command::Domains { command: None }) = command {
        let _ = cmd.find_subcommand_mut("domains").expect("domains").print_help();
        return Parsed::Done(0, None);
    }

    let json = match cli.global.format {
        Some(format) => format == Format::Json,
        None => match std::env::var("CMAIL_FORMAT").unwrap_or_default().as_str() {
            "" | "text" => false,
            "json" => true,
            _ => return fail("CMAIL_FORMAT must be text or json"),
        },
    };
    let timeout = match cli.global.timeout {
        Some(timeout) => timeout,
        None => match std::env::var("CMAIL_TIMEOUT").ok().filter(|v| !v.is_empty()) {
            None => 30,
            Some(value) => match value.parse::<u32>() {
                Ok(t) if (1..=999_999).contains(&t) && !value.starts_with('0') => t,
                _ => return fail("CMAIL_TIMEOUT must be a positive integer (at most 999999 seconds)"),
            },
        },
    };
    let (env_verbose, env_quiet) = match (bool_env("CMAIL_VERBOSE"), bool_env("CMAIL_QUIET")) {
        (Ok(true), Ok(true)) => return fail("CMAIL_VERBOSE and CMAIL_QUIET cannot both be 1"),
        (Ok(v), Ok(q)) => (v, q),
        (Err(message), _) | (_, Err(message)) => return fail(&message),
    };
    let verbose = cli.global.verbose || (env_verbose && !cli.global.quiet);
    let quiet = cli.global.quiet || (env_quiet && !cli.global.verbose);

    if cli.global.config.is_some() && matches!(command, Some(Command::Domains { .. })) {
        return fail("domains works on the default configuration and the files in domains/ beside it, not on --config");
    }
    if cli.global.domain.is_some() {
        match command {
            Some(Command::Domains { .. } | Command::Completion { .. }) => {
                return fail(&format!("{command_path} does not accept --domain"));
            }
            Some(Command::App { install_launcher: true }) => {
                return fail(
                    "app --install-launcher does not accept --domain: the launcher opens cmail for every domain",
                );
            }
            _ => {}
        }
    }
    if let Some(Command::Config { command: Some(ConfigCommand::Migrate { .. }) }) = command {
        if cli.global.config.is_some() {
            return fail("config migrate works on the default configuration and the files in domains/ beside it, not on --config");
        }
        if cli.global.domain.is_some() {
            return fail("config migrate is for every domain, so it does not accept --domain");
        }
    }
    if let Some(Command::Config { command: Some(ConfigCommand::Set { key, value, stdin, name }) }) = command {
        if !stdin && value.is_none() {
            return fail("config set needs KEY and VALUE, or KEY --stdin");
        }
        if name.is_some() && !is_secret(key) {
            return fail("--name is only for a token: CLOUDFLARE_API_TOKEN, CF_SENDING_TOKEN or GDDY_PAT");
        }
        // The name is not repeated: it can be a token pasted in the wrong place.
        if name.as_ref().is_some_and(|name| !token_name_valid(name)) {
            return fail("--name takes lowercase letters, digits and _, such as client");
        }
    }
    if let Some(Command::Notify(args)) = command {
        if !args.stdin && args.message.is_none() {
            return fail("notify needs MESSAGE, or --stdin with the message piped in");
        }
    }
    if json {
        // No command runs `list`, so it accepts JSON too.
        let allowed = matches!(
            command,
            None | Some(
                Command::Status
                    | Command::List
                    | Command::Doctor { .. }
                    | Command::Setup(_)
                    | Command::Sending { command: Some(SendingCommand::Enable(_)) }
                    | Command::Notify(_)
                    | Command::Config {
                        command: Some(ConfigCommand::Show | ConfigCommand::Check | ConfigCommand::Path)
                    }
                    | Command::Domains { .. }
            )
        );
        if !allowed {
            return fail("JSON is available for status, list, doctor, notify, domains, config show/check/path, setup --dry-run, and sending enable --dry-run");
        }
    }
    Parsed::Run(Box::new(Invocation { cli, json, timeout, verbose, quiet, command_path }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_tree_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn usage_path_from_rendered_error() {
        assert_eq!(usage_path("error: x\n\nUsage: cmail config set <KEY> [VALUE]\n"), "config set");
        assert_eq!(usage_path("Usage: cmail [OPTIONS] [COMMAND]"), "");
    }

    #[test]
    fn args_path_skips_options_and_their_values() {
        let path = |line: &str| args_path(&mut Cli::command(), &line.split(' ').map(String::from).collect::<Vec<_>>());
        assert_eq!(path("--config list config set DOMIAN x"), "config set");
        assert_eq!(path("-qc list --domain=status sending -v enable --dmarc foo"), "sending enable");
        assert_eq!(path("-clist setup --registrar foo"), "setup");
        assert_eq!(path("completion list"), "completion");
        assert_eq!(path("--timeout x"), "");
        assert_eq!(path("-- list"), "");
    }

    #[test]
    fn strip_ansi_removes_sgr() {
        assert_eq!(strip_ansi("\x1b[1merror:\x1b[0m x"), "error: x");
    }
}
