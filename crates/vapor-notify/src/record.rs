// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What a notification says: its kind, what it needs, where it came from, how it may
//! be answered, and the checks every record passes before the store keeps it.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use vapor_events::Timestamp;

/// The longest title, in characters.
pub const MAX_TITLE: usize = 200;
/// The longest body or detail, in characters.
pub const MAX_BODY: usize = 4000;
/// The longest key, in bytes.
pub const MAX_KEY: usize = 256;
/// The most actions a request offers.
pub const MAX_ACTIONS: usize = 8;
/// The fewest and most options a `choice` or `multi` answer offers.
pub const MIN_OPTIONS: usize = 2;
pub const MAX_OPTIONS: usize = 8;
/// The longest option, in characters.
pub const MAX_OPTION: usize = 48;
/// The longest typed answer, in characters.
pub const MAX_TEXT: usize = 4000;
/// The longest short identifier a record holds: a signal, a session, a group.
const MAX_ID: usize = 256;

/// Reads a word through a type's `parse`, with one error naming the word given.
fn word<'de, D: serde::Deserializer<'de>, T>(
    deserializer: D,
    what: &'static str,
    parse: fn(&str) -> Option<T>,
) -> Result<T, D::Error> {
    let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
    parse(&text).ok_or_else(|| serde::de::Error::custom(format!("unknown {what} {text:?}")))
}

macro_rules! words {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name {
            $($(#[$vmeta])* $variant),+
        }

        impl $name {
            pub const ALL: &[Self] = &[$(Self::$variant),+];

            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }

            pub fn parse(value: &str) -> Option<Self> {
                match value {
                    $($text => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }

        // Through the word table above, so each enum has one reader and one writer.
        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                word(deserializer, stringify!($name), Self::parse)
            }
        }
    };
}

words! {
    /// The three kinds of notification.
    Kind {
        /// Something cannot continue until a person acts.
        NeedsYou = "needs_you",
        /// Something finished or is worth reading.
        Report = "report",
        /// Something failed, and continues or stopped.
        Problem = "problem",
    }
}

words! {
    /// What a needs-you notification asks for.
    Need {
        Permission = "permission",
        Question = "question",
        Auth = "auth",
        Limit = "limit",
        Error = "error",
        Handoff = "handoff",
        Review = "review",
        /// Work a turn left for the person.
        Pending = "pending",
        /// A side note from a turn: listed, never counted, never delivered.
        Followup = "followup",
    }
}

words! {
    /// How Vapor came to know of the need.
    How {
        /// The asker said so: a client's own protocol, or an agent through `vapor ask`.
        Declared = "declared",
        /// Vapor inferred it from what the terminal or the screen showed.
        Detected = "detected",
        /// Taken from a finished turn's response.
        Extracted = "extracted",
    }
}

words! {
    /// Whether a notification may interrupt.
    Urgency {
        /// Listed only.
        Passive = "passive",
        /// May interrupt.
        Active = "active",
        /// May interrupt, and the asker said it cannot wait.
        TimeSensitive = "time_sensitive",
    }
}

words! {
    /// How a question is answered.
    AnswerKind {
        /// One of the options.
        Choice = "choice",
        /// Several of the options.
        Multi = "multi",
        /// Free text.
        Text = "text",
        /// Approve or decline an action.
        Approval = "approval",
    }
}

words! {
    /// How an answer reaches the asker.
    AnswerPath {
        /// The client's own callback.
        Client = "client",
        /// The asker waits on the record and reads the answer.
        Mailbox = "mailbox",
        /// Keys typed into the session's terminal.
        Keys = "keys",
        /// A plugin's declared action.
        Action = "action",
        /// Vapor Browser, from a view of the page.
        Browser = "browser",
        /// The next prompt typed into the session.
        Prompt = "prompt",
        /// No safe way: the record offers only to open the session.
        None = "none",
    }
}

words! {
    /// Why a browser handoff asks for the person.
    Purpose {
        SignIn = "sign_in",
        Check = "check",
        Review = "review",
    }
}

words! {
    /// Where a record is in its lifecycle. A snooze is a time on an open or an
    /// acknowledged record, not a state.
    State {
        Open = "open",
        Acknowledged = "acknowledged",
        Resolved = "resolved",
    }
}

words! {
    /// Why a record resolved.
    Reason {
        /// A person answered through Vapor.
        Answered = "answered",
        /// The need went away without an answer through Vapor, as when the person
        /// answered in the terminal.
        Cleared = "cleared",
        /// Its request expired.
        Expired = "expired",
        /// The asker took it back, or its session ended.
        Withdrawn = "withdrawn",
        /// A newer turn or record replaced it.
        Superseded = "superseded",
    }
}

/// The ids an action may have: the Agent Client Protocol's permission options, then
/// Vapor's own. `open` and `view` never answer.
pub const ACTION_IDS: &[&str] = &[
    "allow_once",
    "allow_always",
    "reject_once",
    "reject_always",
    "approve",
    "decline",
    "choose",
    "choose_many",
    "reply",
    "dismiss",
    "open",
    "view",
];

/// Whether an action is an answer, rather than a way to look at the need.
pub fn answers(action: &str) -> bool {
    !matches!(action, "open" | "view")
}

/// Where a need came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    pub how: How,
    /// What produced it: `client`, `agent`, `terminal`, `screen`, `summary`, `browser`.
    pub signal: String,
}

