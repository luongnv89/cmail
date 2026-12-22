//! `send-as` driven by scripted answers, in this process and without a terminal.

#[allow(dead_code)] // this file needs only part of it
mod support;

use cmail::context::Context;
use cmail::error::Error;
use cmail::send_as::SendAs;
use support::{Answer, Fixture, Scripted, LAYOUTS};

#[test]
fn the_guide_waits_for_the_user_and_sends_nothing() {
    for layout in LAYOUTS {
        let fixture =
            Fixture::with(layout, "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=contact,hello\n");
        for (answers, followed) in [(vec![Answer::Yes], true), (vec![], false)] {
            let prompts = Scripted::new(answers);
            assert_eq!(SendAs::load(fixture.source()).unwrap().run_in(&Context::new(&prompts)), followed);
            let said = prompts.transcript();
            assert_eq!(said[0], "step: Send FROM your custom address (optional, manual, ~5 min)");
            assert!(said[1].starts_with("result: Only needed if you want to SEND"), "{said:?}");
            assert!(said[1].contains("Username    : owner@example.net\n"), "{said:?}");
            assert!(said[1].contains("(first of: contact@example.com)\n"), "{said:?}");
            assert_eq!(
                said[2..5],
                [
                    "open: https://myaccount.google.com/apppasswords",
                    "open: https://mail.google.com/mail/u/0/#settings/accounts",
                    "pause",
                ]
            );
            // Only someone who went on is reminded of what is left.
            assert_eq!(said.len(), if followed { 6 } else { 5 }, "{said:?}");
        }
        assert_eq!(fixture.requests(), 0);
    }
}

#[test]
fn receiving_must_be_set_up_first() {
    for layout in LAYOUTS {
        let fixture = Fixture::with(layout, "DOMAIN=example.com\nDEST_EMAIL=\n");
        let result = SendAs::load(fixture.source());
        assert!(matches!(result.err(), Some(Error::Config(message)) if message.starts_with("no DEST_EMAIL in config")));
    }
}

/// Every byte the guide says, so building it another way cannot change what `cmail send-as` prints.
#[test]
fn the_guide_says_exactly_this() {
    let guide = r#"Only needed if you want to SEND from your custom address. Receiving already
works without it. This guide needs owner@example.net to be a Gmail/Google account
that can use App Passwords.

Automating Gmail aliases needs Google's restricted gmail.settings.* scope
(a verified OAuth app — overkill here). Do it once by hand:

  1. Gmail -> Settings -> See all settings -> "Accounts and Import"
  2. "Send mail as" -> "Add another email address"
  3. Name + your custom address (first of: contact@example.com)
  4. SMTP settings — IMPORTANT, replace what Gmail pre-fills:
       SMTP server : smtp.gmail.com
       Port        : 587
       Username    : owner@example.net
       Password    : Google App Password (NOT your Gmail password)
         -> Google Account -> Security -> 2-Step Verification
            -> App passwords -> generate one for "Mail"
  5. Gmail emails a confirmation code to your custom address — it lands
     back in your Gmail via Cloudflare forwarding. Paste the code.

Repeat per extra address, or use "Send mail as" -> make default.

If blocked:
  - App passwords unavailable: enable 2-Step Verification on the SMTP
    account. Work/school policy, Advanced Protection or security-key-only
    settings may prevent App Passwords; ask your administrator or use an
    approved SMTP provider. Do not disable security controls to work around it.
  - SMTP rejected: check server/port, TLS, the full account username and a
    current App Password (not your normal password). If revoked, generate a
    new one privately. Check account security alerts or ask your administrator.
    Retry "Add another email address" after resolving the SMTP issue.
  - Confirmation missing: check Spam/All Mail, verify the Cloudflare
    destination is confirmed, the address rule points to it, and Email Routing
    and DNS/MX are active. Resolve any pending steps with cmail setup, then
    resend the Gmail confirmation (cmail status shows the saved state). Do not mark the alias ready without it.

Verify from a DIFFERENT mailbox (not owner@example.net):
  - Send to contact@example.com and confirm it arrives at owner@example.net.
  - Send from Gmail using the custom From address to that different mailbox;
    check delivery, the From address, Spam and replies back to your alias.
"#;
    for layout in LAYOUTS {
        let config = "DOMAIN=example.com\nDEST_EMAIL=owner@example.net\nADDRESSES=contact,hello\n";
        let fixture = Fixture::with(layout, config);
        let prompts = Scripted::new(vec![Answer::Yes]);
        assert!(SendAs::load(fixture.source()).unwrap().run_in(&Context::new(&prompts)));
        assert_eq!(
            prompts.transcript(),
            [
                "step: Send FROM your custom address (optional, manual, ~5 min)".to_string(),
                format!("result: {guide}"),
                "open: https://myaccount.google.com/apppasswords".into(),
                "open: https://mail.google.com/mail/u/0/#settings/accounts".into(),
                "pause".into(),
                "note: manual Gmail setup is not automatically verified — complete confirmation and both mailbox tests above; re-open Gmail settings to resume if needed".into(),
            ]
        );
    }
}
