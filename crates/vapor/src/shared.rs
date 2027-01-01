// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What several commands share: tokens for this machine's daemon, safe printing,
//! and the `vapor sessions` list.

use crate::client::{DEFAULT_DAEMON_URL, RequestFailure, VaporClient, session_access::PENDING};
use serde_json::Value;
use std::{path::Path, time::Duration};
use tokio::time::{Instant, timeout_at};
use vapor_proto::{AccountReadiness, AccountRecord, TaskRecord, TaskState};

pub(crate) const HANDOFF_DEADLINE: Duration = Duration::from_secs(600);

/// A recovery notice can name the local file without exposing a prompt.
pub(crate) fn handoff_label(path: &Path) -> String {
    let home = std::env::var_os("HOME");
    let short = home
        .and_then(|home| path.strip_prefix(home).ok())
        .map(|relative| Path::new("~").join(relative));
    label(&short.as_deref().unwrap_or(path).to_string_lossy())
}

/// A request id the daemon has not seen: 16 random bytes in hex.
pub(crate) fn request_id() -> String {
    use std::io::Read;
    let mut bytes = [0u8; 16];
    let random = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes));
    if random.is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        bytes.copy_from_slice(&(nanos ^ u128::from(std::process::id())).to_le_bytes());
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The token for a write to this machine's daemon.
/// Inside a session, the token is the session's own (`VAPOR_SESSION_TOKEN` or
/// `VAPOR_SESSION_CREDENTIAL`), and the local token is never read or sent.
/// Otherwise it is `VAPOR_AUTH_TOKEN` when set (the daemon's `--auth-token`),
/// else the local token the daemon writes beside its database at each start.
pub(crate) fn write_token(
    session: Option<String>,
    auth: Option<String>,
    home: Option<&Path>,
) -> Result<String, String> {
    if let Some(token) = session {
        return Ok(token);
    }
    if let Some(token) = auth.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()) {
        return Ok(token);
    }
    let home = home.ok_or("Set HOME so the CLI can find the daemon's local token.")?;
    let path = crate::client::local_token_path(home);
    crate::client::read_token(&path)
        .ok_or_else(|| {
            format!(
                "Could not read the daemon's local token at {}. Start the daemon with `vapor daemon start`.",
                path.display()
            )
        })
}

/// How long a command waits for its session to get a new token.
const REJOIN: Duration = Duration::from_secs(3);
/// In a session. The daemon's own words for this are for the person.
const NO_ACCESS: &str =
    "Vapor restarted, and this session has no access yet. Run the command again in a few seconds.";

/// Sends a request to this machine's daemon, and returns the status and the body. A change needs
/// the newest [`token`].
pub(crate) async fn send(
    client: &VaporClient,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    wait: Duration,
) -> Result<(u16, Vec<u8>), String> {
    if method == "GET" {
        let token = client.bearer_token();
        return client.v2_send(method, path, body, token, wait).await;
    }
    send_authenticated(client, method, path, body, wait).await
}

/// Sends an authenticated request (including `GET` routes that require a caller principal)
/// using the session credential inside a wrapped session or the local daemon token outside one.
pub(crate) async fn send_authenticated(
    client: &VaporClient,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    wait: Duration,
) -> Result<(u16, Vec<u8>), String> {
    try_authenticated(client, method, path, body, wait)
        .await
        .map_err(RequestFailure::service_message)
}

pub(crate) async fn try_authenticated(
    client: &VaporClient,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    wait: Duration,
) -> Result<(u16, Vec<u8>), RequestFailure> {
    let newest = || token(client);
    let dispatch = |tok: String| async move {
        let tok = Some(tok.as_str());
        client.try_send(method, path, body, tok, wait).await
    };
    if crate::client::has_session_credential_env() {
        return send_with_newest(newest, dispatch).await;
    }
    let first = newest().await?;
    let (status, reply) = dispatch(first.clone()).await?;
    if status == 401
        && let Ok(refreshed) = newest().await
        && refreshed != first
    {
        return dispatch(refreshed).await;
    }
    Ok((status, reply))
}

