//! Choosing the domain of a GoDaddy setup on the Setup screen, before setup runs: sign in to GoDaddy,
//! then pick one of the account's domains, or type a new name to register. Cancel stops a sign-in
//! that is still waiting, and nothing more is sent. A new name is bought only
//! after a yes, with its price and agreements shown, and once its name is typed back. The name then
//! goes in the form, and setup changes its nameservers at GoDaddy once asked, after showing the
//! current and the new ones.
//!
//! gddy is looked for on PATH, then in the directories the app's operations get: an app opened from
//! Finder does not get the PATH a shell sets up.

use crate::site::Home;
use cmail::config::{self, Config, Overrides};
use cmail::context::Context;
use cmail::error::{die, Result};
use cmail::godaddy;

/// The Setup screen's button that starts [`choose`].
pub const CHOOSE: &str = "Choose GoDaddy domain";
/// The option for a name the account does not have yet.
pub const ANOTHER: &str = "Another name, to register";

/// The GoDaddy environment and token that a choice or a setup run uses. It has no `Debug`, so the token
/// cannot be printed.
#[derive(Clone, PartialEq)]
pub struct Account {
    pub env: String,
    pub pat: String,
}

impl Account {
    fn of(config: &Config) -> Account {
        Account { env: config.get("GDDY_ENV").into(), pat: config.get("GDDY_PAT").into() }
    }

    /// The one that the app's file gives now.
    pub fn read(home: &Home) -> Result<Account> {
        load(home).map(|config| Account::of(&config))
    }
}

/// A domain chosen or bought at GoDaddy, and the account it was chosen with.
#[derive(Clone)]
pub struct Chosen {
    pub domain: String,
    pub account: Account,
}

fn load(home: &Home) -> Result<Config> {
    let overrides = Overrides { registrar: Some("godaddy".into()), ..Overrides::default() };
    Config::load(home.file().to_path_buf(), &overrides)
}

/// Sign in to GoDaddy, then the domain to set up: one the account has, or a new one, bought once
/// approved. GDDY_ENV and GDDY_PAT come from the app's file, which this never changes.
pub fn choose(ctx: &Context<'_>, home: &Home) -> Result<Chosen> {
    let config = load(home)?;
    let domain = choose_domain(ctx, &config)?;
    Ok(Chosen { domain, account: Account::of(&config) })
}

fn choose_domain(ctx: &Context<'_>, config: &Config) -> Result<String> {
    godaddy::ensure_auth(ctx, config)?;
    ctx.check()?;
    let owned = godaddy::owned_domains(ctx, config)?;
    if owned.is_empty() {
        ctx.note("This GoDaddy account has no domains yet.");
    }
    let options: Vec<String> = owned.iter().cloned().chain([ANOTHER.to_string()]).collect();
    let Some(picked) = ctx.prompts.choose("Which domain should receive mail?", &options) else {
        return die("cancelled — no domain was chosen and nothing was bought");
    };
    if let Some(domain) = owned.get(picked) {
        return Ok(domain.clone());
    }
    let Some(typed) = ctx.prompts.ask("Domain to register at GoDaddy", false) else {
        return die("cancelled — nothing was bought");
    };
    let domain = typed.trim().to_ascii_lowercase();
    if !config::domain_valid(&domain) {
        return die(format!("{typed} is not a domain name; enter one such as example.com, without https:// or a path"));
    }
    godaddy::register_if_new(ctx, config, &domain)?;
    Ok(domain)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::tests::done;
    use crate::runner::{Kind, Operation, Workers};
    use crate::setup::tests::{open_with, press, settle_until, shown, type_into, writes, Window};
    use crate::setup::{CANCEL, CANCEL_CHOOSE, CONTINUE, GODADDY, PREVIEW, START};
    use crate::tests::{tree_text, TempDir};
    use cmail::error::Error;
    use eframe::egui;
    use eframe::egui::accesskit::Role;
    use egui_kittest::{kittest::Queryable, Harness};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    /// Signed out, and owns owned.example; example.com can be bought, and is the account's once
    /// bought. Only shell builtins: PATH has nothing on it. Nothing leaves this machine.
    const GDDY: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$0.log"
printf '%s\n' "$GDDY_PAT" >> "$0.pats"
case "$1 $2" in
  'auth status') echo '{"data":[]}' ;;
  'auth login') echo 'Opening https://sso.godaddy.example/authorize in your browser' >&2 ;;
  'domain list') echo '{"data":[{"domain":"owned.example"}]}' ;;
  'domain get')
    [ "$3" = owned.example ] || [ -e "$0.bought" ] || exit 1
    echo '{"data":{"nameServers":["ns1.registrar.example","ns2.registrar.example"]}}' ;;
  'domain available') echo "$3 is available" ;;
  'domain quote')
    echo '{"data":{"domain":"example.com","available":true,"price":"12.00","currency":"USD","quoteToken":"quote-1",
      "requiredAgreements":[{"title":"Terms","url":"https://example.com/terms"}]}}' ;;
  'domain purchase') : > "$0.bought" ;;
  'domain nameservers') ;;
  *) exit 99 ;;
