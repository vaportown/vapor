// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Only this host's current signed-in pairing can carry a paired Sessions view.
pub(in crate::relay) mod browser;
pub(crate) mod input;
pub(crate) mod notifications;

use super::{CloudConfig, RelayConfig, cloud_config_path, relay_transport};
use crate::state::DaemonState;
use axum::{body::Bytes, http::StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{ErrorKind, Read},
    path::Path,
    time::Duration,
};
use vapor_proto::{
    fuel_views::{FuelSeries, PAIRED_FUEL_READ_FEATURE, ReadFuelWindow},
    session_views::{paired::*, *},
};

fn trusted_origin(cloud: &CloudConfig) -> bool {
    if cloud.relay_url == PAIRED_ISSUER {
        return true;
    }
    #[cfg(test)]
    {
        // The test build can reach only the existing synthetic workerd fixture. A real
        // sign-in always has a vpt_ credential and cannot enter this branch.
        if matches!(
            (
                cloud.token.as_str(),
                cloud.host_id.as_deref(),
                cloud.device_id.as_deref()
            ),
            ("host-token", Some("mac1"), Some("host-token"))
                | ("second-token", Some("linux2"), Some("second-token"))
        ) {
            return cloud
                .relay_url
                .strip_prefix("http://127.0.0.1:")
                .and_then(|port| port.parse::<u16>().ok())
                .is_some_and(|port| port >= 1024);
        }
    }
    false
}

fn current_config(home: &Path) -> Option<CloudConfig> {
    // This hot path must not wait for a FIFO or allocate according to a file's declared size.
    const MAX_BYTES: u64 = 16 * 1024;
    let path = cloud_config_path(home);
    let file = match vapor_os::private_file::open_regular_below(
        path.parent()?,
        Path::new(path.file_name()?),
    ) {
        Ok(file) => file,
        // Platforms without openat use the fixed settings path and check the opened handle.
        Err(e) if e.kind() == ErrorKind::Unsupported => {
            if !path.symlink_metadata().ok()?.file_type().is_file() {
                return None;
            }
            File::open(&path).ok()?
        }
        Err(_) => return None,
    };
    let info = file.metadata().ok()?;
    if !info.is_file() || info.len() > MAX_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn pairing(state: &DaemonState) -> Option<CloudConfig> {
    let cloud = current_config(&state.effective_home_dir())?;
    (trusted_origin(&cloud)
        && !cloud.token.is_empty()
        && cloud.device_id.as_deref().is_some_and(device_identifier)
        && cloud.host_id.as_deref() == Some(state.host_id().0.as_str()))
    .then_some(cloud)
}

fn same_link(state: &DaemonState, cfg: &RelayConfig, device: Option<&str>) -> bool {
    pairing(state).is_some_and(|p| {
        p.host_id.as_deref() == Some(&cfg.host_id)
            && p.relay_url == cfg.relay_url
            && p.token == cfg.token
            && device.is_none_or(|d| p.device_id.as_deref() == Some(d))
    })
}

pub(super) async fn features(state: &DaemonState, cfg: &RelayConfig) -> Vec<&'static str> {
    let (state, cfg) = (state.clone(), cfg.clone());
    if crate::blocking::run(move || same_link(&state, &cfg, None))
        .await
        .unwrap_or(false)
    {
        let mut features = vec![
            PAIRED_READ_FEATURE,
            PAIRED_SUBSCRIPTIONS_FEATURE,
            PAIRED_FUEL_READ_FEATURE,
            notifications::FEATURE,
            vapor_store::notifications::paired::wire::DECISIONS_FEATURE,
        ];
        if cfg!(feature = "paired-session-input") {
            features.push(vapor_proto::session_input::paired::FEATURE);
        }
        if vapor_os::browser_channel::supported() {
            features.push(BROWSER_VIEW_FEATURE);
        }
        features
    } else {
        vec![]
    }
}

#[derive(Clone, Copy)]
enum Purpose {
    Sessions,
    Fuel,
}

async fn eligible(
    cloud: &CloudConfig,
    id: &str,
    purpose: Purpose,
) -> Option<PairedSessionAudience> {
    let prefix = match purpose {
        Purpose::Sessions => "session-views",
        Purpose::Fuel => "fuel-views",
    };
    let path = format!("/api/relay/v2/{prefix}/recipient?device_id={id}");
    serde_json::from_slice(&current_issuer(cloud, &path, None).await?).ok()
}

