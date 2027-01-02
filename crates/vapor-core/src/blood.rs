// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The only boundary with the Blood policy library. The build checks its generated header.
//! The exports retain no borrowed buffers and receive no host capabilities.

use crate::capacity::Change;

unsafe extern "C" {
    fn vapor_replacement_v1(flags: u8, elapsed_ms: u64) -> u8;
    fn vapor_held_v1(first: u64, at: u64) -> u8;
    fn vapor_observe_v1(flags: u8, reserve: u64, recover: u64, prior: u64, current: u64) -> u8;
    fn vapor_edit_v1(
        source: *const u8,
        source_len: usize,
        anchor: u64,
        caret: u64,
        insert: *const u8,
        insert_len: usize,
        out: *mut u8,
        out_len: usize,
    ) -> u64;
    fn vapor_style_v1(width: u32, zoom: u16, compact: u8, sizes: *mut u16, len: usize) -> u8;
    fn vapor_correspond_v1(flags: u8) -> u8;
    fn vapor_read_v1(seen: u32, top: u32, bottom: u32, height: u32, since: u64, now: u64) -> u64;
    fn vapor_menu_v1(rows: *mut u8, len: usize) -> u8;
    fn vapor_consent_v1(facts: u8) -> u8;
    fn vapor_rollout_v1(facts: u8, bucket: u8, percent: u8) -> u8;
    fn vapor_counts_v1(layout: u8, values: *mut u64, len: usize) -> u8;
    fn vapor_record_v1(state: u8, kind: u8, facts: u8) -> u8;
    fn vapor_recent_v1(flags: u8) -> u8;
    fn vapor_recovery_v1(state: u8, slot: u8, files: u8, flags: u8, out: *mut u8, len: usize)
    -> u8;
    fn vapor_session_path_v1(facts: u8, surface: u8) -> u8;
    fn vapor_browser_v1(phase: u8, event: u8, waiting: u64, number: u64) -> u8;
    fn vapor_reply_watch_v1(state: u8, timing: u8, event: u8, elapsed: u64) -> u8;
    fn vapor_setup_v1(facts: u16, choices: u8) -> u8;
    fn vapor_switch_v1(flags: u8, pick: u8) -> u8;
    fn vapor_reference_v1(flags: u8) -> u8;
    fn vapor_visits_v1(back: u16, ahead: u16, flags: u8) -> u16;
    fn vapor_row_v1(previous: u8, current: u8, facts: u8) -> u8;
    fn vapor_path_tail_v1(
        here: *const u8,
        here_len: usize,
        other: *const u8,
        other_len: usize,
    ) -> u64;
    fn vapor_sections_v1(filter: u8, rows: *mut u8, len: usize, counts: *mut u32, n: usize) -> u8;
    fn vapor_mission_v1(flags: u8, now: u64, report: u64, poll: u64) -> u8;
    fn vapor_watch_v1(
        flags: u8,
        times: *const u64,
        count: usize,
        until: *mut u64,
        len: usize,
    ) -> u8;
    fn vapor_forecast_v1(previous: u64, latest: u64, now: u64, resets: u8, back: u64) -> u8;
    fn vapor_focus_v1(by_key: u8, here: u64, first: u64, last: u64, count: u64) -> u64;
    fn vapor_page_v1(
        mode: u8,
        bounds: *const u64,
        count: usize,
        rows: *const u64,
        len: usize,
        cursor: *mut u64,
        slots: usize,
    ) -> u8;
    fn vapor_retained_v1(aged: u64, head: u64, previous: u64, capacity: u64) -> u64;
    fn vapor_reservations_v1(op: u8, named: u8, rows: *mut u8, len: usize) -> u8;
    fn vapor_notice_v1(
        op: u8,
        flags: u8,
        now: u64,
        updated: u64,
        until: u64,
        expires: u64,
        arg: u64,
    ) -> u8;
    fn vapor_join_v1(flags: u8, start: u64, added: u64, next: u64, removed: u64) -> u8;
    fn vapor_paint_v1(cells: *mut u8, len: usize) -> u32;
    fn vapor_turn_v1(step: u8, flags: u8, now: u64, due: u64) -> u8;
    fn vapor_reach_v1(flags: u8, column: u16, start: u16, width: u16) -> u8;
    fn vapor_panes_v1(flags: u8) -> u32;
    fn vapor_toolbar_v1(page: u8, menu: u8, mode: u8) -> u8;
    fn vapor_navigation_v1(section: u8, caps: u8) -> u32;
    fn vapor_delivery_v1(launch: u8, phase: u8, event: u8) -> u8;
    fn vapor_permission_v1(items: *const u8, len: usize) -> u8;
    fn vapor_answer_v1(count: u8, caps: u8, stage: u8, selected: u16, action: u8) -> u32;
    fn vapor_admit_v1(action: u32, picked: u64, current: u64, caps: u8) -> u8;
    fn vapor_typeset_v1(source: *const u8, source_len: usize, out: *mut u64, out_len: usize)
    -> u64;
    fn vapor_reader_v1(
        flags: u8,
        asks: u32,
        missions: u32,
        code: *const u8,
        code_len: usize,
        out: *mut u64,
        out_len: usize,
    ) -> u64;
    fn vapor_search_v1(
        query: *const u64,
        query_len: usize,
        lines: *const u32,
        lines_len: usize,
        hits: *mut u64,
        hits_len: usize,
    ) -> u64;
    fn vapor_marks_v1(
        query: *const u64,
        query_len: usize,
        line: *const u32,
        line_len: usize,
        flags: u8,
        trail: *mut u64,
        trail_len: usize,
        marks: *mut u8,
        marks_len: usize,
    ) -> u8;
    fn vaporpolicy_rt_last_trap_code() -> i32;
}

/// A complete page of search results or a refusal. A failed call never
/// contributes a partial ranking.
pub(crate) fn search(query: &[u64], lines: &[u32], hits: &mut [u64]) -> Option<u64> {
    // SAFETY: Slices are live, the output is exclusive, and no buffer is retained.
    let (count, trap) = unsafe {
        let n = vapor_search_v1(
            query.as_ptr(),
            query.len(),
            lines.as_ptr(),
            lines.len(),
            hits.as_mut_ptr(),
            hits.len(),
        );
        (n, vaporpolicy_rt_last_trap_code())
    };
    if trap != 0 {
        return None;
    }
    count.checked_sub(1)
}

