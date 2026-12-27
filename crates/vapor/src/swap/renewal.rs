// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Keep a running client on its own login when sleep outlasts a lease.

use super::*;
use vapor_core::Renewal as Answer;
use vapor_proto::Lease;

const RETRY_SECS: u64 = 3;

/// The original token identifies the client to rotation and conversation tracking.
/// Only the heartbeat needs to replace the lease that counts this client.
#[derive(Clone)]
pub(super) struct Renewal {
    pub(super) lease: Lease,
    config_dir: Option<String>,
    // Losing the lease does not grant permission to spend the reserve.
    reserved: bool,
    lost: bool,
    retry_at: Option<u64>,
}

impl Renewal {
    pub(super) fn new(lease: &Lease, account: &AccountRecord) -> Self {
        Self {
            lease: lease.clone(),
            config_dir: account.config_dir.clone(),
            reserved: false,
            lost: false,
            retry_at: None,
        }
    }

    fn due(&self, now: u64, ttl: u64) -> bool {
        let every = (ttl / 3).max(1);
        let deadline = self
            .lease
            .expires_at_secs
            .saturating_sub(ttl.saturating_sub(every));
        now >= self.retry_at.unwrap_or(deadline)
    }

    fn refresh(&mut self, transport: &impl PoolTransport, ttl: u64, now: u64) {
        self.retry_at = Some(now.saturating_add(RETRY_SECS));
        if !self.lost {
            match transport.renew_or_leave(self.lease.token, ttl) {
                // A lost reply might hide a successful renewal. Keep running and retry.
                Err(_) => return,
                Ok(Answer::Lost) => self.lost = true,
                Ok(answer) => {
                    self.reserved = answer == Answer::Leave;
                    self.lease.expires_at_secs = now.saturating_add(ttl);
                    self.retry_at = None;
                    return;
                }
            }
        }
        if let Some(lease) = reacquire(transport, &self.lease, self.config_dir.as_deref(), ttl) {
            self.lease = lease;
            self.lost = false;
            self.reserved = false;
            self.retry_at = None;
        }
    }
}

pub(super) type Shared = (Mutex<HeartbeatState>, Condvar);

pub(super) fn run(shared: &Shared, transport: &impl PoolTransport, ttl: u64) {
    // Relative waits can stop during sleep. Check the wall clock after at
    // most three waking seconds, without increasing healthy renewal traffic.
    let interval = Duration::from_secs((ttl / 3).clamp(1, RETRY_SECS));
    loop {
        tick(shared, transport, ttl, now_secs());
        let (lock, wake) = shared;
        let Ok(state) = lock.lock() else { return };
        let token = state.token;
        let Ok((state, _)) =
            wake.wait_timeout_while(state, interval, |s| !s.stop && s.token == token)
        else {
            return;
        };
        if state.stop {
            return;
        }
    }
}

pub(super) fn tick(shared: &Shared, transport: &impl PoolTransport, ttl: u64, now: u64) {
    let state = || shared.0.lock().unwrap_or_else(|e| e.into_inner());
    let mut next = {
        let current = state();
        let Some(renewal) = &current.renewal else {
            return;
        };
        if current.stop || !renewal.due(now, ttl) {
            return;
        }
        renewal.clone()
    };
    // Never hold the terminal's lock during a daemon request.
    let prior = next.lease.token;
    next.refresh(transport, ttl, now);
    let mut current = state();
    if !current.stop
        && current
            .renewal
            .as_ref()
            .is_some_and(|r| r.lease.token == prior)
    {
        current.renewal = Some(next);
    } else if next.lease.token != prior {
        // The client switched or exited while the grant was in flight.
        drop(current);
        let _ = transport.release_lease(next.lease.token);
    }
}

impl LivePty {
    pub(super) fn reserved(&self) -> bool {
        self.heartbeat.as_ref().is_some_and(|shared| {
            shared
                .0
                .lock()
                .is_ok_and(|state| state.renewal.as_ref().is_some_and(|r| r.reserved))
        })
    }
}

impl LeaseHeartbeat {
    pub(super) fn current(&self) -> Option<Lease> {
        let state = self.shared.0.lock().ok()?;
        Some(state.renewal.as_ref()?.lease.clone())
    }

