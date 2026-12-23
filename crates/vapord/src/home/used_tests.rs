// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;

#[test]
fn a_day_begins_at_midnight_where_the_person_is() {
    // 2026-12-20 02:00 UTC is still the evening of the 19th in Halifax.
    let two = 1_797_732_000;
    assert_eq!(day(two, 0), 20_807);
    assert_eq!(day(two, -4 * 3_600), 20_806);
}
