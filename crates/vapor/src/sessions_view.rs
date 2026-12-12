// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Review a local Sessions view and open its read-only profile.
use crate::client::{DEFAULT_DAEMON_URL, DaemonEndpoint, VaporClient};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::path::Path;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use vapor_proto::session_views::*;
use vapor_tui::sessions_view::{SessionsNavigation, SessionsTable};

const HELP: &str = "Open a reviewed Sessions view.

  vapor sessions view create PROFILE --stdin
  vapor sessions view prepare PROFILE --stdin
  vapor sessions view admit PROFILE --stdin
  vapor sessions view forget PROFILE --stdin
  vapor sessions view revoke PROFILE
  vapor sessions view open PROFILE [--layout DOCUMENT]
  vapor sessions view read PROFILE

Create takes a JSON object with host_id, project, and instance_id. It writes a private profile.
Prepare takes session_id, mode (live or saved), and optional name and project_label.
Review the returned row, then pass its receipt to admit. Forget takes row_id.
Open shows the view in the terminal. An optional Vapor UI v1 document chooses the visible columns.
Read prints the current authorized page as JSON.";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProfileFile<T = SessionViewProfile> {
    pub endpoint: String,
    pub reader: T,
}

fn valid_reader(reader: &SessionViewProfile) -> bool {
    reader.version == 1
        && reader_credential(&reader.credential)
        && SessionViewRequest {
            query: SessionViewQuery::SessionsList,
            host_id: reader.host_id.clone(),
            grant_id: reader.grant_id.clone(),
            offset: 0,
            cursor: None,
            locate: None,
        }
        .valid()
}

fn input() -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    std::io::stdin()
        .lock()
        .take(8193)
        .read_to_end(&mut body)
        .map_err(|_| "Cannot read the Sessions request")?;
    if body.len() > 8192 {
        return Err("Sessions request exceeds 8192 bytes".into());
    }
    Ok(body)
}

fn read_regular(path: &Path) -> Result<std::fs::File, String> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path.file_name().ok_or("Choose one regular file")?;
    vapor_os::private_file::open_regular_below(parent, Path::new(name))
        .map_err(|_| "Cannot open the selected file".into())
}

pub(super) fn protected_bytes(
    path: &Path,
) -> Result<vapor_os::secrets::Zeroizing<Vec<u8>>, String> {
    let file = read_regular(path)?;
    if !vapor_os::private_file::owned_private_regular(&file).unwrap_or(false) {
        return Err("The Sessions profile must be a private file owned by this user".into());
    }
    let mut bytes = vapor_os::secrets::Zeroizing::new(Vec::new());
    file.take(8193)
        .read_to_end(&mut bytes)
        .map_err(|_| "Cannot read the Sessions profile")?;
    if bytes.len() > 8192 {
        return Err("Invalid Sessions profile".into());
    }
    Ok(bytes)
}

pub(super) fn read_protected<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    serde_json::from_slice(&protected_bytes(path)?).map_err(|_| "Invalid view profile".into())
}

pub(super) fn read_profile(path: &Path) -> Result<ProfileFile, String> {
    let value: ProfileFile = read_protected(path)?;
    let endpoint =
        DaemonEndpoint::parse(&value.endpoint).map_err(|_| "Invalid Sessions endpoint")?;
    if !endpoint.is_local() || !valid_reader(&value.reader) {
        return Err("Invalid local Sessions profile".into());
    }
    Ok(value)
}

async fn person(op: &str, body: &Value) -> Result<Vec<u8>, String> {
    person_view_request(&format!("/v2/session-views/{op}"), body).await
}

pub(super) async fn person_view_request(path: &str, body: &Value) -> Result<Vec<u8>, String> {
    let bytes = serde_json::to_vec(body).map_err(|_| "Invalid view request")?;
    person_view_bytes(path, &bytes).await
}