/// How a question is answered, and the options when it offers any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub kind: AnswerKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

/// One action a request offers, and the surfaces that may give it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestAction {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub surfaces: Vec<String>,
}

/// What a needs-you notification asks and how it can be answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<Answer>,
    pub actions: Vec<RequestAction>,
    pub answer_path: AnswerPath,
    /// The plugin action an `action` answer path invokes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<Purpose>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<Timestamp>,
}

impl Request {
    /// A request that offers only to open the session.
    pub fn open_only() -> Self {
        Self {
            answer: None,
            actions: vec![RequestAction {
                id: "open".into(),
                label: "Open session".into(),
                surfaces: Vec::new(),
            }],
            answer_path: AnswerPath::None,
            answer_action: None,
            purpose: None,
            expires: None,
        }
    }

    fn offers(&self, id: &str) -> bool {
        self.actions.iter().any(|a| a.id == id)
    }
}

/// A span of a session's content, held as a reference. Its text is read from the
/// content on the host that has it, never copied here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuoteRef {
    pub event: String,
    pub piece: String,
    pub start: u64,
    pub end: u64,
    pub sha256: String,
}

/// The browser tab a handoff names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserTab {
    pub host: String,
    pub tab: String,
}

/// What a notification is about.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<QuoteRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_tab: Option<BrowserTab>,
}

/// Everything a report of a need says. A second report with the same key replaces
/// this, unless the record is declared and the report is not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Content {
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub need: Option<Need>,
    pub origin: Origin,
    pub urgency: Urgency,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<Request>,
    /// Items from one turn share a group, `<trail>/turn/<n>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default)]
    pub refs: Refs,
}

/// Validate the fields projected by a remotely mounted mailbox form with the same
/// scalar and request rules used when the complete local notification is admitted.
pub fn check_mailbox_form(
    title: &str,
    body: Option<&str>,
    detail: Option<&str>,
    session: Option<&str>,
    mission: Option<&str>,
    request: &Request,
) -> Result<(), String> {
    line(title, MAX_TITLE, "title")?;
    text(body, "body")?;
    text(detail, "detail")?;
    id(session, "refs.session")?;
    id(mission, "refs.mission")?;
    request.check()
}

impl Content {
    /// Whether the record counts toward the needs-you count while it is open.
    // spec[ref notification.count.same-everywhere+3]
    pub fn counts(&self) -> bool {
        self.kind == Kind::NeedsYou && self.urgency != Urgency::Passive
    }
}

/// A key: 1 to 256 bytes with no whitespace or control characters, in parts joined
/// by `/`, none of them empty.
pub fn check_key(key: &str) -> Result<(), String> {
    let ok = !key.is_empty()
        && key.len() <= MAX_KEY
        && !key.chars().any(|c| c.is_whitespace() || c.is_control())
        && key.split('/').all(|part| !part.is_empty());
    if ok {
        Ok(())
    } else {
        Err("key is 1 to 256 bytes in parts joined by /, with no spaces".into())
    }
}

fn line(text: &str, max: usize, what: &str) -> Result<(), String> {
    if text.trim().is_empty() || text.chars().count() > max || text.chars().any(char::is_control) {
        return Err(format!("{what} is 1 to {max} characters on one line"));
    }
    Ok(())
}

