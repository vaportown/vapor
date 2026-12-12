// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Native person's local form adapter. The input cannot select an address, token, route or actor.
use super::VaporClient;
use crate::client::{DEFAULT_DAEMON_URL, local_person_home};
use serde::Deserialize;
use std::{
    io::{Read, Write},
    path::Path,
    time::Duration,
};
use vapor_notify::form::{self, Form, Submission, UNAVAILABLE};

const TIMEOUT: Duration = Duration::from_secs(5);
const USAGE: &str = "usage: vapor notification form (list | show ID | answer ID) --stdin";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    host_id: String,
    before: Option<String>,
}

async fn current(client: &VaporClient, host: &str) -> Result<(), String> {
    #[derive(Deserialize)]
    struct Meta {
        host: String,
        features: Vec<Feature>,
    }
    #[derive(Deserialize)]
    struct Feature {
        name: String,
    }
    let (status, bytes) = client
        .v2_get("/v2/meta", TIMEOUT)
        .await
        .map_err(|_| UNAVAILABLE)?;
    if status != 200 || bytes.len() > 64 * 1024 {
        return Err(UNAVAILABLE.into());
    }
    let meta: Meta = serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)?;
    if meta.host == host
        && meta
            .features
            .iter()
            .any(|f| f.name == vapor_notify::LOCAL_ANSWER_FEATURE)
    {
        Ok(())
    } else {
        Err(UNAVAILABLE.into())
    }
}

async fn show(client: &VaporClient, id: &str) -> Result<Form, String> {
    let (status, bytes) = client
        .v2_get(&format!("/v2/notifications/{id}"), TIMEOUT)
        .await
        .map_err(|_| UNAVAILABLE)?;
    if status != 200 {
        return Err(UNAVAILABLE.into());
    }
    form::detail(id, &bytes).map_err(Into::into)
}

async fn execute(
    client: &VaporClient,
    home: &Path,
    args: &[String],
    raw: &[u8],
) -> Result<Vec<u8>, String> {
    if raw.len() > form::INPUT_LIMIT {
        return Err(UNAVAILABLE.into());
    }
    let (op, id) = match args {
        [op] if op == "list" => (op.as_str(), ""),
        [op, id] if matches!(op.as_str(), "show" | "answer") && form::record_id(id) => {
            (op.as_str(), id.as_str())
        }
        _ => return Err(USAGE.into()),
    };
    let submission = if op == "answer" {
        Some(Submission::decode(raw)?)
    } else {
        None
    };
    let binding = match &submission {
        Some(s) => Binding {
            host_id: s.host_id.clone(),
            before: None,
        },
        None => serde_json::from_slice::<Binding>(raw).map_err(|_| UNAVAILABLE)?,
    };
    let host = binding.host_id;
    if !form::host_id(&host)
        || binding
            .before
            .as_deref()
            .is_some_and(|id| op != "list" || !form::record_id(id))
    {
        return Err(UNAVAILABLE.into());
    }
    current(client, &host).await?;
    let result = if op == "list" {
        let mut path = format!(
            "/v2/notifications?mailbox_for=mac&limit={}",
            form::LIST_LIMIT
        );
        if let Some(before) = binding.before {
            path.push_str("&before=");
            path.push_str(&before);
        }
        let (status, bytes) = client
            .v2_get(&path, TIMEOUT)
            .await
            .map_err(|_| UNAVAILABLE)?;
        if status != 200 {
            return Err(UNAVAILABLE.into());
        }
        serde_json::to_vec(&form::list(&bytes)?)
    } else {
        let mut result = show(client, id).await?;
        if let Some(submission) = submission
            && submission.admits(&result, "mac")
        {
            let token = crate::trigger_cli::write_token(true, None, None, Some(home))
                .map_err(|_| UNAVAILABLE)?;
            let body = serde_json::to_vec(&submission).map_err(|_| UNAVAILABLE)?;
            let (status, _) = client
                .v2_send(
                    "POST",
                    &format!("/v2/notifications/{id}/answer"),
                    Some(&body),
                    Some(&token),
                    TIMEOUT,
                )
                .await
                .map_err(|_| UNAVAILABLE)?;
            if !matches!(status, 200 | 409) {
                return Err(UNAVAILABLE.into());
            }
            // A competing surface may have won. Display the durable disposition
            // and its recorded answer; never infer acceptance from an HTTP status.
            result = show(client, id).await?;
        }
        serde_json::to_vec(&result)
    }
    .map_err(|_| UNAVAILABLE)?;
    current(client, &host).await?;
    Ok(result)
}

