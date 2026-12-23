// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapor harness login`: adds a login, or signs in to one again.
//!
//! The client's own sign-in runs in this terminal, so a password or a code only ever goes to
//! the client. Afterwards Vapor asks the client who is signed in.

use crate::client::VaporClient;
use crate::onboarding::logins::{self, Account, Place, Reading, name};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::process::Command;
use tokio::task::JoinHandle;
use vapor_core::ranking::timed_hold;
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, ExclusiveSlotMeta, ExclusiveSlotState, ProviderKind,
};
use vapor_providers::claude_auth;

/// What people trip over on Claude's pages. The address goes in first, and then a field asks for
/// a code next to a button that says "Verify email address".
const CLAUDE_PAGES: &str = "\
Claude asks you to sign in again, even when claude.ai is open in that browser.
If it asks for a verification code, open the link in the newest email from Claude to see the code, \
because the code of an older email is refused.";

const USAGE: &str = "usage: vapor harness login <claude|codex|antigravity|harness-id>";

/// Whose login to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Who {
    /// One more login of this client.
    New(ProviderKind),
    /// The login with this harness ID, again.
    Harness(String),
}

/// Reads the words after `vapor harness login`. Nothing means that help was asked for.
pub(super) fn parse(args: impl Iterator<Item = String>) -> Result<Option<Who>, String> {
    let args: Vec<String> = args.collect();
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
    {
        return Ok(None);
    }
    let [who] = args.as_slice() else {
        return Err(format!("Name one client or one harness ID. {USAGE}"));
    };
    Ok(Some(match who.as_str() {
        "claude" => Who::New(ProviderKind::Claude),
        "codex" => Who::New(ProviderKind::Codex),
        "antigravity" | "agy" => Who::New(ProviderKind::Antigravity),
        "opencode" => return Err("Run `vapor opencode login` to connect OpenCode.".into()),
        "" => return Err(format!("Name one client or one harness ID. {USAGE}")),
        flag if flag.starts_with('-') => return Err(format!("unknown option `{flag}`. {USAGE}")),
        id => Who::Harness(id.to_owned()),
    }))
}

