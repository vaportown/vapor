// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the client says on its terminal about its work, and no record has: how much runs beside
//! the turn, and in Codex the command that runs right now.
//!
//! Nothing of it is stored anywhere. Of a command, only its program's name leaves this process.

use super::*;
use vapor_proto::home::Sight;
use vapor_providers::recent;

/// What starts and ends within this time isn't worth a message.
const STANDS: Duration = Duration::from_secs(1);
/// How often the terminal is looked at, whatever the client writes meanwhile.
const EVERY: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct Teller {
    tell: Option<Box<dyn Fn(Sight) + Send + Sync>>,
    told: RefCell<Option<Told>>,
}

struct Told {
    /// What the daemon has, and what the terminal says.
    sight: Sight,
    seen: Sight,
    /// The number was the daemon's one until then, and this command has run since then.
    same: Instant,
    runs: Instant,
    next: Instant,
}

impl Told {
    fn new(now: Instant) -> Self {
        Self {
            sight: Sight::default(),
            seen: Sight::default(),
            same: now,
            runs: now,
            next: now,
        }
    }

    /// What to tell the daemon now.
    fn news(&mut self, seen: Sight, now: Instant) -> Option<Sight> {
        if seen.beside == self.sight.beside {
            self.same = now;
        }
        if seen.runs != self.seen.runs {
            self.runs = now;
        }
        self.seen = seen;
        let mut sight = self.sight.clone();
        // Several begin together, so one message has the number that they come to.
        if now >= self.same + STANDS {
            sight.beside = self.seen.beside;
            self.same = now;
        }
        if now >= self.runs + STANDS {
            sight.runs.clone_from(&self.seen.runs);
        }
        (sight != self.sight).then(|| {
            self.sight = sight.clone();
            sight
        })
    }
}

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    pub(crate) fn with_sight_callback(
        mut self,
        tell: impl Fn(Sight) + Send + Sync + 'static,
    ) -> Self {
        self.sight.tell = Some(Box::new(tell));
        self
    }

    /// Passes on what changed. The loop calls it at every turn.
    pub(super) fn tell_sight(&self, active: &LivePty, now: Instant) {
        let Some(tell) = &self.sight.tell else {
            return;
        };
        let mut told = self.sight.told.borrow_mut();
        let told = told.get_or_insert_with(|| Told::new(now));
        if now < told.next {
            return;
        }
        told.next = now + EVERY;
        if let Some(sight) = told.news(active.sight(), now) {
            tell(sight);
        }
    }
}

impl LivePty {
    fn sight(&self) -> Sight {
        // The reports of Codex name nothing, and its screen does.
        if self.provider == ProviderKind::Codex {
            return codex(&self.screen.visible_lines());
        }
        let reported = self.reported.as_ref();
        Sight {
            beside: reported.map_or(0, ReportedStatuses::beside),
            runs: None,
        }
    }
}

fn codex(rows: &[String]) -> Sight {
    let terminals = rows.iter().rev().find_map(|row| terminals(row));
    let runs = runs(rows);
    // Codex counts each command from its start, also the one that its turn waits for.
    let named = u32::from(runs.is_some());
    Sight {
        beside: terminals.unwrap_or_default().saturating_sub(named),
        runs,
    }
}

/// The number in `2 background terminals running · /ps to view · /stop to close`. It stands above
/// the prompt, and during a turn behind the clock.
fn terminals(row: &str) -> Option<u32> {
    let said = match clock(row) {
        Some((_, rest)) => rest.strip_prefix(" · ")?,
        None => row.strip_prefix("  ")?,
    };
    let (count, rest) = said.split_once(' ')?;
    let rest = rest.strip_prefix("background terminal")?;
    let rest = rest.strip_prefix('s').unwrap_or(rest);
    count.parse().ok().filter(|_| rest.starts_with(" running"))
}

/// What the turn's clock says, `• Working (3s • esc to interrupt)`, and what follows it.
fn clock(row: &str) -> Option<(&str, &str)> {
    let row = row.strip_prefix(['•', '◦'])?.trim_start();
    row.split_once("esc to interrupt)")
}

