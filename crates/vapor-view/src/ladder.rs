//! The transport ladder as a pure state machine.
//!
//! A view prefers a direct path between the devices. When it cannot have one, it
//! goes through a TURN server, reached over UDP, then TCP, then TLS on 443. Below a
//! usable link it falls to JPEG stills, and it climbs back when the link has
//! recovered. The ladder decides which step to try next from inputs the caller
//! gives it: time, allocation results, connection results, silence, and measured
//! quality. It sends nothing itself.

use crate::turn::RelayTransport;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The path a live view uses, as the viewer's status mark shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rung {
    Direct,
    Relayed(RelayTransport),
    Stills,
}

/// Which candidates a view may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// Direct first, relayed when ICE finds no direct pair.
    Any,
    /// Relayed only, as a forced-TURN test or a person's setting asks.
    RelayOnly,
}

/// Timings and thresholds of the ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LadderConfig {
    /// How long one TURN transport gets to allocate before the next is tried.
    pub allocate_step: Duration,
    /// How long gathering may take in all.
    pub gather_limit: Duration,
    /// How long ICE and DTLS may take after the offer is answered.
    pub connect_limit: Duration,
    /// A live path that carried nothing for this long has dropped.
    pub silence_limit: Duration,
    /// A link below `min_kbps` or above `max_loss_permille` for this long falls to stills.
    pub poor_after: Duration,
    /// A link good for this long climbs back up.
    pub recover_after: Duration,
    pub min_kbps: u32,
    pub max_loss_permille: u16,
}

impl Default for LadderConfig {
    fn default() -> Self {
        Self {
            allocate_step: Duration::from_millis(500),
            gather_limit: Duration::from_millis(1500),
            connect_limit: Duration::from_secs(10),
            silence_limit: Duration::from_secs(3),
            poor_after: Duration::from_secs(5),
            recover_after: Duration::from_secs(10),
            min_kbps: 400,
            max_loss_permille: 150,
        }
    }
}

/// Something the ladder learned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    RelayAllocated(RelayTransport),
    RelayFailed(RelayTransport),
    /// ICE and DTLS are up on this path.
    Connected(Rung),
    /// The path carried something: media, data, or a keepalive.
    Heard,
    /// A measurement of the link over the last interval.
    Quality {
        kbps: u32,
        loss_permille: u16,
    },
}

/// Something the caller must do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Start an allocation on the TURN server over this transport.
    Allocate(RelayTransport),
    /// Drop the allocation over this transport.
    Release(RelayTransport),
    /// Candidates are ready: make the offer with host candidates (unless
    /// `relay_only`) and the relayed candidate from `relay`, if any.
    Gathered {
        relay: Option<RelayTransport>,
        relay_only: bool,
    },
    /// The path in use changed.
    Rung(Rung),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Gathering {
        trying: Option<RelayTransport>,
        step_ends: Instant,
        gather_ends: Instant,
        relay_only: bool,
    },
    Connecting {
        ends: Instant,
        relay_only: bool,
    },
    Live {
        rung: Rung,
        heard: Instant,
        poor_since: Option<Instant>,
        relay_only: bool,
    },
    Stills {
        good_since: Option<Instant>,
    },
}

/// The ladder of one view, on the side that gathers relayed candidates.
#[derive(Debug, Clone)]
pub struct Ladder {
    config: LadderConfig,
    policy: Policy,
    /// The TURN transports the caller has servers for, in ladder order.
    transports: Vec<RelayTransport>,
    phase: Phase,
    actions: VecDeque<Action>,
}

impl Ladder {
    pub fn new(config: LadderConfig, policy: Policy, mut transports: Vec<RelayTransport>) -> Self {
        transports.sort();
        transports.dedup();
        Self {
            config,
            policy,
            transports,
            phase: Phase::Idle,
            actions: VecDeque::new(),
        }
    }

    /// The rung in use, once a path is live or the view fell to stills.
    pub fn rung(&self) -> Option<Rung> {
        match self.phase {
            Phase::Live { rung, .. } => Some(rung),
            Phase::Stills { .. } => Some(Rung::Stills),
            _ => None,
        }
    }

    /// Begin gathering.
    pub fn start(&mut self, now: Instant) {
        self.gather(now, self.policy == Policy::RelayOnly, None);
    }

    fn gather(&mut self, now: Instant, relay_only: bool, after: Option<RelayTransport>) {
        let next = self.next_transport(after);
        self.phase = Phase::Gathering {
            trying: next,
            step_ends: now + self.config.allocate_step,
            gather_ends: now + self.config.gather_limit,
            relay_only,
        };
        match next {
            Some(transport) => self.actions.push_back(Action::Allocate(transport)),
            None => self.finish_gathering(now, None, relay_only),
        }
    }

