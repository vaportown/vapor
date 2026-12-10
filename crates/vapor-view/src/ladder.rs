// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The transport ladder as a pure state machine.
//!
//! A view prefers a direct path between the devices. When it cannot have one, it
//! goes through a TURN server, reached over UDP, then TCP, then TLS on 443. Below a
//! usable link, or with no path at all, it falls to JPEG stills. The ladder decides
//! which step to try next from inputs the caller gives it: time, allocation results,
//! the reflexive address, connection results, silence, round trips, and loss. It
//! sends nothing itself.
//!
//! Gathering starts the TURN transports a stagger apart and keeps them all running,
//! so a slow link reaches TLS on 443 too: the gather lasts a number of round trips,
//! not a fixed time. A view on a worse rung than it could have, after a transient
//! loss, climbs back: it probes the better rungs after a wait that doubles after each
//! failed climb, with jitter from a seeded source. A view on stills probes the same
//! way. While no WebRTC path is live, [`Ladder::rung`] is [`Rung::Stills`], and the
//! caller keeps stills running.

use crate::turn::RelayTransport;
use std::collections::{BTreeSet, VecDeque};
use std::time::{Duration, Instant};

/// The path a live view uses, as the viewer's status mark shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rung {
    Direct,
    Relayed(RelayTransport),
    Stills,
}

impl Rung {
    /// Lower is better.
    pub fn rank(self) -> u8 {
        match self {
            Self::Direct => 0,
            Self::Relayed(RelayTransport::Udp) => 1,
            Self::Relayed(RelayTransport::Tcp) => 2,
            Self::Relayed(RelayTransport::Tls) => 3,
            Self::Stills => 4,
        }
    }
}

/// Which candidates a view may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// Direct first, relayed when ICE finds no direct pair.
    Any,
    /// Relayed only, as a forced-TURN test or a person's setting asks.
    RelayOnly,
}

/// The longest round-trip sample the ladder takes; a longer one counts as this.
pub const MAX_RTT_SAMPLE: Duration = Duration::from_secs(2);

/// Timings and thresholds of the ladder. Limits that depend on the link are a number
/// of round trips with a floor; before any round trip is measured, `assumed_rtt`
/// stands in, set for a poor mobile link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LadderConfig {
    /// Time between starting one TURN transport and the next.
    pub stagger: Duration,
    pub assumed_rtt: Duration,
    /// Round trips a gather waits after its last transport started.
    pub gather_rounds: u32,
    /// ICE and DTLS may take this many round trips, and at least `connect_floor`.
    pub connect_rounds: u32,
    pub connect_floor: Duration,
    /// A live path that carried nothing for this many round trips, and at least
    /// `silence_floor`, has dropped.
    pub silence_rounds: u32,
    pub silence_floor: Duration,
    /// A link below `min_kbps` or above `max_loss_permille` for this long falls to stills.
    pub poor_after: Duration,
    pub min_kbps: u32,
    pub max_loss_permille: u16,
    /// The first wait before climbing back or probing from stills.
    pub first_climb: Duration,
    /// The longest wait between climbs.
    pub max_backoff: Duration,
}

impl Default for LadderConfig {
    fn default() -> Self {
        Self {
            stagger: Duration::from_millis(250),
            assumed_rtt: Duration::from_millis(300),
            gather_rounds: 6,
            connect_rounds: 30,
            connect_floor: Duration::from_secs(10),
            silence_rounds: 10,
            silence_floor: Duration::from_secs(3),
            poor_after: Duration::from_secs(5),
            min_kbps: 400,
            max_loss_permille: 150,
            first_climb: Duration::from_secs(10),
            max_backoff: Duration::from_secs(300),
        }
    }
}

/// Something the ladder learned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    RelayAllocated(RelayTransport),
    /// The allocation could not be made.
    RelayFailed(RelayTransport),
    /// An allocation that was made is gone; a new one uses the current credentials.
    RelayLost(RelayTransport),
    /// The reflexive address lookup settled, with or without an address.
    Reflexive,
    /// A measured round trip on any path.
    RoundTrip(Duration),
    /// ICE and DTLS are up on this path.
    Connected(Rung),
    /// The path carried something: media, data, or a keepalive.
    Heard,
    /// A measurement of the link over the last interval. `kbps` is the capacity the
    /// sender estimates, when this end knows it.
    Quality {
        kbps: Option<u32>,
        loss_permille: u16,
    },
}

