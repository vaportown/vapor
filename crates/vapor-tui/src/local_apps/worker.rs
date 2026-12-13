// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One ordered worker per local terminal. Moving the page transfers the draft
//! and the exact bytes under review without copying the library on a keypress.
//! Each request gets its own reply channel. Leaving Apps drops that receiver,
//! while an accepted write finishes before a subsequent open reads the library.

use super::{AppProperty, AppsPage, Command, Screen, files};
use crate::TuiState;
use std::sync::{
    Arc, Mutex,
    mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
};

pub(super) enum Operation {
    Run(Command),
    ReviewFile(String),
    ReviewShare(Option<Vec<AppProperty>>),
    SaveFile(String),
}

impl Operation {
    fn label(&self) -> &'static str {
        match self {
            Self::Run(Command::List) => "Loading apps…",
            Self::ReviewFile(_) => "Opening app…",
            Self::ReviewShare(_) => "Preparing preview…",
            Self::SaveFile(_) => "Saving file…",
            Self::Run(_) => "Saving changes…",
        }
    }

    fn perform(self, page: &mut AppsPage) -> Result<(), String> {
        match self {
            Self::Run(command) => page.run(command),
            Self::ReviewFile(path) => page.review(Some(files::read(&path)?), None),
            Self::ReviewShare(selection) => page.review(None, selection),
            Self::SaveFile(path) => page.save(&path),
        }
    }
}

struct Job {
    page: AppsPage,
    operation: Operation,
    reply: SyncSender<AppsPage>,
}

#[derive(Clone)]
pub(super) struct Pending {
    pub label: &'static str,
    reply: Arc<Mutex<Receiver<AppsPage>>>,
}

#[derive(Default, Debug, Clone)]
pub(crate) struct Worker {
    sender: Option<SyncSender<Job>>,
}

const UNAVAILABLE: &str = "Apps stopped. Press r to reload your apps.";

impl Worker {
    fn start() -> std::io::Result<SyncSender<Job>> {
        // A person can leave and reopen Apps while a slow write is running.
        // Bound the backlog and never wait for capacity on the input thread.
        let (sender, jobs) = mpsc::sync_channel::<Job>(2);
        std::thread::Builder::new()
            .name("vapor-apps".into())
            .spawn(move || {
                for Job {
                    mut page,
                    operation,
                    reply,
                } in jobs
                {
                    if let Err(error) = operation.perform(&mut page) {
                        page.notice = Some(Err(error));
                    }
                    let _ = reply.send(page);
                }
            })?;
        Ok(sender)
    }

    pub(super) fn submit(&mut self, page: &mut AppsPage, operation: Operation) {
        if self.sender.is_none() {
            self.sender = Self::start().ok();
        }
        let Some(sender) = self.sender.as_ref() else {
            page.notice = Some(Err(UNAVAILABLE.into()));
            return;
        };
        let (reply, result) = mpsc::sync_channel(1);
        let mut loading = AppsPage::empty(page.directory.clone());
        loading.screen = Screen::Pending(Pending {
            label: operation.label(),
            reply: Arc::new(Mutex::new(result)),
        });
        let job = Job {
            page: std::mem::replace(page, loading),
            operation,
            reply,
        };
        match sender.try_send(job) {
            Ok(()) => {}
            Err(TrySendError::Full(job)) => {
                *page = job.page;
                page.notice = Some(Err(
                    "Apps is busy. Try again after the current change finishes.".into(),
                ));
            }
            Err(TrySendError::Disconnected(job)) => {
                self.sender = None;
                *page = job.page;
                page.notice = Some(Err(UNAVAILABLE.into()));
            }
        }
    }
}

impl TuiState {
    /// Apply a completed reply before the next paint. A suspended filesystem
    /// operation must never hold up terminal input, repaint, or shutdown.
    pub(crate) fn poll_apps(&mut self) {
        self.receive_apps(false);
    }

    /// Headless journeys can wait for an issued command before their next
    /// gesture. The interactive event loop only calls the nonblocking poll.
    pub fn wait_for_apps(&mut self) {
        self.receive_apps(true);
    }

    fn receive_apps(&mut self, wait: bool) {
        let Some(page) = &mut self.apps else { return };
        let Screen::Pending(pending) = &page.screen else {
            return;
        };
        let result = {
            let Ok(receiver) = pending.reply.try_lock() else {
                return;
            };
            if wait {
                receiver.recv().map_err(|_| TryRecvError::Disconnected)
            } else {
                receiver.try_recv()
            }
        };
        match result {
            Ok(next) => *page = next,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.apps_worker.sender = None;
                page.screen = Screen::Library;
                page.notice = Some(Err(UNAVAILABLE.into()));
            }
        }
        self.frame.borrow_mut().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GraphicsMode;
    use crossterm::event::KeyCode;

    #[test]
    fn live_poll_does_not_wait_or_accept_a_reply_from_an_earlier_page() {
        // Hold the two requests ourselves, independently of worker scheduling.
        let (sender, jobs) = mpsc::sync_channel(1);
        let mut state = TuiState::new(Default::default(), GraphicsMode::UnicodeTruecolor, "", "")
            .with_local_apps(Default::default());
        state.apps_worker.sender = Some(sender);
        state.handle_key(KeyCode::Char('6'));
        let first = jobs.try_recv().unwrap();
        state.poll_apps();
        assert!(state.apps.as_ref().unwrap().waiting());
        state.handle_key(KeyCode::Esc);
        state.handle_key(KeyCode::Char('6'));
        let mut second = jobs.try_recv().unwrap();
        assert!(first.reply.send(first.page).is_err());
        state.poll_apps();
        assert!(state.apps.as_ref().unwrap().waiting());
        second.page.revision = Some(12);
        second.reply.send(second.page).unwrap();
        state.poll_apps();
        assert_eq!(state.apps.as_ref().unwrap().revision, Some(12));
    }
}
