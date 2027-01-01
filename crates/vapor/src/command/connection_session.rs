// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Interactive sessions billed outside the subscription pool. There is no lease, limit
//! detector, reviewer, prompt retry, or handoff. Only the person talks to the native client.

use super::{Registration, ToDaemon, to_daemon};
use crate::client::{VaporClient, spawn_session_task};
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use vapor_proto::connection::{
    Bound, CONNECTION_FACET, FOLDER_FACET, Pinned, SPACE_FACET, Selection,
};
use vapor_proto::dispatch::Attachment;
use vapor_proto::{
    AccountId, AdoptSessionRequest, AttachTaskRequest, NATIVE_SESSION_FACET, PoolEvent,
    ProviderKind, RESUME_FACET, SessionId, TaskRecord, is_conversation_id,
};
use vapor_providers::session_options::{Choices, WithOptions};
use vapor_providers::{connection_launch, connections, host_identity, trail};

pub(super) const CHILD: &str = "VAPOR_CONNECTION_CHILD";
const MISSING: &str = "Give --connection a name from 'vapor connections list'.";
const CHANGED: &str = "The saved connection changed. Restore its settings or start a new session.";
const LOST: &str =
    "Vapor couldn't match the saved conversation. The original prompt was left unsent.";

pub(super) fn named(args: &[String]) -> bool {
    args.iter()
        .take_while(|a| *a != "--")
        .any(|arg| arg == "--connection" || arg.starts_with("--connection="))
}

pub(super) fn take_subscription(args: &mut Vec<String>) -> Result<bool, String> {
    let mut position = None;
    for (index, word) in args.iter().take_while(|w| *w != "--").enumerate() {
        if word.starts_with("--subscription=")
            || word == "--subscription" && position.replace(index).is_some()
        {
            return Err("Use --subscription once, without a value.".into());
        }
    }
    let Some(index) = position else {
        return Ok(false);
    };
    if named(args) {
        return Err("Choose either --subscription or --connection NAME for this session.".into());
    }
    args.remove(index);
    Ok(true)
}

fn take_name(args: &mut Vec<String>) -> Result<Option<String>, String> {
    let mut id = None;
    let mut rest = std::mem::take(args).into_iter();
    while let Some(word) = rest.next() {
        if word == "--" {
            args.push(word);
            args.extend(rest);
            break;
        }
        let value = if word == "--connection" {
            rest.next().ok_or(MISSING)?
        } else if let Some(value) = word.strip_prefix("--connection=") {
            value.into()
        } else {
            args.push(word);
            continue;
        };
        if value.is_empty() || value.starts_with('-') || id.replace(value).is_some() {
            return Err(MISSING.into());
        }
    }
    Ok(id)
}

/// Native options can change a client, profile, or destination. There is one positional
/// argument and no option passthrough, including on a project default.
fn prompt(provider: ProviderKind, args: &[String]) -> Result<Option<&str>, String> {
    let client = vapor_providers::model_cache::client(provider);
    let mut words = args.iter().map(String::as_str);
    let mut prompt = None;
    while let Some(word) = words.next() {
        match word {
            "--here" => continue,
            "--" if prompt.is_none() && words.len() == 1 => return Ok(words.next()),
            _ if crate::rex::typed::commands(client).contains(&word)
                || matches!(word, "resume" | "fork" | "help") => {
                return Err("A client command cannot start a connection. To send that word as a prompt, put -- before it.".into());
            }
            _ if !word.starts_with('-') && prompt.is_none() => prompt = Some(word),
            _ => return Err("A connection takes one quoted prompt and no client options. Set the model and provider with 'vapor connections add'.".into()),
        }
    }
    Ok(prompt)
}

fn require_owner() -> Result<(), String> {
    if crate::client::in_a_session() || std::env::var_os(crate::client::AUTH_TOKEN_ENV).is_some() {
        return Err("Start a connection from your personal terminal.".into());
    }
    Ok(())
}

fn directory() -> Result<PathBuf, String> {
    std::env::current_dir().map_err(|e| format!("Vapor couldn't open this folder. {e}"))
}