/// Something the caller must do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Start an allocation on the TURN server over this transport.
    Allocate(RelayTransport),
    /// Drop the allocation, made or pending, over this transport.
    Release(RelayTransport),
    /// Look up the reflexive address of the local sockets, then report
    /// [`Input::Reflexive`].
    Reflect,
    /// Candidates are ready: offer the host and reflexive candidates when `direct`,
    /// and the relayed candidates of `relays`. An offer after the first is an ICE
    /// restart.
    Gathered {
        direct: bool,
        relays: Vec<RelayTransport>,
    },
    /// The path in use changed.
    Rung(Rung),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// The view's first path.
    Start,
    /// The live path dropped.
    Fall,
    /// Try a better rung while the current one stays up.
    Climb,
    /// ICE is trying a better relay. The previous allocation is held outside this offer.
    ReplaceRelay,
    /// A second restart is bringing the held allocation back after a failed replacement.
    RestoreRelay,
    /// Try to leave stills.
    Probe,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Gather {
    purpose: Purpose,
    direct: bool,
    /// The transports to try, best first.
    candidates: Vec<RelayTransport>,
    started: Vec<RelayTransport>,
    failed: BTreeSet<RelayTransport>,
    next_start: Instant,
    ends: Instant,
    reflex_pending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    Connecting {
        purpose: Purpose,
        ends: Instant,
        direct: bool,
    },
    Stills {
        probe_at: Instant,
    },
    Gathering(Gather),
    Live {
        poor_since: Option<Instant>,
    },
    Idle,
}

/// The ladder of one view, on the side that gathers relayed candidates.
#[derive(Debug, Clone)]
pub struct Ladder {
    config: LadderConfig,
    policy: Policy,
    /// The TURN transports the caller has servers for, in ladder order.
    transports: Vec<RelayTransport>,
    phase: Phase,
    rung: Option<Rung>,
    heard: Instant,
    /// Allocations in place.
    held: BTreeSet<RelayTransport>,
    backoff: Duration,
    climb_at: Option<Instant>,
    rtt: Option<Duration>,
    rng: u64,
    actions: VecDeque<Action>,
}

impl Ladder {
    /// `seed` drives the jitter of climb and probe waits.
    pub fn new(
        config: LadderConfig,
        policy: Policy,
        mut transports: Vec<RelayTransport>,
        seed: u64,
        now: Instant,
    ) -> Self {
        transports.sort();
        transports.dedup();
        Self {
            config,
            policy,
            transports,
            phase: Phase::Idle,
            rung: None,
            heard: now,
            held: BTreeSet::new(),
            backoff: config.first_climb,
            climb_at: None,
            rtt: None,
            rng: seed,
            actions: VecDeque::new(),
        }
    }

    /// The rung in use: `None` until the first gather and connection end.
    pub fn rung(&self) -> Option<Rung> {
        self.rung
    }

    /// The round trip the ladder plans with.
    pub fn rtt(&self) -> Duration {
        self.rtt.unwrap_or(self.config.assumed_rtt)
    }

    fn connect_limit(&self) -> Duration {
        (self.rtt() * self.config.connect_rounds).max(self.config.connect_floor)
    }

    fn silence_limit(&self) -> Duration {
        (self.rtt() * self.config.silence_rounds).max(self.config.silence_floor)
    }

