// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [settings.first-run] Which page Home should show. No credentials,
//! client names or commands are passed to the display policy.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    LocalModel,
    Defaults,
    Rex,
    Login,
    Service,
    Key,
    Added,
    RemoteControl,
    RemoteControlEnabled,
    Nothing,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Setup {
    pub has_settings: bool,
    pub rex_trouble: bool,
    pub inspected: bool,
    pub configured: bool,
    pub login: bool,
    pub install: bool,
    pub starting: bool,
    pub asks: bool,
    pub lacks_key: bool,
    pub added_key: bool,
    pub lacks_remote_control: bool,
    pub enabled_remote_control: bool,
    pub local_setup: bool,
    pub review: bool,
    pub kept: bool,
    pub no_key: bool,
    pub no_remote_control: bool,
}

impl Setup {
    pub fn step(self) -> Step {
        #[cfg(feature = "blood")]
        if let Some(next) = self.projected() {
            return next;
        }
        // Older terminal builds and refused calls use the same observations.
        // Looking again could start a probe while setup is already running.
        self.portable()
    }

    #[cfg(feature = "blood")]
    fn projected(self) -> Option<Step> {
        let facts = u16::from(self.has_settings)
            | u16::from(self.rex_trouble) << 1
            | u16::from(self.inspected) << 2
            | u16::from(self.configured) << 3
            | u16::from(self.login) << 4
            | u16::from(self.install) << 5
            | u16::from(self.starting) << 6
            | u16::from(self.asks) << 7
            | u16::from(self.lacks_key) << 8
            | u16::from(self.added_key) << 9
            | u16::from(self.lacks_remote_control) << 10
            | u16::from(self.enabled_remote_control) << 11;
        let choices = u8::from(self.local_setup)
            | u8::from(self.review) << 1
            | u8::from(self.kept) << 2
            | u8::from(self.no_key) << 3
            | u8::from(self.no_remote_control) << 4;
        Some(match crate::blood::setup(facts, choices)? {
            1 => Step::LocalModel,
            2 => Step::Defaults,
            3 => Step::Rex,
            4 if self.inspected => Step::Login,
            5 => Step::Service,
            6 => Step::Key,
            7 => Step::Added,
            8 => Step::RemoteControl,
            9 => Step::RemoteControlEnabled,
            10 => Step::Nothing,
            _ => return None,
        })
    }

    fn portable(self) -> Step {
        match () {
            _ if self.local_setup && self.has_settings => Step::LocalModel,
            _ if self.review && self.has_settings => Step::Defaults,
            _ if self.rex_trouble => Step::Rex,
            _ if self.inspected && !self.configured && !self.login => Step::Login,
            _ if self.inspected && self.install && !self.starting => Step::Service,
            _ if !self.configured => Step::Nothing,
            _ if self.asks && !self.kept => Step::Defaults,
            _ if self.lacks_key && !self.no_key => Step::Key,
            _ if self.added_key && (!self.lacks_remote_control || self.no_remote_control) => {
                Step::Added
            }
            _ if self.lacks_remote_control && !self.no_remote_control => Step::RemoteControl,
            _ if self.enabled_remote_control => Step::RemoteControlEnabled,
            _ => Step::Nothing,
        }
    }
}

// [settings.first-run] Cover states a real probe seldom sees, including
// one that completes during review or before the first daemon answer.
#[cfg(all(test, feature = "blood"))]
#[test]
fn all_setup_choices_use_the_same_step_as_the_terminal() {
    for bits in 0..(1u32 << 17) {
        let bit = |i: usize| bits & (1u32 << i) != 0;
        let state = Setup {
            has_settings: bit(0),
            rex_trouble: bit(1),
            inspected: bit(2),
            configured: bit(3),
            login: bit(4),
            install: bit(5),
            starting: bit(6),
            asks: bit(7),
            lacks_key: bit(8),
            added_key: bit(9),
            lacks_remote_control: bit(10),
            enabled_remote_control: bit(11),
            local_setup: bit(12),
            review: bit(13),
            kept: bit(14),
            no_key: bit(15),
            no_remote_control: bit(16),
        };
        assert_eq!(state.projected(), Some(state.portable()), "{state:?}");
    }
}
