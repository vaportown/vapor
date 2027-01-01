// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! `vapor harness login`: adds a login, or signs in to one again.
//!
//! The client's own sign-in runs in this terminal, so a password or a code only ever goes to
//! the client. Afterwards Vapor asks the client who is signed in.

use crate::client::VaporClient;
use crate::onboarding::logins::{self, Account, Place, Reading, name, needed_sign_in};
use crate::shared::{label, terminal_safe};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::process::Command;
use tokio::task::JoinHandle;
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, ExclusiveSlotMeta, ExclusiveSlotState,
    ProviderKind, Sharing,
};
use vapor_providers::{LOGIN_STATUS_TIMEOUT, agy_profile, claude_auth, sharing};

/// What people trip over on Claude's pages. The address goes in first, and then a field asks for
/// a code next to a button that says "Verify email address".
const CLAUDE_PAGES: &str = "\
Claude can ask you to sign in even if
claude.ai is open in that browser.
For an email verification code, open
the link in Claude’s newest email.
Enter that code on the sign-in page
in your browser.";

const GROK_PAGES: &str = "\
If you see both choices, use
“Sign in with Grok Build” for Cursor
or work SSO and “Sign in with Grok”
for a Grok account.
Unified accounts can use either.";

const USAGE: &str =
    "usage: vapor harness login <claude|codex|antigravity|grok|harness-id> [--private] [--default]";

const ELSEWHERE: &str = "This signs in on the computer that Vapor's daemon runs on. Run it there, \
or unset VAPOR_DAEMON_URL to use the daemon of this computer.";

/// Whose login to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Who {
    /// One more login of this client.
    New(ProviderKind),
    /// The login with this harness ID, again.
    Harness(String),
    Antigravity {
        id: Option<String>,
        private: bool,
        prefer: bool,
    },
}

/// Reads the words after `vapor harness login`.
pub(super) fn parse(words: impl Iterator<Item = String>) -> Result<Who, String> {
    let mut private = false;
    let mut prefer = false;
    let mut args = Vec::new();
    for arg in words {
        match arg.as_str() {
            "--private" if !private => private = true,
            "--default" if !prefer => prefer = true,
            _ => args.push(arg),
        }
    }
    let [who] = args.as_slice() else {
        return Err(format!("Name one client or one harness ID. {USAGE}"));
    };
    if private || prefer {
        let id = match who.as_str() {
            "agy" | "antigravity" if private => None,
            "agy" | "antigravity" => {
                return Err("Name the Antigravity login to use by default.".into());
            }
            name if name.is_empty()
                || name == "opencode"
                || ProviderKind::from_command(name).is_some() =>
            {
                return Err("Only Antigravity accepts --private and --default.".into());
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown option `{flag}`. {USAGE}"));
            }
            id => Some(id.to_owned()),
        };
        return Ok(Who::Antigravity {
            id,
            private,
            prefer,
        });
    }
    Ok(match who.as_str() {
        "opencode" => return Err("Run `vapor opencode login` to connect OpenCode.".into()),
        "" => return Err(format!("Name one client or one harness ID. {USAGE}")),
        flag if flag.starts_with('-') => return Err(format!("unknown option `{flag}`. {USAGE}")),
        id => ProviderKind::from_command(id).map_or_else(|| Who::Harness(id.to_owned()), Who::New),
    })
}

/// Returns 0 once the client confirms sign-in, even if the login is on hold.
pub(super) async fn run(who: Who) -> Result<i32, String> {
    crate::client::require_person_context("Signing in")?;
    vapor_providers::connections::allow_subscriptions()?;
    crate::client::local_endpoint().map_err(|_| ELSEWHERE)?;
    let home = vapor_os::paths::local_client_home().ok_or("Set HOME first.")?;
    let client = VaporClient::from_env()?;
    SignIn {
        client,
        home,
        person: Person::here(),
    }
    .run(who)
    .await
}

struct SignIn {
    client: VaporClient,
    home: PathBuf,
    person: Person,
}

/// Why an attempt ended without a login.
enum Failed {
    /// The person can fix this and try again.
    Because(String),
    /// Retrying in the same shell could overwrite someone else's login.
    UnsafeFolder(String),
    /// The person said no.
    Stopped,
}

/// A login that the client itself says is signed in.
struct Ready {
    id: AccountId,
    email: String,
}

impl From<String> for Failed {
    fn from(why: String) -> Self {
        Self::Because(why)
    }
}

enum Destination {
    Own(Place),
    Private(logins::Made),
}

/// What earlier attempts of this command did.
#[derive(Default)]
struct Progress {
    place: Option<Destination>,
    /// The client finished its sign-in. Only what comes after it is left to do.
    signed_in: bool,
    /// The Antigravity login that this command signed out to make room.
    replaced: Option<Account>,
}

impl SignIn {
    async fn run(mut self, who: Who) -> Result<i32, String> {
        let (client, row) = match who {
            Who::Antigravity {
                id,
                private,
                prefer,
            } => {
                let row = match id {
                    Some(id) => Some(self.find(&id).await?),
                    None => None,
                };
                return self.profile(row.as_ref(), private, prefer).await;
            }
            Who::New(client) => (client, None),
            Who::Harness(id) => {
                let row = self.find(&id).await?;
                if row.has_agy_profile() {
                    return self.profile(Some(&row), true, false).await;
                }
                (row.provider, Some(row))
            }
        };
        let mut progress = Progress::default();
        let stopped = loop {
            let attempt = match (client, &row) {
                (ProviderKind::Antigravity, row) => {
                    self.antigravity(row.as_ref(), &mut progress).await
                }
                (_, None) => self.add(client, &mut progress).await,
                (_, Some(row)) => self.renew(row, &mut progress).await,
            };
            let why = match attempt {
                Ok(Ready { id, email }) => {
                    println!("{} is signed in as {email}.", name(client));
                    let saved = self.find(&id.0).await?;
                    let folder = saved.config_dir.as_deref().map(Path::new);
                    if row.is_none() && folder.is_some_and(sharing::is_shared) {
                        println!(
                            "It uses the instructions and tools of your first {} login.",
                            name(client)
                        );
                    }
                    if vapor_core::ranking::operator_hold(&saved.readiness) {
                        println!(
                            "This login was paused in an earlier release.\nTo resume it, run this in your own terminal.\n  vapor harness unhold {}",
                            label(&id.0)
                        );
                    }
                    // Shows the login's usage at once. The daemon also reads it by itself, later.
                    tokio::select! {
                        _ = self.client.probe() => {}
                        () = tokio::time::sleep(Duration::from_secs(20)) => {}
                        _ = tokio::signal::ctrl_c() => {}
                    }
                    return Ok(0);
                }
                Err(Failed::Because(why)) => why,
                Err(Failed::UnsafeFolder(why)) => return Err(why),
                Err(Failed::Stopped) => break Ok(1),
            };
            if self.person.is_away() {
                break Err(why);
            }
            println!("\n{}", terminal_safe(&why));
            let again = "Press Enter to try again, or Ctrl+C to stop.";
            if self.person.answer(again).await.is_none() {
                break Ok(1);
            }
        };
        if let Some(Destination::Private(made)) = progress.place {
            self.discard(made).await;
        }
        stopped
    }

    /// The login with this harness ID, on this computer.
    async fn find(&self, id: &str) -> Result<AccountRecord, String> {
        let pool = self.client.snapshot().await?;
        let Some(row) = pool.accounts.iter().find(|row| row.id.0 == id).cloned() else {
            return Err(format!(
                "Vapor has no login `{id}`. Run `vapor harness ls` to see their IDs."
            ));
        };
        logins::rows(pool, row.provider, &self.home)
            .into_iter()
            .find(|local| local.id == row.id)
            .ok_or_else(|| {
                format!("`{id}` belongs to another computer. Run this command on that computer.")
            })
    }

    async fn rows(&self, client: ProviderKind) -> Result<Vec<AccountRecord>, String> {
        let pool = self.client.snapshot().await?;
        Ok(logins::rows(pool, client, &self.home))
    }

    fn program(&self, client: ProviderKind) -> Result<PathBuf, String> {
        logins::program(client, &self.home).ok_or_else(|| {
            format!(
                "{} isn't installed. Install it from {}.",
                name(client),
                logins::install_page(client)
            )
        })
    }

    async fn read(&self, place: &Place, program: &Path) -> Reading {
        let reading = self.start_reading(place.clone(), program);
        reading.await.unwrap_or(Reading::Unknown)
    }

    fn start_reading(&self, place: Place, program: &Path) -> JoinHandle<Reading> {
        let (program, home) = (program.to_owned(), self.home.clone());
        tokio::task::spawn_blocking(move || place.read(&program, &home, true))
    }

    /// Adds a login in the client’s own folder or a private profile.
    async fn add(
        &mut self,
        client: ProviderKind,
        progress: &mut Progress,
    ) -> Result<Ready, Failed> {
        let program = self.program(client)?;
        let rows = self.rows(client).await?;
        let destination: &Destination = match &mut progress.place {
            Some(place) => place,
            slot @ None => {
                // The first login goes where the client keeps its own, so the same login and
                // the same settings also work outside Vapor.
                let own = Place::own(client, &self.home);
                let free = own.row_in(&rows, &self.home).is_none();
                let found = match free {
                    true => self.read(&own, &program).await,
                    false => Reading::Unknown,
                };
                let next = match found {
                    Reading::SignedOut => Destination::Own(own),
                    Reading::SignedIn(account)
                        if self.owner(&rows, &program, &account).await.is_none()
                            && self.wants(client, &account).await? =>
                    {
                        *slot = Some(Destination::Own(own.clone()));
                        progress.signed_in = true;
                        return self.save_new(&own, account, None).await;
                    }
                    _ => Destination::Private(Place::make(client, &self.home, &rows)?),
                };
                slot.insert(next)
            }
        };
        let (place, from) = match destination {
            Destination::Own(place) => (place, None),
            Destination::Private(made) => {
                (made.place(), sharing::source(&rows, client, &self.home))
            }
        };
        // The daemon may have saved the previous attempt after we stopped waiting.
        // Verify the login in that folder without opening another sign-in.
        let saved = place.row_in(&rows, &self.home);
        if saved.is_some() {
            progress.signed_in = true;
        }
        let account = self
            .sign_in(place, &program, None, &mut progress.signed_in)
            .await?;
        if let Some(row) = saved {
            return Ok(Ready {
                id: row.id.clone(),
                email: account.email,
            });
        }
        if let Some(owner) = self.owner(&rows, &program, &account).await {
            progress.signed_in = false;
            return Err(Failed::Because(format!(
                "Vapor already has {} as `{}`. Choose another account to add one.",
                account.email, owner.id.0
            )));
        }
        self.save_new(place, account, from).await
    }

