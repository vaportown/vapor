// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Terminal replies use exactly the person-only sessions input protocol.
//! A disconnected request is never replayed by this adapter.

pub(super) mod kept;

use std::{sync::Arc, time::Duration};
use tokio::{
    runtime::Handle,
    sync::oneshot::{self, error::TryRecvError},
};
use vapor_tui::{
    TuiState,
    app::reply::{InputRequest, InputResponse},
};

pub(super) async fn input(request: &InputRequest) -> Option<InputResponse> {
    let (method, body) = match request {
        InputRequest::Read(subject) => ("read", serde_json::to_vec(subject)),
        InputRequest::Send(send) => ("send", serde_json::to_vec(send)),
        InputRequest::Status(key) => ("status", serde_json::to_vec(key)),
        InputRequest::Cancel(key) => ("cancel", serde_json::to_vec(key)),
    };
    let bytes = crate::sessions_view::person_view_bytes(
        &format!("/v2/session-input/{method}"),
        &body.ok()?,
    )
    .await
    .ok()?;
    if bytes.len() > 4096 {
        return None;
    }
    if matches!(request, InputRequest::Read(_)) {
        serde_json::from_slice(&bytes)
            .ok()
            .map(InputResponse::Offer)
    } else {
        serde_json::from_slice(&bytes)
            .ok()
            .map(InputResponse::Receipt)
    }
}

#[derive(Default)]
pub(super) struct Requests {
    kept_offer: Pending<(), String>,
    kept: Pending<vapor_tui::app::kept::Request, vapor_tui::app::kept::Response>,
    // A person can leave one editor while its receipt is in flight.
    // Reading a different session must not abandon the original receipt.
    pending: Vec<Pending<InputRequest, InputResponse>>,
    turn: Pending<TurnQuery, TurnReport>,
    media: Pending<AttachmentQuery, Preview>,
    tabs: Pending<Request, Answer>,
    chat: Pending<Question, Delivery>,
    edit: Pending<edit::Request, edit::Reply>,
}

impl Requests {
    pub(super) fn start(
        &mut self,
        request: Arc<InputRequest>,
        state: &mut TuiState,
        handle: &Handle,
    ) {
        self.collect_inputs(state);
        if self.pending.len() >= 16 {
            // No new request crossed the transport boundary.
            let result = match &*request {
                InputRequest::Send(send) => Some(InputResponse::Receipt(
                    vapor_proto::session_input::Receipt {
                        request_id: send.request_id.clone(),
                        phase: vapor_proto::session_input::Phase::Refused,
                    },
                )),
                _ => None,
            };
            state.finish_session_input(&request, result);
            return;
        }
        let (tx, rx) = oneshot::channel();
        self.pending.push(Some((Arc::clone(&request), rx)));
        crate::client::spawn_session_task(handle, async move {
            let result = tokio::time::timeout(Duration::from_secs(10), input(&request))
                .await
                .ok()
                .flatten();
            let _ = tx.send(result);
        });
    }

    fn collect_inputs(&mut self, state: &mut TuiState) {
        self.each_input(|request, result| state.finish_session_input(request, result));
    }

    fn each_input(&mut self, mut finish: impl FnMut(&Arc<InputRequest>, Option<InputResponse>)) {
        self.pending.retain_mut(|slot| {
            if let Some((request, result)) = poll(slot) {
                finish(&request, result);
            }
            slot.is_some()
        });
    }

    pub(super) fn collect(&mut self, state: &mut TuiState) {
        self.collect_kept(state);
        if let Some((request, result)) = poll(&mut self.edit) {
            state.finish_mission_edit(&request, result);
        }
        if let Some((request, result)) = poll(&mut self.chat) {
            state.finish_mission_chat(&request, result.unwrap_or(Delivery::Unknown));
        }
        self.collect_inputs(state);
        if let Some((query, report)) = poll(&mut self.turn) {
            state.finish_original(&query, report);
        }
        if let Some((query, preview)) = poll(&mut self.media) {
            state.finish_attachment(&query, preview.unwrap_or(Preview::Missing));
        }
    }
}

use crate::client::{DEFAULT_DAEMON_URL, VaporClient, local_history_home};
use vapor_proto::chapters::{AttachmentQuery, AttachmentReport, TurnQuery, TurnReport};
use vapor_tui::app::original::{Preview, preview_attachment};

async fn history<T: serde::de::DeserializeOwned>(mode: &str, body: serde_json::Value) -> Option<T> {
    let home = local_history_home("Session original").ok()?;
    let client = VaporClient::new(DEFAULT_DAEMON_URL, None).ok()?;
    let row = crate::history_cli::read(&client, &home, mode, body)
        .await
        .ok()?;
    serde_json::from_value(row).ok()
}

