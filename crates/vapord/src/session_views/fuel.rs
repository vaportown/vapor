// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    DaemonState, Error, Json, RawValue, Response, Router, State, StatusCode, Uri, decode, reply,
};
use axum::{extract::DefaultBodyLimit, response::IntoResponse, routing::post};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use vapor_proto::{fuel_views::*, session_views::paired::PairedSessionAudience};

static READERS: Semaphore = Semaphore::const_new(16);
const DEADLINE: Duration = Duration::from_millis(500);

pub(super) fn management() -> Router<DaemonState> {
    Router::new()
        .route("/fuel-views/prepare", post(manage))
        .route("/fuel-views/admit", post(manage))
        .route("/fuel-views/prepare-paired", post(manage))
        .route("/fuel-views/admit-paired", post(manage))
        .route("/fuel-views/revoke", post(manage))
        // 256 exact row/revision pairs fit in this bound.
        .layer(DefaultBodyLimit::max(32 * 1024))
}

async fn manage(
    State(state): State<DaemonState>,
    uri: Uri,
    Json(body): Json<Box<RawValue>>,
) -> Result<Response, Error> {
    let op = uri.path().rsplit('/').next().unwrap_or("");
    if op == "prepare-paired" || op == "admit-paired" {
        enum Review {
            Prepare(ReviewFuelWindow),
            Admit(AdmitFuelWindow),
        }
        let (device, review) = if op == "prepare-paired" {
            let d: FuelRecipient<ReviewFuelWindow> = decode(&body)?;
            (d.device_id, Review::Prepare(d.review))
        } else {
            let d: FuelRecipient<AdmitFuelWindow> = decode(&body)?;
            (d.device_id, Review::Admit(d.review))
        };
        let host = match &review {
            Review::Prepare(d) => &d.host_id,
            Review::Admit(d) => &d.host_id,
        };
        let confirmed = crate::relay::paired::confirm_fuel_device(&state, host, &device).await?;
        return crate::blocking::run(move || {
            let target = confirmed.current(&state).ok_or(StatusCode::FORBIDDEN)?;
            let db = state
                .vapor_store()
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            match review {
                Review::Prepare(d) => {
                    let p = state
                        .with_forum_quote_check(|check| {
                            db.prepare_paired_fuel_window(&d, target, check)
                        })
                        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
                        .ok_or(StatusCode::NOT_FOUND)?;
                    Ok(Json(FuelRecipient {
                        device_id: device,
                        review: p,
                    })
                    .into_response())
                }
                Review::Admit(d) => reply(
                    state.with_forum_quote_check(|check| {
                        db.admit_paired_fuel_window(&d, target, check)
                    }),
                    StatusCode::CONFLICT,
                ),
            }
        })
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    }
    crate::blocking::run(move || {
        let db = state
            .vapor_store()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        match uri.path().rsplit('/').next() {
            Some("prepare") => {
                let d: ReviewFuelWindow = decode(&body)?;
                if d.host_id != state.host_id().0 {
                    return Err(StatusCode::NOT_FOUND);
                }
                reply(
                    state.with_forum_quote_check(|check| db.prepare_fuel_window(&d, check)),
                    StatusCode::NOT_FOUND,
                )
            }
            Some("admit") => {
                let d: AdmitFuelWindow = decode(&body)?;
                if d.host_id != state.host_id().0 {
                    return Err(StatusCode::NOT_FOUND);
                }
                reply(
                    state.with_forum_quote_check(|check| db.admit_fuel_window(&d, check)),
                    StatusCode::CONFLICT,
                )
            }
            Some("revoke") => {
                let d: RevokeFuelWindow = decode(&body)?;
                if d.host_id != state.host_id().0 {
                    return Err(StatusCode::NOT_FOUND);
                }
                let applied = db
                    .revoke_fuel_window(&d)
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                Ok(
                    Json(vapor_proto::session_views::SessionViewApplied { applied })
                        .into_response(),
                )
            }
            _ => Err(StatusCode::NOT_FOUND),
        }
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
}

struct Cancel(Arc<AtomicBool>);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

pub(super) async fn read(
    state: DaemonState,
    token: String,
    request: ReadFuelWindow,
) -> Result<Response, Error> {
    if state.host_id().0 != request.host_id {
        return Err(StatusCode::NOT_FOUND);
    }
    let permit = READERS
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let deadline = Instant::now() + DEADLINE;
    let cancel = Cancel(Arc::new(AtomicBool::new(false)));
    let stop = cancel.0.clone();
    let work = crate::blocking::run(move || {
        let _permit = permit;
        let active = || !stop.load(Ordering::Acquire) && Instant::now() < deadline;
        checked(&state, &request, Source::Local(&token), active).map(|s| Json(s).into_response())
    });
    tokio::time::timeout(DEADLINE, work)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
}

enum Source<'a> {
    Local(&'a str),
    Paired(&'a PairedSessionAudience),
}

pub(crate) fn paired_read(
    state: &DaemonState,
    request: &ReadFuelWindow,
    target: &PairedSessionAudience,
) -> Option<FuelSeries> {
    let _permit = READERS.try_acquire().ok()?;
    let deadline = Instant::now() + DEADLINE;
    checked(state, request, Source::Paired(target), || {
        Instant::now() < deadline
    })
    .ok()
}

fn checked(
    state: &DaemonState,
    request: &ReadFuelWindow,
    source: Source<'_>,
    active: impl Fn() -> bool,
) -> Result<FuelSeries, Error> {
    if !active() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let db = state
        .vapor_store()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    // Release the initial WAL read and reacquire the current disclosure policy before
    // handoff. A withdrawal during computation cannot return a retired aggregate.
    let project = || {
        state.with_forum_quote_check(|policy| {
            let check = |label: &str| {
                if active() {
                    policy(label)
                } else {
                    Err("Fuel read ended".into())
                }
            };
            match &source {
                Source::Local(token) => db.read_fuel_window(request, token, &check),
                Source::Paired(target) => db.read_paired_fuel_window(request, target, &check),
            }
        })
    };
    let first = project()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(StatusCode::NOT_FOUND)?;
    if !active() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let current = project()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(StatusCode::NOT_FOUND)?;
    if first != current || !active() {
        return Err(StatusCode::CONFLICT);
    }
    Ok(current)
}
