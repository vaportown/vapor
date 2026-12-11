// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Who sent a `/v2` write, and the tokens the daemon issues besides the person's
//! local token: for each wrapped session, a wrapper token that Vapor's wrapper holds
//! in its memory and uses for that session's lifecycle reports, and a session token
//! for the agent inside the session.
//!
//! Both are issued in the answer to the first report sent with the local token for a
//! session, and again only to a repeat of that same report, and live in the daemon's
//! memory only, until it restarts or drops the pair for room. A daemon that restarts forgets them; the wrapper finds
//! out from the 401 on its next report and presents the local token again, which
//! the daemon writes afresh at each start, and receives a new pair. Holding them in
//! memory means no copy of a token is ever on disk.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex as StdMutex;

/// Who wrote a request, as its token says. The page guard adds it to every request
/// that changes state; routes take the writer from here, never from the body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Writer {
    /// The local token, or the daemon's `--auth-token`.
    Person,
    /// Vapor's wrapper for one session, named by the wrapper's session id.
    Wrapper { session: String },
    /// The agent inside one session, named by the wrapper's session id.
    Session { session: String },
}

impl Writer {
    /// How the refusal of a write this writer may not make reads.
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Person => "the local token",
            Self::Wrapper { .. } => "a wrapper token",
            Self::Session { .. } => "a session token",
        }
    }
}

const WRAPPER_PREFIX: &str = "vapor-wrapper-";
const SESSION_PREFIX: &str = "vapor-session-";
/// Hex digits in a token's public id, which finds it, and in its secret, which is
/// compared in constant time.
const ID_LEN: usize = 16;
const SECRET_LEN: usize = 64;

/// The most sessions the daemon holds tokens for. Past it the least recently used
/// pair is dropped; its wrapper presents the local token again on its next report.
pub(crate) const MAX_SESSIONS: usize = 1024;

/// How many report ids the daemon remembers per session, so a repeat is answered
/// without being applied again even when the log could not record the first.
const REMEMBERED_REPORTS: usize = 64;

/// One session's pair, and the report ids it has applied.
struct Pair {
    selection: Option<(String, vapor_proto::selection_effects::SelectionPresence)>,
    wrapper_id: String,
    session_id: String,
    wrapper: String,
    session: String,
    used: u64,
    reports: VecDeque<String>,
    /// The report whose answer carried the pair. Only its repeat receives it again.
    issued_for: String,
}

/// What a token id points at.
struct Entry {
    session: String,
    secret: String,
    wrapper: bool,
}

/// A report the daemon applied to the session table and broadcast, whose log event
/// the store did not take. Its repeat records the event and changes nothing else.
pub(crate) struct Unlogged {
    pub(crate) event: vapor_proto::PoolEvent,
    /// The session record the event was filed under when it was applied.
    pub(crate) record: Option<String>,
}

/// The most reports held for a repeat to record. Past it the oldest goes, and its
/// repeat is applied afresh.
const MAX_UNLOGGED: usize = 256;

#[derive(Default)]
struct Tokens {
    pairs: HashMap<String, Pair>,
    by_id: HashMap<String, Entry>,
    clock: u64,
    unlogged: VecDeque<(String, String, Unlogged)>,
}

impl Tokens {
    fn touch(&mut self, session: &str) {
        self.clock += 1;
        let clock = self.clock;
        if let Some(pair) = self.pairs.get_mut(session) {
            pair.used = clock;
        }
    }

    fn drop_pair(&mut self, session: &str) {
        if let Some(pair) = self.pairs.remove(session) {
            self.by_id.remove(&pair.wrapper_id);
            self.by_id.remove(&pair.session_id);
        }
    }
}

/// The daemon's issued tokens.
#[derive(Default)]
pub(crate) struct TokenNotes {
    inner: StdMutex<Tokens>,
}

impl std::fmt::Debug for TokenNotes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print a token.
        f.write_str("TokenNotes")
    }
}

fn random_hex(len: usize) -> std::io::Result<String> {
    let mut hex = crate::local_auth::generate()?;
    hex.truncate(len);
    Ok(hex)
}

fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|b| b.is_ascii_hexdigit())
}

