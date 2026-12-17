// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A tab is a pointer, never permission to read an item. Only the local
//! person can recover a saved note after its original session disappears.
use super::*;
use serde::Deserialize;
use serde_json::{Value, json};
use vapor_store::{
    VaporStore,
    meeting_notes::{Meeting, SavedMeeting},
    reading::{Edit, Filter, Save, Scope},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    subject: Subject,
    #[serde(default)]
    private: bool,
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
struct Library {
    host_id: String,
    #[serde(default)]
    offset: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyReview {
    host_id: String,
    revision: Option<u64>,
    scope: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersonalNote {
    subject: Subject,
    id: String,
    title: String,
    source: String,
    body: String,
}

fn note_index(entries: Vec<SavedMeeting>) -> Value {
    let mut entries = json!(entries);
    if let Some(all) = entries.as_array_mut() {
        for row in all {
            if let Some(row) = row.as_object_mut() {
                row.remove("transcript");
            }
        }
    }
    json!({"notes":entries})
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
    Library(Library),
    Notes(Listing),
    Choices(Listing),
    Note(Locate),
    SaveNote(Meeting),
    Personal(PersonalNote),
    RemoveNote(Locate),
    Links(Find),
    Article(Locate),
    Save(Link, bool),
    Edit(Update),
    Keep(Change),
    Forget(Change),
    Policy(Option<bool>),
    PanelPolicy(PolicyReview, Option<bool>),
}
impl Op {
    fn subject(&self) -> Option<&Subject> {
        Some(match self {
            Self::Notes(v) | Self::Choices(v) => &v.subject,
            Self::Note(v) | Self::RemoveNote(v) | Self::Article(v) => &v.subject,
            Self::SaveNote(v) => &v.subject,
            Self::Personal(v) => &v.subject,
            Self::Links(v) => &v.subject,
            Self::Save(v, _) => &v.subject,
            Self::Edit(v) => &v.subject,
            Self::Keep(v) | Self::Forget(v) => &v.subject,
            Self::Policy(_) | Self::PanelPolicy(..) | Self::Library(_) => return None,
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
            "/v1/notes/library" => Self::Library(decode(body)?),
            "/v1/notes/list" => Self::Notes(decode(body)?),
            "/v1/notes/read" => Self::Note(decode(body)?),
            // A human-authored note has an explicit body. Never infer
            // authorship from a transcript without recording metadata.
            "/v1/notes/save" if body.get("body").is_some() => Self::Personal(decode(body)?),
            "/v1/notes/save" => Self::SaveNote(decode(body)?),
            "/v1/notes/forget" => Self::RemoveNote(decode(body)?),
            "/v1/links/keep" => Self::Keep(decode(body)?),
            "/v1/links/forget" => Self::Forget(decode(body)?),
            "/v1/links/status" | "/v1/links/on" | "/v1/links/off" => {
                let change = match path {
                    "/v1/links/on" => Some(true),
                    "/v1/links/off" => Some(false),
                    _ => None,
                };
                if body == json!({}) {
                    Self::Policy(change)
                } else {
                    let review: PolicyReview = decode(body)?;
                    if change.is_some() != review.revision.is_some()
                        || review.scope.as_deref().is_some_and(|s| s != "writing")
                    {
                        return Err(StatusCode::BAD_REQUEST);
                    }
                    Self::PanelPolicy(review, change)
                }
            }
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
        if let Self::PanelPolicy(review, change) = self {
            if session.is_some() || review.host_id != host {
                return Err("forbidden".into());
            }
            let policy = match change {
                None => db.reading_policy(host)?,
                Some(on) if review.scope.is_some() => {
                    db.change_writing_policy(host, on, review.revision.ok_or("invalid")?)?
                }
                Some(on) => db.change_reading_policy(host, on, review.revision)?,
            };
            let mut receipt =
                json!({"host_id":host,"enabled":policy.enabled,"revision":policy.revision});
            if review.scope.is_some() {
                receipt["scope"] = json!(if policy.writing {
                    "writing"
                } else if policy.enabled {
                    "replies"
                } else {
                    "off"
                });
            }
            return Ok(receipt);
        }
        if let Self::Policy(change) = self {
            let policy = match change {
                None => db.reading_enabled(host)?,
                Some(on) => db.set_reading_enabled(host, on)?,
            };
            return Ok(json!({"enabled":policy.is_some()}));
        }
        // spec[impl writing.meeting.recovery]
        // Reads and removals keep the exact original host, session and note ID.
        // A save, session list or pin still needs a live conversation binding.
        if let Self::Library(q) = self {
            if session.is_some() {
                return Err("forbidden".into());
            }
            if q.host_id != host {
                return Err("invalid".into());
            }
            return Ok(note_index(db.meeting_library(host, q.offset)?));
        }
        let subject = self.subject().ok_or("invalid")?;
        if matches!(self, Self::Note(_) | Self::RemoveNote(_)) {
            if session.is_some() || subject.host_id != host {
                return Err("forbidden".into());
            }
        } else if !matches!(
            db.conversation_panel(subject, session, None)?,
            ResultPanel::Ready(_)
        ) {
            return Err("forbidden".into());
        }
        let mut scope = Scope {
            host: host.to_owned(),
            kind: match subject.kind {
                Kind::Session => "session",
                Kind::Mission => "mission",
            }
            .into(),
            id: subject.id.clone(),
        };
        // Private note addresses never resolve in an agent's session or a Mission,
        // even when an item ID appears in a shared tab. Check the narrow scope first.
        let private_scope = || Scope {
            kind: "note".into(),
            ..scope.clone()
        };
        if session.is_none() && scope.kind == "session" {
            let id = match &self {
                Self::Article(q) => Some(&q.id),
                Self::Edit(q) => Some(&q.id),
                Self::Forget(q) => Some(&q.id),
                _ => None,
            };
            if let Some(id) = id
                && db.reading_read(&private_scope(), id)?.is_some()
            {
                scope.kind = "note".into();
            }
        }
        Ok(match self {
            Self::Choices(_) => {
                let mut urls = Vec::new();
                let mut private = Vec::new();
                if scope.kind == "session"
                    && let Some(epoch) = db.reading_enabled(host)?
                {
                    urls = state.approval_controls().reading_choices(&scope, epoch);
                    urls.extend(state.writing_choices().urls(&scope, epoch));
                    let mut seen = std::collections::HashSet::new();
                    urls.retain(|url| seen.insert(url.clone()));
                    // Keep each selection within the reader response limit.
                    urls.truncate(256);
                    scope.kind = "note".into();
                    private = state.writing_choices().urls(&scope, epoch);
                    private.truncate(256);
                }
                if private.is_empty() {
                    json!({"urls":urls})
                } else {
                    json!({"urls":urls,"private_urls":private})
                }
            }
            Self::Notes(q) => note_index(db.meetings(&q.subject, q.offset)?),
            Self::Note(q) => json!(db.read_meeting(&q.subject, &q.id)?.ok_or("missing")?),
            Self::SaveNote(q) => json!(db.save_meeting(q, now)?),
            Self::Personal(q) => {
                if session.is_some() || scope.kind != "session" {
                    return Err("forbidden".into());
                }
                let pending = crate::writing_links::Pending::prepare(
                    &db,
                    host,
                    &q.body,
                    vapor_library::capture::Source::NoteByPerson,
                );
                let (saved, inserted) = db.save_note(
                    Meeting {
                        subject: q.subject,
                        id: q.id,
                        title: q.title,
                        transcript: q.body,
                        source: q.source,
                        started_at: None,
                        duration_secs: None,
                    },
                    now,
                    true,
                )?;
                if inserted && let Some(pending) = pending {
                    scope.kind = "note".into();
                    pending.save(&db, &state, scope);
                }
                json!(saved)
            }
            Self::RemoveNote(q) => json!({"removed":db.forget_meeting(&q.subject,&q.id)?}),
            Self::Links(q) => {
                let hits = if session.is_none() {
                    db.personal_readings(&scope, &q.filter)?
                } else {
                    db.reading_list(&scope, &q.filter)?
                };
                json!({"hits":hits, "mode":"lexical"})
            }
            Self::Article(q) => json!(db.reading_read(&scope, &q.id)?.ok_or("missing")?),
            Self::Save(mut q, extract) => {
                if q.private {
                    if session.is_some() || scope.kind != "session" {
                        return Err("forbidden".into());
                    }
                    scope.kind = "note".into();
                }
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
            Self::Policy(_) | Self::PanelPolicy(..) | Self::Library(_) => {
                return Err("invalid".into());
            }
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
fn link_preference_is_local_revision_bound_and_preserves_existing_callers() {
    let db = VaporStore::open_in_memory("fixture").unwrap();
    let state = DaemonState::new(Default::default(), None, None);
    let run = |path: &str, body: Value| {
        Op::parse(path, body, true)
            .unwrap()
            .run(state.clone(), db.clone(), "fixture", None)
    };
    let status = "/v1/links/status";
    let on = "/v1/links/on";
    let off = "/v1/links/off";
    let read = || run(status, json!({"host_id":"fixture"})).unwrap();
    let write = |path, revision: u64| run(path, json!({"host_id":"fixture","revision":revision}));
    for path in [on, off, status] {
        assert!(Op::parse(path, json!({"host_id":"fixture"}), false).is_err());
        assert!(Op::parse(path, json!({}), false).is_err());
    }
    assert!(Op::parse(on, json!({"host_id":"fixture"}), true).is_err());
    assert!(run(status, json!({"host_id":"other"})).is_err());
    assert!(run(on, json!({"host_id":"other","revision":0})).is_err());
    assert_eq!(
        read(),
        json!({"host_id":"fixture","enabled":false,"revision":0})
    );
    assert_eq!(
        write(on, 0).unwrap(),
        json!({"host_id":"fixture","enabled":true,"revision":1})
    );
    assert_eq!(run(status, json!({})).unwrap(), json!({"enabled":true}));
    assert_eq!(run(off, json!({})).unwrap(), json!({"enabled":false}));
    assert!(write(on, 0).is_err());
    assert_eq!(
        read(),
        json!({"host_id":"fixture","enabled":false,"revision":2})
    );
    assert_eq!(run(on, json!({})).unwrap(), json!({"enabled":true}));
    assert!(write(off, 1).is_err());
    assert_eq!(
        write(off, 3).unwrap(),
        json!({"host_id":"fixture","enabled":false,"revision":4})
    );
    assert_eq!(db.reading_enabled("fixture").unwrap(), None);
}

#[test]
// spec[verify writing.meeting.recovery]
fn only_the_local_person_can_recover_a_note_without_its_destination() {
    let db = VaporStore::open_in_memory("fixture").unwrap();
    let subject = Subject {
        host_id: "fixture".into(),
        kind: Kind::Session,
        id: "removed".into(),
    };
    let note = Meeting {
        subject: subject.clone(),
        id: "11111111-2222-3333-4444-555555555555".into(),
        title: "Design".into(),
        source: "mac".into(),
        started_at: Some(10),
        duration_secs: Some(9),
        transcript: "Private meeting".into(),
    };
    let saved = db.save_meeting(note.clone(), 19).unwrap();
    let state = DaemonState::new(Default::default(), None, None);
    let run = |op: Op, actor: Option<&str>| op.run(state.clone(), db.clone(), "fixture", actor);
    let locate = || Locate {
        subject: subject.clone(),
        id: note.id.clone(),
    };
    let index = |host: &str| Op::parse("/v1/notes/library", json!({"host_id":host}), true).unwrap();
    assert!(run(index("elsewhere"), None).is_err());
    assert!(run(index("fixture"), Some("agent")).is_err());
    assert!(run(Op::Note(locate()), Some("agent")).is_err());
    assert!(run(Op::RemoveNote(locate()), Some("agent")).is_err());
    assert!(run(Op::SaveNote(note.clone()), None).is_err());
    let list = run(index("fixture"), None).unwrap();
    assert_eq!(list["notes"][0]["subject"], json!(subject));
    assert!(list["notes"][0].get("transcript").is_none());
    assert!(run(Op::Note(locate()), None).unwrap() == json!(saved));
    assert_eq!(
        run(Op::RemoveNote(locate()), None).unwrap(),
        json!({"removed":true})
    );
    assert_eq!(run(index("fixture"), None).unwrap(), json!({"notes":[]}));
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
        "/v1/notes/library",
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