pub(crate) fn marks(query: &[u64], line: &[u32], flags: u8) -> Option<Vec<u8>> {
    let mut trail = vec![0; line.len()];
    let mut marks = vec![0; line.len()];
    // SAFETY: The two scratch slices have one cell per scalar, do not overlap
    // each other or the inputs and live until the call returns.
    let result = unsafe {
        let ok = vapor_marks_v1(
            query.as_ptr(),
            query.len(),
            line.as_ptr(),
            line.len(),
            flags,
            trail.as_mut_ptr(),
            trail.len(),
            marks.as_mut_ptr(),
            marks.len(),
        );
        (ok, vaporpolicy_rt_last_trap_code())
    };
    (result == (1, 0) && marks.iter().all(|m| *m <= 1)).then_some(marks)
}

pub(crate) fn group(
    changes: [bool; 5],
    start: usize,
    added: usize,
    next: usize,
    removed: usize,
) -> crate::presentation::Group {
    use crate::presentation::Group;
    let flags = changes
        .iter()
        .enumerate()
        .fold(0u8, |n, (i, &yes)| n | ((yes as u8) << i));
    // SAFETY: Counts and tags only. A failed call starts a separate undo step.
    match unsafe {
        (
            vapor_join_v1(
                flags,
                start as u64,
                added as u64,
                next as u64,
                removed as u64,
            ),
            vaporpolicy_rt_last_trap_code(),
        )
    } {
        (2, 0) => Group::Insert,
        (3, 0) => Group::Delete,
        _ => Group::Separate,
    }
}