pub(super) fn check_unbound(
    home: &Path,
    provider: Option<ProviderKind>,
    args: &[String],
) -> Result<(), String> {
    let catalog = connections::read(home)?;
    catalog.allow_logins()?;
    check_folders(&catalog.projects, &directory()?, provider, args)
}

fn check_folders(
    projects: &connections::Projects,
    cwd: &Path,
    provider: Option<ProviderKind>,
    args: &[String],
) -> Result<(), String> {
    if projects.is_empty() {
        return Ok(());
    }
    let check = |folder: &Path| {
        if connections::project_id(projects, folder)?.is_some() {
            return Err(
                "A folder requires a connection. Run `vapor connections here` in that folder to see which client to use."
                    .to_owned(),
            );
        }
        Ok(())
    };
    check(cwd)?;
    // Check what reaches the native client. A Vapor option can sit between
    // two directory arguments and disappears before the client sees the list.
    let mut args = args.to_vec();
    super::extract_autopilot_flags(&mut args, |_| None)?;
    // A native option like "codex -C work" must not send the bound project
    // to a subscription selected for its parent.
    let mut words = args
        .iter()
        .map(String::as_str)
        .take_while(|word| *word != "--")
        .peekable();
    while let Some(word) = words.next() {
        // Claude parses --add-dir as a list up to the next option.
        if provider == Some(ProviderKind::Claude) && word == "--add-dir" {
            while let Some(dir) = words.next_if(|dir| !dir.starts_with('-')) {
                check(&cwd.join(dir))?;
            }
            continue;
        }
        let folder = match word {
            "-C" | "--cd" | "--cwd" | "--add-dir" | "--workspace" => words.next(),
            _ => word
                .strip_prefix("--cd=")
                .or_else(|| word.strip_prefix("--cwd="))
                .or_else(|| word.strip_prefix("--add-dir="))
                .or_else(|| word.strip_prefix("--workspace="))
                .or_else(|| word.strip_prefix("-C=").or_else(|| word.strip_prefix("-C"))),
        };
        if let Some(folder) = folder {
            check(&cwd.join(folder))?;
        }
    }
    Ok(())
}

/// Preserve the choice that authorized the start across the daemon await.
/// A saved conversation or a selection on screen is always explicit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Intent {
    Explicit,
    Folder,
    Admin,
    Remembered,
}

fn resolve(
    catalog: &connections::Catalog,
    cwd: &Path,
    client: ProviderKind,
    id: Option<&str>,
) -> Result<Option<(Bound, Intent)>, String> {
    use connections::Decision;
    let decision = catalog.decide(cwd, client, id)?;
    let Some(bound) = decision.selected()? else {
        return Ok(None);
    };
    let intent = match decision {
        _ if id.is_some() => Intent::Explicit,
        Decision::Folder(_) => Intent::Folder,
        Decision::Default(_) if catalog.policy.defaults[&client].admin => Intent::Admin,
        Decision::Default(_) => Intent::Remembered,
        _ => return Err(CHANGED.into()),
    };
    Ok(Some((bound.clone(), intent)))
}

impl Intent {
    /// A bare client command can gain a paid destination without the
    /// person changing their command. Check before sending text to it.
    fn confirm_prompt(self, bound: &Bound) -> Result<bool, String> {
        let label = match self {
            Self::Admin => "Team default",
            Self::Remembered => "Your default",
            Self::Explicit | Self::Folder => return Ok(true),
        };
        if !std::io::stdin().is_terminal()
            || !std::io::stdout().is_terminal()
            || !std::io::stderr().is_terminal()
        {
            return Err("Review the default in an interactive terminal.".into());
        }
        let c = &bound.connection;
        eprint!(
            "{label} · {} · {} · Payer label {}. Charges may apply. Send this prompt? [y/N] ",
            c.id, c.model, c.payer
        );
        std::io::stderr()
            .flush()
            .map_err(|_| "Could not show the confirmation.")?;
        confirmed(std::io::stdin().lock())
    }

    fn current(self, home: &Path, cwd: &Path, bound: &Bound) -> Result<bool, String> {
        let conn = &bound.connection;
        let id = (self == Self::Explicit).then_some(conn.id.as_str());
        Ok(
            resolve(&connections::read(home)?, cwd, conn.source.provider(), id)?
                .is_some_and(|(b, how)| b == *bound && how == self),
        )
    }
}

