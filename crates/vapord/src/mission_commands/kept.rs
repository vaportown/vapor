// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The person on this host may keep a live session and address its Mission
//! later, including after the original wrapper exits.

use super::*;
use serde_json::value::RawValue;
use vapor_proto::{
    missions::local::{Keep, Prompt},
    session_approval::Subject,
};
use vapor_store::mission_effects::limits;

pub(super) fn routes() -> Router<DaemonState> {
    Router::new()
        .route(
            "/missions/keep",
            post(keep).layer(DefaultBodyLimit::max(4096)),
        )
        .route("/missions/kept", get(page))
        .route("/missions/{mission}/prompt", post(prompt))
        .route(
            "/missions/{mission}/limits",
            post(limit).layer(DefaultBodyLimit::max(4096)),
        )
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    host_id: Option<String>,
    after: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    host_id: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    request_id: String,
    subject: Box<RawValue>,
}

fn object<T: serde::de::DeserializeOwned>(raw: &RawValue) -> Option<T> {
    // A serde struct also accepts an array. Decode from the original JSON
    // object at each level so duplicate fields are rejected as well.
    if !raw.get().trim_start().starts_with('{') {
        return None;
    }
    serde_json::from_str(raw.get()).ok()
}

fn parse_keep(raw: &RawValue) -> Option<Keep> {
    let envelope = object::<Envelope>(raw)?;
    Some(Keep {
        request_id: envelope.request_id,
        subject: object(&envelope.subject)?,
    })
}

enum Action {
    Keep(Keep),
    Page(Option<String>),
    Prompt(String, Prompt),
    Limit(String, limits::Request),
}

impl Action {
    fn apply(self, state: &DaemonState, db: &VaporStore) -> Result<AdmissionAnswer, String> {
        let writer = CommandWriter::Person;
        let now = DaemonState::now_secs();
        match self {
            Self::Keep(body) => {
                let apply = |pid| {
                    db.keep_session_mission(writer, &body.request_id, &body.subject, pid, now)
                };
                // Exact replay can outlive the wrapper. A new request cannot.
                state
                    .with_approval_task(&body.subject.task_id, |task| {
                        apply(crate::session_approval::live_wrapper_pid(
                            state,
                            task,
                            &body.subject,
                        ))
                    })
                    .unwrap_or_else(|| apply(None))
            }
            Self::Page(after) => {
                let mut page = db.kept_missions(writer, &state.host_id().0, after.as_deref())?;
                // Never hold the store lock while looking up live wrapper processes.
                if let Some(missions) = page.body.get_mut("missions").and_then(Value::as_array_mut)
                {
                    for row in missions {
                        if let Ok(subject) =
                            serde_json::from_value::<Subject>(row["subject"].clone())
                            && state
                                .with_approval_task(&subject.task_id, |task| {
                                    crate::session_approval::live_wrapper_pid(state, task, &subject)
                                })
                                .flatten()
                                .is_none()
                        {
                            row["subject"] = Value::Null;
                        }
                    }
                }
                Ok(page)
            }
            Self::Prompt(id, body) => db.prompt_kept_mission(&id, writer, &body, now),
            Self::Limit(id, body) => db.mission_limit_request(
                writer,
                &id,
                &body,
                now,
                vapor_core::settings::MAX_DEFINITION_BYTES,
                crate::mission_shadow::preview_start_limit,
            ),
        }
    }
}

