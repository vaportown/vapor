// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A fresh client command and the preview of its subscription use the same choice.
//! Neither can choose a paid connection.

use crate::client::{self, VaporClient};
use serde::{Serialize, Serializer, ser::SerializeStruct};
use std::path::{Path, PathBuf};
use vapor_proto::dispatch::Started;
use vapor_proto::home::{Client, Effort, Family, Home, Personal, Room};
use vapor_proto::settings::Quality;
use vapor_providers::defaults::{self, model_name};

pub(super) async fn start(
    daemon: &VaporClient,
    client: Client,
) -> Result<Option<(PathBuf, Started)>, String> {
    if client::in_a_session() {
        // Preserve the native options of commands that an agent runs.
        return Ok(None);
    }
    let path = vapor_os::paths::local_client_home().ok_or("Set HOME to your home folder.")?;
    let board = super::settings::model_board(daemon).await;
    let models = Models::read(&path, board.as_deref());
    Ok(models
        .for_client(client)
        .start()?
        .map(|start| (path, start)))
}

#[derive(Default)]
pub(super) struct Models<'a> {
    saved: Personal,
    board: Option<&'a Home>,
}

impl<'a> Models<'a> {
    pub(super) fn read(path: &Path, board: Option<&'a Home>) -> Self {
        // Read after the feed. An edit while waiting must not start a stale choice.
        let saved = match defaults::read(path) {
            Ok(value) => value.unwrap_or_default(),
            Err(why) => Personal {
                error: Some(why),
                ..Personal::default()
            },
        };
        // An interrupted import can leave another client's valid, older
        // preferences available only in the daemon until the next restart.
        let saved = match board {
            Some(home)
                if saved.error.is_none() && saved.revision == home.choices.personal.revision =>
            {
                home.choices.personal.clone()
            }
            _ => saved,
        };
        Self { saved, board }
    }

    pub(super) fn preview(&self, client: Client) -> Subscription {
        let mut subscription = self.for_client(client);
        // Inspecting the folder must not read the person's private login list
        // to determine whether the shell's profile uses a separate login.
        if crate::onboarding::logins::shell_profile(client).is_some() {
            subscription.offer = Offer::Unverified;
        }
        subscription
    }

    pub(super) fn for_client(&self, client: Client) -> Subscription {
        let preferred = self
            .saved
            .models
            .iter()
            .copied()
            .find(|f| f.client() == client);
        let saved_effort = self
            .saved
            .efforts
            .iter()
            .find_map(|(family, effort)| (Some(*family) == preferred).then_some(*effort));
        Subscription {
            preferred,
            saved_effort,
            default_effort: self.saved.quality,
            offer: self.offer(client, preferred),
        }
    }

    fn offer(&self, client: Client, preferred: Option<Family>) -> Offer {
        if let Some(why) = self
            .saved
            .error
            .as_ref()
            .or_else(|| self.saved.problems.get(&client))
        {
            return Offer::Invalid(why.clone());
        }
        let Some(home) = self.board else {
            return Offer::Unverified;
        };
        if home.choices.personal.revision != self.saved.revision
            || home.choices.personal.error.is_some()
            || home.choices.personal.problems.contains_key(&client)
            || home.choices.connections_invalid
            || home.choices.connection_policy.connections_only
        {
            return Offer::Changed;
        }
        let Some(row) = home
            .models
            .iter()
            .find(|row| row.client == client && !row.models.is_empty())
        else {
            return Offer::NoLogin;
        };
        let Some(choice) = vapor_home::picker::client_start(home, client) else {
            // A row with only opt-in models cannot choose one for the person.
            return Offer::Unavailable(None);
        };
        let room = row
            .models
            .iter()
            .find(|model| model.family == choice.family)
            .map(|m| m.room);
        match room {
            Some(Room::Ready) if preferred.is_some_and(|model| model != choice.family) => {
                Offer::Unavailable(Some(choice))
            }
            Some(Room::Ready) => Offer::Ready(choice),
            Some(Room::UsedUp { .. }) => Offer::UsedUp,
            _ => Offer::NoLogin,
        }
    }
}