fn confirmed(mut input: impl BufRead) -> Result<bool, String> {
    let mut answer = String::new();
    input
        .read_line(&mut answer)
        .map_err(|_| "Confirmation interrupted. The prompt was not sent.")?;
    Ok(
        answer.ends_with('\n')
            && matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"),
    )
}

/// None leaves the usual subscription path untouched.
pub(super) async fn by_hand(
    provider: ProviderKind,
    args: &mut Vec<String>,
) -> Option<Result<i32, String>> {
    let subscription = match take_subscription(args) {
        Ok(flag) => flag,
        Err(e) => return Some(Err(e)),
    };
    let mut args = args.to_vec();
    let id = match take_name(&mut args) {
        Err(why) => return Some(Err(why)),
        Ok(id) => id,
    };
    // A session already has a destination. A selection must never be silently
    // dropped, or interpreted as the value of a saved-session argument.
    let mut options = args.iter().take_while(|s| *s != "--").cloned().collect();
    match super::extract_task_flag(&mut options) {
        Err(why) => return Some(Err(why)),
        Ok(Some(_)) if subscription || id.is_some() => {
            return Some(Err(
                "A saved session already has a destination. Omit --connection and --subscription."
                    .into(),
            ));
        }
        Ok(Some(_)) => return None,
        Ok(None) => {}
    }
    let Some(home) = vapor_os::paths::local_client_home().filter(|p| p.is_absolute()) else {
        return Some(Err(
            "Set HOME to an absolute path to check the connections for this folder.".into(),
        ));
    };
    let cwd = match directory() {
        Ok(path) => path,
        Err(why) => return Some(Err(why)),
    };
    let selected = connections::read(&home).and_then(|catalog| {
        if !subscription && let Some(selected) = resolve(&catalog, &cwd, provider, id.as_deref())? {
            return Ok(Some(selected));
        }
        catalog.allow_logins()?;
        check_folders(&catalog.projects, &cwd, Some(provider), &args)?;
        Ok(None)
    });
    let (bound, intent) = match selected {
        Ok(Some(bound)) => bound,
        Ok(None) if id.is_none() => return None,
        Ok(None) => return Some(Err(MISSING.into())),
        Err(why) => return Some(Err(why)),
    };
    Some(
        async {
            require_owner()?;
            let folder_key = trail::profile_key(&cwd).ok_or("Check the project folder.")?;
            let prompt = prompt(provider, &args)?;
            if prompt.is_some() && !intent.confirm_prompt(&bound)? {
                eprintln!("Canceled. The prompt was not sent.");
                return Ok(0);
            }
            let client = VaporClient::local_from_env()?;
            Plan {
                home: &home,
                folder_key,
                cwd,
                bound,
                intent,
                task: None,
                prompt,
                space: trail::random_conversation_id(),
                resume: None,
            }
            .run(client)
            .await
        }
        .await,
    )
}

struct Plan<'a> {
    home: &'a Path,
    cwd: PathBuf,
    folder_key: String,
    bound: Bound,
    intent: Intent,
    task: Option<&'a str>,
    prompt: Option<&'a str>,
    space: String,
    resume: Option<&'a str>,
}

/// A separate command lets an older executable refuse the pane before it can
/// interpret the request as a subscription launch.
pub(super) async fn from_screen(id: &str) -> Result<i32, String> {
    use vapor_providers::mission_receipts;
    require_owner()?;
    let home = vapor_os::paths::local_client_home()
        .filter(|h| h.is_absolute())
        .ok_or("Set HOME to an absolute path.")?;
    let opening = std::env::var(mission_receipts::OPENING)
        .map_err(|_| "Open this connection from the Vapor screen.")?;
    let client = VaporClient::local_from_env()?;
    // Keep the opening locked through a failed launch report. A later opening
    // must never be marked failed by a delayed response from this wrapper.
    let Some(_receipt) = mission_receipts::hold(&home, id, &opening, std::process::id())
        .map_err(|error| mission_receipts::start_error(&error))?
    else {
        eprintln!("This session was closed or is already running.");
        return Ok(1);
    };
    let result = async {
        let task = super::own_record(&client, id).await?;
        super::check_project(&task)?;
        if task.id != id || !matches!(task.state, vapor_proto::TaskState::Launching) {
            return Err("Open this connection from the Vapor screen.".into());
        }
        let plan = from_record(&home, directory()?, &task)?;
        plan.run(client.clone()).await
    }
    .await;
    if result.is_err() {
        let _ = client.task_launch_failed(id).await;
    }
    result
}

