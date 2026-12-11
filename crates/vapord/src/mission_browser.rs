// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use axum::body::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{net::Ipv4Addr, time::Duration};
use vapor_store::{VaporStore, mission_effects::browser::BrowserDispatch};

pub(super) async fn run(db: VaporStore, call: BrowserDispatch) -> Result<bool, String> {
    let port = match std::env::var("VAPOR_MISSION_BROWSER_PORT") {
        Ok(value) => value.parse::<u16>().ok().filter(|p| *p != 0),
        Err(std::env::VarError::NotPresent) => Some(7846),
        Err(_) => None,
    };
    let receipt = match port {
        Some(port) => tokio::time::timeout(Duration::from_secs(4), rpc(port, &call))
            .await
            .ok()
            .flatten(),
        None => refused_before_execution(&call, "browser_unavailable"),
    };
    crate::blocking::run(move || {
        db.finish_browser_read(&call, receipt.as_ref(), crate::DaemonState::now_secs())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Refusal of an observation cannot establish what happened on the original call.
fn refused_before_execution(call: &BrowserDispatch, reason: &'static str) -> Option<Value> {
    (!call.recover).then(|| json!({"key":call.key,"state":"failed","reason":reason}))
}

/// The request cannot choose an endpoint, redirect, command, or header.
async fn rpc(port: u16, call: &BrowserDispatch) -> Option<Value> {
    let Ok(stream) = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await else {
        return refused_before_execution(call, "browser_unavailable");
    };
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .ok()?;
    crate::spawn_background(async move {
        let _ = connection.await;
    });
    let mut request = hyper::Request::post("/rpc");
    if let Ok(token) = std::env::var("VAPOR_BROWSER_TOKEN") {
        request = request.header("authorization", format!("Bearer {}", token.trim()));
    }
    let payload =
        json!({"browserRead":{"key":call.key,"request":call.request,"recover":call.recover}});
    let request = request
        .header("host", format!("127.0.0.1:{port}"))
        .header("content-type", "application/json")
        .header("connection", "close")
        .body(Full::new(Bytes::from(serde_json::to_vec(&payload).ok()?)))
        .ok()?;
    let response = sender.send_request(request).await.ok()?;
    let status = response.status();
    if matches!(status.as_u16(), 401 | 403) {
        return refused_before_execution(call, "grant");
    }
    let bytes = Limited::new(response.into_body(), 24 * 1024)
        .collect()
        .await
        .ok()?
        .to_bytes();
    let response: Value = serde_json::from_slice(&bytes).ok()?;
    // Older browser builds reject an unknown Swift enum case before entering the dispatcher.
    if status.as_u16() == 400
        && response["ok"] == false
        && response["error"]
            .as_str()
            .is_some_and(|s| s.starts_with("Invalid DaemonCommand JSON:"))
    {
        return refused_before_execution(call, "not_built");
    }
    (status.is_success() && response["ok"] == true).then(|| response["data"].clone())
}
