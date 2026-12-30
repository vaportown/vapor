// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Codex answers a side question in a tab of its own, and that tab takes the keyboard. Vapor
//! gives it back to Main, which the next message and the person's next words are for.

use super::{InputRouter, LivePty};
use crate::autopilot::{Inbox, Observed};

/// `⌃/` as a terminal sends it. Codex moves the keyboard between Main and the side chat with it,
/// unless a setting gives its keys another meaning.
const SWITCH: &[u8] = b"\x1f";

impl LivePty {
    pub(super) fn return_keyboard(
        &self,
        inbox: &mut Inbox,
        seen: Observed,
        options: &[String],
        router: &InputRouter,
        observed: u64,
    ) {
        if !inbox.owes_keyboard(seen)
            || !vapor_vt::classify::codex_side_tab_has_keyboard(&self.screen)
        {
            return;
        }
        let login = self.account.config_dir.as_deref();
        let login = login.filter(|dir| !dir.is_empty());
        if vapor_providers::codex::may_change_keys(login, &self.cwd, options) {
            return inbox.keyboard_settled();
        }
        // A write that failed can have reached Codex. A second key would go back to the tab.
        if !matches!(
            self.send_keys_if(SWITCH, || router.input_current(observed)),
            Ok(false)
        ) {
            inbox.keyboard_settled();
        }
    }
}
