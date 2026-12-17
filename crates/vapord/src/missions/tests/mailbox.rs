// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use vapor_events::{Timestamp, Trust};
use vapor_notify::{Content, Given};
use vapor_store::notifications::{Step, Write};

#[tokio::test]
async fn the_private_wrapper_claim_delivers_one_current_mailbox_or_withholds_it_before_claim() {
    for (protect_answer, oversized, legacy) in [
        (false, true, false),
        (false, false, true),
        (true, false, false),
        (false, false, false),
    ] {
        let instructions = if oversized {
            "a".repeat(64_000)
        } else {
            "Review the files".into()
        };
        let result = if oversized {
            "b".repeat(64_000)
        } else {
            "Waiting for the owner".into()
        };
        let home = tempfile::tempdir().unwrap();
        let project = home.path().canonicalize().unwrap();
        let state =
            DaemonState::new(RoutingPolicy::default(), None, None).with_home_dir(project.clone());
        state.set_local_token("owner".into());
        state.set_connections(true);
        // The vapord test target enables vapor-os/test-store for all connection writes.
        let host = &state.host_id().0;
        let db = state.vapor_store().unwrap();
        let app = crate::http::router_with_auth(state.clone(), Some("owner".into()));
        let cmd = serde_json::from_value(json!({
            "host":host,"mission_id":"sample","request_id":"new","expected_revision":0,
            "action":{"kind":"create","brief":{"title":"Review","project":"sample","cwd":project,
                "instructions":instructions,"work_class":"routine","daily_microfuel":0,
                "capacity_microfuel":100,"estimate_microfuel":20,"wake":{"kind":"at","at_secs":100}}}
        })).unwrap();
        db.mission_command(host, &cmd, 100).unwrap();
        let first = db.mission_admit(host, 100).unwrap().unwrap();
        assert!(db.mission_claim_launch(host, &first.id).unwrap());
        mission_receipts::prepare(&project, &first.id).unwrap();
        let note = "ntf_a13c469167b3c2de";
        let writer = Write {
            host,
            request_id: None,
            writer: "local",
            trust: Trust::Internal,
            now: Timestamp::from_secs(100),
        };
        let content:Content = serde_json::from_value(json!({"kind":"needs_you","need":"question",
            "origin":{"how":"declared","signal":"agent"},"urgency":"active","title":"Which folder?",
            "refs":{"session":first.id},"request":{"actions":[{"id":"reply","label":"Reply"}],"answer_path":"mailbox"}})).unwrap();
        let note_body = db
            .open_notification(
                writer,
                note,
                &format!("session/{}/ask/folder", first.id),
                content,
            )
            .unwrap()
            .unwrap();
        let wake = &note_body["notification"]["mission_next_wake"];
        assert_eq!(wake["kind"], "event");
        db.set_auto_summary(host, "all", 20, 1, 99).unwrap();
        let parked = post(
            app.clone(),
            &format!("/v1/missions/runs/{}/checkpoint", first.id),
            json!({
                "capability":mission_receipts::capability(&project,&first.id).unwrap(),
                "checkpoint":{"run_id":first.id,"result":result,"summary":"Private","goals":[],"next_wake":wake}
            }),
            Some("owner"),
        )
        .await;
        assert_eq!(parked.0, StatusCode::OK, "{}", parked.1);
        assert!(
            db.mission(host, &first.mission_id, 101)
                .unwrap()
                .unwrap()
                .last_summary
                .is_none()
        );
        db.mission_settle(host, &first.id, Some(1), 101).unwrap();
        let passage = "synthetic-folder-selection";
        db.notification_step(
            writer,
            note,
            &Step::Answer {
                given: Given {
                    action: "reply".into(),
                    text: Some(if oversized {
                        format!("{passage}{}", "x".repeat(3_900))
                    } else {
                        passage.into()
                    }),
                    value: None,
                },
                seen: Some(writer.now),
            },
        )
        .unwrap()
        .unwrap();
        let next = db.mission_admit(host, 102).unwrap().unwrap();
        assert!(db.mission_claim_launch(host, &next.id).unwrap());
        mission_receipts::prepare(&project, &next.id).unwrap();
        let run = db.mission_run(host, &next.id).unwrap().unwrap();
        let shared = pass_prompt(&db, &run).unwrap();
        assert!(!shared.contains("separate summary field"));
        assert!(!shared.contains(passage));
        vapor_core::dispatch::check_direct_prompt(&shared).unwrap();
        if protect_answer {
            use base64::Engine as _;
            let (status,_) = post(app.clone(),"/v2/connections/add",json!({"name":"test",
                "kind":"bearer","hosts":["example.com"],"value_b64":base64::engine::general_purpose::STANDARD.encode(passage)}),Some("owner")).await;
            assert!(status.is_success(), "{status}");
        }
        let suffix = if legacy { "" } else { "?private_mailbox=v1" };
        let path = format!("/v1/missions/runs/{}/context{suffix}", next.id);
        let input = json!({"capability":mission_receipts::capability(&project,&next.id).unwrap(),"pid":std::process::id()});
        let (status, response) = post(app.clone(), &path, input.clone(), Some("owner")).await;
        if protect_answer || oversized || legacy {
            assert_eq!(
                status,
                StatusCode::CONFLICT,
                "protected={protect_answer}, oversized={oversized}, legacy={legacy}"
            );
            assert!(!response.to_string().contains(passage));
            assert!(!mission_receipts::wrapper_claimed(&project, &next.id).unwrap());
        } else {
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                response["private_mailbox_v1"][0]
                    .as_str()
                    .unwrap()
                    .matches(passage)
                    .count(),
                1
            );
            assert_eq!(
                post(app, &path, input, Some("owner")).await.0,
                StatusCode::CONFLICT
            );
            assert!(mission_receipts::wrapper_claimed(&project, &next.id).unwrap());
        }
    }
}
