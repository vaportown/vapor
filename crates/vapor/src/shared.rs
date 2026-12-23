// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What several commands share: tokens for this machine's daemon, safe printing,
//! and the `vapor sessions` list.

use crate::client::{DEFAULT_DAEMON_URL, VaporClient};
use serde_json::Value;
use std::{fmt::Write, path::Path, time::Duration};
use tokio::time::{Instant, timeout_at};
use vapor_proto::{
    AccountRecord, TaskRecord, TaskState,
    missions::{MissionList, MissionStatus, local::KeptPage},
};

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

/// The token for a write to this machine's daemon. Writes go only to a daemon on this machine: the
/// person's local token never leaves it, and a cloud token is never sent to it.
/// Inside a session, the token is the session's own (`VAPOR_SESSION_TOKEN` or
/// `VAPOR_SESSION_CREDENTIAL`), and the local token is never read or sent.
/// Otherwise it is `VAPOR_AUTH_TOKEN` when set (the daemon's `--auth-token`),
/// else the local token the daemon writes beside its database at each start.
pub(crate) fn write_token(
    local: bool,
    session: Option<String>,
    auth: Option<String>,
    home: Option<&Path>,
) -> Result<String, String> {
    if !local {
        return Err("This command works only on the host that it changes, and the local token never leaves that host. Unset VAPOR_DAEMON_URL, or run this command on that host.".into());
    }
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
    let newest = || token(client);
    let send = |token: String| async move {
        let token = Some(token.as_str());
        client.v2_send(method, path, body, token, wait).await
    };
    if crate::client::has_session_credential_env() {
        send_with_newest(newest, send).await
    } else {
        send(newest().await?).await
    }
}

/// A daemon that restarted refuses the tokens it gave out before, and a session's wrapper needs
/// about a second to get another one. The refused request did nothing, so it is sent again.
async fn send_with_newest<T, S>(
    newest: impl Fn() -> T,
    send: impl Fn(String) -> S,
) -> Result<(u16, Vec<u8>), String>
where
    T: Future<Output = Result<String, String>>,
    S: Future<Output = Result<(u16, Vec<u8>), String>>,
{
    let until = Instant::now() + REJOIN;
    let mut token = newest().await?;
    loop {
        let (status, reply) = send(token.clone()).await?;
        if status != 401 {
            return Ok((status, reply));
        }
        let other = async {
            loop {
                tokio::time::sleep(Duration::from_millis(100)).await;
                if let Ok(other) = newest().await
                    && other != token
                {
                    return other;
                }
            }
        };
        token = timeout_at(until, other).await.map_err(|_| NO_ACCESS)?;
    }
}

/// A daemon restart forgets the token a running session started with, and a
/// child's environment can't change, so ask the wrapper for its newest one first.
pub(crate) async fn token(client: &VaporClient) -> Result<String, String> {
    use crate::client::session_access::{LINK_ENV, for_delivery};
    let endpoint = client.endpoint().filter(|e| e.is_local());
    if let Some(endpoint) = endpoint
        && std::env::var_os(LINK_ENV).is_some()
    {
        return for_delivery(endpoint).await.map(|token| token.to_string());
    }
    let local = endpoint.is_some();
    let home = vapor_os::paths::local_client_home();
    let session = crate::client::session_token_from_env_strict()?;
    write_token(
        local,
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
            Box::new(|| write_token(true, None, None, Some(&home))),
        )
        .await;
    answer.map_err(|_| "The host could not complete the view request.".into())
}

pub(crate) enum LaunchFailure {
    Rejected(String),
    Unconfirmed(String),
}

impl LaunchFailure {
    pub(crate) fn http(status: u16, body: &[u8]) -> Self {
        let detail = String::from_utf8_lossy(body);
        let detail = detail.trim();
        if (400..500).contains(&status) && status != 408 {
            let mut reason = format!("Send rejected (HTTP {status})");
            if !detail.is_empty() {
                reason.push_str(". ");
                reason.push_str(detail);
            }
            return Self::Rejected(reason);
        }
        let mut reason = format!("vapord /v1/dispatch returned HTTP {status}");
        if !detail.is_empty() {
            reason.push_str(": ");
            reason.push_str(detail);
        }
        Self::Unconfirmed(reason)
    }

    pub(crate) fn message(self) -> String {
        match self {
            Self::Rejected(reason) | Self::Unconfirmed(reason) => reason,
        }
    }
}