pub(super) async fn person_view_bytes(path: &str, bytes: &[u8]) -> Result<Vec<u8>, String> {
    let home = crate::client::local_person_home("View management")?;
    let client = VaporClient::new(DEFAULT_DAEMON_URL, None)?;
    let answer = client
        .actor_response(
            "POST",
            path,
            Some(bytes),
            None,
            None,
            Box::new(|| crate::trigger_cli::write_token(true, None, None, Some(&home))),
        )
        .await;
    answer.map_err(|_| "The host could not complete the view request.".into())
}

async fn create(path: &Path) -> Result<(), String> {
    let request: CreateSessionView =
        serde_json::from_slice(&input()?).map_err(|_| "Invalid Sessions view creation request")?;
    let directory = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if path.symlink_metadata().is_ok() {
        return Err("The Sessions profile path is already in use".into());
    }
    let mut file = tempfile::NamedTempFile::new_in(directory)
        .map_err(|_| "Cannot create a private Sessions profile")?;
    if !vapor_os::private_file::owned_private_regular(file.as_file()).unwrap_or(false) {
        return Err("This file system cannot protect a Sessions reader profile".into());
    }
    let result = person("create", &serde_json::to_value(&request).unwrap()).await?;
    let reader: SessionViewProfile =
        serde_json::from_slice(&result).map_err(|_| "Invalid Sessions profile from the host")?;
    if reader.host_id != request.host_id || !valid_reader(&reader) {
        return Err("The host did not confirm the requested Sessions profile".into());
    }
    let grant = json!({"host_id":reader.host_id,"grant_id":reader.grant_id});
    let profile = ProfileFile {
        endpoint: DEFAULT_DAEMON_URL.into(),
        reader,
    };
    let persist = || -> std::io::Result<()> {
        serde_json::to_writer(&mut file, &profile)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        file.persist_noclobber(path)?;
        std::fs::File::open(directory)?.sync_all()
    };
    if persist().is_err() {
        let _ = person("revoke", &grant).await;
        return Err("Could not save the Sessions profile".into());
    }
    println!("{grant}");
    Ok(())
}

fn management_body(op: &str, reader: &SessionViewProfile, bytes: &[u8]) -> Result<Value, String> {
    #[derive(Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct Prepare {
        #[serde(rename(serialize = "task_id"), alias = "task_id")]
        session_id: String,
        mode: SessionViewMode,
        name: Option<String>,
        project_label: Option<String>,
    }
    #[derive(Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct Admit {
        receipt: String,
    }
    #[derive(Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct Forget {
        row_id: String,
    }

    fn fields<T: serde::de::DeserializeOwned + Serialize>(bytes: &[u8]) -> Result<Value, String> {
        let value = serde_json::from_slice::<T>(bytes).map_err(|_| "Invalid Sessions request")?;
        serde_json::to_value(value).map_err(|_| "Invalid Sessions request".into())
    }
    let mut body = match op {
        "prepare" => fields::<Prepare>(bytes)?,
        "admit" => fields::<Admit>(bytes)?,
        "forget" => fields::<Forget>(bytes)?,
        "revoke" => json!({}),
        _ => return Err("Invalid Sessions operation".into()),
    };
    body["host_id"] = json!(reader.host_id);
    body["grant_id"] = json!(reader.grant_id);
    Ok(body)
}

async fn manage(op: &str, profile: &ProfileFile) -> Result<(), String> {
    if profile.endpoint != DEFAULT_DAEMON_URL {
        return Err("Manage this Sessions view on its issuing host".into());
    }
    let bytes = if op == "revoke" { vec![] } else { input()? };
    let body = management_body(op, &profile.reader, &bytes)?;
    let answer = person(op, &body).await?;
    // Print the approved response fields. Credentials are only accepted when creating a profile.
    if op == "prepare" {
        let result: PreparedSessionView =
            serde_json::from_slice(&answer).map_err(|_| "Invalid review response")?;
        if !opaque_id(&result.receipt, "p-")
            || !opaque_id(&result.row.id, "r-")
            || !opaque_id(&result.row.revision, "v-")
            || !display_label(&result.row.name)
            || !result.row.project.as_deref().is_none_or(display_label)
        {
            return Err("Invalid review response".into());
        }
        println!("{}", serde_json::to_string(&result).unwrap());
    } else {
        let result: SessionViewApplied =
            serde_json::from_slice(&answer).map_err(|_| "Invalid Sessions response")?;
        println!("{}", serde_json::to_string(&result).unwrap());
    }
    Ok(())
}