    /// SplitMix64: a small, seeded source for jitter.
    fn next_random(&mut self) -> u64 {
        self.rng = self.rng.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.rng;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// `wait` scaled by a factor from 0.8 to 1.2.
    fn jittered(&mut self, wait: Duration) -> Duration {
        let unit = (self.next_random() >> 11) as f64 / (1u64 << 53) as f64;
        wait.mul_f64(0.8 + 0.4 * unit)
    }

    fn back_off(&mut self) {
        self.backoff = (self.backoff * 2).min(self.config.max_backoff);
    }

    fn set_rung(&mut self, rung: Rung) {
        if self.rung != Some(rung) {
            self.rung = Some(rung);
            self.actions.push_back(Action::Rung(rung));
        }
    }

    fn release(&mut self, transport: RelayTransport) {
        self.held.remove(&transport);
        self.actions.push_back(Action::Release(transport));
    }

    fn relay_in_use(&self) -> Option<RelayTransport> {
        match self.rung {
            Some(Rung::Relayed(t)) => Some(t),
            _ => None,
        }
    }

    /// Begin gathering.
    pub fn start(&mut self, now: Instant) {
        self.heard = now;
        let all = self.transports.clone();
        self.begin_gather(now, Purpose::Start, self.policy == Policy::Any, all);
    }

    fn begin_gather(
        &mut self,
        now: Instant,
        purpose: Purpose,
        direct: bool,
        candidates: Vec<RelayTransport>,
    ) {
        let to_start = candidates.iter().filter(|t| !self.held.contains(t)).count();
        let staggered =
            self.config.stagger * u32::try_from(to_start.saturating_sub(1)).unwrap_or(0);
        let ends = now + staggered + self.rtt() * self.config.gather_rounds;
        if direct {
            self.actions.push_back(Action::Reflect);
        }
        self.phase = Phase::Gathering(Gather {
            purpose,
            direct,
            candidates,
            started: Vec::new(),
            failed: BTreeSet::new(),
            next_start: now,
            ends,
            reflex_pending: direct,
        });
        self.advance_gather(now);
    }

    fn advance_gather(&mut self, now: Instant) {
        let Phase::Gathering(gather) = &mut self.phase else {
            return;
        };
        for t in gather.candidates.clone() {
            if gather.started.contains(&t) {
                if self.held.contains(&t) {
                    // A better transport is in place: start nothing worse.
                    break;
                }
                continue;
            }
            if self.held.contains(&t) {
                gather.started.push(t);
                break;
            }
            if now < gather.next_start {
                break;
            }
            gather.started.push(t);
            gather.next_start = now + self.config.stagger;
            self.actions.push_back(Action::Allocate(t));
        }
        let best = gather
            .candidates
            .iter()
            .position(|t| self.held.contains(t) && gather.started.contains(t));
        let settled = match best {
            Some(i) => gather.candidates[..i]
                .iter()
                .all(|t| gather.failed.contains(t)),
            None => gather.candidates.iter().all(|t| gather.failed.contains(t)),
        };
        if (settled && !gather.reflex_pending) || now >= gather.ends {
            let gather = gather.clone();
            self.finish_gather(now, gather);
        }
    }

    fn finish_gather(&mut self, now: Instant, gather: Gather) {
        let in_use = self.relay_in_use();
        let best = gather
            .candidates
            .iter()
            .copied()
            .find(|t| self.held.contains(t) && gather.started.contains(t));
        // Allocations this gather started that will not be offered.
        for t in gather.started.clone() {
            if Some(t) != best
                && Some(t) != in_use
                && (self.held.contains(&t) || !gather.failed.contains(&t))
            {
                self.release(t);
            }
        }
        let mut purpose = gather.purpose;
        let mut relays: Vec<_> = best.into_iter().collect();
        if purpose == Purpose::Climb
            && let Some(current) = in_use
        {
            if best.is_some() {
                // ICE prefers the older candidate of the same kind, even after a restart.
                // Keep its allocation alive but leave it out of this offer.
                purpose = Purpose::ReplaceRelay;
            } else if gather.direct {
                // Direct candidates outrank relays; keep the current path in this offer.
                relays.push(current);
            }
        }
        let nothing_new = best.is_none() && !gather.direct;
        if nothing_new {
            match gather.purpose {
                Purpose::Climb => self.climb_failed(now),
                _ => self.fall_to_stills(now),
            }
            return;
        }
        self.actions.push_back(Action::Gathered {
            direct: gather.direct,
            relays,
        });
        self.phase = Phase::Connecting {
            purpose,
            ends: now + self.connect_limit(),
            direct: gather.direct,
        };
    }

    fn fall_to_stills(&mut self, now: Instant) {
        for t in self.held.clone() {
            self.release(t);
        }
        self.set_rung(Rung::Stills);
        let wait = self.jittered(self.backoff);
        self.back_off();
        self.climb_at = None;
        self.phase = Phase::Stills {
            probe_at: now + wait,
        };
    }

    fn climb_failed(&mut self, now: Instant) {
        if let Some(current) = self.relay_in_use() {
            for t in self.held.clone() {
                if t != current {
                    self.release(t);
                }
            }
        }
        self.back_off();
        let wait = self.jittered(self.backoff);
        self.climb_at = Some(now + wait);
        self.heard = now;
        self.phase = Phase::Live { poor_since: None };
    }

    fn restore_relay(&mut self, now: Instant) {
        let Some(current) = self.relay_in_use().filter(|t| self.held.contains(t)) else {
            self.fall_to_stills(now);
            return;
        };
        for t in self.held.clone() {
            if t != current {
                self.release(t);
            }
        }
        self.actions.push_back(Action::Gathered {
            direct: false,
            relays: vec![current],
        });
        self.phase = Phase::Connecting {
            purpose: Purpose::RestoreRelay,
            ends: now + self.connect_limit(),
            direct: false,
        };
    }

    /// Schedule the next climb from a live rung, if a better one exists.
    fn plan_climb(&mut self, now: Instant) {
        let better = match self.rung {
            Some(Rung::Relayed(t)) => {
                self.policy == Policy::Any || self.transports.iter().any(|x| *x < t)
            }
            _ => false,
        };
        self.climb_at = if better {
            let wait = self.jittered(self.backoff);
            Some(now + wait)
        } else {
            None
        };
    }

    fn go_live(&mut self, now: Instant, rung: Rung) {
        let better = self.rung.is_none_or(|r| rung.rank() < r.rank());
        self.set_rung(rung);
        self.heard = now;
        self.phase = Phase::Live { poor_since: None };
        if better {
            self.backoff = self.config.first_climb;
        }
        self.plan_climb(now);
    }

    /// The live path dropped. `from` is the first transport to try again.
    fn fall(&mut self, now: Instant, candidates: Vec<RelayTransport>) {
        self.set_rung(Rung::Stills);
        self.climb_at = None;
        if candidates.is_empty() {
            self.fall_to_stills(now);
            return;
        }
        self.begin_gather(now, Purpose::Fall, false, candidates);
    }

    fn fall_from(&mut self, now: Instant, rung: Rung, retry_same: bool) {
        let candidates = match rung {
            Rung::Direct => self.transports.clone(),
            Rung::Relayed(t) => {
                if !retry_same && self.held.contains(&t) {
                    self.release(t);
                }
                self.transports
                    .iter()
                    .copied()
                    .filter(|x| if retry_same { *x >= t } else { *x > t })
                    .collect()
            }
            Rung::Stills => Vec::new(),
        };
        self.fall(now, candidates);
    }

    fn live_rung(&self) -> Option<Rung> {
        match (&self.phase, self.rung) {
            (
                Phase::Live { .. }
                | Phase::Connecting {
                    purpose: Purpose::Climb,
                    ..
                },
                Some(rung),
            ) if rung != Rung::Stills => Some(rung),
            (
                Phase::Gathering(Gather {
                    purpose: Purpose::Climb,
                    ..
                }),
                Some(rung),
            ) if rung != Rung::Stills => Some(rung),
            _ => None,
        }
    }

    /// Feed one input.
    pub fn handle(&mut self, now: Instant, input: Input) {
        match input {
            Input::RelayAllocated(t) => {
                let gathering =
                    matches!(&self.phase, Phase::Gathering(g) if g.started.contains(&t));
                if gathering {
                    self.held.insert(t);
                    self.advance_gather(now);
                } else if self.relay_in_use() != Some(t) && !self.held.contains(&t) {
                    // Late: nobody waits for it any more.
                    self.actions.push_back(Action::Release(t));
                }
            }
            Input::RelayFailed(t) => {
                self.held.remove(&t);
                if let Phase::Gathering(gather) = &mut self.phase
                    && gather.started.contains(&t)
                {
                    gather.failed.insert(t);
                    self.advance_gather(now);
                }
            }
            Input::RelayLost(t) => {
                self.held.remove(&t);
                if let Phase::Gathering(gather) = &mut self.phase
                    && gather.started.contains(&t)
                {
                    gather.failed.insert(t);
                    self.advance_gather(now);
                } else if let Some(rung @ Rung::Relayed(used)) = self.live_rung()
                    && used == t
                {
                    self.fall_from(now, rung, true);
                }
            }
            Input::Reflexive => {
                if let Phase::Gathering(gather) = &mut self.phase {
                    gather.reflex_pending = false;
                    self.advance_gather(now);
                }
            }
            Input::RoundTrip(rtt) => {
                // A party on the path that slows checks must not stretch every limit.
                let rtt = rtt.min(MAX_RTT_SAMPLE);
                self.rtt = Some(match self.rtt {
                    Some(old) => (old * 7 + rtt) / 8,
                    None => rtt,
                });
            }
            Input::Connected(rung) => self.connected(now, rung),
            Input::Heard => self.heard = now,
            Input::Quality {
                kbps,
                loss_permille,
            } => {
                let poor = loss_permille > self.config.max_loss_permille
                    || kbps.is_some_and(|k| k < self.config.min_kbps);
                if let Phase::Live { poor_since } = &mut self.phase {
                    *poor_since = if poor {
                        Some(poor_since.unwrap_or(now))
                    } else {
                        None
                    };
                    self.handle_timeout(now);
                }
            }
        }
    }

    fn connected(&mut self, now: Instant, rung: Rung) {
        if rung == Rung::Stills || (self.policy == Policy::RelayOnly && rung == Rung::Direct) {
            return;
        }
        self.heard = now;
        match self.phase.clone() {
            Phase::Connecting {
                purpose: purpose @ (Purpose::Climb | Purpose::ReplaceRelay),
                direct,
                ..
            } => {
                let current = self.rung.unwrap_or(Rung::Stills);
                if rung == current || (rung == Rung::Direct && !direct) {
                    return;
                }
                if rung.rank() < current.rank() {
                    self.go_live(now, rung);
                } else if purpose == Purpose::ReplaceRelay {
                    self.restore_relay(now);
                } else {
                    self.set_rung(rung);
                    self.climb_failed(now);
                }
            }
            Phase::Connecting {
                purpose: Purpose::RestoreRelay,
                ..
            } => {
                if self.rung == Some(rung) {
                    self.climb_failed(now);
                }
            }
            Phase::Connecting { direct, .. } => {
                if rung == Rung::Direct && !direct {
                    return;
                }
                self.go_live(now, rung);
            }
            Phase::Live { .. } if Some(rung) != self.rung => self.go_live(now, rung),
            _ => {}
        }
    }

    /// When to call [`Ladder::handle_timeout`] next.
    pub fn poll_timeout(&self) -> Option<Instant> {
        let silence = self.live_rung().map(|_| self.heard + self.silence_limit());
        let phase = match &self.phase {
            Phase::Idle => None,
            Phase::Gathering(g) => {
                let next = (g.started.len() < g.candidates.len()).then_some(g.next_start);
                Some(next.map_or(g.ends, |n| n.min(g.ends)))
            }
            Phase::Connecting { ends, .. } => Some(*ends),
            Phase::Live { poor_since } => {
                let poor = poor_since.map(|p| p + self.config.poor_after);
                [poor, self.climb_at].into_iter().flatten().min()
            }
            Phase::Stills { probe_at } => Some(*probe_at),
        };
        [silence, phase].into_iter().flatten().min()
    }

    /// Advance to `now`.
    pub fn handle_timeout(&mut self, now: Instant) {
        if let Some(rung) = self.live_rung()
            && now >= self.heard + self.silence_limit()
        {
            self.fall_from(now, rung, false);
            return;
        }
        match self.phase.clone() {
            Phase::Gathering(_) => self.advance_gather(now),
            Phase::Connecting { purpose, ends, .. } if now >= ends => {
                if purpose == Purpose::ReplaceRelay {
                    self.restore_relay(now);
                } else if purpose == Purpose::Climb {
                    self.climb_failed(now);
                } else {
                    // ICE found no pair on any candidate it was given.
                    self.fall_to_stills(now);
                }
            }
            Phase::Live { poor_since } => {
                if poor_since.is_some_and(|p| now >= p + self.config.poor_after) {
                    self.fall_to_stills(now);
                } else if self.climb_at.is_some_and(|at| now >= at) {
                    self.climb_at = None;
                    let candidates = match self.rung {
                        Some(Rung::Relayed(t)) => {
                            self.transports.iter().copied().filter(|x| *x < t).collect()
                        }
                        _ => Vec::new(),
                    };
                    self.begin_gather(now, Purpose::Climb, self.policy == Policy::Any, candidates);
                }
            }
            Phase::Stills { probe_at } if now >= probe_at => {
                let all = self.transports.clone();
                self.begin_gather(now, Purpose::Probe, self.policy == Policy::Any, all);
            }
            _ => {}
        }
    }

    /// The next thing the caller must do.
    pub fn poll_action(&mut self) -> Option<Action> {
        self.actions.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const ALL: [RelayTransport; 3] = [
        RelayTransport::Udp,
        RelayTransport::Tcp,
        RelayTransport::Tls,
    ];
    const UDP: RelayTransport = RelayTransport::Udp;
    const TCP: RelayTransport = RelayTransport::Tcp;
    const TLS: RelayTransport = RelayTransport::Tls;

    fn drain(ladder: &mut Ladder) -> Vec<Action> {
        std::iter::from_fn(|| ladder.poll_action()).collect()
    }

    fn ms(base: Instant, n: u64) -> Instant {
        base + Duration::from_millis(n)
    }

    fn ladder(policy: Policy, t0: Instant) -> Ladder {
        Ladder::new(LadderConfig::default(), policy, ALL.to_vec(), 7, t0)
    }

    #[test]
    fn starts_transports_a_stagger_apart_and_waits_round_trips_for_the_best() {
        let t0 = Instant::now();
        let mut ladder = ladder(Policy::Any, t0);
        ladder.start(t0);
        assert_eq!(drain(&mut ladder), [Action::Reflect, Action::Allocate(UDP)]);
        ladder.handle_timeout(ms(t0, 250));
        assert_eq!(drain(&mut ladder), [Action::Allocate(TCP)]);
        ladder.handle_timeout(ms(t0, 500));
        assert_eq!(drain(&mut ladder), [Action::Allocate(TLS)]);
        ladder.handle(ms(t0, 520), Input::Reflexive);
        ladder.handle(ms(t0, 600), Input::RelayFailed(TCP));
        ladder.handle(ms(t0, 1400), Input::RelayAllocated(TLS));
        // UDP has neither answered nor failed: TLS waits for the gather's end.
        assert!(drain(&mut ladder).is_empty());
        assert_eq!(ladder.poll_timeout(), Some(ms(t0, 500 + 6 * 300)));
        ladder.handle_timeout(ms(t0, 2300));
        assert_eq!(
            drain(&mut ladder),
            [
                Action::Release(UDP),
                Action::Gathered {
                    direct: true,
                    relays: vec![TLS]
                }
            ]
        );
        ladder.handle(ms(t0, 2600), Input::Connected(Rung::Relayed(TLS)));
        assert_eq!(drain(&mut ladder), [Action::Rung(Rung::Relayed(TLS))]);
        assert_eq!(ladder.rung(), Some(Rung::Relayed(TLS)));
    }

    #[test]
    fn the_best_transport_ends_the_gather_at_once() {
        let t0 = Instant::now();
        let mut ladder = ladder(Policy::Any, t0);
        ladder.start(t0);
        ladder.handle(ms(t0, 30), Input::Reflexive);
        ladder.handle(ms(t0, 60), Input::RelayAllocated(UDP));
        assert_eq!(
            drain(&mut ladder),
            [
                Action::Reflect,
                Action::Allocate(UDP),
                Action::Gathered {
                    direct: true,
                    relays: vec![UDP]
                }
            ]
        );
    }

    #[test]
    fn slow_round_trip_samples_cannot_stretch_the_limits() {
        let t0 = Instant::now();
        let mut ladder = ladder(Policy::Any, t0);
        for _ in 0..64 {
            ladder.handle(t0, Input::RoundTrip(Duration::from_secs(60)));
        }
        assert_eq!(ladder.rtt(), MAX_RTT_SAMPLE);
        let config = LadderConfig::default();
        assert!(
            ladder.silence_limit()
                <= (MAX_RTT_SAMPLE * config.silence_rounds).max(config.silence_floor)
        );
        assert!(
            ladder.connect_limit()
                <= (MAX_RTT_SAMPLE * config.connect_rounds).max(config.connect_floor)
        );
    }

    #[test]
    fn gathering_lasts_round_trips_not_a_fixed_time() {
        let t0 = Instant::now();
        let mut fast = ladder(Policy::RelayOnly, t0);
        fast.handle(t0, Input::RoundTrip(Duration::from_millis(50)));
        fast.start(t0);
        assert_eq!(
            fast.poll_timeout(),
            Some(ms(t0, 250)),
            "the next transport starts first"
        );
        fast.handle_timeout(ms(t0, 250));
        fast.handle_timeout(ms(t0, 500));
        assert_eq!(fast.poll_timeout(), Some(ms(t0, 500 + 6 * 50)));
        let mut slow = ladder(Policy::RelayOnly, t0);
        slow.start(t0);
        slow.handle_timeout(ms(t0, 250));
        slow.handle_timeout(ms(t0, 500));
        // Before any measurement the ladder plans for a 300 ms link: TLS gets 1.8 s.
        assert_eq!(slow.poll_timeout(), Some(ms(t0, 500 + 6 * 300)));
    }

    #[test]
    fn relay_only_never_goes_direct() {
        let t0 = Instant::now();
        let mut ladder = ladder(Policy::RelayOnly, t0);
        ladder.start(t0);
        ladder.handle(ms(t0, 50), Input::RelayAllocated(UDP));
        assert_eq!(
            drain(&mut ladder),
            [
                Action::Allocate(UDP),
                Action::Gathered {
                    direct: false,
                    relays: vec![UDP]
                }
            ]
        );
        ladder.handle(ms(t0, 60), Input::Connected(Rung::Direct));
        assert_eq!(ladder.rung(), None);
        ladder.handle(ms(t0, 70), Input::Connected(Rung::Relayed(UDP)));
        assert_eq!(ladder.rung(), Some(Rung::Relayed(UDP)));
        ladder.handle(ms(t0, 80), Input::Connected(Rung::Stills));
        assert_eq!(ladder.rung(), Some(Rung::Relayed(UDP)));
    }

    fn live_direct(t0: Instant) -> Ladder {
        let mut ladder = ladder(Policy::Any, t0);
        ladder.start(t0);
        ladder.handle(ms(t0, 10), Input::Reflexive);
        ladder.handle(ms(t0, 20), Input::RelayAllocated(UDP));
        ladder.handle(ms(t0, 40), Input::Connected(Rung::Direct));
        drain(&mut ladder);
        ladder
    }

    #[test]
    fn a_silent_direct_path_restarts_on_the_relay_it_holds() {
        let t0 = Instant::now();
        let mut ladder = live_direct(t0);
        ladder.handle(ms(t0, 1000), Input::Heard);
        ladder.handle_timeout(ms(t0, 3999));
        assert!(drain(&mut ladder).is_empty());
        ladder.handle_timeout(ms(t0, 4000));
        assert_eq!(
            drain(&mut ladder),
            [
                Action::Rung(Rung::Stills),
                Action::Gathered {
                    direct: false,
                    relays: vec![UDP]
                }
            ]
        );
        ladder.handle(ms(t0, 4100), Input::Connected(Rung::Relayed(UDP)));
        assert_eq!(drain(&mut ladder), [Action::Rung(Rung::Relayed(UDP))]);
    }

    #[test]
    fn a_short_loss_does_not_pin_the_view_to_tcp() {
        let t0 = Instant::now();
        let mut ladder = ladder(Policy::RelayOnly, t0);
        ladder.start(t0);
        ladder.handle_timeout(ms(t0, 250));
        ladder.handle(ms(t0, 400), Input::RelayAllocated(TCP));
        ladder.handle(ms(t0, 420), Input::RelayFailed(UDP));
        ladder.handle_timeout(ms(t0, 500));
        ladder.handle(ms(t0, 700), Input::Connected(Rung::Relayed(TCP)));
        drain(&mut ladder);
        // The first climb comes 8 to 12 s later, then probes UDP while TCP stays up.
        let climb = ladder.climb_at.unwrap();
        assert!(
            climb >= ms(t0, 700 + 8000) && climb <= ms(t0, 700 + 12_000),
            "{climb:?}"
        );
        let mut now = ms(t0, 700);
        while now < climb {
            now += Duration::from_secs(1);
            ladder.handle(now.min(climb), Input::Heard);
        }
        ladder.handle_timeout(climb);
        assert_eq!(drain(&mut ladder), [Action::Allocate(UDP)]);
        ladder.handle(
            climb + Duration::from_millis(80),
            Input::RelayAllocated(UDP),
        );
        assert_eq!(
            drain(&mut ladder),
            [Action::Gathered {
                direct: false,
                relays: vec![UDP]
            }]
        );
        assert_eq!(ladder.rung(), Some(Rung::Relayed(TCP)));
        assert!(ladder.held.contains(&TCP));
        ladder.handle(
            climb + Duration::from_millis(100),
            Input::Connected(Rung::Relayed(TCP)),
        );
        assert!(drain(&mut ladder).is_empty());
        assert!(matches!(ladder.phase, Phase::Connecting { .. }));
        ladder.handle(
            climb + Duration::from_millis(300),
            Input::Connected(Rung::Relayed(UDP)),
        );
        assert_eq!(drain(&mut ladder), [Action::Rung(Rung::Relayed(UDP))]);
    }

    /// Failed climbs from TCP, and the waits before each.
    fn climb_waits(seed: u64) -> Vec<Duration> {
        let t0 = Instant::now();
        let mut ladder = Ladder::new(LadderConfig::default(), Policy::Any, ALL.to_vec(), seed, t0);
        ladder.start(t0);
        ladder.handle(ms(t0, 10), Input::Reflexive);
        ladder.handle_timeout(ms(t0, 250));
        ladder.handle(ms(t0, 300), Input::RelayAllocated(TCP));
        ladder.handle(ms(t0, 310), Input::RelayFailed(UDP));
        ladder.handle(ms(t0, 600), Input::Connected(Rung::Relayed(TCP)));
        assert_eq!(ladder.rung(), Some(Rung::Relayed(TCP)));
        let mut waits = Vec::new();
        let mut since = ms(t0, 600);
        for _ in 0..6 {
            let climb = ladder.climb_at.unwrap();
            waits.push(climb - since);
            ladder.handle(climb, Input::Heard);
            ladder.handle_timeout(climb);
            ladder.handle(climb, Input::RelayFailed(UDP));
            ladder.handle(climb, Input::Reflexive);
            // The old pair can carry traffic until the direct attempt times out.
            ladder.handle(climb, Input::Connected(Rung::Relayed(TCP)));
            since = climb + ladder.connect_limit();
            ladder.handle(since, Input::Heard);
            ladder.handle_timeout(since);
        }
        waits
    }

    #[test]
    fn failed_climbs_back_off_with_seeded_jitter() {
        let waits = climb_waits(1);
        for pair in waits.windows(2) {
            assert!(pair[1] > pair[0], "{waits:?}");
        }
        assert!(waits[5] <= Duration::from_secs(360), "{waits:?}");
        assert_eq!(climb_waits(1), waits, "the jitter is seeded");
        assert_ne!(climb_waits(2), waits);
    }

    #[test]
    fn stills_probe_again_and_leave_when_a_path_connects() {
        let t0 = Instant::now();
        let mut ladder = ladder(Policy::Any, t0);
        ladder.start(t0);
        ladder.handle(ms(t0, 10), Input::Reflexive);
        ladder.handle_timeout(ms(t0, 250));
        ladder.handle_timeout(ms(t0, 500));
        for t in ALL {
            ladder.handle(ms(t0, 600), Input::RelayFailed(t));
        }
        // Nothing allocated but direct is allowed: ICE gets its chance first.
        assert!(drain(&mut ladder).contains(&Action::Gathered {
            direct: true,
            relays: vec![]
        }));
        ladder.handle_timeout(ms(t0, 20_000));
        assert_eq!(ladder.rung(), Some(Rung::Stills));
        let probe = ladder.poll_timeout().unwrap();
        assert!(probe > ms(t0, 20_000), "{probe:?}");
        ladder.handle_timeout(probe);
        assert_eq!(
            drain(&mut ladder)[..2],
            [Action::Rung(Rung::Stills), Action::Reflect]
        );
        ladder.handle(probe, Input::Reflexive);
        ladder.handle(probe, Input::RelayAllocated(UDP));
        ladder.handle(
            probe + Duration::from_millis(200),
            Input::Connected(Rung::Direct),
        );
        assert_eq!(ladder.rung(), Some(Rung::Direct));
    }

    #[test]
    fn poor_links_fall_to_stills() {
        let t0 = Instant::now();
        let mut ladder = live_direct(t0);
        for s in 0..=5 {
            let now = ms(t0, 1000 + s * 1000);
            ladder.handle(now, Input::Heard);
            ladder.handle(
                now,
                Input::Quality {
                    kbps: None,
                    loss_permille: 200,
                },
            );
        }
        assert_eq!(ladder.rung(), Some(Rung::Stills));
    }

    #[test]
    fn a_lost_allocation_is_made_again_on_the_same_transport() {
        let t0 = Instant::now();
        let mut ladder = ladder(Policy::RelayOnly, t0);
        ladder.start(t0);
        ladder.handle(ms(t0, 50), Input::RelayAllocated(UDP));
        ladder.handle(ms(t0, 90), Input::Connected(Rung::Relayed(UDP)));
        drain(&mut ladder);
        ladder.handle(ms(t0, 2000), Input::RelayLost(UDP));
        assert_eq!(
            drain(&mut ladder),
            [Action::Rung(Rung::Stills), Action::Allocate(UDP)]
        );
        ladder.handle(ms(t0, 2100), Input::RelayAllocated(UDP));
        ladder.handle(ms(t0, 2200), Input::Connected(Rung::Relayed(UDP)));
        assert_eq!(ladder.rung(), Some(Rung::Relayed(UDP)));
    }

    #[derive(Debug, Clone)]
    enum Step {
        Quality(u16, u16),
        Allocated(u8),
        Failed(u8),
        Connected(u8),
        Wait(u16),
        Heard,
        Rtt(u16),
        Lost(u8),
        Reflexive,
    }

    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            (0u16..6000).prop_map(Step::Wait),
            (0u8..3).prop_map(Step::Allocated),
            (0u8..3).prop_map(Step::Failed),
            (0u8..3).prop_map(Step::Lost),
            Just(Step::Reflexive),
            (1u16..800).prop_map(Step::Rtt),
            (0u8..5).prop_map(Step::Connected),
            Just(Step::Heard),
            (0u16..3000, 0u16..400).prop_map(|(k, l)| Step::Quality(k, l)),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 64,
            rng_seed: proptest::test_runner::RngSeed::Fixed(0x5eed_0002),
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        #[test]
        fn any_input_sequence_keeps_the_ladder_consistent(relay_only in any::<bool>(), seed in any::<u64>(), steps in proptest::collection::vec(step(), 0..80)) {
            let t0 = Instant::now();
            let policy = if relay_only { Policy::RelayOnly } else { Policy::Any };
            let mut ladder = Ladder::new(LadderConfig::default(), policy, ALL.to_vec(), seed, t0);
            ladder.start(t0);
            let mut now = t0;
            let mut asked: BTreeSet<RelayTransport> = BTreeSet::new();
            for step in steps {
                match step {
                    Step::Wait(n) => {
                        now += Duration::from_millis(u64::from(n));
                        ladder.handle_timeout(now);
                    }
                    Step::Allocated(i) => ladder.handle(now, Input::RelayAllocated(ALL[usize::from(i)])),
                    Step::Failed(i) => ladder.handle(now, Input::RelayFailed(ALL[usize::from(i)])),
                    Step::Lost(i) => ladder.handle(now, Input::RelayLost(ALL[usize::from(i)])),
                    Step::Reflexive => ladder.handle(now, Input::Reflexive),
                    Step::Rtt(n) => ladder.handle(now, Input::RoundTrip(Duration::from_millis(u64::from(n)))),
                    Step::Connected(i) => {
                        let rung = match i { 3 => Rung::Direct, 4 => Rung::Stills, i => Rung::Relayed(ALL[usize::from(i)]) };
                        ladder.handle(now, Input::Connected(rung));
                    }
                    Step::Heard => ladder.handle(now, Input::Heard),
                    Step::Quality(kbps, loss) => ladder.handle(now, Input::Quality { kbps: Some(u32::from(kbps)), loss_permille: loss }),
                }
                if let Some(deadline) = ladder.poll_timeout() {
                    // Every wait is bounded: the longest is a climb at the backoff cap.
                    prop_assert!(deadline <= now + Duration::from_secs(400));
                }
                while let Some(action) = ladder.poll_action() {
                    match action {
                        Action::Allocate(t) => { asked.insert(t); }
                        Action::Release(_) | Action::Reflect => {}
                        Action::Rung(Rung::Direct) => prop_assert!(!relay_only),
                        Action::Rung(_) => {}
                        Action::Gathered { direct, relays } => {
                            if relay_only { prop_assert!(!direct); }
                            prop_assert!(direct || !relays.is_empty());
                            for t in relays { prop_assert!(asked.contains(&t)); }
                        }
                    }
                }
            }
        }
    }
}
