// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The daemon's half of Vapor's one screen. `vapor_proto::home` says what travels.
//!
//! Each file here reads one part of the screen and carries out that part's requests. When a
//! part's data changes, its code calls [`touch`]. The feed then reads every part again, once for
//! all open screens, and sends what differs, so no part needs to work out its own changes.
//!
//! Only `recent` and `live` differ. Nobody tells the daemon when a client writes into its own
//! record, so each feed looks for itself, and only at the sessions in view.

pub(crate) mod actions;
pub(crate) mod connections;
pub(crate) mod disk;
mod feed;
pub(crate) mod finish;
mod live;
pub(crate) mod missions;
pub(crate) mod models;
pub(crate) mod needs;
pub(crate) mod pane;
pub(crate) mod projects;
mod recent;
pub(crate) mod reclaim;
mod replies;
pub(crate) mod sessions;
mod snapshot;
pub(crate) mod usage;
pub(crate) mod used;

#[cfg(test)]
mod sync_formal_tests;

pub(crate) use live::sight;
pub(crate) use recent::screen_pids;

use crate::events_v2::Guard;
use crate::state::DaemonState;
use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use std::sync::{Arc, Weak};
use vapor_proto::home::{self as wire, DefaultEdit, Home, HomeReply, HomeRequest, Refusal, Target};

/// Wakes every open feed, and knows what each screen has in view.
#[derive(Debug, Default)]
pub(crate) struct Signal {
    wake: tokio::sync::watch::Sender<u64>,
    /// What the open screens read last. It goes when the last of them closes.
    reading: tokio::sync::Mutex<Weak<feed::Reading>>,
    screen_opened: tokio::sync::Notify,
    projects: std::sync::Mutex<Vec<wire::ProjectMatch>>,
    looks: recent::Looks,
    sights: live::Sights,
    disk: disk::Monitor,
    reclaim: reclaim::Monitor,
    pub(crate) manual: crate::awake::Manual,
    pub(crate) sign_ins: needs::SignIns,
    update: vapor_store::locks::Mutex<wire::Update>,
}

impl Signal {
    pub(crate) fn show_update(&self, next: wire::Update) {
        let mut update = self.update.lock().unwrap();
        if *update != next {
            *update = next;
            drop(update);
            self.wake.send_modify(|n| *n += 1);
        }
    }

    pub(crate) fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.wake.subscribe()
    }
}

/// Something on the screen may have changed. It costs nothing while no screen is open.
pub(crate) fn touch(state: &DaemonState) {
    state.home_signal().wake.send_modify(|n| *n += 1);
}

/// Reads every part. The feed sets the version.
pub(crate) fn read(state: &DaemonState) -> Home {
    use vapor_proto::home::WorkStatus;
    let mut needs = needs::read(state);
    let (groups, sessions, chapters, closed, recently_closed) = sessions::read(state, &needs);
    let missions = missions::read(state, &sessions, &needs);
    needs::with_missions(&mut needs, &missions);
    let now = DaemonState::now_secs();
    let (usage, models, choices) = usage::screen(state, now, state.logins_now(now), &sessions);
    let update = state.home_signal().update.lock().unwrap().clone();
    let (work, work_status) = match crate::work::cards(state) {
        Some(cards) => (cards, WorkStatus::Current),
        None => (Vec::new(), WorkStatus::Unavailable(Vec::new())),
    };
    Home {
        version: 0,
        rex: crate::rex_link::status(state),
        groups,
        fuel: state.used().charts(&missions, &sessions),
        sessions,
        chapters,
        closed,
        recently_closed,
        settings: crate::settings::for_models(state, &models, &choices.personal),
        wake: state.home_signal().manual.read(),
        update,
        needs,
        work,
        work_status,
        missions,
        usage,
        choices,
        models,
        recent: Vec::new(),
        live: Vec::new(),
    }
}

/// Merge these behind `events_v2::guarded_read`, on the local listener only.
pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route(
            "/v1/home/sessions",
            post(snapshot::read).layer(DefaultBodyLimit::max(4096)),
        )
        .route(wire::FEED, get(feed::open))
        .route(
            wire::ACT,
            // A prompt may hold a pasted file.
            post(act).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
}