fn text(value: Option<&str>, what: &str) -> Result<(), String> {
    match value {
        Some(text)
            if text.chars().count() > MAX_BODY
                || text
                    .chars()
                    .any(|c| c.is_control() && c != '\n' && c != '\t') =>
        {
            Err(format!(
                "{what} is at most {MAX_BODY} characters, with no control characters but newlines and tabs"
            ))
        }
        _ => Ok(()),
    }
}

fn id(value: Option<&str>, what: &str) -> Result<(), String> {
    match value {
        Some(v)
            if v.is_empty()
                || v.len() > MAX_ID
                || v.chars().any(|c| c.is_whitespace() || c.is_control()) =>
        {
            Err(format!("{what} is 1 to {MAX_ID} bytes with no spaces"))
        }
        _ => Ok(()),
    }
}

impl Answer {
    fn check(&self) -> Result<(), String> {
        match self.kind {
            AnswerKind::Choice | AnswerKind::Multi => {
                if !(MIN_OPTIONS..=MAX_OPTIONS).contains(&self.options.len()) {
                    return Err(format!(
                        "a {} answer offers {MIN_OPTIONS} to {MAX_OPTIONS} options",
                        self.kind.as_str()
                    ));
                }
                for (i, option) in self.options.iter().enumerate() {
                    line(option, MAX_OPTION, "each option")?;
                    if self.options[..i].contains(option) {
                        return Err(format!("the option {option:?} is offered twice"));
                    }
                }
                Ok(())
            }
            AnswerKind::Text | AnswerKind::Approval if !self.options.is_empty() => {
                Err(format!("a {} answer offers no options", self.kind.as_str()))
            }
            _ => Ok(()),
        }
    }
}

impl Request {
    fn check(&self) -> Result<(), String> {
        if self.actions.is_empty() || self.actions.len() > MAX_ACTIONS {
            return Err(format!("a request offers 1 to {MAX_ACTIONS} actions"));
        }
        for (i, action) in self.actions.iter().enumerate() {
            if !ACTION_IDS.contains(&action.id.as_str()) {
                return Err(format!(
                    "unknown action {:?}; use one of {}",
                    action.id,
                    ACTION_IDS.join(", ")
                ));
            }
            if self.actions[..i].iter().any(|a| a.id == action.id) {
                return Err(format!("the action {} is offered twice", action.id));
            }
            line(&action.label, MAX_OPTION, "an action's label")?;
            for surface in &action.surfaces {
                id(Some(surface), "a surface")?;
            }
        }
        if let Some(answer) = &self.answer {
            answer.check()?;
        }
        if self.answer_path == AnswerPath::None && self.actions.iter().any(|a| answers(&a.id)) {
            return Err(
                "a request with no answer path offers only open and view: Vapor has no safe way to deliver an answer"
                    .into(),
            );
        }
        let needs = |action: &str, kinds: &[AnswerKind]| {
            !self.offers(action)
                || self
                    .answer
                    .as_ref()
                    .is_some_and(|answer| kinds.contains(&answer.kind))
        };
        if !needs("choose", &[AnswerKind::Choice]) || !needs("choose_many", &[AnswerKind::Multi]) {
            return Err(
                "choose goes with a choice answer and choose_many with a multi answer".into(),
            );
        }
        if (self.answer_path == AnswerPath::Action) != self.answer_action.is_some() {
            return Err(
                "answer_action names the plugin action exactly when answer_path is action".into(),
            );
        }
        id(self.answer_action.as_deref(), "answer_action")
    }
}

