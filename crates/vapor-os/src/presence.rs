// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT
//
// The macOS readings and the video filter are adapted from vaportown/presence
// (commit c04010476b9828655ef2486a81a72693bec801ea), Sources/PresenceSystem and
// Sources/PresenceCore/VideoFilter.swift, under this notice:
//
// MIT License
//
// Copyright (c) 2026 Hraness
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.

//! What the host can read about the person at its console: the session lock, input
//! idle time, displays, and whether a microphone, camera, screen share, or video
//! player is in use.
//!
//! No reading asks for a privacy permission. Every field is `None` when its reading
//! failed or this platform has none, never a guess. Process names stay inside this
//! module: the video filter uses them to set aside keep-awake utilities and agents,
//! and the result is a yes or no.

use std::time::Duration;

/// `true` where [`fast`] and [`devices`] can answer. Elsewhere every reading is `None`.
pub const SUPPORTED: bool = cfg!(target_os = "macos");

/// The readings that cost microseconds: read them often.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FastFacts {
    /// `Some(false)` when there is no GUI session to read, such as over ssh or before
    /// anyone logs in at the console.
    pub gui: Option<bool>,
    pub locked: Option<bool>,
    /// `Some(false)` when another login has the console through fast user switching.
    pub on_console: Option<bool>,
    /// Since the last key press, modifier keys included.
    pub key_idle: Option<Duration>,
    /// Since any keyboard, mouse, or trackpad input.
    pub input_idle: Option<Duration>,
    pub displays_online: Option<u32>,
    pub displays_awake: Option<u32>,
}

/// The readings that ask system services, which can be slow or stall: read them on
/// their own thread.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeviceFacts {
    /// A process other than the excluded ones records from a microphone.
    pub microphone: Option<bool>,
    pub camera: Option<bool>,
    /// macOS Screen Sharing or Remote Management serves this host.
    pub screen_sharing: Option<bool>,
    /// A process other than a keep-awake utility or an agent holds the display on, the
    /// way a video player does.
    pub video: Option<bool>,
}

/// Reads the session, input idle time, and displays.
pub fn fast() -> FastFacts {
    platform::fast()
}

/// Reads the microphone, camera, screen sharing, and video. `own` is this process:
/// its own recording and the helpers it is responsible for do not count.
pub fn devices(own: u32) -> DeviceFacts {
    platform::devices(own)
}

/// A display-on power assertion as the system lists it, before filtering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Assertion {
    pub pid: i32,
    /// The process a helper, such as a WebKit media process, holds it for.
    pub on_behalf_of: Option<i32>,
    pub process: Option<String>,
    /// The holder's own label for it, as `pmset -g assertions` shows after `named:`.
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessInfo {
    pub name: String,
    pub ppid: i32,
    /// The process macOS holds responsible for this one. A WebKit helper started over
    /// XPC is a child of launchd, but the app whose web view started it is responsible.
    pub responsible: Option<i32>,
}

/// Utilities that keep the display awake on purpose; never a sign of video. Vapor's
/// Mac app holds the display on while it keeps the Mac unlocked for agents.
const KEEP_AWAKE: &[&str] = &[
    "Amphetamine",
    "Amphetamine Enhancer",
    "caffeinate",
    "KeepingYouAwake",
    "Lungo",
    "powerd",
    "Theine",
    "Vapor",
];

/// Vapor's own keep-awake assertions, by the label they carry, whichever process holds
/// them: the Mac app's "Vapor Keep unlocked" and "Vapor Keep awake", and the
/// "Keep awake while Vapor is open" reason in `keep_awake`.
fn vapor_keep_awake(label: &str) -> bool {
    label.starts_with("Vapor Keep ") || label.contains("while Vapor is open")
}

/// Assertions from these processes, or their descendants, come from agents and builds.
const AGENTS: &[&str] = &[
    "claude",
    "codex",
    "agy",
    "cursor-agent",
    "xcodebuild",
    "vapor",
    "vapord",
];

