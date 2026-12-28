// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What the first run needs to know and do on the person's own computer.
pub(crate) mod computer;
pub(crate) mod logins;
pub(crate) mod ollama;
#[cfg(test)]
pub(crate) mod stand_in;

#[test]
fn setup_never_replaces_another_installation() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("services/vapor");
    crate::daemon::write_new_service(&file, "custom settings").unwrap();
    assert!(crate::daemon::write_new_service(&file, "fresh installation").is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "custom settings");
}
