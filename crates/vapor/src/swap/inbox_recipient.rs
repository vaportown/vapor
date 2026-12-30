// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The wrapper and host agree on one uninterrupted prompt or working turn.

use super::{InputProgress, InputRouter, LivePty, ScreenView};
use crate::client::{InboxReset, VaporClient};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use vapor_proto::{ProviderKind, SessionDeliveryState};

#[derive(Default)]
pub(crate) struct InboxWatch {
    steering_frame: Mutex<Option<SteeringFrame>>,
    pub(super) recipient: Mutex<InboxRecipient>,
    pub(crate) wake: Arc<tokio::sync::Notify>,
    notice_pending: AtomicBool,
    reset_epoch: AtomicU64,
    handled_reset: AtomicU64,
    cleared_reset: AtomicU64,
}

struct SteeringFrame {
    input: Arc<InputProgress>,
    input_at_detection: u64,
    reads: Arc<AtomicU64>,
    absorbed: u64,
}

impl InboxWatch {
    // [sessions.open] A host hint, reset, or reply entering the queue
    // can precede the wrapper's next read.
    pub(super) fn quiet_for_finish(&self) -> bool {
        self.accepts_notices(self.current_reset_epoch())
            && !self.notice_pending.load(Ordering::Acquire)
            && self
                .recipient
                .lock()
                .is_ok_and(|r| r.claim.is_none() && r.steering.is_none())
    }

    // Host hints can arrive while the person is typing or between frames of
    // a redraw. Remember the hint until the poller can check the inbox.
    pub(crate) fn host_hint(&self) {
        self.notice_pending.store(true, Ordering::Release);
        self.wake.notify_one();
    }

    pub(super) fn retry_on_open(
        &self,
        before: SessionDeliveryState,
        after: SessionDeliveryState,
    ) -> bool {
        before == SessionDeliveryState::HumanActive
            && after != SessionDeliveryState::HumanActive
            && self.notice_pending.load(Ordering::Acquire)
    }

    pub(crate) fn steering_current(&self, seen: &InboxRecipient) -> bool {
        let current = self.recipient.lock().unwrap_or_else(|e| e.into_inner());
        if current.steering.is_none() || *current != *seen {
            return false;
        }
        self.steering_frame.lock().ok().is_some_and(|frame| {
            frame.as_ref().is_some_and(|f| {
                f.input
                    .current(vapor_vt::TerminalInput::Keys, f.input_at_detection)
                    && f.reads.load(Ordering::Acquire) == f.absorbed
            })
        })
    }

    pub(crate) fn request_reset(&self) {
        if let Ok(mut current) = self.recipient.lock() {
            current.claim = None;
            current.steering = None;
            current.revision = current.revision.wrapping_add(1);
        }
        self.reset_epoch.fetch_add(1, Ordering::Release);
        self.wake.notify_one();
    }

    pub(crate) fn current_reset_epoch(&self) -> u64 {
        self.reset_epoch.load(Ordering::Acquire)
    }

    pub(crate) fn pending_reset(&self) -> Option<u64> {
        let desired = self.reset_epoch.load(Ordering::Acquire);
        (desired > self.handled_reset.load(Ordering::Acquire)).then_some(desired)
    }

    pub(crate) fn complete_reset(&self, epoch: u64, outcome: InboxReset) {
        if outcome == InboxReset::Cleared {
            self.cleared_reset.fetch_max(epoch, Ordering::Release);
        }
        // An unsupported reset stops the retry loop without granting
        // access to the previous conversation's queue.
        self.handled_reset.fetch_max(epoch, Ordering::Release);
    }

    pub(crate) fn accepts_notices(&self, epoch: u64) -> bool {
        self.cleared_reset.load(Ordering::Acquire) == epoch && self.current_reset_epoch() == epoch
    }

    pub(super) fn unsupported_reset(&self) -> Option<u64> {
        let epoch = self.handled_reset.load(Ordering::Acquire);
        (epoch == self.current_reset_epoch() && !self.accepts_notices(epoch)).then_some(epoch)
    }

    pub(crate) async fn claim_notice(
        &self,
        client: &VaporClient,
        session: &str,
        epoch: u64,
        readiness: vapor_proto::SessionDeliveryState,
        btw: bool,
        merge_summary: bool,
    ) -> Result<Option<vapor_proto::InboxMessage>, String> {
        // A concurrent enqueue after this point sets its own hint.
        self.notice_pending.store(false, Ordering::Release);
        if !self.accepts_notices(epoch) {
            return Ok(None);
        }
        client
            .session_inbox_for_turn(session, readiness, btw, merge_summary)
            .await
    }

    pub(crate) fn accept_claim(&self, seen: &InboxRecipient, id: &str) -> bool {
        let mut current = self.recipient.lock().unwrap_or_else(|e| e.into_inner());
        if !current.idle || *current != *seen || current.claim.is_some() {
            return false;
        }
        current.claim = Some(id.to_owned());
        true
    }

