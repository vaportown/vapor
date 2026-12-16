// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Finite abstraction of one open. Two identities distinguish an unchanged
//! key from an arbitrary replacement. Errors end a run. A successful object
//! starts the next turn, and a hosted read rules out any further peer reads.
//! The object graph and its authentication are exercised in delivery tests.

use super::super::Epoch;
use super::*;
use std::cell::Cell;
use vapor_files::screening::Hold;

#[derive(Clone, Copy, Debug)]
struct Turn {
    peer: u8,
    after: u8,
    before_ok: bool,
    after_ok: bool,
    result: Result<bool>,
}

struct Source {
    turn: Turn,
    read: bool,
}

impl DirectSource for Source {
    fn signer(&self) -> Digest {
        [if self.read {
            self.turn.after
        } else {
            self.turn.peer
        }; 32]
    }
    fn read(&mut self, _: &DirectRequest<'_>) -> Result<Option<Object>> {
        assert!(!self.read);
        self.read = true;
        Ok(self.turn.result?.then(|| Object {
            bytes: vec![0; 28],
            refs: vec![],
        }))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Rule {
    All,
    Before,
    After,
    Pin,
    Stable,
    Terminal,
    OneWay,
    CountDirect,
}

// Independent view of a trace. Track whether any successful object came
// from each source and which identity supplied the first direct object.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Evidence {
    peer: Option<u8>,
    hosted: bool,
}

impl Evidence {
    fn route(self) -> Route {
        match (self.peer, self.hosted) {
            (None, false) => Route::Offline,
            (Some(_), false) => Route::Direct,
            (None, true) => Route::Hosted,
            (Some(_), true) => Route::Mixed,
        }
    }
    fn apply(&mut self, turn: Turn, weakened: Rule) -> (bool, Result<bool>) {
        if self.hosted && weakened != Rule::OneWay || turn.peer == 0 && self.peer.is_none() {
            self.hosted = true;
            return (false, Ok(false));
        }
        if turn.peer == 0
            || (!turn.before_ok && weakened != Rule::Before)
            || (self.peer.is_some_and(|p| p != turn.peer) && weakened != Rule::Pin)
        {
            return (false, Err(Error::Denied));
        }
        if (!turn.after_ok && weakened != Rule::After)
            || (turn.after != turn.peer && weakened != Rule::Stable)
        {
            return (true, Err(Error::Denied));
        }
        if let Err(problem) = turn.result
            && weakened != Rule::Terminal
        {
            return (true, Err(problem));
        }
        if turn.result == Ok(true) {
            if weakened != Rule::CountDirect {
                self.peer = Some(turn.peer);
            }
            (true, Ok(true))
        } else {
            self.hosted = true;
            (true, Ok(false))
        }
    }
}

fn turns() -> impl Iterator<Item = Turn> {
    let responses = [
        Ok(true),
        Ok(false),
        Err(Error::Transport),
        Err(Error::Denied),
        Err(Error::Invalid),
        Err(Error::Storage),
        Err(Error::Changed),
        Err(Error::Limit),
        Err(Error::Incomplete),
        Err(Error::Expired),
        Err(Error::SecretHeld(Hold::TextLineTooLong)),
        Err(Error::SecretHeld(Hold::Credential)),
        Err(Error::SecretHeld(Hold::EnvironmentFile)),
        Err(Error::SecretHeld(Hold::PageState)),
    ];
    (0..36).flat_map(move |n| {
        responses.into_iter().map(move |result| Turn {
            peer: n % 3,
            after: (n / 3) % 3,
            before_ok: (n / 9) & 1 == 1,
            after_ok: n / 18 == 1,
            result,
        })
    })
}

fn run(state: &mut Reads, turn: Turn) -> (bool, Result<bool>) {
    let mut source = Source { turn, read: false };
    let direct: Option<&mut dyn DirectSource> = if turn.peer == 0 {
        None
    } else {
        Some(&mut source)
    };
    let first = Cell::new(true);
    let result = state.next(
        direct,
        |peer| {
            assert_eq!(*peer, [turn.peer; 32]);
            let allowed = if first.replace(false) {
                turn.before_ok
            } else {
                turn.after_ok
            };
            allowed.then_some(()).ok_or(Error::Denied)
        },
        |source| {
            source.read(&DirectRequest {
                head: "",
                key: "",
                item_hash: "",
                anchor: &Anchor {
                    epoch: Epoch {
                        group: [0; 32],
                        epoch: [0; 32],
                    },
                    transfer: [0; 32],
                    root: [0; 32],
                },
                hash: [0; 32],
                max_bytes: 28,
            })
        },
    );
    (source.read, result.map(|object| object.is_some()))
}

// spec[verify files.sync.encrypted-blocks+2]
#[test]
fn every_reachable_route_matches_the_trace_and_distinguishes_each_weakened_rule() {
    let mut seen = vec![(Reads::Unused, Evidence::default())];
    let mut variants = vec![
        Rule::Before,
        Rule::After,
        Rule::Pin,
        Rule::Stable,
        Rule::Terminal,
        Rule::OneWay,
        Rule::CountDirect,
    ];
    let mut i = 0;
    while let Some(&(before, trace)) = seen.get(i) {
        i += 1;
        for turn in turns() {
            let mut state = before;
            let observed = run(&mut state, turn);
            let mut evidence = trace;
            let expected = evidence.apply(turn, Rule::All);
            assert_eq!(observed, expected, "{before:?} with {turn:?}");
            variants.retain(|&rule| {
                let mut variant = trace;
                variant.apply(turn, rule) == observed && variant.route() == evidence.route()
            });
            if observed.1.is_ok() {
                assert_eq!(state.route(), evidence.route());
                if !seen.contains(&(state, evidence)) {
                    seen.push((state, evidence));
                }
            }
        }
    }
    assert!(variants.is_empty(), "indistinguishable rules: {variants:?}");
    assert_eq!(seen.len(), 6);
}
