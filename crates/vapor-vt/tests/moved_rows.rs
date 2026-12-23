// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A client that knows its terminal moves the rows that stay the same and draws only the
//! letters that change. Claude Code 2.1.357 does so when the terminal answers its questions
//! about the cursor. The recording was made against a stand-in service with made-up names.

use vapor_vt::AccountCopyStage::{ConfirmCopy, OtherAccount};
use vapor_vt::{VtScreen, read_account_copy_question};

#[test]
fn the_second_question_is_read_after_its_rows_moved() {
    let recording = include_bytes!("fixtures/claude-copy-moved-rows-156x82.raw");
    let mut screen = VtScreen::new(82, 156, 0);
    let mut drawn = 0;
    for (end, stage, selected) in [
        (4_143, OtherAccount, 0),
        (4_236, OtherAccount, 1),
        (4_353, OtherAccount, 2),
        (4_694, ConfirmCopy, 1),
    ] {
        screen.feed(&recording[drawn..end]);
        drawn = end;
        let rows = screen.visible_lines().join("\n");
        let copy = read_account_copy_question(&screen).unwrap_or_else(|| panic!("{end}:\n{rows}"));
        assert_eq!((copy.stage, copy.selected), (stage, selected), "{end}");
        assert_eq!(copy.login, "robin2@example.test", "{end}");
    }
    assert_eq!(drawn, recording.len());
}

/// One control that the model doesn't know can spoil its picture for good, and the client has to
/// draw its screen again then. A new recording with such a control fails here first.
#[test]
fn no_recorded_client_uses_a_control_that_moves_something_and_isnt_known() {
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut read = 0;
    for folder in [fixtures.join("limits"), fixtures] {
        for file in std::fs::read_dir(folder).unwrap() {
            let file = file.unwrap().path();
            if file.extension().is_none_or(|kind| kind != "raw") {
                continue;
            }
            let mut screen = VtScreen::new(82, 156, 0);
            screen.feed(&std::fs::read(&file).unwrap());
            assert_eq!(screen.unread_moves(), 0, "{}", file.display());
            read += 1;
        }
    }
    assert!(read > 50, "{read}");
}