enum Offer {
    Ready(Started),
    Unverified,
    Changed,
    Invalid(String),
    Unavailable(Option<Started>),
    UsedUp,
    NoLogin,
}

pub(super) struct Subscription {
    preferred: Option<Family>,
    saved_effort: Option<Effort>,
    default_effort: Option<Quality>,
    offer: Offer,
}

// Keep the feed, account names, configuration diagnostics, and revisions out of JSON.
impl Serialize for Subscription {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (reason, available) = match &self.offer {
            Offer::Ready(choice) => ("ready", Some(choice)),
            Offer::Unverified => ("unverified", None),
            Offer::Changed => ("changed", None),
            Offer::Invalid(_) => ("invalid", None),
            Offer::Unavailable(choice) => ("unavailable", choice.as_ref()),
            Offer::UsedUp => ("used_up", None),
            Offer::NoLogin => ("no_login", None),
        };
        let mut fields = serializer.serialize_struct("Subscription", 7)?;
        let source = if self.preferred.is_some() {
            "saved"
        } else {
            "automatic"
        };
        fields.serialize_field("source", source)?;
        fields.serialize_field("preferred_model", &self.preferred.map(model_name))?;
        fields.serialize_field("available_model", &available.map(|s| model_name(s.family)))?;
        fields.serialize_field("saved_effort", &self.saved_effort)?;
        fields.serialize_field("default_effort", &self.default_effort)?;
        fields.serialize_field("available_effort", &available.and_then(Started::word))?;
        fields.serialize_field("reason", reason)?;
        fields.end()
    }
}

impl Subscription {
    pub(super) fn description(&self) -> String {
        let name = self.preferred.map_or("Automatic", Family::name);
        match &self.offer {
            Offer::Ready(choice) if self.preferred.is_some() => {
                format!("{} · Saved", choice.words())
            }
            Offer::Ready(choice) => format!("{} · Automatic", choice.words()),
            Offer::Unverified => {
                let effort = self
                    .saved_effort
                    .map(Effort::name)
                    .or_else(|| self.default_effort.map(Quality::label));
                match effort {
                    Some(effort) => format!("{name} · {effort} · Availability unknown"),
                    None => format!("{name} · Availability unknown"),
                }
            }
            Offer::Invalid(why) => why.clone(),
            Offer::Changed => "Defaults changed. Review them with `vapor connections here`.".into(),
            Offer::Unavailable(None) => format!("{name} unavailable. Choose a model in Home."),
            Offer::Unavailable(Some(choice)) => {
                format!("{name} unavailable. Review {} in Home.", choice.words())
            }
            Offer::UsedUp => format!("{name} · No login has room."),
            Offer::NoLogin => format!("{name} · No eligible login."),
        }
    }

