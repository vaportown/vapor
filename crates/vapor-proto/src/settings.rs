// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What Vapor does by itself, and the person can turn off. Local model hints require an explicit choice.
//!
//! The screen, `vapor settings`, the daemon, and the wrapper of each session share these names
//! and words. The daemon knows where each setting lives. One that an earlier Vapor also reads
//! stays where that version looks for it, and [`Saved`] is the file for the others.

use crate::home::WakeMode;
use serde::{Deserialize, Serialize};

/// Session text covered by a summary grant. The recorded "all" answer
/// predates Grok. Neither it nor a new answer includes a future client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummarySources {
    Claude,
    ClaudeCodexAntigravity,
    IncludingGrok,
}

impl SummarySources {
    pub const INCLUDING_GROK: &'static str = "including-grok";
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "claude" => Some(Self::Claude),
            "all" => Some(Self::ClaudeCodexAntigravity),
            Self::INCLUDING_GROK => Some(Self::IncludingGrok),
            _ => None,
        }
    }

    pub fn multiple(name: &str) -> bool {
        matches!(
            Self::parse(name),
            Some(Self::ClaudeCodexAntigravity | Self::IncludingGrok)
        )
    }

    pub fn allows(self, provider: &str) -> bool {
        match provider {
            "claude" => true,
            "codex" | "antigravity" => self != Self::Claude,
            "grok" => self == Self::IncludingGrok,
            _ => false,
        }
    }
}

/// Which readers the person saw named when accepting summaries. Older
/// screens can confirm the whole list without ever naming another client.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SummaryReaders {
    #[default]
    Claude,
    ClaudeCodexAntigravity,
    IncludingGrokSessions,
}

impl SummaryReaders {
    pub const fn notice(self) -> &'static str {
        match self {
            Self::Claude => "Session text goes to Claude, at most 20 cents a day.",
            Self::ClaudeCodexAntigravity => {
                "Session text goes to Claude, Codex, or Antigravity, at most 20 cents a day."
            }
            Self::IncludingGrokSessions => {
                "Send chats, including Grok, to Claude, Codex, or Antigravity. Max $0.20/day."
            }
        }
    }
}

/// Each one is a single promise, so that one sentence can explain it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Setting {
    ClaimResets,
    ApprovePermissions,
    /// Off, Vapor never types into a session by itself.
    ContinueTurns,
    SwitchLogins,
    /// One call writes the title and the chapters, so there is no setting for titles alone.
    SummarizeSessions,
    /// Belongs to [`Self::SwitchLogins`], and does nothing without it.
    OtherClients,
    RenewSignIns,
    FocusNeeds,
    SessionQuestions,
    SessionDetails,
    MissionScaling,
    QuestionHints,
    LocalSummaries,
    /// Default Shepherd health and session-sweep mission.
    Shepherd,
    /// Opt in to closing a finished session in a background Rex pane.
    CloseFinished,
    /// Only in a Set request. An older screen sends SummarizeSessions
    /// even when it confirms the whole list. Both answer the same switch.
    SummarizeWithClaudeCodexAntigravity,
    /// Confirmation of the notice that also names Grok as a source.
    SummarizeIncludingGrok,
}

impl Setting {
    pub const ALL: [Self; 15] = [
        Self::ClaimResets,
        Self::ApprovePermissions,
        Self::ContinueTurns,
        Self::SwitchLogins,
        Self::SummarizeSessions,
        Self::LocalSummaries,
        Self::OtherClients,
        Self::RenewSignIns,
        Self::FocusNeeds,
        Self::SessionQuestions,
        Self::Shepherd,
        Self::QuestionHints,
        Self::CloseFinished,
        Self::SessionDetails,
        Self::MissionScaling,
    ];

    /// The ones that the first run shows: Vapor acts in the person's name, uses up their limits,
    /// or sends their text, and a careful person may not want that.
    pub const FIRST_RUN: [Self; 8] = [
        Self::ClaimResets,
        Self::ApprovePermissions,
        Self::ContinueTurns,
        Self::SwitchLogins,
        Self::Shepherd,
        Self::MissionScaling,
        Self::QuestionHints,
        Self::SummarizeSessions,
    ];

