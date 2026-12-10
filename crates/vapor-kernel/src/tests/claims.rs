// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The claim number in effect keys and step identity, and child generations that are
//! never reset.

use super::scenarios::launch;
use super::{NoScript, mid, name, run, writing};
use crate::Config;
use crate::effects::{Intent, Outcome, Restart};
use crate::grants::GrantSet;
use crate::ids::EffectKey;
use crate::mailbox::{EffectResult, Occurrence};
use crate::step::{Request, child_mission_id};
use crate::txs;

const KEY: EffectKey = EffectKey {
    claim: 1,
    step: 41,
    index: 0,
};

#[test]
fn effect_key_text_carries_the_claim() {
    let m = mid(1);
    assert_eq!(KEY.to_string(), "1:41.0");
    assert_eq!(KEY.address(&m), format!("mission/{m}#fx=1:41.0"));
    let result = Occurrence::Effect {
        key: KEY,
        result: EffectResult::Ok,
    };
    assert_eq!(result.key(&Config::default()), "fx/1:41.0/ok");
}

#[test]
fn child_mission_id_hashes_the_address_with_the_claim() {
    use sha2::{Digest, Sha256};
    let m = mid(1);
    let other = EffectKey { claim: 2, ..KEY };
    assert_ne!(
        child_mission_id(&m, KEY),
        child_mission_id(&m, other),
        "two hosts that fork from the same state mint different child missions"
    );
    // The hash input is the full address, `mission/<id>#fx=1:41.0`.
    let digest = Sha256::digest(format!("mission/{m}#fx=1:41.0").as_bytes());
    let first = digest.first().copied().unwrap_or(0);
    const DIGITS: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
    let id = child_mission_id(&m, KEY).to_string();
    assert_eq!(id.as_bytes()[2], DIGITS[usize::from(first >> 3)]);
}

#[test]
fn steps_and_keys_are_identified_by_the_claim() {
    let config = Config::default();
    let mut t = super::world(true, &config);
    let m = mid(1);
    run(&mut t, &m, &NoScript, &config);
    let first_step = t.missions[&m].step;
    assert!(t.steps.contains_key(&(m.clone(), 1, first_step)));
    // A later claim: the next step and its effects carry it.
    t.missions.get_mut(&m).unwrap().claim = 2;
    super::scenarios_launch(&mut t, &m, "fix", &config);
    let step = t.missions[&m].step;
    let row = &t.steps[&(m.clone(), 2, step)];
    assert_eq!(row.claim, 2);
    assert!(row.effects.iter().all(|k| k.claim == 2 && k.step == step));
    assert!(!t.steps.contains_key(&(m.clone(), 1, step)));
}

#[test]
fn a_session_child_generation_is_never_reset() {
    let config = Config::default();
    let mut t = super::world(true, &config);
    let m = mid(1);
    let mut seen = 0;
    for _ in 0..3 {
        let (_, s) = launch(
            &mut t,
            &m,
            "fix",
            writing("w1"),
            Restart::Temporary,
            &config,
        )
        .unwrap();
        let row = t.children[&(m.clone(), name("fix"))].clone();
        assert!(row.generation > seen, "{} after {seen}", row.generation);
        seen = row.generation;
        txs::report(
            &mut t,
            &s,
            row.generation,
            txs::Report::Ended(Outcome::Finished),
            super::NOW,
            &config,
        )
        .unwrap();
        txs::route(&mut t, &config);
        run(&mut t, &m, &NoScript, &config);
    }
    // A later claim keeps counting from the same row.
    t.missions.get_mut(&m).unwrap().claim = 2;
    launch(
        &mut t,
        &m,
        "fix",
        writing("w1"),
        Restart::Temporary,
        &config,
    )
    .unwrap();
    assert!(t.children[&(m.clone(), name("fix"))].generation > seen);
}

#[test]
fn a_mission_child_generation_is_never_reset() {
    let config = Config::default();
    let mut t = super::world(true, &config);
    let m = mid(1);
    run(&mut t, &m, &NoScript, &config);
    let start = || {
        Request::new(Intent::MissionStart {
            name: name("sub"),
            grants: GrantSet::default(),
            kept: true,
        })
    };
    super::scenarios_act(&mut t, &m, vec![start()], &config);
    let first = t.children[&(m.clone(), name("sub"))].generation;
    // The child mission ends and leaves; starting the name again counts on.
    t.children
        .get_mut(&(m.clone(), name("sub")))
        .unwrap()
        .status = crate::tables::ChildStatus::Exited;
    super::scenarios_act(&mut t, &m, vec![start()], &config);
    let second = t.children[&(m.clone(), name("sub"))].generation;
    assert!(second > first, "{second} after {first}");
}