    pub(super) fn take_claim(&self, id: &str) -> bool {
        let mut current = self.recipient.lock().unwrap_or_else(|e| e.into_inner());
        current
            .claim
            .take_if(|claim| claim.as_str() == id)
            .is_some()
    }

    pub(crate) fn snapshot(&self) -> InboxRecipient {
        self.recipient
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// A claim can spend only the uninterrupted idle opportunity that requested it.
/// A busy frame followed by the same empty prompt invalidates a late response.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct InboxRecipient {
    pub(crate) steering: Option<crate::steering::Channel>,
    pub(crate) binding: Option<vapor_proto::selection_effects::SelectionBinding>,
    pub(crate) idle: bool,
    pub(crate) revision: u64,
    // The serial poller may have one reply in transit to the terminal.
    claim: Option<String>,
}

impl InboxRecipient {
    pub(super) fn observe(
        &mut self,
        child: u32,
        provider: ProviderKind,
        payer: &str,
        idle: bool,
    ) -> bool {
        self.observe_input(child, provider, payer, idle, None)
    }

    fn observe_input(
        &mut self,
        child: u32,
        provider: ProviderKind,
        payer: &str,
        idle: bool,
        steering: Option<(&PathBuf, &String, &String)>,
    ) -> bool {
        let idle = idle && child != 0;
        let changed = self.binding.as_ref().map_or(child != 0, |b| {
            b.child_pid != child || b.provider != provider || b.payer != payer
        });
        if changed {
            self.binding = (child != 0).then(|| vapor_proto::selection_effects::SelectionBinding {
                pid: std::process::id(),
                child_pid: child,
                provider,
                payer: payer.to_owned(),
            });
        }
        let steering = steering.filter(|_| child != 0 && !idle && provider == ProviderKind::Codex);
        if changed
            || idle != self.idle
            || self.steering.as_ref().map(|s| (&s.home, &s.thread, &s.cwd)) != steering
        {
            self.steering = steering.map(|(home, thread, cwd)| crate::steering::Channel {
                home: home.clone(),
                cwd: cwd.clone(),
                thread: thread.clone(),
            });
            self.claim = None;
            self.revision = self.revision.wrapping_add(1);
            self.idle = idle;
            return true;
        }
        false
    }
}

impl InboxWatch {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn observe_frame(
        &self,
        active: &LivePty,
        view: &ScreenView,
        router: &InputRouter,
        input_at_detection: u64,
        inbox_child: u32,
        idle: bool,
        can_steer: bool,
    ) -> bool {
        // A shared Codex server holds the transcript descriptor.
        // The TUI's own Session ID footer identifies its active thread.
        // Never guess which writer belongs to it from the folder.
        let thread = match (&active.native_id, &view.working_session) {
            (Some(native), Some(visible)) if native != visible => None,
            (native, visible) => visible.as_ref().or(native.as_ref()),
        };
        let steering = active
            .conversation_source
            .as_ref()
            .filter(|s| can_steer && s.pid == inbox_child && s.kind == ProviderKind::Codex)
            .zip(thread)
            .map(|(source, id)| (&source.profile, id, &source.cwd));
        let mut recipient = self.recipient.lock().unwrap_or_else(|e| e.into_inner());
        if steering.is_some() || recipient.steering.is_some() {
            *self
                .steering_frame
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = steering.map(|_| SteeringFrame {
                input: router.input.clone(),
                input_at_detection,
                reads: active.reads.clone(),
                absorbed: active.absorbed_reads,
            });
        }
        recipient.observe_input(
            inbox_child,
            active.provider,
            &active.account.id.0,
            idle,
            steering,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_input_withholds_a_correction_across_unread_output_or_a_menu() {
        let watch = InboxWatch::default();
        let input = Arc::new(InputProgress::default());
        let reads = Arc::new(AtomicU64::new(3));
        let frame = || SteeringFrame {
            input: input.clone(),
            reads: reads.clone(),
            input_at_detection: 0,
            absorbed: 3,
        };
        *watch.steering_frame.lock().unwrap() = Some(frame());
        let (home, thread, cwd) = (
            PathBuf::from("/fixture"),
            "one".to_owned(),
            "/work".to_owned(),
        );
        let observe = |clear: bool| {
            watch.recipient.lock().unwrap().observe_input(
                42,
                ProviderKind::Codex,
                "payer",
                false,
                clear.then_some((&home, &thread, &cwd)),
            )
        };
        observe(true);
        let offered = watch.snapshot();
        assert!(watch.steering_current(&offered));
        reads.store(4, Ordering::Release);
        assert!(!watch.steering_current(&offered));
        observe(false);
        observe(true);
        *watch.steering_frame.lock().unwrap() = Some(SteeringFrame {
            absorbed: 4,
            ..frame()
        });
        assert!(!watch.steering_current(&offered));
        let fresh = watch.snapshot();
        assert!(watch.steering_current(&fresh));
        input.observe(b"\x1b[<35;10;5M");
        assert!(watch.steering_current(&fresh), "the mouse is not typing");
        input.observe(b"x");
        assert!(!watch.steering_current(&fresh));
        watch.request_reset();
        assert!(watch.snapshot().steering.is_none());
    }
}
