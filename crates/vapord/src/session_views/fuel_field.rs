// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    DaemonState, Error, Json, RawValue, Response, Router, State, StatusCode, Uri, decode, reply,
};
use axum::{extract::DefaultBodyLimit, response::IntoResponse, routing::post};
use vapor_store::fuel_field::*;

pub(super) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/field/fuel-marks/prepare", post(action))
        .route("/field/fuel-marks/save", post(action))
        .route("/field/fuel-marks/status", post(action))
        .route("/field/fuel-marks/forget", post(action))
        .route("/field/fuel-marks/search", post(action))
        .layer(DefaultBodyLimit::max(16384))
}

async fn action(
    State(state): State<DaemonState>,
    uri: Uri,
    Json(body): Json<Box<RawValue>>,
) -> Result<Response, Error> {
    crate::blocking::run(move || {
        let database = |host: &str| {
            if state.host_id().0 != host {
                return Err(StatusCode::NOT_FOUND);
            }
            state
                .vapor_store()
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
        };
        match uri.path().rsplit('/').next() {
            Some("prepare") => {
                let s: FieldFuelSelection = decode(&body)?;
                if !s.valid() {
                    return Err(StatusCode::UNPROCESSABLE_ENTITY);
                }
                let db = database(&s.source.host_id)?;
                reply(
                    state.with_forum_quote_check(|check| db.prepare_field_fuel(s, check)),
                    StatusCode::CONFLICT,
                )
            }
            Some("search") => {
                let s: FieldFuelSearch = decode(&body)?;
                if !s.valid() {
                    return Err(StatusCode::UNPROCESSABLE_ENTITY);
                }
                let db = database(&s.host_id)?;
                reply(
                    state.with_forum_quote_check(|check| db.search_field_fuel(&s, check)),
                    StatusCode::NOT_FOUND,
                )
            }
            Some("save") => {
                let s: SaveFieldFuel = decode(&body)?;
                if !s.valid() {
                    return Err(StatusCode::UNPROCESSABLE_ENTITY);
                }
                let db = database(&s.host_id)?;
                let status = state
                    .with_forum_quote_check(|check| {
                        db.field_fuel_state(&s.host_id, &s.request_id, Some(&s.receipt), check)
                    })
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                if status != FieldFuelState::Saved {
                    return Err(StatusCode::CONFLICT);
                }
                Ok(Json(FieldFuelStatus { state: status }).into_response())
            }
            Some(op @ ("status" | "forget")) => {
                let s: FieldFuelKey = decode(&body)?;
                if !s.valid() {
                    return Err(StatusCode::UNPROCESSABLE_ENTITY);
                }
                let db = database(&s.host_id)?;
                let status = if op == "status" {
                    state
                        .with_forum_quote_check(|check| {
                            db.field_fuel_state(&s.host_id, &s.request_id, None, check)
                        })
                        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
                } else {
                    if !db
                        .forget_field_fuel(&s.host_id, &s.request_id)
                        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
                    {
                        return Err(StatusCode::NOT_FOUND);
                    }
                    FieldFuelState::Unavailable
                };
                Ok(Json(FieldFuelStatus { state: status }).into_response())
            }
            _ => Err(StatusCode::NOT_FOUND),
        }
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
}