    fn next_transport(&self, after: Option<RelayTransport>) -> Option<RelayTransport> {
        self.transports
            .iter()
            .copied()
            .find(|t| after.is_none_or(|a| *t > a))
    }

    fn finish_gathering(&mut self, now: Instant, relay: Option<RelayTransport>, relay_only: bool) {
        if relay_only && relay.is_none() {
            self.fall_to_stills();
            return;
        }
        self.actions
            .push_back(Action::Gathered { relay, relay_only });
        self.phase = Phase::Connecting {
            ends: now + self.config.connect_limit,
            relay_only,
        };
    }

    fn fall_to_stills(&mut self) {
        self.phase = Phase::Stills { good_since: None };
        self.actions.push_back(Action::Rung(Rung::Stills));
    }

    /// Feed one input.
    pub fn handle(&mut self, now: Instant, input: Input) {
        match (self.phase, input) {
            (
                Phase::Gathering {
                    trying: Some(t),
                    relay_only,
                    ..
                },
                Input::RelayAllocated(got),
            ) if got == t => {
                self.finish_gathering(now, Some(t), relay_only);
            }
            (
                Phase::Gathering {
                    trying: Some(t),
                    relay_only,
                    gather_ends,
                    ..
                },
                Input::RelayFailed(got),
            ) if got == t => {
                self.actions.push_back(Action::Release(t));
                self.try_next(now, t, relay_only, gather_ends);
            }
            (Phase::Connecting { relay_only, .. }, Input::Connected(rung)) => {
                if !(relay_only && rung == Rung::Direct) {
                    self.go_live(now, rung, relay_only);
                }
            }
            (
                Phase::Live {
                    rung,
                    relay_only,
                    poor_since,
                    ..
                },
                Input::Connected(new),
            ) if new != rung => {
                if !(relay_only && new == Rung::Direct) {
                    self.phase = Phase::Live {
                        rung: new,
                        heard: now,
                        poor_since,
                        relay_only,
                    };
                    self.actions.push_back(Action::Rung(new));
                }
            }
            (
                Phase::Live {
                    rung,
                    relay_only,
                    poor_since,
                    ..
                },
                Input::Heard,
            ) => {
                self.phase = Phase::Live {
                    rung,
                    heard: now,
                    poor_since,
                    relay_only,
                };
            }
            (
                Phase::Live {
                    rung,
                    heard,
                    relay_only,
                    poor_since,
                },
                Input::Quality {
                    kbps,
                    loss_permille,
                },
            ) => {
                let poor =
                    kbps < self.config.min_kbps || loss_permille > self.config.max_loss_permille;
                let poor_since = if poor {
                    Some(poor_since.unwrap_or(now))
                } else {
                    None
                };
                self.phase = Phase::Live {
                    rung,
                    heard,
                    poor_since,
                    relay_only,
                };
                self.handle_timeout(now);
            }
            (
                Phase::Stills { good_since },
                Input::Quality {
                    kbps,
                    loss_permille,
                },
            ) => {
                let good =
                    kbps >= self.config.min_kbps && loss_permille <= self.config.max_loss_permille;
                let good_since = if good {
                    Some(good_since.unwrap_or(now))
                } else {
                    None
                };
                self.phase = Phase::Stills { good_since };
                self.handle_timeout(now);
            }
            _ => {}
        }
    }

    fn go_live(&mut self, now: Instant, rung: Rung, relay_only: bool) {
        self.phase = Phase::Live {
            rung,
            heard: now,
            poor_since: None,
            relay_only,
        };
        self.actions.push_back(Action::Rung(rung));
    }

    fn try_next(
        &mut self,
        now: Instant,
        failed: RelayTransport,
        relay_only: bool,
        gather_ends: Instant,
    ) {
        match self.next_transport(Some(failed)) {
            Some(next) if now < gather_ends => {
                self.phase = Phase::Gathering {
                    trying: Some(next),
                    step_ends: (now + self.config.allocate_step).min(gather_ends),
                    gather_ends,
                    relay_only,
                };
                self.actions.push_back(Action::Allocate(next));
            }
            _ => self.finish_gathering(now, None, relay_only),
        }
    }

    /// When to call [`Ladder::handle_timeout`] next.
    pub fn poll_timeout(&self) -> Option<Instant> {
        match self.phase {
            Phase::Idle => None,
            Phase::Gathering { step_ends, .. } => Some(step_ends),
            Phase::Connecting { ends, .. } => Some(ends),
            Phase::Live {
                heard, poor_since, ..
            } => {
                let silent = heard + self.config.silence_limit;
                Some(poor_since.map_or(silent, |p| silent.min(p + self.config.poor_after)))
            }
            Phase::Stills { good_since } => good_since.map(|g| g + self.config.recover_after),
        }
    }

