// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

fn main() -> std::process::ExitCode {
    vapor_providers::mission_receipts::timing::start();
    vapord::run_from_env()
}