// The attachment's own label and paths never name a file on this machine.
// Save only after an explicit action and a fresh, revision-bound host read.
fn save_attachment(report: &AttachmentReport) -> Option<Preview> {
    use base64::Engine;
    use std::io::Write;
    let ext = match report.media_type.as_str() {
        "image/png" => ".png",
        "image/jpeg" => ".jpg",
        "image/webp" => ".webp",
        "image/avif" => ".avif",
        "image/gif" => ".gif",
        "video/mp4" => ".mp4",
        "video/webm" => ".webm",
        "video/quicktime" => ".mov",
        "audio/mp4" => ".m4a",
        "audio/mpeg" => ".mp3",
        "audio/wav" => ".wav",
        "audio/ogg" => ".ogg",
        "application/pdf" => ".pdf",
        "text/vnd.mermaid" => ".mmd",
        "application/vnd.vapor.diagram+json" => ".json",
        "image/svg+xml" => ".svg",
        _ => return None,
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&report.base64)
        .ok()?;
    let mut file = tempfile::Builder::new()
        .prefix("vapor-")
        .suffix(ext)
        .tempfile_in(".")
        .ok()?;
    file.write_all(&bytes).ok()?;
    file.flush().ok()?;
    let (_, path) = file.keep().ok()?;
    Some(Preview::Saved(format!(
        "Saved ./{}",
        path.file_name()?.to_str()?
    )))
}

async fn attachment(query: &AttachmentQuery, save: bool) -> Option<Preview> {
    let report: AttachmentReport = history("attachment", serde_json::json!(query)).await?;
    if !query.accepts(&report) {
        return None;
    }
    let request = query.clone();
    tokio::task::spawn_blocking(move || {
        if save {
            save_attachment(&report)
        } else {
            // A valid attachment can exceed the decoder's limits or use
            // another format. Retrying the same bytes cannot change that.
            Some(preview_attachment(&request, &report).unwrap_or(Preview::Unsupported))
        }
    })
    .await
    .ok()?
}

type Pending<T, R> = Option<(Arc<T>, oneshot::Receiver<Option<R>>)>;

fn poll<T, R>(slot: &mut Pending<T, R>) -> Option<(Arc<T>, Option<R>)> {
    let (_, rx) = slot.as_mut()?;
    let response = match rx.try_recv() {
        Ok(r) => r,
        Err(TryRecvError::Empty) => return None,
        Err(TryRecvError::Closed) => None,
    };
    let (request, _) = slot.take()?;
    Some((request, response))
}

impl Requests {
    pub(super) fn original(&mut self, request: Arc<TurnQuery>, handle: &Handle) {
        let (mut tx, rx) = oneshot::channel();
        self.turn = Some((Arc::clone(&request), rx));
        crate::client::spawn_session_task(handle, async move {
            tokio::select! {
                biased;
                _ = tx.closed()=>{},
                answer = tokio::time::timeout(Duration::from_secs(45),history("turn",serde_json::json!(&*request)))=>{
                    let _=tx.send(answer.ok().flatten());
                }
            }
        });
    }

    pub(super) fn media(&mut self, request: Arc<AttachmentQuery>, save: bool, handle: &Handle) {
        let (mut tx, rx) = oneshot::channel();
        self.media = Some((Arc::clone(&request), rx));
        crate::client::spawn_session_task(handle, async move {
            tokio::select! {
                biased;
                _ = tx.closed()=>{},
                answer = tokio::time::timeout(Duration::from_secs(60),attachment(&request,save))=>{
                    let _=tx.send(answer.ok().flatten());
                }
            }
        });
    }
}

use vapor_tui::app::panel::{Answer, Request};

async fn forum_image(query: &vapor_tui::app::panel::illustration::Query) -> Option<Answer> {
    use vapor_files::preview::{BLOCK_BYTES, MAX_BYTES};
    let size = query.size();
    if !(1..=MAX_BYTES as usize).contains(&size) {
        return None;
    }
    let mut image = Vec::with_capacity(size);
    for i in 0..size.div_ceil(BLOCK_BYTES) {
        let request = query.post(Some(i))?;
        let bytes = crate::sessions_view::person_view_bytes("/v2/files/preview", &request)
            .await
            .ok()?;
        if bytes.len() != (size - image.len()).min(BLOCK_BYTES) {
            return None;
        }
        image.extend_from_slice(&bytes);
    }
    let check = query.post(None)?;
    let query = query.clone();
    let answer = tokio::task::spawn_blocking(move || query.answer(&image))
        .await
        .ok()??;
    let end = crate::sessions_view::person_view_bytes("/v2/files/preview", &check)
        .await
        .ok()?;
    end.is_empty().then_some(Answer::ForumImage(answer))
}

