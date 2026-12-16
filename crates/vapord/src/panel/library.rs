// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A tab is a pointer, never permission to read an item. The caller must
//! still be able to read this exact conversation on the selected host.
use super::*;
use serde::Deserialize;
use serde_json::{Value, json};
use vapor_store::{
    VaporStore,
    meeting_notes::Meeting,
    reading::{Edit, Filter, Save, Scope},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    subject: Subject,
    #[serde(flatten)]
    item: Save,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Locate {
    subject: Subject,
    id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Listing {
    subject: Subject,
    #[serde(default)]
    offset: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Find {
    subject: Subject,
    #[serde(default)]
    filter: Filter,
    #[serde(default)]
    semantic: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    subject: Subject,
    id: String,
    revision: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    subject: Subject,
    id: String,
    revision: u64,
    edit: Edit,
}

enum Op {
    Notes(Listing),
    Choices(Listing),
    Note(Locate),
    SaveNote(Meeting),
    RemoveNote(Locate),
    Links(Find),
    Article(Locate),
    Save(Link, bool),
    Edit(Update),
    Keep(Change),
    Forget(Change),
    Policy(Option<bool>),
}
impl Op {
    fn subject(&self) -> Option<&Subject> {
        Some(match self {
            Self::Notes(v) | Self::Choices(v) => &v.subject,
            Self::Note(v) | Self::RemoveNote(v) | Self::Article(v) => &v.subject,
            Self::SaveNote(v) => &v.subject,
            Self::Links(v) => &v.subject,
            Self::Save(v, _) => &v.subject,
            Self::Edit(v) => &v.subject,
            Self::Keep(v) | Self::Forget(v) => &v.subject,
            Self::Policy(_) => return None,
        })
    }

    fn parse(path: &str, body: Value, person: bool) -> Result<Self, StatusCode> {
        fn decode<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, StatusCode> {
            serde_json::from_value(v).map_err(|_| StatusCode::BAD_REQUEST)
        }
        Ok(match path {
            "/v1/links/list" | "/v1/links/search" => Self::Links(decode(body)?),
            "/v1/links/read" => Self::Article(decode(body)?),
            "/v1/links/save" => {
                let extract = body.get("summary").is_none();
                Self::Save(decode(body)?, extract)
            }
            "/v1/links/edit" => Self::Edit(decode(body)?),
            _ if !person => return Err(StatusCode::FORBIDDEN),
            "/v1/links/choices" => Self::Choices(decode(body)?),
            "/v1/notes/list" => Self::Notes(decode(body)?),
            "/v1/notes/read" => Self::Note(decode(body)?),
            "/v1/notes/save" => Self::SaveNote(decode(body)?),
            "/v1/notes/forget" => Self::RemoveNote(decode(body)?),
            "/v1/links/keep" => Self::Keep(decode(body)?),
            "/v1/links/forget" => Self::Forget(decode(body)?),
            "/v1/links/status" if body == json!({}) => Self::Policy(None),
            "/v1/links/on" if body == json!({}) => Self::Policy(Some(true)),
            "/v1/links/off" if body == json!({}) => Self::Policy(Some(false)),
            _ => return Err(StatusCode::BAD_REQUEST),
        })
    }

    fn run(
        self,
        state: DaemonState,
        db: VaporStore,
        host: &str,
        session: Option<&str>,
    ) -> Result<Value, String> {
        let now = DaemonState::now_secs();
        if let Self::Policy(change) = self {
            let policy = match change {
                None => db.reading_enabled(host)?,
                Some(on) => db.set_reading_enabled(host, on)?,
            };
            return Ok(json!({"enabled":policy.is_some()}));
        }
        let subject = self.subject().ok_or("invalid")?;
        if !matches!(
            db.conversation_panel(subject, session, None)?,
            ResultPanel::Ready(_)
        ) {
            return Err("forbidden".into());
        }
        let scope = Scope {
            host: host.to_owned(),
            kind: match subject.kind {
                Kind::Session => "session",
                Kind::Mission => "mission",
            }
            .into(),
            id: subject.id.clone(),
        };
        Ok(match self {
            Self::Choices(_) => {
                let urls = db
                    .reading_enabled(host)?
                    .map(|epoch| state.approval_controls().reading_choices(&scope, epoch))
                    .unwrap_or_default();
                json!({"urls":urls})
            }
            Self::Notes(q) => {
                let mut entries = json!(db.meetings(&q.subject, q.offset)?);
                if let Some(all) = entries.as_array_mut() {
                    for row in all {
                        if let Some(row) = row.as_object_mut() {
                            row.remove("transcript");
                        }
                    }
                }
                json!({"notes":entries})
            }
            Self::Note(q) => json!(db.read_meeting(&q.subject, &q.id)?.ok_or("missing")?),
            Self::SaveNote(q) => json!(db.save_meeting(q, now)?),
            Self::RemoveNote(q) => json!({"removed":db.forget_meeting(&q.subject,&q.id)?}),
            Self::Links(q) => json!({"hits":db.reading_list(&scope,&q.filter)?, "mode":"lexical"}),
            Self::Article(q) => json!(db.reading_read(&scope, &q.id)?.ok_or("missing")?),
            Self::Save(mut q, extract) => {
                if extract {
                    q.item.summary =
                        vapor_library::extract::summary(&q.item.title, &q.item.markdown);
                }
                json!(db.reading_save(&scope, &q.item, session, now)?)
            }
            Self::Edit(q) => {
                json!(db.reading_edit(&scope, &q.id, q.revision, &q.edit, session, now)?)
            }
            Self::Keep(q) => json!(db.reading_keep(&scope, &q.id, q.revision, now)?),
            Self::Forget(q) => {
                db.reading_forget(&scope, &q.id, q.revision)?;
                json!({"removed":true})
            }
            Self::Policy(_) => return Err("invalid".into()),
        })
    }
}

fn storage(reason: String) -> StatusCode {
    match reason.as_str() {
        "invalid" => StatusCode::BAD_REQUEST,
        "forbidden" => StatusCode::FORBIDDEN,
        "missing" | "unavailable" => StatusCode::NOT_FOUND,
        "changed" | "conflict" => StatusCode::CONFLICT,
        "limit" => StatusCode::PAYLOAD_TOO_LARGE,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

pub(super) async fn handle(
    state: &DaemonState,
    guard: &Guard,
    session: Option<String>,
    headers: &HeaderMap,
    path: &str,
    body: Bytes,
) -> Result<Response, StatusCode> {
    let request: Value = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let document_limit = if path == "/v1/notes/save" {
        vapor_proto::panel::NOTE_SAVE_BYTES
    } else {
        2 * 1024 * 1024
    };
    if (path.ends_with("/save") || path.ends_with("/edit"))
        && state
            .checked_document_data(request.clone(), document_limit)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            != request
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let op = Op::parse(path, request, session.is_none())?;
    let host = state.host_id().0.clone();
    if let Some(s) = op.subject() {
        if !s.valid() || s.host_id != host {
            return Err(StatusCode::BAD_REQUEST);
        }
        if s.kind == Kind::Session
            && let Some(actor) = &session
            && state.task_id_for_session(actor).as_ref() != Some(&s.id)
        {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    let expected = session
        .as_ref()
        .map(|s| Writer::Session { session: s.clone() })
        .unwrap_or(Writer::Person);
    if guard.authenticated_writer(headers).ok() != Some(expected.clone()) {
        return Err(StatusCode::FORBIDDEN);
    }
    let db = state
        .vapor_store()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if let Op::Links(search) = &op
        && search.semantic
    {
        if session.is_some() {
            return Err(StatusCode::FORBIDDEN);
        }
        let subject = search.subject.clone();
        let scope = Scope {
            host: host.clone(),
            kind: match subject.kind {
                Kind::Session => "session",
                Kind::Mission => "mission",
            }
            .into(),
            id: subject.id.clone(),
        };
        let authorized = || {
            let db = db.clone();
            let subject = subject.clone();
            async move {
                matches!(
                    crate::blocking::run(move || db.conversation_panel(&subject, None, None)).await,
                    Ok(Ok(ResultPanel::Ready(_)))
                )
            }
        };
        if !authorized().await {
            return Err(StatusCode::FORBIDDEN);
        }
        let hits = super::semantic::search(state, &scope, search.filter.clone())
            .await
            .map_err(storage)?;
        if !authorized().await || guard.authenticated_writer(headers).ok() != Some(expected.clone())
        {
            return Err(StatusCode::FORBIDDEN);
        }
        if let Some(hits) = hits {
            return Ok((
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({"mode":"semantic","hits":hits})),
            )
                .into_response());
        }
    }
    let current = state.clone();
    let result = crate::blocking::run(move || op.run(current, db, &host, session.as_deref()))
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .map_err(storage)?;
    if guard.authenticated_writer(headers).ok() != Some(expected) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)).into_response())
}

#[test]
fn a_session_can_reference_articles_but_cannot_read_meetings_or_grant_capture() {
    let subject = json!({"host_id":"fixture","kind":"session","id":"this"});
    assert!(
        Op::parse(
            "/v1/links/save",
            json!({"subject":subject,"url":"https://example.org/story","title":"Example"}),
            false
        )
        .is_ok()
    );
    for action in [
        "/v1/notes/save",
        "/v1/notes/list",
        "/v1/notes/read",
        "/v1/notes/forget",
        "/v1/links/keep",
        "/v1/links/forget",
        "/v1/links/on",
    ] {
        assert!(matches!(
            Op::parse(action, json!({}), false),
            Err(StatusCode::FORBIDDEN)
        ));
    }
}