    /// The request names the readers only when the person accepted the
    /// complete notice. A delay or a different notice grants nothing extra.
    pub fn answer(self, on: bool, shown: &str) -> Self {
        if self == Self::SummarizeSessions && on {
            for answer in [
                Self::SummarizeWithClaudeCodexAntigravity,
                Self::SummarizeIncludingGrok,
            ] {
                if shown == answer.says() {
                    return answer;
                }
            }
        }
        self
    }

    /// Its wire name. Only the switches in [`Self::ALL`] have command names.
    pub const fn name(self) -> &'static str {
        match self {
            Self::ClaimResets => "claim-resets",
            Self::ApprovePermissions => "approve-permissions",
            Self::ContinueTurns => "continue-turns",
            Self::SwitchLogins => "switch-logins",
            Self::SummarizeSessions => "summarize-sessions",
            Self::OtherClients => "other-clients",
            Self::RenewSignIns => "renew-sign-ins",
            Self::FocusNeeds => "focus-needs",
            Self::SessionQuestions => "session-questions",
            Self::SessionDetails => "session-details",
            Self::MissionScaling => "mission-scaling",
            Self::QuestionHints => "question-hints",
            Self::LocalSummaries => "local-summaries",
            Self::Shepherd => "shepherd",
            Self::CloseFinished => "close-finished",
            Self::SummarizeWithClaudeCodexAntigravity => "summarize-with-claude-codex-antigravity",
            Self::SummarizeIncludingGrok => "summarize-including-grok",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|setting| setting.name() == name)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::ClaimResets => "Claim usage resets",
            Self::ApprovePermissions => "Approve routine permissions",
            Self::ContinueTurns => "Continue incomplete turns",
            Self::SwitchLogins => "Switch logins at usage limits",
            Self::SummarizeSessions
            | Self::SummarizeWithClaudeCodexAntigravity
            | Self::SummarizeIncludingGrok => "Summarize sessions",
            Self::OtherClients => "Also switch to another client",
            Self::RenewSignIns => "Renew sign-ins",
            Self::FocusNeeds => "Focus Needs you when idle",
            Self::SessionQuestions => "Questions below their session",
            Self::SessionDetails => "Session details in Rex",
            Self::MissionScaling => "Scale missions",
            Self::QuestionHints => "Local question hints",
            Self::LocalSummaries => "Local session summaries",
            Self::Shepherd => "Run Vapor Shepherd",
            Self::CloseFinished => "Close finished sessions",
        }
    }

    /// What Vapor does while it is on. The first sentence is enough by itself, because the
    /// screen has room for only that one beside the name.
    pub const fn says(self) -> &'static str {
        match self {
            Self::ClaimResets => {
                "Free ones only, never paid ones. Claimed at a limit, or before they expire."
            }
            Self::ApprovePermissions => {
                "Pushes and deploys go through. Money, secrets, and big deletions need you."
            }
            Self::ContinueTurns => {
                "After errors, limits, or missed work. Not when you stop it yourself."
            }
            Self::SwitchLogins => "The conversation goes along to another of your logins.",
            Self::OtherClients => {
                "When one client's logins are used up. The next one gets recent turns and output."
            }
            Self::FocusNeeds => "Rex on macOS waits six seconds.",
            Self::SessionQuestions => "You can answer there or in Needs you.",
            Self::SessionDetails => "F6 opens the summary and brief.",
            Self::MissionScaling => "Use spare weekly quota for extra work.",
            Self::QuestionHints => {
                "Send question lines to local Ollama. Uses Muse Glimmer 1.5 or your chosen local model."
            }
            Self::LocalSummaries => {
                "Write titles and chapters in local Ollama. Uses your local model first at zero plan cost."
            }
            Self::CloseFinished => {
                "After one idle minute in a background Rex pane. Done shows the same reply from the saved conversation."
            }
            Self::Shepherd => {
                "Checks health and GitHub PRs every 2h. Removes merged worktrees after 7 days. A low-effort agent uses gh for your PRs."
            }
            Self::RenewSignIns => {
                "For Claude, with Vapor Browser. Signs in again before a sign-in ends."
            }
            Self::SummarizeSessions => SummaryReaders::Claude.notice(),
            Self::SummarizeWithClaudeCodexAntigravity => {
                SummaryReaders::ClaudeCodexAntigravity.notice()
            }
            Self::SummarizeIncludingGrok => SummaryReaders::IncludingGrokSessions.notice(),
        }
    }
}