esac
"#;

    const BUY: &str = "attempt registration via gddy now? (charges your GoDaddy account)";

    /// The fake that remembers each environment signed in to, so a later run reuses the login
    /// instead of signing in again.
    const GDDY_REMEMBERS: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$0.log"
printf '%s\n' "$GDDY_PAT" >> "$0.pats"
case "$1 $2" in
  'auth status')
    json=
    for f in "$0".logged-*; do
      [ -e "$f" ] || continue
      json="$json{\"env\":\"${f##*.logged-}\",\"expired\":false},"
    done
    echo "{\"data\":[${json%,}]}"
    ;;
  'auth login') : > "$0.logged-$4"; echo 'Opening https://sso.godaddy.example/authorize in your browser' >&2 ;;
  'domain list') echo '{"data":[{"domain":"example.com"}]}' ;;
  'domain get') echo '{"data":{"nameServers":["ns1.registrar.example","ns2.registrar.example"]}}' ;;
  'domain nameservers') ;;
  *) exit 99 ;;
esac
"#;
    const APPROVE: &str =
        "purchase example.com at the quoted price, including fees, and accept the displayed agreements?";
    const CURRENT: &str = r#"current nameservers: ["ns1.registrar.example","ns2.registrar.example"]"#;
    const DESIRED: &str = r#"desired nameservers: ["alice.ns.cloudflare.com","bob.ns.cloudflare.com"]"#;
    const SET: &str = "domain nameservers set --nameserver alice.ns.cloudflare.com --nameserver bob.ns.cloudflare.com example.com --env prod";

    /// The Setup screen for the app's file at `config`, opened as from Finder: gddy is not on PATH,
    /// and only the fake in `directory`'s tools is in the app's tool directories, so the real gddy
    /// can never run. Returns the fake's path.
    fn opened(directory: &TempDir, config: &Path) -> (Harness<'static, Window>, PathBuf) {
        let mut window = open_with(config, "active", Workers::default());
        let (workers, gddy) = finder(directory);
        window.state_mut().workers = workers;
        (window, gddy)
    }

    /// Workers that find only the fake in `directory`'s tools, with PATH set to have no gddy, as
    /// when the app is opened from Finder. Call it holding the environment lock, which puts PATH
    /// back. Returns the fake's path.
    fn finder(directory: &TempDir) -> (Workers, PathBuf) {
        let (tools, empty) = (directory.0.join("tools"), directory.0.join("empty"));
        std::fs::create_dir_all(&tools).unwrap();
        std::fs::create_dir_all(&empty).unwrap();
        let gddy = tools.join("gddy");
        std::fs::write(&gddy, GDDY).unwrap();
        std::fs::set_permissions(&gddy, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::env::set_var("PATH", &empty);
        assert_eq!(cmail::find_in_path("gddy"), None, "gddy must not be on PATH");
        (Workers::with_tool_dirs(vec![tools]), gddy)
    }

    /// Every gddy command so far, without its time limit.
    fn calls(gddy: &Path) -> Vec<String> {
        let log = std::fs::read_to_string(gddy.with_extension("log")).unwrap_or_default();
        log.lines().map(|line| line.split(" --timeout ").next().unwrap().to_string()).collect()
    }

    /// The fake with one case arm replaced, so a test can make a call wait.
    fn fake_with(gddy: &Path, from: &str, to: &str) {
        let script = std::fs::read_to_string(gddy).unwrap();
        let changed = script.replace(from, to);
        assert_ne!(changed, script, "the fake must contain: {from}");
        std::fs::write(gddy, changed).unwrap();
    }

    fn purchases(gddy: &Path) -> usize {
        calls(gddy).iter().filter(|call| call.starts_with("domain purchase")).count()
    }

    fn asked(window: &Harness<'_, Window>) -> Kind {
        window.state().dialog.front().map(|(question, _)| question.kind.clone()).expect("a question is open")
    }

    /// Press a button of the open question once it stays in place: a long question that follows
    /// another takes a few frames to settle where it is drawn, and a click goes where it was.
    fn reply(window: &mut Harness<'_, Window>, button: &str) {
        for _ in 0..10 {
            let before = window.get_by_label(button).rect();
            window.run();
            if window.get_by_label(button).rect() == before {
                break;
            }
        }
        press(window, button);
    }

    fn domain(window: &Harness<'_, Window>) -> String {
        window.get_by_role_and_label(Role::TextInput, "Domain").value().unwrap_or_default()
    }

    /// Choose GoDaddy, sign in, and take "another name": `typed`, which is then offered for sale.
    fn another_name(window: &mut Harness<'_, Window>, typed: &str) {
        window.get_by_label(GODADDY).click();
        window.run();
        press(window, CHOOSE);
        assert!(matches!(asked(window), Kind::Choose { .. }), "{:?}", asked(window));
        reply(window, ANOTHER);
        type_into(window, Role::TextInput, "Domain to register at GoDaddy", typed);
        reply(window, "OK");
    }

    /// Answer the purchase approval with `typed` (None: Cancel), once its question is open.
    fn approve(window: &mut Harness<'_, Window>, typed: Option<&str>) {
        assert_eq!(asked(window), Kind::Confirm(BUY.into()));
        reply(window, "Yes");
        assert_eq!(asked(window), Kind::TypePhrase { question: APPROVE.into(), phrase: "example.com".into() });
        // The price and the agreements are shown with the approval.
        let (question, _) = window.state().dialog.front().unwrap();
        let quote = question.shown.last().unwrap();
        assert!(quote.contains(r#""price": "12.00""#) && quote.contains("https://example.com/terms"), "{quote}");
        match typed {
            Some(typed) => {
                type_into(window, Role::TextInput, APPROVE, typed);
                reply(window, "OK");
            }
            None => reply(window, "Cancel"),
        }
        settle_until(window, |window| !window.wizard.busy());
    }

    #[test]
    fn godaddy_sign_in_choice_quote_purchase_and_nameserver_change_work_in_the_app() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let (mut window, gddy) = opened(&directory, &config);
        another_name(&mut window, "Example.com");
        // gddy's sign-in output is shown in the window, not on a terminal the app does not have.
        assert!(shown(&window, "Opening https://sso.godaddy.example/authorize in your browser"));
        assert!(shown(&window, "example.com is available"));
        approve(&mut window, Some("example.com"));
        window.get_by_label("GoDaddy domain chosen: example.com");
        assert_eq!(domain(&window), "example.com");
        assert_eq!(purchases(&gddy), 1);
        assert!(!config.exists(), "choosing writes no file");

        type_into(&mut window, Role::TextInput, "Inbox that receives the mail", "owner@example.net");
        type_into(&mut window, Role::PasswordInput, "Cloudflare API token", "synthetic-token");
        press(&mut window, START);
        window.get_by_label(&format!("Set up example.com with {}?", config.display()));
        reply(&mut window, "Yes");
        assert_eq!(asked(&window), Kind::Confirm("apply nameserver change".into()));
        reply(&mut window, "Yes");
        window.get_by_label("Receiving is set up");
        assert_eq!(writes(&window), ["POST /zones/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/email/routing/rules"]);
        let saved = Config::saved(config).unwrap();
        assert_eq!((saved.get("DOMAIN"), saved.get("REGISTRAR")), ("example.com", "godaddy"));
        assert_eq!(
            calls(&gddy),
            [
                "auth status --json",
                "auth login --env prod",
                "domain list --env prod --json",
                "domain get example.com --env prod",
                "domain available example.com --env prod",
                "domain quote example.com --env prod --json --fields all",
                "domain purchase --quote-token quote-1 --agree --confirm --env prod",
                // Start setup: the fake is never signed in, so it signs in again.
                "auth status --json",
                "auth login --env prod",
                "domain get example.com --env prod --json",
                SET,
            ]
        );
    }

    #[test]
    fn an_owned_domain_is_chosen_without_buying_anything() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let (mut window, gddy) = opened(&directory, &config);
        window.get_by_label(GODADDY).click();
        window.run();
        press(&mut window, CHOOSE);
        assert_eq!(
            asked(&window),
            Kind::Choose {
                question: "Which domain should receive mail?".into(),
                options: vec!["owned.example".into(), ANOTHER.into()]
            }
        );
        reply(&mut window, "owned.example");
        window.get_by_label("GoDaddy domain chosen: owned.example");
        assert_eq!(domain(&window), "owned.example");
        assert_eq!(calls(&gddy), ["auth status --json", "auth login --env prod", "domain list --env prod --json"]);
    }

    #[test]
    fn an_account_with_no_domains_shows_the_note_and_offers_only_another_name() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let (mut window, gddy) = opened(&directory, &config);
        // The account owns no domain: the list comes back empty.
        fake_with(
            &gddy,
            "'domain list') echo '{\"data\":[{\"domain\":\"owned.example\"}]}' ;;",
            "'domain list') echo '{\"data\":[]}' ;;",
        );
        window.get_by_label(GODADDY).click();
        window.run();
        press(&mut window, CHOOSE);
        assert!(shown(&window, "This GoDaddy account has no domains yet."));
        assert_eq!(
            asked(&window),
            Kind::Choose { question: "Which domain should receive mail?".into(), options: vec![ANOTHER.into()] }
        );
        assert_eq!(purchases(&gddy), 0);
    }

    #[test]
    fn cancelling_the_name_to_register_buys_nothing_and_leaves_the_domain_field_empty() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let (mut window, gddy) = opened(&directory, &config);
        window.get_by_label(GODADDY).click();
        window.run();
        press(&mut window, CHOOSE);
        reply(&mut window, ANOTHER);
        // Cancel the "Domain to register at GoDaddy" prompt instead of typing a name.
        reply(&mut window, "Cancel");
        window.get_by_label("No GoDaddy domain chosen: cancelled — nothing was bought");
        assert_eq!(purchases(&gddy), 0);
        assert_eq!(domain(&window), "");
    }

    #[test]
    fn a_domain_chosen_in_one_environment_is_set_up_in_it_without_a_second_sign_in() {
        let directory = TempDir::new();
        // The app's file holds the ote environment; the domain's own file, which Start setup reads,
        // holds prod, so the two disagree unless the run carries the environment it was chosen with.
        let config = directory.config("GDDY_ENV=ote\n");
        let own = directory.0.join("domains").join("example.com.env");
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(&own, "GDDY_ENV=prod\n").unwrap();
        std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o600)).unwrap();
        let (mut window, gddy) = opened(&directory, &config);
        std::fs::write(&gddy, GDDY_REMEMBERS).unwrap();
        std::fs::set_permissions(&gddy, std::fs::Permissions::from_mode(0o700)).unwrap();

        window.get_by_label(GODADDY).click();
        window.run();
        press(&mut window, CHOOSE);
        reply(&mut window, "example.com");
        window.get_by_label("GoDaddy domain chosen: example.com");
        assert_eq!(domain(&window), "example.com");

        type_into(&mut window, Role::TextInput, "Inbox that receives the mail", "owner@example.net");
        type_into(&mut window, Role::PasswordInput, "Cloudflare API token", "synthetic-token");
        press(&mut window, START);
        window.get_by_label(&format!("Set up example.com with {}?", own.display()));
        reply(&mut window, "Yes");
        assert_eq!(asked(&window), Kind::Confirm("apply nameserver change".into()));
        reply(&mut window, "Yes");
        window.get_by_label("Receiving is set up");

        let calls = calls(&gddy);
        assert_eq!(
            calls.iter().filter(|call| call.starts_with("auth login")).count(),
            1,
            "the first sign-in is reused, not repeated: {calls:?}"
        );
        assert!(
            calls.iter().filter(|call| call.contains("--env")).all(|call| call.contains("--env ote")),
            "every call uses the environment the domain was chosen in: {calls:?}"
        );
        let saved = Config::saved(own.clone()).unwrap();
        assert_eq!(saved.get("GDDY_ENV"), "ote", "the domain's file is saved with the chosen environment");
        assert_eq!(saved.get("GDDY_PAT"), "", "and with the chosen file's empty token");
        assert_eq!(std::fs::read_to_string(&config).unwrap(), "GDDY_ENV=ote\n", "the app's file is not changed");
    }

    /// The app's file with this GoDaddy token, in the split layout beside another domain, or as a single file.
    fn with_token(directory: &TempDir, split: bool, token: &str) -> PathBuf {
        let path = directory.config(&format!("GDDY_PAT={token}\n"));
        if !split {
            return path;
        }
        let env = path.with_file_name(".env");
        std::fs::rename(&path, &env).unwrap();
        let store = directory.0.join("domains.json");
        std::fs::write(&store, r#"{"version": 1, "domains": {"other.example": {}}}"#).unwrap();
        std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o600)).unwrap();
        env
    }

    /// The Setup screen with example.com chosen at GoDaddy, and the rest of the form filled in.
    fn chosen(directory: &TempDir, config: &Path) -> (Harness<'static, Window>, PathBuf) {
        let (mut window, gddy) = opened(directory, config);
        std::fs::write(&gddy, GDDY_REMEMBERS).unwrap();
        window.get_by_label(GODADDY).click();
        window.run();
        press(&mut window, CHOOSE);
        reply(&mut window, "example.com");
        type_into(&mut window, Role::TextInput, "Inbox that receives the mail", "owner@example.net");
        type_into(&mut window, Role::PasswordInput, "Cloudflare API token", "synthetic-token");
        (window, gddy)
    }

    /// The token that each gddy command so far got, empty for none.
    fn tokens(gddy: &Path) -> Vec<String> {
        let log = std::fs::read_to_string(gddy.with_extension("pats")).unwrap_or_default();
        log.lines().map(str::to_string).collect()
    }

    #[test]
    fn setup_keeps_a_shared_token_that_another_program_saves_while_it_asks() {
        for token in ["", "chosen-pat"] {
            let directory = TempDir::new();
            let env = with_token(&directory, true, token);
            let (mut window, gddy) = chosen(&directory, &env);
            press(&mut window, START);
            window.get_by_label(&format!("Set up example.com with {}?", env.display()));
            std::fs::write(&env, "GDDY_PAT=replaced-pat\n").unwrap();
            reply(&mut window, "Yes");
            reply(&mut window, "Yes");
            window.get_by_label("Receiving is set up");
            assert_eq!(Config::saved(env).unwrap().get("GDDY_PAT"), "replaced-pat", "{token:?}");
            let sent = tokens(&gddy);
            assert!(calls(&gddy).contains(&SET.to_string()));
            assert_eq!(sent, vec![token; calls(&gddy).len()], "chosen and set up alike");
        }
    }

    const CHANGED: &str = "The GoDaddy token or environment changed after example.com was chosen. Press Choose GoDaddy domain to choose it again.";

    #[test]
    fn a_changed_environment_stops_only_the_domain_chosen_before_it() {
        let directory = TempDir::new();
        let config = with_token(&directory, false, "chosen-pat");
        let (mut window, _) = chosen(&directory, &config);
        std::fs::write(&config, "GDDY_ENV=ote\nGDDY_PAT=chosen-pat\n").unwrap();
        press(&mut window, START);
        window.get_by_label(CHANGED);
        window.state_mut().wizard.prefill("other.example", false);
        window.run();
        type_into(&mut window, Role::TextInput, "Inbox that receives the mail", "owner@example.net");
        type_into(&mut window, Role::PasswordInput, "Cloudflare API token", "synthetic-token");
        press(&mut window, START);
        window.get_by_label(&format!("Set up other.example with {}?", config.display()));
    }

    #[test]
    fn a_domain_is_chosen_again_when_the_account_changed_since() {
        for split in [false, true] {
            let directory = TempDir::new();
            let config = with_token(&directory, split, "chosen-pat");
            let (mut window, gddy) = chosen(&directory, &config);
            let before = calls(&gddy).len();
            std::fs::write(&config, "GDDY_PAT=replaced-pat\n").unwrap();
            for button in [PREVIEW, START] {
                press(&mut window, button);
                window.get_by_label(CHANGED);
                assert!(window.state().dialog.is_empty(), "nothing is asked");
                assert!(!shown(&window, "GoDaddy domain chosen") && !shown(&window, "Start setup sets it up"));
            }
            assert_eq!(calls(&gddy).len(), before, "and nothing is sent");
            assert_eq!(std::fs::read_to_string(&config).unwrap(), "GDDY_PAT=replaced-pat\n", "{split}");

            press(&mut window, CHOOSE);
            reply(&mut window, "example.com");
            assert_eq!(window.query_all_by_label(CHANGED).count(), 0);
            press(&mut window, START);
            reply(&mut window, "Yes");
            reply(&mut window, "Yes");
            window.get_by_label("Receiving is set up");
            let sent = tokens(&gddy);
            assert!(sent[before..].iter().all(|sent| sent == "replaced-pat"), "{sent:?}");
            assert_eq!(Config::saved(config).unwrap().get("GDDY_PAT"), "replaced-pat", "{split}");
        }
    }

    #[test]
    fn a_typed_cloudflare_token_replaces_the_shared_one_only_after_a_yes() {
        for (button, shared, own) in [("Yes", "synthetic-token", ""), ("No", "shared-token", "synthetic-token")] {
            let directory = TempDir::new();
            let env = with_token(&directory, true, "chosen-pat");
            std::fs::write(&env, "CLOUDFLARE_API_TOKEN=shared-token\nGDDY_PAT=chosen-pat\n").unwrap();
            let (mut window, _) = chosen(&directory, &env);
            press(&mut window, START);
            reply(&mut window, "Yes");
            let Kind::Confirm(question) = asked(&window) else { panic!("{:?}", asked(&window)) };
            assert_eq!(
                question,
                "replace CLOUDFLARE_API_TOKEN with the new token? 2 domains use it: other.example, example.com. The new token needs access to each of them. No keeps that token and saves the new one for example.com only"
            );
            assert!(!shown(&window, "synthetic-token"), "the token is never shown");
            reply(&mut window, button);
            assert_eq!(asked(&window), Kind::Confirm("apply nameserver change".into()));
            reply(&mut window, "Yes");
            window.get_by_label("Receiving is set up");
            let saved = Config::saved(env.clone()).unwrap();
            assert_eq!(saved.get("CLOUDFLARE_API_TOKEN"), shared);
            assert_eq!(saved.get("CLOUDFLARE_API_TOKEN__EXAMPLE_COM"), own);
            let used = Config::saved_in_split(env, "example.com").unwrap();
            assert_eq!(used.get("CLOUDFLARE_API_TOKEN"), "synthetic-token");
        }
    }

    #[test]
    fn a_rerun_after_a_stop_uses_the_token_that_was_replaced_since() {
        let directory = TempDir::new();
        let env = with_token(&directory, true, "expired-pat");
        let (mut window, gddy) = chosen(&directory, &env);
        press(&mut window, START);
        reply(&mut window, "Yes");
        reply(&mut window, "No"); // to the nameserver change
        window.get_by_label("Setup stopped");
        let before = calls(&gddy).len();
        std::fs::write(&env, "CLOUDFLARE_API_TOKEN=synthetic-token\nGDDY_PAT=replaced-pat\n").unwrap();
        press(&mut window, CONTINUE); // the first run saved the domain and its token
        reply(&mut window, "Yes");
        reply(&mut window, "Yes");
        window.get_by_label("Receiving is set up");
        assert!(tokens(&gddy)[before..].iter().all(|sent| sent == "replaced-pat"), "{:?}", tokens(&gddy));
    }

    #[test]
    fn buying_a_domain_requires_typing_its_name() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let (mut window, gddy) = opened(&directory, &config);
        let declined = "No GoDaddy domain chosen: purchase declined — no purchase requested; check GoDaddy orders/domain ownership, then re-run setup on the Setup screen when ready";
        for typed in [Some("Example.com"), Some("example.com "), Some("owned.example"), Some(""), None] {
            another_name(&mut window, "example.com");
            approve(&mut window, typed);
            window.get_by_label(declined);
            assert_eq!(purchases(&gddy), 0, "{typed:?}");
            assert_eq!(domain(&window), "", "{typed:?}");
        }
        another_name(&mut window, "example.com");
        approve(&mut window, Some("example.com"));
        assert_eq!(purchases(&gddy), 1);
        assert_eq!(domain(&window), "example.com");
    }

    #[test]
    fn a_name_that_is_not_a_domain_or_a_cancelled_choice_buys_nothing() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let (mut window, gddy) = opened(&directory, &config);
        another_name(&mut window, "https://example.com/");
        window.get_by_label("No GoDaddy domain chosen: https://example.com/ is not a domain name; enter one such as example.com, without https:// or a path");
        assert_eq!(
            calls(&gddy).last().map(String::as_str),
            Some("domain list --env prod --json"),
            "no gddy call after it"
        );

        press(&mut window, CHOOSE);
        reply(&mut window, "Cancel");
        window.get_by_label("No GoDaddy domain chosen: cancelled — no domain was chosen and nothing was bought");
        assert_eq!(purchases(&gddy), 0);
        assert_eq!(domain(&window), "");
        assert_eq!(writes(&window), Vec::<String>::new());
    }

    #[test]
    fn a_choice_started_from_the_keyboard_gives_the_focus_back_to_its_button() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let (mut window, _) = opened(&directory, &config);
        window.get_by_label(GODADDY).click();
        window.run();
        window.get_by_label(CHOOSE).focus();
        window.run();
        window.key_press(egui::Key::Enter);
        settle_until(&mut window, |window| !window.dialog.is_empty());
        reply(&mut window, "Cancel");
        settle_until(&mut window, |window| !window.wizard.busy());
        window.get_by_label("No GoDaddy domain chosen: cancelled — no domain was chosen and nothing was bought");
        assert!(window.get_by_label(CHOOSE).is_focused(), "the button pressed gets the focus back");
    }

    #[test]
    fn while_a_domain_is_being_chosen_the_screen_words_the_choice_not_setup() {
        let directory = TempDir::new();
        let config = directory.0.join("config.env");
        let (mut window, _) = opened(&directory, &config);
        window.get_by_label(GODADDY).click();
        window.run();
        press(&mut window, CHOOSE);
        // The choice question is open, so the operation still runs and the busy block is drawn.
        assert!(matches!(asked(&window), Kind::Choose { .. }), "{:?}", asked(&window));
        // While a GoDaddy domain is being chosen, the screen does not say setup is running.
        assert!(shown(&window, "The form is off until the domain choice ends."));
        assert!(!shown(&window, "The form is off until setup ends."), "{}", tree_text(&window).join("\n"));
        // The stop button names the choice, not setup.
        window.get_by_label(CANCEL_CHOOSE);
        assert_eq!(window.query_all_by_label(CANCEL).count(), 0, "no Cancel setup button while choosing");
        reply(&mut window, "Cancel");
        settle_until(&mut window, |window| !window.wizard.busy());
        window.get_by_label("No GoDaddy domain chosen: cancelled — no domain was chosen and nothing was bought");
    }

    #[test]
    fn a_stop_before_sign_in_sends_nothing() {
        let _environment = crate::tests::environment();
        let directory = TempDir::new();
        let (workers, gddy) = finder(&directory);
        let (release, released) = std::sync::mpsc::channel::<()>();
        let config = directory.0.join("config.env");
        let operation = Operation::start(&workers, &egui::Context::default(), move |ctx| {
            released.recv().unwrap();
            choose(ctx, &config.into()).map(|chosen| chosen.domain)
        });
        operation.stop_waiting();
        release.send(()).unwrap();
        let (result, _) = done(&operation);
        assert!(matches!(result, Err(Error::Cancelled(_))), "{result:?}");
        assert!(calls(&gddy).is_empty(), "a run already stopped sends nothing: {:?}", calls(&gddy));
    }

    #[test]
    fn a_cancel_during_sign_in_ends_it_within_seconds_and_sends_nothing_more() {
        let _environment = crate::tests::environment();
        let directory = TempDir::new();
        let (workers, gddy) = finder(&directory);
        // A sign-in that waits for the browser flow, as the real gddy does. /bin/sleep, not sleep:
        // the fake runs with an empty PATH, so only builtins and absolute paths work.
        fake_with(
            &gddy,
            "'auth login') echo 'Opening https://sso.godaddy.example/authorize in your browser' >&2 ;;",
            "'auth login') echo 'Opening https://sso.godaddy.example/authorize in your browser' >&2; /bin/sleep 30 ;;",
        );
        let config = directory.0.join("config.env");
        let operation = Operation::start(&workers, &egui::Context::default(), move |ctx| {
            choose(ctx, &config.into()).map(|chosen| chosen.domain)
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while !calls(&gddy).iter().any(|call| call.starts_with("auth login")) {
            assert!(Instant::now() < deadline, "the sign-in never started");
            std::thread::sleep(Duration::from_millis(5));
        }
        let started = Instant::now();
        operation.stop_waiting();
        let (result, _) = done(&operation);
        assert!(started.elapsed() < Duration::from_secs(5), "the cancelled sign-in took {:?}", started.elapsed());
        assert!(matches!(result, Err(Error::Cancelled(_))), "{result:?}");
        assert_eq!(
            calls(&gddy),
            ["auth status --json", "auth login --env prod"],
            "nothing more is sent after the cancelled sign-in"
        );
    }

    #[test]
    fn a_cancel_while_the_status_is_read_starts_no_sign_in() {
        let _environment = crate::tests::environment();
        let directory = TempDir::new();
        let (workers, gddy) = finder(&directory);
        // A status read that takes a moment, so the stop lands while it runs.
        fake_with(
            &gddy,
            "'auth status') echo '{\"data\":[]}' ;;",
            "'auth status') /bin/sleep 1; echo '{\"data\":[]}' ;;",
        );
        let config = directory.0.join("config.env");
        let operation = Operation::start(&workers, &egui::Context::default(), move |ctx| {
            choose(ctx, &config.into()).map(|chosen| chosen.domain)
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while calls(&gddy).is_empty() {
            assert!(Instant::now() < deadline, "the status read never started");
            std::thread::sleep(Duration::from_millis(5));
        }
        operation.stop_waiting();
        let (result, _) = done(&operation);
        assert!(matches!(result, Err(Error::Cancelled(_))), "{result:?}");
        assert_eq!(calls(&gddy), ["auth status --json"], "no sign-in is started once the run is stopped");
    }

    #[test]
    fn a_domain_at_godaddy_shows_its_current_and_new_nameservers_before_they_change() {
        let directory = TempDir::new();
        let text = "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nREGISTRAR=godaddy\nCLOUDFLARE_API_TOKEN=synthetic-token\n";
        let config = directory.config(text);
        let (mut window, gddy) = opened(&directory, &config);
        std::fs::write(gddy.with_extension("bought"), "").unwrap(); // the account has example.com
        assert_eq!(window.query_all_by_label(GODADDY).count(), 0, "a continued domain keeps its file's registrar");
        press(&mut window, CONTINUE);
        reply(&mut window, "Yes");
        assert_eq!(asked(&window), Kind::Confirm("apply nameserver change".into()));
        let (question, _) = window.state().dialog.front().unwrap();
        for line in [CURRENT, DESIRED] {
            assert!(question.shown.iter().any(|shown| shown == line), "{line}: {:?}", question.shown);
            assert!(shown(&window, line), "{line} is on screen");
        }
        assert!(!calls(&gddy).contains(&SET.to_string()), "nothing is changed before the answer");
        reply(&mut window, "No");
        window.get_by_label("Setup stopped");
        assert!(shown(&window, "Stopped: aborted before nameserver change"));
        assert!(!calls(&gddy).contains(&SET.to_string()));
        assert_eq!(writes(&window), Vec::<String>::new());
        assert_eq!(window.query_all_by_label(CANCEL).count(), 0, "setup has ended");
    }
}