/// A daemon that restarted refuses the tokens it gave out before, and a session's wrapper needs
/// about a second to get another one. Meanwhile it has none to give. The refused request did
/// nothing, so it is sent again.
async fn send_with_newest<T, S, E>(
    newest: impl Fn() -> T,
    send: impl Fn(String) -> S,
) -> Result<(u16, Vec<u8>), E>
where
    T: Future<Output = Result<String, String>>,
    S: Future<Output = Result<(u16, Vec<u8>), E>>,
    E: From<String>,
{
    let until = Instant::now() + REJOIN;
    let mut refused: Option<String> = None;
    loop {
        let other = async {
            loop {
                match newest().await {
                    Ok(token) if refused.as_ref() != Some(&token) => return Ok(token),
                    Err(why) if why != PENDING => return Err(why),
                    _ => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
        };
        let late = if refused.is_some() {
            NO_ACCESS
        } else {
            PENDING
        };
        let token = timeout_at(until, other)
            .await
            .map_err(|_| late.to_owned())??;
        let (status, reply) = send(token.clone()).await?;
        if status != 401 {
            return Ok((status, reply));
        }
        refused = Some(token);
    }
}

/// A daemon restart forgets the token a running session started with, and a
/// child's environment can't change, so ask the wrapper for its newest one first.
pub(crate) async fn token(client: &VaporClient) -> Result<String, String> {
    use crate::client::session_access::{LINK_ENV, for_delivery};
    if let Some(endpoint) = client.endpoint()
        && std::env::var_os(LINK_ENV).is_some()
    {
        return for_delivery(endpoint).await.map(|token| token.to_string());
    }
    let home = vapor_os::paths::local_client_home();
    let session = crate::client::session_token_from_env_strict()?;
    write_token(
        session,
        std::env::var("VAPOR_AUTH_TOKEN").ok(),
        home.as_deref(),
    )
}

/// What `vapor trigger` prints for the daemon's answer: the body on success, the
/// refusal's reason otherwise, both through [`terminal_safe`].
pub(crate) fn answer(status: u16, reply: &[u8]) -> Result<String, String> {
    if (200..300).contains(&status) {
        return Ok(terminal_safe(&String::from_utf8_lossy(reply)));
    }
    let value = serde_json::from_slice::<Value>(reply).unwrap_or(Value::Null);
    let message = value["error"]
        .as_str()
        .map_or_else(|| format!("status {status}"), terminal_safe);
    Err(format!("The daemon refused the request: {message}."))
}

/// Text the daemon sent, made safe to print: newlines and tabs stay, and every
/// other C0 and C1 control character, ESC and DEL included, is dropped. Firings
/// carry a command's output, and nothing a daemon or a command sends may drive the
/// terminal.
pub(crate) fn terminal_safe(text: &str) -> String {
    text.chars()
        .filter(|&c| c == '\n' || c == '\t' || !(c.is_control()))
        .collect()
}

pub(crate) async fn person_view_request(path: &str, body: &Value) -> Result<Vec<u8>, String> {
    let bytes = serde_json::to_vec(body).map_err(|_| "Invalid view request")?;
    person_view_bytes(path, &bytes).await
}

pub(crate) async fn person_view_bytes(path: &str, bytes: &[u8]) -> Result<Vec<u8>, String> {
    let home = crate::client::local_person_home("View management")?;
    let client = VaporClient::new(DEFAULT_DAEMON_URL, None)?;
    let answer = client
        .actor_response(
            "POST",
            path,
            Some(bytes),
            None,
            None,
            Box::new(|| write_token(None, None, Some(&home))),
        )
        .await;
    answer.map_err(|_| "The host could not complete the view request.".into())
}

/// [usage.actions] A cached meter can outlast a change in the shared sign-in.
pub(crate) fn login_blocker(account: &AccountRecord) -> Option<&'static str> {
    use vapor_proto::ExclusiveSlotState;
    if account.readiness == AccountReadiness::SignedOut {
        return Some("signed_out");
    }
    if vapor_core::ranking::operator_hold(&account.readiness) {
        return Some("paused");
    }
    let login = vapor_proto::home::AntigravityLogin::from_record(account)?;
    match login.slot {
        None if account.agy_profile().is_none() => Some("signed_out"),
        Some(ExclusiveSlotState::Parked) => Some("standby"),
        Some(ExclusiveSlotState::Switching) => Some("switching"),
        _ => None,
    }
}

/// What the tightest limit of a login leaves, or why no session can use it.
pub(crate) fn account_room(account: &AccountRecord, now: u64) -> String {
    use vapor_core::ranking::left_at;
    if let Some(why) = login_blocker(account) {
        return why.replace('_', " ");
    }
    match &account.readiness {
        AccountReadiness::Ready => left_at(account, now).map_or_else(
            || "usage unknown".into(),
            |left| format!("{}% left", left / 100),
        ),
        _ => "empty".into(),
    }
}

/// One line of text with control and direction characters blanked. What another program chose,
/// such as the name of a folder, is printed through this, so that it stays text in its own row.
pub(crate) fn label(text: &str) -> String {
    let unsafe_char = |c: char| {
        c.is_control()
            || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{206f}')
    };
    text.chars()
        .map(|c| if unsafe_char(c) { ' ' } else { c })
        .collect()
}

/// Column names of `vapor sessions`.
pub(crate) fn session_table_header() -> String {
    format!(
        "{:<20} {:<10} {:<14} {:<10} {:<24} HEADLINE",
        "ID", "STATE", "PROJECT", "PROVIDER", "TITLE"
    )
}

/// One session in the table of `vapor sessions`.
pub(crate) fn session_row(task: &TaskRecord) -> String {
    label(&format!(
        "{:<20} {:<10} {:<14} {:<10} {:<24} {}",
        task.id,
        format_task_state(task.state),
        task.project,
        task.provider.as_str(),
        task.title,
        vapor_home::markdown::plain(vapor_proto::home::session_message(&task.headline))
    ))
}

fn format_task_state(state: TaskState) -> &'static str {
    match state {
        TaskState::Launching => "launching",
        TaskState::Working => "working",
        TaskState::Waiting => "waiting",
        TaskState::Idle => "idle",
        TaskState::Exited => "exited",
        TaskState::Failed => "failed",
    }
}