    /// `from` is the folder with the person's instructions and tools, which the login will use.
    async fn save_new(
        &self,
        place: &Place,
        account: Account,
        from: Option<PathBuf>,
    ) -> Result<Ready, Failed> {
        let mut record = logins::record(place, &account);
        if let Some(from) = from.as_deref().and_then(Path::to_str) {
            record.set_sharing(Sharing::With(from));
        }
        let saved = logins::add(&self.client, &record, &self.home).await?;
        // The links come last, because the folder of a login that nobody saved is deleted. The
        // daemon also makes them later.
        if let (Sharing::With(from), Some(folder)) = (saved.sharing(), &saved.config_dir)
            && let Err(error) = sharing::share(saved.provider, Path::new(folder), Path::new(from))
        {
            println!(
                "It doesn't have your instructions and tools yet. Vapor tries again later. {error}"
            );
        }
        Ok(Ready {
            id: saved.id,
            email: account.email,
        })
    }

    /// Whether the person wants the login that the client already has.
    async fn wants(&mut self, client: ProviderKind, account: &Account) -> Result<bool, Failed> {
        let found = format!(
            "{} is already signed in as {}.",
            name(client),
            account.email
        );
        println!("{found}");
        if self.person.is_away() {
            return Ok(true);
        }
        let question = "Press Enter to add this login, or type n to sign in to another account.";
        match self.person.answer(question).await {
            Some(answer) => Ok(!answer.to_ascii_lowercase().starts_with('n')),
            None => Err(Failed::Stopped),
        }
    }