impl TokenNotes {
    fn lock(&self) -> std::sync::MutexGuard<'_, Tokens> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The wrapper and session tokens for `session`, for the person's report `report`:
    /// a new pair when the session has none, the pair again when `report` is the one
    /// it was issued to (a repeat after a lost answer), and nothing otherwise, so a
    /// second program holding the local token cannot fetch a live session's tokens.
    pub(crate) fn issue(
        &self,
        session: &str,
        report: &str,
    ) -> std::io::Result<Option<(String, String)>> {
        let mut tokens = self.lock();
        tokens.touch(session);
        if let Some(pair) = tokens.pairs.get(session) {
            return Ok(
                (pair.issued_for == report).then(|| (pair.wrapper.clone(), pair.session.clone()))
            );
        }
        if tokens.pairs.len() >= MAX_SESSIONS
            && let Some(oldest) = tokens
                .pairs
                .iter()
                .min_by_key(|(_, pair)| pair.used)
                .map(|(session, _)| session.clone())
        {
            tokens.drop_pair(&oldest);
        }
        let (wrapper_id, session_id) = (random_hex(ID_LEN)?, random_hex(ID_LEN)?);
        let (wrapper_secret, session_secret) = (random_hex(SECRET_LEN)?, random_hex(SECRET_LEN)?);
        let pair = Pair {
            selection: None,
            wrapper: format!("{WRAPPER_PREFIX}{wrapper_id}.{wrapper_secret}"),
            session: format!("{SESSION_PREFIX}{session_id}.{session_secret}"),
            wrapper_id: wrapper_id.clone(),
            session_id: session_id.clone(),
            used: tokens.clock,
            reports: VecDeque::new(),
            issued_for: report.to_owned(),
        };
        let answer = (pair.wrapper.clone(), pair.session.clone());
        for (id, secret, wrapper) in [
            (wrapper_id, wrapper_secret, true),
            (session_id, session_secret, false),
        ] {
            tokens.by_id.insert(
                id,
                Entry {
                    session: session.to_owned(),
                    secret,
                    wrapper,
                },
            );
        }
        tokens.pairs.insert(session.to_owned(), pair);
        Ok(Some(answer))
    }

    /// Holds a report whose log event the store did not take, for its repeat.
    pub(crate) fn hold_unlogged(&self, session: &str, id: &str, unlogged: Unlogged) {
        let mut tokens = self.lock();
        if tokens.unlogged.len() >= MAX_UNLOGGED {
            tokens.unlogged.pop_front();
        }
        tokens
            .unlogged
            .push_back((session.to_owned(), id.to_owned(), unlogged));
    }

    /// Takes the held report `id` of `session`, if the daemon holds it.
    pub(crate) fn take_unlogged(&self, session: &str, id: &str) -> Option<Unlogged> {
        let mut tokens = self.lock();
        let at = tokens
            .unlogged
            .iter()
            .position(|(s, i, _)| s == session && i == id)?;
        tokens.unlogged.remove(at).map(|(_, _, held)| held)
    }

    /// The writer a presented token stands for, if the daemon issued it. The public
    /// id finds the token; the secret is compared in constant time.
    pub(crate) fn resolve(&self, presented: &str) -> Option<Writer> {
        let (wrapper, rest) = match presented.strip_prefix(WRAPPER_PREFIX) {
            Some(rest) => (true, rest),
            None => (false, presented.strip_prefix(SESSION_PREFIX)?),
        };
        let (id, secret) = rest.split_once('.')?;
        if !is_hex(id, ID_LEN) || !is_hex(secret, SECRET_LEN) {
            return None;
        }
        let mut tokens = self.lock();
        let entry = tokens.by_id.get(id)?;
        if entry.wrapper != wrapper
            || !crate::http::constant_time_eq(entry.secret.as_bytes(), secret.as_bytes())
        {
            return None;
        }
        let session = entry.session.clone();
        tokens.touch(&session);
        Some(if wrapper {
            Writer::Wrapper { session }
        } else {
            Writer::Session { session }
        })
    }

    /// Attest the live wrapper's own task and child, inside its authenticated receive request.
    /// A new child, a changed binding or a new enrollment gets a fresh independent generation.
    pub(crate) fn register_selection_recipient(
        &self,
        session: &str,
        bearer: &str,
        presence: &vapor_proto::selection_effects::SelectionPresence,
    ) -> Option<String> {
        let mut tokens = self.lock();
        let pair = tokens.pairs.get_mut(session)?;
        if !crate::http::constant_time_eq(pair.wrapper.as_bytes(), bearer.as_bytes()) {
            return None;
        }
        if pair.selection.as_ref().is_none_or(|(_, p)| p != presence) {
            let nonce = random_hex(32).ok()?;
            pair.selection = Some((nonce, presence.clone()));
        }
        pair.selection
            .as_ref()
            .map(|(generation, _)| generation.clone())
    }

