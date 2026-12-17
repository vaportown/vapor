// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The desktop terminal can corroborate its selected local session's fixed
//! working label. No rollout name, activity data or count goes to the host.

use super::{Handle, Read, TuiState};
use std::{
    io::Read as _,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use vapor_os::codex::{Writer, active_rollout};
use vapor_proto::{selection_effects::request_id, session_input::Availability};
use vapor_providers::{codex::active_tool_run, interrupted::DEFAULT_TAIL_BYTES};
use vapor_tui::app::activity::ToolRead;

const WINDOW: Duration = Duration::from_millis(900);
const INTERVAL: Duration = Duration::from_secs(2);

struct Proof {
    token: String,
    writer: Writer,
}

#[derive(Default)]
pub(super) struct Activity {
    started: Option<Instant>,
    pending: Read<(ToolRead, Option<(Proof, u8)>)>,
    last: Option<Arc<Proof>>,
}

impl Activity {
    pub(super) fn start(&mut self, state: &mut TuiState, host: &str, handle: &Handle) {
        if !vapor_os::codex::ACTIVE_ROLLOUT_SUPPORTED
            || self.pending.0.is_some()
            || self.started.is_some_and(|s| s.elapsed() < INTERVAL)
        {
            return;
        }
        let Some(read) = state.begin_tool_read(host) else {
            return;
        };
        self.started = Some(Instant::now());
        let previous = self.last.clone();
        self.pending.start(state, handle, async move {
            let result = tokio::time::timeout(
                WINDOW,
                probe(&read, previous, || {
                    crate::command::active_offer(&read.subject)
                }),
            )
            .await
            .ok()
            .flatten();
            Ok((read, result))
        });
    }

    pub(super) fn collect(&mut self, state: &mut TuiState, connected: bool) {
        if !connected {
            state.clear_activity();
        }
        if let Some(Ok((target, result))) = self.pending.take() {
            let count = result.map(|(proof, n)| {
                self.last = Some(Arc::new(proof));
                n
            });
            state.finish_tool_read(&target, count);
        }
    }
}

// The registered wrapper supplies a hashed turn only while the native thread
// is working and clear of dialogs. A legacy or disconnected wrapper has none.
// spec[impl session.activity.tools-summarized] spec[impl session.activity.no-arguments]
async fn probe<F: Future<Output = Option<Availability>>>(
    read: &ToolRead,
    previous: Option<Arc<Proof>>,
    offer: impl Fn() -> F,
) -> Option<(Proof, u8)> {
    let deadline = Instant::now() + WINDOW;
    let before = offer().await?;
    let token = before.steer_turn.as_deref()?;
    if before.idle
        || before.target.subject != read.subject
        || !request_id(token)
        || !request_id(&before.target.generation)
        || !request_id(&before.target.instance)
    {
        return None;
    }
    let target = read.clone();
    let turn = token.to_owned();
    let (proof, n) = tokio::task::spawn_blocking(move || {
        // Even a blocked filesystem call outliving its timeout cannot cause
        // another descriptor scan or unbounded queue of waiting readers.
        static BUSY: Mutex<()> = Mutex::new(());
        let _guard = BUSY.try_lock().ok()?;
        if target.lease_host != target.subject.host_id
            && target.lease_host != "local"
            && target.lease_host != vapor_providers::host_identity::local_hostname()
        {
            return None;
        }
        let open = || {
            active_rollout(
                target.wrapper,
                &target.profile,
                &target.thread,
                DEFAULT_TAIL_BYTES as u64,
                deadline,
            )
        };
        let (version, mut file) = open()?;
        if previous.is_some_and(|p| p.token == turn && p.writer != version.writer) {
            return None;
        }
        let mut bytes = Vec::with_capacity(file.byte_len() as usize);
        file.read_to_end(&mut bytes).ok()?;
        let (kind, n) = active_tool_run(&bytes, &target.thread, &turn, &target.cwd)?;
        if crate::autopilot::tool_activity(kind) != target.activity || open()?.0 != version {
            return None;
        }
        Some((
            Proof {
                token: turn,
                writer: version.writer,
            },
            n.get(),
        ))
    })
    .await
    .ok()??;
    (offer().await? == before && Instant::now() < deadline).then_some((proof, n))
}

#[cfg(test)]
mod tests;