impl Content {
    /// Checks a record before the store keeps it, and says what is wrong.
    pub fn check(&self) -> Result<(), String> {
        line(&self.title, MAX_TITLE, "title")?;
        text(self.body.as_deref(), "body")?;
        text(self.detail.as_deref(), "detail")?;
        id(Some(&self.origin.signal), "origin.signal")?;
        id(self.group.as_deref(), "group")?;
        for (value, what) in [
            (self.refs.session.as_deref(), "refs.session"),
            (self.refs.mission.as_deref(), "refs.mission"),
            (self.refs.harness.as_deref(), "refs.harness"),
        ] {
            id(value, what)?;
        }
        if let Some(quote) = &self.refs.quote {
            for (value, what) in [
                (&quote.event, "refs.quote.event"),
                (&quote.piece, "refs.quote.piece"),
                (&quote.sha256, "refs.quote.sha256"),
            ] {
                id(Some(value), what)?;
            }
            if quote.start > quote.end {
                return Err("refs.quote starts after it ends".into());
            }
        }
        if let Some(tab) = &self.refs.browser_tab {
            id(Some(&tab.host), "refs.browser_tab.host")?;
            id(Some(&tab.tab), "refs.browser_tab.tab")?;
        }
        match (self.kind, self.need) {
            (Kind::NeedsYou, None) => return Err("a needs-you notification names its need".into()),
            (Kind::Report | Kind::Problem, Some(_)) => {
                return Err("only a needs-you notification names a need".into());
            }
            _ => {}
        }
        if self.kind != Kind::NeedsYou && self.request.is_some() {
            return Err("only a needs-you notification carries a request".into());
        }
        // Follow-ups are listed and never counted or delivered.
        // spec[impl needs-you.detected.followup-passive]
        if self.need == Some(Need::Followup) && self.urgency != Urgency::Passive {
            return Err("a followup is passive".into());
        }
        if let Some(request) = &self.request {
            request.check()?;
        }
        Ok(())
    }
}

