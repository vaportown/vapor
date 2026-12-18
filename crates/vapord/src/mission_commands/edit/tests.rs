// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::mission_commands::tests::request;
use vapor_proto::HostId;
use vapor_proto::missions::{
    MissionAction, MissionBrief, MissionCommand, MissionWake, WorkClass,
    edit::{Action, Change, Field},
};

#[test]
fn protocol_accepts_objects_only_and_scrubs_entire_values() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../vapor-proto/fixtures/mission-edit-v1.json"
    ))
    .unwrap();
    for key in ["preview", "apply"] {
        assert!(parse(&fixture[key].to_string()).is_some());
    }
    assert!(!safe_fields(
        &json!({"changes":[{"after":"/Users/example/.config/credentials"}]})
    ));
    assert!(safe_fields(&json!({"request":"Make this more frequent."})));
    assert!(parse(&format!("[{}]", fixture["preview"])).is_none());
    let mut extra = fixture["apply"].clone();
    extra["changes"] = json!([]);
    assert!(parse(&extra.to_string()).is_none());
    let duplicate = fixture["preview"]
        .to_string()
        .replacen('{', r#"{"id":"second","#, 1);
    assert!(parse(&duplicate).is_none());
    assert!(parse(&" ".repeat(MAX_REQUEST + 1)).is_none());
    // Include the JSON string delimiters in the wire byte count.
    assert_eq!(
        bounded(json!("x".repeat(MAX_RESPONSE - 2))).0,
        StatusCode::OK
    );
    assert_eq!(
        bounded(json!("x".repeat(MAX_RESPONSE - 1))).0,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

// spec[verify mission.edit.chat]
#[tokio::test]
async fn local_person_replays_a_synthetic_proposal_and_must_explicitly_confirm_it() {
    let home = tempfile::tempdir().unwrap();
    let cwd = home.path().join("src/guides");
    std::fs::create_dir_all(cwd.join(".git")).unwrap();
    let host = "studio";
    let state = DaemonState::new(Default::default(), None, None)
        .with_home_dir(home.path().to_owned())
        .with_host_id(HostId(host.into()))
        .with_rex_client(Arc::new(crate::trigger_runs::FakeRex::default()));
    state.set_local_token("fixture-person".into());
    let person = Some("fixture-person");
    let db = state.vapor_store().unwrap();
    let now = DaemonState::now_secs();
    let brief = MissionBrief {
        title: "Guides".into(),
        project: "guides".into(),
        cwd: cwd.canonicalize().unwrap().to_string_lossy().into_owned(),
        instructions: "Check links.".into(),
        source_task_id: None,
        spare_capacity: None,
        work_class: WorkClass::Routine,
        daily_microfuel: 8000000,
        capacity_microfuel: 3000000,
        estimate_microfuel: 1000000,
        wake: MissionWake::Manual,
    };
    let m = db
        .mission_command(
            host,
            &MissionCommand {
                request_id: "create".into(),
                host: host.into(),
                mission_id: "guides".into(),
                expected_revision: 0,
                action: MissionAction::Create { brief },
            },
            now,
        )
        .unwrap();
    let app = crate::http::router(state.clone())
        .layer(Extension(ConnectInfo(Peer::Process(std::process::id()))));
    let path = "/v2/missions/guides/edit";
    let mut r = Request {
        host: host.into(),
        id: m.id.clone(),
        revision: m.revision,
        request_id: "1".repeat(32),
        action: Action::Preview {
            prompt: "Rename to Links".into(),
        },
    };
    let (wrapper, child) = state.tokens().issue("wrap-1", "report-1").unwrap().unwrap();
    let rejected = || async {
        for (who, hint) in [
            (Some(wrapper.as_str()), None),
            (Some(child.as_str()), None),
            (person, Some("wrap-1")),
        ] {
            assert_eq!(request(&app, path, who, hint, Some(json!(r))).await.0, 403);
        }
    };
    rejected().await;
    assert_eq!(
        request(
            &app,
            &format!("{path}?host_id=elsewhere"),
            person,
            None,
            Some(json!(r))
        )
        .await
        .0,
        404
    );
    assert_eq!(
        request(
            &app,
            "/v2/missions/links/edit",
            person,
            None,
            Some(json!(r))
        )
        .await
        .0,
        404
    );
    let mut extra = json!(r);
    extra["wake"] = true.into();
    assert_eq!(request(&app, path, person, None, Some(extra)).await.0, 422);
    // No enrolled profile. An unaffordable or unavailable helper gives no approval.
    let (_, response) = request(&app, path, person, None, Some(json!(r))).await;
    assert_eq!(response["kind"], "unavailable");
    assert!(response.get("proposal_id").is_none());
    let quote = db.summary_capacity(host, now).unwrap();
    let ticket = db
        .reserve_mission_edit(r.clone(), "fixture", quote, now)
        .unwrap()
        .unwrap();
    let saved = db
        .finish_mission_edit(
            ticket,
            Some(Measurement {
                microfuel: 5,
                basis: "fixture".into(),
            }),
            vec![Change {
                field: Field::Title,
                before: "Guides".into(),
                after: "Links".into(),
            }],
            now,
        )
        .unwrap();
    let review = request(&app, path, person, None, Some(json!(r))).await;
    assert_eq!(review, (StatusCode::OK, json!(saved)));
    assert_eq!(db.mission(host, "guides", now).unwrap().unwrap(), m);
    let Outcome::Proposal { proposal_id, .. } = saved.outcome else {
        panic!("missing review")
    };
    r.action = Action::Apply { proposal_id };
    assert_eq!(
        request(&app, path, Some(&child), None, Some(json!(r)))
            .await
            .0,
        403
    );
    assert_eq!(db.mission(host, "guides", now).unwrap().unwrap(), m);
    let receipt = request(&app, path, person, None, Some(json!(r))).await;
    assert_eq!(receipt.1["kind"], "applied");
    assert_eq!(
        request(&app, path, person, None, Some(json!(r))).await,
        receipt
    );
    let mut expected = m;
    expected.brief.title = "Links".into();
    expected.revision += 1;
    assert_eq!(db.mission(host, "guides", now).unwrap().unwrap(), expected);
    assert!(db.mission_admit(host, now + 100).unwrap().is_none());
}