/// Whether any assertion looks like video playback: not from `own` or a helper it is
/// responsible for, not a keep-awake utility, and not from an agent or its children.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn video(
    assertions: &[Assertion],
    own: i32,
    mut info: impl FnMut(i32) -> Option<ProcessInfo>,
) -> bool {
    let mut memo = std::collections::HashMap::new();
    let mut lookup =
        |pid: i32| -> Option<ProcessInfo> { memo.entry(pid).or_insert_with(|| info(pid)).clone() };
    for raw in assertions {
        if raw.pid == own
            || raw.on_behalf_of == Some(own)
            || raw.name.as_deref().is_some_and(vapor_keep_awake)
        {
            continue;
        }
        let owner = lookup(raw.pid);
        if owner
            .as_ref()
            .and_then(|o| o.responsible)
            .is_some_and(|r| r != raw.pid && r == own)
        {
            continue;
        }
        let name = owner.as_ref().map(|o| o.name.as_str());
        if name.is_some_and(|n| KEEP_AWAKE.contains(&n))
            || raw
                .process
                .as_deref()
                .is_some_and(|n| KEEP_AWAKE.contains(&n))
        {
            continue;
        }
        let mut current = raw.pid;
        let mut from_agent = false;
        for _ in 0..64 {
            if current <= 1 {
                break;
            }
            let Some(record) = lookup(current) else { break };
            if AGENTS.contains(&record.name.as_str()) {
                from_agent = true;
                break;
            }
            current = record.ppid;
        }
        if !from_agent {
            return true;
        }
    }
    false
}

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::{DeviceFacts, FastFacts};
    pub(super) fn fast() -> FastFacts {
        FastFacts::default()
    }
    pub(super) fn devices(_own: u32) -> DeviceFacts {
        DeviceFacts::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(name: &str, ppid: i32, responsible: Option<i32>) -> Option<ProcessInfo> {
        Some(ProcessInfo {
            name: name.into(),
            ppid,
            responsible,
        })
    }

    fn table(pid: i32) -> Option<ProcessInfo> {
        match pid {
            10 => proc("IINA", 1, Some(10)),
            20 => proc("caffeinate", 21, None),
            21 => proc("zsh", 1, None),
            30 => proc("node", 31, None),
            31 => proc("claude", 32, None),
            32 => proc("zsh", 1, None),
            40 => proc("com.apple.WebKit.GPU", 1, Some(99)),
            _ => None,
        }
    }

    fn at(pid: i32) -> Assertion {
        Assertion {
            pid,
            on_behalf_of: None,
            process: None,
            name: None,
        }
    }

    #[test]
    fn a_player_counts_as_video() {
        assert!(video(&[at(10)], 99, table));
    }

    #[test]
    fn keep_awake_utilities_agents_and_this_process_do_not_count() {
        assert!(!video(&[], 99, table));
        assert!(!video(&[at(20)], 99, table), "caffeinate");
        assert!(!video(&[at(30)], 99, table), "a child of an agent");
        assert!(!video(&[at(99)], 99, table), "this process");
        assert!(!video(&[at(40)], 99, table), "a helper this process owns");
        let behalf = Assertion {
            on_behalf_of: Some(99),
            ..at(50)
        };
        assert!(
            !video(&[behalf], 99, table),
            "held on this process's behalf"
        );
        let named = Assertion {
            process: Some("Amphetamine".into()),
            ..at(60)
        };
        assert!(!video(&[named], 99, table), "named by the assertion alone");
    }

    /// The display assertions `pmset -g assertions` listed on a Mac running the Vapor
    /// app with no video playing, plus a browser playing video in the last case.
    #[test]
    fn vapors_own_keep_awake_is_never_video() {
        let held = |pid: i32, process: &str, name: &str| Assertion {
            pid,
            on_behalf_of: None,
            process: Some(process.into()),
            name: Some(name.into()),
        };
        let idle_mac = [
            held(83101, "Vapor", "Vapor Keep unlocked"),
            held(73117, "caffeinate", "caffeinate command-line tool"),
            // The same label under another process name, such as a renamed build.
            held(83102, "Vapor Preview", "Vapor Keep unlocked"),
            held(83103, "vapor-helper", "Keep awake while Vapor is open"),
        ];
        let unknown = |_: i32| None;
        assert!(!video(&idle_mac, 99, unknown));
        let mut playing = idle_mac.to_vec();
        playing.push(held(82105, "Google Chrome", "Video Wake Lock"));
        assert!(video(&playing, 99, unknown));
    }

    #[test]
    fn a_vanished_owner_still_counts() {
        // The owner exited between the two reads: the assertion stands on its own.
        assert!(video(&[at(77)], 99, table));
    }

    #[test]
    fn a_parent_loop_ends() {
        let looped = |pid: i32| proc("loop", pid, None);
        assert!(video(&[at(5)], 99, looped));
    }

    #[test]
    fn unsupported_platforms_answer_nothing() {
        if !SUPPORTED {
            assert_eq!(fast(), FastFacts::default());
            assert_eq!(devices(1), DeviceFacts::default());
        }
    }
}
