// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! UTC timestamps without a date library.

use std::time::{SystemTime, UNIX_EPOCH};

/// Seconds since the Unix epoch, or 0 when the clock is before it.
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `secs` as an RFC 3339 UTC timestamp, `2026-12-09T10:11:12Z`.
pub fn rfc3339(secs: u64) -> String {
    let (year, month, day) = civil_from_days(secs / 86_400);
    let rem = secs % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem / 60) % 60,
        rem % 60
    )
}

/// The UTC day of `secs`, `2026-12-09`.
pub fn utc_day(secs: u64) -> String {
    let (year, month, day) = civil_from_days(secs / 86_400);
    format!("{year:04}-{month:02}-{day:02}")
}

fn civil_from_days(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    (year, month, day)
}

/// Zero-dependency RFC 3339 timestamp parser (`YYYY-MM-DDTHH:MM:SS[.fff](Z|+HH:MM|-HH:MM)`).
pub fn parse_rfc3339_to_unix_secs(input: &str) -> Option<u64> {
    Some(rfc3339_parts(input)?.0)
}

/// Keep the millisecond part of client timestamps when comparing events
/// with a local start time. Truncate higher precision without rounding up.
pub fn parse_rfc3339_to_unix_ms(input: &str) -> Option<u64> {
    let (secs, ms) = rfc3339_parts(input)?;
    secs.checked_mul(1_000)?.checked_add(ms)
}

fn rfc3339_parts(input: &str) -> Option<(u64, u64)> {
    let bytes = input.as_bytes();
    if bytes.len() < 20 || !bytes.is_ascii() {
        return None;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || (bytes[10] != b'T' && bytes[10] != b't' && bytes[10] != b' ')
    {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }

    // Integer parsing also accepts a leading sign. Each calendar and time
    // component has a fixed number of decimal digits.
    for range in [0..4, 5..7, 8..10, 11..13, 14..16, 17..19] {
        if !bytes[range].iter().all(u8::is_ascii_digit) {
            return None;
        }
    }
    let year: i64 = input[0..4].parse().ok()?;
    let month: u32 = input[5..7].parse().ok()?;
    let day: u32 = input[8..10].parse().ok()?;
    let hour: u32 = input[11..13].parse().ok()?;
    let minute: u32 = input[14..16].parse().ok()?;
    let second: u32 = input[17..19].parse().ok()?;

    let leap_year = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap_year => 29,
        2 => 28,
        _ => return None,
    };
    if !(1..=days_in_month).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }

    let mut ms = 0;
    let mut idx = 19;
    if idx < bytes.len() && bytes[idx] == b'.' {
        idx += 1;
        let start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx == start {
            return None;
        }
        for (digit, scale) in bytes[start..idx].iter().zip([100, 10, 1]) {
            ms += u64::from(*digit - b'0') * scale;
        }
    }

    let tz = &input[idx..];
    let offset_secs: i64 = if tz.eq_ignore_ascii_case("Z") {
        0
    } else if tz.len() == 6
        && (tz.starts_with('+') || tz.starts_with('-'))
        && tz.as_bytes()[3] == b':'
        && tz.as_bytes()[1..3]
            .iter()
            .chain(&tz.as_bytes()[4..6])
            .all(u8::is_ascii_digit)
    {
        let sign = if tz.starts_with('+') { 1i64 } else { -1i64 };
        let tz_h: i64 = tz[1..3].parse().ok()?;
        let tz_m: i64 = tz[4..6].parse().ok()?;
        if tz_h > 23 || tz_m > 59 {
            return None;
        }
        sign * (tz_h * 3600 + tz_m * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month as i64, day as i64);
    let secs = days
        .checked_mul(86_400)?
        .checked_add((hour as i64) * 3600 + (minute as i64) * 60 + (second as i64))?
        .checked_sub(offset_secs)?;

    Some((u64::try_from(secs).ok()?, ms))
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400; // [0, 399]
    let m_adj = month + if month > 2 { -3 } else { 9 }; // [0, 11]
    let doy = (153 * m_adj + 2) / 5 + day - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_round_trip_includes_leap_days_and_the_last_four_digit_year() {
        for at in [
            0,
            1,
            86_399,
            86_400,
            951_782_400,
            4_107_542_400,
            253_402_300_799,
        ] {
            assert_eq!(parse_rfc3339_to_unix_secs(&rfc3339(at)), Some(at));
        }
        assert_eq!(
            parse_rfc3339_to_unix_secs("2000-02-29T03:30:00.9+03:30"),
            Some(951_782_400)
        );
        assert_eq!(parse_rfc3339_to_unix_secs("2100-02-29T00:00:00Z"), None);
    }

    #[test]
    fn fractional_seconds_are_truncated_only_after_milliseconds() {
        for (suffix, ms) in [
            ("", 0),
            (".8", 800),
            (".02", 20),
            (".123", 123),
            (".004999", 4),
        ] {
            assert_eq!(
                parse_rfc3339_to_unix_ms(&format!("1970-01-01T03:30:01{suffix}+03:30")),
                Some(1000 + ms)
            );
        }
        assert_eq!(parse_rfc3339_to_unix_ms("1970-01-01T00:00:01.Z"), None);
    }

    #[test]
    fn formats_known_instants() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_765_281_072), "2025-12-09T11:51:12Z");
        assert_eq!(utc_day(951_782_400), "2000-02-29");
    }
}
