// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A session looks the same on every login. Claude Code draws in fullscreen or in the classic
//! way, and each login decides which.
//!
//! Seen in 2.1.357: in fullscreen it notes in the login that it is starting. It takes that back
//! after ten seconds, or as soon as it ends by itself. A client that is killed before then
//! can't, and the login's next start counts the note as a failure. After two of them the login
//! has no fullscreen any more, for any session. A client that is told how to draw notes
//! nothing, and the login's own answer doesn't count for it.

use portable_pty::{Child, CommandBuilder};
use std::time::{Duration, Instant};
use vapor_core::contracts::SpawnSpec;
use vapor_proto::ProviderKind;

pub(super) const FULLSCREEN: &str = "CLAUDE_CODE_NO_FLICKER";
pub(super) const CLASSIC: &str = "CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN";

/// Claude Code has taken its note back by then.
const STARTING: Duration = Duration::from_secs(12);

/// Tells the next client to draw as the session's last Claude Code did. `/tui` still changes
/// it: the client then starts itself again without the variable.
pub(super) fn keep(spec: &mut SpawnSpec, provider: ProviderKind, fullscreen: Option<bool>) {
    if let Some(on) = fullscreen.filter(|_| provider == ProviderKind::Claude) {
        let name = if on { FULLSCREEN } else { CLASSIC };
        spec.env.push((name.to_owned(), "1".to_owned()));
    }
}

/// What the session's last client drew outranks what the shell asks for.
pub(super) fn only_one(cmd: &mut CommandBuilder, spec: &SpawnSpec) {
    for (told, other) in [(FULLSCREEN, CLASSIC), (CLASSIC, FULLSCREEN)] {
        if spec.env.iter().any(|(name, _)| name == told) {
            cmd.env_remove(other);
        }
    }
}

/// How long a client that nobody waits for may take to end. One that has just started gets the
/// time to take its note back.
pub(super) fn patience(
    provider: ProviderKind,
    started: Instant,
    now: Instant,
    grace: Duration,
) -> Instant {
    let end = now + grace;
    match provider {
        ProviderKind::Claude => end.max(started + STARTING),
        _ => end,
    }
}

/// Asks a client to end.
pub(super) fn hang_up(child: &mut (dyn Child + Send + Sync)) {
    if matches!(child.try_wait(), Ok(None)) {
        // This killer only hangs up.
        let _ = child.clone_killer().kill();
    }
}

/// Waits for the end of a client that was asked to. One that is still there at `until` is
/// killed.
pub(super) fn wait_for_end(child: &mut (dyn Child + Send + Sync), until: Instant) {
    while matches!(child.try_wait(), Ok(None)) {
        if Instant::now() >= until {
            let _ = child.kill();
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.wait();
}