async fn tabs(request: &Request, client: &VaporClient) -> Option<Answer> {
    let (mode, data) = match request {
        Request::ForumImage(q) => return forum_image(q).await,
        Request::Reader(q) => {
            let (path, body) = q.post()?;
            let bytes = crate::sessions_view::person_view_bytes(path, &body)
                .await
                .ok()?;
            let q = q.clone();
            return tokio::task::spawn_blocking(move || q.answer(&bytes))
                .await
                .ok()?
                .map(Answer::Reader);
        }
        Request::Files(read) => return crate::file_cli::panel::read(read).await.map(Answer::Files),
        Request::Read(subject) => ("read", serde_json::to_vec(subject)),
        Request::Set(panel) => ("set", serde_json::to_vec(panel)),
        Request::Search(q) => {
            return client
                .forum_matches(&q.host_id, &q.project, &q.text, q.semantic)
                .await
                .ok()
                .map(Answer::Matches);
        }
        Request::Post {
            project,
            thread,
            start,
        } => {
            return client
                .forum_page_at(project, Some(thread), Some(start))
                .await
                .ok()
                .map(Answer::Forum);
        }
        Request::Forum {
            project,
            thread,
            start,
        } => {
            return client
                .forum_page_at(project, thread.as_deref(), start.as_ref())
                .await
                .ok()
                .map(Answer::Forum);
        }
    };
    let bytes = crate::sessions_view::person_view_bytes(&format!("/v1/panel/{mode}"), &data.ok()?)
        .await
        .ok()?;
    if bytes.len() > 65536 {
        return None;
    }
    serde_json::from_slice(&bytes).ok().map(Answer::Panel)
}

impl Requests {
    pub(super) fn refresh_tabs(
        &mut self,
        state: &mut TuiState,
        allowed: bool,
        client: &VaporClient,
        handle: &Handle,
    ) {
        if let Some((query, answer)) = poll(&mut self.tabs)
            && allowed
        {
            state.finish_panel(&query, answer);
        }
        if !allowed {
            self.tabs = None;
        }
        if let Some(request) = state.panel_request(std::time::Instant::now(), allowed) {
            let (mut tx, rx) = oneshot::channel();
            let client = client.clone();
            self.tabs = Some((Arc::clone(&request), rx));
            crate::client::spawn_session_task(handle, async move {
                tokio::select! {
                    biased;
                    _ = tx.closed()=>{},
                    answer = tokio::time::timeout(Duration::from_secs(8),tabs(&request,&client))=>{
                        let _=tx.send(answer.ok().flatten());
                    }
                }
            });
        }
    }
}
use vapor_proto::missions::edit;
use vapor_tui::app::mission_chat::{Delivery, Question};

impl Requests {
    pub(super) fn edit(
        &mut self,
        request: Arc<edit::Request>,
        client: &VaporClient,
        handle: &Handle,
    ) {
        let client = client.clone();
        let (tx, rx) = oneshot::channel();
        self.edit = Some((Arc::clone(&request), rx));
        crate::client::spawn_session_task(handle, async move {
            let answer = tokio::time::timeout(
                Duration::from_secs(edit::TIMEOUT_SECS + 6),
                crate::mission::edit::send(&client, &request),
            )
            .await
            .ok()
            .flatten();
            let _ = tx.send(answer);
        });
    }

    pub(super) fn chat(&mut self, question: Arc<Question>, client: &VaporClient, handle: &Handle) {
        let client = client.clone();
        let (tx, rx) = oneshot::channel();
        self.chat = Some((Arc::clone(&question), rx));
        crate::client::spawn_session_task(handle, async move {
            let answer = tokio::time::timeout(
                Duration::from_secs(30),
                crate::mission::chat(&client, &question),
            )
            .await
            .ok();
            let _ = tx.send(answer);
        });
    }
}

// spec[verify session.live.outcome]
#[test]
fn session_input_preserves_a_late_receipt_across_a_different_editors_read() {
    use vapor_proto::{
        session_approval::Subject,
        session_input::{InputKey, Phase, Receipt},
    };
    let subject = |host: &str| Subject {
        host_id: host.into(),
        task_id: "same".into(),
        session_id: "session".into(),
        created_at_secs: 8,
    };
    let key = InputKey {
        subject: subject("north"),
        request_id: "a".repeat(32),
    };
    let first = Arc::new(InputRequest::Status(key.clone()));
    let second = Arc::new(InputRequest::Read(subject("south")));
    let mut requests = Requests::default();
    let (late, first_rx) = oneshot::channel();
    let (gone, second_rx) = oneshot::channel();
    requests.pending.push(Some((Arc::clone(&first), first_rx)));
    requests
        .pending
        .push(Some((Arc::clone(&second), second_rx)));
    drop(gone);
    requests.each_input(|request, outcome| {
        assert!(Arc::ptr_eq(request, &second));
        assert!(outcome.is_none());
    });
    assert_eq!(requests.pending.len(), 1);
    assert!(
        late.send(Some(InputResponse::Receipt(Receipt {
            request_id: key.request_id.clone(),
            phase: Phase::Submitted
        })))
        .is_ok()
    );
    requests.each_input(|request,outcome|{
        assert!(Arc::ptr_eq(request,&first));
        assert!(matches!(outcome,Some(InputResponse::Receipt(r)) if r.request_id==key.request_id && r.phase==Phase::Submitted));
    });
    assert!(requests.pending.is_empty());
}
