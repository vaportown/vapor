// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use serde_json::json;
use vapor_proto::{
    missions::local::{Keep, Prompt},
    session_approval::Subject,
};

const MISSION: &str = "m_00000000000000000000000001";
const ID: &str = "tui_AAAAAAAAAAAAAAAAAAAAAA";
const HERE: &str = "studio+west";

fn keep() -> Request {
    Request::Keep(Keep {
        request_id: ID.into(),
        subject: Subject {
            host_id: HERE.into(),
            task_id: "build".into(),
            session_id: "wrapper".into(),
            created_at_secs: 10,
        },
    })
}
fn prompt() -> Request {
    Request::Prompt(
        MISSION.into(),
        Prompt {
            request_id: ID.into(),
            host_id: HERE.into(),
            expected_revision: 7,
            prompt: "Compare sizes.".into(),
        },
    )
}

// spec[verify mission.keep.no-copy] spec[verify mission.domain.prompt-into]
#[tokio::test]
async fn person_only_origin_has_no_wrapper_or_overrides() {
    const CASE: &str = "VAPOR_KEPT_PERSON_FIXTURE";
    if let Ok(role) = std::env::var(CASE) {
        assert_eq!(person_home().is_some(), role == "person");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    for role in [
        "person",
        "VAPOR_TASK_ID",
        "VAPOR_SESSION_ID",
        "VAPOR_ACCOUNT_ID",
        "VAPOR_SESSION_TOKEN",
        "VAPOR_SESSION_CREDENTIAL",
        "VAPOR_SESSION_LINK_CREDENTIAL",
        "VAPOR_SESSION_LINES",
        "VAPOR_HOST_ID",
        "VAPOR_AUTH_TOKEN",
        "VAPOR_CLOUD_TOKEN",
        "VAPOR_DAEMON_URL",
    ] {
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
        child.env_clear().env(CASE,role).env("HOME",temp.path())
            .args(["--exact","command::conversation::kept::tests::person_only_origin_has_no_wrapper_or_overrides"])
            .kill_on_drop(true);
        if role != "person" {
            child.env(role, "synthetic");
        }
        let output = tokio::time::timeout(Duration::from_secs(15), child.output())
            .await
            .unwrap()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{role}"
        );
    }
}

// spec[verify mission.keep.no-copy] spec[verify mission.domain.prompt-into]
#[tokio::test]
async fn local_feature_session_and_prompt_use_exact_routes_and_only_a_person_token() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client =
        VaporClient::new(&format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
    let server = async {
        let Request::Keep(k) = keep() else {
            unreachable!()
        };
        let Request::Prompt(_, p) = prompt() else {
            unreachable!()
        };
        for (line, body, status, answer) in [
            (
                "GET /v2/meta".into(),
                None,
                200,
                json!({"host":HERE,"features":[]}),
            ),
            (
                "GET /v2/meta".into(),
                None,
                200,
                json!({"host":"other","features":[{"name":FEATURE,"levels":[]}]}),
            ),
            (
                "GET /v2/meta".into(),
                None,
                200,
                json!({"host":HERE,"features":[{"name":FEATURE,"levels":[]}]}),
            ),
            (
                "POST /v2/missions/keep".into(),
                Some(json!(k)),
                200,
                json!({"mission":MISSION,"request_id":ID,"subject":k.subject,"kept":true}),
            ),
            (
                format!("GET /v2/missions/kept?host_id=studio%2Bwest&after={MISSION}"),
                None,
                200,
                json!({"host_id":HERE,"missions":[],"next":null}),
            ),
            (
                format!("POST /v2/missions/{MISSION}/prompt"),
                Some(json!(p)),
                202,
                json!({"mission":MISSION,"request_id":ID,"entry":format!("req/{ID}"),"state":"queued"}),
            ),
        ] {
            let (mut stream, _) = tokio::time::timeout(WAIT, listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut raw = vec![];
            while !raw.ends_with(b"\r\n\r\n") {
                raw.push(stream.read_u8().await.unwrap());
                assert!(raw.len() < 8192);
            }
            let head = String::from_utf8(raw).unwrap();
            assert!(head.starts_with(&format!("{line} HTTP/1.1\r\n")));
            assert!(!head.contains("Vapor-Acting-Session"));
            assert_eq!(
                head.contains("Authorization: Bearer fixture\r\n"),
                line != "GET /v2/meta"
            );
            let length = head
                .lines()
                .find_map(|l| l.strip_prefix("Content-Length: "))
                .unwrap_or("0")
                .parse::<usize>()
                .unwrap();
            assert!(length < 8192);
            let mut payload = vec![0; length];
            stream.read_exact(&mut payload).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&payload).ok(),
                body
            );
            let body = answer.to_string();
            let text = format!(
                "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(text.as_bytes()).await.unwrap();
        }
    };
    let user = async {
        assert!(!supported(&client, HERE).await);
        assert!(!supported(&client, HERE).await);
        assert!(supported(&client, HERE).await);
        assert!(matches!(
            exchange(&client, HERE, "fixture", &keep()).await,
            Some(Response::Kept(_))
        ));
        let list = Request::List {
            host: HERE.into(),
            after: Some(MISSION.into()),
        };
        assert!(matches!(
            exchange(&client, HERE, "fixture", &list).await,
            Some(Response::Page(_))
        ));
        assert!(matches!(
            exchange(&client, HERE, "fixture", &prompt()).await,
            Some(Response::Queued(_))
        ));
        assert!(matches!(
            exchange(&client, "remote", "fixture", &prompt()).await,
            Some(Response::Denied)
        ));
        let mut invalid = prompt();
        if let Request::Prompt(id, _) = &mut invalid {
            *id = "root".into();
        }
        assert!(matches!(
            exchange(&client, HERE, "fixture", &invalid).await,
            Some(Response::Denied)
        ));
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(server, user);
    })
    .await
    .unwrap();
}

// spec[verify mission.domain.prompt-into] spec[verify mission.keep.no-copy]
#[test]
fn a_lost_or_malformed_result_is_not_a_refusal_or_acceptance() {
    let queued =
        json!({"mission":MISSION,"request_id":ID,"entry":"req/x","state":"queued"}).to_string();
    for status in [200, 201, 500, 503] {
        assert!(decode(&prompt(), status, queued.as_bytes()).is_none());
    }
    let payload = json!({"mission":MISSION,"request_id":ID,"subject":[HERE,"record",12,"wrapper"],"kept":true});
    assert!(decode(&keep(), 200, payload.to_string().as_bytes()).is_none());
    let repeated = queued.replacen("{", r#"{"state":"queued","#, 1);
    assert!(decode(&prompt(), 202, repeated.as_bytes()).is_none());
    assert!(matches!(
        decode(&prompt(), 403, b""),
        Some(Response::Denied)
    ));
    assert!(matches!(
        decode(&prompt(), 409, b""),
        Some(Response::Changed)
    ));
    assert!(matches!(decode(&prompt(), 429, b""), Some(Response::Busy)));
}
