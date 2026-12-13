// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Read a reviewed Sessions view without opening the management feed.
use super::{SurfaceError, invalid, runtime, transport};
use futures_util::{SinkExt, StreamExt};
use ring::rand::{SecureRandom, SystemRandom};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio_tungstenite::tungstenite::Message;
use vapor_proto::session_views::{
    MAX_MEMBERS, PAGE_SIZE, PAIRED_AUDIENCE, PAIRED_ISSUER, SessionViewCommand, SessionViewFrame,
    SessionViewLocator, SessionViewProfile, SessionViewQuery, SessionViewRequest,
    SessionViewResult, SessionViewTarget, display_label, identifier, opaque_id, reader_credential,
};

#[cfg(test)]
mod tests;

pub(super) const MAX_FRAME: usize = 64 * 1024;

#[derive(Clone, PartialEq, Eq)]
enum Display {
    Loading,
    Offline,
    Unavailable,
    Page(Arc<SessionViewResult>),
}

impl Display {
    fn json(&self) -> String {
        match self {
            Self::Loading => r#"{"kind":"loading"}"#.into(),
            Self::Offline => r#"{"kind":"offline"}"#.into(),
            Self::Unavailable => r#"{"kind":"unavailable"}"#.into(),
            Self::Page(result) => serde_json::to_string(result.as_ref()).expect("Sessions page"),
        }
    }
}

#[derive(Clone)]
struct PageRequest {
    generation: u64,
    offset: u16,
    cursor: Option<String>,
    locate: Option<SessionViewTarget>,
}

struct Current {
    request: PageRequest,
    display: Display,
    stopped: bool,
}

struct Shared {
    current: Mutex<Current>,
    changed: watch::Sender<()>,
    navigate: watch::Sender<()>,
}

impl Shared {
    fn request(&self) -> PageRequest {
        self.current
            .lock()
            .expect("Sessions reader")
            .request
            .clone()
    }

    fn show(&self, generation: u64, display: Display) -> bool {
        let mut state = self.current.lock().expect("Sessions reader");
        if state.stopped || generation != state.request.generation {
            return false;
        }
        if state.display == display {
            return true;
        }
        if state.request.locate.is_none()
            && let Display::Page(page) = &display
            && let SessionViewResult::Snapshot { offset, cursor, .. } = page.as_ref()
        {
            state.request.offset = *offset;
            state.request.cursor = Some(cursor.clone());
        }
        state.display = display;
        self.changed.send_replace(());
        true
    }

    fn stop(&self) {
        let mut state = self.current.lock().expect("Sessions reader");
        state.stopped = true;
        state.display = Display::Unavailable;
        state.request.cursor = None;
        self.changed.send_replace(());
    }
}

/// Owns the scoped transport for one mounted Sessions view.
#[derive(uniffi::Object)]
pub struct SessionsViewReader {
    shared: Arc<Shared>,
    changes: AsyncMutex<watch::Receiver<()>>,
    stop: watch::Sender<bool>,
}