async fn local(
    (State(state), Extension(guard), headers, peer): Caller,
    target: Option<String>,
    action: Action,
) -> Response {
    let Some(peer) = identified(peer) else {
        return refused(StatusCode::FORBIDDEN, "grant");
    };
    let answer = crate::blocking::run(move || {
        if headers.get_all("authorization").iter().count() != 1
            || headers.contains_key("vapor-acting-session")
            || crate::http::local_person_refusal(&state, &guard, &headers, Some(peer)).is_some()
        {
            return Ok(refused(StatusCode::FORBIDDEN, "grant"));
        }
        let host = &state.host_id().0;
        let addressed = match &action {
            Action::Keep(body) => body.subject.host_id.as_str(),
            Action::Prompt(_, body) => &body.host_id,
            Action::Page(_) => host,
            Action::Limit(_, body) => body.host(),
        };
        if addressed != host || target.is_some_and(|id| id != *host) {
            return Ok(refused(StatusCode::NOT_FOUND, "host"));
        }
        let db = state.vapor_store().map_err(|e| e.to_string())?;
        let answer = action.apply(&state, &db)?;
        Ok::<_, String>((
            StatusCode::from_u16(answer.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            Json(answer.body),
        ))
    })
    .await;
    match answer {
        Ok(Ok(answer)) => answer,
        _ => refused(StatusCode::SERVICE_UNAVAILABLE, "store"),
    }
}

async fn keep(
    caller: Caller,
    Query(target): Query<Selection>,
    Json(raw): Json<Box<RawValue>>,
) -> Response {
    let Some(body) = parse_keep(&raw) else {
        return refused(StatusCode::UNPROCESSABLE_ENTITY, "invalid");
    };
    local(caller, target.host_id, Action::Keep(body)).await
}

async fn page(caller: Caller, Query(page): Query<Page>) -> Response {
    local(caller, page.host_id, Action::Page(page.after)).await
}

async fn limit(
    caller: Caller,
    Path(mission): Path<String>,
    Query(target): Query<Selection>,
    Json(raw): Json<Box<RawValue>>,
) -> Response {
    let Some(body) = object(&raw) else {
        return refused(StatusCode::UNPROCESSABLE_ENTITY, "invalid");
    };
    local(caller, target.host_id, Action::Limit(mission, body)).await
}

async fn prompt(
    caller: Caller,
    Path(mission): Path<String>,
    Query(target): Query<Selection>,
    Json(raw): Json<Box<RawValue>>,
) -> Response {
    let Some(body) = object(&raw) else {
        return refused(StatusCode::UNPROCESSABLE_ENTITY, "invalid");
    };
    local(caller, target.host_id, Action::Prompt(mission, body)).await
}

#[cfg(test)]
mod limit_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mission_commands::tests::request;
    use vapor_proto::missions::local::FEATURE;

    #[test]
    fn controls_require_explicit_named_fields_at_both_levels() {
        fn raw(input: &str) -> Box<RawValue> {
            serde_json::from_str(input).unwrap()
        }
        let subject =
            r#"{"host_id":"host","task_id":"record","session_id":"session","created_at_secs":1}"#;
        let valid = format!(r#"{{"request_id":"test","subject":{subject}}}"#);
        assert!(parse_keep(&raw(&valid)).is_some());
        for bad in [
            format!(r#"["test",{subject}]"#),
            format!(r#"{{"request_id":"test","request_id":"another","subject":{subject}}}"#),
            valid.replace(
                r#""host_id":"host""#,
                r#""host_id":"host","host_id":"changed""#,
            ),
            valid.replace(subject, r#"["host","record",1,"session"]"#),
            valid.replace(r#""session_id":"session""#, r#""change":true"#),
        ] {
            assert!(parse_keep(&raw(&bad)).is_none());
        }
        for bad in [
            r#"["id","host",1,"new"]"#,
            r#"{"request_id":"id","host_id":"host","expected_revision":1,"prompt":"one","prompt":"other"}"#,
            r#"{"request_id":"id","host_id":"host","expected_revision":1,"prompt":"one","harness":"override"}"#,
        ] {
            assert!(object::<Prompt>(&raw(bad)).is_none());
        }
    }

    #[tokio::test]
    async fn discovery_and_person_access_are_local_and_require_explicit_execution() {
        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("fixture".into());
        let db = state.vapor_store().unwrap();
        let person = Some("fixture");
        let app = crate::http::router(state.clone());
        let peer = |pid| {
            app.clone()
                .layer(Extension(ConnectInfo(Peer::Process(pid))))
        };
        let path = "/v2/missions/kept";
        let local = peer(std::process::id());
        let enabled = |a: Value| {
            a["features"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["name"] == FEATURE)
        };
        assert!(!enabled(
            request(&local, "/v2/meta", person, None, None).await.1
        ));
        assert_eq!(request(&local, path, person, None, None).await.0, 404);
        db.enable_mission_shadow(&state.host_id().0).unwrap();
        assert!(!enabled(
            request(&local, "/v2/meta", person, None, None).await.1
        ));
        assert_eq!(request(&local, path, person, None, None).await.0, 404);
        db.enable_mission_effects().unwrap();
        assert!(enabled(
            request(&local, "/v2/meta", person, None, None).await.1
        ));
        assert_eq!(request(&local, path, person, None, None).await.0, 200);
        assert_eq!(
            request(
                &local,
                "/v2/missions/kept?host_id=other",
                person,
                None,
                None
            )
            .await
            .0,
            404
        );
        let relay = crate::http::relay_router(state.clone());
        assert!(!enabled(
            request(&relay, "/v2/meta", person, None, None).await.1
        ));
        assert_eq!(request(&relay, path, person, None, None).await.0, 404);
        let (wrapper, session) = state.tokens().issue("wrap-3", "report-3").unwrap().unwrap();
        let unknown = app.clone().layer(Extension(ConnectInfo(Peer::Unknown)));
        for (path, body) in [
            (path, None),
            (
                "/v2/missions/keep",
                Some(
                    json!({"request_id":"test","subject":{"host_id":state.host_id().0,"task_id":"record","session_id":"wrap-3","created_at_secs":1}}),
                ),
            ),
            (
                "/v2/missions/root/prompt",
                Some(
                    json!({"request_id":"test","host_id":state.host_id().0,"expected_revision":1,"prompt":"check"}),
                ),
            ),
        ] {
            for who in [Some(wrapper.as_str()), Some(session.as_str())] {
                assert_eq!(request(&local, path, who, None, body.clone()).await.0, 403);
            }
            assert_eq!(
                request(&local, path, person, Some("wrap-3"), body.clone())
                    .await
                    .0,
                403
            );
            for rejected in [&app, &unknown, &peer(0)] {
                assert_eq!(
                    request(rejected, path, person, None, body.clone()).await.0,
                    403
                );
            }
        }
    }
}
