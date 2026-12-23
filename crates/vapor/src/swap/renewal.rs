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
    answer: Option<Answer>,
    retry_at: Option<u64>,
}

impl Renewal {
    pub(super) fn new(lease: &Lease, account: &AccountRecord) -> Self {
        Self {
            lease: lease.clone(),
            config_dir: account.config_dir.clone(),
            answer: None,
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
        if self.answer != Some(Answer::Lost) {
            self.answer = transport.renew_or_leave(self.lease.token, ttl).ok();
        }
        match self.answer {
            Some(Answer::Kept | Answer::Leave) => {
                self.lease.expires_at_secs = now.saturating_add(ttl);
                self.retry_at = None;
            }
            Some(Answer::Lost) => {
                if let Some(lease) =
                    reacquire(transport, &self.lease, self.config_dir.as_deref(), ttl)
                {
                    self.lease = lease;
                    self.answer = None;
                    self.retry_at = None;
                }
            }
            // A lost reply might hide a successful renewal. Keep running and retry.
            None => {}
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
            shared.0.lock().is_ok_and(|state| {
                state.renewal.as_ref().and_then(|r| r.answer) == Some(Answer::Leave)
            })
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
            let Some(line) = screen.grid().get(row) else {
                return Ok(());
            };
            (row, line.iter().collect::<String>().trim_end().to_owned())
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
        answer,
        retry_at: None,
    }
}

#[test]
fn leave_renews_the_lease_and_a_missing_reply_clears_the_reserve() {
    struct Reply(Option<Answer>);
    impl PoolTransport for Reply {
        fn renew_or_leave(&self, token: LeaseToken, ttl: u64) -> Result<Answer, String> {
            assert_eq!((token, ttl), (LeaseToken(7), 300));
            self.0.ok_or_else(|| "no reply".into())
        }
        fn renew_lease(&self, token: LeaseToken, ttl: u64) -> Result<bool, String> {
            Ok(self.renew_or_leave(token, ttl)? != Answer::Lost)
        }
        fn acquire_lease(&self, _: AcquireLeaseRequest) -> Result<Option<Lease>, String> {
            panic!("the client must keep its lease")
        }
        fn list_accounts(&self) -> Result<Vec<AccountRecord>, String> {
            panic!("only an explicit refusal can start a search")
        }
        fn release_lease(&self, _: LeaseToken) -> Result<(), String> {
            panic!("the client must keep its lease")
        }
    }

    let heartbeat = LeaseHeartbeat::default();
    heartbeat.shared.0.lock().unwrap().renewal = Some(test_renewal(None));
    let renew = |now, reply| {
        tick(&heartbeat.shared, &Reply(reply), 300, now);
        let state = heartbeat.shared.0.lock().unwrap();
        let renewal = state.renewal.as_ref().unwrap();
        (renewal.answer, renewal.lease.expires_at_secs)
    };
    let leave = Some(Answer::Leave);
    let kept = Some(Answer::Kept);
    assert_eq!(renew(100, leave), (leave, 400));
    assert_eq!(renew(199, kept), (leave, 400));
    assert_eq!(renew(200, None), (None, 400));
    assert_eq!(renew(202, kept), (None, 400));
    assert_eq!(renew(203, kept), (kept, 503));
    assert_eq!(renew(204, leave), (kept, 503));
    assert_eq!(renew(303, leave), (leave, 603));
    assert_eq!(renew(403, kept), (kept, 703));
    assert_eq!(heartbeat.current().unwrap().token, LeaseToken(7));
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