fn from_record<'a>(home: &'a Path, cwd: PathBuf, task: &'a TaskRecord) -> Result<Plan<'a>, String> {
    if task.facets.contains_key("vapor.trigger")
        || vapor_proto::missions::mission_of(task).is_some()
    {
        return Err("A connection needs a session started by the person.".into());
    }
    let selection: Selection =
        serde_json::from_value(task.facets.get(CONNECTION_FACET).ok_or(CHANGED)?.clone())
            .map_err(|_| CHANGED)?;
    let folder_key = trail::profile_key(&cwd).ok_or("Check the project folder.")?;
    if task.facets.get(FOLDER_FACET).and_then(|v| v.as_str()) != Some(folder_key.as_str())
        || !Path::new(&task.cwd)
            .canonicalize()
            .is_ok_and(|saved| saved == cwd)
    {
        return Err("Open the connection in its saved folder.".into());
    }
    let bound =
        connections::select(home, &cwd, task.provider, Some(&selection.id))?.ok_or(CHANGED)?;
    if !vapor_core::contracts::connection_matches(&selection, &bound) {
        return Err(CHANGED.into());
    }
    let (space, resume, prompt) = if let Some(value) = task.facets.get(RESUME_FACET) {
        let space = task
            .facets
            .get(SPACE_FACET)
            .and_then(|s| s.as_str())
            .filter(|s| is_conversation_id(s))
            .ok_or(LOST)?;
        let id = value["id"]
            .as_str()
            .filter(|id| is_conversation_id(id))
            .ok_or(LOST)?;
        let native = task.facets.get(NATIVE_SESSION_FACET).ok_or(LOST)?;
        if value["account_id"] != selection.token()
            || native["id"] != id
            || native["provider"] != task.provider.as_str()
            || native["account_id"] != selection.token()
        {
            return Err(LOST.into());
        }
        (space.to_owned(), Some(id), None)
    } else {
        if task.facets.contains_key(SPACE_FACET)
            || task.facets.contains_key(NATIVE_SESSION_FACET)
            || task.session_id.is_some()
            || task.account_id.is_some()
        {
            return Err(LOST.into());
        }
        (
            trail::random_conversation_id(),
            None,
            (!task.prompt.is_empty()).then_some(task.prompt.as_str()),
        )
    };
    Ok(Plan {
        home,
        cwd,
        bound,
        intent: Intent::Explicit,
        task: Some(&task.id),
        folder_key,
        prompt,
        space,
        resume,
    })
}

/// A named connection deliberately has no automatic summary or
/// wrapper capabilities. Show only what the person chose at launch.
fn connection_details(selection: &Selection, folder: &str) -> vapor_proto::below::Details {
    use vapor_proto::{
        below::Details,
        dispatch::Launched,
        home::{Client, Place, Session, SessionState},
    };
    let client = Client::for_connection(selection);
    Details {
        session: Session {
            id: String::new(),
            title: format!("Connection · {}", selection.id),
            client,
            family: None,
            effort: None,
            ultra: false,
            launch: Some(Launched {
                client,
                model: selection.model.clone(),
                effort: None,
                changed: false,
            }),
            folder: folder.into(),
            state: SessionState::Working,
            turn_end: None,
            cut_off: false,
            summary_at: None,
            uses_current_settings: false,
            archive_revision: None,
            place: Place::Elsewhere,
            started: 0,
            updated: 0,
            summary: format!(
                "Payer {} (configured) · No automatic switch",
                selection.payer
            ),
            mission: None,
            role: None,
            login: None,
            repository: None,
            branch: None,
        },
        answered: false,
        login_code: String::new(),
        agents: None,
        fuel: vec![],
        limits: vec![],
        live: vec![],
        chapters: vec![],
        earlier: 0,
        mission: None,
        mission_needs_you: false,
        log: None,
        assignment: None,
        members: vec![],
        work: vec![],
        work_unavailable: false,
    }
}