/// The command that runs while the turn does nothing else. Codex folds what it did last into one
/// row right above the clock, and names what it waits for right below:
///
/// ```text
///     ▸ 15 tool calls · Running cargo test -p acme
/// • Working (6s • esc to interrupt) · 1 background terminal running
///
/// • Waiting for background terminal (9s • esc to interrupt) · 1 background terminal running
///   └ cargo test -p acme
/// ```
fn runs(rows: &[String]) -> Option<String> {
    let mut clocks = rows.iter().enumerate().rev();
    let (at, says) = clocks.find_map(|(at, row)| Some((at, clock(row)?.0)))?;
    let script = if says.starts_with("Waiting for background terminal (") {
        rows.get(at + 1)?.strip_prefix("  └ ")?
    } else {
        let above = rows[..at].iter().rfind(|row| !row.trim().is_empty())?;
        let last = above.trim_start().strip_prefix("▸ ")?;
        let last = match last.split_once(" tool calls · ") {
            Some((count, last)) if count.parse::<u32>().is_ok() => last,
            _ => last,
        };
        last.strip_prefix("Running ")?
    };
    // Another pane can stand to the right.
    let script = script.split('│').next()?.trim_end();
    // It is cut where the row ends, and half a word can be another one.
    let whole = script.strip_suffix('…').map(|cut| cut.rfind(' '));
    let whole = whole.map_or(script.len(), Option::unwrap_or_default);
    Some(recent::command(&script[..whole]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_and_a_command_are_told_once_they_have_stood_for_a_second() {
        let start = Instant::now();
        let mut told = Told::new(start);
        let mut at = |ms, beside, runs: &str| {
            let runs = (!runs.is_empty()).then(|| runs.to_owned());
            let news = told.news(Sight { beside, runs }, start + Duration::from_millis(ms))?;
            Some((news.beside, news.runs.unwrap_or_default()))
        };
        let says = |beside, runs: &str| Some((beside, runs.to_owned()));
        assert_eq!(at(0, 0, ""), None);
        // They start and end within a second.
        assert_eq!(at(500, 1, "git push"), None);
        assert_eq!(at(1_000, 0, "cargo fmt"), None);
        assert_eq!(at(1_500, 0, "cargo test"), None);
        assert_eq!(at(2_000, 0, "cargo test"), None);
        assert_eq!(at(2_500, 0, "cargo test"), says(0, "cargo test"));
        // Twelve agents begin one after the other.
        assert_eq!(at(3_000, 1, "cargo test"), None);
        assert_eq!(at(3_500, 7, "cargo test"), says(7, "cargo test"));
        assert_eq!(at(4_000, 12, "cargo test"), None);
        assert_eq!(at(4_500, 12, ""), says(12, "cargo test"));
        assert_eq!(at(5_500, 12, ""), says(12, ""));
        // Three of them fail, and the client ends with the others.
        assert_eq!(at(6_000, 9, ""), None);
        assert_eq!(at(7_000, 9, ""), says(9, ""));
        assert_eq!(at(7_500, 0, ""), None);
        assert_eq!(at(8_500, 0, ""), says(0, ""));
    }

    /// The rows are those of Codex 0.179.0, with made-up commands.
    fn sees(rows: &[&str]) -> (u32, Option<String>) {
        let rows: Vec<_> = rows.iter().map(|row| (*row).to_owned()).collect();
        let sight = codex(&rows);
        (sight.beside, sight.runs)
    }

    #[test]
    fn codex_says_the_command_that_its_turn_waits_for() {
        let clock = "◦ Working (6s • esc to interrupt)";
        let waits = |row: &str| sees(&["› Test it.", "", row, "", clock, "", "› "]).1;
        for (row, runs) in [
            ("    ▸ Running cargo test -p acme", "cargo test"),
            ("    ▸ Running sleep 22; echo the shell", "sleep"),
            ("▸ 15 tool calls · Running git push", "git push"),
            // Only the first line of a script has room, and only as much of it as fits.
            ("  ▸ Running cargo fmt …", "cargo fmt"),
            ("  ▸ Running cargo fmt && carg…", "cargo fmt"),
            ("  ▸ Running carg…", "Running a command"),
            // Somebody's words can look like a row.
            ("    ▸ Running echo ' tool calls · Running make'", "echo"),
            ("    ▸ Running git push;   │ Words beside it", "git push"),
        ] {
            assert_eq!(waits(row).as_deref(), Some(runs), "{row}");
        }
        for row in [
            "    ▸ Ran cargo test",
            "    ▸ 3 tool calls · Searching for a …",
            "▸ Worked for 7s • 2:05 PM",
            // The agent can write this.
            "• Running cargo test",
            "› ▸ Running cargo test",
        ] {
            assert_eq!(waits(row), None, "{row}");
        }
        // The agent goes on while it runs, or the turn is over.
        let runs = "    ▸ Running cargo test";
        assert_eq!(sees(&[runs, "", "• I read on.", "", clock]).1, None);
        assert_eq!(sees(&[runs, "", "› Ask Codex to do anything"]).1, None);

        let says = "• Waiting for background terminal (0s • esc to interrupt)";
        let tests = Some("cargo test".to_owned());
        assert_eq!(sees(&[says, "  └ cargo test -p acme", ""]).1, tests);
        assert_eq!(sees(&[says, "", "› "]).1, None);
        assert_eq!(sees(&[says]).1, None);
    }

    #[test]
    fn the_command_that_a_turn_waits_for_does_not_run_beside_it() {
        let clock = |count| {
            format!("• Working (6s • esc to interrupt) · {count} background terminals running")
        };
        let runs = "    ▸ Running cargo test";
        assert_eq!(sees(&[runs, &clock(3)]).0, 2);
        assert_eq!(sees(&[runs, "• I read on.", &clock(3)]).0, 3);
        // A narrow window has no room for the number.
        assert_eq!(sees(&[runs, "• Working (6s • esc to interrupt)…"]).0, 0);
    }

    #[test]
    fn codex_says_how_many_terminals_run_beside_the_turn() {
        for (row, count) in [
            (
                "  1 background terminal running · /ps to view · /stop to close",
                1,
            ),
            (
                "• Working (3s • esc to interrupt) · 12 background terminals running · /ps",
                12,
            ),
            (
                "◦ Working (1m 2s • esc to interrupt) · 2 background terminals running",
                2,
            ),
            ("• Working (3s • esc to interrupt)", 0),
            ("• 2 background terminals running", 0),
            ("  2 background jobs finished earlier", 0),
            ("› 2 background terminals running", 0),
            ("", 0),
        ] {
            assert_eq!(sees(&["", row, "", "› "]).0, count, "{row}");
        }
    }
}
