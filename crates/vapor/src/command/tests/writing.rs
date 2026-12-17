// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;

#[test]
fn routed_dispatch_never_infers_person_authorship() {
    let args = ["dispatch", "--host", "studio", "--prompt-stdin", "--json"];
    assert!(matches!(
        parse_args(vec_s(&args)),
        Ok(Command::RoutedDispatch {
            person_prompt: false,
            ..
        })
    ));
    let mut args = args.to_vec();
    args.push("--person-prompt");
    assert!(matches!(
        parse_args(vec_s(&args)),
        Ok(Command::RoutedDispatch {
            person_prompt: true,
            ..
        })
    ));
    args.extend([
        "--request-id",
        "0123456789abcdef0123456789abcdef",
        "--check-receipt",
    ]);
    assert!(parse_args(vec_s(&args)).is_err());
    assert!(parse_args(vec_s(&["dispatch", "--person-prompt", "--prompt-stdin"])).is_err());
    assert!(
        parse_args(vec_s(&[
            "dispatch",
            "--person-prompt",
            "--host",
            "studio",
            "hello"
        ]))
        .is_err()
    );
}