/// An answer as a person gave it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Given {
    pub action: String,
    /// The option for `choose`, or the list of options for `choose_many`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    /// The typed answer for `reply`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl Given {
    /// Checks the answer against what the request offers.
    pub fn check(&self, request: &Request) -> Result<(), String> {
        if !answers(&self.action) {
            return Err(format!("{} does not answer a notification", self.action));
        }
        if !request.offers(&self.action) {
            return Err(format!("this notification does not offer {}", self.action));
        }
        let options = request
            .answer
            .as_ref()
            .map_or(&[][..], |answer| answer.options.as_slice());
        match (self.action.as_str(), &self.value, &self.text) {
            ("choose", Some(Value::String(choice)), None) if options.contains(choice) => Ok(()),
            ("choose", _, _) => Err("choose names one of the options as value".into()),
            ("choose_many", Some(Value::Array(list)), None)
                if !list.is_empty()
                    && list.iter().enumerate().all(|(i, item)| {
                        item.as_str()
                            .is_some_and(|s| options.iter().any(|o| o == s))
                            && !list[..i].contains(item)
                    }) =>
            {
                Ok(())
            }
            ("choose_many", _, _) => {
                Err("choose_many names one or more of the options, each once, as value".into())
            }
            ("reply", None, Some(text))
                if !text.trim().is_empty() && text.chars().count() <= MAX_TEXT =>
            {
                Ok(())
            }
            ("reply", _, _) => Err(format!("reply carries text of 1 to {MAX_TEXT} characters")),
            (_, None, None) => Ok(()),
            (action, _, _) => Err(format!("{action} carries no value or text")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn asked(path: AnswerPath, actions: &[&str], answer: Option<Answer>) -> Content {
        Content {
            kind: Kind::NeedsYou,
            need: Some(Need::Question),
            origin: Origin {
                how: How::Declared,
                signal: "agent".into(),
            },
            urgency: Urgency::Active,
            title: "Which database?".into(),
            body: None,
            detail: None,
            request: Some(Request {
                answer,
                actions: actions
                    .iter()
                    .map(|id| RequestAction {
                        id: (*id).into(),
                        label: (*id).into(),
                        surfaces: Vec::new(),
                    })
                    .collect(),
                answer_path: path,
                answer_action: None,
                purpose: None,
                expires: None,
            }),
            group: None,
            refs: Refs::default(),
        }
    }

    fn choice() -> Option<Answer> {
        Some(Answer {
            kind: AnswerKind::Choice,
            options: vec!["staging".into(), "production".into()],
        })
    }

    #[test]
    fn the_words_read_back_as_written() {
        for kind in Kind::ALL {
            assert_eq!(Kind::parse(kind.as_str()), Some(*kind));
            assert_eq!(json!(kind), json!(kind.as_str()));
        }
        for reason in Reason::ALL {
            assert_eq!(Reason::parse(reason.as_str()), Some(*reason));
        }
        assert_eq!(Need::parse("followup"), Some(Need::Followup));
        assert_eq!(How::parse("extracted"), Some(How::Extracted));
        assert_eq!(Kind::parse("needs-you"), None);
    }

    #[test]
    fn a_record_says_what_it_is_and_only_what_its_kind_allows() {
        let ok = asked(AnswerPath::Mailbox, &["choose", "reply", "open"], choice());
        ok.check().unwrap();
        let mut report = ok.clone();
        report.kind = Kind::Report;
        assert!(report.check().unwrap_err().contains("names a need"));
        report.need = None;
        assert!(report.check().unwrap_err().contains("carries a request"));
        report.request = None;
        report.check().unwrap();
        let mut needless = ok.clone();
        needless.need = None;
        assert!(needless.check().is_err());
        for title in ["", " ", "a\nb", &"x".repeat(201)] {
            let mut bad = ok.clone();
            bad.title = title.into();
            assert!(bad.check().is_err(), "{title:?}");
        }
        let mut loud = ok.clone();
        loud.need = Some(Need::Followup);
        assert!(loud.check().unwrap_err().contains("passive"));
        loud.urgency = Urgency::Passive;
        loud.check().unwrap();
        assert!(!loud.counts());
        assert!(ok.counts());
    }

    #[test]
    fn with_no_answer_path_a_record_offers_only_to_open() {
        asked(AnswerPath::None, &["open", "view"], None)
            .check()
            .unwrap();
        for action in ["allow_once", "reply", "dismiss"] {
            let err = asked(AnswerPath::None, &["open", action], None)
                .check()
                .unwrap_err();
            assert!(err.contains("only open"), "{action}: {err}");
        }
        assert_eq!(Request::open_only().answer_path, AnswerPath::None);
    }

    // spec[verify needs-you.item.answer-kind]
    #[test]
    fn an_answer_kind_carries_options_only_where_it_has_them() {
        let mut one = choice();
        one.as_mut().unwrap().options.truncate(1);
        assert!(
            asked(AnswerPath::Mailbox, &["choose"], one)
                .check()
                .is_err()
        );
        let twice = Some(Answer {
            kind: AnswerKind::Multi,
            options: vec!["a".into(), "a".into()],
        });
        assert!(
            asked(AnswerPath::Mailbox, &["choose_many"], twice)
                .check()
                .is_err()
        );
        let text = Some(Answer {
            kind: AnswerKind::Text,
            options: vec!["a".into()],
        });
        assert!(
            asked(AnswerPath::Mailbox, &["reply"], text)
                .check()
                .is_err()
        );
        // choose needs a choice answer to choose from.
        assert!(
            asked(AnswerPath::Mailbox, &["choose"], None)
                .check()
                .is_err()
        );
        assert!(
            asked(AnswerPath::Mailbox, &["explode"], None)
                .check()
                .is_err()
        );
        assert!(
            asked(AnswerPath::Mailbox, &["reply", "reply"], None)
                .check()
                .is_err()
        );
    }

    #[test]
    fn an_answer_must_be_one_the_request_offers() {
        let content = asked(AnswerPath::Mailbox, &["choose", "reply", "open"], choice());
        let request = content.request.as_ref().unwrap();
        let given = |action: &str, value: Option<Value>, text: Option<&str>| Given {
            action: action.into(),
            value,
            text: text.map(str::to_owned),
        };
        given("choose", Some(json!("staging")), None)
            .check(request)
            .unwrap();
        given("reply", None, Some("Use staging first"))
            .check(request)
            .unwrap();
        for (bad, why) in [
            (given("choose", Some(json!("qa")), None), "not an option"),
            (given("choose", None, None), "no choice"),
            (given("reply", None, Some(" ")), "empty text"),
            (given("open", None, None), "open is not an answer"),
            (given("allow_once", None, None), "not offered"),
        ] {
            assert!(bad.check(request).is_err(), "{why}");
        }
        let many = asked(
            AnswerPath::Mailbox,
            &["choose_many"],
            Some(Answer {
                kind: AnswerKind::Multi,
                options: vec!["a".into(), "b".into(), "c".into()],
            }),
        );
        let request = many.request.as_ref().unwrap();
        given("choose_many", Some(json!(["a", "c"])), None)
            .check(request)
            .unwrap();
        for value in [json!([]), json!(["a", "a"]), json!(["d"]), json!("a")] {
            assert!(
                given("choose_many", Some(value.clone()), None)
                    .check(request)
                    .is_err(),
                "{value}"
            );
        }
    }

    #[test]
    fn keys_are_parts_joined_by_slashes() {
        check_key("session/7c1e/pause/permission").unwrap();
        for bad in ["", "a//b", "/a", "a/", "a b", &"k".repeat(257)] {
            assert!(check_key(bad).is_err(), "{bad:?}");
        }
    }

    mod parsers {
        use super::*;
        use proptest::prelude::*;

        fn text_request(options: Vec<String>) -> Request {
            Request {
                answer: Some(Answer {
                    kind: AnswerKind::Multi,
                    options,
                }),
                ..asked(
                    AnswerPath::Mailbox,
                    &["choose", "choose_many", "reply", "dismiss"],
                    None,
                )
                .request
                .unwrap()
            }
        }

        proptest! {
            #![proptest_config(ProptestConfig {
                cases: 64,
                rng_seed: proptest::test_runner::RngSeed::Fixed(0x6b6579),
                ..ProptestConfig::default()
            })]
            // A key the checker accepts has no empty part, no space or control
            // character, and fits its bound; anything else is refused, never a panic.
            #[test]
            fn a_key_is_accepted_only_in_its_form(key in "\\PC{0,8}(/\\PC{0,8}){0,3}|.{0,300}") {
                let ok = check_key(&key).is_ok();
                let form = !key.is_empty()
                    && key.len() <= MAX_KEY
                    && !key.chars().any(|c| c.is_whitespace() || c.is_control())
                    && key.split('/').all(|p| !p.is_empty());
                prop_assert_eq!(ok, form);
            }

            // An answer the checker accepts names an action the request offers, and a
            // choice it accepts is among the options, each once.
            #[test]
            fn an_accepted_answer_is_one_the_request_offers(
                options in proptest::collection::vec("[a-c]{1,2}", 1..4),
                action in prop_oneof!["choose", "choose_many", "reply", "dismiss", "open", "frob"],
                picks in proptest::collection::vec("[a-d]{1,2}", 0..4),
                text in proptest::option::of(".{0,20}"),
            ) {
                let request = text_request(options.clone());
                let value = match action.as_str() {
                    "choose" => picks.first().map(|p| json!(p)),
                    "choose_many" => Some(json!(picks)),
                    _ => None,
                };
                let given = Given { action: action.clone(), value: value.clone(), text: text.clone() };
                if given.check(&request).is_ok() {
                    prop_assert!(request.offers(&action));
                    if let Some(Value::String(one)) = &value {
                        prop_assert!(options.contains(one));
                    }
                    if let Some(Value::Array(list)) = &value {
                        prop_assert!(!list.is_empty());
                        for (i, item) in list.iter().enumerate() {
                            prop_assert!(options.iter().any(|o| Some(o.as_str()) == item.as_str()));
                            prop_assert!(!list[..i].contains(item));
                        }
                    }
                    if action == "reply" {
                        prop_assert!(text.is_some_and(|t| !t.trim().is_empty()));
                    }
                }
            }

            // A record the checker accepts has a one-line title, a need exactly when
            // it waits on you, and a passive follow-up; anything else is refused.
            #[test]
            fn an_accepted_record_keeps_its_rules(
                title in ".{0,10}",
                body in proptest::option::of(".{0,10}"),
                kind in prop_oneof![Just(Kind::NeedsYou), Just(Kind::Report), Just(Kind::Problem)],
                need in proptest::option::of(prop_oneof![Just(Need::Question), Just(Need::Followup)]),
                urgency in prop_oneof![Just(Urgency::Passive), Just(Urgency::Active)],
                group in proptest::option::of(".{0,6}"),
            ) {
                let mut content = asked(AnswerPath::Mailbox, &["reply"], None);
                content.title = title.clone();
                content.body = body;
                content.kind = kind;
                content.need = need;
                content.urgency = urgency;
                content.group = group;
                if kind != Kind::NeedsYou {
                    content.request = None;
                }
                if content.check().is_ok() {
                    prop_assert!(!title.trim().is_empty() && !title.chars().any(char::is_control));
                    prop_assert_eq!(need.is_some(), kind == Kind::NeedsYou);
                    if need == Some(Need::Followup) {
                        prop_assert_eq!(urgency, Urgency::Passive);
                    }
                }
            }
        }
    }
}
