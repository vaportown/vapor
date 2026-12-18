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
    Space(super::spaces::Job),
    Run(Command),
    FromTab(String),
    ReviewFile(String),
    ReviewShare(Option<Vec<AppProperty>>),
    SaveFile(String),
}

impl Operation {
    fn label(&self) -> &'static str {
        match self {
            Self::Space(job) => job.label(),
            Self::Run(Command::List) | Self::FromTab(_) => "Loading apps…",
            Self::ReviewFile(_) => "Opening app…",
            Self::ReviewShare(_) => "Preparing preview…",
            Self::SaveFile(_) => "Saving file…",
            Self::Run(_) => "Saving changes…",
        }
    }

    fn perform(self, page: &mut AppsPage) -> Result<(), String> {
        match self {
            Self::Space(job) => job.run(page),
            Self::Run(command) => page.run(command),
            Self::FromTab(target) => {
                page.run(Command::List)?;
                page.select_target(&target)
            }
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
    pub writing: bool,
    pub label: &'static str,
    reply: Arc<Mutex<Receiver<AppsPage>>>,
}

impl Pending {
    pub(super) fn try_read(&self) -> Result<AppsPage, TryRecvError> {
        self.reply
            .try_lock()
            .map_err(|_| TryRecvError::Empty)?
            .try_recv()
    }
}

#[derive(Default, Debug, Clone)]
pub(crate) struct Worker {
    pub(crate) transport: Option<super::spaces::SpaceTransport>,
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
            writing: matches!(operation, Operation::Space(super::spaces::Job::Send)),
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
        if let Some(page) = &mut self.apps
            && matches!(page.screen, Screen::Spaces)
            && super::spaces::Spaces::refresh(page, &mut self.apps_worker)
        {
            self.frame.borrow_mut().clear();
        }
    }

    /// Headless journeys can wait for an issued command before their next
    /// gesture. The interactive event loop only calls the nonblocking poll.
    pub fn wait_for_apps(&mut self) {
        self.receive_apps(true);
        self.collect_custom_app(true);
    }

    fn receive_apps(&mut self, wait: bool) {
        self.poll_installations(wait);
        self.poll_proposal(wait);
        let Some(page) = &mut self.apps else { return };
        if self.apps_worker.collect_page(page, wait) {
            self.frame.borrow_mut().clear();
        }
    }
}

impl Worker {
    /// Canceling a view drops its reply channel but does not cancel a read
    /// that has already started. A final ordered read must complete before
    /// the fixture can remove the library and its SQLite side files.
    #[cfg(test)]
    pub(crate) fn finish_library(&mut self, directory: std::path::PathBuf) {
        let page = AppsPage::open(directory, self);
        let Screen::Pending(pending) = page.screen else {
            panic!("could not queue the final library read")
        };
        let finished = pending
            .reply
            .lock()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the app worker did not settle before fixture cleanup");
        assert!(finished.revision.is_some());
    }

    pub(crate) fn collect_page(&mut self, page: &mut AppsPage, wait: bool) -> bool {
        let Screen::Pending(pending) = &page.screen else {
            return false;
        };
        let result = {
            let Ok(receiver) = pending.reply.try_lock() else {
                return false;
            };
            if wait {
                receiver
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .map_err(|error| match error {
                        mpsc::RecvTimeoutError::Timeout => TryRecvError::Empty,
                        mpsc::RecvTimeoutError::Disconnected => TryRecvError::Disconnected,
                    })
            } else {
                receiver.try_recv()
            }
        };
        match result {
            Ok(next) => *page = next,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                self.sender = None;
                page.screen = Screen::Library;
                page.notice = Some(Err(UNAVAILABLE.into()));
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GraphicsMode;
    use crossterm::event::KeyCode;

    #[test]
    fn a_refresh_does_not_replace_a_new_draft_or_send_the_library() {
        use super::super::spaces::{Job as SpaceJob, SpaceRequest};
        let (sender, jobs) = mpsc::sync_channel(1);
        let mut state = TuiState::new(Default::default(), GraphicsMode::UnicodeTruecolor, "", "")
            .with_local_apps(Default::default());
        state.apps_worker.sender = Some(sender);
        let mut page = AppsPage::empty(Default::default());
        page.transport = Some(|request| {
            assert!(matches!(request, SpaceRequest::Index));
            Ok((
                200,
                br#"{"code":"vps_0123456789abcdef0123456789abcdef","spaces":[],"invites":[]}"#
                    .to_vec(),
            ))
        });
        page.screen = Screen::Spaces;
        SpaceJob::Index.run(&mut page).unwrap();
        state.apps = Some(page);
        state.apps.as_mut().unwrap().spaces.expire();
        state.poll_apps();
        let refresh = jobs.try_recv().unwrap();
        assert!(refresh.page.library.is_empty());
        assert!(matches!(
            refresh.operation,
            Operation::Space(SpaceJob::Index)
        ));
        assert!(!state.apps.as_ref().unwrap().waiting());
        state.handle_key(KeyCode::Enter);
        assert!(state.apps.as_ref().unwrap().editing());
        assert!(refresh.reply.send(refresh.page).is_err());
        state.poll_apps();
        assert!(state.apps.as_ref().unwrap().editing());
        assert!(jobs.try_recv().is_err());
    }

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
