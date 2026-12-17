// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A single direct client. Never follow a client's workers or tools.

use std::{path::PathBuf, time::Instant};

pub(super) type OpenWriters = Vec<(PathBuf, (u64, u64))>;
type Observation = (String, (u32, String), OpenWriters);

#[cfg(target_os = "macos")]
use super::macos_writers::{only_child, open_writers};

#[cfg(target_os = "linux")]
fn only_child(root: u32) -> Option<u32> {
    use std::io::Read;
    let mut child = None;
    for (index, task) in std::fs::read_dir(format!("/proc/{root}/task"))
        .ok()?
        .enumerate()
    {
        if index >= 128 {
            return None;
        }
        let mut list = String::new();
        std::fs::File::open(task.ok()?.path().join("children"))
            .ok()?
            .take(32)
            .read_to_string(&mut list)
            .ok()?;
        if list.len() == 32 {
            return None;
        }
        for pid in list.split_ascii_whitespace() {
            if child.replace(pid.parse().ok()?).is_some() {
                return None;
            }
        }
    }
    child
}

#[cfg(target_os = "linux")]
fn open_writers(child: u32, deadline: Instant) -> Option<OpenWriters> {
    use std::{io::Read, os::unix::fs::MetadataExt};
    let base = PathBuf::from(format!("/proc/{child}"));
    let mut out = Vec::new();
    for (index, file) in std::fs::read_dir(base.join("fd")).ok()?.enumerate() {
        if index >= 1024 || Instant::now() >= deadline {
            return None;
        }
        let file = file.ok()?;
        let path = std::fs::read_link(file.path()).ok()?;
        if !path.is_absolute() || path.extension().is_none_or(|s| s != "jsonl") {
            continue;
        }
        let mut info = String::new();
        std::fs::File::open(base.join("fdinfo").join(file.file_name()))
            .ok()?
            .take(512)
            .read_to_string(&mut info)
            .ok()?;
        let flags = info.lines().find_map(|s| s.strip_prefix("flags:"))?;
        if u64::from_str_radix(flags.trim(), 8).ok()? & 3 == 0 {
            continue;
        }
        let meta = std::fs::metadata(file.path()).ok()?;
        if !meta.is_file() || meta.nlink() != 1 || std::fs::read_link(file.path()).ok()? != path {
            return None;
        }
        out.push((path, (meta.dev(), meta.ino())));
    }
    Some(out)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn owned_child_writers(root: u32, deadline: Instant) -> Option<Observation> {
    let identity = || {
        let parent = crate::peer::birth(root, true)?;
        let pid = only_child(root)?;
        if crate::peer::parent_pid(pid)? != root {
            return None;
        }
        Some((parent, (pid, crate::peer::birth(pid, true)?)))
    };
    let before = identity()?;
    let files = open_writers(before.1.0, deadline)?;
    if identity()? != before || Instant::now() >= deadline {
        return None;
    }
    Some((before.0, before.1, files))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn owned_child_writers(_: u32, _: Instant) -> Option<Observation> {
    None
}
