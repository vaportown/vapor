// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use vapor_providers::claude_login::CliLogin;

#[test]
fn renewing_requires_a_private_folder_before_starting_the_provider() {
    let missing =
        std::env::temp_dir().join(format!("vapor-absent-login-{:016x}", rand::random::<u64>()));
    let result = CliLogin::start(missing.to_str().unwrap(), &missing, "fixture@example.test");
    let message = result.err().expect("the fixture executable does not exist");
    if cfg!(unix) {
        assert!(message.contains("could not start Claude Code"), "{message}");
    } else {
        // The helper is a shell script, so other systems refuse before creating a folder.
        assert!(
            message.contains("is not supported on this platform"),
            "{message}"
        );
    }
    assert!(!missing.exists());
}