    /// Resolve the rotation's original token and fence late renewal replies.
    /// A declined replacement has its own token and leaves the client alone.
    pub(super) fn retire(&self, token: LeaseToken) -> LeaseToken {
        let mut state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.token == Some(token)
            && let Some(renewal) = state.renewal.take()
        {
            state.token = None;
            return renewal.lease.token;
        }
        token
    }
}

/// Draw on the host only. The client and the prompt reader must see the same editor.
#[derive(Default)]
pub(super) struct ReserveNotice {
    row: Option<usize>,
}

impl ReserveNotice {
    pub(super) fn update(
        &mut self,
        reserved: bool,
        idle: bool,
        screen: &VtScreen,
        out: &mut impl Write,
    ) -> io::Result<()> {
        if !screen.frame_complete() || reserved == self.row.is_some() {
            return Ok(());
        }
        let (cursor, col) = screen.cursor();
        let (row, text) = if reserved {
            if !idle || screen.rows() < 2 {
                return Ok(());
            }
            let row = screen
                .grid()
                .iter()
                .enumerate()
                .rev()
                .find(|(i, line)| *i != cursor && line.iter().all(|c| *c == ' '))
                .map_or(usize::from(cursor == 0), |(i, _)| i);
            self.row = Some(row);
            let line = "Press Enter to try the mission reserve.";
            (row, line[..line.len().min(screen.cols())].to_owned())
        } else {
            let row = self.row.take().unwrap();
            let Some(line) = screen.visible_lines().into_iter().nth(row) else {
                return Ok(());
            };
            (row, line)
        };
        write!(
            out,
            "\x1b[{};1H\x1b[2K{text}\x1b[{};{}H",
            row + 1,
            cursor + 1,
            col + 1
        )?;
        out.flush()
    }
}

/// Host-only blank-row status overlay while walking candidate logins at a limit.
/// Writes only to `host_out` and never touches the child PTY or `VtScreen`.
#[derive(Default)]
pub(super) struct SwitchNotice {
    row: Option<usize>,
    text: String,
}

impl SwitchNotice {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn is_shown(&self) -> bool {
        self.row.is_some()
    }

    pub(super) fn show(
        &mut self,
        host_out: &mut (impl Write + ?Sized),
        screen: &VtScreen,
        looks_on: bool,
        text: &str,
    ) -> io::Result<()> {
        if !screen.frame_complete() || looks_on || screen.rows() < 2 {
            return Ok(());
        }
        // Two leading spaces plus the text must stay strictly within cols - 1 cells
        // so the terminal never triggers auto-wrap on the last column.
        let max_text_cells = screen.cols().saturating_sub(1).saturating_sub(2);
        if max_text_cells == 0 {
            return Ok(());
        }
        let clean = label(text);
        let trimmed = clean.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let display = vapor_home::view::cut(trimmed, max_text_cells);
        let grid = screen.grid();
        let (cursor_row, cursor_col) = screen.cursor();

        if let Some(prev) = self.row {
            if prev < grid.len() && prev != cursor_row && is_blank_row(&grid[prev]) {
                if self.text == display {
                    return Ok(());
                }
                write!(
                    host_out,
                    "\x1b[?2026h\x1b[{};1H\x1b[0m\x1b[2K\x1b[0;2m  {display}\x1b[0m\x1b[{};{}H\x1b[?2026l",
                    prev + 1,
                    cursor_row + 1,
                    cursor_col + 1,
                )?;
                self.text = display;
                return host_out.flush();
            }
            let erase_prev = prev < grid.len() && is_blank_row(&grid[prev]);
            let next = blank_notice_row(grid, cursor_row);
            if !erase_prev && next.is_none() {
                self.row = None;
                self.text.clear();
                return Ok(());
            }
            write!(host_out, "\x1b[?2026h")?;
            if erase_prev {
                write!(host_out, "\x1b[{};1H\x1b[0m\x1b[2K", prev + 1)?;
            }
            if let Some(row) = next {
                write!(
                    host_out,
                    "\x1b[{};1H\x1b[0m\x1b[2K\x1b[0;2m  {display}\x1b[0m",
                    row + 1,
                )?;
                self.row = Some(row);
                self.text = display;
            } else {
                self.row = None;
                self.text.clear();
            }
            write!(
                host_out,
                "\x1b[{};{}H\x1b[?2026l",
                cursor_row + 1,
                cursor_col + 1,
            )?;
            return host_out.flush();
        }

        let Some(row) = blank_notice_row(grid, cursor_row) else {
            return Ok(());
        };
        write!(
            host_out,
            "\x1b[?2026h\x1b[{};1H\x1b[0m\x1b[2K\x1b[0;2m  {display}\x1b[0m\x1b[{};{}H\x1b[?2026l",
            row + 1,
            cursor_row + 1,
            cursor_col + 1,
        )?;
        self.row = Some(row);
        self.text = display;
        host_out.flush()
    }

