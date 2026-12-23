// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What Vapor knows about a login besides its limits: the details the local host verified with a
//! provider, and whether it shares the person's instructions, tools, and sessions.

use crate::{AccountReadiness, AccountRecord};
use serde_json::json;

pub const NATIVE_LOGIN: &str = "vapor-native-login";

/// The facet that holds a login's [`Sharing`].
pub const SHARING: &str = "vapor-sharing";

/// Where a login's sharing names the folder whose files it uses. Up to 0.8.1 the name was
/// [`EARLIER`]. A session that such a version started goes on with that version's code until it
/// is idle. At a limit it would give the next login the first one's files again, also in place of
/// settings that the login keeps. It doesn't know this name, and leaves the files alone.
const USES: &str = "uses";
const EARLIER: &str = "from";

/// The facet of a session that has to start on one login, with the login's ID. Later moves
/// follow the usual rules.
pub const FIRST_LOGIN: &str = "vapor.first_login";

/// Whether a login is only another account of the person, or stands alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sharing<'a> {
    /// Nobody has decided. It has files of its own, and sessions move to it and away.
    Undecided,
    /// It uses the instructions and tools in this folder, which belongs to the person's first
    /// login of the client. Sessions move to it and away.
    With(&'a str),
    /// The person keeps its own files. Sessions move to it and away.
    Kept,
    /// It has files of its own, and no session comes or leaves by itself.
    Separate,
}

/// Restrict login names to a single address that fits on one line of terminal output.
pub fn login_address(raw: &str) -> Option<&str> {
    let address = raw.trim();
    let (name, domain) = address.split_once('@')?;
    (!name.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && address.len() <= 254
        && address.bytes().all(|b| b.is_ascii_graphic()))
    .then_some(address)
}

/// Provider plan codes can be absent and must never contain terminal commands.
pub fn login_plan_code(raw: &str) -> Option<&str> {
    let code = raw.trim();
    (!code.is_empty()
        && code.len() < 80
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" -_.()".contains(&b)))
    .then_some(code)
}

impl AccountRecord {
    /// The verified email is an aid to recognition. Commands address the harness by ID.
    pub fn login_email(&self) -> Option<&str> {
        if self.readiness == AccountReadiness::SignedOut {
            return None;
        }
        self.last_email()
    }

    /// The address of the last sign-in, also while the login is signed out.
    pub fn last_email(&self) -> Option<&str> {
        login_address(self.facets.get(NATIVE_LOGIN)?.get("email")?.as_str()?)
    }

    pub fn display_name(&self) -> &str {
        self.login_email().unwrap_or(&self.label)
    }

    pub fn login_plan(&self) -> Option<&str> {
        self.login_email()?;
        let code = login_plan_code(self.facets.get(NATIVE_LOGIN)?.get("plan")?.as_str()?)?;
        Some(match code.to_ascii_lowercase().as_str() {
            "free" => "Free",
            "go" => "Go",
            "plus" => "Plus",
            "pro" => "Pro",
            "prolite" | "pro_lite" => "Pro Lite",
            "promax" | "pro_max" => "Pro Max",
            "pro_plus" => "Pro Plus",
            "max" => "Max",
            "max_5x" => "Max 5x",
            "max_20x" => "Max 20x",
            "team" => "Team",
            "business" => "Business",
            "enterprise" => "Enterprise",
            "edu" => "Edu",
            _ => code,
        })
    }