/// Effort for a new subscription session when the person has saved no level for the model.
///
/// It isn't a [`Setting`], because neither value is off.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Quality {
    #[default]
    Best,
    Balanced,
}

impl Quality {
    pub const ALL: [Self; 2] = [Self::Best, Self::Balanced];
    /// Its name beside those of [`Setting`], for `vapor settings` and in [`Saved`].
    pub const NAME: &'static str = "model-quality";
    pub const LABEL: &'static str = "Default effort";

    pub const fn name(self) -> &'static str {
        match self {
            Self::Best => "best",
            Self::Balanced => "balanced",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|quality| quality.name() == name)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Best => "Best",
            Self::Balanced => "Balanced",
        }
    }

    pub const fn says(self) -> &'static str {
        match self {
            Self::Best => {
                "Codex uses persistent when available. Other models use their highest effort."
            }
            Self::Balanced => "Models use medium effort when available.",
        }
    }
}

/// A word in the settings file. One that only a later Vapor knows counts as not set, stays in
/// the file, and changes nothing about the rest of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Word<T> {
    Known(T),
    Later(serde_json::Value),
}

/// [`Quality`] as it is, and what each value means on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualityRow {
    pub value: Quality,
    /// Why the person can't change it here, as in [`Row::fixed`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed: Option<String>,
    /// What each client starts with. Empty while no client is set up.
    #[serde(default)]
    pub best: String,
    #[serde(default)]
    pub balanced: String,
    /// An explicit choice such as `Opus high`. Changing default effort preserves it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved: Option<String>,
    /// A temporary explanation, as in [`Row::note`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl QualityRow {
    pub fn means(&self, quality: Quality) -> &str {
        match quality {
            Quality::Best => &self.best,
            Quality::Balanced => &self.balanced,
        }
    }
}

/// One setting as it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub setting: Setting,
    pub on: bool,
    /// What the saved choice allows, or why it is waiting. The switch stays editable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Why the person can't change it here, in words for them. A variable that Vapor's service
    /// was started with goes before the screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed: Option<String>,
}

impl Row {
    pub fn says(&self) -> &str {
        self.note.as_deref().unwrap_or_else(|| self.setting.says())
    }
}

/// A change to the person's chosen local Ollama model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "set", content = "model", rename_all = "kebab-case")]
pub enum LocalChoice {
    Use(String),
    Clear,
}

/// All of them, for the screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// The person has seen the list, and kept or changed it. Until then the first run shows it,
    /// and `rows` say what Vapor suggests: a previous choice or the default for that setting.
    pub confirmed: bool,
    /// In the order of [`Setting::ALL`].
    pub rows: Vec<Row>,
    /// It stands above the rows. An earlier daemon doesn't know it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<QualityRow>,
    /// The person's chosen local Ollama model tag (for example `muse-glimmer-1.5:30b`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_model: Option<String>,
}

// [missions.reserve] A screen that predates a switch rejects the entire
// feed on an unknown row. Send the new switch beside the original rows.
// CLI JSON and the in-memory list still contain one row per setting.
pub(crate) mod feed {
    use super::*;

    #[derive(Serialize, Deserialize)]
    struct List {
        #[serde(flatten)]
        known: Settings,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scaling: Option<Row>,
    }

    impl List {
        fn split(settings: &Settings) -> Self {
            let mut known = settings.clone();
            let scaling = known
                .rows
                .iter()
                .position(|r| r.setting == Setting::MissionScaling)
                .map(|i| known.rows.remove(i));
            Self { known, scaling }
        }

        fn join(mut self) -> Settings {
            if let Some(row) = self.scaling
                && row.setting == Setting::MissionScaling
                && self.known.row(row.setting).is_none()
            {
                self.known.rows.push(row);
            }
            self.known
        }
    }

