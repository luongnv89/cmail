//! `cmail send-as`: the optional manual guide to sending from a custom address in Gmail.

use crate::config::{Config, Source};
use crate::context::Context;
use crate::error::{config_error, Problem, Result, Step};

/// The guide with its configuration loaded and checked.
pub struct SendAs(Config);

impl SendAs {
    pub fn load(source: impl Into<Source>) -> Result<SendAs> {
        let source = source.into();
        let config = Config::load(source.path.clone(), &source.overrides())?;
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
        Ok(SendAs(config))
    }

    /// Show the guide and wait until the user has followed it; false when they did not continue.
    #[must_use]
    pub fn run_in(&self, ctx: &Context<'_>) -> bool {
        let config = &self.0;
        let (dest, domain) = (config.get("DEST_EMAIL"), config.get("DOMAIN"));
        let first = config.addresses().first().cloned().unwrap_or_default();
        ctx.step("Send FROM your custom address (optional, manual, ~5 min)");
        ctx.result(&format!(
            "Only needed if you want to SEND from your custom address. Receiving already
works without it. This guide needs {dest} to be a Gmail/Google account
that can use App Passwords.

Automating Gmail aliases needs Google's restricted gmail.settings.* scope
(a verified OAuth app — overkill here). Do it once by hand:

  1. Gmail -> Settings -> See all settings -> \"Accounts and Import\"
  2. \"Send mail as\" -> \"Add another email address\"
  3. Name + your custom address (first of: {first}@{domain})
  4. SMTP settings — IMPORTANT, replace what Gmail pre-fills:
       SMTP server : smtp.gmail.com
       Port        : 587
       Username    : {dest}
       Password    : Google App Password (NOT your Gmail password)
         -> Google Account -> Security -> 2-Step Verification
            -> App passwords -> generate one for \"Mail\"
  5. Gmail emails a confirmation code to your custom address — it lands
     back in your Gmail via Cloudflare forwarding. Paste the code.

Repeat per extra address, or use \"Send mail as\" -> make default.

If blocked:
  - App passwords unavailable: enable 2-Step Verification on the SMTP
    account. Work/school policy, Advanced Protection or security-key-only
    settings may prevent App Passwords; ask your administrator or use an
    approved SMTP provider. Do not disable security controls to work around it.
  - SMTP rejected: check server/port, TLS, the full account username and a
    current App Password (not your normal password). If revoked, generate a
    new one privately. Check account security alerts or ask your administrator.
    Retry \"Add another email address\" after resolving the SMTP issue.
  - Confirmation missing: check Spam/All Mail, verify the Cloudflare
    destination is confirmed, the address rule points to it, and Email Routing
    and DNS/MX are active. Resolve any pending steps with cmail setup, then
    resend the Gmail confirmation (cmail status shows the saved state). Do not mark the alias ready without it.

Verify from a DIFFERENT mailbox (not {dest}):
  - Send to {first}@{domain} and confirm it arrives at {dest}.
  - Send from Gmail using the custom From address to that different mailbox;
    check delivery, the From address, Spam and replies back to your alias.
"
        ));
        ctx.prompts.open_link("https://myaccount.google.com/apppasswords");
        ctx.prompts.open_link("https://mail.google.com/mail/u/0/#settings/accounts");
        let followed = ctx.prompts.pause();
        if followed {
            ctx.note("manual Gmail setup is not automatically verified — complete confirmation and both mailbox tests above; re-open Gmail settings to resume if needed");
        }
        followed
    }
}
