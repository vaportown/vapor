// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::mission_commands::tests::request;
use vapor_core::settings::{DEFINITION_FORMAT, canonical_bytes};
use vapor_store::definitions::{GLOBAL_OWNER, NewDefinitionVersion};

#[test]
fn only_the_named_limit_action_and_fields_are_accepted() {
    for raw in [
        r#"["accept","host","id"]"#,
        r#"{"action":"accept","action":"preview","host_id":"host","proposal_id":"id"}"#,
        r#"{"action":"accept","host_id":"host","proposal_id":"id","proposal_id":"other"}"#,
        r#"{"action":"accept","host_id":"host","proposal_id":"id","starts_per_hour":60}"#,
        r#"{"action":"preview","host_id":"host","expected_revision":1,"starts_per_hour":2,"patch":[]}"#,
        r#"{"action":"preview","host_id":"host","expected_revision":1,"starts_per_hour":2,"max_parallel":2}"#,
        r#"{"action":"preview","host_id":"host","expected_revision":1,"starts_per_hour":0.5}"#,
    ] {
        let body: Box<RawValue> = serde_json::from_str(raw).unwrap();
        assert!(object::<limits::Request>(&body).is_none(), "{raw}");
    }
}

#[tokio::test]
async fn the_local_person_previews_exact_project_settings_and_a_same_body_save_invalidates_consent()
{
    let state = DaemonState::new(Default::default(), None, None)
        .with_host_id(vapor_proto::HostId("fixture".into()));
    state.set_local_token("fixture-person".into());
    let person = Some("fixture-person");
    let db = state.vapor_store().unwrap();
    db.enable_mission_shadow("fixture").unwrap();
    db.enable_mission_effects().unwrap();
    let start = serde_json::from_value(
        json!({"request_id":"sample","kept":true,"project":"project/sample"}),
    )
    .unwrap();
    let actor = db
        .create_actor_mission(CommandWriter::Person, &start, 1)
        .unwrap();
    let mission = actor.body["mission"].as_str().unwrap();
    let path = format!("/v2/missions/{mission}/limits");
    let app = crate::http::router(state.clone());
    let local = app
        .clone()
        .layer(Extension(ConnectInfo(Peer::Process(std::process::id()))));
    let remote = crate::http::relay_router(state.clone());
    let enabled = |meta: Value| {
        meta["features"]
            .as_array()
            .unwrap()
            .iter()
            .any(|feature| feature["name"] == limits::FEATURE)
    };
    let preview =
        json!({"action":"preview","host_id":"fixture","expected_revision":1,"starts_per_hour":4});
    assert!(!enabled(
        request(&local, "/v2/meta", person, None, None).await.1
    ));
    assert_eq!(
        request(&local, &path, person, None, Some(preview.clone()))
            .await
            .0,
        404
    );
    db.enable_mission_limit_edits().unwrap();
    assert!(enabled(
        request(&local, "/v2/meta", person, None, None).await.1
    ));
    assert!(!enabled(
        request(&remote, "/v2/meta", person, None, None).await.1
    ));
    // The relay rejects POST before it resolves the local-only route.
    assert_eq!(
        request(&remote, &path, person, None, Some(preview.clone()))
            .await
            .0,
        403
    );

    let global = canonical_bytes(
        &json!({"vapor":DEFINITION_FORMAT,"vocabulary":1,"settings":{},
        "projects":{"project/sample":{"settings":{"limits":{"starts_per_hour":6}}}}}),
    )
    .unwrap();
    let save = |expected| {
        db.definition_append(&NewDefinitionVersion {
            owner: GLOBAL_OWNER,
            expected_revision: expected,
            body: &global,
            author: "person",
            author_session: None,
            cause: "person",
            reason: "Project limit",
            diff: None,
            decision: None,
            created: 2,
        })
        .unwrap()
        .unwrap()
    };
    let initial = save(None);
    let (code, first) = request(&local, &path, person, None, Some(preview.clone())).await;
    assert_eq!(code, 200);
    assert_eq!(first["review"]["effective_before"], 6);
    let accept = |proposal: &Value| json!({"action":"accept","host_id":"fixture","proposal_id":proposal["proposal_id"]});
    let (wrapper, agent) = state.tokens().issue("session", "task").unwrap().unwrap();
    for operation in [preview.clone(), accept(&first)] {
        for denied in [Some(wrapper.as_str()), Some(agent.as_str())] {
            assert_eq!(
                request(&local, &path, denied, None, Some(operation.clone()))
                    .await
                    .0,
                403
            );
        }
        assert_eq!(
            request(
                &local,
                &path,
                person,
                Some("session"),
                Some(operation.clone())
            )
            .await
            .0,
            403
        );
        assert_eq!(
            request(&app, &path, person, None, Some(operation.clone()))
                .await
                .0,
            403
        );
        assert_eq!(
            request(
                &local,
                &format!("{path}?host_id=wrong"),
                person,
                None,
                Some(operation)
            )
            .await
            .0,
            404
        );
    }
    assert_eq!(save(Some(1)).hash, initial.hash);
    assert_eq!(
        request(&local, &path, person, None, Some(accept(&first)))
            .await
            .0,
        409
    );
    let owner = format!("mission/{mission}");
    assert!(db.definition_head(&owner).unwrap().is_none());
    let (_, second) = request(&local, &path, person, None, Some(preview)).await;
    assert_ne!(first["proposal_id"], second["proposal_id"]);
    let (code, reply) = request(&local, &path, person, None, Some(accept(&second))).await;
    assert_eq!(code, 200);
    assert_eq!(reply["status"], "applied");
    let definition = db.definition_head(&owner).unwrap().unwrap();
    let expected = canonical_bytes(&json!({"vapor":DEFINITION_FORMAT,"vocabulary":1,
        "settings":{"limits":{"max_parallel":1,"starts_per_hour":4}}}))
    .unwrap();
    assert_eq!(definition.body, expected);
    assert_eq!(
        db.definition_head(GLOBAL_OWNER).unwrap().unwrap().body,
        global
    );
}
