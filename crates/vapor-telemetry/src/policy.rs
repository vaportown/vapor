// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Whether telemetry is on for this process, and why not when it is off (C1).

#[cfg(test)]
use crate::consent::Consent;
use crate::consent::Loaded;

/// A setting that turns telemetry off whatever the consent file says, checked at every
/// process start. Listed in the order `vapor telemetry status` names them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Override {
    /// `VAPOR_TELEMETRY_DISABLED` is set to a true value.
    Disabled,
    /// `DO_NOT_TRACK` is set to anything but `0` or `false`.
    DoNotTrack,
    /// `CI` is set.
    Ci,
    /// The macOS preference `town.vapor` `DisableTelemetry` is true.
    ManagedPreference,
    /// A debug, test, fork, or source build: only release-workflow builds send.
    UnofficialBuild,
}

impl Override {
    pub fn describe(self) -> &'static str {
        match self {
            Self::Disabled => "VAPOR_TELEMETRY_DISABLED is set",
            Self::DoNotTrack => "DO_NOT_TRACK is set",
            Self::Ci => "CI is set",
            Self::ManagedPreference => "the town.vapor DisableTelemetry preference is set",
            Self::UnofficialBuild => "this is not an official release build",
        }
    }
}

/// Why telemetry is off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Off {
    Override(Override),
    /// The consent file says `enabled: false`.
    Disabled,
    /// The consent file is there but cannot be read.
    Unreadable,
    /// vapor.town's `/t/config` says telemetry is off.
    KillSwitch,
}

impl Off {
    pub fn describe(self) -> &'static str {
        match self {
            Self::Override(o) => o.describe(),
            Self::Disabled => "turned off with `vapor telemetry disable`",
            Self::Unreadable => "the consent file cannot be read",
            Self::KillSwitch => "vapor.town has paused telemetry",
        }
    }
}

/// Telemetry's state for this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    On,
    /// On, but nothing is recorded or sent until the first-run notice is shown.
    AwaitingNotice,
    Off(Off),
}

/// Whether an environment value means yes: set, and not empty, `0`, or `false`.
pub fn truthy(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        let v = v.trim();
        !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false")
    })
}

/// Every override in force, in [`Override`] order. `managed` is asked only when no
/// cheaper override already applies or `all` is set.
pub fn overrides(
    env: &dyn Fn(&str) -> Option<String>,
    official_build: bool,
    managed: &dyn Fn() -> bool,
    all: bool,
) -> Vec<Override> {
    let mut found = Vec::new();
    if truthy(env("VAPOR_TELEMETRY_DISABLED").as_deref()) {
        found.push(Override::Disabled);
    }
    if truthy(env("DO_NOT_TRACK").as_deref()) {
        found.push(Override::DoNotTrack);
    }
    if env("CI").is_some() {
        found.push(Override::Ci);
    }
    if !official_build {
        found.push(Override::UnofficialBuild);
    }
    if (all || found.is_empty()) && managed() {
        found.insert(
            found
                .iter()
                .position(|o| *o == Override::UnofficialBuild)
                .unwrap_or(found.len()),
            Override::ManagedPreference,
        );
    }
    found
}

/// The state that follows from the overrides, the consent file, and vapor.town's
/// cached `/t/config` answer.
pub fn decide(overrides: &[Override], consent: &Loaded, remote_enabled: bool) -> State {
    use vapor_core::limits::{Consent, Reporting};
    let found = match consent {
        Loaded::Found(c) => Some(c),
        Loaded::Unreadable | Loaded::Missing => None,
    };
    let facts = Consent {
        overridden: !overrides.is_empty(),
        readable: found.is_some(),
        enabled: found.is_some_and(|c| c.enabled),
        notified: found.is_some_and(|c| c.notice_shown_at.is_some()),
        remote: remote_enabled,
    };
    match facts.status() {
        Reporting::Overridden => State::Off(
            overrides
                .first()
                .copied()
                .map_or(Off::Unreadable, Off::Override),
        ),
        Reporting::Unreadable => State::Off(Off::Unreadable),
        Reporting::Disabled => State::Off(Off::Disabled),
        Reporting::Paused => State::Off(Off::KillSwitch),
        Reporting::AwaitNotice => State::AwaitingNotice,
        Reporting::Permitted => State::On,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    fn shown() -> Loaded {
        let mut c = Consent::fresh(true);
        c.notice_shown_at = Some("2026-12-09T00:00:00Z".into());
        Loaded::Found(c)
    }

    #[test]
    fn an_official_build_with_nothing_set_is_on() {
        let o = overrides(&env(&[]), true, &|| false, false);
        assert!(o.is_empty());
        assert_eq!(decide(&o, &shown(), true), State::On);
    }

    #[test]
    fn each_override_turns_it_off_whatever_the_file_says() {
        for (pairs, want) in [
            (&[("VAPOR_TELEMETRY_DISABLED", "1")][..], Override::Disabled),
            (&[("DO_NOT_TRACK", "1")][..], Override::DoNotTrack),
            (&[("DO_NOT_TRACK", "yes")][..], Override::DoNotTrack),
            (&[("CI", "true")][..], Override::Ci),
            (&[("CI", "")][..], Override::Ci),
        ] {
            let pairs: &'static [(&str, &str)] = Box::leak(pairs.to_vec().into_boxed_slice());
            let o = overrides(&env(pairs), true, &|| false, false);
            assert_eq!(o, vec![want], "{pairs:?}");
            assert_eq!(decide(&o, &shown(), true), State::Off(Off::Override(want)));
        }
    }

    #[test]
    fn do_not_track_zero_or_false_does_not_count() {
        for value in ["0", "false", "FALSE", ""] {
            let pairs: &'static [(&str, &str)] =
                Box::leak(vec![("DO_NOT_TRACK", value)].into_boxed_slice());
            assert!(overrides(&env(pairs), true, &|| false, false).is_empty());
        }
    }

    #[test]
    fn unofficial_builds_and_managed_preferences_turn_it_off() {
        let o = overrides(&env(&[]), false, &|| false, false);
        assert_eq!(o, vec![Override::UnofficialBuild]);
        let o = overrides(&env(&[]), true, &|| true, false);
        assert_eq!(o, vec![Override::ManagedPreference]);
        let o = overrides(&env(&[("DO_NOT_TRACK", "1")]), false, &|| true, true);
        assert_eq!(
            o,
            vec![
                Override::DoNotTrack,
                Override::ManagedPreference,
                Override::UnofficialBuild
            ]
        );
    }

    #[test]
    fn environment_wins_over_file_then_file_then_kill_switch_then_notice() {
        let dnt = overrides(&env(&[("DO_NOT_TRACK", "1")]), true, &|| false, false);
        let mut disabled = Consent::fresh(false);
        disabled.notice_shown_at = Some("x".into());
        assert_eq!(
            decide(&dnt, &Loaded::Found(disabled.clone()), false),
            State::Off(Off::Override(Override::DoNotTrack))
        );
        assert_eq!(
            decide(&[], &Loaded::Found(disabled), false),
            State::Off(Off::Disabled)
        );
        assert_eq!(decide(&[], &shown(), false), State::Off(Off::KillSwitch));
        assert_eq!(
            decide(&[], &Loaded::Found(Consent::fresh(true)), true),
            State::AwaitingNotice
        );
        assert_eq!(
            decide(&[], &Loaded::Unreadable, true),
            State::Off(Off::Unreadable)
        );
    }
}
