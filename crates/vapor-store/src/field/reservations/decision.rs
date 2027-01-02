// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [field.project] Decide the whole batch before the first write.
//! SQLite supplies project-scoped rows as of the transaction clock. The
//! policy sees only presence, liveness, writer equality and revision equality.

use vapor_proto::field::{ConflictKind, Entry};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Operation {
    Reserve,
    Renew,
    Release,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Observation {
    Missing,
    Ended,
    Live { mine: bool, current: bool },
}

pub(super) fn observe(entry: Option<&Entry>, actor: Option<&str>, revision: u64) -> Observation {
    match entry {
        None => Observation::Missing,
        Some(e) if e.ended.is_some() || e.expires.is_none() => Observation::Ended,
        Some(e) => Observation::Live {
            mine: actor == e.session.as_deref(),
            current: Some(revision) == e.revision,
        },
    }
}

pub(super) const REFUSED: &str = "Field could not check all the reservations. No files changed.";

#[cfg(any(not(feature = "blood"), test))]
fn reference(op: Operation, named: bool, row: Observation) -> Option<ConflictKind> {
    use ConflictKind::{AlreadyYours, Reserved, Stale, WrongWriter};
    use Observation::*;
    Some(match row {
        Missing => ConflictKind::Missing,
        Ended => ConflictKind::Ended,
        Live { mine: true, .. } if op == Operation::Reserve => AlreadyYours,
        Live { .. } if op == Operation::Reserve => Reserved,
        Live { mine: false, .. } if op == Operation::Renew || named => WrongWriter,
        Live { current: false, .. } => Stale,
        _ => return None,
    })
}

#[cfg(not(feature = "blood"))]
pub(super) fn decide(
    op: Operation,
    named: bool,
    rows: impl Iterator<Item = Observation>,
) -> Result<Vec<Option<ConflictKind>>, String> {
    Ok(rows.map(|row| reference(op, named, row)).collect())
}

#[cfg(feature = "blood")]
pub(super) fn decide(
    op: Operation,
    named: bool,
    rows: impl Iterator<Item = Observation>,
) -> Result<Vec<Option<ConflictKind>>, String> {
    let mut encoded: Vec<_> = rows
        .map(|row| match row {
            Observation::Missing => 0,
            Observation::Ended => 1,
            Observation::Live { mine, current } => 2 + 4 * u8::from(mine) + 8 * u8::from(current),
        })
        .collect();
    let code = match op {
        Operation::Reserve => 0,
        Operation::Renew => 1,
        Operation::Release => 2,
    };
    let apply = vapor_core::reservation_batch(code, named, &mut encoded).ok_or(REFUSED)?;
    if apply {
        return Ok(vec![None; encoded.len()]);
    }
    encoded
        .into_iter()
        .map(|row| match (row, op) {
            (133, Operation::Reserve) => Ok(Some(ConflictKind::AlreadyYours)),
            (134, Operation::Reserve) => Ok(Some(ConflictKind::Reserved)),
            (_, Operation::Reserve) => Err(REFUSED.into()),
            (128, _) => Ok(None),
            (129, _) => Ok(Some(ConflictKind::Ended)),
            (130, _) => Ok(Some(ConflictKind::WrongWriter)),
            (131, _) => Ok(Some(ConflictKind::Stale)),
            (132, _) => Ok(Some(ConflictKind::Missing)),
            _ => Err(REFUSED.into()),
        })
        .collect()
}

#[cfg(all(test, feature = "blood"))]
mod tests {
    use super::*;
    use Observation::*;
    use Operation::*;

    // [field.project] Check every pair in both orders at the actual C boundary.
    #[test]
    fn every_pair_matches_the_source_build_including_unnamed_release() {
        let states = [
            Missing,
            Ended,
            Live {
                mine: false,
                current: false,
            },
            Live {
                mine: false,
                current: true,
            },
            Live {
                mine: true,
                current: false,
            },
            Live {
                mine: true,
                current: true,
            },
        ];
        for named in [false, true] {
            assert_eq!(decide(Reserve, named, std::iter::empty()).unwrap(), []);
            for op in [Reserve, Renew, Release] {
                let legal =
                    |s: &Observation| op != Reserve || matches!(s, Live { current: false, .. });
                for a in states.into_iter().filter(legal) {
                    for b in states.into_iter().filter(legal) {
                        let rows = [a, b];
                        assert_eq!(
                            decide(op, named, rows.into_iter()).unwrap(),
                            rows.map(|row| reference(op, named, row)),
                            "{op:?} {named} {rows:?}"
                        );
                    }
                }
            }
            for count in 1..=vapor_proto::field::MAX_FILES {
                let live = Live {
                    mine: true,
                    current: true,
                };
                let allowed = decide(Renew, named, std::iter::repeat_n(live, count));
                assert_eq!(allowed.unwrap(), vec![None; count]);
            }
            assert_eq!(
                decide(Release, named, std::iter::empty()),
                Err(REFUSED.into())
            );
            assert_eq!(
                decide(Reserve, named, [Missing].into_iter()),
                Err(REFUSED.into())
            );
        }
    }
}