/// Signs in, and returns the exit status: 0 once the login is ready to use.
pub(super) async fn run(who: Who) -> Result<i32, String> {
    let home = crate::client::local_person_home("Signing in")?;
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

/// What earlier attempts of this command did.
#[derive(Default)]
struct Progress {
    place: Option<Place>,
    /// This command made the folder, so it removes the folder when no login comes of it.
    made: bool,
    /// The client finished its sign-in. Only what comes after it is left to do.
    signed_in: bool,
    /// The Antigravity login that this command signed out to make room.
    replaced: Option<Account>,
}

impl SignIn {
    async fn run(mut self, who: Who) -> Result<i32, String> {
        let (client, row) = match who {
            Who::New(client) => (client, None),
            Who::Harness(id) => {
                let row = self.find(&id).await?;
                (row.provider, Some(row))
            }
        };
        let mut progress = Progress::default();
        loop {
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
                    self.end_hold(&id).await?;
                    // Shows the login's usage at once. The daemon also reads it by itself, later.
                    tokio::select! {
                        _ = self.client.probe() => {}
                        () = tokio::time::sleep(Duration::from_secs(20)) => {}
                        _ = tokio::signal::ctrl_c() => {}
                    }
                    return Ok(0);
                }
                Err(Failed::Because(why)) => why,
                Err(Failed::Stopped) => {
                    self.discard(&progress).await;
                    return Ok(1);
                }
            };
            if self.person.is_away() {
                self.discard(&progress).await;
                return Err(why);
            }
            println!("\n{why}");
            let again = "Press Enter to try again, or Ctrl+C to stop.";
            if self.person.answer(again).await.is_none() {
                self.discard(&progress).await;
                return Ok(1);
            }
        }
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

    /// Ends a hold that was there because nobody was signed in. A person who set a hold for
    /// another reason may still want it, so for that one this asks.
    async fn end_hold(&mut self, id: &AccountId) -> Result<(), String> {
        let row = self.find(&id.0).await?;
        let Some(reason) = hold(&row.readiness) else {
            return Ok(());
        };
        if !is_about_the_sign_in(reason) {
            println!("Vapor doesn't use this login, because it is on hold: {reason}");
            let question = "Press Enter to end the hold, or type n to keep it.";
            let answer = self.person.answer(question).await;
            if answer.is_none_or(|answer| answer.to_ascii_lowercase().starts_with('n')) {
                println!(
                    "To end the hold later, run `vapor harness unhold {}`.",
                    id.0
                );
                return Ok(());
            }
        }
        match self.client.unhold_account(id).await {
            Ok(_) => println!("The hold on this login is over."),
            Err(why) => {
                return Err(format!(
                    "Vapor couldn't end the hold on this login: {why}. Run `vapor harness unhold {}` to try again.",
                    id.0
                ));
            }
        }
        Ok(())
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
        tokio::task::spawn_blocking(move || place.read(&program, &home))
    }

    /// Adds a login of Claude Code or Codex.
    async fn add(
        &mut self,
        client: ProviderKind,
        progress: &mut Progress,
    ) -> Result<Ready, Failed> {
        let program = self.program(client)?;
        let rows = self.rows(client).await?;
        let place = match &progress.place {
            Some(place) => place.clone(),
            None => {
                // The first login goes where the client keeps its own, so the same login and
                // the same settings also work outside Vapor.
                let own = Place::own(client, &self.home);
                let free = !rows
                    .iter()
                    .any(|row| Place::of(row, &self.home).shares_files_with(&own, &self.home));
                let found = match free {
                    true => self.read(&own, &program).await,
                    false => Reading::Unknown,
                };
                let place = match found {
                    Reading::SignedOut => own,
                    Reading::SignedIn(account)
                        if self.owner(&rows, &program, &account).await.is_none()
                            && self.wants(client, &account).await? =>
                    {
                        return self.save_new(&own, account).await;
                    }
                    _ => {
                        progress.made = true;
                        Place::make(client, &self.home)?
                    }
                };
                progress.place = Some(place.clone());
                place
            }
        };
        let account = self
            .sign_in(&place, &program, None, &mut progress.signed_in)
            .await?;
        if let Some(owner) = self.owner(&rows, &program, &account).await {
            progress.signed_in = false;
            return Err(Failed::Because(format!(
                "Vapor already has {} as `{}`. Choose another account to add one.",
                account.email, owner.id.0
            )));
        }
        self.save_new(&place, account).await
    }

    async fn save_new(&self, place: &Place, account: Account) -> Result<Ready, Failed> {
        let saved = logins::add(&self.client, &logins::record(place, &account)).await?;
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

    /// Signs in again to a login of Claude Code or Codex.
    async fn renew(
        &mut self,
        row: &AccountRecord,
        progress: &mut Progress,
    ) -> Result<Ready, Failed> {
        let program = self.program(row.provider)?;
        let place = Place::of(row, &self.home);
        let expected = match logins::address(row) {
            Some(email) => {
                let before = match progress.signed_in {
                    true => Reading::Unknown,
                    false => self.read(&place, &program).await,
                };
                Some(match before {
                    Reading::SignedIn(now) if now.email.eq_ignore_ascii_case(&email) => now,
                    _ => Account {
                        email,
                        subject: None,
                    },
                })
            }
            None => None,
        };
        let email = expected.as_ref().map(|account| account.email.as_str());
        let account = self
            .sign_in(&place, &program, email, &mut progress.signed_in)
            .await?;
        // The folder holds the new login either way, so its name must say so.
        self.save_renewed(row, &account).await?;
        match expected {
            Some(expected) if !expected.is(&account) => {
                progress.signed_in = false;
                let same_address = expected.email.eq_ignore_ascii_case(&account.email);
                Err(Failed::Because(if same_address {
                    format!(
                        "You signed in to another organization of {}. Try again to choose the one you had.",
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

    async fn save_renewed(&self, row: &AccountRecord, account: &Account) -> Result<(), String> {
        // Minutes can pass in the browser, so change the login as it is now.
        let mut rows = self.rows(row.provider).await?;
        let Some(index) = rows.iter().position(|now| now.id == row.id) else {
            return Err(format!("`{}` was removed from Vapor.", row.id.0));
        };
        let mut now = rows.swap_remove(index);
        let renamed = claude_auth::address_in_name(&now.label)
            .is_some_and(|address| !address.eq_ignore_ascii_case(&account.email));
        let blocked = needed_sign_in(&now.readiness);
        // Vapor 0.7 could save a Claude login without its folder. The person signed in to it
        // here, so its folder is known. On a Mac, another login can be in the same folder.
        let place = Place::of(&now, &self.home);
        let found = now.provider == ProviderKind::Claude
            && now.config_dir.as_deref().is_none_or(str::is_empty)
            && !rows
                .iter()
                .any(|other| Place::of(other, &self.home).shares_files_with(&place, &self.home));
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
        if renamed || blocked || found {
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
            println!("{client} opens your browser to sign in. Vapor never sees your password.");
            if place.client == ProviderKind::Claude {
                println!("{CLAUDE_PAGES}");
            }
            println!();
            let mut command = in_place(program, place);
            match place.client {
                ProviderKind::Claude => {
                    command.args(["auth", "login", "--claudeai"]);
                    if let Some(email) = email {
                        command.args(["--email", email]);
                    }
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

    /// Makes a login the one that Antigravity uses. It keeps one at a time on a computer.
    async fn antigravity(
        &mut self,
        asked: Option<&AccountRecord>,
        progress: &mut Progress,
    ) -> Result<Ready, Failed> {
        let client = ProviderKind::Antigravity;
        let program = self.program(client)?;
        let place = Place::own(client, &self.home);
        if !progress.signed_in {
            let rows = self.rows(client).await?;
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
                "{sessions} {use_it} Antigravity as {}. A new sign-in would replace that login, so finish {them} first.",
                now.email
            )));
        }
        let replaces = format!(
            "Antigravity keeps one login at a time on this computer. Signing in replaces {}.",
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
        let rows = self.rows(ProviderKind::Antigravity).await?;
        let asked = asked.map(|row| &row.id);
        let (parked, active) = active_login(rows, asked, replaced, now, at);
        for row in &parked {
            self.client.upsert_account(row).await?;
        }
        let saved = match active {
            Active::Known(row) => self.client.upsert_account(&row).await,
            Active::New(row) => logins::add(&self.client, &row).await,
        };
        saved.map(|row| row.id)
    }

    /// Removes a folder that this command made and that no login uses.
    async fn discard(&self, progress: &Progress) {
        let Some(place) = progress.place.as_ref().filter(|_| progress.made) else {
            return;
        };
        let Some(folder) = &place.folder else { return };
        // On a Mac, Claude Code keeps the login outside the folder.
        if place.client == ProviderKind::Claude
            && let Ok(program) = self.program(place.client)
        {
            let mut command = in_place(&program, place);
            command
                .args(["auth", "logout"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let _ = in_this_terminal(command).await;
        }
        let _ = std::fs::remove_dir_all(folder);
    }
}

/// Whether Vapor set this login aside until somebody signs in again.
fn needed_sign_in(readiness: &AccountReadiness) -> bool {
    match readiness {
        AccountReadiness::SignedOut => true,
        AccountReadiness::Limited {
            resets_at_secs: None,
            reason,
        } => reason == claude_auth::UNVERIFIED || reason == "Local login unavailable",
        _ => false,
    }
}

/// Why somebody set this login aside with `vapor harness hold`.
fn hold(readiness: &AccountReadiness) -> Option<&str> {
    match readiness {
        AccountReadiness::Held { reason } => Some(reason),
        AccountReadiness::Limited { reason, .. } if timed_hold(readiness) => {
            let why = reason.split_once(": ").map(|(_, why)| why);
            Some(why.unwrap_or(reason))
        }
        _ => None,
    }
}

fn is_about_the_sign_in(reason: &str) -> bool {
    let reason = reason.to_ascii_lowercase();
    [
        "sign in",
        "sign-in",
        "signin",
        "signed in",
        "signed out",
        "log in",
        "logged in",
        "logged out",
        "/login",
        "login expired",
        "expired login",
        "oauth",
        "reauth",
        "authenticat",
    ]
    .iter()
    .any(|words| reason.contains(words))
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
        (ProviderKind::Codex, None) | (ProviderKind::Antigravity, _) => {}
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
    use std::{env, fs};
    use vapor_core::contracts::PoolTransport;

    /// Like Claude Code on a Mac, this keeps the login of a named folder apart from the login
    /// of its own folder. Each sign-in takes the next account from the file `next`.
    const CLAUDE: &str = r#"#!/bin/sh
login="$HOME/.claude/own-login"
[ -z "$CLAUDE_CONFIG_DIR" ] || login="$CLAUDE_CONFIG_DIR/named-login"
echo "claude $* in ${CLAUDE_CONFIG_DIR:-its own folder}" >> "$HOME/calls"
case "$1 $2" in
"auth status")
    [ -f "$login" ] || { echo '{"loggedIn":false}'; exit 1; }
    who=$(cat "$login")
    echo "{\"loggedIn\":true,\"authMethod\":\"claude.ai\",\"email\":\"${who%/*}\",\"orgId\":\"${who#*/}\"}" ;;
"auth login") . "$HOME/sign-in" ;;
"auth logout") rm -f "$login" ;;
*) exit 9 ;;
esac
"#;

    const CODEX: &str = r#"#!/bin/sh
login="$CODEX_HOME/auth.json"
case "$*" in
login)
    echo "codex login in $CODEX_HOME" >> "$HOME/calls"
    . "$HOME/sign-in" ;;
app-server*)
    account=null
    [ ! -f "$login" ] || account="{\"type\":\"chatgpt\",\"email\":\"$(cat "$login")\",\"accountId\":\"$(cat "$login")\"}"
    while IFS= read -r line; do
        case "$line" in '{"id":'[0-9]*) ;; *) continue ;; esac
        id=${line#'{"id":'}
        case "$line" in
        *'"method":"account/read"'*) out="{\"account\":$account}" ;;
        *'"method":"account/rateLimits/read"'*) out="{\"accountId\":\"$(cat "$login")\"}" ;;
        *) out='{}' ;;
        esac
        echo "{\"id\":${id%%,*},\"result\":$out}"
    done ;;
*) exit 9 ;;
esac
"#;

    const AGY: &str = r#"#!/bin/sh
login="$HOME/.gemini/antigravity-cli/login"
echo "agy $*" >> "$HOME/calls"
case "$*" in
"login --status")
    [ -f "$login" ] || { echo "Not signed in."; exit 1; }
    echo "Signed in as $(cat "$login") (Google OAuth)." ;;
login) . "$HOME/sign-in" ;;
logout) rm "$login" ;;
*) exit 9 ;;
esac
"#;

    /// What the person does in the browser: pick the next account, or give up.
    const SIGN_IN: &str = r#"