/// Cells use four bits for changed, occupied, previously occupied, and
/// multi-scalar. Return one byte per cell plus a possible erase to end.
pub fn paint(cells: &mut [u8]) -> Option<(&[u8], bool)> {
    // SAFETY: Exactly one disjoint byte slice. No pointer can outlive the export.
    let (result, trap) = unsafe {
        (
            vapor_paint_v1(cells.as_mut_ptr(), cells.len()),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    if trap != 0 || result >> 18 != 0 {
        return None;
    }
    let erase = result & (1 << 17) != 0;
    let end = (result & 0x1ffff).checked_sub(1)? as usize;
    if erase && end >= cells.len() {
        return None;
    }
    let ink = cells.get(..end)?;
    ink.iter().all(|&n| n <= 1).then_some((ink, erase))
}

pub(crate) fn menu(rows: &mut [u8]) -> bool {
    // SAFETY: This unique slice is borrowed for the call only. The host
    // checks the shape of every returned range before reading its text.
    let result = unsafe {
        (
            vapor_menu_v1(rows.as_mut_ptr(), rows.len()),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    result == (1, 0)
}

pub(crate) fn consent(facts: u8) -> Option<u8> {
    // SAFETY: Scalar input only. A trap never grants permission to report.
    let (tag, trap) = unsafe { (vapor_consent_v1(facts), vaporpolicy_rt_last_trap_code()) };
    (trap == 0 && (1..=6).contains(&tag)).then_some(tag)
}

pub(crate) fn rollout(facts: u8, bucket: u8, percent: u8) -> Option<u8> {
    // SAFETY: Only the version comparison flags and rollout numbers cross.
    let (tag, trap) = unsafe {
        (
            vapor_rollout_v1(facts, bucket, percent),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    (trap == 0 && (1..=6).contains(&tag)).then_some(tag)
}

pub(crate) fn counts(layout: u8, mut values: [u64; 5]) -> Option<[u64; 5]> {
    // SAFETY: This stack copy is the sole owner. The export borrows it for this call only.
    let (ok, trap) = unsafe {
        (
            vapor_counts_v1(layout, values.as_mut_ptr(), values.len()),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    (trap == 0 && ok == 1).then_some(values)
}

pub(crate) fn record(state: u8, kind: u8, facts: u8) -> Option<u8> {
    // SAFETY: Only scalar tags cross the synchronous boundary.
    let (bits, trap) = unsafe {
        (
            vapor_record_v1(state, kind, facts),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    (trap == 0 && matches!(bits, 0..=3 | 5 | 7 | 8 | 10)).then_some(bits)
}

pub(crate) fn recent(flags: u8) -> Option<u8> {
    // SAFETY: The export accepts only scalar flags.
    let (bits, trap) = unsafe { (vapor_recent_v1(flags), vaporpolicy_rt_last_trap_code()) };
    (trap == 0 && matches!(bits, 0..=3 | 6 | 7)).then_some(bits)
}

/// [usage.actions] Menu choices are distinct from executable login
/// requests. Removal, separation, sharing and claiming a reset all need a
/// second decision. The native review handles only the first three cases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginOption {
    Read,
    Private,
    SignIn,
    Resume,
    Activate,
    ReviewReset,
    Start,
    SetDefault,
    ReviewSeparation,
    ReviewSharing,
    ReviewRemoval,
}

pub fn login_menu(
    login: &vapor_proto::home::Login,
    late: bool,
) -> Option<impl Iterator<Item = LoginOption>> {
    use LoginOption::*;
    use vapor_proto::ExclusiveSlotState as Slot;
    use vapor_proto::home::{Files, LoginState};
    let state = match login.state {
        LoginState::Ready => 0,
        LoginState::Empty => 1,
        LoginState::SignedOut => 2,
        LoginState::OnHold { .. } => 3,
        LoginState::Parked => 4,
        LoginState::Kept => 5,
        LoginState::Unknown => 6,
    };
    let slot = match login.antigravity.map(|a| a.slot) {
        None => 0,
        Some(None) => 1,
        Some(Some(Slot::Active)) => 2,
        Some(Some(Slot::Parked)) => 3,
        Some(Some(Slot::Switching)) => 4,
    };
    let files = match login.uses.as_ref().map(|u| u.files) {
        None => 0,
        Some(Files::Own) => 1,
        Some(Files::Shared) => 2,
        Some(Files::Separate) => 3,
    };
    let flags = u8::from(login.antigravity.is_some_and(|a| !a.default))
        | u8::from(login.trouble.is_some()) << 1
        | u8::from(login.to_claim > 0) << 2
        | u8::from(login.by_name) << 3
        | u8::from(late) << 4
        | u8::from(login.sign_in_expires.is_some()) << 5
        | u8::from(login.uses.as_ref().is_some_and(|u| u.first.is_some())) << 6;
    const CHOICES: [LoginOption; 11] = [
        Read,
        Private,
        SignIn,
        Resume,
        Activate,
        ReviewReset,
        Start,
        SetDefault,
        ReviewSeparation,
        ReviewSharing,
        ReviewRemoval,
    ];
    let mut out = [0_u8; 10];
    // SAFETY: The call receives only scalar facts and exclusive access
    // to this fixed buffer. The export doesn't retain the pointer.
    let (n, trap) = unsafe {
        (
            vapor_recovery_v1(state, slot, files, flags, out.as_mut_ptr(), out.len()),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    let n = usize::from(n);
    let ids = out.get(..n)?;
    if trap != 0
        || ids.last() != Some(&11)
        || !ids.contains(&1)
        || ids
            .iter()
            .enumerate()
            .any(|(i, &id)| !(1..=11).contains(&id) || ids[..i].contains(&id))
    {
        return None;
    }
    Some(
        out.into_iter()
            .take(n)
            .map(|id| CHOICES[usize::from(id - 1)]),
    )
}

pub(crate) fn session_path(facts: u8, surface: u8) -> u8 {
    // SAFETY: Two scalar values. A trap never opens a session.
    let (next, trap) = unsafe {
        (
            vapor_session_path_v1(facts, surface),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    if trap == 0 { next } else { 0 }
}

pub(crate) fn browser(phase: u8, event: u8, waiting: u64, number: u64) -> u8 {
    // SAFETY: Four scalars. No URL or host memory is shared.
    let (change, trap) = unsafe {
        (
            vapor_browser_v1(phase, event, waiting, number),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    if trap == 0 { change } else { 0 }
}

pub(crate) fn reply_watch(state: u8, timing: u8, event: u8, elapsed: u64) -> Option<u8> {
    // SAFETY: Four scalar observations. No host storage or input text.
    let (bits, trap) = unsafe {
        (
            vapor_reply_watch_v1(state, timing, event, elapsed),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    (trap == 0 && bits != 0).then_some(bits)
}

pub(crate) fn setup(facts: u16, choices: u8) -> Option<u8> {
    // SAFETY: Both values are scalars. No host storage is shared.
    let (step, trap) = unsafe {
        (
            vapor_setup_v1(facts, choices),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    (trap == 0 && (1..=10).contains(&step)).then_some(step)
}

pub(crate) fn switch(flags: u8, pick: u8) -> Option<u8> {
    // SAFETY: Only two bounded scalars cross this synchronous call.
    let (bits, trap) = unsafe {
        (
            vapor_switch_v1(flags, pick),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    (trap == 0 && bits < 8).then_some(bits)
}

/// A reference can keep a live status and can be replaced from the
/// current page. A missing policy closes the read-only view.
pub fn reference(facts: [bool; 7]) -> (bool, bool) {
    let flags = facts
        .into_iter()
        .enumerate()
        .fold(0u8, |acc, (i, set)| acc | (u8::from(set) << i));
    // SAFETY: A single scalar crosses this synchronous call.
    let (bits, trap) = unsafe { (vapor_reference_v1(flags), vaporpolicy_rt_last_trap_code()) };
    if trap == 0 && bits < 4 {
        (bits & 1 != 0, bits & 2 != 0)
    } else {
        (false, false)
    }
}

/// Distances skip withdrawn or filtered destinations. Each direction
/// can hold at most sixteen visits. A failed call disables both.
pub fn visits(back: u16, ahead: u16, facts: [bool; 5]) -> [u8; 2] {
    let flags = facts
        .into_iter()
        .enumerate()
        .fold(0u8, |acc, (i, set)| acc | (u8::from(set) << i));
    // SAFETY: Three scalars passed by value, no references or allocation.
    let (steps, trap) = unsafe {
        (
            vapor_visits_v1(back, ahead, flags),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    let pair = steps.to_le_bytes();
    if trap == 0 && pair[0] <= 16 && pair[1] <= 16 {
        pair
    } else {
        [0, 0]
    }
}

/// Shared sidebar presentation. An unavailable rule can only remove
/// decoration. It cannot suppress a session, identity label or excerpt.
pub fn row_cues(previous: u8, current: u8, facts: u8) -> u8 {
    // SAFETY: Three integers passed by value. The function retains no state.
    let (bits, trap) = unsafe {
        (
            vapor_row_v1(previous, current, facts),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    if trap == 0 && bits < 16 { bits } else { 0 }
}

/// A path fragment may only begin after a slash or at the start of the
/// original string. On a trap or a split scalar, show the full path.
pub fn path_tail(here: &str, other: &str) -> usize {
    // SAFETY: Both non-mutating byte slices live for the whole call.
    let (at, trap) = unsafe {
        let offset = vapor_path_tail_v1(here.as_ptr(), here.len(), other.as_ptr(), other.len());
        (offset, vaporpolicy_rt_last_trap_code())
    };
    if trap == 0 && at > 0 && at < here.len() as u64 && here.as_bytes()[at as usize - 1] == b'/' {
        at as usize
    } else {
        0
    }
}

/// Replace each section tag with a visibility bit. Counts include hidden
/// matches so a filter never shadows the other available sections.
pub fn sections(filter: u8, rows: &mut [u8]) -> Option<[u32; 7]> {
    let mut counts = [0u32; 7];
    // SAFETY: The two disjoint, initialized slices are borrowed only for this call.
    let result = unsafe {
        (
            vapor_sections_v1(
                filter,
                rows.as_mut_ptr(),
                rows.len(),
                counts.as_mut_ptr(),
                counts.len(),
            ),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    (result == (1, 0)
        && counts[0] as usize == rows.len()
        && counts[1..].iter().map(|&n| u64::from(n)).sum::<u64>() == rows.len() as u64
        && rows.iter().all(|&v| v <= 1)
        && counts
            .get(usize::from(filter))
            .is_some_and(|&n| n as usize == rows.iter().filter(|&&v| v != 0).count()))
    .then_some(counts)
}

pub(crate) fn mission(flags: u8, now: u64, report: u64, poll: u64) -> Option<u8> {
    // SAFETY: Only scalar facts cross the boundary. Capture this call's trap
    // before asking the policy for any other decision.
    match unsafe {
        (
            vapor_mission_v1(flags, now, report, poll),
            vaporpolicy_rt_last_trap_code(),
        )
    } {
        (mask @ 128..=143, 0) => Some(mask),
        _ => None,
    }
}

pub(crate) fn watch(flags: u8, times: &[u64; 9]) -> Option<(u8, u64)> {
    let mut until = 0;
    // SAFETY: Both buffers live for this call and are disjoint. The output
    // holds a single initialized deadline. The library retains no pointers.
    let (action, trap) = unsafe {
        (
            vapor_watch_v1(flags, times.as_ptr(), times.len(), &mut until, 1),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    (trap == 0 && action != 0).then_some((action, until))
}

pub(crate) fn forecast(previous: u64, latest: u64, now: u64, reset: Option<u64>) -> Option<bool> {
    // SAFETY: The presence bit distinguishes a reset at zero from no reset.
    // No references cross the boundary and the runtime keeps no observations.
    match unsafe {
        (
            vapor_forecast_v1(
                previous,
                latest,
                now,
                u8::from(reset.is_some()),
                reset.unwrap_or_default(),
            ),
            vaporpolicy_rt_last_trap_code(),
        )
    } {
        (1, 0) => Some(false),
        (2, 0) => Some(true),
        _ => None,
    }
}

pub(crate) fn focus(
    by_key: bool,
    here: Option<usize>,
    first: Option<usize>,
    last: usize,
    count: usize,
) -> Option<usize> {
    let pos = |n: Option<usize>| n.map_or(0, |n| (n as u64).saturating_add(1));
    // SAFETY: All inputs and the result are scalar indices, with no retained state.
    let (n, trap) = unsafe {
        (
            vapor_focus_v1(
                u8::from(by_key),
                pos(here),
                pos(first),
                last as u64,
                count as u64,
            ),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    let index = usize::try_from(n.checked_sub(1)?).ok()?;
    (trap == 0 && index < count.max(1)).then_some(index)
}

/// A supplied cursor is a claim from a peer. With no claim the daemon
/// asks for the next cursor from the same ordered positions.
pub fn event_cursor(
    after: u64,
    head: u64,
    gap: Option<(u64, u64)>,
    limit: usize,
    rows: &[u64],
    claimed: Option<u64>,
) -> Option<u64> {
    let mode = u8::from(gap.is_some()) + 2 * u8::from(claimed.is_some());
    let (from, to) = gap.unwrap_or_default();
    let bounds = [after, head, from, to, u64::try_from(limit).ok()?];
    let mut next = claimed.unwrap_or(after);
    // SAFETY: The caller owns all three disjoint slices. The library
    // writes only the one cursor slot, retaining no references.
    let (ok, trap) = unsafe {
        (
            vapor_page_v1(
                mode,
                bounds.as_ptr(),
                bounds.len(),
                rows.as_ptr(),
                rows.len(),
                &mut next,
                1,
            ),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    (ok == 1
        && trap == 0
        && claimed.is_none_or(|n| next == n)
        && (after..=head.max(after)).contains(&next))
    .then_some(next)
}

/// An invalid retention result must not authorize removing another row.
/// Only a cut required by age or row count may extend the previous one.
pub fn retained_prefix(aged: u64, head: u64, previous: u64, capacity: u64) -> u64 {
    // SAFETY: Four integers passed by value, without host state.
    let (through, trap) = unsafe {
        (
            vapor_retained_v1(aged, head, previous, capacity),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    if trap != 0
        || through < previous
        || through > head
        || (through > previous && through > aged && head - through < capacity)
    {
        return previous.min(head);
    }
    through
}

/// A whole reservation batch under the store's write lock. A trap or
/// incomplete output is never an invitation to try the write another way.
pub fn reservation_batch(op: u8, named: bool, rows: &mut [u8]) -> Option<bool> {
    // SAFETY: The exclusive slice stays live for the call. The library
    // writes only this slice and retains no pointer or host capability.
    let (result, trap) = unsafe {
        (
            vapor_reservations_v1(op, named.into(), rows.as_mut_ptr(), rows.len()),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    if trap != 0 || rows.iter().any(|row| !(128..=134).contains(row)) {
        return None;
    }
    match result {
        1 if rows.iter().all(|row| *row == 128) => Some(true),
        2 if rows.iter().any(|row| *row != 128) => Some(false),
        _ => None,
    }
}

/// Scalar boundary used by vapor-notify. The caller owns the operation
/// tags and performs the request-specific checks inside the transaction.
pub fn notification_step(op: u8, flags: u8, clock: [u64; 5]) -> Option<u8> {
    let [now, updated, until, expires, arg] = clock;
    // SAFETY: All arguments are scalars and the trap belongs to this call.
    match unsafe {
        (
            vapor_notice_v1(op, flags, now, updated, until, expires, arg),
            vaporpolicy_rt_last_trap_code(),
        )
    } {
        (plan @ 1..=15, 0) => Some(plan),
        _ => None,
    }
}

pub(crate) fn turn(step: u8, flags: u8, now: u64, due: u64) -> u8 {
    // SAFETY: Scalar inputs only. The per-thread trap belongs to this exact transition.
    let (next, trap) = unsafe {
        (
            vapor_turn_v1(step, flags, now, due),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    if trap == 0 { next } else { 0 }
}

pub(crate) fn reach(flags: u8, column: u16, start: u16, width: u16) -> Option<u16> {
    // SAFETY: The export accepts every scalar. A bad distance or trap is a miss.
    match unsafe {
        (
            vapor_reach_v1(flags, column, start, width),
            vaporpolicy_rt_last_trap_code(),
        )
    } {
        (n @ 1..=3, 0) => Some(u16::from(n - 1)),
        _ => None,
    }
}

pub(crate) fn replacement(flags: u8, elapsed_ms: u64) -> Option<u8> {
    // SAFETY: Only flags and a duration cross the boundary. Check the
    // thread's trap before calling any other export.
    match unsafe {
        (
            vapor_replacement_v1(flags, elapsed_ms),
            vaporpolicy_rt_last_trap_code(),
        )
    } {
        (step @ 1..=3, 0) => Some(step),
        _ => None,
    }
}

pub(crate) fn held(first: u64, at: u64) -> Option<bool> {
    // SAFETY: The export accepts every pair of timestamps. Only this thread can read
    // the trap for this call. No other Blood call may come between the two.
    match unsafe { (vapor_held_v1(first, at), vaporpolicy_rt_last_trap_code()) } {
        (1, 0) => Some(false),
        (2, 0) => Some(true),
        _ => None,
    }
}

pub(crate) fn observe(
    low: bool,
    reserve: u64,
    recover: u64,
    previous: Option<u64>,
    current: Option<u64>,
) -> Option<Change> {
    let flags =
        u8::from(low) | (u8::from(previous.is_some()) << 1) | (u8::from(current.is_some()) << 2);
    // SAFETY: The presence bits are in 0..=7. Every sample value, including zero,
    // is legal. Read the return value and the same thread's trap together.
    let (result, trap) = unsafe {
        let value = vapor_observe_v1(
            flags,
            reserve,
            recover,
            previous.unwrap_or_default(),
            current.unwrap_or_default(),
        );
        (value, vaporpolicy_rt_last_trap_code())
    };
    match (result, trap) {
        (1, 0) => Some(Change::Open),
        (2, 0) => Some(Change::Recover),
        (3, 0) => Some(Change::Keep),
        _ => None,
    }
}

/// Apply a single committed replacement. Refuse a range inside a grapheme,
/// invalid output, or a final document larger than the host's field limit.
pub fn replace(
    source: &str,
    anchor: usize,
    caret: usize,
    insert: &str,
    limit: usize,
) -> Option<String> {
    if anchor.max(caret) > source.len() {
        return None;
    }
    let len = (source.len() - anchor.abs_diff(caret)).checked_add(insert.len())?;
    if len > limit {
        return None;
    }
    let mut out = vec![0; len];
    // SAFETY: inputs are UTF-8 borrows that outlive the call. The exact output
    // allocation is disjoint and stays live through validation of the result.
    let (result, trap) = unsafe {
        let result = vapor_edit_v1(
            source.as_ptr(),
            source.len(),
            anchor as u64,
            caret as u64,
            insert.as_ptr(),
            insert.len(),
            out.as_mut_ptr(),
            out.len(),
        );
        (result, vaporpolicy_rt_last_trap_code())
    };
    if trap != 0 || result.checked_sub(1) != Some(len as u64) {
        return None;
    }
    String::from_utf8(out).ok()
}

/// The inherited channel binds each view to a single Home instance. A pick
/// must still refer to the same displayed version when it reaches that Home.
#[derive(Clone, Copy)]
pub enum Control {
    Frame = 1,
    Document,
    Return,
    Confirm,
}

#[derive(Default, Clone, Copy)]
pub struct Availability {
    pub active: bool,
    pub connected: bool,
    pub editable: bool,
    pub reviewed: bool,
}

impl Availability {
    pub fn accepts(self, action: Control, displayed: u64, live: u64) -> bool {
        let caps = u8::from(self.active)
            | (u8::from(self.connected) << 1)
            | (u8::from(self.editable) << 2)
            | (u8::from(self.reviewed) << 3);
        // SAFETY: All inputs are numeric. A refusal, trap or unknown tag disables the control.
        let result = unsafe {
            let result = vapor_admit_v1(action as u32, displayed, live, caps);
            (result, vaporpolicy_rt_last_trap_code())
        };
        result == (2, 0)
    }
}

/// [queue.answer-once] Display state for an already submitted operation.
/// The only input to this rule is a host-matched event. No event initiates
/// a new request or allows a retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Delivery {
    Idle,
    Waiting,
    Interrupted,
    Confirmed,
    Changed,
    Declined,
    Uncertain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum DeliveryEvent {
    Sent,
    Disconnect,
    Done,
    Started,
    Changed,
    Declined,
    Unknown,
    Dismiss,
}

impl Delivery {
    pub fn after(self, launch: bool, event: DeliveryEvent) -> Self {
        // SAFETY: this export takes three integers by value and retains no state.
        let (phase, trap) = unsafe {
            let n = vapor_delivery_v1(u8::from(launch), self as u8, event as u8);
            (n, vaporpolicy_rt_last_trap_code())
        };
        match (trap, phase) {
            (0, 0) => Self::Idle,
            (0, 1) => Self::Waiting,
            (0, 2) => Self::Interrupted,
            (0, 3) => Self::Confirmed,
            (0, 4) => Self::Changed,
            (0, 5) => Self::Declined,
            _ => Self::Uncertain,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum AnswerStage {
    #[default]
    Select,
    Write,
    Preview,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnswerAction {
    Show,
    Select(usize),
    Write,
    Preview,
    Submit,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AnswerState {
    pub stage: AnswerStage,
    pub selected: u16,
    pub ready: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnswerForm {
    pub choices: usize,
    pub multiple: bool,
    pub writable: bool,
}

/// A decision to *show* a fixed menu, never to act on it. Only the
/// existing client wording maps to these choices. Any lasting choice
/// has to disclose its scope in the same review as the command.
pub fn permission_menu(items: &[vapor_proto::home::Answer]) -> bool {
    let mut tags = [0u8; 4];
    let Some(tags) = tags.get_mut(..items.len()) else {
        return false;
    };
    let mut scoped = false;
    for (tag, item) in tags.iter_mut().zip(items) {
        if item.opens {
            return false;
        }
        let scope = item.covers.as_deref();
        *tag = match (item.id.as_str(), item.label.as_str(), scope) {
            ("allow_once", "Allow once", None) => 1,
            ("reject_once", "Reject", None) => 2,
            ("allow_always", "Always allow", Some(s)) if !s.trim().is_empty() => 3,
            ("reject_always", "Always reject", Some(s)) if !s.trim().is_empty() => 4,
            ("approve", "Approve", None) => 5,
            ("decline", "Decline", None) => 6,
            _ => return false,
        };
        scoped |= scope.is_some();
    }
    // SAFETY: A bounded slice of local option tags, borrowed for this call only.
    let result = unsafe {
        (
            vapor_permission_v1(tags.as_ptr(), tags.len()),
            vaporpolicy_rt_last_trap_code(),
        )
    };
    result == (if scoped { 2 } else { 1 }, 0)
}

impl AnswerForm {
    /// Home supplies the current text and exposure. A stale or invalid selection never sends.
    pub fn advance(
        self,
        state: AnswerState,
        words: bool,
        read: bool,
        action: AnswerAction,
    ) -> Option<AnswerState> {
        let count = u8::try_from(self.choices).ok().filter(|n| *n <= 16)?;
        let caps = u8::from(self.multiple)
            | (u8::from(self.writable) << 1)
            | (u8::from(words) << 2)
            | (u8::from(read) << 3);
        let op = match action {
            AnswerAction::Show => 0,
            AnswerAction::Select(at) if at < self.choices => at as u8 + 1,
            AnswerAction::Select(_) => return None,
            AnswerAction::Write => 17,
            AnswerAction::Preview => 18,
            AnswerAction::Submit => 19,
        };
        // SAFETY: Only scalar observations cross this boundary.
        let (out, trap) = unsafe {
            let value = vapor_answer_v1(count, caps, state.stage as u8, state.selected, op);
            (value, vaporpolicy_rt_last_trap_code())
        };
        let stage = match (out >> 16) & 3 {
            0 => AnswerStage::Select,
            1 => AnswerStage::Write,
            2 => AnswerStage::Preview,
            _ => return None,
        };
        let selected = out as u16;
        let ready = out & 0x40000 != 0;
        let send = out & 0x80000 != 0;
        if trap != 0
            || out >> 20 != 16
            || u32::from(selected) >= 1 << count
            || (!self.multiple && selected.count_ones() > 1)
            || (!self.writable && stage != AnswerStage::Select)
            || (ready && (!read || stage == AnswerStage::Write))
            || send != (action == AnswerAction::Submit)
            || (send && (!ready || selected != state.selected || stage != state.stage))
        {
            return None;
        }
        Some(AnswerState {
            stage,
            selected,
            ready,
        })
    }
}

/// Length of the uninterrupted prefix the person has had time to see.
pub fn read_to(seen: u32, top: u32, bottom: u32, height: u32, since: u64, now: u64) -> Option<u32> {
    // SAFETY: Only scalar measurements cross the boundary. A trap, a
    // refusal or an invalid result cannot grant credit for a new span.
    let (value, trap) = unsafe {
        let value = vapor_read_v1(seen, top, bottom, height, since, now);
        (value, vaporpolicy_rt_last_trap_code())
    };
    let next = u32::try_from(value.checked_sub(1)?).ok()?;
    (trap == 0 && (seen..=height).contains(&next)).then_some(next)
}

/// Reply controls, in order: enter, return, send, queue, steer.
pub fn correspond(caps: [bool; 7]) -> Option<[bool; 5]> {
    let bits = caps
        .into_iter()
        .rev()
        .fold(0u8, |bits, bit| (bits << 1) | u8::from(bit));
    // SAFETY: Only scalar flags cross the boundary. Unknown bits fail closed.
    let (result, trap) = unsafe {
        let result = vapor_correspond_v1(bits);
        (result, vaporpolicy_rt_last_trap_code())
    };
    if result & 0xe0 != 0x80 || trap != 0 {
        return None;
    }
    Some(std::array::from_fn(|i| result & (1 << i) != 0))
}

/// Each host can switch locally between a list, its open reader, and a
/// reader with the sidebar hidden. Only Home can change what they contain.
#[derive(Debug, PartialEq, Eq, serde::Serialize)]
pub struct Panes {
    pub list: bool,
    pub reader: bool,
    pub back: bool,
    pub reply: bool,
    pub picker: bool,
    // v1 hosts that predate request picking only know the Workers control.
    pub workers: bool,
    pub density: bool,
    pub balances: bool,
    pub editor: bool,
}

impl Panes {
    fn decode(bits: u8, workers: bool) -> Option<Self> {
        if bits & 3 == 0 || (bits & 56).count_ones() > 1 {
            return None;
        }
        Some(Self {
            list: bits & 1 != 0,
            reader: bits & 2 != 0,
            back: bits & 4 != 0,
            reply: bits & 8 != 0,
            picker: bits & 16 != 0,
            workers: workers && bits & 16 != 0,
            density: bits & 32 != 0,
            balances: bits & 64 != 0,
            editor: bits & 128 != 0,
        })
    }
}

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
pub struct Layout {
    pub sessions: Panes,
    pub reading: Panes,
    pub collapsed: Panes,
}

pub fn layout(caps: [bool; 7]) -> Option<Layout> {
    let [wide, review, reply, enter, workers, requests, balances] = caps;
    let flags = [wide, review, reply, enter, workers || requests, balances]
        .into_iter()
        .rev()
        .fold(0u8, |bits, bit| (bits << 1) | u8::from(bit));
    // SAFETY: Only scalar flags cross the boundary. Refuse a bad tag, an
    // empty presentation, overlapping controls, or a trapped call.
    let (plan, trap) = unsafe {
        let word = vapor_panes_v1(flags);
        (word.to_le_bytes(), vaporpolicy_rt_last_trap_code())
    };
    if trap != 0 || plan[3] != 1 {
        return None;
    }
    Some(Layout {
        sessions: Panes::decode(plan[0], workers)?,
        reading: Panes::decode(plan[1], workers)?,
        collapsed: Panes::decode(plan[2], workers)?,
    })
}

/// A single, consistent set of routes for this frame. Display labels and
/// the private operations they represent stay with Home.
pub struct Navigation {
    pub page: u8,
    pub menu: u8,
    pub action: u8,
    pub terminal: u8,
}

impl Navigation {
    /// A failed shortcut lookup leaves the complete menu available.
    pub fn toolbar(&self, wide: bool, replying: bool) -> u8 {
        let mode = u8::from(wide) | (u8::from(replying) << 1);
        // SAFETY: Three scalar bytes in and one out. Only routes already
        // offered by this frame may appear on the toolbar.
        let (links, trap) = unsafe {
            let links = vapor_toolbar_v1(self.page, self.menu, mode);
            (links, vaporpolicy_rt_last_trap_code())
        };
        if trap == 0 && links & !self.menu == 0 {
            links
        } else {
            0
        }
    }
}

pub fn navigation(section: u8, caps: [bool; 7]) -> Option<Navigation> {
    let bits = caps
        .into_iter()
        .rev()
        .fold(0u8, |bits, bit| (bits << 1) | u8::from(bit));
    // SAFETY: Both arguments and the result are scalar. No OS handles cross the boundary.
    let (result, trap) = unsafe {
        let result = vapor_navigation_v1(section, bits);
        (result, vaporpolicy_rt_last_trap_code())
    };
    let [tag, menu, action, terminal] = result.to_le_bytes();
    if trap != 0 || !(1..=8).contains(&tag) || action > 4 || terminal > 6 {
        return None;
    }
    Some(Navigation {
        page: tag - 1,
        menu,
        action,
        terminal,
    })
}

/// Input text stays in Home. The Blood view chooses which fields appear, in
/// what order, and how to style them. Each host measures the actual system font.
pub struct Reader<'a> {
    pub selection: Option<[&'a str; 4]>,
    pub passages: &'a [(&'a str, &'a str, bool)],
    pub connected: bool,
    pub empty: bool,
    pub filtered: bool,
    pub usage: &'a str,
    pub missions: &'a [(&'a str, &'a str)],
    pub needs: &'a [(&'a str, &'a str)],
}

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
pub struct Paragraph {
    pub text: String,
    pub role: u8,
    pub gap: u8,
    /// Non-overlapping UTF-8 ranges [start, end, style]. Hosts always display
    /// the original text. The only actions are the Screen's separate links.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<[u32; 3]>,
}

impl Paragraph {
    pub fn plain(role: u8, text: String, gap: u8) -> Self {
        Self {
            role,
            text,
            gap,
            runs: Vec::new(),
        }
    }

    /// Decoration is optional. A failed parse must not hide the answer or
    /// change the reader's controls.
    pub fn typeset(text: &str) -> Vec<[u32; 3]> {
        if text.len() > 65536
            || !text
                .bytes()
                .any(|b| matches!(b, b'#' | b'~' | b'`' | b'*' | b'|' | b'\n' | b'\r'))
        {
            return Vec::new();
        }
        let mut plan = [0u64; 256];
        // SAFETY: source and output are disjoint and valid for this call.
        // Validate every returned range before handing any to a renderer.
        let (count, trap) = unsafe {
            let n = vapor_typeset_v1(text.as_ptr(), text.len(), plan.as_mut_ptr(), plan.len());
            (n, vaporpolicy_rt_last_trap_code())
        };
        if trap != 0 || count > plan.len() as u64 {
            return Vec::new();
        }
        let mut runs = Vec::with_capacity(count as usize);
        let mut last = 0;
        for &word in &plan[..count as usize] {
            let start = (word & 0xff_ffff) as u32;
            let end = ((word >> 24) & 0xff_ffff) as u32;
            let role = (word >> 48) as u32;
            if start < last
                || start >= end
                || !(1..=5).contains(&role)
                || text.get(start as usize..end as usize).is_none()
            {
                return Vec::new();
            }
            runs.push([start, end, role]);
            last = end;
        }
        runs
    }
}

/// [screen.tap] The source index of a displayed passage or heading. The text itself
/// is untrusted and several items can have the same title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReaderItem {
    Heading(usize),
    Passage(usize),
    Mission(usize),
    Request(usize),
}

impl Reader<'_> {
    fn field(&self, source: u8, at: usize) -> Option<&str> {
        Some(match source {
            1..=4 => self.selection?[(source - 1) as usize],
            5 => self.passages.get(at)?.0,
            6 => self.passages.get(at)?.1,
            7 => "Overview",
            8 => "Offline. This is the last saved view.",
            9 => "No matching sessions. Try a shorter search or choose All.",
            10 => "No sessions yet. Write a prompt below to get started.",
            11 => "Usage",
            12 => self.usage,
            13 => "Missions",
            14 => self.missions.get(at)?.0,
            15 => self.missions.get(at)?.1,
            16 => "Needs you",
            17 => self.needs.get(at)?.0,
            18 => self.needs.get(at)?.1,
            19 => "Select a session to read its latest messages.",
            _ => return None,
        })
    }

    pub fn paragraphs(&self) -> Option<Vec<Paragraph>> {
        self.paragraphs_with_items(|_, _| {})
    }

    pub fn paragraphs_with_items(
        &self,
        mut item: impl FnMut(usize, ReaderItem),
    ) -> Option<Vec<Paragraph>> {
        let flags = u8::from(self.selection.is_some())
            | (u8::from(self.connected) << 1)
            | (u8::from(self.empty) << 2)
            | (u8::from(self.filtered) << 3)
            | (u8::from(!self.usage.is_empty()) << 4);
        let asks = u32::try_from(self.needs.len()).ok()?;
        let missions = u32::try_from(self.missions.len()).ok()?;
        let code: Vec<u8> = self.passages.iter().map(|item| u8::from(item.2)).collect();
        let mut plan = vec![0; 10 + 2 * (self.needs.len() + self.missions.len() + code.len())];
        // SAFETY: Distinct, initialized slices are borrowed only for this call.
        // A result names indices into the original slices, never raw pointers.
        let (count, trap) = unsafe {
            let n = vapor_reader_v1(
                flags,
                asks,
                missions,
                code.as_ptr(),
                code.len(),
                plan.as_mut_ptr(),
                plan.len(),
            );
            (n, vaporpolicy_rt_last_trap_code())
        };
        if trap != 0 || count == 0 {
            return None;
        }
        let mut paragraphs = Vec::new();
        for &word in plan.get(..usize::try_from(count).ok()?)? {
            let role = (word >> 8) as u8;
            let gap = (word >> 16) as u8;
            if role > 4 || gap > 32 {
                return None;
            }
            let at = usize::try_from(word >> 24).ok()?;
            let text = self.field(word as u8, at)?;
            if !text.is_empty() {
                match word as u8 {
                    5 => item(paragraphs.len(), ReaderItem::Heading(at)),
                    6 => item(paragraphs.len(), ReaderItem::Passage(at)),
                    14 => item(paragraphs.len(), ReaderItem::Mission(at)),
                    17 => item(paragraphs.len(), ReaderItem::Request(at)),
                    _ => {}
                }
                paragraphs.push(Paragraph::plain(role, text.to_owned(), gap));
            }
        }
        Some(paragraphs)
    }
}

/// Heading, body, row, secondary, code, padding, sidebar, row height,
/// and the minimum and maximum composer heights in logical points.
pub fn style(width: u32, zoom: u16, compact: bool) -> Option<[u16; 10]> {
    let mut sizes = [0; 10];
    // SAFETY: the entire array is initialized and the export borrows it exclusively.
    let (result, trap) = unsafe {
        let result = vapor_style_v1(width, zoom, compact.into(), sizes.as_mut_ptr(), sizes.len());
        (result, vaporpolicy_rt_last_trap_code())
    };
    (result == 1 && trap == 0 && sizes[8] > sizes[1] && sizes[8] < sizes[9]).then_some(sizes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{capacity, presentation};

    // [screen.select]
    #[test]
    fn reading_marks_keep_source_bytes_and_have_a_bounded_plain_fallback() {
        let text = "🍎\r\n# Read\r\n\r\n**Run** `cargo`\n\n~~~\n# Ignore\n~~~";
        let runs = Paragraph::typeset(text);
        let parts: Vec<_> = runs
            .iter()
            .map(|&[a, b, style]| (&text[a as usize..b as usize], style))
            .collect();
        assert_eq!(
            parts,
            [
                ("# Read", 1),
                ("**Run**", 5),
                ("`cargo`", 4),
                ("~~~\n# Ignore\n~~~", 3)
            ]
        );
        assert!(Paragraph::typeset(&"# ".repeat(32769)).is_empty());
        assert!(Paragraph::typeset(&"`x` ".repeat(257)).is_empty());
        assert!(Paragraph::typeset("A [link](action:1) and <b>plain text</b>").is_empty());
    }

    // [screen.widths]
    #[test]
    fn the_reader_keeps_its_context_when_the_sidebar_moves() {
        let yes = [true, false, false, false, false, false, true];
        let wide = layout(yes).unwrap();
        assert_eq!(wide.sessions, wide.reading);
        assert!(wide.sessions.balances && wide.sessions.list && wide.sessions.reader);
        assert!(!wide.collapsed.list && wide.collapsed.balances && wide.collapsed.back);
        for caps in 0..128 {
            let bits = std::array::from_fn(|i| caps & (1 << i) != 0);
            let layout = layout(bits).unwrap();
            for mode in [&layout.sessions, &layout.reading, &layout.collapsed] {
                assert!(mode.reader || mode.list);
                assert_eq!(mode.editor, !bits[1]);
                assert_eq!(mode.workers, mode.picker && bits[4]);
                if bits[1] || bits[2] {
                    assert!(mode.reader && !mode.list && !mode.back && !mode.picker && !mode.reply);
                }
            }
        }
        assert!(Panes::decode(0, false).is_none());
        assert!(Panes::decode(26, true).is_none());
    }

    #[test]
    fn document_and_type_scale_agree_with_the_host() {
        let text = "a👩🏽‍💻e\u{301}b";
        assert_eq!(
            replace(text, 16, 1, "é\n", 8).as_deref(),
            Some("aé\ne\u{301}b")
        );
        assert_eq!(replace(text, 16, 1, "é\n", 7), None);
        assert_eq!(replace(text, 16, 17, "x", 32), None);
        assert_eq!(replace(text, 1, usize::MAX, "", 32), None);
        assert_eq!(replace("a", 1, 0, "", 32).as_deref(), Some(""));
        assert_eq!(replace("", 0, 0, "x", 32).as_deref(), Some("x"));
        assert_eq!(
            style(1164, 100, false),
            Some([21, 15, 14, 12, 13, 9, 376, 42, 58, 168])
        );
        assert_eq!(
            style(480, 200, true),
            Some([42, 30, 28, 24, 26, 4, 0, 60, 88, 336])
        );
        assert_eq!(style(480, 201, true), None);
    }

    const VALUES: [u64; 16] = [
        0,
        1,
        2,
        398,
        399,
        400,
        401,
        799,
        800,
        801,
        1 << 32,
        1 << 63,
        u64::MAX - 400,
        u64::MAX - 399,
        u64::MAX - 1,
        u64::MAX,
    ];

    #[test]
    fn invalid_tags_refuse_without_raising_a_trap() {
        for flags in 8..=255 {
            // SAFETY: the boundary explicitly accepts and refuses every reserved tag.
            assert_eq!(unsafe { vapor_observe_v1(flags, 0, 0, 0, 0) }, 0);
            // SAFETY: read this thread's trap immediately after the call.
            assert_eq!(unsafe { vaporpolicy_rt_last_trap_code() }, 0);
        }
    }

    #[test]
    fn screen_guard_matches_the_reference_at_and_around_the_boundary() {
        for first in VALUES {
            for at in VALUES
                .into_iter()
                .chain([399, 400, 401].map(|n| first.saturating_add(n)))
            {
                let expected = at.saturating_sub(first) >= presentation::HOLD_MS;
                assert_eq!(held(first, at), Some(expected), "shown={first} tap={at}");
                assert_eq!(presentation::held(first, at), expected);
            }
        }
    }

    #[test]
    fn shepherd_disk_matches_the_reference_across_missing_samples_and_overflow_edges() {
        let samples = || std::iter::once(None).chain(VALUES.map(Some));
        for low in [false, true] {
            for reserve in VALUES {
                for recover in VALUES {
                    for previous in samples() {
                        for current in samples() {
                            let expected =
                                capacity::observe_rust(low, reserve, recover, previous, current);
                            assert_eq!(
                                observe(low, reserve, recover, previous, current),
                                Some(expected),
                                "low={low} reserve={reserve} recover={recover} previous={previous:?} current={current:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}
