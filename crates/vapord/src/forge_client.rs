// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the pull request shepherd needs around the `gh` command.

use std::path::PathBuf;
use vapor_proto::{ForgeKind, TrackedPrKind};

/// A pull or merge request found by forge discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPr {
    pub forge: ForgeKind,
    pub forge_host: String,
    pub repo: String,
    pub pr: u64,
    pub url: String,
    pub is_draft: bool,
    pub kind: TrackedPrKind,
}

/// Finds an executable on `PATH` or standard Homebrew directories.
pub(crate) fn find_cli(name: &str) -> Option<PathBuf> {
    let on_path = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default();
    on_path
        .into_iter()
        .chain(["/opt/homebrew/bin".into(), "/usr/local/bin".into()])
        .map(|dir| dir.join(name))
        .find(|path| crate::rex_client::is_executable_file(path))
}

/// Parses an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SS[.fff]Z`) into Unix seconds.
pub(crate) fn parse_rfc3339_secs(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    if raw.len() < 20 {
        return None;
    }
    let bytes = raw.as_bytes();
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year: i64 = raw.get(0..4)?.parse().ok()?;
    let month: u32 = raw.get(5..7)?.parse().ok()?;
    let day: u32 = raw.get(8..10)?.parse().ok()?;
    let hour: u32 = raw.get(11..13)?.parse().ok()?;
    let min: u32 = raw.get(14..16)?.parse().ok()?;
    let sec: u32 = raw.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    // Howard Hinnant civil-from-days inverse algorithm.
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    if days < 0 {
        return None;
    }
    let base_secs = (days as u64)
        .checked_mul(86_400)?
        .checked_add(u64::from(hour) * 3600 + u64::from(min) * 60 + u64::from(sec))?;
    // Parse optional fractional seconds and timezone offset (`Z`, `+HH:MM`, `-HH:MM`).
    let mut rest = raw.get(19..).unwrap_or("");
    if let Some(after_dot) = rest.strip_prefix('.') {
        let frac_len = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        rest = &after_dot[frac_len..];
    }
    let rest = rest.trim();
    if rest.is_empty() || rest.eq_ignore_ascii_case("z") {
        return Some(base_secs);
    }
    if let Some(sign) = rest.as_bytes().first().copied()
        && matches!(sign, b'+' | b'-')
    {
        let tz = &rest[1..];
        let (tz_h, tz_m) = if let Some((h, m)) = tz.split_once(':') {
            (h.parse::<u64>().ok()?, m.parse::<u64>().ok()?)
        } else if tz.len() == 4 {
            (tz[..2].parse::<u64>().ok()?, tz[2..4].parse::<u64>().ok()?)
        } else {
            return Some(base_secs);
        };
        if tz_h > 23 || tz_m > 59 {
            return None;
        }
        let offset_secs = tz_h * 3600 + tz_m * 60;
        return if sign == b'+' {
            base_secs.checked_sub(offset_secs)
        } else {
            base_secs.checked_add(offset_secs)
        };
    }
    Some(base_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_offsets_convert_to_utc() {
        let utc = parse_rfc3339_secs("2026-12-11T05:00:00Z").unwrap();
        for same in ["2026-12-11T07:00:00+02:00", "2026-12-11T00:00:00-05:00"] {
            assert_eq!(parse_rfc3339_secs(same), Some(utc));
        }
    }
}
