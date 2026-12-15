// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Place work beside a terminal session list. The panel counts as one of the
//! panes. Only a full tab asks the host to check for finished programs.

use super::{
    RexBlockSlot, RexSessionInfo, RexWindowInfo, RoutePlacement, RoutePlan, SplitDirection,
    direction_for, next_available_window_label,
};

/// Only the local host snapshot advertises exact focus and placement beside a list.
pub const SNAPSHOT_KEY: &str = "rex-panel";

const COLUMNS: usize = 6;
const ROWS: usize = 3;

/// The terminal passes this ID in a single query field, never a session name.
pub fn valid_block(id: &str) -> bool {
    id.strip_prefix("block:").is_some_and(|tail| {
        !tail.is_empty()
            && tail.len() <= 64
            && tail.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

/// Bind by the block in the fresh Rex listing. A tab's title, folder, and
/// previously reported location may all have changed since the panel opened.
pub fn locate<'a>(
    sessions: &'a [RexSessionInfo],
    block: &str,
) -> Option<(&'a RexSessionInfo, &'a RexWindowInfo)> {
    if !valid_block(block) {
        return None;
    }
    let mut matches = sessions.iter().flat_map(|session| {
        session.windows.iter().flat_map(move |window| {
            window
                .block_ids
                .iter()
                .filter(move |id| id.as_str() == block)
                .map(move |_| (session, window))
        })
    });
    let row = matches.next()?;
    matches.next().is_none().then_some(row)
}

/// Select the largest pane with room to split. Measure the busiest line across
/// its span, since the other half of a mixed layout may have different cuts.
fn room(slots: &[RexBlockSlot], candidate: &RexBlockSlot, right: bool) -> bool {
    let interval = |slot: &RexBlockSlot| {
        if right {
            (slot.y, slot.y.saturating_add(slot.h))
        } else {
            (slot.x, slot.x.saturating_add(slot.w))
        }
    };
    let (low, high) = interval(candidate);
    // Rex rounds the origin and extent independently to thousandths.
    slots.iter().all(|slot| {
        let p = interval(slot).0;
        p < low
            || p.saturating_add(1) >= high
            || slots
                .iter()
                .filter(|other| {
                    let (start, end) = interval(other);
                    start <= p && p.saturating_add(1) < end
                })
                .count()
                < if right { COLUMNS } else { ROWS }
    })
}

/// An oversized or incomplete tab cannot take a split, even if an owner
/// has exited. The host can skip process checks for the entire tab.
#[must_use]
pub fn valid_layout(window: &RexWindowInfo) -> bool {
    let slots = &window.slots;
    // The two sides of a shared edge can round to adjacent thousandths.
    let overlaps = |a: &RexBlockSlot, b: &RexBlockSlot| {
        a.x.max(b.x).saturating_add(1) < a.x.saturating_add(a.w).min(b.x.saturating_add(b.w))
            && a.y.max(b.y).saturating_add(1) < a.y.saturating_add(a.h).min(b.y.saturating_add(b.h))
    };
    slots.len() <= ROWS * COLUMNS
        && slots.len() == window.block_ids.len()
        && !slots.iter().enumerate().any(|(i, slot)| {
            slot.w < 2
                || slot.h < 2
                || slot.x.saturating_add(slot.w) > 1001
                || slot.y.saturating_add(slot.h) > 1001
                || slot.block_id.is_empty()
                || !window.block_ids.contains(&slot.block_id)
                || slots[..i]
                    .iter()
                    .any(|s| s.block_id == slot.block_id || overlaps(slot, s))
        })
}

fn split<'a>(window: &'a RexWindowInfo, block: &str) -> Option<(&'a str, SplitDirection, bool)> {
    if !valid_layout(window) {
        return None;
    }
    let slots = &window.slots;
    if slots.len() < ROWS * COLUMNS {
        let direction = |slot: &RexBlockSlot| {
            let wide = slot.w >= slot.h || slot.w >= 600;
            for right in [wide, !wide] {
                let span = if right { slot.w } else { slot.h };
                if span < (if right { 240 } else { 440 }) || !room(slots, slot, right) {
                    continue;
                }
                return Some(match (right, span >= 990) {
                    (true, true) => SplitDirection::RightTwoThirds,
                    (false, true) => SplitDirection::BelowTwoThirds,
                    (true, false) => SplitDirection::Right,
                    (false, false) => SplitDirection::Below,
                });
            }
            None
        };
        if let Some((slot, dir)) = slots
            .iter()
            .filter_map(|s| direction(s).map(|d| (s, d)))
            .max_by_key(|(s, _)| {
                (
                    u32::from(s.w) * u32::from(s.h),
                    std::cmp::Reverse(s.y),
                    s.block_id != block,
                    s.x,
                )
            })
        {
            return Some((&slot.block_id, dir, false));
        }
    }
    slots
        .iter()
        .find(|slot| slot.reusable && slot.block_id != block)
        .map(|s| (s.block_id.as_str(), direction_for(s), true))
}

/// Keep the resolved project and working directory. Return the exact tab to
/// check for a free place only when a fresh split would exceed the grid.
#[must_use]
pub fn place(
    plan: &mut RoutePlan,
    sessions: &[RexSessionInfo],
    block: &str,
    overflow: Option<&str>,
) -> Option<(String, String)> {
    let (session, window) = locate(sessions, block)?;
    plan.session_label.clone_from(&session.label);
    // A previous overflow tab is usable only by the panel that created it
    // and only in the same session. A matching label does not bind a tab.
    let spare = overflow.and_then(|id| {
        session
            .windows
            .iter()
            .find(|w| w.id == id && w.id != window.id)
    });
    for target in [Some(window), spare].into_iter().flatten() {
        let Some((anchor, direction, replaces_anchor)) = split(target, block) else {
            continue;
        };
        plan.window_label = target.label.clone().unwrap_or_else(|| target.id.clone());
        plan.placement = RoutePlacement::SplitBlock {
            session_id: session.id.clone(),
            window_id: target.id.clone(),
            anchor_block_id: anchor.into(),
            direction,
            replaces_anchor,
        };
        // Before using a spare tab, let a finished pane in the main one give up its place.
        return (target.id != window.id).then(|| (session.id.clone(), window.id.clone()));
    }
    plan.window_label = next_available_window_label(session, "Vapor");
    plan.placement = RoutePlacement::NewWindow {
        session_id: session.id.clone(),
    };
    Some((session.id.clone(), window.id.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch::route_dispatch;

    const PANEL: &str = "block:12345678-1234-1234-1234-123456789abc";

    fn tiled(cols: u16, rows: u16) -> RexSessionInfo {
        let mut slots = vec![];
        for y in 0..rows {
            for x in 0..cols {
                slots.push(RexBlockSlot {
                    block_id: if x + 1 == cols && y + 1 == rows {
                        PANEL.into()
                    } else {
                        format!("block:{x}-{y}")
                    },
                    x: x * 1000 / cols,
                    y: y * 1000 / rows,
                    w: 1000 / cols,
                    h: 1000 / rows,
                    reusable: false,
                });
            }
        }
        RexSessionInfo {
            id: "session:1".into(),
            label: "work".into(),
            cwd: None,
            windows: vec![RexWindowInfo {
                id: "window:1".into(),
                label: Some("dashboard".into()),
                block_ids: slots.iter().map(|b| b.block_id.clone()).collect(),
                slots,
            }],
        }
    }

    fn route(sessions: &[RexSessionInfo]) -> RoutePlan {
        let mut plan = route_dispatch(
            "fix ci",
            Some("example"),
            Some("/sample"),
            &[],
            sessions,
            "/home",
            4,
        );
        let _ = place(&mut plan, sessions, PANEL, None);
        plan
    }

    #[test]
    fn a_panel_in_a_four_by_two_tab_keeps_the_new_project_beside_it() {
        let plan = route(&[tiled(4, 2)]);
        assert_eq!(
            (plan.project.as_str(), plan.cwd.as_str()),
            ("example", "/sample")
        );
        assert!(
            matches!(plan.placement,RoutePlacement::SplitBlock {session_id, window_id, anchor_block_id, replaces_anchor:false, ..}
            if session_id=="session:1" && window_id=="window:1" && anchor_block_id!=PANEL)
        );
    }

    fn fill(mut session: RexSessionInfo) -> RexSessionInfo {
        for index in session.windows[0].block_ids.len()..ROWS * COLUMNS {
            let plan = route(std::slice::from_ref(&session));
            let RoutePlacement::SplitBlock {
                anchor_block_id,
                direction,
                replaces_anchor: false,
                ..
            } = plan.placement
            else {
                panic!(
                    "unexpected spill at {index}: {:?}",
                    session.windows[0].slots
                );
            };
            super::super::tests::apply_split(
                &mut session.windows[0],
                &anchor_block_id,
                direction,
                &format!("block:new-{index}"),
            );
        }
        session
    }

    #[test]
    fn full_grid_never_replaces_the_panel_and_overflows_if_everyone_is_busy() {
        let mut session = fill(tiled(1, 1));
        let slots = &session.windows[0].slots;
        assert!(
            slots
                .iter()
                .all(|s| (160..=170).contains(&s.w) && (330..=340).contains(&s.h)),
            "{slots:?}"
        );
        session.windows[0].slots[0].reusable = true;
        assert!(
            matches!(route(std::slice::from_ref(&session)).placement,RoutePlacement::NewWindow{session_id} if session_id=="session:1")
        );
        session.windows[0].slots[5].reusable = true;
        let plan = route(std::slice::from_ref(&session));
        assert!(
            matches!(plan.placement,RoutePlacement::SplitBlock{anchor_block_id,replaces_anchor:true,..} if anchor_block_id==session.windows[0].slots[5].block_id)
        );
    }

    #[test]
    fn use_only_a_confirmed_spare_in_the_same_session() {
        let mut session = tiled(6, 3);
        let mut spare = tiled(1, 1).windows.remove(0);
        spare.label = Some("Vapor".into());
        spare.id = "spare".into();
        spare.block_ids[0] = "extra".into();
        spare.slots[0].block_id = "extra".into();
        session.windows.push(spare);
        let sessions = std::slice::from_ref(&session);
        let mut plan = route(sessions);
        assert!(matches!(plan.placement, RoutePlacement::NewWindow { .. }));
        let _ = place(&mut plan, sessions, PANEL, Some("removed"));
        assert!(matches!(plan.placement, RoutePlacement::NewWindow { .. }));
        assert!(place(&mut plan, sessions, PANEL, Some("spare")).is_some());
        assert!(
            matches!(plan.placement,RoutePlacement::SplitBlock{ref window_id,..} if window_id=="spare")
        );
        session.windows[0].slots[1].reusable = true;
        assert!(place(&mut plan, &[session], PANEL, Some("spare")).is_none());
        assert!(
            matches!(plan.placement,RoutePlacement::SplitBlock{window_id,replaces_anchor:true,..} if window_id=="window:1")
        );
    }

    #[test]
    fn duplicate_or_missing_panel_cannot_direct_a_launch() {
        let mut session = tiled(1, 1);
        assert!(matches!(
            route(&[session.clone(), session.clone()]).placement,
            RoutePlacement::NewSession
        ));
        session.windows[0].block_ids.clear();
        assert!(matches!(
            route(&[session]).placement,
            RoutePlacement::NewSession
        ));
        for id in [
            "",
            "block:",
            "block:target&beside=b",
            "split:1",
            "block:x%3F",
            "block:1\n",
            "--arg",
        ] {
            assert!(!valid_block(id));
        }
    }

    #[test]
    fn ambiguous_panes_and_overlapping_tiles_cannot_choose_an_anchor() {
        let mut session = tiled(2, 1);
        session.windows[0].block_ids.push(PANEL.into());
        assert!(locate(std::slice::from_ref(&session), PANEL).is_none());
        session.windows[0].block_ids.pop();
        session.windows[0].slots[1].x = 200;
        session.windows[0].slots[0].reusable = true;
        assert!(matches!(
            route(&[session]).placement,
            RoutePlacement::NewWindow { .. }
        ));
    }

    #[test]
    fn mixed_tab_keeps_both_axis_limits_at_every_launch() {
        let session = fill(tiled(4, 2));
        let slots = &session.windows[0].slots;
        for xy in 0..1000 {
            assert!(slots.iter().filter(|s| s.y <= xy && xy < s.y + s.h).count() <= COLUMNS);
            assert!(slots.iter().filter(|s| s.x <= xy && xy < s.x + s.w).count() <= ROWS);
        }
    }

    proptest::proptest! {
        #[test]
        fn input_damage_cannot_retire_the_panel_or_create_a_nineteenth_pane(
            cols in 1..=6_u16, rows in 1..=3_u16, bad in 0..20_usize, length in proptest::prelude::any::<u16>(), stale in proptest::prelude::any::<bool>(),
        ) {
            let mut session=tiled(cols,rows);
            let window=&mut session.windows[0];
            if let Some(slot)=window.slots.get_mut(bad){
                slot.w=length;
                slot.reusable=stale;
            }
            let plan=route(std::slice::from_ref(&session));
            if let RoutePlacement::SplitBlock { anchor_block_id,replaces_anchor,.. } = &plan.placement {
                let window=&session.windows[0];
                let slot=window.slots.iter().find(|s|&s.block_id==anchor_block_id).unwrap();
                proptest::prop_assert!(window.slots.len()<COLUMNS*ROWS || *replaces_anchor);
                proptest::prop_assert!(!replaces_anchor || (slot.reusable && anchor_block_id!=PANEL));
            }
        }
    }
}