async fn act(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Option<Extension<ConnectInfo<crate::http::Peer>>>,
    headers: HeaderMap,
    Json(request): Json<HomeRequest>,
) -> Response {
    // A session must never answer its own question or start work as the person.
    let peer = peer.map(|p| p.0.0);
    if let Some(refused) = crate::http::local_person_refusal(&state, &guard, &headers, peer) {
        return refused;
    }
    if matches!(
        &request,
        HomeRequest::StartOpenRouter { .. }
            | HomeRequest::ChangeDefault {
                edit: DefaultEdit::PaidFallback { .. } | DefaultEdit::WeeklyAllowance { .. },
                ..
            }
    ) {
        if matches!(peer, None | Some(crate::http::Peer::Unknown)) {
            return axum::http::StatusCode::FORBIDDEN.into_response();
        }
        let result = match request {
            HomeRequest::StartOpenRouter {
                key,
                prompt,
                choice,
                project,
                review,
            } => {
                actions::start_openrouter(&state, key, prompt, choice, project.map(|p| *p), review)
                    .await
            }
            HomeRequest::ChangeDefault { revision, edit } => {
                models::change_default(&state, revision, edit).await
            }
            _ => unreachable!(),
        };
        return (
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            Json(reply(&state, result)),
        )
            .into_response();
    }
    if matches!(
        &request,
        HomeRequest::ReadAnswer { .. }
            | HomeRequest::Input { .. }
            | HomeRequest::Replies { .. }
            | HomeRequest::Compare { .. }
            | HomeRequest::RequestInfo { .. }
    ) {
        if peer.is_none()
            || matches!(peer, Some(crate::http::Peer::Unknown))
                && matches!(
                    &request,
                    HomeRequest::Replies { .. }
                        | HomeRequest::Compare { .. }
                        | HomeRequest::RequestInfo { .. }
                )
        {
            return axum::http::StatusCode::FORBIDDEN.into_response();
        }
        let result = match request {
            HomeRequest::Replies { action } => reply(&state, replies::act(&state, action).await),
            HomeRequest::Compare { need, seen } => {
                reply(&state, needs::compare(&state, need, seen).await)
            }
            HomeRequest::RequestInfo { need, seen, text } => reply(
                &state,
                needs::request_info(&state, need, seen, text.0).await,
            ),
            HomeRequest::ReadAnswer { need, seen } => {
                reply(&state, needs::read_answer(&state, need, seen).await)
            }
            HomeRequest::Input { action } => {
                crate::session_approval::input::for_screen(state.clone(), action).await
            }
            _ => unreachable!(),
        };
        if let Some(refused) = crate::http::local_person_refusal(&state, &guard, &headers, peer) {
            return refused;
        }
        return (
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            Json(result),
        )
            .into_response();
    }
    if let HomeRequest::ShowNeed {
        group,
        block,
        need,
        seen,
    } = &request
    {
        // [queue.first] Rex checks that this connection belongs to the
        // foreground process of the destination pane.
        let Some(crate::http::Peer::Process(pid)) = peer.map(|p| p.named_by(&headers)) else {
            return Json(HomeReply::Done).into_response();
        };
        let reply = crate::rex_link::show_need(&state, group, block, need, seen, pid).await;
        return Json(reply.unwrap_or(HomeReply::Done)).into_response();
    }
    if let HomeRequest::Look {
        drafts,
        sessions,
        rows,
        detail,
    } = &request
    {
        // The words go only to the screen that asks.
        let screen = peer.map(|peer| peer.named_by(&headers));
        let view = recent::View {
            drafts: drafts.clone(),
            detail: *detail,
            tiles: sessions.clone(),
            rows: rows.clone(),
            count: 0,
        };
        let looks = &state.home_signal().looks;
        if looks.update(screen, view, headers.get("x-vapor-look")) {
            state.used().wake.notify_one();
        }
    }
    Json(carry_out(&state, request).await).into_response()
}