    /// The login that already uses this account.
    async fn owner<'a>(
        &self,
        rows: &'a [AccountRecord],
        program: &Path,
        account: &Account,
    ) -> Option<&'a AccountRecord> {
        let readings: Vec<_> = rows
            .iter()
            .map(|row| self.start_reading(Place::of(row, &self.home), program))
            .collect();
        for (row, reading) in rows.iter().zip(readings) {
            let same = match reading.await {
                Ok(Reading::SignedIn(theirs)) => theirs.is(account),
                // Its client gives no answer now, so its name decides.
                _ => logins::address(row).is_some_and(|a| a.eq_ignore_ascii_case(&account.email)),
            };
            if same {
                return Some(row);
            }
        }
        None
    }

    /// Renews a saved login without changing its owner.
    async fn renew(
        &mut self,
        row: &AccountRecord,
        progress: &mut Progress,
    ) -> Result<Ready, Failed> {
        let place = Place::of(row, &self.home);
        let unsaved = logins::saved_folder(row).is_none();
        if unsaved {
            self.renewal_row(row, &place).await?;
        }
        let program = self.program(row.provider)?;
        let address = logins::address(row);
        let before = if !progress.signed_in && (unsaved || address.is_some()) {
            self.read(&place, &program).await
        } else {
            Reading::Unknown
        };
        let expected = match (before, address) {
            (Reading::SignedIn(now), Some(email)) if now.email.eq_ignore_ascii_case(&email) => {
                Some(now)
            }
            (Reading::SignedIn(_) | Reading::Unknown, _) if unsaved && !progress.signed_in => {
                return Err(unsafe_folder(
                    row,
                    "Vapor couldn't verify who uses the default folder.",
                ));
            }
            (_, address) => address.map(|email| Account {
                email,
                subject: None,
            }),
        };
        let email = expected.as_ref().map(|account| account.email.as_str());
        let account = self
            .sign_in(&place, &program, email, &mut progress.signed_in)
            .await?;
        // The folder holds the new login either way, so its name must say so.
        self.save_renewed(row, &place, &account).await?;
        match expected {
            Some(expected) if !expected.is(&account) => {
                progress.signed_in = false;
                let same_address = expected.email.eq_ignore_ascii_case(&account.email);
                Err(Failed::Because(if same_address {
                    format!(
                        "You signed in to another organization of {} than before, and Vapor uses it for this login.",
                        account.email
                    )
                } else {
                    format!(
                        "`{}` was {}, and you signed in as {}. Try again to go back to {}.",
                        row.id.0, expected.email, account.email, expected.email
                    )
                }))
            }
            _ => Ok(Ready {
                id: row.id.clone(),
                email: account.email,
            }),
        }
    }

    /// Check the default folder before signing in and again before saving it. Another
    /// login can claim it while the person is in the browser.
    async fn renewal_row(
        &self,
        row: &AccountRecord,
        place: &Place,
    ) -> Result<AccountRecord, Failed> {
        let mut rows = self.rows(row.provider).await?;
        let Some(index) = rows.iter().position(|now| now.id == row.id) else {
            return Err(Failed::UnsafeFolder(format!(
                "`{}` was removed from Vapor. Run `vapor harness ls` to see your logins.",
                row.id.0
            )));
        };
        let now = rows.swap_remove(index);
        if logins::saved_folder(&now) != logins::saved_folder(row) {
            return Err(unsafe_folder(
                row,
                "The login's folder changed during sign-in.",
            ));
        }
        if logins::saved_folder(&now).is_some() {
            return Ok(now);
        }
        let Some(variable) = vapor_providers::installation(row.provider).profile_env else {
            return Ok(now);
        };
        if std::env::var_os(variable).is_some_and(|dir| !dir.is_empty()) {
            return Err(unsafe_folder(
                row,
                &format!(
                    "This login has no saved folder. Using {variable} could replace another login."
                ),
            ));
        }
        if place.row_in(&rows, &self.home).is_some() {
            return Err(unsafe_folder(row, "Another login uses the default folder."));
        }
        Ok(now)
    }

    async fn save_renewed(
        &self,
        row: &AccountRecord,
        place: &Place,
        account: &Account,
    ) -> Result<(), Failed> {
        let mut now = self.renewal_row(row, place).await?;
        let renamed = claude_auth::address_in_name(&now.label)
            .is_some_and(|address| !address.eq_ignore_ascii_case(&account.email));
        let blocked = needed_sign_in(&now.readiness);
        let found = logins::saved_folder(&now).is_none();
        if found {
            let folder = place.files(&self.home);
            now.config_dir = Some(folder.to_string_lossy().into_owned());
        }
        if renamed {
            now.label.clone_from(&account.email);
        }
        if blocked {
            now.readiness = AccountReadiness::Ready;
        }
        let mut bound = false;
        if now.provider == ProviderKind::Grok {
            let key = account
                .subject
                .as_deref()
                .ok_or_else(|| unsafe_folder(row, "Grok did not identify this login."))?;
            match vapor_providers::grok::binding(&now) {
                Some(prior) if prior != key => {
                    return Err(unsafe_folder(
                        row,
                        "Grok signed in to a different subscription. Sign in with the original account or add a new login.",
                    ));
                }
                Some(_) => {}
                None => {
                    vapor_providers::grok::bind(&mut now, key);
                    bound = true;
                }
            }
        }
        if renamed || blocked || found || bound {
            self.client.upsert_account(&now).await?;
        }
        Ok(())
    }

    /// Runs the client's sign-in in this terminal unless that is done, and says who signed in.
    async fn sign_in(
        &self,
        place: &Place,
        program: &Path,
        email: Option<&str>,
        done: &mut bool,
    ) -> Result<Account, Failed> {
        let client = name(place.client);
        if !*done {
            println!("{client} opens your browser.\nVapor never sees your password.");
            match place.client {
                ProviderKind::Claude => println!("{CLAUDE_PAGES}"),
                ProviderKind::Grok => println!("{GROK_PAGES}"),
                ProviderKind::Codex | ProviderKind::Antigravity => {}
            }
            println!();
            let mut command = in_place(program, place);
            match place.client {
                ProviderKind::Claude => {
                    command.args(["auth", "login", "--claudeai"]);
                    if let Some(email) = email {
                        // Keep --email so Claude opens the sign-in page for the right account.
                        // The address appears in the arguments. Other programs running as this
                        // user can already read it in Claude's own files.
                        command.args(["--email", email]);
                    }
                }
                ProviderKind::Grok => {
                    let profile = place.files(&self.home);
                    let bin = program.to_owned();
                    tokio::task::spawn_blocking(move || {
                        vapor_providers::grok::version(&bin, &profile, LOGIN_STATUS_TIMEOUT)
                    })
                    .await
                    .map_err(|_| "Vapor couldn't check Grok Build.".to_owned())??;
                    // Offer both subscription pages even on a new profile with no saved choice.
                    command.env("GROK_SIGN_IN_CHOOSER", "1").arg("login");
                }
                ProviderKind::Codex | ProviderKind::Antigravity => {
                    command.arg("login");
                }
            }
            match in_this_terminal(command).await {
                Ok(true) => {
                    *done = true;
                    if place.client == ProviderKind::Claude {
                        claude_auth::ask_again(&place.files(&self.home));
                    }
                }
                Ok(false) => {
                    return Err(Failed::Because(format!(
                        "{client} didn't finish signing in."
                    )));
                }
                Err(error) => {
                    return Err(Failed::Because(format!("{client} didn't start: {error}")));
                }
            }
        }
        match self.read(place, program).await {
            Reading::SignedIn(account) => Ok(account),
            Reading::SignedOut => {
                *done = false;
                Err(Failed::Because(format!(
                    "{client} says that nobody is signed in."
                )))
            }
            Reading::Unknown => Err(Failed::Because(match overriding_variable() {
                Some(variable) if place.client == ProviderKind::Claude => format!(
                    "{variable} is set in this shell, so {client} doesn't say which account is signed in. Unset it first."
                ),
                _ => format!("{client} didn't say which account is signed in."),
            })),
        }
    }

    /// Only the person may give the login its own home or choose it for new sessions.
    /// Antigravity handles its own sign-in prompt and authorization code.
    async fn profile(
        &mut self,
        row: Option<&AccountRecord>,
        private: bool,
        prefer: bool,
    ) -> Result<i32, String> {
        let mut created = None;
        let request = match self.prepare_agy(row, private, prefer, &mut created).await {
            Ok(request) => request,
            Err(why) => {
                if let Some(made) = created {
                    self.discard(made).await;
                }
                return Err(why);
            }
        };
        use crate::client::RegistrationError;
        let saved = match self.client.save_agy_sign_in(&request).await {
            Ok(saved) => saved,
            // A missing reply can mean the service saved the folder.
            Err(RegistrationError::Unconfirmed(why)) => return Err(why),
            Err(RegistrationError::Failed(why)) => {
                if let Some(made) = created {
                    self.discard(made).await;
                }
                return Err(why);
            }
        };
        let email = terminal_safe(&request.email);
        if private {
            println!("Antigravity signed in separately as {email}.");
        }
        if saved.agy_default() {
            println!(
                "New Antigravity sessions try {email} first when it can run the chosen model and effort."
            );
        }
        Ok(0)
    }

    /// Never replace a sign-in just because it doesn't match. Only the person
    /// can name the account to leave, and only in a verified idle private home.
    async fn confirm_private_retry(
        &mut self,
        row: &AccountRecord,
        current: &str,
        bin: &str,
    ) -> Result<agy_profile::SignIn, String> {
        let original = row
            .agy_profile()
            .ok_or("Check the private Antigravity login in Usage.")?;
        let busy = "A session is using this login. Sign in again when it finishes.";
        if row.active_sessions > 0 {
            return Err(busy.into());
        }
        let who = terminal_safe(current);
        let question = format!(
            "Antigravity is signed in as {who} in the private folder for {}.\nType {who} to sign out of this folder and try again. Press Enter to cancel.",
            terminal_safe(&original.email)
        );
        if !self
            .person
            .answer(&question)
            .await
            .is_some_and(|a| a.eq_ignore_ascii_case(current))
        {
            return Err(
                "Vapor kept the private sign-in. Run this command in your terminal to change it."
                    .into(),
            );
        }
        let pool = self.client.snapshot_for_cleanup().await?;
        let fresh = pool
            .accounts
            .into_iter()
            .find(|a| a.id == row.id)
            .filter(|a| {
                a.agy_profile().as_ref() == Some(&original) && a.config_dir == row.config_dir
            })
            .ok_or("The private login changed. Check Usage and try again.")?;
        if fresh.active_sessions > 0 || pool.leases.iter().any(|lease| lease.account_id == fresh.id)
        {
            return Err(busy.into());
        }
        let (home, current, bin) = (self.home.clone(), current.to_owned(), bin.to_owned());
        tokio::task::spawn_blocking(move || {
            agy_profile::retry_after_confirmation(
                &home,
                &fresh,
                &current,
                &bin,
                LOGIN_STATUS_TIMEOUT,
            )
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
    }

    async fn prepare_agy(
        &mut self,
        row: Option<&AccountRecord>,
        private: bool,
        prefer: bool,
        created: &mut Option<logins::Made>,
    ) -> Result<vapor_proto::AgySignIn, String> {
        let client = ProviderKind::Antigravity;
        if row.is_some_and(|a| a.provider != client) {
            return Err("Only Antigravity accepts --private and --default.".into());
        }
        let enrolled = row.is_some_and(AccountRecord::has_agy_profile);
        let standby = row.is_some_and(|a| slot(a).state == ExclusiveSlotState::Parked);
        if private && row.is_some() && !enrolled && !standby {
            return Err("Choose a standby login, or add another account with `vapor harness login agy --private`.".into());
        }
        if !private && standby && !enrolled {
            return Err(
                "Sign in to the standby login with --private before choosing it as the default."
                    .into(),
            );
        }
        let expected = row.and_then(logins::address);
        if private && row.is_some() && expected.is_none() {
            return Err(
                "Vapor cannot confirm the address of that login. Add another Antigravity login."
                    .into(),
            );
        }
        self.client.supports_agy_profiles().await?;
        let program = self.program(client)?;
        let bin = program
            .to_str()
            .ok_or("Check the path to Antigravity.")?
            .to_owned();
        let (folder, email) = if private {
            let home = self.home.clone();
            let directory = if enrolled {
                let path = row
                    .and_then(|a| a.config_dir.as_deref())
                    .ok_or("The private login has no folder.")?;
                PathBuf::from(path)
            } else {
                let made = created.insert(Place::make(client, &home, &[])?);
                made.place().files(&home)
            };
            let name = agy_profile::folder(&directory)
                .map_err(|e| e.to_string())?
                .to_string();
            let step = {
                let (home, dir, bin) = (home.clone(), directory.clone(), bin.clone());
                tokio::task::spawn_blocking(move || {
                    agy_profile::prepare(&home, &dir, &bin, enrolled, LOGIN_STATUS_TIMEOUT)
                })
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?
            };
            let step = match (step, row, &expected) {
                (agy_profile::SignIn::SignedIn(current), Some(saved), Some(wanted))
                    if !current.eq_ignore_ascii_case(wanted) =>
                {
                    self.confirm_private_retry(saved, &current, &bin).await?
                }
                (other, _, _) => other,
            };
            let email = match step {
                agy_profile::SignIn::SignedIn(email) => email,
                agy_profile::SignIn::Prompt(command) => {
                    if row.is_some_and(|a| a.active_sessions > 0) {
                        return Err(
                            "A session is using this login. Sign in again when it finishes.".into(),
                        );
                    }
                    if let Some(address) = &expected {
                        println!("Sign in as {}.", terminal_safe(address));
                    }
                    println!(
                        "Antigravity saves this sign-in in a folder only your user can open. Your shared login stays signed in."
                    );
                    println!("Open the link from Antigravity, then paste its code here.");
                    if !in_this_terminal(Command::from(command))
                        .await
                        .map_err(|e| e.to_string())?
                    {
                        return Err(
                            "Antigravity didn't finish signing in. Vapor kept your logins.".into(),
                        );
                    }
                    tokio::task::spawn_blocking(move || {
                        agy_profile::identity(&home, &directory, &bin, LOGIN_STATUS_TIMEOUT)
                    })
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?
                    .email
                }
            };
            (Some(name), email)
        } else {
            let address = match &expected {
                Some(address) => address.clone(),
                None => match self.read(&Place::own(client, &self.home), &program).await {
                    Reading::SignedIn(login) if !enrolled => login.email,
                    _ => return Err("Vapor couldn't verify this Antigravity login.".into()),
                },
            };
            (None, address)
        };
        if let Some(expected) = expected
            && !expected.eq_ignore_ascii_case(&email)
        {
            return Err(format!(
                "Antigravity signed in as {}. Vapor kept your logins. Try again as {}.",
                terminal_safe(&email),
                terminal_safe(&expected)
            ));
        }
        Ok(vapor_proto::AgySignIn {
            id: row.map(|a| a.id.clone()),
            folder,
            email,
            prefer,
        })
    }

    /// Change the login in the shared slot. Private profiles are independent.
    async fn antigravity(
        &mut self,
        asked: Option<&AccountRecord>,
        progress: &mut Progress,
    ) -> Result<Ready, Failed> {
        let client = ProviderKind::Antigravity;
        let program = self.program(client)?;
        let place = Place::own(client, &self.home);
        if !progress.signed_in {
            let mut rows = self.rows(client).await?;
            rows.retain(|row| !row.has_agy_profile());
            if rows
                .iter()
                .any(|row| slot(row).state == ExclusiveSlotState::Switching)
            {
                return Err(Failed::Because(
                    "Vapor is changing Antigravity's login. Try again in a minute.".into(),
                ));
            }
            if let Reading::SignedIn(now) = self.read(&place, &program).await {
                let own = index_of(&rows, &now, active_id(&rows).as_ref()).map(|at| &rows[at]);
                let is_asked = own.is_some_and(|own| asked.is_some_and(|row| row.id == own.id));
                let again = is_asked && own.is_some_and(|own| needed_sign_in(&own.readiness));
                let is_new = asked.is_none() && own.is_none();
                if (is_asked && !again) || (is_new && self.wants(client, &now).await?) {
                    let id = self.save_active(None, None, &now).await?;
                    return Ok(Ready {
                        id,
                        email: now.email,
                    });
                }
                if !again {
                    self.may_replace(&rows, &now).await?;
                }
                let mut command = in_place(&program, &place);
                command.arg("logout");
                if !in_this_terminal(command).await.unwrap_or(false) {
                    return Err(Failed::Because("Antigravity didn't sign out.".into()));
                }
                progress.replaced = Some(now);
            }
        }
        let done = &mut progress.signed_in;
        let account = match self.sign_in(&place, &program, None, done).await {
            Err(Failed::Because(why)) => {
                return Err(Failed::Because(match &progress.replaced {
                    Some(old) => format!("{why} {} is signed out too.", old.email),
                    None => why,
                }));
            }
            other => other?,
        };
        let id = self
            .save_active(asked, progress.replaced.as_ref(), &account)
            .await?;
        let wanted = asked.and_then(logins::address);
        match wanted.filter(|wanted| !wanted.eq_ignore_ascii_case(&account.email)) {
            Some(wanted) => {
                progress.signed_in = false;
                Err(Failed::Because(format!(
                    "You signed in as {}, so Vapor uses that login now. Try again to use {wanted}.",
                    account.email
                )))
            }
            None => Ok(Ready {
                id,
                email: account.email,
            }),
        }
    }

    /// Says what a new sign-in replaces, and goes on only when the person agrees.
    async fn may_replace(&mut self, rows: &[AccountRecord], now: &Account) -> Result<(), Failed> {
        let sessions: u32 = rows.iter().map(|row| row.active_sessions).sum();
        if sessions > 0 {
            let (use_it, them) = match sessions {
                1 => ("session uses", "it"),
                _ => ("sessions use", "them"),
            };
            return Err(Failed::Because(format!(
                "{sessions} {use_it} Antigravity as {}. To keep both logins, run `vapor harness login agy --private`. To replace this login, finish {them} first.",
                now.email
            )));
        }
        let replaces = format!(
            "Signing in replaces {} in the shared Antigravity login. To keep both logins, run `vapor harness login agy --private`.",
            now.email
        );
        if self.person.is_away() {
            return Err(Failed::Because(format!(
                "{replaces} Run this in a terminal, where you can confirm it."
            )));
        }
        println!("{replaces}");
        let question = "Press Enter to continue, or Ctrl+C to stop.";
        self.person
            .answer(question)
            .await
            .map(drop)
            .ok_or(Failed::Stopped)
    }

    /// Records that Antigravity uses `now`. The other logins are parked first, so that Vapor
    /// never shows two active ones.
    async fn save_active(
        &self,
        asked: Option<&AccountRecord>,
        replaced: Option<&Account>,
        now: &Account,
    ) -> Result<AccountId, String> {
        let at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let mut rows = self.rows(ProviderKind::Antigravity).await?;
        rows.retain(|row| !row.has_agy_profile());
        let asked = asked.map(|row| &row.id);
        let (parked, active) = active_login(rows, asked, replaced, now, at);
        for row in &parked {
            self.client.upsert_account(row).await?;
        }
        let saved = match active {
            Active::Known(row) => self.client.upsert_account(&row).await,
            Active::New(row) => logins::add(&self.client, &row, &self.home).await,
        };
        saved.map(|row| row.id)
    }

    /// A save can finish while the person decides whether to retry.
    async fn unused_folder<'a>(&self, made: &'a logins::Made) -> Option<&'a Path> {
        let place = made.place();
        let pool = self.client.snapshot_for_cleanup().await.ok()?;
        if place.client == ProviderKind::Antigravity {
            let root = made.current_folder(&self.home)?;
            let in_use = pool
                .accounts
                .iter()
                .filter_map(logins::saved_folder)
                .any(|dir| {
                    let path = Path::new(dir);
                    path.starts_with(root)
                        || path.canonicalize().is_ok_and(|dir| dir.starts_with(root))
                });
            if in_use {
                return None;
            }
            return made.current_folder(&self.home);
        }
        let rows = logins::rows(pool, place.client, &self.home);
        if place.row_in(&rows, &self.home).is_some() {
            return None;
        }
        made.current_folder(&self.home)
    }

    /// Removes a folder that this command made and that no login uses.
    async fn discard(&self, made: logins::Made) {
        let place = made.place();
        // On a Mac, Claude Code keeps the login outside the folder.
        if place.client == ProviderKind::Claude
            && let Ok(program) = self.program(place.client)
        {
            if self.unused_folder(&made).await.is_none() {
                return;
            }
            let mut command = in_place(&program, place);
            command
                .args(["auth", "logout"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let _ = in_this_terminal(command).await;
        }
        // After logout, check both the login and the directory again.
        if let Some(folder) = self.unused_folder(&made).await {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

fn unsafe_folder(row: &AccountRecord, why: &str) -> Failed {
    let client = vapor_providers::import::provider_id_prefix(row.provider);
    Failed::UnsafeFolder(format!(
        "{why} Run `vapor harness login {client}` to add a separate login."
    ))
}

/// What Vapor knows about an Antigravity login. One that says nothing is the active one.
fn slot(row: &AccountRecord) -> ExclusiveSlotMeta {
    ExclusiveSlotMeta::from_record(row).unwrap_or(ExclusiveSlotMeta {
        state: ExclusiveSlotState::Active,
        email: None,
        browser_profile: None,
        last_active_at_secs: None,
        last_switch_error: None,
    })
}

fn active_id(rows: &[AccountRecord]) -> Option<AccountId> {
    let active = |row: &&AccountRecord| slot(row).state != ExclusiveSlotState::Parked;
    rows.iter().find(active).map(|row| row.id.clone())
}

/// Finds the login of an account by its address. `likely` is the one that fits when it never
/// recorded an address.
fn index_of(
    rows: &[AccountRecord],
    account: &Account,
    likely: Option<&AccountId>,
) -> Option<usize> {
    let is = |address: String| address.eq_ignore_ascii_case(&account.email);
    let fits = |row: &AccountRecord| Some(&row.id) == likely && logins::address(row).is_none();
    rows.iter()
        .position(|row| logins::address(row).is_some_and(is))
        .or_else(|| rows.iter().position(fits))
}

enum Active {
    Known(AccountRecord),
    New(AccountRecord),
}

/// The rows to save when `now` becomes the login that Antigravity uses: the ones to park, and
/// the login's own.
fn active_login(
    mut rows: Vec<AccountRecord>,
    asked: Option<&AccountId>,
    replaced: Option<&Account>,
    now: &Account,
    at: u64,
) -> (Vec<AccountRecord>, Active) {
    let active = active_id(&rows);
    // The address of the replaced login is known only now, and switching back needs it.
    if let Some(replaced) = replaced
        && let Some(index) = index_of(&rows, replaced, active.as_ref())
    {
        let mut meta = slot(&rows[index]);
        meta.email = Some(replaced.email.to_ascii_lowercase());
        meta.apply_to_record(&mut rows[index]);
    }
    let own = index_of(&rows, now, asked.or(active.as_ref())).map(|index| rows.remove(index));
    let parked = rows
        .into_iter()
        .filter_map(|mut row| {
            let mut meta = slot(&row);
            (meta.state != ExclusiveSlotState::Parked).then(|| {
                meta.state = ExclusiveSlotState::Parked;
                meta.apply_to_record(&mut row);
                row
            })
        })
        .collect();
    let activate = |mut row: AccountRecord| {
        let mut meta = slot(&row);
        meta.state = ExclusiveSlotState::Active;
        meta.email = Some(now.email.to_ascii_lowercase());
        meta.last_active_at_secs = Some(at);
        meta.last_switch_error = None;
        meta.apply_to_record(&mut row);
        if needed_sign_in(&row.readiness) {
            row.readiness = AccountReadiness::Ready;
        }
        row
    };
    let active = match own {
        Some(row) => Active::Known(activate(row)),
        None => Active::New(activate(logins::record(
            &Place {
                client: ProviderKind::Antigravity,
                folder: None,
            },
            now,
        ))),
    };
    (parked, active)
}

/// The client's program, pointed at the place of a login.
fn in_place(program: &Path, place: &Place) -> Command {
    let mut command = Command::new(program);
    match (place.client, &place.folder) {
        (ProviderKind::Claude, Some(folder)) => {
            claude_auth::use_folder(command.as_std_mut(), program, folder);
        }
        (ProviderKind::Claude, None) => {
            command.env_remove("CLAUDE_CONFIG_DIR");
        }
        (ProviderKind::Codex, Some(folder)) => {
            command.env("CODEX_HOME", folder);
        }
        (ProviderKind::Grok, Some(folder)) => {
            vapor_providers::grok::set_profile(command.as_std_mut(), folder)
        }
        (ProviderKind::Grok, None)
        | (ProviderKind::Codex, None)
        | (ProviderKind::Antigravity, _) => {}
    }
    command
}

/// Runs a client in this terminal and says whether it succeeded. Ctrl+C reaches the client,
/// and this command goes on, so that it can say what happened and clean up.
async fn in_this_terminal(mut command: Command) -> std::io::Result<bool> {
    let mut child = command.spawn()?;
    loop {
        tokio::select! {
            ended = child.wait() => return ended.map(|status| status.success()),
            heard = tokio::signal::ctrl_c() => if heard.is_err() {
                return child.wait().await.map(|status| status.success());
            },
        }
    }
}

/// A variable that makes Claude Code use a key instead of a login.
fn overriding_variable() -> Option<&'static str> {
    [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN",
    ]
    .into_iter()
    .find(|variable| std::env::var_os(variable).is_some())
}

/// The person at this terminal.
enum Person {
    Here,
    /// A script runs this, and nobody can answer.
    Away,
    #[cfg(test)]
    Answers(std::collections::VecDeque<&'static str>),
}

impl Person {
    fn here() -> Self {
        match std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
            true => Self::Here,
            false => Self::Away,
        }
    }

    fn is_away(&self) -> bool {
        matches!(self, Self::Away)
    }

    /// Asks, and waits for a line. Nothing means that the person wants to stop.
    async fn answer(&mut self, question: &str) -> Option<String> {
        match self {
            Self::Away => None,
            Self::Here => {
                print!("{question} ");
                let _ = std::io::stdout().flush();
                let (line, typed) = tokio::sync::oneshot::channel();
                // Not a thread of the runtime, which would wait for this one at the end.
                std::thread::spawn(move || {
                    let mut text = String::new();
                    let read = std::io::stdin().read_line(&mut text);
                    let _ = line.send(read.is_ok_and(|bytes| bytes > 0).then_some(text));
                });
                tokio::select! {
                    typed = typed => typed.ok().flatten().map(|text| text.trim().to_owned()),
                    _ = tokio::signal::ctrl_c() => {
                        println!();
                        None
                    }
                }
            }
            #[cfg(test)]
            Self::Answers(answers) => answers.pop_front().map(str::to_owned),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::LocalPoolStore;
    use crate::onboarding::stand_in::{Home, alone, alone_in_shell};
    use std::fs;
    use vapor_core::contracts::PoolTransport;

    impl Home {
        async fn login(&self, who: Who, answers: &[&'static str]) -> Result<i32, String> {
            self.login_with(self.store(), who, answers).await
        }

        async fn login_with(
            &self,
            store: LocalPoolStore,
            who: Who,
            answers: &[&'static str],
        ) -> Result<i32, String> {
            SignIn {
                client: VaporClient::standalone(store),
                home: self.0.clone(),
                person: Person::Answers(answers.iter().copied().collect()),
            }
            .run(who)
            .await
        }
    }

    fn login(id: &str, name: &str, folder: Option<&str>) -> (String, String, Option<String>) {
        (id.into(), name.into(), folder.map(str::to_owned))
    }

    // [usage.actions] Both the first launch and the check after sign-in can
    // outlast the deadline used for background probes.
    #[test]
    #[ignore = "waits for slow Antigravity checks"]
    fn private_agy_sign_in_waits_for_slow_checks() {
        alone(|home| async move {
            home.daemon_runs();
            let agy = home.0.join("bin/agy");
            fs::rename(&agy, agy.with_extension("original")).unwrap();
            vapor_test_support::write_ready_script(
                &agy,
                r#"#!/bin/sh
set -eu
case "$*" in
    --version) test -f signed-in || sleep 6; echo 1.6.7 ;;
    "--no-server login --status")
        test -f signed-in || exit 1
        sleep 6
        echo "Signed in as work@example.org" ;;
    "--no-server login --no-browser") touch signed-in ;;
    *) exit 2 ;;
esac
"#,
                0o755,
            );
            let address = crate::onboarding::stand_in::serve(|asked| {
                assert_eq!(
                    asked.what,
                    format!("POST {}", vapor_proto::AgySignIn::CHECK)
                );
                asked.answer(200, "true");
            });
            let mut sign_in = SignIn {
                client: VaporClient::new(&format!("http://{address}"), None).unwrap(),
                home: home.0.clone(),
                person: Person::Away,
            };
            let request = sign_in
                .prepare_agy(None, true, true, &mut None)
                .await
                .unwrap();
            assert_eq!(request.email, "work@example.org");
            assert!(request.folder.is_some() && request.prefer);
        });
    }

    // [usage.actions] An interruption and a wrong Google account change
    // nothing. A successful sign-in and launch use the same private home.
    #[test]
    fn private_agy_sign_in_keeps_the_shared_client_running() {
        use vapor_core::ProviderAdapter;
        use vapor_providers::AntigravityAdapter;
        alone(|home| async move {
            home.daemon_runs();
            let host = vapor_providers::host_identity::load_or_create_host_id(&home.0).unwrap();
            let shared = home.0.join(".gemini/antigravity-cli");
            fs::create_dir_all(&shared).unwrap();
            fs::write(shared.join("login"), "personal@example.org").unwrap();
            let agy = home.0.join("bin/agy");
            fs::rename(&agy, agy.with_extension("original")).unwrap();
            vapor_test_support::write_ready_script(
                &agy,
                r#"#!/bin/sh
set -eu
root=${0%/bin/agy}
test "$AGY_CLI_FORCE_FILE_TOKEN_STORAGE" = 1
test "$AGY_CLI_DISABLE_AUTO_UPDATE" = true
case "$HOME" in "$root"/.config/vapor/profiles/agy/*) ;; *) exit 3 ;; esac
login="$HOME/.gemini/antigravity-cli/login"
case "$*" in
--version) echo 1.6.7 ;;
"--no-server login --status")
    test -f "$login" || exit 1
    echo "Signed in as $(cat "$login") (Google OAuth)." ;;
"--no-server login --no-browser")
    who=$(cat "$root/choice")
    test "$who" != cancel || exit 1
    echo "$who" > "$login" ;;
"--no-server --model gemini-4-neon")
    test "$(cat "$login")" = work@example.org ;;
*) exit 2 ;;
esac
"#,
                0o755,
            );
            let email = "work@example.org";
            let mut row = logins::record(
                &Place::own(ProviderKind::Antigravity, &home.0),
                &Account {
                    email: email.into(),
                    subject: None,
                },
            );
            let mut meta = slot(&row);
            meta.state = ExclusiveSlotState::Parked;
            meta.apply_to_record(&mut row);
            let published = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let requests = published.clone();
            let saved = row.clone();
            let snapshot = serde_json::to_string(&home.store().snapshot().unwrap()).unwrap();
            let address = crate::onboarding::stand_in::serve(move |asked| {
                if asked.what == "GET /v1/snapshot" {
                    asked.answer(200, &snapshot);
                    return;
                }
                assert_eq!(asked.auth.as_deref(), Some("Bearer token"));
                let route = vapor_proto::AgySignIn::ROUTE;
                if asked.what == format!("POST {}", vapor_proto::AgySignIn::CHECK) {
                    asked.answer(200, "true");
                } else if asked.what == format!("POST {route}") {
                    let body: vapor_proto::AgySignIn = serde_json::from_slice(&asked.body).unwrap();
                    if body.id.is_none() {
                        asked.answer(409, "That address already has an Antigravity login.");
                        return;
                    }
                    requests.lock().unwrap().push(body);
                    asked.answer(200, &serde_json::to_string(&saved).unwrap());
                } else {
                    asked.answer(404, "");
                }
            });
            let mut sign_in = SignIn {
                client: VaporClient::new(&format!("http://{address}"), None).unwrap(),
                home: home.0.clone(),
                person: Person::Answers(Default::default()),
            };
            for choice in ["cancel", "another@example.org", email] {
                fs::write(home.0.join("choice"), choice).unwrap();
                let result = sign_in.profile(Some(&row), true, true).await;
                assert_eq!(result.is_ok(), choice == email, "{result:?}");
                assert_eq!(
                    fs::read_dir(home.0.join(".config/vapor/profiles/agy"))
                        .unwrap()
                        .count(),
                    usize::from(choice == email),
                    "only a completed sign-in keeps the private folder"
                );
                assert_eq!(
                    fs::read_to_string(shared.join("login")).unwrap(),
                    "personal@example.org"
                );
            }
            // The service refused the duplicate before saving anything.
            assert!(sign_in.profile(None, true, false).await.is_err());
            assert_eq!(
                fs::read_dir(home.0.join(".config/vapor/profiles/agy"))
                    .unwrap()
                    .count(),
                1
            );
            // A registration can succeed even if the service returns an error.
            // Keep the new folder even if a later snapshot omits it.
            let unseen = serde_json::to_string(&home.store().snapshot().unwrap()).unwrap();
            let unavailable = crate::onboarding::stand_in::serve(move |asked| {
                if asked.what == "GET /v1/snapshot" {
                    asked.answer(200, &unseen);
                } else if asked.what == format!("POST {}", vapor_proto::AgySignIn::CHECK) {
                    asked.answer(200, "true");
                } else {
                    assert_eq!(
                        asked.what,
                        format!("POST {}", vapor_proto::AgySignIn::ROUTE)
                    );
                    asked.answer(503, "");
                }
            });
            let mut retry = SignIn {
                client: VaporClient::new(&format!("http://{unavailable}"), None).unwrap(),
                home: home.0.clone(),
                person: Person::Away,
            };
            assert!(retry.profile(Some(&row), true, true).await.is_err());
            assert_eq!(
                fs::read_dir(home.0.join(".config/vapor/profiles/agy"))
                    .unwrap()
                    .count(),
                2
            );
            let mut posted = published.lock().unwrap();
            assert_eq!(posted.len(), 1);
            let pending = posted.pop().unwrap();
            assert_eq!(pending.id, Some(row.id.clone()));
            assert_eq!(pending.email, email);
            assert!(pending.prefer);
            let path = agy_profile::resolve(&home.0, &pending.folder.unwrap()).unwrap();
            row.pinned_host = Some(host.clone());
            row.host_id = Some(host);
            row.config_dir = Some(path.to_string_lossy().into_owned());
            row.facets.insert(
                vapor_proto::AGY_PROFILE.into(),
                serde_json::json!({"email": email, "version": "1.6.7"}),
            );
            let build = || {
                AntigravityAdapter::new().build_spawn_spec(
                    &row,
                    home.0.to_str().unwrap(),
                    Some("gemini-4-neon"),
                    &[],
                )
            };
            let spec = build().unwrap();
            let result = std::process::Command::new(spec.program)
                .args(spec.argv)
                .envs(spec.env)
                .status()
                .unwrap();
            assert!(result.success());
            fs::write(path.join("login"), "wrong@example.org").unwrap();
            assert!(build().is_err());
            assert_eq!(
                fs::read_to_string(shared.join("login")).unwrap(),
                "personal@example.org"
            );
        });
    }

    // [usage.actions] A mistaken renewal must leave a way to retry in the same
    // folder. Only the person can agree to sign out the verified wrong address.
    #[test]
    fn private_agy_renewal_can_recover_the_original_home_after_a_wrong_sign_in() {
        alone(|home| async move {
            home.daemon_runs();
            let host = vapor_providers::host_identity::load_or_create_host_id(&home.0).unwrap();
            let dir = agy_profile::create(&home.0).unwrap();
            let email = "work@example.org";
            let mut row = logins::record(
                &Place::own(ProviderKind::Antigravity, &home.0),
                &Account {
                    email: email.into(),
                    subject: None,
                },
            );
            row.host_id = Some(host.clone());
            row.pinned_host = Some(host);
            row.config_dir = Some(dir.to_string_lossy().into_owned());
            row.facets.insert(
                vapor_proto::AGY_PROFILE.into(),
                serde_json::json!({
                    "email":email, "version":agy_profile::VERSION
                }),
            );
            row.readiness = AccountReadiness::SignedOut;
            let mut snapshot = home.store().snapshot().unwrap();
            snapshot.accounts.push(row.clone());
            let saved = row.clone();
            let ready = crate::onboarding::stand_in::serve(move |asked| {
                if asked.what == "GET /v1/snapshot" {
                    asked.answer(200, &serde_json::to_string(&snapshot).unwrap());
                } else if asked.what == format!("POST {}", vapor_proto::AgySignIn::CHECK) {
                    asked.answer(200, "true");
                } else {
                    assert_eq!(
                        asked.what,
                        format!("POST {}", vapor_proto::AgySignIn::ROUTE)
                    );
                    let ask: vapor_proto::AgySignIn = serde_json::from_slice(&asked.body).unwrap();
                    assert_eq!(ask.email, email);
                    assert_eq!(ask.id.as_ref(), Some(&saved.id));
                    asked.answer(200, &serde_json::to_string(&saved).unwrap());
                }
            });
            let agy = home.0.join("bin/agy");
            fs::rename(&agy, agy.with_extension("original")).unwrap();
            vapor_test_support::write_ready_script(
                &agy,
                r#"#!/bin/sh
set -eu
root=${0%/bin/agy}
test "$AGY_CLI_FORCE_FILE_TOKEN_STORAGE" = 1
test "$HOME" = "$(cat "$root/expected")"
login="$HOME/.gemini/antigravity-cli/login"
case "$*" in
--version) echo 1.6.7 ;;
"--no-server login --status")
    test -f "$login" || exit 1
    echo "Signed in as $(cat "$login") (Google OAuth)." ;;
"--no-server login --no-browser")
    test ! -f "$login"
    cp "$root/choice" "$login"
    touch "$HOME/.gemini/antigravity-cli/antigravity-oauth-token-unified" ;;
"--no-server logout")
    test "$(cat "$login")" = wrong@example.org
    mv "$login" "$root/confirmed"
    mv "$HOME/.gemini/antigravity-cli/antigravity-oauth-token-unified" "$root/old-marker" ;;
*) exit 2 ;;
esac
"#,
                0o755,
            );
            fs::write(
                home.0.join("expected"),
                dir.ancestors().nth(2).unwrap().to_str().unwrap(),
            )
            .unwrap();
            fs::write(dir.join("conversation"), "preserve").unwrap();
            let attempt = |person| SignIn {
                client: VaporClient::new(&format!("http://{ready}"), None).unwrap(),
                home: home.0.clone(),
                person,
            };
            fs::write(home.0.join("choice"), "wrong@example.org").unwrap();
            assert!(
                attempt(Person::Away)
                    .profile(Some(&row), true, false)
                    .await
                    .is_err()
            );
            fs::write(home.0.join("choice"), email).unwrap();
            let yes = || Person::Answers(["wrong@example.org"].into());
            for person in [
                Person::Away,
                Person::Answers([""].into()),
                Person::Answers([email].into()),
            ] {
                assert!(
                    attempt(person)
                        .profile(Some(&row), true, false)
                        .await
                        .is_err()
                );
            }
            row.active_sessions = 1;
            assert!(
                attempt(yes())
                    .profile(Some(&row), true, false)
                    .await
                    .is_err()
            );
            row.active_sessions = 0;
            assert!(!home.0.join("confirmed").exists());
            assert_eq!(
                fs::read_to_string(dir.join("login")).unwrap(),
                "wrong@example.org"
            );
            assert_eq!(attempt(yes()).profile(Some(&row), true, false).await, Ok(0));
            assert_eq!(fs::read_to_string(dir.join("login")).unwrap(), email);
            assert_eq!(
                fs::read_to_string(dir.join("conversation")).unwrap(),
                "preserve"
            );
            assert!(home.0.join("confirmed").is_file());
        });
    }

    #[test]
    fn private_agy_cleanup_keeps_replaced_or_registered_homes() {
        alone(|home| async move {
            let sign_in = SignIn {
                client: VaporClient::standalone(home.store()),
                home: home.0.clone(),
                person: Person::Away,
            };
            let make = || Place::make(ProviderKind::Antigravity, &home.0, &[]).unwrap();
            let made = make();
            let root = made.current_folder(&home.0).unwrap().to_owned();
            let config = made.place().files(&home.0);
            fs::rename(&root, home.0.join("moved")).unwrap();
            vapor_os::private_file::create_dir(&config, true).unwrap();
            sign_in.discard(made).await;
            assert!(config.is_dir());

            let used = make();
            let config = used.place().files(&home.0);
            let record = logins::record(
                used.place(),
                &Account {
                    email: "registered@example.org".into(),
                    subject: None,
                },
            );
            home.store().upsert_account(record).unwrap();
            sign_in.discard(used).await;
            assert!(config.is_dir());
            assert_eq!(home.calls("agy logout"), 0);
        });
    }

    #[test]
    fn private_agy_login_can_also_set_a_default() {
        let read = |words: &[&str]| parse(words.iter().map(|word| (*word).to_owned()));
        for words in [
            &["agy", "--private"][..],
            &["antigravity", "--private", "--default"],
            &["agy:work", "--default", "--private"],
            &["agy:work", "--default"],
        ] {
            assert!(read(words).is_ok(), "{words:?}");
        }
        for words in [
            &["codex", "--private"][..],
            &["claude", "--default"],
            &["agy", "--default"],
            &["agy", "--private", "--private"],
            &["agy:work", "--default", "--force"],
        ] {
            assert!(read(words).is_err(), "{words:?}");
        }
    }

    #[test]
    fn a_client_or_a_harness_id_follows_login() {
        let read = |words: &[&str]| parse(words.iter().map(|word| (*word).to_owned()));
        for (word, client) in [
            ("claude", ProviderKind::Claude),
            ("codex", ProviderKind::Codex),
            ("antigravity", ProviderKind::Antigravity),
            ("agy", ProviderKind::Antigravity),
            ("grok", ProviderKind::Grok),
        ] {
            assert_eq!(read(&[word]), Ok(Who::New(client)));
        }
        assert_eq!(
            read(&["claude:work"]),
            Ok(Who::Harness("claude:work".into()))
        );
        for wrong in [
            &[][..],
            &[""],
            &["--force"],
            &["claude", "codex"],
            &["opencode"],
        ] {
            assert!(read(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn grok_keeps_two_teams_separate_and_discards_a_cancelled_login() {
        alone(|home| async move {
            use vapor_providers::grok;
            let bin = home.0.join("bin/grok");
            vapor_test_support::write_ready_script(
                &bin,
                r#"#!/bin/sh
login="$GROK_HOME/person"
[ "$CURSOR_CONFIG_DIR" = "$GROK_HOME/.cursor" ] || exit 8
[ "$GROK_DISABLE_API_KEY_AUTH" = 1 ] || exit 10
case "$*" in
--version) echo 'grok 2.0.31 (test) [unified]' ;;
login) [ "$GROK_SIGN_IN_CHOOSER" = 1 ] || exit 11; . "$HOME/sign-in" ;;
"whoami --format json")
    [ -f "$login" ] || { echo '{"status":"unauthenticated","isAuthenticated":false}'; exit 0; }
    team=$(cat "$login")
    printf '{"status":"authenticated","isAuthenticated":true,"userEmail":"ann@example.com","teamId":"%s"}\n' "$team" ;;
*) exit 9 ;;
esac
"#,
                0o755,
            );
            let new = || Who::New(ProviderKind::Grok);
            home.person_picks(&["1", "give up", "1", "2"]);
            assert_eq!(home.login(new(), &[]).await, Ok(0));
            assert_eq!(home.login(new(), &[]).await, Ok(1));
            assert_eq!(home.login(new(), &[]).await, Ok(1));
            assert_eq!(home.login(new(), &[]).await, Ok(0));
            let saved = home.store().snapshot().unwrap().accounts;
            assert_eq!(saved.len(), 2);
            assert!(saved.iter().all(|row| grok::binding(row).is_some()));
            assert_ne!(grok::binding(&saved[0]), grok::binding(&saved[1]));
            let folder = home.0.join(".config/vapor/profiles/grok");
            assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
            assert!(folder.join("1/person").is_file());
            let first = saved
                .iter()
                .find(|row| grok::folder(row).unwrap() == home.0.join(".grok"))
                .unwrap();
            home.person_picks(&["3"]);
            assert_ne!(
                home.login(Who::Harness(first.id.0.clone()), &[]).await,
                Ok(0)
            );
            assert_eq!(home.store().snapshot().unwrap().accounts, saved);
        });
    }

    #[test]
    fn the_first_login_uses_the_clients_own_folder_and_the_next_one_gets_a_folder() {
        alone(|home| async move {
            home.person_picks(&["ann@example.com/1", "bob@example.com/1"]);
            let claude = || Who::New(ProviderKind::Claude);
            assert_eq!(home.login(claude(), &[]).await, Ok(0));
            assert_eq!(home.login(claude(), &[]).await, Ok(0));
            assert_eq!(home.calls("auth login --claudeai in its own folder"), 1);

            home.person_picks(&["ann@example.com", "bob@example.com"]);
            let codex = || Who::New(ProviderKind::Codex);
            assert_eq!(home.login(codex(), &[]).await, Ok(0));
            assert_eq!(home.login(codex(), &[]).await, Ok(0));
            let second = ".config/vapor/profiles/codex/1";
            for (place, file) in [
                (second, "config.toml"),
                (".config/vapor/profiles/claude/1", "CLAUDE.md"),
            ] {
                let first = home
                    .0
                    .join(if place == second { ".codex" } else { ".claude" });
                let link = std::fs::read_link(home.0.join(place).join(file));
                assert_eq!(link.unwrap(), first.join(file));
            }

            assert_eq!(
                home.logins(),
                [
                    login("claude:ann-example", "ann@example.com", Some(".claude")),
                    login(
                        "claude:bob-example",
                        "bob@example.com",
                        Some(".config/vapor/profiles/claude/1")
                    ),
                    login("codex:ann-example", "ann@example.com", Some(".codex")),
                    login("codex:bob-example", "bob@example.com", Some(second)),
                ]
            );
        });
    }

    #[test]
    fn a_login_the_client_already_has_needs_no_new_sign_in() {
        alone(|home| async move {
            home.uses_claude("ann@example.com/1");
            let claude = || Who::New(ProviderKind::Claude);
            // Asked, and stopped: nothing changes.
            assert_eq!(home.login(claude(), &[]).await, Ok(1));
            assert_eq!(home.logins(), []);
            // "n" leaves that login alone and signs in to another account.
            home.person_picks(&["bob@example.com/1"]);
            assert_eq!(home.login(claude(), &["n"]).await, Ok(0));
            assert_eq!(home.calls("auth login"), 1);
            // Enter adds it.
            assert_eq!(home.login(claude(), &[""]).await, Ok(0));
            assert_eq!(home.calls("auth login"), 1);
            assert_eq!(
                home.logins(),
                [
                    login("claude:ann-example", "ann@example.com", Some(".claude")),
                    login(
                        "claude:bob-example",
                        "bob@example.com",
                        Some(".config/vapor/profiles/claude/1")
                    ),
                ]
            );
        });
    }

    #[test]
    fn cancelling_after_a_failed_profile_creation_keeps_the_clients_history() {
        alone(|home| async move {
            // A file in the way makes creation fail even when the test runs as root.
            let profiles = home.0.join(".config/vapor/profiles");
            fs::create_dir_all(profiles.parent().unwrap()).unwrap();
            fs::write(&profiles, "").unwrap();
            for (client, bin, login) in [
                (ProviderKind::Codex, "codex", "codex login in "),
                (ProviderKind::Claude, "claude", "claude auth login"),
            ] {
                let own = home.0.join(format!(".{bin}"));
                fs::create_dir(&own).unwrap();
                let history = own.join("history");
                fs::write(&history, "keep this").unwrap();
                // Give no answer on the first check. On retry the client reports signed out.
                let program = home.0.join("bin").join(bin);
                fs::rename(&program, program.with_extension("real")).unwrap();
                vapor_test_support::write_ready_script(
                    &program,
                    r#"#!/bin/sh
if [ ! -f "$0.asked" ]; then
    : > "$0.asked"
    exit 1
fi
# Keep the command name and arguments when the stand-in handles the retry.
. "$0.real"
"#,
                    0o755,
                );
                home.person_picks(&["give up"]);
                assert_eq!(home.login(Who::New(client), &[""]).await, Ok(1));
                assert_eq!(fs::read_to_string(&history).unwrap(), "keep this");
                assert_eq!(home.calls(login), 1);
                assert_eq!(home.calls("auth logout"), 0);
                assert!(home.logins().is_empty());
            }
        });
    }

    #[cfg(unix)]
    #[test]
    fn discard_skips_links_replacements_and_profiles_moved_outside_vapor() {
        alone(|home| async move {
            let sign_in = SignIn {
                client: VaporClient::standalone(home.store()),
                home: home.0.clone(),
                person: Person::Away,
            };
            let make = || Place::make(ProviderKind::Claude, &home.0, &[]).unwrap();
            let made = make();
            let path = made.place().files(&home.0);
            let moved = home.0.join("moved");
            fs::rename(&path, &moved).unwrap();
            std::os::unix::fs::symlink(&moved, &path).unwrap();
            sign_in.discard(made).await;
            assert!(path.is_symlink());

            let made = make();
            let path = made.place().files(&home.0);
            fs::remove_dir(&path).unwrap();
            fs::create_dir(&path).unwrap();
            sign_in.discard(made).await;
            assert!(path.is_dir());

            let made = make();
            let path = made.place().files(&home.0);
            let parent = path.parent().unwrap();
            let outside = home.0.join("outside");
            fs::rename(parent, &outside).unwrap();
            std::os::unix::fs::symlink(&outside, parent).unwrap();
            sign_in.discard(made).await;
            assert!(path.is_dir());
            assert_eq!(home.calls("auth logout"), 0);
        });
    }

    #[test]
    fn an_unanswered_snapshot_cannot_authorize_logout_or_removal() {
        alone(|home| async move {
            let address = crate::onboarding::stand_in::serve(drop);
            let sign_in = SignIn {
                client: VaporClient::new(&format!("http://{address}"), Some(home.store())).unwrap(),
                home: home.0.clone(),
                person: Person::Away,
            };
            let made = Place::make(ProviderKind::Claude, &home.0, &[]).unwrap();
            let folder = made.place().files(&home.0);
            sign_in.discard(made).await;
            assert!(folder.is_dir());
            assert_eq!(home.calls("auth logout"), 0);
        });
    }

    #[test]
    fn a_saved_login_keeps_its_number_even_when_its_folder_is_gone() {
        alone(|home| async move {
            let claude = || Who::New(ProviderKind::Claude);
            home.person_picks(&[
                "ann@example.com/1",
                "bob@example.com/1",
                "cat@example.com/1",
            ]);
            assert_eq!(home.login(claude(), &[]).await, Ok(0));
            assert_eq!(home.login(claude(), &[]).await, Ok(0));
            let profiles = home.0.join(".config/vapor/profiles/claude");
            fs::remove_dir_all(profiles.join("1")).unwrap();
            assert_eq!(home.login(claude(), &[]).await, Ok(0));
            assert!(!profiles.join("1").exists());
            assert!(profiles.join("2/named-login").is_file());
            assert_eq!(home.logins().len(), 3);
        });
    }

    /// The daemon finishes saving the login after taking the snapshot that omits it.
    fn slow_daemon(home: &Home, answers: &[&'static str]) -> SignIn {
        home.daemon_runs();
        let daemon = home.clone();
        let late = std::sync::Mutex::new(None);
        let address = crate::onboarding::stand_in::serve(move |asked| match asked.what.as_str() {
            "POST /v1/accounts/new" => {
                daemon.note("save login");
                let row: AccountRecord = serde_json::from_slice(&asked.body).unwrap();
                *late.lock().unwrap() = Some(row);
            }
            "GET /v1/snapshot" => {
                let before = daemon.store().snapshot().unwrap();
                if let Some(row) = late.lock().unwrap().take() {
                    daemon.store().upsert_account(row).unwrap();
                }
                asked.answer(200, &serde_json::to_string(&before).unwrap());
            }
            _ => daemon.answer(asked),
        });
        SignIn {
            client: VaporClient::new(&format!("http://{address}"), None).unwrap(),
            home: home.0.clone(),
            person: Person::Answers(answers.iter().copied().collect()),
        }
    }

    async fn adds_bob_while_the_daemon_is_slow(home: &Home, answers: &[&'static str]) -> i32 {
        home.uses_claude("ann@example.com/1");
        let claude = || Who::New(ProviderKind::Claude);
        assert_eq!(home.login(claude(), &[""]).await, Ok(0));
        home.person_picks(&["bob@example.com/1"]);
        slow_daemon(home, answers).run(claude()).await.unwrap()
    }

    #[test]
    fn retry_finds_the_clients_existing_login_after_a_late_save() {
        alone(|home| async move {
            home.uses_claude("ann@example.com/1");
            let sign_in = slow_daemon(&home, &["", ""]);
            assert_eq!(sign_in.run(Who::New(ProviderKind::Claude)).await, Ok(0));
            assert_eq!(home.calls("auth login"), 0);
            assert_eq!(home.calls("save login"), 1);
        });
    }

    #[test]
    fn second_look_stopping_keeps_a_login_that_the_daemon_saved_late() {
        alone(|home| async move {
            assert_eq!(adds_bob_while_the_daemon_is_slow(&home, &[]).await, 1);
            assert_eq!(home.logins().len(), 2);
            let folder = home.0.join(".config/vapor/profiles/claude/1");
            let signed_out = home.calls("auth logout");
            assert_eq!(signed_out, 0);
            assert!(
                folder.join("named-login").is_file(),
                "Vapor lists this login and removed its folder. Sign-outs: {signed_out}"
            );
        });
    }

    #[test]
    fn second_look_trying_again_finds_the_login_that_the_daemon_saved_late() {
        alone(|home| async move {
            assert_eq!(adds_bob_while_the_daemon_is_slow(&home, &[""]).await, 0);
            assert_eq!(home.logins().len(), 2);
            assert_eq!(home.calls("auth login"), 1);
            assert_eq!(home.calls("save login"), 1);
        });
    }

    #[test]
    fn an_account_is_added_once_and_a_failed_sign_in_leaves_no_folder() {
        alone(|home| async move {
            let claude = || Who::New(ProviderKind::Claude);
            home.person_picks(&["give up", "ann@example.com/1"]);
            assert_eq!(home.login(claude(), &[""]).await, Ok(0));
            let folders = home.0.join(".config/vapor/profiles/claude");
            let left = || fs::read_dir(&folders).unwrap().count();
            // The same account, and then the person stops.
            home.person_picks(&["ann@example.com/1"]);
            assert_eq!(home.login(claude(), &[]).await, Ok(1));
            assert_eq!((home.logins().len(), left()), (1, 0));
            // On a Mac the login is outside the folder, so the client removes it.
            assert_eq!(home.calls("auth logout in "), 1);
            assert_eq!(home.calls("auth logout in its own folder"), 0);
            // The same address in another organization is another login.
            home.person_picks(&["ann@example.com/2"]);
            assert_eq!(home.login(claude(), &[]).await, Ok(0));
            assert_eq!((home.logins().len(), left()), (2, 1));
        });
    }

    #[test]
    fn signing_in_again_asks_for_the_same_account() {
        alone(|home| async move {
            home.person_picks(&["ann@example.com/1"]);
            assert_eq!(home.login(Who::New(ProviderKind::Claude), &[]).await, Ok(0));
            let again = || Who::Harness("claude:ann-example".into());
            let mut row = home.row("claude:ann-example");
            row.readiness = AccountReadiness::SignedOut;
            home.store().upsert_account(row).unwrap();
            // Another account signs in. The login says so until the right one is back.
            home.person_picks(&["bob@example.com/1"]);
            assert_eq!(home.login(again(), &[]).await, Ok(1));
            assert_eq!(home.row("claude:ann-example").label, "bob@example.com");
            let mut row = home.row("claude:ann-example");
            row.label = "ann@example.com".into();
            home.store().upsert_account(row).unwrap();
            home.person_picks(&["bob@example.com/1", "ann@example.com/1"]);
            assert_eq!(home.login(again(), &[""]).await, Ok(0));
            let row = home.row("claude:ann-example");
            assert_eq!(row.label, "ann@example.com");
            assert_eq!(row.readiness, AccountReadiness::Ready);
            assert_eq!(home.calls("--email ann@example.com in its own folder"), 3);
            // The other organization of the same address isn't this login.
            home.person_picks(&["ann@example.com/2"]);
            assert_eq!(home.login(again(), &[]).await, Ok(1));
            assert!(
                home.login(Who::Harness("claude:x".into()), &[])
                    .await
                    .is_err()
            );
        });
    }

    /// Vapor 0.7 saved this for `vapor harness add --provider claude`, and it kept no trace of
    /// a folder that the shell named.
    fn as_0_7_saved(home: &Home, label: &str) {
        let place = Place {
            client: ProviderKind::Claude,
            folder: None,
        };
        let account = Account {
            email: label.into(),
            subject: None,
        };
        let mut row = logins::record(&place, &account);
        row.id = AccountId("claude:old".into());
        home.store().upsert_account(row).unwrap();
    }

    #[test]
    fn renewing_a_login_without_a_folder_never_uses_the_shells_folder() {
        alone_in_shell(
            &[("CLAUDE_CONFIG_DIR", "work"), ("CODEX_HOME", "team")],
            |home| async move {
                for (client, variable, file, command) in [
                    (
                        ProviderKind::Claude,
                        "CLAUDE_CONFIG_DIR",
                        "work/named-login",
                        "auth login",
                    ),
                    (
                        ProviderKind::Codex,
                        "CODEX_HOME",
                        "team/auth.json",
                        "codex login",
                    ),
                ] {
                    let place = Place::own(client, &home.0);
                    let login = |email: &str| {
                        logins::record(
                            &place,
                            &Account {
                                email: email.into(),
                                subject: None,
                            },
                        )
                    };
                    let owner = login("bob@example.com");
                    let mut old = login("ann@example.com");
                    old.config_dir = None;
                    home.store().upsert_account(old.clone()).unwrap();
                    let file = home.0.join(file);
                    fs::create_dir_all(file.parent().unwrap()).unwrap();
                    fs::write(&file, "bob@example.com").unwrap();
                    home.person_picks(&["ann@example.com"]);
                    // The shell alone can't identify the old login, even in an unlisted folder.
                    for listed in [true, false] {
                        if listed {
                            home.store().upsert_account(owner.clone()).unwrap();
                        } else {
                            home.store().remove_account(&owner.id, false).unwrap();
                        }
                        let before = home.logins();
                        let why = home
                            .login(Who::Harness(old.id.0.clone()), &[""])
                            .await
                            .unwrap_err();
                        assert!(
                            why.contains(variable) && why.contains("vapor harness login"),
                            "{why}"
                        );
                        assert_eq!(home.calls(command), 0);
                        assert_eq!(fs::read_to_string(&file).unwrap(), "bob@example.com");
                        assert_eq!(home.logins(), before);
                    }
                    // The suggested command adds the account in a private folder.
                    assert_eq!(home.login(Who::New(client), &[]).await, Ok(0));
                    assert_eq!(home.calls(command), 1);
                    assert_eq!(fs::read_to_string(&file).unwrap(), "bob@example.com");
                    assert_eq!(home.row(&old.id.0).config_dir, None);
                }
            },
        );
    }

    #[test]
    fn renewing_a_login_without_a_folder_leaves_another_default_login_alone() {
        alone(|home| async move {
            home.uses_claude("bob@example.com/1");
            assert_eq!(
                home.login(Who::New(ProviderKind::Claude), &[""]).await,
                Ok(0)
            );
            as_0_7_saved(&home, "ann@example.com");
            home.person_picks(&["ann@example.com/1"]);
            let old = || Who::Harness("claude:old".into());
            // A saved owner still owns the folder when signed out.
            fs::remove_file(home.0.join(".claude/own-login")).unwrap();
            let why = home.login(old(), &[]).await.unwrap_err();
            assert!(why.contains("vapor harness login claude"), "{why}");
            // Even without a saved owner, the client can identify a different login.
            home.store()
                .remove_account(&AccountId("claude:bob-example".into()), false)
                .unwrap();
            home.uses_claude("bob@example.com/1");
            assert!(home.login(old(), &[]).await.is_err());
            assert_eq!(home.calls("auth login"), 0);
            assert_eq!(
                fs::read_to_string(home.0.join(".claude/own-login")).unwrap(),
                "bob@example.com/1"
            );
            assert_eq!(home.row("claude:old").config_dir, None);
        });
    }

    #[test]
    fn signing_in_to_a_login_without_a_folder_saves_its_folder() {
        alone(|home| async move {
            as_0_7_saved(&home, "ann@example.com (local)");
            home.person_picks(&["ann@example.com/1"]);
            let old = || Who::Harness("claude:old".into());
            assert_eq!(home.login(old(), &[]).await, Ok(0));
            assert_eq!(home.calls("--email ann@example.com in its own folder"), 1);
            let saved = [login(
                "claude:old",
                "ann@example.com (local)",
                Some(".claude"),
            )];
            assert_eq!(home.logins(), saved);
        });
    }

    #[test]
    fn the_folder_that_the_shell_names_is_saved_with_the_login() {
        alone_in_shell(&[("CLAUDE_CONFIG_DIR", "mine")], |home| async move {
            fs::create_dir(home.0.join("mine")).unwrap();
            fs::write(home.0.join("mine/named-login"), "ann@example.com/1").unwrap();
            let shell = async || {
                let client = VaporClient::standalone(home.store());
                logins::save_shell_folder(&client, &home.0).await.unwrap()
            };
            // The login that used the shell's folder all along gets it, whatever its name.
            as_0_7_saved(&home, "Claude (default)");
            assert!(shell().await.is_some());
            let saved = [login("claude:old", "Claude (default)", Some("mine"))];
            assert_eq!(home.logins(), saved);
            assert!(shell().await.is_none(), "it is saved now");
            // One that is called by another address isn't that login.
            home.store()
                .remove_account(&AccountId("claude:old".into()), true)
                .unwrap();
            as_0_7_saved(&home, "bob@example.com");
            assert!(shell().await.is_some());
            assert_eq!(
                home.logins(),
                [
                    login("claude:ann-example", "ann@example.com", Some("mine")),
                    login("claude:old", "bob@example.com", None),
                ]
            );
            assert_eq!(home.calls("auth login"), 0);
        });
    }

    #[test]
    fn signing_in_keeps_a_persons_hold_whatever_the_reason() {
        alone(|home| async move {
            home.person_picks(&["ann@example.com/1"]);
            assert_eq!(home.login(Who::New(ProviderKind::Claude), &[]).await, Ok(0));
            let id = AccountId("claude:ann-example".into());
            let again = || Who::Harness(id.0.clone());
            let held = home.paused(&id, "Do not use until OAuth audit finishes");
            home.person_picks(&["give up", "ann@example.com/1"]);
            assert_eq!(home.login(again(), &[]).await, Ok(1));
            assert_eq!(home.row(&id.0).readiness, held.readiness);
            assert_eq!(home.login(again(), &[]).await, Ok(0));
            assert_eq!(home.row(&id.0).readiness, held.readiness);

            for (reason, until) in [
                ("Signed out", None),
                (claude_auth::UNVERIFIED, None),
                ("Keep this login for the design review", None),
                ("needs /login", Some(u64::MAX)),
            ] {
                let held = home
                    .store()
                    .hold_account_until(&id, reason.into(), until)
                    .unwrap();
                home.person_picks(&["ann@example.com/1"]);
                assert_eq!(home.login(again(), &[""]).await, Ok(0));
                assert_eq!(home.row(&id.0).readiness, held.readiness);
            }
            // The provider can report the same words in a sign-in restriction.
            let mut row = home.row(&id.0);
            row.readiness = claude_auth::unverified();
            home.store().upsert_account(row).unwrap();
            home.person_picks(&["ann@example.com/1"]);
            assert_eq!(home.login(again(), &[]).await, Ok(0));
            assert_eq!(home.row(&id.0).readiness, AccountReadiness::Ready);
        });
    }

    #[test]
    fn antigravity_says_which_login_it_replaces_first() {
        alone(|home| async move {
            let agy = || Who::New(ProviderKind::Antigravity);
            home.person_picks(&["ann@example.com"]);
            assert_eq!(home.login(agy(), &[]).await, Ok(0));
            let state = |id: &str| {
                let meta = ExclusiveSlotMeta::from_record(&home.row(id)).unwrap();
                (meta.state, meta.email.unwrap())
            };
            let active = |email: &str| (ExclusiveSlotState::Active, email.to_owned());
            let parked = |email: &str| (ExclusiveSlotState::Parked, email.to_owned());
            assert_eq!(state("agy:ann-example"), active("ann@example.com"));

            // Nothing is signed out before the person agrees, or while a session runs.
            home.person_picks(&["bob@example.com"]);
            assert_eq!(home.login(agy(), &[]).await, Ok(1));
            let busy = home.store();
            let session = vapor_proto::AcquireLeaseRequest {
                session_id: vapor_proto::SessionId("session".into()),
                host_id: vapor_proto::HostId("local".into()),
                provider: ProviderKind::Antigravity,
                tier: vapor_proto::ModelTier::Frontier,
                exclude_accounts: Vec::new(),
                allow_model_fallback: true,
                allow_cross_provider: false,
                has_queued_images: false,
                ttl_secs: 600,
            };
            assert!(busy.acquire_lease(session).unwrap().is_some());
            assert_eq!(home.login_with(busy, agy(), &[""]).await, Ok(1));
            // Nor while Vapor itself changes the login.
            let ann = home.row("agy:ann-example");
            let mut moving = ann.clone();
            let mut meta = slot(&moving);
            meta.state = ExclusiveSlotState::Switching;
            meta.apply_to_record(&mut moving);
            home.store().upsert_account(moving).unwrap();
            assert_eq!(home.login(agy(), &[""]).await, Ok(1));
            assert_eq!(home.calls("agy logout"), 0);
            home.store().upsert_account(ann).unwrap();

            assert_eq!(home.login(agy(), &[""]).await, Ok(0));
            assert_eq!(home.calls("agy logout"), 1);
            assert_eq!(state("agy:ann-example"), parked("ann@example.com"));
            assert_eq!(state("agy:bob-example"), active("bob@example.com"));

            // Back to the first one, which `vapor harness login <id>` also does.
            home.person_picks(&["ann@example.com"]);
            let ann = Who::Harness("agy:ann-example".into());
            assert_eq!(home.login(ann.clone(), &[""]).await, Ok(0));
            assert_eq!(state("agy:ann-example"), active("ann@example.com"));
            assert_eq!(state("agy:bob-example"), parked("bob@example.com"));
            // It is active now, so there is nothing to do.
            assert_eq!(home.login(ann, &[]).await, Ok(0));
            assert_eq!(home.calls("agy logout"), 2);
        });
    }

    #[test]
    fn a_login_without_a_known_address_gets_one_when_it_is_replaced() {
        let account = |email: &str| Account {
            email: email.into(),
            subject: None,
        };
        let place = Place {
            client: ProviderKind::Antigravity,
            folder: None,
        };
        let mut local = logins::record(&place, &account("ann@example.com"));
        local.id = AccountId("agy:local".into());
        local.label = "Antigravity (local)".into();
        local.facets.clear();
        let (ann, bob) = (account("Ann@example.com"), account("bob@example.com"));
        let (parked, active) = active_login(vec![local.clone()], None, Some(&ann), &bob, 7);
        assert_eq!(parked.len(), 1);
        assert_eq!(slot(&parked[0]).state, ExclusiveSlotState::Parked);
        assert_eq!(slot(&parked[0]).email.as_deref(), Some("ann@example.com"));
        assert!(matches!(active, Active::New(row) if row.id.0 == "agy:bob-example"));
        // With nobody signed in before, it is the login that just signed in, also when another
        // one was active and the person asked for this one.
        let other = logins::record(&place, &account("cat@example.com"));
        let asked = local.id.clone();
        let alone = active_login(vec![local.clone()], None, None, &bob, 7);
        let among = active_login(vec![other, local], Some(&asked), None, &bob, 7);
        for ((parked, active), others) in [(alone, 0), (among, 1)] {
            assert_eq!(parked.len(), others);
            let Active::Known(row) = active else {
                panic!("the login without an address is the one that signed in");
            };
            assert_eq!(row.id, asked);
            assert_eq!(slot(&row).email.as_deref(), Some("bob@example.com"));
            assert_eq!(slot(&row).last_active_at_secs, Some(7));
        }
    }

    #[test]
    fn a_client_that_is_missing_or_silent_is_named() {
        alone(|home| async move {
            let script = |who| {
                SignIn {
                    client: VaporClient::standalone(home.store()),
                    home: home.0.clone(),
                    person: Person::Away,
                }
                .run(who)
            };
            fs::remove_file(home.0.join("bin/codex")).unwrap();
            let why = script(Who::New(ProviderKind::Codex)).await.unwrap_err();
            assert!(why.contains("Codex isn't installed"), "{why}");
            assert!(why.contains("https://"), "{why}");
            // A script can't confirm that a login goes away, so nothing goes.
            home.person_picks(&["ann@example.com"]);
            let agy = || Who::New(ProviderKind::Antigravity);
            assert_eq!(script(agy()).await, Ok(0));
            let why = script(agy()).await.unwrap_err();
            assert!(why.contains("Signing in replaces ann@example.com"), "{why}");
            assert_eq!(home.calls("agy logout"), 0);
            assert!(!home.0.join(".config/vapor/profiles").exists());
        });
    }
}
