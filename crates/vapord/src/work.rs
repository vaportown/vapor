// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Local work requests. The authenticated conversation selects its own
//! project. Reading a review assignment gives no rights over the owner.

pub(crate) mod delivery;
mod upgrade;

use crate::{DaemonState, http::PrivateJson, prompt_history::Origin, tokens::Writer};
use axum::{
    Extension, Json,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use vapor_core::work::{self, Actor};
use vapor_field::project;
use vapor_proto::{
    TaskState,
    field::valid_id,
    missions::mission_of,
    work::{Action, Card, Edit, Record, Reply, Report, Request, Subject},
};
use vapor_store::{VaporStore, work::WorkConditions};

const DENIED: &str = "Choose work owned by this session or assigned for its review.";
const FOLDER: &str = "Choose a local session or mission in the same project.";

/// [sessions.open] Use the same readers as work show without
/// acknowledging a review or a handoff on their behalf.
pub(crate) fn message_revision(
    state: &DaemonState,
    folder: &str,
    session: Option<&str>,
    id: u64,
) -> Result<u64, String> {
    let db = state
        .vapor_store()
        .map_err(|_| "Vapor could not open work.")?;
    Ok(Scope::open(state, &db, folder, session, None)?
        .read(id)?
        .revision)
}

/// [work.request] Local wrapper reports contain no destination. Derive the
/// session from the scoped credential and its process.
pub(crate) async fn followups(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    peer: Origin,
    PrivateJson(answer): PrivateJson<vapor_proto::work::Answer>,
) -> Result<StatusCode, StatusCode> {
    let Writer::Wrapper { session } = writer else {
        return Err(StatusCode::FORBIDDEN);
    };
    let peer = peer.map(|p| p.0.0);
    crate::blocking::run(move || {
        let (id, _) = crate::home::needs::verified_wrapper(&state, &session, peer)
            .ok_or(StatusCode::FORBIDDEN)?;
        let task = state.get_task(&id).ok_or(StatusCode::GONE)?;
        if mission_of(&task).is_some() || task.session_id.as_ref().is_none_or(|s| s.0 != session) {
            return Err(StatusCode::FORBIDDEN);
        }
        let project = project(&task.cwd).ok_or(StatusCode::CONFLICT)?;
        let private = |s: &str| vapor_search::history::scrub(s) != s;
        if !vapor_core::obligations::valid(&answer)
            || answer
                .items
                .iter()
                .any(|item| private(&item.action) || item.wait.as_deref().is_some_and(private))
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        let db = state
            .vapor_store()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let delivery = state
            .admit_delivery(&id, Some(&session))
            .ok_or(StatusCode::CONFLICT)?;
        let changed = db
            .work_followups(&id, &project, &answer, DaemonState::now_secs())
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        drop(delivery);
        if changed {
            crate::home::touch(&state);
        }
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
}

pub(crate) async fn handle(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    peer: Origin,
    PrivateJson(request): PrivateJson<Request>,
) -> Response {
    let peer = peer.map(|p| p.0.0);
    let answer = crate::blocking::run(move || {
        let (folder, session) = crate::field::caller(&state, &writer, peer, String::new())
            .ok_or_else(|| {
                "Use work from a local terminal or a running Vapor session.".to_owned()
            })?;
        let db = state
            .vapor_store()
            .map_err(|_| "Vapor could not open work.")?;
        let scope = Scope::open(&state, &db, &folder, session.as_deref(), request.owner)?;
        scope.answer(request.action)
    })
    .await;
    match answer {
        // Share the record serializer with the store and Home feed.
        Ok(Ok(reply)) => match serde_json::to_vec(&reply) {
            Ok(body) => (
                [
                    (header::CACHE_CONTROL, "no-store"),
                    (header::CONTENT_TYPE, "application/json"),
                ],
                body,
            )
                .into_response(),
            Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
        Ok(Err(message)) => {
            let status = if message == DENIED || message.starts_with("Use work from") {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::CONFLICT
            };
            (status, Json(serde_json::json!({"error": message}))).into_response()
        }
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

struct Scope<'a> {
    state: &'a DaemonState,
    db: &'a VaporStore,
    actor: Actor<'a>,
    owner: Option<Subject>,
    project: Option<String>,
    both: bool,
}

fn session_folder(state: &DaemonState, id: &str, live: bool) -> Result<String, String> {
    let task = state.get_task(id).ok_or(FOLDER)?;
    if task.host_id.as_ref() != Some(state.host_id())
        || live
            && (task.session_id.is_none()
                || !matches!(
                    task.state,
                    TaskState::Working | TaskState::Waiting | TaskState::Idle
                ))
    {
        return Err(FOLDER.into());
    }
    Ok(task.cwd)
}

impl<'a> Scope<'a> {
    fn open(
        state: &'a DaemonState,
        db: &'a VaporStore,
        folder: &str,
        session: Option<&'a str>,
        selected: Option<Subject>,
    ) -> Result<Self, String> {
        let Some(id) = session else {
            return Ok(Self {
                state,
                db,
                actor: Actor::Person,
                owner: selected,
                project: None,
                both: false,
            });
        };
        let task = state.get_task(id).ok_or(DENIED)?;
        let own = Subject::Session(id.into());
        let mission = mission_of(&task).map(|(id, _)| Subject::Mission(id.into()));
        let both = selected.is_none() && mission.is_some();
        let owner = match selected {
            Some(s) if s == own || mission.as_ref() == Some(&s) => s,
            Some(_) => return Err(DENIED.into()),
            None => mission.unwrap_or(own),
        };
        Ok(Self {
            state,
            db,
            actor: Actor::Session(id),
            owner: Some(owner),
            both,
            project: Some(project(folder).ok_or(FOLDER)?),
        })
    }

    fn folder(&self, owner: &Subject, live: bool) -> Result<String, String> {
        match owner {
            Subject::Session(id) => session_folder(self.state, id, live),
            Subject::Mission(id) => Ok(self.db.mission_record(id)?.ok_or(FOLDER)?.folder),
        }
    }

    fn same_project(&self, owner: &Subject, expected: &str, live: bool) -> Result<String, String> {
        let folder = self.folder(owner, live)?;
        if project(&folder).as_deref() != Some(expected) {
            return Err(FOLDER.into());
        }
        Ok(folder)
    }

    fn reviewer(&self, record: &Record) -> bool {
        matches!(self.actor, Actor::Session(id) if record.target.as_ref().is_some_and(|t| t.reviewer == id))
    }

    fn allowed(&self, record: &Record) -> bool {
        self.project.as_ref().is_none_or(|p| p == &record.project)
            && (self
                .owner
                .as_ref()
                .is_none_or(|owner| owner == &record.owner)
                || (self.both
                    && matches!(self.actor, Actor::Session(id) if record.owner==Subject::Session(id.into())))
                || self.reviewer(record))
    }

    fn read(&self, id: u64) -> Result<Record, String> {
        if valid_id(id)
            && let Ok(record) = self.db.work_get(id)
            && self.allowed(&record)
        {
            return Ok(record);
        }
        Err(DENIED.into())
    }

    fn change(&self, id: u64, revision: u64, edit: &Edit) -> Result<Record, String> {
        // A successful transfer changes the selection. Let the store recognize
        // a person's identical retry even if the old owner was selected.
        let record = match self.read(id) {
            Ok(r) => r,
            Err(_)
                if matches!(self.actor, Actor::Person)
                    && matches!(edit, Edit::Transfer { .. })
                    && valid_id(id) =>
            {
                let r = self.db.work_get(id)?;
                if revision >= r.revision {
                    return Err(DENIED.into());
                }
                r
            }
            Err(e) => return Err(e),
        };
        if !valid_id(revision) || self.reviewer(&record) != matches!(edit, Edit::Review { .. }) {
            return Err(DENIED.into());
        }
        if revision > record.revision {
            return Err("The request changed. Read it again.".into());
        }
        work::validate(edit)?;
        let mut pins = Vec::new();
        let mut job = String::new();
        let mut fence = None;
        let mut destination = None;
        // An identical retry must be readable even after its inputs changed.
        // A future revision may never become valid while this call is preparing.
        if record.revision == revision {
            match edit {
                Edit::Upgrade { change } => job = self.upgrade(&record, change)?,
                Edit::Transfer { to } if matches!(self.actor, Actor::Person) => {
                    destination = Some(self.same_project(to, &record.project, true)?);
                }
                Edit::Require { checks }
                    if matches!(self.actor, Actor::Person) && !checks.is_empty() =>
                {
                    let folder = self.same_project(&record.owner, &record.project, false)?;
                    pins = vapor_field::pin_checks(&folder, checks)?;
                }
                Edit::Target { reviewer, url, .. } => {
                    self.same_project(&Subject::Session(reviewer.clone()), &record.project, true)?;
                    if let (Some(url), Actor::Session(id)) = (url, self.actor)
                        && record.target.as_ref().and_then(|t| t.url.as_ref()) != Some(url)
                        && !self
                            .db
                            .landings_of(&self.state.host_id().0, id, 128)?
                            .iter()
                            .any(|row| &row.url == url)
                    {
                        return Err(
                            "Watch this pull request from the authoring session first.".into()
                        );
                    }
                }
                Edit::Finish { .. } if !record.checks.is_empty() => {
                    let folder = self.same_project(&record.owner, &record.project, false)?;
                    fence = Some(vapor_field::check_fence(self.db, &folder, &record.checks)?);
                }
                _ => {}
            }
        }
        let recipient = delivery::recipient(self, &record, revision, edit)?;
        let _delivery = recipient
            .as_ref()
            .map(|r| {
                self.state
                    .admit_delivery(&r.session, Some(&r.wrapper))
                    .ok_or(FOLDER)
            })
            .transpose()?;
        self.db.work_change_with_delivery(
            id,
            revision,
            &self.actor.name(),
            edit,
            DaemonState::now_secs(),
            fence.as_ref(),
            destination.as_deref(),
            recipient.as_ref(),
            |current| {
                if current.revision != record.revision || current.owner != record.owner {
                    return Err("The request changed. Read it again.".into());
                }
                work::update_at(
                    current,
                    self.actor,
                    edit,
                    &pins,
                    DaemonState::now_secs(),
                    &job,
                )
            },
        )
    }

    fn answer(&self, action: Action) -> Result<Reply, String> {
        let opening = matches!(action, Action::Show { .. });
        let list = matches!(
            action,
            Action::List | Action::Find { .. } | Action::Share { .. }
        );
        let through = match action {
            Action::Show {
                before: Some(n), ..
            } if valid_id(n) => n - 1,
            Action::Show {
                before: Some(_), ..
            } => return Err("Give a positive revision.".into()),
            _ => u64::MAX,
        };
        let writing = matches!(action, Action::Start { .. } | Action::Change { .. });
        let project_for = |folder: &str| {
            self.project
                .clone()
                .or_else(|| project(folder))
                .ok_or_else(|| FOLDER.to_string())
        };
        if writing
            && vapor_store::scrub_text_secrets(&serde_json::to_string(&action).map_err(|_| DENIED)?)
                .1
                > 0
        {
            return Err("Leave private values out of shared records.".into());
        }
        let records = match action {
            Action::Stats { folder, days } => {
                if !matches!(self.actor, Actor::Person) {
                    return Err(DENIED.into());
                }
                return Ok(Reply {
                    items: vec![],
                    flow: Some(self.db.work_flow(
                        &project_for(&folder)?,
                        self.owner.as_ref(),
                        DaemonState::now_secs(),
                        days,
                    )?),
                });
            }
            Action::Share { id } => {
                if !matches!(self.actor, Actor::Person) {
                    return Err(DENIED.into());
                }
                vec![self.read(id)?]
            }
            Action::Find {
                key,
                folder,
                before,
            } => {
                work::lookup(&key)?;
                if before.is_some_and(|n| !valid_id(n)) {
                    return Err("Give a positive request number.".into());
                }
                let project = project_for(&folder)?;
                let reviewer = match self.actor {
                    Actor::Session(id) => Some(id),
                    Actor::Person => None,
                };
                let mut rows =
                    self.db
                        .work_find(&project, self.owner.as_ref(), &key, before, reviewer)?;
                if let Actor::Session(id) = self.actor
                    && self.both
                {
                    rows.extend(self.db.work_find(
                        &project,
                        Some(&Subject::Session(id.into())),
                        &key,
                        before,
                        reviewer,
                    )?);
                    rows.sort_by_key(|r| std::cmp::Reverse(r.id));
                    rows.truncate(32);
                }
                rows.retain(|r| self.allowed(r) && !self.reviewer(r));
                rows
            }
            Action::List => {
                let mut rows = self.db.work_list(self.owner.as_ref())?;
                if let (Actor::Session(id), Some(Subject::Mission(_))) = (self.actor, &self.owner) {
                    let assigned = self.db.work_list(Some(&Subject::Session(id.into())))?;
                    rows.extend(assigned.into_iter().filter(|r| {
                        (self.both || self.reviewer(r)) && self.owner.as_ref() != Some(&r.owner)
                    }));
                    rows.sort_by_key(|r| r.id);
                }
                rows.retain(|r| self.allowed(r));
                rows
            }
            Action::Show { id, .. } => vec![self.read(id)?],
            Action::Start {
                key,
                title,
                next,
                until,
            } => {
                work::start(&key, &title, &next)?;
                let owner = self
                    .owner
                    .as_ref()
                    .ok_or("Choose --session ID or --mission ID to start work.")?;
                let folder = self.folder(owner, true)?;
                let project = project(&folder).ok_or(FOLDER)?;
                if self.project.as_ref().is_some_and(|p| p != &project) {
                    return Err(FOLDER.into());
                }
                let _delivery = match owner {
                    Subject::Session(id) => {
                        Some(self.state.admit_delivery(id, None).ok_or(FOLDER)?)
                    }
                    Subject::Mission(_) => None,
                };
                vec![self.db.work_start_until(
                    owner,
                    &project,
                    &key,
                    &title,
                    &next,
                    DaemonState::now_secs(),
                    &folder,
                    until,
                )?]
            }
            Action::Change { id, revision, edit } => vec![self.change(id, revision, &edit)?],
        };
        if writing {
            crate::home::touch(self.state);
            self.state.mission_wake().notify_one();
        }
        if !matches!(self.actor, Actor::Person) && records.iter().any(|r| !self.allowed(r)) {
            return Err(DENIED.into());
        }
        let records = if list {
            self.db.work_summaries(records)?
        } else {
            records
                .into_iter()
                .map(|record| {
                    let checks = if self.reviewer(&record) {
                        WorkConditions::default()
                    } else {
                        self.db.work_conditions(&record)
                    };
                    (record, checks)
                })
                .collect()
        };
        let mut items = Vec::new();
        for (mut record, checks) in records {
            let delivery = if opening || !list {
                delivery::reports(self, &record, opening)?
            } else {
                Vec::new()
            };
            let mut history = Vec::new();
            let mut blockers;
            if self.reviewer(&record) {
                // A review is only a commit, the question, and a verdict.
                // Do not share the owner's notes, receipts, or other conditions.
                record.key.clear();
                record.origin = record.owner.clone();
                record.next = if record.target.as_ref().is_some_and(|t| t.review.is_some()) {
                    "Review recorded. The owner has the finding.".into()
                } else {
                    "Review this commit and report your finding.".into()
                };
                record.merge_commit = None;
                record.pending = None;
                record.upgrade = None;
                record.hold = None;
                record.wait = None;
                record.dependencies.clear();
                record.checks.clear();
                if record.result.is_some() {
                    record.result = Some("Finished".into());
                }
                blockers = work::blockers(&record);
            } else {
                blockers = conditions(&record, checks);
                if !list {
                    history = self
                        .db
                        .work_history(record.id, through.min(record.revision))?;
                    if record.open() && !record.checks.is_empty() {
                        let check = self
                            .same_project(&record.owner, &record.project, false)
                            .and_then(|folder| {
                                vapor_field::check_fence(self.db, &folder, &record.checks)
                            })
                            .and_then(|f| self.db.work_fence(&record, &f));
                        if let Err(reason) = check {
                            blockers.push(reason);
                        }
                    }
                }
            }
            if record.upgrade.is_some() {
                use sha2::{Digest, Sha256};
                record.project = format!("{:x}", Sha256::digest(record.project.as_bytes()));
            } else {
                record.project.clear();
            }
            let card = work::card_at(&record, &blockers, DaemonState::now_secs());
            items.push(Report {
                delivery,
                record,
                card,
                blockers,
                history,
            });
        }
        Ok(Reply { items, flow: None })
    }
}

fn conditions(record: &Record, checks: WorkConditions) -> Vec<String> {
    let mut reasons = work::blockers_at(record, DaemonState::now_secs());
    for dep in checks.changed {
        reasons.push(format!(
            "Read the current Field decision for {} before relying on #{}.",
            dep.topic, dep.number
        ));
    }
    if let Some(hint) = checks.evidence {
        reasons.push(match hint {
            Ok(()) => format!("Verify the worktree with vapor work show {}.", record.id),
            Err(reason) => reason,
        });
    }
    if let Some(message) = checks.landing_error {
        reasons.push(message);
    }
    reasons
}

/// The screen never runs Git or a replay. Detailed reads check the worktree.
pub(crate) fn cards(state: &DaemonState) -> Option<Vec<Card>> {
    let overview = state.vapor_store().ok()?.work_overview().ok()?;
    Some(
        overview
            .into_iter()
            .map(|(r, checks)| work::card_at(&r, &conditions(&r, checks), DaemonState::now_secs()))
            .collect(),
    )
}

#[cfg(test)]
mod tests;