    pub fn serialize<S: serde::Serializer>(settings: &Settings, s: S) -> Result<S::Ok, S::Error> {
        List::split(settings).serialize(s)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Settings, D::Error> {
        List::deserialize(d).map(List::join)
    }

    pub mod change {
        use super::*;

        pub fn serialize<S: serde::Serializer>(
            settings: &Option<Settings>,
            s: S,
        ) -> Result<S::Ok, S::Error> {
            settings.as_ref().map(List::split).serialize(s)
        }

        pub fn deserialize<'de, D: serde::Deserializer<'de>>(
            d: D,
        ) -> Result<Option<Settings>, D::Error> {
            Option::<List>::deserialize(d).map(|settings| settings.map(List::join))
        }
    }
}

impl Default for Settings {
    /// What a screen knows before the daemon answers. It asks nothing then.
    fn default() -> Self {
        Self {
            confirmed: true,
            rows: Vec::new(),
            quality: None,
            local_model: None,
        }
    }
}

impl Settings {
    pub fn row(&self, setting: Setting) -> Option<&Row> {
        self.rows.iter().find(|row| row.setting == setting)
    }
}

/// `~/.config/vapor/settings.json`. Only the daemon writes it. A wrapper reads it again before
/// each decision, so a change also holds for sessions that are open.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Saved {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim_resets: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub continue_turns: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub switch_logins: Option<bool>,
    /// A copy of the pool choice because 0.7.85 drops the policy when it saves a login.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub other_clients: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renew_sign_ins: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus_needs: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_questions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_details: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mission_scaling: Option<bool>,
    /// An explicit choice takes precedence over the service's launch default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question_hints: Option<bool>,
    /// Prefer the chosen local Ollama model for automatic titles and chapter summaries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_summaries: Option<bool>,
    /// Chosen local Ollama model tag (for example `muse-glimmer-1.5:30b`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub close_finished: Option<bool>,
    /// Before setup there may be no mission whose pause can record this choice.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub shepherd_declined: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_quality: Option<Word<Quality>>,
    /// The last choice with Keep awake or Keep unlocked. The next daemon asks the system for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wake: Option<Word<WakeMode>>,
    /// When the person kept or changed the list of the first run, in Unix seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirmed: Option<u64>,
    /// What a later Vapor added. It stays in the file after a step back.
    #[serde(flatten)]
    pub rest: serde_json::Map<String, serde_json::Value>,
}

impl Saved {
    /// Where it is in the person's home folder.
    pub const FILE: &'static str = ".config/vapor/settings.json";

    /// Reads the text of the file, or of none. The error says what is wrong with it. Whoever
    /// wrote such a file meant something that Vapor can't tell, so use [`Self::careful`] then.
    pub fn read(text: Option<&str>) -> Result<Self, String> {
        text.map_or_else(
            || Ok(Self::default()),
            |text| serde_json::from_str(text).map_err(|error| error.to_string()),
        )
    }

    /// Everything that the file holds is off. The quality has no off, so it is the usual one.
    #[must_use]
    pub fn careful() -> Self {
        Self {
            claim_resets: Some(false),
            continue_turns: Some(false),
            switch_logins: Some(false),
            renew_sign_ins: Some(false),
            focus_needs: Some(false),
            session_questions: Some(false),
            session_details: Some(false),
            mission_scaling: Some(false),
            close_finished: Some(false),
            ..Self::default()
        }
    }

    /// `None` until the person chooses, and for a word that this Vapor doesn't know.
    pub fn quality(&self) -> Option<Quality> {
        match &self.model_quality {
            Some(Word::Known(quality)) => Some(*quality),
            _ => None,
        }
    }

    /// Automatic until the person chooses, and for a word that this Vapor doesn't know.
    pub fn wake(&self) -> WakeMode {
        match &self.wake {
            Some(Word::Known(mode)) => *mode,
            _ => WakeMode::Automatic,
        }
    }

    /// Whether Vapor does this. `None` for a setting that lives elsewhere.
    pub fn is_on(&self, setting: Setting) -> Option<bool> {
        let saved = match setting {
            Setting::ClaimResets => self.claim_resets,
            Setting::ContinueTurns => self.continue_turns,
            Setting::SwitchLogins => self.switch_logins,
            Setting::RenewSignIns => self.renew_sign_ins,
            Setting::FocusNeeds => self.focus_needs,
            Setting::SessionQuestions => self.session_questions,
            Setting::SessionDetails => self.session_details,
            Setting::MissionScaling => self.mission_scaling,
            Setting::QuestionHints => self.question_hints,
            Setting::CloseFinished => self.close_finished,
            Setting::LocalSummaries => self.local_summaries,
            Setting::ApprovePermissions
            | Setting::SummarizeSessions
            | Setting::SummarizeIncludingGrok
            | Setting::SummarizeWithClaudeCodexAntigravity
            | Setting::OtherClients
            | Setting::Shepherd => {
                return None;
            }
        };
        Some(saved.unwrap_or(!matches!(
            setting,
            Setting::QuestionHints | Setting::LocalSummaries | Setting::CloseFinished
        )))
    }

