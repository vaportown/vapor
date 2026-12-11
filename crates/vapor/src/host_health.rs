// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

pub(crate) fn run() -> Result<i32, String> {
    let sample = vapor_os::host_health::sample().ok_or("Local host health is unavailable")?;
    let json =
        serde_json::to_string_pretty(&sample).map_err(|_| "Cannot encode local host health")?;
    println!("{json}");
    Ok(0)
}