/// Only purpose-specific issuer calls constructed by this module enter here. Keep the
/// signed host credential on the configured connection; accept no redirects.
async fn current_issuer(cloud: &CloudConfig, path: &str, body: Option<Vec<u8>>) -> Option<Bytes> {
    if !trusted_origin(cloud) || !path.starts_with("/api/relay/v2/") {
        return None;
    }
    tokio::time::timeout(Duration::from_secs(8), async {
        let origin = cloud.relay_url.parse::<hyper::Uri>().ok()?;
        let (io, _helper) = relay_transport(&cloud.relay_url).await.ok()?;
        let (mut client, connection) = hyper::client::conn::http1::handshake(TokioIo::new(io))
            .await
            .ok()?;
        let (request, data) = match body {
            Some(data) => (
                hyper::Request::post(path).header("content-type", "application/json"),
                Bytes::from(data),
            ),
            None => (hyper::Request::get(path), Bytes::new()),
        };
        let request = request
            .header("host", origin.authority()?.as_str())
            .header("authorization", format!("Bearer {}", cloud.token))
            .header("connection", "close")
            .body(Full::new(data))
            .ok()?;
        let exchange = async {
            let reply = client.send_request(request).await.ok()?;
            if !reply.status().is_success() {
                return None;
            }
            Some(
                Limited::new(reply.into_body(), 2048)
                    .collect()
                    .await
                    .ok()?
                    .to_bytes(),
            )
        };
        tokio::pin!(connection, exchange);
        tokio::select! { result=&mut exchange => result, _=&mut connection => exchange.await }
    })
    .await
    .ok()
    .flatten()
}

pub(crate) struct ConfirmedFuelDevice {
    cloud: CloudConfig,
    target: PairedSessionAudience,
}
impl ConfirmedFuelDevice {
    pub(crate) fn current(&self, state: &DaemonState) -> Option<&PairedSessionAudience> {
        (pairing(state).as_ref() == Some(&self.cloud)).then_some(&self.target)
    }
}

pub(crate) async fn confirm_fuel_device(
    state: &DaemonState,
    host: &str,
    device: &str,
) -> Result<ConfirmedFuelDevice, StatusCode> {
    let (cloud, target) = confirm(state, host, device, Purpose::Fuel).await?;
    Ok(ConfirmedFuelDevice { cloud, target })
}

