// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

fn main() -> std::process::ExitCode {
    vapor_providers::mission_receipts::timing::wrapper_entered();
    vapor::run_from_env()
}