fn layout(path: &Path) -> Result<SessionsTable, String> {
    let file = read_regular(path)?;
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= 16 * 1024)
    {
        return Err("Invalid Sessions layout".into());
    }
    let mut document = Vec::new();
    file.take(16 * 1024 + 1)
        .read_to_end(&mut document)
        .map_err(|_| "Cannot read the Sessions layout")?;
    SessionsTable::parse(&document).ok_or_else(|| "Invalid Sessions layout".into())
}

async fn open(profile: ProfileFile, layout: Option<SessionsTable>) -> Result<i32, String> {
    let config = serde_json::to_vec(
        &json!({"endpoint":profile.endpoint,"reader":profile.reader,"mount":"terminal"}),
    )
    .unwrap();
    let mut child = crate::surface_session::launch_with_config("--sessions-view", None, config)
        .await
        .map_err(|_| "Cannot open the packaged Sessions reader")?;
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut input = child.stdin.take().unwrap();
    let (send, mut latest) = tokio::sync::watch::channel(None::<(u64, String)>);
    let pipe = tokio::spawn(async move {
        loop {
            let mut bytes = Vec::new();
            // A 64 KiB page, a decimal generation, separator and newline.
            let reply = (&mut out).take(65559).read_until(b'\n', &mut bytes).await;
            if !matches!(reply, Ok(1..)) || bytes.len() > 65558 || bytes.pop() != Some(b'\n') {
                break;
            }
            let Ok(frame) = String::from_utf8(bytes) else {
                break;
            };
            let Some((generation, page)) = frame.split_once('\t') else {
                break;
            };
            let Ok(generation) = generation.parse() else {
                break;
            };
            if send.send(Some((generation, page.to_owned()))).is_err() {
                return;
            }
        }
    });
    let (request, mut requests) = tokio::sync::mpsc::channel::<SessionsNavigation>(1);
    let controls = tokio::spawn(async move {
        while let Some(control) = requests.recv().await {
            let line = match control {
                SessionsNavigation::Page(offset) => format!("page {offset}\n"),
                SessionsNavigation::Locate(target) => {
                    format!("locate {} {}\n", target.id, target.revision)
                }
            };
            if input.write_all(line.as_bytes()).await.is_err() {
                return;
            }
        }
        let _ = input.write_all(b"stop\n").await;
    });
    let result = if let Some(layout) = layout {
        tokio::task::spawn_blocking(move || {
            let mut closed = false;
            let generation = std::cell::Cell::new(0u64);
            vapor_tui::sessions_view::run(
                &layout,
                || match latest.has_changed() {
                    Ok(true) => latest
                        .borrow_and_update()
                        .clone()
                        .filter(|(g, _)| *g == generation.get())
                        .map(|(_, frame)| frame),
                    Err(_) if !closed => {
                        closed = true;
                        Some(r#"{"kind":"unavailable"}"#.into())
                    }
                    _ => None,
                },
                |control| {
                    let Some(next) = generation.get().checked_add(1) else {
                        return false;
                    };
                    if request.try_send(control).is_err() {
                        return false;
                    }
                    generation.set(next);
                    true
                },
            )
        })
        .await
        .map_err(|_| "Sessions view closed unexpectedly")?
        .map_err(|e| e.to_string())
    } else {
        let read = async {
            while latest.changed().await.is_ok() {
                let Some((0, text)) = latest.borrow_and_update().clone() else {
                    continue;
                };
                let value: Value =
                    serde_json::from_str(&text).map_err(|_| "Invalid Sessions page")?;
                match value["kind"].as_str() {
                    Some("snapshot") => {
                        println!("{text}");
                        return Ok(0);
                    }
                    Some("offline" | "unavailable") => {
                        return Err("Sessions view is unavailable".to_owned());
                    }
                    _ => {}
                }
            }
            Err("Sessions view ended".into())
        };
        let result = tokio::time::timeout(std::time::Duration::from_secs(20), read)
            .await
            .unwrap_or_else(|_| Err("Sessions view did not answer".into()));
        drop(request);
        result
    };
    controls.abort();
    pipe.abort();
    let _ = child.kill().await;
    result
}

pub(crate) async fn run(args: &[String]) -> Result<i32, String> {
    if args.is_empty() || matches!(args, [s] if s=="--help" || s=="-h") {
        println!("{HELP}");
        return Ok(0);
    }
    match args {
        [op, path, flag] if op == "create" && flag == "--stdin" => create(Path::new(path)).await?,
        [op, path, flag]
            if matches!(op.as_str(), "prepare" | "admit" | "forget") && flag == "--stdin" =>
        {
            manage(op, &read_profile(Path::new(path))?).await?
        }
        [op, path] if op == "revoke" => manage(op, &read_profile(Path::new(path))?).await?,
        [op, path] if matches!(op.as_str(), "open" | "read") => {
            return open(
                read_profile(Path::new(path))?,
                (op == "open").then(SessionsTable::shipped),
            )
            .await;
        }
        [op, profile, flag, path] if op == "open" && flag == "--layout" => {
            let presentation = layout(Path::new(path))?;
            return open(read_profile(Path::new(profile))?, Some(presentation)).await;
        }
        _ => return Err(HELP.into()),
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_commands_reject_ambiguous_subjects_before_contacting_the_host() {
        let reader = SessionViewProfile {
            version: 1,
            host_id: "test".into(),
            grant_id: "grant".into(),
            credential: String::new(),
        };
        let stable = management_body(
            "prepare",
            &reader,
            br#"{"session_id":"session-one","mode":"live"}"#,
        )
        .unwrap();
        assert_eq!(stable["task_id"], "session-one");
        assert!(
            management_body(
                "prepare",
                &reader,
                br#"{"session_id":"a","task_id":"b","mode":"live"}"#
            )
            .is_err()
        );
        for (op, bytes) in [
            (
                "prepare",
                br#"{"task_id":"a","task_id":"b","mode":"live"}"#.as_slice(),
            ),
            ("admit", br#"{"receipt":"a","receipt":"b"}"#),
            ("forget", br#"{"row_id":"a","row_id":"b"}"#),
        ] {
            assert!(management_body(op, &reader, bytes).is_err(), "{op}");
        }
    }

    #[test]
    fn profiles_require_an_owned_private_regular_file_and_a_scoped_reader() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("view");
        let mut profile = json!({"endpoint":"http://127.0.0.1:7845",
            "reader":{"version":1,"host_id":"example","grant_id":format!("g-{:032x}", 9),
            "credential":format!("vapor-view-{}", "f".repeat(64))}});
        let write =
            |value: &Value| std::fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
        let file = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        let supported = vapor_os::private_file::owned_private_regular(file.as_file()).unwrap();
        file.persist_noclobber(&path).unwrap();
        write(&profile);
        if !supported {
            assert!(read_profile(&path).is_err());
            return;
        }
        assert!(read_profile(&path).is_ok());
        profile["reader"]["credential"] = json!("invalid synthetic value");
        write(&profile);
        assert!(read_profile(&path).is_err());
        profile["endpoint"] = json!("wrong synthetic URI");
        write(&profile);
        assert_eq!(
            read_profile(&path).err().unwrap(),
            "Invalid Sessions endpoint"
        );
    }
}