impl Plan<'_> {
    async fn run(self, client: VaporClient) -> Result<i32, String> {
        let conn = &self.bound.connection;
        let provider = conn.source.provider();
        let folder = self
            .cwd
            .to_str()
            .ok_or("Open a folder with a UTF-8 path.")?;
        let discover =
            || connection_launch::saved_conversation(self.home, conn, &self.space, folder);
        if self.resume.is_some() && discover().as_deref() != self.resume {
            return Err(LOST.into());
        }
        if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
            return Err("Start a connection in an interactive terminal.".into());
        }
        let mut command = connection_launch::command(
            self.home,
            &self.cwd,
            conn,
            &self.space,
            self.prompt,
            self.resume,
        )?;
        command.env(CHILD, "1");
        let pid = std::process::id();
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(|_| "Check the system clock.")?;
        let session_id = SessionId::new(pid, now.as_secs());
        let identity = Pinned {
            selection: self.bound.selection(),
            space: self.space.clone(),
            folder_key: self.folder_key.clone(),
        };
        let account_id = AccountId(identity.selection.token());
        let rex = crate::rex::RexEnv::detect();
        let host_id = host_identity::load_host_id(self.home);
        let registration = |native: Option<String>| {
            let choices = Choices {
                connection: Some(Box::new(identity.clone())),
                ..Default::default()
            };
            let session_id = session_id.clone();
            let account_id = account_id.clone();
            let host_id = host_id.clone();
            let rex_block = rex.block.clone();
            let native_session_id = native;
            match self.task {
                Some(id) => {
                    let request = AttachTaskRequest {
                        pid,
                        host_id,
                        session_id,
                        account_id,
                        rex_block,
                        native_session_id,
                    };
                    Registration::Attach(
                        id.into(),
                        WithOptions {
                            request: Attachment {
                                request,
                                launch: None,
                            },
                            choices,
                        },
                    )
                }
                None => {
                    let request = AdoptSessionRequest {
                        pid,
                        host_id,
                        session_id,
                        account_id,
                        provider,
                        cwd: folder.into(),
                        rex_session: rex.session.clone(),
                        rex_block,
                        native_session_id,
                    };
                    Registration::Adopt(WithOptions { request, choices })
                }
            }
        };
        // A delayed pane must not repeat the initial prompt. The daemon acknowledges
        // this opening and its private directory before the native process can run.
        if let Registration::Attach(id, request) = registration(self.resume.map(str::to_owned)) {
            let attached = client
                .attach_launch(&id, &request)
                .await
                .map_err(String::from)?;
            if attached.id != id
                || attached.session_id.as_ref() != Some(&session_id)
                || attached.account_id.as_ref() != Some(&account_id)
                || attached.facets.get(SPACE_FACET).and_then(|v| v.as_str())
                    != Some(self.space.as_str())
                || attached.facets.get(FOLDER_FACET).and_then(|v| v.as_str())
                    != Some(self.folder_key.as_str())
                || attached.facets.get(CONNECTION_FACET)
                    != Some(&serde_json::json!(identity.selection))
            {
                return Err(CHANGED.into());
            }
        }
        let (reports, messages) = tokio::sync::mpsc::unbounded_channel();
        let sender = spawn_session_task(
            &tokio::runtime::Handle::current(),
            to_daemon::tell(client, session_id.0.clone(), messages, Default::default()),
        );
        let started = Instant::now();
        let mut native = self.resume.map(str::to_owned);
        let _ = reports.send(ToDaemon::Register(registration(native.clone())));
        eprintln!(
            "Vapor · {} · {} · Payer {} (configured) · No automatic switch",
            conn.id, conn.model, conn.payer
        );
        if conn.source == vapor_proto::connection::Source::AgyAdc {
            eprintln!(
                "Antigravity uses the quota project in the ADC file when present. Check billing with your administrator."
            );
        }
        let result = async {
            // The service can restart while acknowledging an opening. Recheck
            // its destination and folder after that await and before spawn.
            if !self.intent.current(self.home, &self.cwd, &self.bound)?
                || trail::profile_key(&self.cwd).as_ref() != Some(&self.folder_key)
            {
                return Err(CHANGED.into());
            }
            let mut child = crate::swap::direct::Child::spawn(command)
                .map_err(|e| format!("Vapor couldn't start the selected client. {e}"))?;
            let rows = child.rows();
            let mut enabled = false;
            let mut check = tokio::time::interval(Duration::from_secs(2));
            check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let status = loop {
                tokio::select! {
                    result = child.wait() => break result.map_err(|e| e.to_string())?,
                    _ = check.tick(), if native.is_none() || rows.is_some() => {
                        if let Some(rows) = &rows {
                            let settings = super::opencode::saved_settings(Some(self.home));
                            let on = settings.is_on(vapor_proto::settings::Setting::SessionDetails) == Some(true);
                            if std::mem::replace(&mut enabled, on) != on {
                                rows.details(on.then(|| connection_details(&identity.selection, folder)));
                            }
                        }
                        if native.is_none() && let Some(id) = discover() {
                            native = Some(id);
                            let _ = reports.send(ToDaemon::Register(registration(native.clone())));
                        }
                    }
                }
            };
            if native.is_none()
                && let Some(id) = discover()
            {
                let _ = reports.send(ToDaemon::Register(registration(Some(id))));
            }
            Ok(status.code().unwrap_or(130))
        }
        .await;
        let _ = reports.send(ToDaemon::event(PoolEvent::SessionEnded {
            session_id,
            account_id,
            provider,
            cwd: folder.into(),
            exit_code: *result.as_ref().unwrap_or(&1),
            transcript_path: None,
            duration_secs: started.elapsed().as_secs(),
        }));
        drop(reports);
        to_daemon::finish(sender).await;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn words(items: &[&str]) -> Vec<String> {
        items.iter().copied().map(String::from).collect()
    }

    // [sessions.by-hand]
    #[test]
    fn a_one_time_login_is_explicit_and_cannot_mask_a_paid_selector() {
        let mut args = words(&["--here", "--subscription", "--model", "example"]);
        assert!(take_subscription(&mut args).unwrap());
        assert_eq!(args, words(&["--here", "--model", "example"]));
        let mut escaped = words(&["--", "--subscription"]);
        assert!(!take_subscription(&mut escaped).unwrap());
        assert_eq!(escaped, words(&["--", "--subscription"]));
        for line in [
            &["--subscription", "--connection=work"][..],
            &["--connection", "work", "--subscription"],
            &["--subscription", "--subscription"],
            &["--subscription=yes"],
        ] {
            assert!(take_subscription(&mut words(line)).is_err());
        }
    }

    // [sessions.by-hand]
    #[test]
    fn handing_over_an_ordinary_launch_preserves_only_client_arguments() {
        for prefix in [
            words(&["--subscription"]),
            words(&["--here", "--subscription"]),
        ] {
            let mut args = prefix;
            args.extend(words(&["--model", "example", "--", "--subscription"]));
            super::super::handed_options(&mut args);
            assert_eq!(
                &args[args.len() - 4..],
                words(&["--model", "example", "--", "--subscription"])
            );
            assert_eq!(args.iter().filter(|a| *a == "--subscription").count(), 1);
        }
    }

    // [sessions.by-hand]
    #[tokio::test]
    async fn a_saved_conversation_rejects_an_additional_payer_selector() {
        for selector in ["--subscription", "--connection=work"] {
            let mut args = words(&[selector, "--session", "saved"]);
            let error = by_hand(ProviderKind::Codex, &mut args)
                .await
                .unwrap()
                .unwrap_err();
            assert!(error.contains("already has a destination"));
        }
    }

    // [sessions.by-hand]
    #[test]
    fn implicit_paid_prompts_cancel_on_interrupt_or_an_unfinished_answer() {
        for (answer, yes) in [
            ("y\n", true),
            ("yes\n", true),
            ("Y\r\n", true),
            ("no\n", false),
            ("\n", false),
            ("", false),
            ("y", false),
            ("send\n", false),
        ] {
            assert_eq!(confirmed(answer.as_bytes()).unwrap(), yes);
        }
    }

    // [sessions.by-hand]
    #[test]
    fn a_delayed_launch_rechecks_the_original_default_even_when_the_old_id_remains_approved() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let add = |name: &str| {
            let c=serde_json::from_value(json!({"id":name,"source":"codex-api","model":"default","payer":"Team","credential_env":"EXAMPLE_API_KEY"})).unwrap();
            connections::edit(home, connections::Edit::Add(c))
                .unwrap()
                .unwrap()
        };
        let first = add("a");
        let other = add("b");
        connections::set_default(home, &first).unwrap();
        let (a, how) = resolve(
            &connections::read(home).unwrap(),
            home,
            ProviderKind::Codex,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(a.selection(), first);
        assert_eq!(how, Intent::Remembered);
        connections::set_default(home, &other).unwrap();
        assert!(!how.current(home, home, &a).unwrap());
        assert!(Intent::Explicit.current(home, home, &a).unwrap());
        connections::edit(
            home,
            connections::Edit::Bind {
                id: "a".into(),
                path: home.into(),
            },
        )
        .unwrap();
        assert!(Intent::Folder.current(home, home, &a).unwrap());
        connections::edit(home, connections::Edit::Unbind(home.into())).unwrap();
        assert!(!Intent::Folder.current(home, home, &a).unwrap());
    }

    // [sessions.by-hand]
    #[test]
    fn no_duplicate_selector_or_native_destination_override() {
        let mut args = words(&["--here", "--connection=payments", "fix the parser"]);
        assert_eq!(take_name(&mut args).unwrap().as_deref(), Some("payments"));
        assert_eq!(
            prompt(ProviderKind::Codex, &args).unwrap(),
            Some("fix the parser")
        );
        let mut escaped = words(&["--", "--connection=demo"]);
        assert_eq!(take_name(&mut escaped).unwrap(), None);
        assert_eq!(
            prompt(ProviderKind::Codex, &escaped).unwrap(),
            Some("--connection=demo")
        );
        for mut args in [
            words(&["--connection"]),
            words(&["--connection="]),
            words(&["--connection", "--here"]),
            words(&["--connection=a", "--connection", "b"]),
        ] {
            assert!(take_name(&mut args).is_err());
        }
        for args in [
            words(&["-c", "model_provider=other"]),
            words(&["--profile=personal"]),
            words(&["--settings", "{}"]),
            words(&["--model", "something-else"]),
            words(&["resume", "old"]),
            words(&["resume"]),
            words(&["fork"]),
            words(&["login"]),
            words(&["--auto"]),
        ] {
            assert!(prompt(ProviderKind::Codex, &args).is_err());
        }
    }

    // [prompt.choice]
    #[test]
    fn a_subscribed_launch_cannot_change_directory_into_a_bound_project() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        let folder = cwd.join("company");
        fs::create_dir_all(folder.join("service")).unwrap();
        let projects = [(folder.clone(), "team".to_string())].into();
        let check =
            |args: &[&str]| check_folders(&projects, &cwd, Some(ProviderKind::Codex), &words(args));
        for args in [
            &["--cd", "company"][..],
            &["--cd=company/service"],
            &["-Ccompany"],
            &["-C=company"],
            &["-C", "company"],
            &["--add-dir", "company"],
        ] {
            assert!(check(args).is_err(), "{args:?}");
        }
        let claude = |args: &[&str]| {
            check_folders(&projects, &cwd, Some(ProviderKind::Claude), &words(args))
        };
        assert!(claude(&["--add-dir", ".", "company/service"]).is_err());
        assert!(claude(&["--add-dir", ".", "--here", "company"]).is_err());
        assert!(claude(&["--add-dir", ".", "--approvals", "off", "company"]).is_err());
        assert!(claude(&["--add-dir", ".", "--here", "--", "company"]).is_ok());
        assert!(check(&["-C", "--no-primer", "company"]).is_err());
        assert!(claude(&["--add-dir", ".", "--add-dir", "company"]).is_err());
        assert!(claude(&["--add-dir", ".", "--", "company"]).is_ok());
        assert!(check(&["--add-dir", ".", "quoted prompt"]).is_ok());
        assert!(check(&["--", "--cd=company"]).is_ok());
        assert!(check(&["--cd", "."]).is_ok());
        // A checkpoint for the same folder predating the binding is no grant either.
        assert!(check_folders(&projects, &folder, None, &[]).is_err());
    }

    // [sessions.reopen]
    #[test]
    fn only_the_same_payer_folder_and_conversation_can_resume_without_a_prompt() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().canonicalize().unwrap();
        let dir = home.join(".config/vapor");
        fs::create_dir_all(&dir).unwrap();
        let write = |payer: &str| {
            let config = json!({
                "version":1,
                "connections":[{"id":"payments","source":"claude-api","model":"model",
                                "credential_env":"WORK_API_KEY","payer":payer}]
            });
            fs::write(dir.join("connections.json"), config.to_string()).unwrap();
        };
        write("Work");
        let saved = connections::list(&home).unwrap().remove(0).selection();
        let mut task: TaskRecord = serde_json::from_value(json!({
            "id":"one","title":"","prompt":"Initial instructions","provider":"claude",
            "cwd":home,"project":"project","rex_session":"","state":"launching","headline":"",
            "created_at_secs":1,"updated_at_secs":1,
            "facets":{(CONNECTION_FACET):saved,(FOLDER_FACET):trail::profile_key(&home)}
        }))
        .unwrap();
        fn plan<'a>(home: &'a Path, task: &'a TaskRecord) -> Result<Plan<'a>, String> {
            from_record(home, home.to_owned(), task)
        }
        let opening = plan(&home, &task).unwrap();
        // [sessions.live] The launch summary is local and carries no
        // conversation, credential source, or session capabilities.
        let details = connection_details(&saved, "/work");
        assert_eq!(details.session.title, "Connection · payments");
        assert!(details.session.summary.contains("Work"));
        assert_eq!(details.session.folder, "/work");
        assert_eq!(details.session.launch.as_ref().unwrap().model, "model");
        assert!(details.session.id.is_empty() && details.session.login.is_none());
        assert!(
            details.mission.is_none() && details.work.is_empty() && details.chapters.is_empty()
        );
        let words = serde_json::to_string(&details).unwrap();
        for hidden in ["WORK_API_KEY", "Initial instructions", &saved.token()] {
            assert!(!words.contains(hidden));
        }
        assert_eq!(opening.prompt, Some("Initial instructions"));
        assert_eq!(opening.resume, None);
        let space = opening.space;
        let mut damaged = task.clone();
        damaged.account_id = Some(AccountId(saved.token()));
        assert!(plan(&home, &damaged).is_err());
        damaged.account_id = None;
        damaged.session_id = Some(SessionId("interrupted".into()));
        assert!(plan(&home, &damaged).is_err());
        task.facets.insert(SPACE_FACET.into(), json!(space));
        // A wrapper died during launch. It must never silently replay the prompt.
        assert!(plan(&home, &task).is_err());
        let native = json!({"id":space, "provider":"claude", "account_id":saved.token()});
        task.facets
            .insert(NATIVE_SESSION_FACET.into(), native.clone());
        task.facets.insert(RESUME_FACET.into(), native);
        let reopening = plan(&home, &task).unwrap();
        assert_eq!(reopening.prompt, None);
        assert_eq!(reopening.resume, Some(space.as_str()));
        assert_eq!(reopening.space, space);
        assert!(from_record(&home, dir.clone(), &task).is_err());
        write("Personal");
        assert!(plan(&home, &task).is_err());
        write("Work");
        for (name, value) in [
            (
                NATIVE_SESSION_FACET,
                json!({"id":space,"account_id":"personal","provider":"claude"}),
            ),
            (
                RESUME_FACET,
                json!({"id":trail::random_conversation_id(),"account_id":saved.token()}),
            ),
            (CONNECTION_FACET, json!(null)),
            (SPACE_FACET, json!("../other")),
            (FOLDER_FACET, json!("changed")),
        ] {
            let mut changed = task.clone();
            changed.facets.insert(name.into(), value);
            assert!(plan(&home, &changed).is_err());
        }
        fs::remove_file(dir.join("connections.json")).unwrap();
        assert!(plan(&home, &task).is_err());
    }
}