async fn confirm(
    state: &DaemonState,
    host: &str,
    device: &str,
    purpose: Purpose,
) -> Result<(CloudConfig, PairedSessionAudience), StatusCode> {
    if !device_identifier(device) || host != state.host_id().0 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let s = state.clone();
    let cloud = crate::blocking::run(move || pairing(&s))
        .await
        .ok()
        .flatten()
        .ok_or(StatusCode::FORBIDDEN)?;
    let target = tokio::time::timeout(Duration::from_secs(8), eligible(&cloud, device, purpose))
        .await
        .ok()
        .flatten()
        .ok_or(StatusCode::FORBIDDEN)?;
    if !match purpose {
        Purpose::Sessions => target.valid(),
        Purpose::Fuel => target.valid_for_fuel(),
    } || target.device_id != device
        || target.host_id != host
        || Some(target.host_device_id.as_str()) != cloud.device_id.as_deref()
    {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok((cloud, target))
}

pub(crate) async fn create(
    state: DaemonState,
    d: CreatePairedSessionView,
    lifetime: vapor_store::session_views::paired::PairedViewLifetime,
) -> Result<SessionViewLocator, StatusCode> {
    let (cloud, target) = confirm(&state, &d.host_id, &d.device_id, Purpose::Sessions).await?;
    crate::blocking::run(move || {
        if pairing(&state).as_ref() != Some(&cloud) {
            return None;
        }
        let grant = CreateSessionView {
            host_id: d.host_id,
            project: d.project,
            instance_id: d.instance_id,
        };
        state
            .vapor_store()
            .ok()?
            .create_paired_session_view_with_lifetime(&grant, &target, lifetime)
            .ok()
            .flatten()
    })
    .await
    .ok()
    .flatten()
    .ok_or(StatusCode::FORBIDDEN)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Watch {
    request: SessionViewRequest,
    cursor: String,
}

pub(super) enum Request {
    View(Incoming),
    Notification(notifications::Incoming),
    Input(Box<input::Incoming>),
}

impl Request {
    // Only answers can carry the larger form. Let the view schema select its
    // operations so a new view cannot be missed by a second list in the relay.
    pub(super) fn decode(kind: Option<&str>, text: &str) -> Option<Self> {
        match kind? {
            "paired_session_input"
                if cfg!(feature = "paired-session-input") && text.len() <= 8192 =>
            {
                serde_json::from_str(text).ok().map(Self::Input)
            }
            "paired_notification" if text.len() <= 32 * 1024 => {
                serde_json::from_str(text).ok().map(Self::Notification)
            }
            "rpc_request" => None,
            _ if text.len() <= 8192 => serde_json::from_str(text).ok().map(Self::View),
            _ => None,
        }
    }

    pub(super) async fn answer(self, state: &DaemonState, cfg: &RelayConfig) -> Option<String> {
        match self {
            Self::Input(message) => input::handle(state, cfg, *message).await,
            Self::View(view) => answer(state, cfg, view).await,
            Self::Notification(message) => notifications::handle(state, cfg, message).await,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub(super) enum Incoming {
    #[serde(rename = "fuel_view_read")]
    Fuel {
        request_id: String,
        authority: PairedSessionAudience,
        request: ReadFuelWindow,
    },
    #[serde(rename = "sessions_view_read")]
    Read {
        request_id: String,
        authority: PairedSessionAudience,
        request: SessionViewRequest,
    },
    #[serde(rename = "sessions_view_check")]
    Check {
        request_id: String,
        authority: PairedSessionAudience,
        watches: Vec<Watch>,
    },
}

#[derive(Serialize)]
#[serde(tag = "type")]
enum Outgoing {
    #[serde(rename = "fuel_view_result")]
    Fuel {
        request_id: String,
        series: Option<FuelSeries>,
    },
    #[serde(rename = "sessions_view_result")]
    Result {
        request_id: String,
        result: SessionViewResult,
    },
    #[serde(rename = "sessions_view_changes")]
    Changes {
        request_id: String,
        dirty: Vec<usize>,
    },
}

fn projected(
    state: &DaemonState,
    target: &PairedSessionAudience,
    req: &SessionViewRequest,
    check: &vapor_store::forum_quotes::TextCheck<'_>,
) -> SessionViewResult {
    let Ok(db) = state.vapor_store() else {
        return SessionViewResult::Unavailable;
    };
    let Ok(result) = db.read_paired_session_view(req, target, check) else {
        return SessionViewResult::Unavailable;
    };
    if let SessionViewResult::Snapshot { cursor, .. } = &result
        && db.paired_session_cursor_current(req, target, cursor) != Ok(true)
    {
        return SessionViewResult::Unavailable;
    }
    result
}

/// Evaluate all watches on one current host connection. A caller treats a missing set as all dirty.
fn checked_changes(
    current: impl Fn() -> bool,
    read: impl FnOnce() -> Option<Vec<usize>>,
) -> Option<Vec<usize>> {
    if !current() {
        return None;
    }
    let changed = read()?;
    current().then_some(changed)
}

async fn answer(state: &DaemonState, cfg: &RelayConfig, incoming: Incoming) -> Option<String> {
    let (state, cfg) = (state.clone(), cfg.clone());
    crate::blocking::run(move || {
        let (id, target, valid) = match &incoming {
            Incoming::Fuel {request_id,authority,..} => (request_id,authority,authority.valid_for_fuel()),
            Incoming::Read { request_id, authority, .. }
            | Incoming::Check { request_id, authority, .. } => (request_id, authority, authority.valid()),
        };
        if !device_identifier(id) || !valid || target.host_id != cfg.host_id {
            return None;
        }
        let target = target.clone();
        let link = || same_link(&state, &cfg, Some(&target.host_device_id));
        let result = match incoming {
            Incoming::Fuel { request_id, request, .. } => {
                let series = if request.host_id == target.host_id && link() {
                    crate::session_views::fuel::paired_read(&state,&request,&target).filter(|_|link())
                } else {None};
                Outgoing::Fuel {request_id,series}
            }
            Incoming::Read { request_id, request, .. } => {
                let mut result = SessionViewResult::Unavailable;
                if request.valid() && request.host_id == target.host_id && link() {
                    result = state.with_forum_quote_check(|check| {
                        Ok(projected(&state, &target, &request, check))
                    }).unwrap_or(SessionViewResult::Unavailable);
                    if !link() { result = SessionViewResult::Unavailable; }
                }
                Outgoing::Result { request_id, result }
            }
            Incoming::Check { request_id, watches, .. } => {
                if watches.is_empty() || watches.len() > 8 || watches.iter().any(|w|
                    !w.request.valid() || w.request.host_id != target.host_id || !opaque_id(&w.cursor, "c-")
                ) {
                    return None;
                }
                let all = || (0..watches.len()).collect::<Vec<_>>();
                let dirty = checked_changes(link, || {
                    state.with_forum_quote_check(|check| {
                        let mut dirty = Vec::new();
                        for (i, watch) in watches.iter().enumerate() {
                            let page = projected(&state, &target, &watch.request, check);
                            if !matches!(page, SessionViewResult::Snapshot { cursor, .. } if cursor == watch.cursor) {
                                dirty.push(i);
                            }
                        }
                        Ok(dirty)
                    }).ok()
                }).unwrap_or_else(all);
                Outgoing::Changes { request_id, dirty }
            }
        };
        serde_json::to_string(&result).ok()
    }).await.ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::checked_changes;
    use std::cell::Cell;

    #[test]
    fn batch_losing_its_bound_device_during_projection_cannot_publish_unchanged() {
        let current = Cell::new(true);
        let changes = checked_changes(
            || current.get(),
            || {
                current.set(false);
                Some(vec![])
            },
        );
        assert_eq!(changes, None);
    }
    #[test]
    fn paired_config_rejects_nonregular_and_oversized_sources() {
        let home = tempfile::tempdir().unwrap();
        let path = super::cloud_config_path(home.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(super::current_config(home.path()).is_none());
        std::fs::remove_dir(&path).unwrap();
        let valid = br#"{"relay_url":"https://vapor.town","token":"fixture","host_id":"host","device_id":"device"}"#;
        std::fs::write(&path, valid).unwrap();
        assert!(super::current_config(home.path()).is_some());
        let mut oversized = valid.to_vec();
        oversized.resize(16 * 1024 + 1, b' ');
        std::fs::write(path, oversized).unwrap();
        assert!(super::current_config(home.path()).is_none());
    }
}