/// A wall-clock estimate at the last observation, scoped to a single measured meter.
pub(crate) fn account_runway(account: &AccountRecord) -> String {
    let Some(row) = account.facets.get("vapor-trail-runway") else {
        return "runway unknown".into();
    };
    let bucket = match row["bucket"].as_str() {
        Some("primary") => "primary meter",
        Some("weekly") => "weekly meter",
        _ => return "runway unknown".into(),
    };
    if row["reset_first"] == true {
        return format!("{bucket} resets before projected exhaustion");
    }
    match (row["hours"][0].as_f64(), row["hours"][1].as_f64()) {
        (Some(low), Some(high)) => format!("{bucket} · {low:.1}–{high:.1}h at recent pace"),
        _ => "runway unknown".into(),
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
        task.headline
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

fn mission_status(m: &vapor_proto::missions::Mission) -> &'static str {
    match m.status {
        MissionStatus::Ended if m.active_run_id.is_some() => "ended, pass open",
        MissionStatus::Ended => "ended",
        MissionStatus::Paused if m.active_run_id.is_some() => "paused, pass open",
        MissionStatus::Paused => "paused",
        MissionStatus::Active if m.active_run_id.is_some() => "pass reserved",
        MissionStatus::Active
            if m.pending_wake && m.balance_microfuel < m.brief.estimate_microfuel =>
        {
            "waiting for fuel"
        }
        MissionStatus::Active if m.pending_wake => "wake pending",
        MissionStatus::Active => "waiting",
    }
}

fn table(tasks: &[TaskRecord], scheduled: Option<&MissionList>, kept: Option<&KeptPage>) -> String {
    let kept_rows = kept.iter().flat_map(|p| {
        p.missions.iter().map(|m| {
            (
                "kept",
                m.id.as_str(),
                m.status.as_str(),
                m.project.as_deref().unwrap_or(""),
                m.title.as_str(),
                p.host_id.as_str(),
            )
        })
    });
    let scheduled_rows = scheduled.iter().flat_map(|p| {
        p.missions.iter().map(|m| {
            (
                "mission",
                m.id.as_str(),
                mission_status(m),
                m.brief.project.as_str(),
                m.brief.title.as_str(),
                m.host.as_str(),
            )
        })
    });
    let mut result = String::new();
    for (kind, id, status, project, title, host) in kept_rows.chain(scheduled_rows) {
        writeln!(
            result,
            "{:<20} {:<10} {:<14} {:<10} {:<24} Host {}",
            format!("{kind}/{}", label(id)),
            label(status),
            label(project),
            "-",
            label(title),
            label(host)
        )
        .unwrap();
    }
    for task in tasks {
        writeln!(result, "{}", session_row(task)).unwrap();
    }
    if result.is_empty() {
        return "No sessions yet. Run `vapor dispatch <prompt...>` to start one.\n".into();
    }
    if let Some(next) = scheduled.and_then(|p| p.next_cursor.as_ref())
        && next.starts_with(|c: char| c.is_ascii_alphanumeric())
        && next
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        writeln!(
            result,
            "Run `vapor mission list --after {next}` for more Missions."
        )
        .unwrap();
    }
    if let Some(next) = kept.and_then(|p| p.next.as_ref()) {
        writeln!(
            result,
            "Run `vapor mission kept --after {next}` for more kept Missions."
        )
        .unwrap();
    }
    format!("{}\n{result}", session_table_header())
}

/// The kept Missions on this host, read only as the local person.
async fn kept_page() -> Option<KeptPage> {
    const MAX_BYTES: usize = 256 * 1024;
    if std::env::var_os("VAPOR_HOST_ID").is_some()
        || std::env::var_os(crate::swap::SESSION_LINES_ENV).is_some()
    {
        return None;
    }
    let home = crate::client::local_history_home("Kept Missions").ok()?;
    let host = vapor_providers::host_identity::load_host_id(&home)?.0;
    let client = VaporClient::new(DEFAULT_DAEMON_URL, None).ok()?;
    if !client.endpoint().is_some_and(|ep| ep.is_local()) {
        return None;
    }
    let (status, meta) = client
        .v2_get("/v2/meta", Duration::from_secs(3))
        .await
        .ok()?;
    let meta: vapor_events::Meta = serde_json::from_slice(&meta).ok()?;
    if status != 200
        || meta.host != host
        || !meta.has_feature(vapor_proto::missions::local::FEATURE)
    {
        return None;
    }
    let token = crate::client::read_token(&crate::client::local_token_path(&home))?;
    let path = format!(
        "/v2/missions/kept?host_id={}",
        crate::client::encode_path_segment(&host)
    );
    let (status, bytes) = client
        .v2_send("GET", &path, None, Some(&token), Duration::from_secs(6))
        .await
        .ok()?;
    if status != 200 || bytes.len() > MAX_BYTES {
        return None;
    }
    let page: KeptPage = serde_json::from_slice(&bytes).ok()?;
    (page.host_id == host).then_some(page)
}

