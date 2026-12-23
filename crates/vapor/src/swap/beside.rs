// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! How many agents, commands, and tasks run beside the turn, as the client itself says it.
//!
//! Only the number leaves this process. The daemon shows it to whoever looks, and never stores it.

use super::*;

/// What starts and ends within this time isn't worth a message.
const STANDS: Duration = Duration::from_secs(1);
/// How often the client is asked, whatever it writes meanwhile.
const EVERY: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct Beside {
    tell: Option<Box<dyn Fn(u32) + Send + Sync>>,
    told: RefCell<Told>,
}

/// The number that the daemon has, and since when the client says another one.
#[derive(Default)]
struct Told {
    count: u32,
    differs: Option<Instant>,
    next: Option<Instant>,
}

impl Told {
    fn news(&mut self, count: u32, now: Instant) -> Option<u32> {
        if count == self.count {
            self.differs = None;
            return None;
        }
        // Several begin together, so the one message has the number of now.
        let differs = *self.differs.get_or_insert(now);
        if now < differs + STANDS {
            return None;
        }
        self.differs = None;
        self.count = count;
        Some(count)
    }
}

impl<T: PoolTransport + 'static> PtySessionRunner<T> {
    pub(crate) fn with_beside_callback(
        mut self,
        tell: impl Fn(u32) + Send + Sync + 'static,
    ) -> Self {
        self.beside.tell = Some(Box::new(tell));
        self
    }

    /// Passes on a number that changed. The loop calls it at every turn.
    pub(super) fn tell_beside(&self, active: &LivePty, now: Instant) {
        let mut told = self.beside.told.borrow_mut();
        if told.next.is_some_and(|next| now < next) {
            return;
        }
        told.next = Some(now + EVERY);
        if let Some(tell) = &self.beside.tell
            && let Some(count) = told.news(active.beside(), now)
        {
            tell(count);
        }
    }
}

impl LivePty {
    fn beside(&self) -> u32 {
        match self.provider {
            // Its reports name nothing, and its screen has the number.
            ProviderKind::Codex => {
                let rows = self.screen.visible_lines();
                let said = rows.iter().rev().find_map(|row| terminals(row));
                said.unwrap_or_default()
            }
            _ => {
                let reported = self.reported.as_ref();
                reported.map_or(0, ReportedStatuses::beside)
            }
        }
    }
}

/// Codex says it above its prompt, `  2 background terminals running · /ps to view · /stop to
/// close`, and during a turn, `• Working (3s • esc to interrupt) · 2 background terminals running`.
fn terminals(row: &str) -> Option<u32> {
    let rests = || row.strip_prefix("  ")?.split_once(" running · /ps");
    let said = if row.starts_with(['•', '◦']) {
        let (_, said) = row.split_once("esc to interrupt) · ")?;
        said.trim_end().strip_suffix(" running")?
    } else {
        rests()?.0
    };
    let (count, what) = said.split_once(' ')?;
    let terminals = matches!(what, "background terminal" | "background terminals");
    count.parse().ok().filter(|_| terminals)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_is_told_once_it_has_stood_for_a_second() {
        let start = Instant::now();
        let mut told = Told::default();
        let mut at = |ms, count| told.news(count, start + Duration::from_millis(ms));
        assert_eq!(at(0, 0), None);
        // It starts and ends within a second.
        assert_eq!(at(500, 1), None);
        assert_eq!(at(1_000, 0), None);
        // Twelve agents begin one after the other.
        assert_eq!(at(1_500, 1), None);
        assert_eq!(at(2_000, 7), None);
        assert_eq!(at(2_500, 12), Some(12));
        assert_eq!(at(3_000, 12), None);
        // Three of them fail, and the client ends with the others.
        assert_eq!(at(3_500, 9), None);
        assert_eq!(at(4_500, 9), Some(9));
        assert_eq!(at(5_000, 0), None);
        assert_eq!(at(6_000, 0), Some(0));
    }

    #[test]
    fn codex_says_the_number_on_its_screen() {
        for (row, count) in [
            (
                "  1 background terminal running · /ps to view · /stop to close",
                Some(1),
            ),
            (
                "  12 background terminals running · /ps to view · /stop to close",
                Some(12),
            ),
            (
                "• Working (3s • esc to interrupt) · 2 background terminals running",
                Some(2),
            ),
            (
                "◦ Running cargo test (1m 2s • esc to interrupt) · 1 background terminal running",
                Some(1),
            ),
            ("• Working (3s • esc to interrupt)", None),
            ("• 2 background terminals running", None),
            ("  2 background terminals running", None),
            ("  2 background jobs running · /ps to view", None),
            ("› 2 background terminals running · /ps to view", None),
            ("", None),
        ] {
            assert_eq!(terminals(row), count, "{row}");
        }
    }
}
