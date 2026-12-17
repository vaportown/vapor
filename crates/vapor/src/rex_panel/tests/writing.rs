// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;

// spec[verify library.capture.persons-writing-only]
#[tokio::test]
async fn terminal_composer_marks_only_local_person_starts_on_supporting_hosts() {
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    const CHILD: &str = "VAPOR_TERMINAL_WRITING_FIXTURE";
    let Some(scenario) = std::env::var_os(CHILD) else {
        let home = tempfile::tempdir().unwrap();
        for case in ["person", "old", "session"] {
            let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
            child.env_clear().env(CHILD,case).env("HOME",home.path()).env("REX_BLOCK","block:2")
                .env("VAPOR_AUTH_TOKEN","fixture")
                .args(["--exact","rex_panel::tests::writing::terminal_composer_marks_only_local_person_starts_on_supporting_hosts","--nocapture"])
                .kill_on_drop(true);
            if case == "session" {
                child.env("VAPOR_TASK_ID", "agent");
            }
            let result = tokio::time::timeout(Duration::from_secs(20), child.status())
                .await
                .unwrap()
                .unwrap();
            assert!(result.success(), "{case}");
        }
        return;
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client =
        VaporClient::new(&format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
    let mut panel = RexPanel::default();
    let mut state = TuiState::new(
        Default::default(),
        vapor_tui::GraphicsMode::UnicodeTruecolor,
        "rex",
        "fixture",
    );
    let article = "https://example.org/reading";
    state.draft = article.to_string();
    assert!(panel.launch.is_none());
    panel.dispatch(&mut state, article.into(), &client, &Handle::current());
    let serve = async {
        let mut checked = false;
        loop {
            let (mut stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut bytes = vec![];
            while !bytes.ends_with(b"\r\n\r\n") {
                bytes.push(stream.read_u8().await.unwrap());
                assert!(bytes.len() < 8192);
            }
            let head = String::from_utf8(bytes).unwrap();
            if head.starts_with("GET /v2/meta ") {
                assert!(!checked);
                checked = true;
                let features = if scenario == "person" {
                    r#"[{"name":"links-writing-v1","levels":[]}]"#
                } else {
                    "[]"
                };
                let json = format!(r#"{{"host":"studio","features":{features}}}"#);
                stream
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{json}",
                            json.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
                continue;
            }
            let size = head
                .lines()
                .find_map(|s| s.strip_prefix("Content-Length: "))
                .unwrap()
                .parse::<usize>()
                .unwrap();
            let mut bytes = vec![0; size];
            stream.read_exact(&mut bytes).await.unwrap();
            let req: DispatchRequest = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(req.prompt, article);
            assert_eq!(checked, scenario != "session");
            if scenario == "person" {
                assert!(head.starts_with("POST /v1/dispatch?beside=block:2&prompt_author=person "));
                assert!(head.contains("Authorization: Bearer fixture\r\n"));
                assert_eq!(req.host_id.unwrap().0, "studio");
            } else {
                assert!(head.starts_with("POST /v1/dispatch?beside=block:2 "));
                assert!(req.host_id.is_none());
            }
            stream
                .write_all(b"HTTP/1.1 422 Rejected\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            break;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), serve)
        .await
        .unwrap();
    let launch = panel.launch.take().unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), launch.reply)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(LaunchFailure::Rejected(_))));
}