pub(crate) async fn carry_out(state: &DaemonState, request: HomeRequest) -> HomeReply {
    let result = match request {
        // These actions also require the originating connection, checked in act.
        HomeRequest::Input { .. }
        | HomeRequest::Replies { .. }
        | HomeRequest::Compare { .. }
        | HomeRequest::RequestInfo { .. }
        | HomeRequest::ReadAnswer { .. }
        | HomeRequest::StartOpenRouter { .. }
        | HomeRequest::ChangeDefault {
            edit: DefaultEdit::PaidFallback { .. } | DefaultEdit::WeeklyAllowance { .. },
            ..
        } => Err(No::new(Refusal::Failed, "Open this session from Vapor.")),
        HomeRequest::Reclaim { action } => reclaim::act(state, action).await,
        HomeRequest::DiskWatch { action } => disk::act(state, action).await,
        HomeRequest::Start {
            key,
            prompt,
            choice,
            from,
            instead_of,
        } => match choice.target {
            Target::Model(_) | Target::Connection(_) => {
                actions::start(state, key, prompt, choice, from, instead_of, None).await
            }
            Target::Mission if choice.login.is_some() || instead_of.is_some() => {
                Err(connections::changed())
            }
            Target::Mission => missions::start(state, key, prompt, choice.folder).await,
        },
        HomeRequest::StartInProject {
            key,
            prompt,
            choice,
            project,
            instead_of,
        } => match choice.target {
            Target::Model(_) | Target::Connection(_)
                if choice.folder.as_ref() == Some(&project.folder) =>
            {
                actions::start(state, key, prompt, choice, None, instead_of, Some(*project)).await
            }
            _ => Err(projects::changed()),
        },
        HomeRequest::ArchiveSession { session, updated } => {
            finish::archive(state, &session, updated).await
        }
        HomeRequest::Open {
            session,
            from,
            need,
        } => needs::open(state, session, from, need).await,
        HomeRequest::ArchivePane { session, seen } => {
            sessions::archive(state, &session, seen).await
        }
        HomeRequest::Answer { need, seen, given } => needs::answer(state, need, seen, given).await,
        HomeRequest::Later { need } => needs::later(state, need).await,
        HomeRequest::SetWake { from, to } => crate::awake::set(state, from, to).await,
        HomeRequest::ChangeDefault { revision, edit } => {
            models::change_default(state, revision, edit).await
        }
        HomeRequest::SetDefault { choice }
            if matches!(
                choice.target,
                Target::Mission | Target::Model(wire::Family::Local)
            ) =>
        {
            models::set_default(state, choice).await
        }
        // A subscription or connection change needs the reviewed revision.
        HomeRequest::SetDefault { .. } => Err(connections::changed()),
        HomeRequest::Mission { id, act } => missions::act(state, id, act).await,
        HomeRequest::Login { id, act } => usage::act(state, id, act).await,
        HomeRequest::AddLogin { client } => usage::add(state, client).await,
        HomeRequest::FindClosed { words } => sessions::find_closed(state, words).await,
        HomeRequest::Set {
            to,
            quality,
            local_model,
            confirm,
        } => crate::settings::set_choices(state, to, quality, local_model, confirm).await,
        // [`act`] knows which screen asks, so it has done this.
        HomeRequest::Look { .. } | HomeRequest::ShowNeed { .. } => Ok(HomeReply::Done),
        HomeRequest::Show {
            from,
            folder,
            front,
        } => {
            // First, so that the prompt has the folder when the person arrives.
            if let Some(folder) = folder {
                models::typed_in(state, folder);
            }
            crate::rex_link::show(state, from, front).await
        }
        HomeRequest::Run {
            client,
            args,
            folder,
        } => match connections::ordinary(state, &folder).await {
            Ok(()) => crate::rex_link::run(state, client, args, folder).await,
            Err(no) => Err(no),
        },
    };
    reply(state, result)
}

fn reply(state: &DaemonState, result: Reply) -> HomeReply {
    // The configuration may have changed on disk while the person was choosing.
    if matches!(&result, Err(No(Refusal::Changed, _))) {
        touch(state);
    }
    result.unwrap_or_else(|no| HomeReply::Refused {
        why: no.0,
        say: no.1,
    })
}

/// Why nothing happened, and the words to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct No(pub(crate) Refusal, pub(crate) String);

impl No {
    pub(crate) fn new(why: Refusal, say: impl Into<String>) -> Self {
        Self(why, say.into())
    }
}

pub(crate) type Reply = Result<HomeReply, No>;