    /// Advance to `now`.
    pub fn handle_timeout(&mut self, now: Instant) {
        match self.phase {
            Phase::Gathering {
                trying: Some(t),
                step_ends,
                gather_ends,
                relay_only,
            } if now >= step_ends => {
                self.actions.push_back(Action::Release(t));
                self.try_next(now, t, relay_only, gather_ends);
            }
            Phase::Connecting { ends, .. } if now >= ends => {
                // ICE found no pair on any candidate it was given.
                self.fall_to_stills();
            }
            Phase::Live {
                rung,
                heard,
                poor_since,
                ..
            } => {
                if now >= heard + self.config.silence_limit {
                    // The path dropped: start the next rung down.
                    match rung {
                        Rung::Direct => self.gather(now, true, None),
                        Rung::Relayed(t) if !self.transports.iter().any(|x| *x > t) => {
                            self.fall_to_stills();
                        }
                        Rung::Relayed(t) => self.gather(now, true, Some(t)),
                        Rung::Stills => self.fall_to_stills(),
                    }
                } else if poor_since.is_some_and(|p| now >= p + self.config.poor_after) {
                    self.fall_to_stills();
                }
            }
            Phase::Stills {
                good_since: Some(g),
            } if now >= g + self.config.recover_after => {
                self.gather(now, self.policy == Policy::RelayOnly, None);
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

    fn drain(ladder: &mut Ladder) -> Vec<Action> {
        std::iter::from_fn(|| ladder.poll_action()).collect()
    }

    fn ms(base: Instant, n: u64) -> Instant {
        base + Duration::from_millis(n)
    }

    #[test]
    fn falls_through_udp_and_tcp_to_tls() {
        let t0 = Instant::now();
        let mut ladder = Ladder::new(LadderConfig::default(), Policy::Any, ALL.to_vec());
        ladder.start(t0);
        assert_eq!(
            drain(&mut ladder),
            vec![Action::Allocate(RelayTransport::Udp)]
        );
        ladder.handle_timeout(ms(t0, 500));
        assert_eq!(
            drain(&mut ladder),
            vec![
                Action::Release(RelayTransport::Udp),
                Action::Allocate(RelayTransport::Tcp)
            ]
        );
        ladder.handle(ms(t0, 600), Input::RelayFailed(RelayTransport::Tcp));
        assert_eq!(
            drain(&mut ladder),
            vec![
                Action::Release(RelayTransport::Tcp),
                Action::Allocate(RelayTransport::Tls)
            ]
        );
        ladder.handle(ms(t0, 900), Input::RelayAllocated(RelayTransport::Tls));
        assert_eq!(
            drain(&mut ladder),
            vec![Action::Gathered {
                relay: Some(RelayTransport::Tls),
                relay_only: false
            }]
        );
        ladder.handle(
            ms(t0, 1200),
            Input::Connected(Rung::Relayed(RelayTransport::Tls)),
        );
        assert_eq!(
            drain(&mut ladder),
            vec![Action::Rung(Rung::Relayed(RelayTransport::Tls))]
        );
        assert_eq!(ladder.rung(), Some(Rung::Relayed(RelayTransport::Tls)));
    }

    #[test]
    fn gathering_stops_at_its_limit() {
        let t0 = Instant::now();
        let config = LadderConfig {
            allocate_step: Duration::from_millis(1000),
            ..LadderConfig::default()
        };
        let mut ladder = Ladder::new(config, Policy::Any, ALL.to_vec());
        ladder.start(t0);
        ladder.handle_timeout(ms(t0, 1000));
        ladder.handle_timeout(ms(t0, 1500));
        let actions = drain(&mut ladder);
        assert_eq!(
            actions.last(),
            Some(&Action::Gathered {
                relay: None,
                relay_only: false
            }),
            "{actions:?}"
        );
        assert!(!actions.contains(&Action::Allocate(RelayTransport::Tls)));
    }

    #[test]
    fn relay_only_never_goes_direct() {
        let t0 = Instant::now();
        let mut ladder = Ladder::new(LadderConfig::default(), Policy::RelayOnly, ALL.to_vec());
        ladder.start(t0);
        ladder.handle(ms(t0, 50), Input::RelayAllocated(RelayTransport::Udp));
        assert_eq!(
            drain(&mut ladder)[1],
            Action::Gathered {
                relay: Some(RelayTransport::Udp),
                relay_only: true
            }
        );
        ladder.handle(ms(t0, 60), Input::Connected(Rung::Direct));
        assert_eq!(ladder.rung(), None);
        ladder.handle(
            ms(t0, 70),
            Input::Connected(Rung::Relayed(RelayTransport::Udp)),
        );
        assert_eq!(ladder.rung(), Some(Rung::Relayed(RelayTransport::Udp)));
    }

    #[test]
    fn a_silent_direct_path_falls_to_the_relay_and_poor_links_fall_to_stills() {
        let t0 = Instant::now();
        let mut ladder = Ladder::new(LadderConfig::default(), Policy::Any, ALL.to_vec());
        ladder.start(t0);
        ladder.handle(ms(t0, 10), Input::RelayAllocated(RelayTransport::Udp));
        ladder.handle(ms(t0, 20), Input::Connected(Rung::Direct));
        drain(&mut ladder);
        ladder.handle(ms(t0, 1000), Input::Heard);
        ladder.handle_timeout(ms(t0, 3999));
        assert!(drain(&mut ladder).is_empty());
        ladder.handle_timeout(ms(t0, 4000));
        assert_eq!(
            drain(&mut ladder),
            vec![Action::Allocate(RelayTransport::Udp)]
        );
        ladder.handle(ms(t0, 4010), Input::RelayAllocated(RelayTransport::Udp));
        ladder.handle(
            ms(t0, 4100),
            Input::Connected(Rung::Relayed(RelayTransport::Udp)),
        );
        drain(&mut ladder);
        // Five seconds below 400 kbps falls to stills; ten good seconds climb back.
        for s in 0..=5 {
            ladder.handle(ms(t0, 5000 + s * 1000), Input::Heard);
            ladder.handle(
                ms(t0, 5000 + s * 1000),
                Input::Quality {
                    kbps: 300,
                    loss_permille: 0,
                },
            );
        }
        assert_eq!(ladder.rung(), Some(Rung::Stills));
        ladder.handle(
            ms(t0, 11_000),
            Input::Quality {
                kbps: 2000,
                loss_permille: 10,
            },
        );
        ladder.handle_timeout(ms(t0, 20_999));
        assert_eq!(ladder.rung(), Some(Rung::Stills));
        ladder.handle_timeout(ms(t0, 21_000));
        assert_eq!(
            drain(&mut ladder).last(),
            Some(&Action::Allocate(RelayTransport::Udp))
        );
    }

    #[derive(Debug, Clone)]
    enum Step {
        Wait(u16),
        Allocated(u8),
        Failed(u8),
        Connected(u8),
        Heard,
        Quality(u16, u16),
    }

    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            (0u16..4000).prop_map(Step::Wait),
            (0u8..3).prop_map(Step::Allocated),
            (0u8..3).prop_map(Step::Failed),
            (0u8..4).prop_map(Step::Connected),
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
        fn any_input_sequence_keeps_the_ladder_consistent(relay_only in any::<bool>(), steps in proptest::collection::vec(step(), 0..60)) {
            let t0 = Instant::now();
            let policy = if relay_only { Policy::RelayOnly } else { Policy::Any };
            let mut ladder = Ladder::new(LadderConfig::default(), policy, ALL.to_vec());
            ladder.start(t0);
            let mut now = t0;
            let mut allocating: Option<RelayTransport> = None;
            for step in steps {
                match step {
                    Step::Wait(n) => {
                        now += Duration::from_millis(u64::from(n));
                        ladder.handle_timeout(now);
                    }
                    Step::Allocated(i) => ladder.handle(now, Input::RelayAllocated(ALL[usize::from(i)])),
                    Step::Failed(i) => ladder.handle(now, Input::RelayFailed(ALL[usize::from(i)])),
                    Step::Connected(i) => {
                        let rung = if i == 3 { Rung::Direct } else { Rung::Relayed(ALL[usize::from(i)]) };
                        ladder.handle(now, Input::Connected(rung));
                    }
                    Step::Heard => ladder.handle(now, Input::Heard),
                    Step::Quality(kbps, loss) => ladder.handle(now, Input::Quality { kbps: u32::from(kbps), loss_permille: loss }),
                }
                if let Some(deadline) = ladder.poll_timeout() {
                    // A deadline in the past is handled at once by the next timeout.
                    prop_assert!(deadline <= now + Duration::from_secs(10));
                }
                while let Some(action) = ladder.poll_action() {
                    match action {
                        Action::Allocate(t) => allocating = Some(t),
                        Action::Release(t) => prop_assert_eq!(allocating, Some(t)),
                        Action::Rung(Rung::Direct) => prop_assert!(!relay_only),
                        Action::Gathered { relay_only: only, relay } => {
                            if only { prop_assert!(relay.is_some()); }
                            if relay_only { prop_assert!(only); }
                        }
                        Action::Rung(_) => {}
                    }
                }
            }
        }
    }
}
