// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Names shared by mission setup and the observers that read them.
/// Whether `repo` is an `owner/name` the forge accepts: the owner is up to 39
/// ASCII letters, digits, and `-`, the name up to 100 of those with `.` and `_`,
/// neither starts with `-`, and the name is not `.` or `..`. Nothing that passes
/// reads as a flag or a path that leaves its folder.
#[must_use]
pub fn valid_repo(repo: &str) -> bool {
    let Some((owner, name)) = repo.split_once('/') else {
        return false;
    };
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
    !owner.is_empty()
        && owner.len() <= 39
        && !owner.starts_with('-')
        && owner.bytes().all(plain)
        && !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('-')
        && !matches!(name, "." | "..")
        && name.bytes().all(|b| plain(b) || b == b'.' || b == b'_')
}

pub fn event_type(value: &str) -> bool {
    let segments: Vec<&str> = value.split('.').collect();
    value.len() <= 128
        && (2..=8).contains(&segments.len())
        && segments.iter().all(|segment| {
            !segment.is_empty()
                && segment.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')
                })
        })
}

pub fn subject(kind: &str, id: &str) -> bool {
    let kind_ok = !kind.is_empty()
        && kind.len() <= 32
        && kind
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    let id_ok = !id.is_empty()
        && id.len() <= 256
        && !id.chars().any(|c| c.is_whitespace() || c.is_control());
    kind_ok && id_ok
}