pub(super) async fn run(args: &[String]) -> Result<i32, String> {
    let Some((input, words)) = args.split_last() else {
        return Err(USAGE.into());
    };
    if input != "--stdin" {
        return Err(USAGE.into());
    }
    let home = local_person_home("Answering a notification")?;
    let mut raw = Vec::new();
    std::io::stdin()
        .lock()
        .take(form::INPUT_LIMIT as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|_| UNAVAILABLE)?;
    let client = VaporClient::new(DEFAULT_DAEMON_URL, None)?;
    let answer = execute(&client, &home, words, &raw).await?;
    std::io::stdout()
        .lock()
        .write_all(&answer)
        .map_err(|_| UNAVAILABLE)?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn real_loopback_person_checks_current_form_and_preserves_original_id() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client =
            VaporClient::new(&format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
        let private = tempfile::tempdir().unwrap();
        let token = crate::client::local_token_path(private.path());
        std::fs::create_dir_all(token.parent().unwrap()).unwrap();
        std::fs::write(token, "fixture-only").unwrap();
        let key = "9".repeat(32);
        let stamp = "2026-12-11T00:00:00.000Z";
        let request = json!({"host_id":"fixture","request_id":key,"seen_updated":stamp,"action":"choose","value":"first"});
        let expected = request.clone();
        let server = tokio::spawn(async move {
            let meta =
                json!({"host":"fixture","features":[{"name":vapor_notify::LOCAL_ANSWER_FEATURE}]});
            let open = json!({"id":"ntf_test","kind":"needs_you","need":"question","origin":{"how":"declared","signal":"agent"},"urgency":"active","title":"Test", "state":"open","updated":stamp,"refs":{"mission":"mission-1","session":"run-1"},
                "request":{"answer":{"kind":"choice","options":["first","second"]},"answer_path":"mailbox","actions":[{"id":"choose","label":"Choose","surfaces":["mac"]}]}});
            let mut closed = open.clone();
            closed["state"] = json!("resolved");
            closed["resolution"] =
                json!({"reason":"answered","action":"choose","value":"second","at":stamp});
            for (method, path, code, body) in [
                ("GET", "/v2/meta", 200, &meta),
                ("GET", "/v2/notifications/ntf_test", 200, &open),
                (
                    "POST",
                    "/v2/notifications/ntf_test/answer",
                    409,
                    &json!({"private_sentinel":"unrelated"}),
                ),
                ("GET", "/v2/notifications/ntf_test", 200, &closed),
                ("GET", "/v2/meta", 200, &meta),
            ] {
                let (mut stream, _) = tokio::time::timeout(TIMEOUT, listener.accept())
                    .await
                    .unwrap()
                    .unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    assert!(head.len() < 8192);
                    head.push(stream.read_u8().await.unwrap());
                }
                let head = std::str::from_utf8(&head).unwrap();
                assert!(head.starts_with(&format!("{method} {path} HTTP/1.1\r\n")));
                if method == "POST" {
                    assert!(
                        head.to_lowercase()
                            .contains("authorization: bearer fixture-only")
                    );
                    let n = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length: ")
                                .and_then(|v| v.parse::<usize>().ok())
                        })
                        .unwrap();
                    assert!(n <= form::INPUT_LIMIT);
                    let mut input = vec![0; n];
                    stream.read_exact(&mut input).await.unwrap();
                    assert_eq!(serde_json::from_slice::<Value>(&input).unwrap(), expected);
                }
                let bytes = serde_json::to_vec(body).unwrap();
                stream.write_all(format!("HTTP/1.1 {code} Result\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",bytes.len()).as_bytes()).await.unwrap();
                stream.write_all(&bytes).await.unwrap();
            }
        });
        let out = execute(
            &client,
            private.path(),
            &["answer".into(), "ntf_test".into()],
            &serde_json::to_vec(&request).unwrap(),
        )
        .await
        .unwrap();
        server.await.unwrap();
        let result: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(result["resolution"]["value"], "second");
        assert_eq!(result["mission_id"], "mission-1");
        assert!(!String::from_utf8(out).unwrap().contains("private_sentinel"));
    }
}
