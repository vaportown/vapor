// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! OpenCode retries 503 on the same model step. A retry expires, belongs to
//! one session, model, and message list, and goes through admission again.

use super::{DUPLICATE, REFUSED, Session, api, wallet};
use hyper::{HeaderMap, StatusCode, header};
use ring::digest::{SHA256, digest};
use std::time::Duration;
use tokio::{
    sync::{OwnedMutexGuard, watch},
    time::Instant,
};
use vapor_providers::opencode::request::Prompt;

pub(super) const INTERRUPTED: &str =
    "The model stream stopped. Check the last result in OpenCode before continuing.";
const STOPPED: &str =
    "The retry expired or continuation is off. Review the last result in OpenCode.";
const MAX_RETRIES: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::command::opencode) enum Activity {
    Starting,
    Working,
    Idle,
    Retrying {
        reason: &'static str,
        until: Instant,
    },
    Failed(&'static str),
}

type Key = [u8; 32];

struct Retry {
    key: Key,
    model: String,
    until: Instant,
    count: u8,
    // Only an interrupted, settled generation can replace the same paid step.
    replace: bool,
}

#[derive(Default)]
pub(super) struct History {
    pub last_paid: Option<Key>,
    retry: Option<Retry>,
    superseded: std::collections::VecDeque<Key>,
}

impl History {
    pub fn invalidate(&mut self) {
        // A delayed client retry must not revive the previous request.
        if let Some(retry) = self.retry.take() {
            self.superseded.truncate(15);
            self.superseded.push_front(retry.key);
        }
    }
}

pub(super) struct Turn {
    pub history: OwnedMutexGuard<History>,
    pub key: Key,
    pub model: String,
    pub outcome: Activity,
    retry: Option<Retry>,
    works: watch::Sender<Activity>,
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.works.send_replace(self.outcome);
    }
}

pub(super) struct Failure {
    pub reason: &'static str,
    retry: Option<Duration>,
    replace: bool,
}

impl From<&'static str> for Failure {
    fn from(reason: &'static str) -> Self {
        Self {
            reason,
            retry: None,
            replace: false,
        }
    }
}

impl Failure {
    /// Safe before a paid POST, or after proving it never left this process.
    pub fn unsent(reason: &'static str) -> Self {
        let temporary = matches!(
            reason,
            api::UNAVAILABLE | api::OLLAMA_UNAVAILABLE | wallet::BUSY
        );
        Self {
            retry: temporary.then_some(Duration::ZERO),
            ..reason.into()
        }
    }

    pub fn retry_after(&self) -> Option<u64> {
        self.retry.map(|d| d.as_secs()).filter(|&n| n > 0)
    }

    pub fn interrupted(paid: bool, headers: &HeaderMap) -> Self {
        // Once streaming starts we cannot send a Retry-After header.
        let retry = Self::permitted(headers) && !headers.contains_key(header::RETRY_AFTER);
        Self {
            reason: INTERRUPTED,
            retry: retry.then_some(Duration::ZERO),
            replace: paid,
        }
    }

    fn permitted(headers: &HeaderMap) -> bool {
        headers
            .get_all("x-should-retry")
            .iter()
            .all(|v| v.as_bytes().eq_ignore_ascii_case(b"true"))
    }

    pub fn rejected(reason: &'static str, headers: &HeaderMap) -> Self {
        let delay = || {
            if !Self::permitted(headers) {
                return None;
            }
            let mut seconds = headers.get_all(header::RETRY_AFTER).iter();
            let delay = if let Some(raw) = seconds.next() {
                let n = raw.to_str().ok()?.parse::<u64>().ok()?;
                if seconds.next().is_some() || n > 60 {
                    return None;
                }
                Duration::from_secs(n)
            } else if headers.contains_key("x-ratelimit-reset") {
                return None;
            } else {
                Duration::ZERO
            };
            Some(delay)
        };
        Self {
            retry: delay(),
            ..reason.into()
        }
    }
}

impl Turn {
    pub async fn begin(
        session: &Session,
        prompt: &Prompt,
        model: &str,
    ) -> Result<Self, &'static str> {
        // Stop can return to the prompt before the old debit has settled.
        // Serialize admission so cleanup cannot overwrite the next result.
        let mut history = session.history.clone().lock_owned().await;
        let hash = digest(
            &SHA256,
            &serde_json::to_vec(prompt.messages()).map_err(|_| REFUSED)?,
        );
        let key = hash.as_ref().try_into().expect("SHA256 length");
        // [prompt.models] Keep duplicate detection independent of the model.
        // A different approved model cannot claim or cancel this retry.
        if history.superseded.contains(&key)
            || history
                .retry
                .as_ref()
                .is_some_and(|r| r.key == key && r.model != model)
        {
            return Err(DUPLICATE);
        }
        if history.retry.as_ref().is_some_and(|r| r.key != key) {
            history.invalidate();
        }
        let retry = history.retry.take();
        session.works.send_replace(Activity::Working);
        Ok(Self {
            history,
            key,
            model: model.to_owned(),
            retry,
            works: session.works.clone(),
            outcome: Activity::Idle,
        })
    }

    pub fn check_retry(&self, session: &Session) -> Result<(), &'static str> {
        if let Some(retry) = &self.retry
            && (retry.until <= Instant::now() || !session.continues())
        {
            return Err(STOPPED);
        }
        Ok(())
    }

    pub fn check_duplicate(&self) -> Result<(), &'static str> {
        if self.history.last_paid == Some(self.key)
            && !self.retry.as_ref().is_some_and(|r| r.replace)
        {
            return Err(DUPLICATE);
        }
        Ok(())
    }

    pub fn fail(&mut self, session: &Session, failure: &Failure) -> StatusCode {
        let reason = failure.reason;
        self.outcome = Activity::Failed(reason);
        let count = self.retry.as_ref().map_or(0, |r| r.count);
        let replacing = self.retry.as_ref().is_some_and(|r| r.replace);
        // One paid replacement at most, even if more transport retries remain.
        if let Some(delay) = failure.retry
            && count < MAX_RETRIES
            && !(replacing && failure.replace)
            && session.continues()
        {
            let until = Instant::now() + delay + Duration::from_secs(20);
            self.history.retry = Some(Retry {
                key: self.key,
                model: self.model.clone(),
                until,
                count: count + 1,
                replace: replacing || failure.replace,
            });
            self.outcome = Activity::Retrying { reason, until };
            return StatusCode::SERVICE_UNAVAILABLE;
        }
        StatusCode::BAD_REQUEST
    }
}