    pub(super) fn clear(
        &mut self,
        host_out: &mut (impl Write + ?Sized),
        screen: &VtScreen,
    ) -> io::Result<()> {
        let Some(row) = self.row.take() else {
            return Ok(());
        };
        self.text.clear();
        let grid = screen.grid();
        if row >= grid.len() || !is_blank_row(&grid[row]) {
            return Ok(());
        }
        let (cursor_row, cursor_col) = screen.cursor();
        write!(
            host_out,
            "\x1b[?2026h\x1b[{};1H\x1b[0m\x1b[2K\x1b[{};{}H\x1b[?2026l",
            row + 1,
            cursor_row + 1,
            cursor_col + 1,
        )?;
        host_out.flush()
    }
}

fn is_blank_row(line: &[char]) -> bool {
    line.iter().all(|c| *c == ' ')
}

fn blank_notice_row(grid: &[Vec<char>], cursor_row: usize) -> Option<usize> {
    let last_non_blank = grid.iter().rposition(|line| !is_blank_row(line));
    if let Some(last) = last_non_blank
        && let Some(below) =
            ((last + 1)..grid.len()).find(|&row| row != cursor_row && is_blank_row(&grid[row]))
    {
        return Some(below);
    }
    grid.iter()
        .enumerate()
        .rev()
        .find(|(row, line)| *row != cursor_row && is_blank_row(line))
        .map(|(row, _)| row)
}

fn reacquire(
    transport: &impl PoolTransport,
    old: &Lease,
    config_dir: Option<&str>,
    ttl_secs: u64,
) -> Option<Lease> {
    let accounts = transport.list_accounts().ok()?;
    let login = accounts.iter().find(|a| a.id == old.account_id)?;
    if login.provider != old.provider || login.config_dir.as_deref() != config_dir {
        return None;
    }
    let lease = transport
        .acquire_lease(AcquireLeaseRequest {
            session_id: old.session_id.clone(),
            host_id: old.host_id.clone(),
            provider: old.provider,
            tier: old.tier,
            exclude_accounts: accounts
                .into_iter()
                .filter(|a| a.id != old.account_id)
                .map(|a| a.id)
                .collect(),
            allow_model_fallback: false,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs,
        })
        .ok()??;
    // A login added after the list was read could win the lease.
    if lease.account_id != old.account_id
        || lease.provider != old.provider
        || lease.tier != old.tier
        || lease.session_id != old.session_id
        || lease.host_id != old.host_id
        || lease.token == old.token
        || lease.expires_at_secs <= now_secs()
    {
        let _ = transport.release_lease(lease.token);
        return None;
    }
    Some(lease)
}

#[cfg(test)]
pub(super) fn test_renewal(answer: Option<Answer>) -> Renewal {
    Renewal {
        lease: Lease {
            token: LeaseToken(7),
            session_id: SessionId("session".into()),
            host_id: HostId("local".into()),
            account_id: AccountId("codex:a".into()),
            provider: ProviderKind::Codex,
            tier: ModelTier::Frontier,
            acquired_at_secs: 0,
            expires_at_secs: 300,
        },
        config_dir: None,
        reserved: answer == Some(Answer::Leave),
        lost: answer == Some(Answer::Lost),
        retry_at: None,
    }
}

#[test]
fn the_reserve_notice_waits_for_idle_and_preserves_the_editor() {
    for cols in [40, 60, 80] {
        let mut screen = VtScreen::new(6, cols, 0);
        screen.feed(b"Last result\r\n\r\n> unsent draft");
        let mut host = VtScreen::new(6, cols, 0);
        host.feed(b"Last result\r\n\r\n> unsent draft");
        let mut notice = ReserveNotice::default();
        let mut output = Vec::new();
        notice.update(true, false, &screen, &mut output).unwrap();
        assert!(output.is_empty());
        notice.update(true, true, &screen, &mut output).unwrap();
        host.feed(&output);
        assert!(host.tail_text(6).contains("Enter"));
        assert_eq!(host.cursor(), screen.cursor());
        assert_eq!(host.visible_lines()[2], "> unsent draft");
        output.clear();
        notice.update(true, true, &screen, &mut output).unwrap();
        assert!(output.is_empty());
        notice.update(false, true, &screen, &mut output).unwrap();
        host.feed(&output);
        assert_eq!(host.grid(), screen.grid());
        assert_eq!(host.cursor(), screen.cursor());
    }
}

