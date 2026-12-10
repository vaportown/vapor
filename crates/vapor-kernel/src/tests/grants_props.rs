// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Containment is a partial order, and `meet` stays within both sides.

use std::collections::BTreeSet;

use proptest::prelude::*;

use crate::decisions::DecisionKind;
use crate::grants::{Grant, GrantSet, Pattern};

fn pattern() -> impl Strategy<Value = Pattern> {
    prop::sample::select(vec![
        "*",
        "session.*",
        "session.start",
        "session.prompt",
        "mission.*",
        "mission.start",
        "notify",
    ])
    .prop_map(Pattern::new)
}

fn scope() -> impl Strategy<Value = Pattern> {
    prop::sample::select(vec![
        "mission/self",
        "mission/self/child/fix",
        "mission/self/session/*",
        "*",
        "space/s1",
    ])
    .prop_map(Pattern::new)
}

fn grant() -> impl Strategy<Value = Grant> {
    (
        prop::collection::vec(pattern(), 1..3),
        scope(),
        prop::option::of(prop::collection::vec(
            prop::sample::select(vec!["codex:*", "claude:home", "claude:*"]).prop_map(Pattern::new),
            0..2,
        )),
        prop::option::of(prop::collection::vec(
            prop::sample::select(vec!["/a", "/a/b", "/c", "project/p1"]).prop_map(str::to_owned),
            0..2,
        )),
        prop::option::of(0u64..100),
        prop::option::of(0u64..100),
        prop::collection::btree_set(
            prop::sample::select(vec![
                DecisionKind::Question,
                DecisionKind::Prompt,
                DecisionKind::Limit,
            ]),
            0..3,
        ),
    )
        .prop_map(
            |(family, scope, harness, paths, fuel, until, decide)| Grant {
                id: "g".to_owned(),
                family,
                scope,
                harness,
                paths,
                fuel,
                until,
                decide: decide.into_iter().collect::<BTreeSet<_>>(),
                events: Vec::new(),
            },
        )
}

fn set() -> impl Strategy<Value = GrantSet> {
    prop::collection::vec(grant(), 0..3).prop_map(GrantSet)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, ..ProptestConfig::default() })]

    #[test]
    fn containment_is_reflexive(a in set()) {
        prop_assert!(a.contained_in(&a));
    }

    #[test]
    fn containment_is_transitive(a in set(), b in set(), c in set()) {
        if a.contained_in(&b) && b.contained_in(&c) {
            prop_assert!(a.contained_in(&c));
        }
    }

    #[test]
    fn meet_is_within_both(a in set(), b in set()) {
        let m = a.meet(&b);
        prop_assert!(m.contained_in(&a));
        prop_assert!(m.contained_in(&b));
    }

    #[test]
    fn a_child_within_its_parent_holds_no_more(child in set(), parent in set()) {
        if child.within_parent(&parent) {
            prop_assert!(crate::grants::held(&child, &parent).contained_in(&parent));
        }
    }
}