    /// Other local enrollments with the same provider-confirmed subscription identity.
    pub fn same_login_as(&self) -> impl Iterator<Item = &str> {
        self.login_email()
            .and_then(|_| {
                self.facets
                    .get(NATIVE_LOGIN)?
                    .get("same_login_as")?
                    .as_array()
            })
            .into_iter()
            .flatten()
            .filter_map(|id| id.as_str())
            .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_graphic()))
    }

    pub fn sharing(&self) -> Sharing<'_> {
        let Some(saved) = self.facets.get(SHARING) else {
            return Sharing::Undecided;
        };
        match saved["mode"].as_str() {
            Some("shared") => self.shared_with().map_or(Sharing::Undecided, Sharing::With),
            Some("kept") => Sharing::Kept,
            // A later version can have a word that this one doesn't know. A session that stays
            // where it is does no harm, and one that crosses can.
            _ => Sharing::Separate,
        }
    }

    /// The folder whose files it uses, or used last. The links there stay until no session runs
    /// on the login.
    pub fn shared_with(&self) -> Option<&str> {
        let saved = self.facets.get(SHARING)?;
        // This version takes the earlier name away. Where it is there, it was written last.
        let folder = saved.get(EARLIER).or_else(|| saved.get(USES))?.as_str()?;
        (!folder.is_empty()).then_some(folder)
    }

    /// Whether a version up to 0.8.1 wrote down whose files this login uses.
    pub fn has_earlier_sharing(&self) -> bool {
        let saved = self.facets.get(SHARING);
        saved.is_some_and(|saved| saved.get(EARLIER).is_some())
    }

    /// Changes only what this version knows, so that a later one finds the rest again.
    pub fn set_sharing(&mut self, sharing: Sharing<'_>) {
        let (mode, folder) = match sharing {
            Sharing::Undecided => {
                self.facets.remove(SHARING);
                return;
            }
            Sharing::With(folder) => ("shared", Some(folder)),
            Sharing::Kept => ("kept", self.shared_with()),
            Sharing::Separate => ("separate", self.shared_with()),
        };
        let folder = folder.map(str::to_owned);
        let mut saved = match self.facets.remove(SHARING) {
            Some(serde_json::Value::Object(saved)) => saved,
            _ => Default::default(),
        };
        saved.insert("mode".into(), mode.into());
        saved.remove(EARLIER);
        if let Some(folder) = folder {
            saved.insert(USES.into(), folder.into());
        }
        self.facets.insert(SHARING.into(), json!(saved));
    }

    /// An edit of a login can come from a view that is minutes old, such as the one that a
    /// sign-in began with. What is saved about sharing wins.
    pub fn keep_sharing_of(&mut self, saved: &AccountRecord) {
        self.facets.remove(SHARING);
        if let Some(sharing) = saved.facets.get(SHARING) {
            self.facets.insert(SHARING.into(), sharing.clone());
        }
    }

    pub fn is_separate(&self) -> bool {
        self.sharing() == Sharing::Separate
    }

    /// Whether a session may come here by itself. `own` is the login it runs on or ran on last,
    /// `None` for a new session. The person can always choose a separate login.
    pub fn takes_session_from(&self, own: Option<&AccountRecord>) -> bool {
        match own {
            Some(own) if own.id == self.id => true,
            own => !self.is_separate() && !own.is_some_and(AccountRecord::is_separate),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_or_a_terminal_escape_is_not_a_login() {
        for bad in [
            "",
            "@invalid",
            "work@",
            "a@b@c",
            "a b@c",
            "a\n@b",
            "a@b\x1b[2J",
        ] {
            assert_eq!(login_address(bad), None);
        }
        assert_eq!(login_address(" User@work.test "), Some("User@work.test"));
    }

    fn login(id: &str, sharing: Option<serde_json::Value>) -> AccountRecord {
        let facets = sharing.map_or(json!({}), |saved| json!({ SHARING: saved }));
        let login = json!({
            "id": id, "label": id, "provider": "claude", "readiness": "ready", "facets": facets,
            "active_sessions": 0, "active_frontier_sessions": 0, "supports_images": true,
        });
        serde_json::from_value(login).unwrap()
    }

    #[test]
    fn sessions_move_between_logins_until_the_person_keeps_one_separate() {
        let first = login("claude:a", None);
        let shared = json!({"mode": "shared", "from": "/Users/dev/.claude"});
        let shared = login("claude:b", Some(shared));
        let kept = login("claude:c", Some(json!({"mode": "kept"})));
        let separate = login("claude:d", Some(json!({"mode": "separate"})));
        assert_eq!(first.sharing(), Sharing::Undecided);
        assert_eq!(shared.sharing(), Sharing::With("/Users/dev/.claude"));
        assert_eq!(kept.sharing(), Sharing::Kept);
        assert_eq!(separate.sharing(), Sharing::Separate);

        for login in [&first, &shared, &kept] {
            assert!(login.takes_session_from(None));
            for own in [&first, &shared, &kept] {
                assert!(login.takes_session_from(Some(own)));
            }
            assert!(!login.takes_session_from(Some(&separate)));
            assert!(!separate.takes_session_from(Some(login)));
        }
        assert!(!separate.takes_session_from(None));
        assert!(separate.takes_session_from(Some(&separate)));
    }

    #[test]
    fn a_later_versions_choice_survives_and_never_lets_a_session_cross() {
        let later = json!({"mode": "team", "team": {"name": "work"}});
        let mut later = login("claude:a", Some(later));
        let first = login("claude:b", None);
        assert!(!later.takes_session_from(Some(&first)));
        assert!(!first.takes_session_from(Some(&later)));

        later.set_sharing(Sharing::With("/Users/dev/.claude"));
        later.set_sharing(Sharing::Separate);
        let text = serde_json::to_string(&later).unwrap();
        let again: AccountRecord = serde_json::from_str(&text).unwrap();
        let from = "/Users/dev/.claude";
        let saved = json!({"mode": "separate", "uses": from, "team": {"name": "work"}});
        assert_eq!(again.facets[SHARING], saved);
        assert_eq!(again.shared_with(), Some(from));
        // Without its folder, "shared" decides nothing.
        let broken = login("claude:c", Some(json!({"mode": "shared"})));
        assert_eq!(broken.sharing(), Sharing::Undecided);
    }

    #[test]
    fn an_earlier_version_does_not_find_the_folder_and_this_one_finds_what_it_wrote() {
        let (old, new) = ("/Users/dev/.claude", "/Users/dev/work");
        let mut login = login("claude:b", Some(json!({"mode": "shared", "from": old})));
        assert_eq!(login.sharing(), Sharing::With(old));
        assert!(login.has_earlier_sharing());
        login.set_sharing(Sharing::With(old));
        assert_eq!(
            login.facets[SHARING],
            json!({"mode": "shared", "uses": old})
        );
        assert_eq!(login.sharing(), Sharing::With(old));
        assert!(!login.has_earlier_sharing());
        // The person went back to 0.8.1, chose again there, and came back.
        login.facets.get_mut(SHARING).unwrap()["from"] = json!(new);
        assert_eq!(login.sharing(), Sharing::With(new));
        login.set_sharing(Sharing::Kept);
        assert_eq!(login.shared_with(), Some(new));
        assert!(!login.has_earlier_sharing());
    }

    #[test]
    fn an_old_view_of_a_login_never_undoes_what_the_person_chose_since() {
        let mut before = login("claude:a", None);
        before.set_sharing(Sharing::With("/Users/dev/.claude"));
        let mut chosen = before.clone();
        chosen.set_sharing(Sharing::Separate);
        before.keep_sharing_of(&chosen);
        assert_eq!(before.sharing(), Sharing::Separate);
        before.keep_sharing_of(&login("claude:a", None));
        assert_eq!(before.sharing(), Sharing::Undecided);
    }
}
