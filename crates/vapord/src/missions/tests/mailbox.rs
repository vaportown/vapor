// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use vapor_events::{Timestamp, Trust};
use vapor_notify::{Content, Given};
use vapor_store::notifications::{Step, Write};

#[tokio::test]
async fn the_private_wrapper_claim_delivers_one_current_mailbox_or_withholds_it_before_claim() {
    for protect_answer in [false, true] {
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
                "instructions":"Review the files","work_class":"routine","daily_microfuel":0,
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
        let parked=post(app.clone(),&format!("/v1/missions/runs/{}/checkpoint",first.id),json!({
            "capability":mission_receipts::capability(&project,&first.id).unwrap(),
            "checkpoint":{"run_id":first.id,"result":"Waiting for the owner","goals":[],"next_wake":wake}
        }),Some("owner")).await;
        assert_eq!(parked.0, StatusCode::OK, "{}", parked.1);
        db.mission_settle(host, &first.id, Some(1), 101).unwrap();
        let passage = "synthetic-folder-selection";
        db.notification_step(
            writer,
            note,
            &Step::Answer {
                given: Given {
                    action: "reply".into(),
                    text: Some(passage.into()),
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
        assert!(!pass_prompt(&db, &run).unwrap().contains(passage));
        if protect_answer {
            use base64::Engine as _;
            let (status,_) = post(app.clone(),"/v2/connections/add",json!({"name":"test",
                "kind":"bearer","hosts":["example.com"],"value_b64":base64::engine::general_purpose::STANDARD.encode(passage)}),Some("owner")).await;
            assert!(status.is_success(), "{status}");
        }
        let path = format!("/v1/missions/runs/{}/context", next.id);
        let input = json!({"capability":mission_receipts::capability(&project,&next.id).unwrap(),"pid":std::process::id()});
        let (status, response) = post(app.clone(), &path, input.clone(), Some("owner")).await;
        if protect_answer {
            assert_eq!(status, StatusCode::CONFLICT);
            assert!(!response.to_string().contains(passage));
            assert!(!mission_receipts::wrapper_claimed(&project, &next.id).unwrap());
        } else {
            assert_eq!(status, StatusCode::OK);
            assert_eq!(response[0].as_str().unwrap().matches(passage).count(), 1);
            assert_eq!(
                post(app, &path, input, Some("owner")).await.0,
                StatusCode::CONFLICT
            );
            assert!(mission_receipts::wrapper_claimed(&project, &next.id).unwrap());
        }
    }
}