#[test]
fn switch_notice_uses_blank_row_only_restores_cursor_and_never_touches_vt_screen() {
    for cols in [40usize, 60, 80] {
        // 1. Blank row below the last non-blank row is preferred, cursor restored, VtScreen untouched.
        let mut screen = VtScreen::new(8, cols, 0);
        screen.feed(b"Last result\r\n\r\n> unsent draft");
        let before_grid = screen.grid().to_vec();
        let before_cursor = screen.cursor();
        let mut host = VtScreen::new(8, cols, 0);
        host.feed(b"Last result\r\n\r\n> unsent draft");

        let mut notice = SwitchNotice::new();
        assert!(!notice.is_shown());

        // Never writes when looks_on is true.
        let mut out = Vec::new();
        notice
            .show(&mut out, &screen, true, "Looking for a login with room")
            .unwrap();
        assert!(out.is_empty());
        assert!(!notice.is_shown());

        // Never writes during an incomplete synchronized frame.
        let mut mid_frame = VtScreen::new(8, cols, 0);
        mid_frame.feed(b"Last result\r\n\r\n> unsent draft\x1b[?2026h");
        assert!(!mid_frame.frame_complete());
        notice
            .show(&mut out, &mid_frame, false, "Looking for a login with room")
            .unwrap();
        assert!(out.is_empty());
        assert!(!notice.is_shown());

        // Normal show picks row 3 (first blank row below row 2).
        notice
            .show(&mut out, &screen, false, "Looking for a login with room")
            .unwrap();
        assert!(notice.is_shown());
        let wire = String::from_utf8(out.clone()).unwrap();
        assert!(
            !wire.contains("\x1b7") && !wire.contains("\x1b8"),
            "{wire:?}"
        );
        assert!(!wire.contains("[vapor] "), "{wire:?}");
        assert!(wire.starts_with("\x1b[?2026h") && wire.ends_with("\x1b[?2026l"));
        assert!(wire.contains("\x1b[0;2m  Looking for a login with room\x1b[0m"));
        // Original VtScreen is untouched.
        assert_eq!(screen.grid(), before_grid.as_slice());
        assert_eq!(screen.cursor(), before_cursor);

        // Mirror host VtScreen shows the notice on row 3 only and restores cursor.
        host.feed(&out);
        assert!(host.frame_complete());
        assert_eq!(host.cursor(), screen.cursor());
        assert_eq!(host.visible_lines()[3], "  Looking for a login with room");
        for r in 0..8 {
            if r != 3 {
                assert_eq!(host.grid()[r], screen.grid()[r], "cols={cols} row={r}");
            }
        }

        // Updating text replaces row 3 in place and truncates strictly within cols - 1.
        out.clear();
        let long_text = format!(
            "Switching to a-very-long-account-label-exceeding-width-{}",
            "x".repeat(cols)
        );
        notice.show(&mut out, &screen, false, &long_text).unwrap();
        assert!(notice.is_shown());
        host.feed(&out);
        assert_eq!(host.cursor(), screen.cursor());
        // Last column must remain untouched (no wrap onto row 4).
        assert_eq!(host.grid()[3][cols - 1], ' ');
        assert!(host.visible_lines()[3].starts_with("  Switching to "));
        for r in 0..8 {
            if r != 3 {
                assert_eq!(host.grid()[r], screen.grid()[r], "cols={cols} row={r}");
            }
        }

        // Duplicate show with identical text writes zero bytes.
        out.clear();
        notice.show(&mut out, &screen, false, &long_text).unwrap();
        assert!(out.is_empty());

        // Wide Unicode text and embedded control characters are sanitized and never wrap.
        out.clear();
        let wide_text = format!("Switching to \x1b[31m{}", "中".repeat(cols));
        notice.show(&mut out, &screen, false, &wide_text).unwrap();
        host.feed(&out);
        assert_eq!(host.cursor(), screen.cursor());
        assert_eq!(host.grid()[3][cols - 1], ' ');
        for r in 0..8 {
            if r != 3 {
                assert_eq!(host.grid()[r], screen.grid()[r], "cols={cols} row={r}");
            }
        }

        // If the cursor moves onto the previously drawn row, the old row is cleared and
        // the notice moves to another blank row without leaving ghost text behind.
        let mut moved_screen = screen.clone();
        moved_screen.feed(b"\x1b[4;1H");
        assert_eq!(moved_screen.cursor(), (3, 0));
        host.feed(b"\x1b[4;1H");
        out.clear();
        notice
            .show(&mut out, &moved_screen, false, "Trying another login")
            .unwrap();
        assert!(notice.is_shown());
        host.feed(&out);
        assert_eq!(host.cursor(), moved_screen.cursor());
        assert_eq!(host.visible_lines()[3], "");
        assert_eq!(host.visible_lines()[4], "  Trying another login");

        // Clear restores the host screen bit-for-bit and resets shown state.
        out.clear();
        notice.clear(&mut out, &moved_screen).unwrap();
        assert!(!notice.is_shown());
        let clear_wire = String::from_utf8(out.clone()).unwrap();
        assert!(
            !clear_wire.contains("\x1b7") && !clear_wire.contains("\x1b8"),
            "{clear_wire:?}"
        );
        host.feed(&out);
        assert_eq!(host.grid(), moved_screen.grid());
        assert_eq!(host.cursor(), moved_screen.cursor());

        // Second clear writes zero bytes.
        out.clear();
        notice.clear(&mut out, &screen).unwrap();
        assert!(out.is_empty());

        // 2. When no blank row exists below the last non-blank row, fallback picks
        // the bottom-most blank row != cursor_row.
        let mut with_footer = VtScreen::new(6, cols, 0);
        with_footer.feed(b"Row 0\r\n\r\nRow 2\r\n\r\nFooter 4\r\nFooter 5\x1b[3;6H");
        assert_eq!(with_footer.cursor(), (2, 5));
        let mut host_footer = VtScreen::new(6, cols, 0);
        host_footer.feed(b"Row 0\r\n\r\nRow 2\r\n\r\nFooter 4\r\nFooter 5\x1b[3;6H");
        let mut footer_notice = SwitchNotice::new();
        out.clear();
        footer_notice
            .show(&mut out, &with_footer, false, "Trying another login")
            .unwrap();
        assert!(footer_notice.is_shown());
        host_footer.feed(&out);
        assert_eq!(host_footer.visible_lines()[3], "  Trying another login");
        assert_eq!(host_footer.cursor(), with_footer.cursor());

        // 3. Dense fullscreen TUI with zero blank rows != cursor writes zero bytes.
        let mut dense = VtScreen::new(4, cols, 0);
        dense.feed(b"Row 0\r\nRow 1\r\nRow 2\r\nRow 3");
        let mut dense_notice = SwitchNotice::new();
        out.clear();
        dense_notice
            .show(&mut out, &dense, false, "Looking for a login with room")
            .unwrap();
        assert!(out.is_empty());
        assert!(!dense_notice.is_shown());

        // Only blank row is cursor_row: still writes zero bytes.
        let mut only_cursor_blank = VtScreen::new(4, cols, 0);
        only_cursor_blank.feed(b"Row 0\r\nRow 1\r\nRow 2\r\n");
        assert_eq!(only_cursor_blank.cursor().0, 3);
        out.clear();
        dense_notice
            .show(
                &mut out,
                &only_cursor_blank,
                false,
                "Looking for a login with room",
            )
            .unwrap();
        assert!(out.is_empty());
        assert!(!dense_notice.is_shown());
    }
}

#[test]
fn switch_notice_clear_skips_non_blank_row() {
    let mut screen = VtScreen::new(6, 60, 0);
    screen.feed(b"Row 0\r\nRow 1\x1b[2;6H");
    let mut notice = SwitchNotice::new();
    let mut out = Vec::new();
    notice
        .show(&mut out, &screen, false, "Looking for a login with room")
        .unwrap();
    assert!(notice.is_shown());
    assert_eq!(notice.row, Some(2));

    // The client writes content onto row 2 before clear runs.
    screen.feed(b"\x1b[3;1HClient output\x1b[2;6H");
    out.clear();
    notice.clear(&mut out, &screen).unwrap();
    assert!(
        out.is_empty(),
        "clear must not erase a non-blank row: {out:?}"
    );
    assert!(!notice.is_shown());
}