/// `vapor sessions`.
pub(crate) async fn print_sessions(client: &VaporClient) -> Result<i32, String> {
    let tasks = client.list_tasks().await?;
    if tasks.is_empty() {
        println!("No sessions yet. Run `vapor dispatch <prompt...>` to start one.");
        return Ok(0);
    }
    println!("{}", session_table_header());
    for task in &tasks {
        println!("{}", session_row(task));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::session_access::MISSING;
    use std::cell::RefCell;
    use vapor_core::ranking::{METER_LIMIT, hold_readiness};

    #[test]
    fn a_login_says_what_its_tightest_limit_leaves_or_why_it_cannot_be_used() {
        let login = |readiness: AccountReadiness, usage: Value| -> AccountRecord {
            serde_json::from_value(serde_json::json!({
                "id": "codex:work", "provider": "codex", "label": "Work", "readiness": readiness,
                "usage": usage, "active_sessions": 0, "active_frontier_sessions": 0,
                "supports_images": true
            }))
            .unwrap()
        };
        let usage = serde_json::json!({
            "observed_at_secs": 10, "groups": [], "earned_reset_available": false,
            "five_hour": {"used": 2_500, "resets_at_secs": 20, "window_secs": 18_000},
            "weekly": {"used": 1_000, "resets_at_secs": 90, "window_secs": 604_800}
        });
        let ready = login(AccountReadiness::Ready, usage.clone());
        assert_eq!(account_room(&ready, 10), "75% left");
        assert_eq!(account_room(&ready, 30), "90% left");
        // [usage.actions] A cached meter cannot make a standby login ready.
        let mut agy = ready.clone();
        agy.provider = vapor_proto::ProviderKind::Antigravity;
        for (state, shown) in [
            ("parked", "standby"),
            ("switching", "switching"),
            ("active", "75% left"),
        ] {
            agy.facets.insert(
                vapor_proto::EXCLUSIVE_SLOT_FACET.into(),
                serde_json::json!({"state": state}),
            );
            assert_eq!(account_room(&agy, 10), shown);
        }
        let unread = login(AccountReadiness::Ready, Value::Null);
        assert_eq!(account_room(&unread, 10), "usage unknown");
        let full = AccountReadiness::Limited {
            resets_at_secs: Some(90),
            reason: METER_LIMIT.into(),
        };
        for (readiness, words) in [
            (AccountReadiness::SignedOut, "signed out"),
            (hold_readiness("travel".into(), None), "paused"),
            (hold_readiness("travel".into(), Some(90)), "paused"),
            (full, "empty"),
        ] {
            assert_eq!(account_room(&login(readiness, usage.clone()), 10), words);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_command_in_a_session_waits_until_a_restarted_daemon_knows_the_session() {
        let began = Instant::now();
        let newest = || async move {
            let new = began.elapsed() > Duration::from_secs(1);
            Ok(if new { "new" } else { "old" }.to_owned())
        };
        let sent = RefCell::new(Vec::new());
        let send = |token: String| {
            let status = if token == "new" { 200 } else { 401 };
            sent.borrow_mut().push(token);
            async move { Ok::<_, String>((status, Vec::new())) }
        };
        let done = send_with_newest(newest, send).await;
        assert_eq!(done, Ok((200, Vec::new())));
        assert_eq!(*sent.borrow(), ["old", "new"]);

        // The wrapper's old token was refused a moment before, so it has none to give.
        let began = Instant::now();
        let late = || async move {
            let waits = began.elapsed() < Duration::from_secs(1);
            (!waits).then(|| "new".to_owned()).ok_or(PENDING.to_owned())
        };
        sent.borrow_mut().clear();
        let done = send_with_newest(late, send).await;
        assert_eq!(done, Ok((200, Vec::new())));
        assert_eq!(*sent.borrow(), ["new"]);

        // A session that gets no token says so, and one that can't get any does so at once.
        for (why, wait) in [(PENDING, REJOIN), (MISSING, Duration::ZERO)] {
            let began = Instant::now();
            let words = send_with_newest(|| async move { Err(why.to_owned()) }, send).await;
            assert_eq!((words, began.elapsed()), (Err(why.to_owned()), wait));
        }

        // The daemon's own words are for the person.
        let never = || async { Ok("old".to_owned()) };
        let refuses = |_| async { Ok::<_, String>((401, b"send the local token".to_vec())) };
        let words = send_with_newest(never, refuses).await;
        assert_eq!(words, Err(NO_ACCESS.to_owned()));
    }

    #[tokio::test]
    async fn after_a_daemon_restart_a_session_writes_with_its_wrappers_new_token() {
        use crate::client::session_access::{LINK_DIR_ENV, LINK_ENV, Prepared, apply_link_folder};
        const CHILD: &str = "VAPOR_TEST_RESTARTED_SESSION";
        const TEST: &str =
            "shared::tests::after_a_daemon_restart_a_session_writes_with_its_wrappers_new_token";
        let fixture = |c: &str| format!("vapor-session-{}.{}", "1".repeat(16), c.repeat(64));
        let url = "http://127.0.0.1:7845";
        let client = VaporClient::new(url, None).unwrap();
        if std::env::var_os(CHILD).is_some() {
            assert_eq!(token(&client).await.unwrap(), fixture("b"));
            return;
        }
        let endpoint = client.endpoint().unwrap();
        let Some((link, marker)) = Prepared::prepare("session", endpoint) else {
            return;
        };
        let new = fixture("b");
        let _link = link
            .serve(
                std::process::id(),
                std::sync::Arc::new(move || Some(new.clone())),
            )
            .unwrap();
        // [usage.actions] The wrapper keeps the session link in its own home
        // when Antigravity starts with a private home.
        let root = tempfile::tempdir().unwrap();
        let private = root
            .path()
            .join(".config/vapor/profiles/agy")
            .join("a".repeat(32));
        std::fs::create_dir_all(&private).unwrap();
        for private_home in [false, true] {
            let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", TEST, "--nocapture"])
                .env(CHILD, "1")
                .env(LINK_ENV, marker.as_str())
                .env(crate::swap::SESSION_ID_ENV, "session")
                .env("VAPOR_SESSION_TOKEN", fixture("a"))
                .env_remove("VAPOR_SESSION_CREDENTIAL")
                .env_remove(LINK_DIR_ENV);
            if private_home {
                child.env("HOME", &private).env_remove("XDG_STATE_HOME");
                let mut launch = portable_pty::CommandBuilder::new("agy");
                apply_link_folder(&mut launch, true);
                if let Some(folder) = launch.get_env(LINK_DIR_ENV) {
                    child.env(LINK_DIR_ENV, folder);
                }
            }
            assert!(child.status().await.unwrap().success());
        }
    }

    #[test]
    fn a_session_is_one_row_of_plain_words() {
        let mut task: TaskRecord = serde_json::from_value(serde_json::json!({
            "id":"a","title":"Repair\nbot\u{1b}[31m\u{202e}","state":"working","provider":"codex","project":"Terminal",
            "prompt":"PRIVATE","cwd":"/private","rex_session":"demo","headline":"Review","created_at_secs":12,"updated_at_secs":20
        })).unwrap();
        let row = session_row(&task);
        assert!(row.starts_with("a ") && row.contains("working") && row.contains("Repair bot"));
        assert!(
            !row.contains(['\n', '\u{1b}', '\u{202e}']) && !row.to_lowercase().contains("private")
        );
        assert!(row.ends_with("Review"));
        task.headline = "**Merged** [the fix](https://github.com/demo/app/pull/12).".into();
        assert!(session_row(&task).ends_with("Merged the fix #12."));
        // [queue.unsure] An older daemon can keep a dialog's placeholder after work resumes.
        task.headline = "Waiting for your answer".into();
        assert!(!session_row(&task).contains("your answer"));
    }

    #[test]
    fn a_session_never_writes_with_the_persons_token() {
        let home = std::env::temp_dir().join(format!("vapor-trigger-home-{}", std::process::id()));
        std::fs::create_dir_all(home.join(".local/share/vapor")).unwrap();
        std::fs::write(
            home.join(".local/share/vapor/local-token"),
            "local-secret\n",
        )
        .unwrap();
        assert_eq!(
            write_token(None, None, Some(&home)).unwrap(),
            "local-secret"
        );
        assert_eq!(
            write_token(None, Some("chosen".into()), Some(&home)).unwrap(),
            "chosen"
        );
        // Inside a session the session token goes, never the local one, even with no
        // home folder to read it from.
        assert_eq!(
            write_token(Some("session".into()), Some("chosen".into()), Some(&home)).unwrap(),
            "session"
        );
        assert_eq!(
            write_token(Some("session".into()), None, None).unwrap(),
            "session"
        );
        let _ = std::fs::remove_dir_all(home);
    }
}