    /// Returns false for a setting that lives elsewhere.
    pub fn set(&mut self, setting: Setting, on: bool) -> bool {
        let saved = match setting {
            Setting::ClaimResets => &mut self.claim_resets,
            Setting::ContinueTurns => &mut self.continue_turns,
            Setting::SwitchLogins => &mut self.switch_logins,
            Setting::RenewSignIns => &mut self.renew_sign_ins,
            Setting::FocusNeeds => &mut self.focus_needs,
            Setting::SessionQuestions => &mut self.session_questions,
            Setting::SessionDetails => &mut self.session_details,
            Setting::MissionScaling => &mut self.mission_scaling,
            Setting::QuestionHints => &mut self.question_hints,
            Setting::LocalSummaries => &mut self.local_summaries,
            Setting::CloseFinished => &mut self.close_finished,
            Setting::ApprovePermissions
            | Setting::SummarizeSessions
            | Setting::SummarizeIncludingGrok
            | Setting::SummarizeWithClaudeCodexAntigravity
            | Setting::OtherClients
            | Setting::Shepherd => {
                return false;
            }
        };
        *saved = Some(on);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [missions.reserve] The reply and a later change both work with an older screen.
    #[test]
    fn mission_scaling_keeps_earlier_settings_readable() {
        #[derive(Serialize, Deserialize)]
        struct Screen {
            #[serde(with = "feed")]
            list: Settings,
            #[serde(with = "feed::change")]
            delta: Option<Settings>,
        }
        let mut rows = Settings::default();
        for setting in Setting::ALL {
            rows.rows.push(Row {
                setting,
                on: true,
                note: None,
                fixed: None,
            });
        }
        let mut off = rows.clone();
        off.rows.last_mut().unwrap().on = false;
        let screen = Screen {
            list: rows.clone(),
            delta: Some(off.clone()),
        };
        let wire = serde_json::to_value(screen).unwrap();
        for part in ["list", "delta"] {
            let legacy: Settings = serde_json::from_value(wire[part].clone()).unwrap();
            assert!(legacy.row(Setting::MissionScaling).is_none());
            assert_eq!(legacy.rows.len() + 1, rows.rows.len());
        }
        let current: Screen = serde_json::from_value(wire).unwrap();
        assert_eq!(current.list, rows);
        assert_eq!(current.delta, Some(off));
        let mut saved = Saved::default();
        assert_eq!(saved.is_on(Setting::MissionScaling), Some(true));
        assert!(saved.set(Setting::MissionScaling, false));
        assert_eq!(
            serde_json::to_value(&saved).unwrap()["mission-scaling"],
            false
        );
        assert_eq!(Saved::careful().is_on(Setting::MissionScaling), Some(false));
    }

    #[test]
    fn each_name_is_the_same_everywhere() {
        for setting in Setting::ALL {
            let wire = serde_json::to_value(setting).unwrap();
            assert_eq!(wire, setting.name());
            assert_eq!(Setting::named(setting.name()), Some(setting));

            let mut saved = Saved::default();
            let here = saved.set(setting, false);
            let file = serde_json::to_value(&saved).unwrap();
            assert_eq!(file.get(setting.name()).is_some(), here, "{file}");
            assert_eq!(saved.is_on(setting), here.then_some(false));
        }
        assert_eq!(Setting::named("claim_resets"), None);
    }

    #[test]
    fn the_quality_has_one_name_everywhere_and_is_the_best_until_changed() {
        assert_eq!(Setting::named(Quality::NAME), None);
        assert_eq!(Saved::read(None).unwrap().model_quality, None);
        assert_eq!(Quality::default(), Quality::Best);
        for quality in Quality::ALL {
            assert_eq!(Quality::named(quality.name()), Some(quality));
            let saved = Saved {
                model_quality: Some(Word::Known(quality)),
                ..Saved::default()
            };
            let file = serde_json::to_value(&saved).unwrap();
            assert_eq!(file, serde_json::json!({ (Quality::NAME): quality.name() }));
            assert_eq!(Saved::read(Some(&file.to_string())).unwrap(), saved);
        }
    }

    #[test]
    fn a_quality_of_a_later_version_stays_in_the_file_and_the_rest_counts() {
        let text = r#"{"claim-resets":false,"model-quality":"frugal"}"#;
        let mut saved = Saved::read(Some(text)).unwrap();
        assert_eq!(saved.quality(), None);
        assert_eq!(saved.is_on(Setting::ClaimResets), Some(false));
        assert!(saved.set(Setting::SwitchLogins, false));
        let file = serde_json::to_value(&saved).unwrap();
        assert_eq!(file["model-quality"], "frugal");
        assert_eq!(Saved::read(Some("{}")).unwrap().quality(), None);
        let known = Saved::read(Some(r#"{"model-quality":"balanced"}"#)).unwrap();
        assert_eq!(known.quality(), Some(Quality::Balanced));
    }

    // [screen.foot]
    #[test]
    fn the_wake_choice_is_one_word_and_an_unknown_one_stays_in_the_file() {
        use WakeMode::{Automatic, Awake, Unlocked};
        assert_eq!(Saved::default().wake(), Automatic);
        assert_eq!(Saved::careful().wake(), Automatic);
        for (mode, word) in [(Awake, "awake"), (Unlocked, "unlocked")] {
            let saved = Saved {
                wake: Some(Word::Known(mode)),
                ..Saved::default()
            };
            let file = serde_json::to_value(&saved).unwrap();
            assert_eq!(file, serde_json::json!({ "wake": word }));
            assert_eq!(Saved::read(Some(&file.to_string())).unwrap(), saved);
            assert_eq!(saved.wake(), mode);
        }
        for later in [
            serde_json::json!("lid-closed"),
            serde_json::json!({"for": 60}),
        ] {
            let file = serde_json::json!({ "claim-resets": false, "wake": later });
            let mut saved = Saved::read(Some(&file.to_string())).unwrap();
            assert_eq!(saved.wake(), Automatic);
            assert_eq!(saved.is_on(Setting::ClaimResets), Some(false));
            assert!(saved.set(Setting::FocusNeeds, false));
            assert_eq!(serde_json::to_value(&saved).unwrap()["wake"], later);
        }
    }

    #[test]
    fn a_row_of_an_earlier_daemon_has_no_quality() {
        let old = r#"{"confirmed":true,"rows":[]}"#;
        let settings: Settings = serde_json::from_str(old).unwrap();
        assert_eq!(settings, Settings::default());
        assert_eq!(serde_json::to_string(&settings).unwrap(), old);
    }

    #[test]
    fn local_model_switches_and_closing_finished_sessions_default_off() {
        let none = Saved::read(None).unwrap();
        assert_eq!(none, Saved::read(Some("{}")).unwrap());
        assert_eq!(none.confirmed, None);
        for setting in Setting::ALL {
            assert_eq!(
                none.is_on(setting) == Some(false),
                matches!(
                    setting,
                    Setting::QuestionHints | Setting::LocalSummaries | Setting::CloseFinished
                )
            );
            assert_ne!(Saved::careful().is_on(setting), Some(true));
        }
    }

    // [sessions.open]
    #[test]
    fn closing_finished_sessions_needs_a_choice_even_after_setup() {
        let setting = Setting::CloseFinished;
        assert_eq!(Setting::named("close-finished"), Some(setting));
        assert!(!Setting::FIRST_RUN.contains(&setting));
        for file in [None, Some(r#"{"confirmed":7,"focus-needs":true}"#)] {
            let mut saved = Saved::read(file).unwrap();
            assert_eq!(saved.is_on(setting), Some(false));
            assert!(saved.set(setting, true));
            let text = serde_json::to_string(&saved).unwrap();
            assert_eq!(Saved::read(Some(&text)).unwrap().is_on(setting), Some(true));
        }
        assert!(Saved::read(Some(r#"{"close-finished":"yes"}"#)).is_err());
    }

    // [settings.now]
    #[test]
    fn questions_stand_below_their_session_until_the_person_turns_that_off() {
        let setting = Setting::SessionQuestions;
        assert_eq!(Setting::named("session-questions"), Some(setting));
        for file in [None, Some(r#"{"confirmed":7,"focus-needs":false}"#)] {
            let mut saved = Saved::read(file).unwrap();
            assert_eq!(saved.is_on(setting), Some(true));
            assert!(saved.set(setting, false));
            let text = serde_json::to_string(&saved).unwrap();
            assert_eq!(
                Saved::read(Some(&text)).unwrap().is_on(setting),
                Some(false)
            );
        }
    }

    // [sessions.live] The two switches can change independently in open panes.
    #[test]
    fn turning_off_details_leaves_questions_alone() {
        let mut saved = Saved::default();
        assert_eq!(
            Setting::named("session-details"),
            Some(Setting::SessionDetails)
        );
        assert_eq!(saved.is_on(Setting::SessionDetails), Some(true));
        assert!(saved.set(Setting::SessionDetails, false));
        let text = serde_json::to_string(&saved).unwrap();
        let saved = Saved::read(Some(&text)).unwrap();
        assert_eq!(saved.is_on(Setting::SessionDetails), Some(false));
        assert_eq!(saved.is_on(Setting::SessionQuestions), Some(true));
    }

    #[test]
    fn local_choice_and_local_model_round_trip() {
        for choice in [
            LocalChoice::Use("muse-glimmer-1.5:30b".into()),
            LocalChoice::Clear,
        ] {
            let wire = serde_json::to_string(&choice).unwrap();
            assert_eq!(serde_json::from_str::<LocalChoice>(&wire).unwrap(), choice);
        }
        let saved = Saved {
            local_model: Some("muse-glimmer-1.5:30b".into()),
            local_summaries: Some(true),
            question_hints: Some(true),
            ..Saved::default()
        };
        let text = serde_json::to_string(&saved).unwrap();
        assert_eq!(Saved::read(Some(&text)).unwrap(), saved);
    }

    #[test]
    fn a_file_of_a_later_version_keeps_what_this_one_does_not_know() {
        let text = r#"{"switch-logins":false,"confirmed":7,"later":{"a":[1]}}"#;
        let mut saved = Saved::read(Some(text)).unwrap();
        assert_eq!(saved.is_on(Setting::SwitchLogins), Some(false));
        assert!(saved.set(Setting::SwitchLogins, true));
        let file = serde_json::to_value(&saved).unwrap();
        let kept = serde_json::json!({"switch-logins": true, "confirmed": 7, "later": {"a": [1]}});
        assert_eq!(file, kept);
    }

    #[test]
    fn a_file_that_makes_no_sense_is_an_error() {
        for text in [
            "",
            "[]",
            "{",
            r#"{"claim-resets":"no"}"#,
            r#"{"confirmed":-1}"#,
        ] {
            assert!(Saved::read(Some(text)).is_err(), "{text}");
        }
    }

    #[test]
    fn only_yes_to_the_named_readers_changes_the_summary_answer() {
        let setting = Setting::SummarizeSessions;
        let notice = SummaryReaders::ClaudeCodexAntigravity.notice();
        assert_eq!(setting.says(), SummaryReaders::Claude.notice());
        for other in [setting.says(), "Waiting for a login.", ""] {
            assert_eq!(setting.answer(true, other), setting);
        }
        assert_eq!(setting.answer(false, notice), setting);
        let yes = setting.answer(true, notice);
        assert_eq!(yes.says(), notice);
        assert_eq!(
            serde_json::to_value(yes).unwrap(),
            "summarize-with-claude-codex-antigravity"
        );
        assert_eq!(Setting::named(yes.name()), None);
        assert!(!Setting::FIRST_RUN.contains(&yes));
        assert!(!Saved::default().set(yes, true));
        let grok = SummaryReaders::IncludingGrokSessions.notice();
        assert!(
            grok.contains("Grok")
                && grok.len() <= 80
                && grok.contains(&format!("$0.{:02}/day", crate::home::SUMMARY_FUEL))
        );
        assert_eq!(setting.answer(true, grok), Setting::SummarizeIncludingGrok);
        assert_eq!(setting.answer(false, grok), setting);
        assert_eq!(setting.answer(true, &grok[1..]), setting);
        assert_eq!(Setting::named(Setting::SummarizeIncludingGrok.name()), None);
        assert!(!Saved::default().set(Setting::SummarizeIncludingGrok, true));
    }

    #[test]
    fn the_words_name_the_real_limit_of_summaries() {
        let says = Setting::SummarizeSessions.says();
        let cents = format!("at most {} cents a day", crate::home::SUMMARY_FUEL);
        assert!(says.contains(&cents), "{says}");
    }
}
