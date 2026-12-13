// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{DaemonState, Error, Json, RawValue, Response, Router, State, StatusCode, Uri, decode};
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
                current_answer(
                    || {
                        state
                            .with_forum_quote_check(|check| db.prepare_field_fuel(s.clone(), check))
                    },
                    StatusCode::CONFLICT,
                )
            }
            Some("search") => {
                let s: FieldFuelSearch = decode(&body)?;
                if !s.valid() {
                    return Err(StatusCode::UNPROCESSABLE_ENTITY);
                }
                let db = database(&s.host_id)?;
                current_answer(
                    || state.with_forum_quote_check(|check| db.search_field_fuel(&s, check)),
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
                let current = state
                    .with_forum_quote_check(|check| {
                        db.field_fuel_state(&s.host_id, &s.request_id, None, check)
                    })
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                if status != FieldFuelState::Saved || current != status {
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
                if op == "status" {
                    return current_answer(
                        || {
                            state.with_forum_quote_check(|check| {
                                db.field_fuel_state(&s.host_id, &s.request_id, None, check)
                                    .map(|state| Some(FieldFuelStatus { state }))
                            })
                        },
                        StatusCode::NOT_FOUND,
                    );
                }
                if !db
                    .forget_field_fuel(&s.host_id, &s.request_id)
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
                {
                    return Err(StatusCode::NOT_FOUND);
                }
                Ok(Json(FieldFuelStatus {
                    state: FieldFuelState::Unavailable,
                })
                .into_response())
            }
            _ => Err(StatusCode::NOT_FOUND),
        }
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
}

// Each call reopens the policy and a fresh store snapshot. Return only the
// corroborated current representation; a declined handoff carries no data.
fn current_answer<T: serde::Serialize + PartialEq>(
    mut read: impl FnMut() -> Result<Option<T>, String>,
    missing: Error,
) -> Result<Response, Error> {
    let first = read()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(missing)?;
    let current = read()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(StatusCode::CONFLICT)?;
    if first != current {
        return Err(StatusCode::CONFLICT);
    }
    Ok(Json(current).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_withdrawal_before_handoff_discards_the_original_preview_or_page() {
        let mut observations = [Some("private amount"), None].into_iter();
        let result = current_answer(|| Ok(observations.next().unwrap()), StatusCode::NOT_FOUND);
        assert!(matches!(result, Err(StatusCode::CONFLICT)));
        let mut observations = [Some("prior revision"), Some("new revision")].into_iter();
        let result = current_answer(|| Ok(observations.next().unwrap()), StatusCode::NOT_FOUND);
        assert!(matches!(result, Err(StatusCode::CONFLICT)));
    }
}