pub(super) fn valid_device_bearer(device_bearer: &str) -> bool {
    device_bearer.strip_prefix("vpt_").is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

#[uniffi::export]
impl SessionsViewReader {
    #[uniffi::constructor]
    pub fn open(
        endpoint: String,
        profile_json: Vec<u8>,
        mount: String,
    ) -> Result<Arc<Self>, SurfaceError> {
        if profile_json.len() > 4096 {
            return Err(invalid("invalid Sessions reader"));
        }
        let profile: SessionViewProfile = serde_json::from_slice(&profile_json)
            .map_err(|_| invalid("invalid Sessions profile"))?;
        if profile.version != 1 || !reader_credential(&profile.credential) {
            return Err(invalid("invalid Sessions profile"));
        }
        let target =
            transport::Endpoint::view_reader(&endpoint, profile.credential).map_err(invalid)?;
        Self::start(target, mount, profile.host_id, profile.grant_id)
    }

    /// The locator has no credential. Only the issuing Vapor relay receives this device bearer.
    #[uniffi::constructor]
    pub fn open_paired(
        locator_json: Vec<u8>,
        device_bearer: String,
        mount: String,
    ) -> Result<Arc<Self>, SurfaceError> {
        if locator_json.len() > 4096 {
            return Err(invalid("invalid paired Sessions locator"));
        }
        let locator: SessionViewLocator = serde_json::from_slice(&locator_json)
            .map_err(|_| invalid("invalid paired Sessions locator"))?;
        if locator.version != 1
            || locator.issuer != PAIRED_ISSUER
            || locator.audience != PAIRED_AUDIENCE
            || !valid_device_bearer(&device_bearer)
        {
            return Err(invalid("invalid paired Sessions reader"));
        }
        let target =
            transport::Endpoint::new(PAIRED_ISSUER, true, Some(device_bearer)).map_err(invalid)?;
        Self::start(target, mount, locator.host_id, locator.grant_id)
    }

    /// Coalesce updates for a slow renderer. The current grant and page own all returned rows.
    pub async fn next_message(&self) -> Option<String> {
        let mut changes = self.changes.lock().await;
        if self.shared.current.lock().expect("Sessions reader").stopped {
            return None;
        }
        changes.changed().await.ok()?;
        let state = self.shared.current.lock().expect("Sessions reader");
        (!state.stopped).then(|| state.display.json())
    }

    /// Recheck after a renderer changed its navigation while an earlier update was in flight.
    pub fn current_message(&self) -> String {
        self.shared
            .current
            .lock()
            .expect("Sessions reader")
            .display
            .json()
    }

    pub fn page(&self, offset: u16) -> bool {
        self.navigate(offset, None)
    }

    /// Locate an exact saved row within this grant, including after it moves to another page.
    pub fn locate(&self, id: String, revision: String) -> bool {
        if !opaque_id(&id, "r-") || !opaque_id(&revision, "v-") {
            return false;
        }
        self.navigate(0, Some(SessionViewTarget { id, revision }))
    }

    pub fn stop(&self) {
        self.shared.stop();
        self.stop.send_replace(true);
    }
}

impl SessionsViewReader {
    fn start(
        target: transport::Endpoint,
        mount: String,
        host_id: String,
        grant_id: String,
    ) -> Result<Arc<Self>, SurfaceError> {
        let request = SessionViewRequest {
            query: SessionViewQuery::SessionsList,
            host_id,
            grant_id,
            offset: 0,
            cursor: None,
            locate: None,
        };
        if !identifier(&mount) || mount.len() > 40 || !request.valid() {
            return Err(invalid("invalid Sessions reader"));
        }
        let (changed, mut changes) = watch::channel(());
        changes.mark_changed();
        let (navigate, navigation) = watch::channel(());
        let shared = Arc::new(Shared {
            current: Mutex::new(Current {
                request: PageRequest {
                    generation: 0,
                    offset: 0,
                    cursor: None,
                    locate: None,
                },
                display: Display::Loading,
                stopped: false,
            }),
            changed,
            navigate,
        });
        let (stop, mut cancelled) = watch::channel(false);
        let worker = shared.clone();
        runtime()?.spawn(async move {
            tokio::select! {
                biased;
                _ = cancelled.changed() => {},
                _ = coordinate(&target, &request, worker, navigation) => {},
            }
        });
        Ok(Arc::new(Self {
            shared,
            changes: AsyncMutex::new(changes),
            stop,
        }))
    }

    fn navigate(&self, offset: u16, locate: Option<SessionViewTarget>) -> bool {
        let mut state = self.shared.current.lock().expect("Sessions reader");
        let Display::Page(page) = &state.display else {
            return false;
        };
        let SessionViewResult::Snapshot { cursor, total, .. } = page.as_ref() else {
            return false;
        };
        if state.stopped || (offset != 0 && offset >= *total) {
            return false;
        }
        let Some(generation) = state.request.generation.checked_add(1) else {
            return false;
        };
        state.request = PageRequest {
            generation,
            offset,
            cursor: locate.is_none().then(|| cursor.clone()),
            locate,
        };
        state.display = Display::Loading;
        self.shared.changed.send_replace(());
        self.shared.navigate.send_replace(());
        true
    }
}

impl Drop for SessionsViewReader {
    fn drop(&mut self) {
        self.stop();
    }
}

fn for_page(base: &SessionViewRequest, page: &PageRequest) -> SessionViewRequest {
    SessionViewRequest {
        offset: page.offset,
        cursor: page.cursor.clone(),
        locate: page.locate.clone(),
        ..base.clone()
    }
}

fn accept(
    result: &SessionViewResult,
    requested: u16,
    target: Option<&SessionViewTarget>,
    last: Option<&str>,
) -> bool {
    let SessionViewResult::Snapshot {
        cursor,
        previous,
        offset,
        total,
        rows,
        reset,
    } = result
    else {
        return true;
    };
    if previous.as_deref() != last
        || last == Some(cursor.as_str())
        || !opaque_id(cursor, "c-")
        || usize::from(*total) > MAX_MEMBERS
        || match target {
            Some(t) => {
                usize::from(*offset) % PAGE_SIZE != 0
                    || !rows
                        .iter()
                        .any(|r| r.id == t.id && r.revision == t.revision)
            }
            None => *offset != if *reset { 0 } else { requested },
        }
        || (*offset != 0 && *offset >= *total)
        || rows.len() != usize::from(total.saturating_sub(*offset)).min(PAGE_SIZE)
    {
        return false;
    }
    let mut ids = HashSet::new();
    rows.iter().all(|row| {
        opaque_id(&row.id, "r-")
            && opaque_id(&row.revision, "v-")
            && ids.insert(&row.id)
            && display_label(&row.name)
            && row.project.as_deref().is_none_or(display_label)
    })
}

enum End {
    Disconnected,
    Unavailable(u64),
}

async fn coordinate(
    target: &transport::Endpoint,
    base: &SessionViewRequest,
    shared: Arc<Shared>,
    mut navigation: watch::Receiver<()>,
) {
    let mut delay = 1;
    loop {
        let end = match target.view_socket(&base.host_id).await {
            Ok(socket) => connected(socket, base, &shared, &mut navigation).await,
            Err(404 | 405 | 426) => poll(target, base, &shared, &mut navigation).await,
            Err(401 | 403) => End::Unavailable(shared.request().generation),
            Err(_) => End::Disconnected,
        };
        let page = shared.request();
        match end {
            End::Unavailable(generation) => {
                if shared.show(generation, Display::Unavailable) {
                    return;
                }
                continue;
            }
            End::Disconnected => {
                shared.show(page.generation, Display::Offline);
            }
        }
        tokio::time::sleep(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(15);
    }
}

async fn subscribe(
    socket: &mut transport::Socket,
    id: &str,
    query: SessionViewRequest,
) -> Result<(), ()> {
    let command = SessionViewCommand::Subscribe {
        subscription: id.to_owned(),
        request: query,
    };
    send_command(socket, command).await
}

async fn send_command(
    socket: &mut transport::Socket,
    command: SessionViewCommand,
) -> Result<(), ()> {
    let text = serde_json::to_string(&command).map_err(|_| ())?;
    tokio::time::timeout(
        Duration::from_secs(3),
        socket.send(Message::Text(text.into())),
    )
    .await
    .map_err(|_| ())?
    .map_err(|_| ())
}

async fn connected(
    mut socket: transport::Socket,
    base: &SessionViewRequest,
    shared: &Shared,
    navigation: &mut watch::Receiver<()>,
) -> End {
    navigation.borrow_and_update();
    let mut page = shared.request();
    // Each socket opening creates an independent lifetime, even when two callers
    // reuse a panel label or the same mount reconnects at the same generation.
    let mut nonce = [0; 16];
    if SystemRandom::new().fill(&mut nonce).is_err() {
        return End::Disconnected;
    }
    let mount = format!("v-{:032x}", u128::from_be_bytes(nonce));
    let mut id = format!("{mount}-{:x}", page.generation);
    if subscribe(&mut socket, &id, for_page(base, &page))
        .await
        .is_err()
    {
        return End::Disconnected;
    }
    let mut last = None;
    let first_page_timeout = Duration::from_secs(10);
    let mut first_page_deadline = tokio::time::Instant::now() + first_page_timeout;
    let mut heartbeat = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(10),
        Duration::from_secs(10),
    );
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut waiting = false;
    loop {
        tokio::select! {
            biased;
            _ = navigation.changed() => {
                let next = shared.request();
                if next.generation == page.generation {
                    continue;
                }
                if send_command(&mut socket, SessionViewCommand::Unsubscribe {subscription: id}).await.is_err() {
                    return End::Disconnected;
                }
                page = next;
                id = format!("{mount}-{:x}", page.generation);
                last = None;
                first_page_deadline = tokio::time::Instant::now() + first_page_timeout;
                if subscribe(&mut socket, &id, for_page(base, &page)).await.is_err() {
                    return End::Disconnected;
                }
            }
            _ = tokio::time::sleep_until(first_page_deadline), if last.is_none() => return End::Disconnected,
            _ = heartbeat.tick() => {
                if waiting || !transport::ping(&mut socket).await { return End::Disconnected; }
                waiting = true;
            }
            received = socket.next() => {
                let text = match received {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Pong(_))) => {waiting=false; continue;}
                    Some(Ok(Message::Ping(_))) => continue,
                    _ => return End::Disconnected,
                };
                let Ok(frame) = serde_json::from_slice::<SessionViewFrame>(text.as_bytes()) else {
                    return End::Disconnected;
                };
                if frame.subscription != id {
                    continue;
                }
                if !accept(&frame.result, page.offset, page.locate.as_ref(), last.as_deref()) {
                    return End::Disconnected;
                }
                let SessionViewResult::Snapshot { cursor, offset, .. } = &frame.result else {
                    return End::Unavailable(page.generation);
                };
                last = Some(cursor.clone());
                if page.locate.is_none() { page.offset = *offset; }
                shared.show(page.generation, Display::Page(Arc::new(frame.result)));
            }
        }
    }
}

async fn poll(
    target: &transport::Endpoint,
    base: &SessionViewRequest,
    shared: &Shared,
    navigation: &mut watch::Receiver<()>,
) -> End {
    loop {
        navigation.borrow_and_update();
        let page = shared.request();
        let Ok(body) = serde_json::to_vec(&for_page(base, &page)) else {
            return End::Unavailable(page.generation);
        };
        let Ok(reply) = target.read_view(body).await else {
            return End::Disconnected;
        };
        if matches!(reply.status, 401 | 403 | 404 | 405) {
            return End::Unavailable(page.generation);
        }
        if reply.status != 200 {
            return End::Disconnected;
        }
        let Ok(result) = serde_json::from_slice(&reply.body) else {
            return End::Unavailable(page.generation);
        };
        if !accept(&result, page.offset, page.locate.as_ref(), None)
            || matches!(result, SessionViewResult::Unavailable)
        {
            return End::Unavailable(page.generation);
        }
        shared.show(page.generation, Display::Page(Arc::new(result)));
        tokio::select! {
            _ = navigation.changed() => {},
            _ = tokio::time::sleep(Duration::from_secs(3)) => {},
        }
    }
}