    fn start(self) -> Result<Option<Started>, String> {
        match self.offer {
            Offer::Ready(choice) => Ok(Some(choice)),
            // Without a saved family, the wrapper can also guide a first sign-in offline.
            Offer::Unverified | Offer::NoLogin if self.preferred.is_none() => Ok(None),
            Offer::Unverified => Err(format!(
                "{}. Run `vapor daemon start` and try again.",
                self.description()
            )),
            Offer::UsedUp | Offer::NoLogin => Err(format!(
                "{} Run `vapor` to review your logins and models.",
                self.description()
            )),
            _ => Err(self.description()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [prompt.default] [sessions.by-hand]
    #[test]
    fn the_three_client_commands_keep_independent_models_and_efforts() {
        use Family::{Astra, Carbon, Fable, Neon, Opus, Sol, Sonnet};
        for models in [
            [Astra, Opus, Neon],
            [Sol, Sonnet, Neon],
            [Astra, Fable, Carbon],
        ] {
            let mut home = vapor_home::sample::quiet();
            for model in home.models.iter_mut().flat_map(|row| &mut row.models) {
                model.room = Room::Ready;
            }
            home.choices.default.effort = None;
            home.choices.quality = Quality::Balanced;
            home.choices.models = models.to_vec();
            home.choices.efforts = vec![(Astra, Effort::High)];
            home.choices.personal.models = models.to_vec();
            let choices = Models {
                saved: home.choices.personal.clone(),
                board: Some(&home),
            };
            for model in models {
                let client = model.client();
                let chosen = choices.for_client(client).start().unwrap().unwrap();
                assert_eq!(
                    chosen,
                    vapor_home::picker::client_start(&home, client).unwrap()
                );
                assert_eq!(chosen.family, model);
                assert_eq!(
                    chosen.word(),
                    Some(if model == Astra {
                        Effort::High
                    } else {
                        Effort::Medium
                    })
                );
            }
        }
    }

    // [sessions.by-hand] [prompt.default]
    #[test]
    fn a_saved_subscription_can_never_start_a_different_family_without_review() {
        let mut home = vapor_home::sample::quiet();
        home.choices.personal.models = vec![Family::Sonnet];
        home.choices.models = home.choices.personal.models.clone();
        home.models[0]
            .models
            .retain(|model| model.family != Family::Sonnet);
        let saved = home.choices.personal.clone();
        let plan = |board: Option<&Home>| {
            Models {
                saved: saved.clone(),
                board,
            }
            .for_client(Client::Claude)
        };
        let missing = plan(Some(&home));
        let report = serde_json::to_value(&missing).unwrap();
        assert_eq!(report["preferred_model"], "sonnet");
        assert_eq!(report["available_model"], "opus");
        assert_eq!(report["reason"], "unavailable");
        let why = missing.start().unwrap_err();
        assert!(why.contains("Sonnet") && why.contains("Opus"));
        home.models[0]
            .models
            .retain(|model| model.family == Family::Fable);
        assert!(plan(Some(&home)).start().is_err());
        home.choices.personal.revision = "different".into();
        assert!(matches!(plan(Some(&home)).offer, Offer::Changed));
        assert!(plan(None).start().unwrap_err().contains("Sonnet"));
        assert!(
            Models::default()
                .for_client(Client::Claude)
                .start()
                .unwrap()
                .is_none()
        );
    }

    // [sessions.by-hand] The wrapper explains how to add a first login.
    #[test]
    fn setup_and_native_starts_stay_available_until_a_family_is_saved() {
        let home = Home::empty();
        let mut choices = Models {
            saved: Personal::default(),
            board: Some(&home),
        };
        for client in [Client::Codex, Client::Claude, Client::Antigravity] {
            assert!(choices.for_client(client).start().unwrap().is_none());
        }
        choices.saved.quality = Some(Quality::Balanced);
        choices.board = None;
        let plan = choices.for_client(Client::Codex);
        let value = serde_json::to_value(&plan).unwrap();
        assert_eq!(value["default_effort"], "balanced");
        assert!(value["available_effort"].is_null());
        assert!(plan.start().unwrap().is_none());
        choices.saved.models.push(Family::Sol);
        choices.saved.efforts.push((Family::Sol, Effort::High));
        let offline = choices.for_client(Client::Codex);
        let value = serde_json::to_value(&offline).unwrap();
        assert_eq!(value["saved_effort"], "high");
        assert!(value["available_effort"].is_null() && offline.description().contains("high"));
        assert!(offline.start().is_err());
        choices.board = Some(&home);
        assert!(choices.for_client(Client::Codex).start().is_err());
    }

    // [prompt.default] [sessions.by-hand]
    #[test]
    fn automatic_never_starts_fable_and_a_limit_never_changes_a_saved_model() {
        let mut home = vapor_home::sample::quiet();
        home.models[0].models.retain(|m| m.family == Family::Fable);
        let auto = Models {
            saved: Personal::default(),
            board: Some(&home),
        };
        let only_fable = auto.for_client(Client::Claude);
        assert!(only_fable.start().is_err());
        home.choices.personal.models = vec![Family::Carbon];
        home.choices.models = home.choices.personal.models.clone();
        let saved = Models {
            saved: home.choices.personal.clone(),
            board: Some(&home),
        };
        let blocked = saved.for_client(Client::Antigravity);
        let value = serde_json::to_value(&blocked).unwrap();
        assert_eq!(value["reason"], "used_up");
        assert!(value["available_model"].is_null());
        assert!(blocked.start().unwrap_err().contains("Carbon"));
    }
}