    pub(crate) fn disclosure_generation(
        &self,
        session: &str,
    ) -> Option<(String, vapor_proto::selection_effects::SelectionPresence)> {
        self.lock().pairs.get(session)?.selection.clone()
    }

    pub(crate) fn selection_recipient_current(
        &self,
        session: &str,
        generation: &str,
        presence: &vapor_proto::selection_effects::SelectionPresence,
    ) -> bool {
        self.lock()
            .pairs
            .get(session)
            .and_then(|pair| pair.selection.as_ref())
            .is_some_and(|(current, p)| current == generation && p == presence)
    }

    /// Whether `session` has applied the report `id` since its pair was issued.
    pub(crate) fn applied(&self, session: &str, id: &str) -> bool {
        self.lock()
            .pairs
            .get(session)
            .is_some_and(|pair| pair.reports.iter().any(|seen| seen == id))
    }

    /// Notes that `session` applied the report `id`.
    pub(crate) fn note_applied(&self, session: &str, id: &str) {
        if let Some(pair) = self.lock().pairs.get_mut(session) {
            if pair.reports.len() >= REMEMBERED_REPORTS {
                pair.reports.pop_front();
            }
            pair.reports.push_back(id.to_owned());
        }
    }

    /// How many sessions hold a pair. For tests.
    #[cfg(test)]
    pub(crate) fn sessions(&self) -> usize {
        self.lock().pairs.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec[verify trigger.owner.from-token]
    #[test]
    fn a_token_resolves_only_to_the_writer_and_session_it_was_issued_for() {
        let notes = TokenNotes::default();
        let (wrapper, session) = notes.issue("s1", "r1").unwrap().unwrap();
        assert_ne!(wrapper, session);
        assert_eq!(
            notes.resolve(&wrapper),
            Some(Writer::Wrapper {
                session: "s1".into()
            })
        );
        assert_eq!(
            notes.resolve(&session),
            Some(Writer::Session {
                session: "s1".into()
            })
        );
        // A repeat of the report the pair was issued to gets the same pair; any other
        // report for the session gets none; another session gets its own.
        assert_eq!(
            notes.issue("s1", "r1").unwrap(),
            Some((wrapper.clone(), session.clone()))
        );
        assert_eq!(notes.issue("s1", "r2").unwrap(), None);
        let (other, _) = notes.issue("s2", "r1").unwrap().unwrap();
        assert_eq!(
            notes.resolve(&other),
            Some(Writer::Wrapper {
                session: "s2".into()
            })
        );
        // A wrong secret, a kind swapped onto another id, and junk resolve to nothing.
        let mut wrong = wrapper.clone();
        let last = wrong.pop().unwrap();
        wrong.push(if last == '0' { '1' } else { '0' });
        assert_eq!(notes.resolve(&wrong), None);
        let swapped = wrapper.replacen(WRAPPER_PREFIX, SESSION_PREFIX, 1);
        assert_eq!(notes.resolve(&swapped), None);
        for junk in [
            "",
            "vapor-wrapper-",
            "vapor-wrapper-x.y",
            &format!("{wrapper}x"),
        ] {
            assert_eq!(notes.resolve(junk), None, "{junk}");
        }
        // Debug output never shows a token.
        assert!(!format!("{notes:?}").contains(&wrapper));
    }

    #[test]
    fn past_the_limit_the_least_recently_used_pair_goes() {
        let notes = TokenNotes::default();
        let (first, _) = notes.issue("s0", "r").unwrap().unwrap();
        let (second, _) = notes.issue("s1", "r").unwrap().unwrap();
        for n in 2..MAX_SESSIONS {
            notes.issue(&format!("s{n}"), "r").unwrap();
        }
        // s0 was used last, so s1 is the oldest when one more arrives.
        assert!(notes.resolve(&first).is_some());
        notes.issue("one-more", "r").unwrap();
        assert_eq!(notes.sessions(), MAX_SESSIONS);
        assert!(notes.resolve(&first).is_some());
        assert_eq!(notes.resolve(&second), None);
        // The evicted session's next report with the local token gets a new pair.
        assert!(notes.issue("s1", "r9").unwrap().is_some());
        assert!(!notes.applied("s1", "r"));
        notes.note_applied("s0", "r");
        assert!(notes.applied("s0", "r"));
    }
}
