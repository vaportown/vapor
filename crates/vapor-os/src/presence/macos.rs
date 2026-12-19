// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::ffi::{CStr, c_char};
use std::time::Duration;

use super::{Assertion, DeviceFacts, FastFacts, ProcessInfo};

#[repr(C)]
struct RawAssertion {
    pid: i32,
    on_behalf_of: i32,
    process: [c_char; 64],
    name: [c_char; 128],
}

unsafe extern "C" {
    fn vapor_presence_session(locked: *mut i32, on_console: *mut i32) -> i32;
    fn vapor_presence_idle(key: *mut f64, input: *mut f64) -> bool;
    fn vapor_presence_displays(online: *mut u32, awake: *mut u32) -> bool;
    fn vapor_presence_process_running(name: *const c_char) -> i32;
    fn vapor_presence_process(
        pid: i32,
        name: *mut c_char,
        ppid: *mut i32,
        responsible: *mut i32,
    ) -> bool;
    fn vapor_presence_display_assertions(out: *mut RawAssertion, cap: usize) -> isize;
    fn vapor_presence_microphone(own: i32) -> i32;
    fn vapor_presence_camera() -> i32;
}

fn flag(value: i32) -> Option<bool> {
    match value {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

fn seconds(value: f64) -> Option<Duration> {
    (value.is_finite() && (0.0..1e9).contains(&value)).then(|| Duration::from_secs_f64(value))
}

fn text(raw: &[c_char]) -> Option<String> {
    if !raw.contains(&0) {
        return None;
    }
    // SAFETY: the slice holds a NUL, checked above, so the string ends inside it.
    let s = unsafe { CStr::from_ptr(raw.as_ptr()) };
    Some(s.to_string_lossy().into_owned()).filter(|s| !s.is_empty())
}

pub(super) fn fast() -> FastFacts {
    let (mut locked, mut console) = (-1, -1);
    // SAFETY: each out-pointer refers to a separate writable slot of the declared type.
    let session = unsafe { vapor_presence_session(&mut locked, &mut console) };
    if session == 0 {
        return FastFacts {
            gui: Some(false),
            ..FastFacts::default()
        };
    }
    let (mut key, mut input) = (-1.0, -1.0);
    let (mut online, mut awake) = (0, 0);
    // SAFETY: as above.
    let (idle, displays) = unsafe {
        (
            vapor_presence_idle(&mut key, &mut input),
            vapor_presence_displays(&mut online, &mut awake),
        )
    };
    FastFacts {
        gui: Some(true),
        locked: flag(locked),
        on_console: flag(console),
        key_idle: idle.then(|| seconds(key)).flatten(),
        input_idle: idle.then(|| seconds(input)).flatten(),
        displays_online: displays.then_some(online),
        displays_awake: displays.then_some(awake),
    }
}

fn process_info(pid: i32) -> Option<ProcessInfo> {
    let mut name = [0 as c_char; 64];
    let (mut ppid, mut responsible) = (0, -1);
    // SAFETY: `name` has the 64 bytes the adapter writes at most, NUL included.
    unsafe { vapor_presence_process(pid, name.as_mut_ptr(), &mut ppid, &mut responsible) }.then(
        || ProcessInfo {
            name: text(&name).unwrap_or_default(),
            ppid,
            responsible: (responsible > 0).then_some(responsible),
        },
    )
}

fn video(own: i32) -> Option<bool> {
    const CAP: usize = 256;
    let mut raw: Vec<RawAssertion> = (0..CAP)
        .map(|_| RawAssertion {
            pid: 0,
            on_behalf_of: -1,
            process: [0; 64],
            name: [0; 128],
        })
        .collect();
    // SAFETY: `raw` holds `CAP` slots; the adapter writes at most that many.
    let count = unsafe { vapor_presence_display_assertions(raw.as_mut_ptr(), CAP) };
    let count = usize::try_from(count).ok()?;
    if count > CAP {
        // More than fit: assume one of the unread ones is a player.
        return Some(true);
    }
    let assertions: Vec<Assertion> = raw[..count]
        .iter()
        .map(|a| Assertion {
            pid: a.pid,
            on_behalf_of: (a.on_behalf_of > 0).then_some(a.on_behalf_of),
            process: text(&a.process),
            name: text(&a.name),
        })
        .collect();
    Some(super::video(&assertions, own, process_info))
}

pub(super) fn devices(own: u32) -> DeviceFacts {
    let own = i32::try_from(own).unwrap_or(-1);
    // SAFETY: the adapters take plain values and a NUL-terminated name.
    unsafe {
        DeviceFacts {
            microphone: flag(vapor_presence_microphone(own)),
            camera: flag(vapor_presence_camera()),
            screen_sharing: flag(vapor_presence_process_running(c"screensharingd".as_ptr())),
            video: video(own),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings_answer_without_a_panic() {
        // CI runs outside a GUI session; a person's Mac runs inside one. Either is fine,
        // and a reading is a value or None.
        let facts = fast();
        if facts.gui == Some(false) {
            assert_eq!(facts.key_idle, None);
        }
        let _ = devices(std::process::id());
        assert!(process_info(std::process::id() as i32).is_some());
        assert_eq!(process_info(-1), None);
    }

    #[test]
    fn text_needs_a_terminator() {
        assert_eq!(text(&[b'a' as c_char, b'b' as c_char]), None);
        assert_eq!(text(&[b'a' as c_char, 0]), Some("a".into()));
        assert_eq!(text(&[0, b'a' as c_char]), None);
    }
}