who=$(head -n 1 "$HOME/next")
tail -n +2 "$HOME/next" > "$HOME/rest"
mv "$HOME/rest" "$HOME/next"
[ -n "$who" ] && [ "$who" != "give up" ] || exit 1
mkdir -p "${login%/*}"
echo "$who" > "$login"
"#;

    struct Home(PathBuf);

    impl Home {
        fn person_picks(&self, accounts: &[&str]) {
            fs::write(self.0.join("next"), accounts.join("\n") + "\n").unwrap();
        }

        fn store(&self) -> LocalPoolStore {
            LocalPoolStore::open(self.0.join(".config/vapor/pool.json")).unwrap()
        }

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

        /// Each login's ID, name, and folder below the home folder.
        fn logins(&self) -> Vec<(String, String, Option<String>)> {
            let rows = self.store().snapshot().unwrap().accounts;
            rows.into_iter()
                .map(|row| {
                    let folder = row.config_dir.map(|dir| {
                        let below = Path::new(&dir).strip_prefix(&self.0).unwrap();
                        below.to_str().unwrap().to_owned()
                    });
                    (row.id.0, row.label, folder)
                })
                .collect()
        }

        fn row(&self, id: &str) -> AccountRecord {
            let rows = self.store().snapshot().unwrap().accounts;
            rows.into_iter().find(|row| row.id.0 == id).unwrap()
        }

        fn calls(&self, containing: &str) -> usize {
            let calls = fs::read_to_string(self.0.join("calls")).unwrap_or_default();
            calls
                .lines()
                .filter(|call| call.contains(containing))
                .count()
        }
    }

    fn login(id: &str, name: &str, folder: Option<&str>) -> (String, String, Option<String>) {
        (id.into(), name.into(), folder.map(str::to_owned))
    }

    /// Runs the test `name` in a process of its own, where the home folder is empty and the
    /// clients are stand-ins.
    fn alone<F: Future<Output = ()>>(name: &str, test: impl FnOnce(Home) -> F) {
        alone_in_shell(name, &[], test);
    }

    /// Like [`alone`], in a shell that names folders below the home folder.
    fn alone_in_shell<F: Future<Output = ()>>(
        name: &str,
        folders: &[(&str, &str)],
        test: impl FnOnce(Home) -> F,
    ) {
        const HOME: &str = "VAPOR_SIGN_IN_TEST_HOME";
        if let Some(home) = env::var_os(HOME) {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            return runtime.block_on(test(Home(home.into())));
        }
        let folder = tempfile::tempdir().unwrap();
        let home = folder.path().canonicalize().unwrap();
        fs::write(home.join("sign-in"), SIGN_IN).unwrap();
        let (_, module) = module_path!().split_once("::").unwrap();
        let mut again = std::process::Command::new(env::current_exe().unwrap());
        again
            .args(["--exact", &format!("{module}::{name}"), "--nocapture"])
            .env_clear()
            .envs([("PATH", "/usr/bin:/bin")])
            .envs([(HOME, &home), ("HOME", &home)])
            .envs(folders.iter().map(|(name, below)| (name, home.join(below))));
        for (variable, client, script) in [
            ("VAPOR_CLAUDE_BIN", "claude", CLAUDE),
            ("VAPOR_CODEX_BIN", "codex", CODEX),
            ("VAPOR_AGY_BIN", "agy", AGY),
        ] {
            let program = home.join(client);
            vapor_test_support::write_executable(&program, script, 0o755);
            again.env(variable, program);
        }
        let ended = again.output().unwrap();
        let said = String::from_utf8_lossy(&ended.stdout);
        let failed = String::from_utf8_lossy(&ended.stderr);
        assert!(
            ended.status.success() && said.contains("1 passed"),
            "{said}\n{failed}"
        );
    }

    #[test]
    fn a_client_or_a_harness_id_follows_login() {
        let read = |words: &[&str]| parse(words.iter().map(|word| (*word).to_owned()));
        for (word, client) in [
            ("claude", ProviderKind::Claude),
            ("codex", ProviderKind::Codex),
            ("antigravity", ProviderKind::Antigravity),
            ("agy", ProviderKind::Antigravity),
        ] {
            assert_eq!(read(&[word]), Ok(Some(Who::New(client))));
        }
        assert_eq!(
            read(&["claude:work"]),
            Ok(Some(Who::Harness("claude:work".into())))
        );
        assert_eq!(read(&["--help"]), Ok(None));
        assert_eq!(read(&["claude", "-h"]), Ok(None));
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
    fn the_first_login_uses_the_clients_own_folder_and_the_next_one_gets_a_folder() {
        alone(
            "the_first_login_uses_the_clients_own_folder_and_the_next_one_gets_a_folder",
            |home| async move {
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
                assert!(home.0.join(second).join("config.toml").is_file());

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
            },
        );
    }

    #[test]
    fn a_login_the_client_already_has_needs_no_new_sign_in() {
        alone(
            "a_login_the_client_already_has_needs_no_new_sign_in",
            |home| async move {
                fs::create_dir(home.0.join(".claude")).unwrap();
                fs::write(home.0.join(".claude/own-login"), "ann@example.com/1").unwrap();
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
            },
        );
    }

    #[test]
    fn an_account_is_added_once_and_a_failed_sign_in_leaves_no_folder() {
        alone(
            "an_account_is_added_once_and_a_failed_sign_in_leaves_no_folder",
            |home| async move {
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
            },
        );
    }

    #[test]
    fn signing_in_again_asks_for_the_same_account() {
        alone(
            "signing_in_again_asks_for_the_same_account",
            |home| async move {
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
            },
        );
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
    fn signing_in_to_a_login_without_a_folder_saves_its_folder() {
        alone(
            "signing_in_to_a_login_without_a_folder_saves_its_folder",
            |home| async move {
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
            },
        );
    }

    #[test]
    fn the_folder_that_the_shell_names_is_saved_with_the_login() {
        alone_in_shell(
            "the_folder_that_the_shell_names_is_saved_with_the_login",
            &[("CLAUDE_CONFIG_DIR", "mine")],
            |home| async move {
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
            },
        );
    }

    #[test]
    fn signing_in_again_ends_a_hold_that_was_about_the_sign_in() {
        alone(
            "signing_in_again_ends_a_hold_that_was_about_the_sign_in",
            |home| async move {
                home.person_picks(&["ann@example.com/1"]);
                assert_eq!(home.login(Who::New(ProviderKind::Claude), &[]).await, Ok(0));
                let id = AccountId("claude:ann-example".into());
                let signs_in = async |reason: &str, answers: &[&'static str]| {
                    let store = home.store();
                    store.hold_account(&id, reason.into()).unwrap();
                    drop(store);
                    home.person_picks(&["ann@example.com/1"]);
                    let again = Who::Harness(id.0.clone());
                    assert_eq!(home.login(again, answers).await, Ok(0), "{reason}");
                    home.row(&id.0).readiness
                };
                for reason in ["Signed out", "OAuth token expired", "needs /login"] {
                    assert_eq!(signs_in(reason, &[]).await, AccountReadiness::Ready);
                }
                // Whoever set another hold may still want it.
                let other = "Keep this login for the design review";
                let held = AccountReadiness::Held {
                    reason: other.into(),
                };
                assert_eq!(signs_in(other, &["n"]).await, held);
                assert_eq!(signs_in(other, &[]).await, held, "nobody answers");
                assert_eq!(signs_in(other, &[""]).await, AccountReadiness::Ready);
            },
        );
        let until = vapor_core::ranking::hold_readiness("signed out".into(), Some(9));
        assert_eq!(hold(&until), Some("signed out"));
        assert_eq!(hold(&AccountReadiness::SignedOut), None);
    }

    #[test]
    fn antigravity_says_which_login_it_replaces_first() {
        alone(
            "antigravity_says_which_login_it_replaces_first",
            |home| async move {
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
            },
        );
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
        let (ann, bob) = (account("Ann@example.com"), account("bob@example.com"));
        let (parked, active) = active_login(vec![local.clone()], None, Some(&ann), &bob, 7);
        assert_eq!(parked.len(), 1);
        assert_eq!(slot(&parked[0]).state, ExclusiveSlotState::Parked);
        assert_eq!(slot(&parked[0]).email.as_deref(), Some("ann@example.com"));
        assert!(matches!(active, Active::New(row) if row.id.0 == "agy:bob-example"));
        // With nobody signed in before, it is the login that just signed in, also when another
        // one was active and the person asked for this one.
        let mut other = logins::record(&place, &account("cat@example.com"));
        let asked = local.id.clone();
        let alone = active_login(vec![local.clone()], None, None, &bob, 7);
        slot(&other).apply_to_record(&mut other);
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
        alone(
            "a_client_that_is_missing_or_silent_is_named",
            |home| async move {
                let script = |who| {
                    SignIn {
                        client: VaporClient::standalone(home.store()),
                        home: home.0.clone(),
                        person: Person::Away,
                    }
                    .run(who)
                };
                fs::remove_file(home.0.join("codex")).unwrap();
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
            },
        );
    }
}