/// `vapor sessions`. Only the local person also sees Missions.
pub(crate) async fn print_sessions(client: &VaporClient, personal: bool) -> Result<i32, String> {
    const WAIT: Duration = Duration::from_secs(3);
    const ROWS: usize = 24;
    let tasks = client.list_tasks().await?;
    let (mut scheduled, mut kept) = (None, None);
    if personal && client.endpoint().is_some_and(|ep| ep.is_local()) {
        let (s, k) = tokio::join!(
            tokio::time::timeout(WAIT, client.mission_page(None, None, ROWS)),
            tokio::time::timeout(WAIT, kept_page())
        );
        scheduled = s.ok().and_then(Result::ok);
        kept = k.ok().flatten();
    }
    print!("{}", table(&tasks, scheduled.as_ref(), kept.as_ref()));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use vapor_proto::missions::local::KeptMission;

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
            async move { Ok((status, Vec::new())) }
        };
        let done = send_with_newest(newest, send).await;
        assert_eq!(done, Ok((200, Vec::new())));
        assert_eq!(*sent.borrow(), ["old", "new"]);

        // The daemon's own words are for the person.
        let never = || async { Ok("old".to_owned()) };
        let refuses = |_| async { Ok((401, b"send the local token".to_vec())) };
        let words = send_with_newest(never, refuses).await;
        assert_eq!(words, Err(NO_ACCESS.to_owned()));
    }

    #[tokio::test]
    async fn after_a_daemon_restart_a_session_writes_with_its_wrappers_new_token() {
        use crate::client::session_access::{LINK_ENV, Prepared};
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
        let status = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture"])
            .env(CHILD, "1")
            .env(LINK_ENV, marker.as_str())
            .env(crate::swap::SESSION_ID_ENV, "session")
            .env("VAPOR_SESSION_TOKEN", fixture("a"))
            .env_remove("VAPOR_SESSION_CREDENTIAL")
            .status()
            .await
            .unwrap();
        assert!(status.success());
    }

    fn missions() -> (MissionList, KeptPage) {
        let row = serde_json::from_value(serde_json::json!({
            "id":"a","host":"studio","revision":1,"status":"paused",
            "brief":{"title":"Check installers","instructions":"PRIVATE","project":"Releases","cwd":"/private",
                "work_class":"taste","daily_microfuel":20000000,"capacity_microfuel":60000000,
                "estimate_microfuel":10000000,"wake":{"kind":"manual"}},
            "balance_microfuel":20000000,"goals":[],"pending_wake":false
        })).unwrap();
        (
            MissionList {
                host: "studio".into(),
                missions: vec![row],
                next_cursor: Some("a".into()),
            },
            KeptPage {
                host_id: "studio".into(),
                next: None,
                missions: vec![KeptMission {
                    id: "m_00000000000000000000000001".into(),
                    title: "Release\nnotes\u{1b}\u{202e}".into(),
                    project: Some("Guides".into()),
                    status: "active".into(),
                    revision: 1,
                    can_prompt: true,
                    subject: None,
                }],
            },
        )
    }

    #[test]
    fn one_table_distinguishes_kept_scheduled_and_live_rows_and_scrubs_control_text() {
        let t: TaskRecord = serde_json::from_value(serde_json::json!({
            "id":"a","title":"Repair bot","state":"working","provider":"codex","project":"Terminal",
            "prompt":"PRIVATE","cwd":"/private","rex_session":"demo","headline":"Review","created_at_secs":12,"updated_at_secs":20
        })).unwrap();
        let (scheduled, kept) = missions();
        let table_text = table(std::slice::from_ref(&t), Some(&scheduled), Some(&kept));
        let lines = table_text.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 5, "{table_text}");
        assert!(lines[1].starts_with("kept/m_") && lines[1].contains("Release notes"));
        assert!(
            lines[1..=2]
                .iter()
                .all(|line| line.ends_with("Host studio"))
        );
        assert!(
            lines[2].starts_with("mission/a ")
                && lines[2].contains("paused")
                && lines[2].contains("Check installers")
        );
        assert!(
            lines[3].starts_with("a ")
                && lines[3].contains("working")
                && lines[3].contains("Repair bot")
        );
        assert!(lines[4].contains("vapor mission list --after a"));
        assert!(
            !table_text.contains(['\u{1b}', '\u{202e}'])
                && !table_text.contains("PRIVATE")
                && !table_text.contains("/private")
        );
        let fallback = table(&[t], None, None);
        assert_eq!(fallback.lines().count(), 2);
        assert!(fallback.contains("Repair bot"));
        assert!(table(&[], Some(&scheduled), None).contains("Check installers"));
    }

    #[test]
    fn the_local_token_goes_only_to_this_machine() {
        let home = std::env::temp_dir().join(format!("vapor-trigger-home-{}", std::process::id()));
        std::fs::create_dir_all(home.join(".local/share/vapor")).unwrap();
        std::fs::write(
            home.join(".local/share/vapor/local-token"),
            "local-secret\n",
        )
        .unwrap();
        let refused = write_token(false, None, None, Some(&home)).unwrap_err();
        assert!(refused.contains("never leaves"), "{refused}");
        assert!(write_token(false, None, Some("chosen".into()), Some(&home)).is_err());
        assert!(write_token(false, Some("session".into()), None, Some(&home)).is_err());
        assert_eq!(
            write_token(true, None, None, Some(&home)).unwrap(),
            "local-secret"
        );
        assert_eq!(
            write_token(true, None, Some("chosen".into()), Some(&home)).unwrap(),
            "chosen"
        );
        // Inside a session the session token goes, never the local one, even with no
        // home folder to read it from.
        assert_eq!(
            write_token(
                true,
                Some("session".into()),
                Some("chosen".into()),
                Some(&home)
            )
            .unwrap(),
            "session"
        );
        assert_eq!(
            write_token(true, Some("session".into()), None, None).unwrap(),
            "session"
        );
        let _ = std::fs::remove_dir_all(home);
    }
}
