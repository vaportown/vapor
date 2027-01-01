// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! This menu changes a draft. It never remembers a default, selects a payer,
//! runs a command, or starts a session. Values are resolved by Home.
use super::*;
use vapor_proto::home::{Effort, LoginState, Room};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Change {
    Model(Family),
    Effort(Effort),
    Folder(String),
    Login(Option<String>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Destination {
    group: &'static str,
    label: String,
    selected: bool,
    // These participate in frame equality. The native host sees only the
    // labels, never an editable operation or a login identifier.
    #[serde(skip)]
    change: Change,
    #[serde(skip)]
    choice: Choice,
}

impl Change {
    fn apply(&self, pick: &mut Pick, home: &Home) {
        match self {
            Self::Model(family) => pick.take(&Word::Target(Target::Model(*family)), home),
            Self::Effort(level) => pick.take(&Word::Effort(*level), home),
            Self::Folder(path) => pick.take(&Word::Folder(path.clone()), home),
            Self::Login(id) => pick.login.clone_from(id),
        }
    }
}

impl Prompt {
    fn can_pick_destination(&self, home: &Home) -> bool {
        self.desktop_prompt().is_some()
            && !picker::restricted(home)
            && !self.pick.unselected(home)
            && self.pick.project(home).is_none()
            && self.pick.instead(home).is_none()
            && self.field.session().is_none()
            && self.asked(home).is_none()
            && names::typing(&self.field).is_none()
            && self.unknown(&self.field, &self.pick, home).is_none()
            && self.lit(home).is_none()
    }

    fn preview(&self, change: &Change, home: &Home, cx: &Cx) -> Option<Choice> {
        let mut pick = self.pick.clone();
        change.apply(&mut pick, home);
        let choice = pick.wanted(home);
        let Target::Model(family) = choice.target else {
            return None;
        };
        let model = picker::find(home, family)?;
        if Cost::for_family(family) != Cost::Included
            || model.cost() != Cost::Included
            || model.room != Room::Ready
            || pick.instead(home).is_some()
            || picker::needs_connection(&choice, home)
            || picker::refusal(&pick, home, cx).is_some()
        {
            return None;
        }
        match change {
            Change::Model(expected) if *expected != family => return None,
            Change::Login(id) if choice.login != *id => return None,
            Change::Effort(Effort::Ultra) if !choice.ultra => return None,
            Change::Effort(level) if *level != Effort::Ultra && Some(*level) != choice.effort => {
                return None;
            }
            Change::Folder(folder) if choice.folder.as_ref() != Some(folder) => return None,
            _ => (),
        }
        Some(choice)
    }

    pub(super) fn destinations(&self, home: &Home, cx: &Cx) -> Vec<Destination> {
        let mut result = Vec::new();
        if !self.can_pick_destination(home) {
            return result;
        }
        let current = self.pick.wanted(home);
        let mut offer = |group, label: String, selected, change| {
            if !label.trim().is_empty()
                && !label.chars().any(char::is_control)
                && let Some(choice) = self.preview(&change, home, cx)
            {
                result.push(Destination {
                    group,
                    label,
                    selected,
                    change,
                    choice,
                });
            }
        };
        for model in picker::models(home) {
            let family = model.family;
            let name = format!("{} · {}", family.client().name(), model.name());
            offer(
                "Model",
                name,
                current.target == Target::Model(family),
                Change::Model(family),
            );
        }
        if let Target::Model(family) = current.target
            && let Some(model) = picker::find(home, family)
        {
            for &level in &model.efforts {
                let selected = if level == Effort::Ultra {
                    current.ultra
                } else {
                    current.effort == Some(level)
                };
                offer(
                    "Effort",
                    level.name().into(),
                    selected,
                    Change::Effort(level),
                );
            }
            offer(
                "Login",
                "Automatic".into(),
                current.login.is_none(),
                Change::Login(None),
            );
            for id in model.order_for(current.effort, current.ultra) {
                if let Some(login) = home
                    .usage
                    .logins
                    .iter()
                    .find(|l| l.client == family.client() && l.id == *id)
                    && login.state == LoginState::Ready
                {
                    let selected = current.login.as_ref() == Some(id);
                    let label = if login.code.is_empty() {
                        login.name.clone()
                    } else {
                        format!("{} · {}", login.name, login.code)
                    };
                    offer("Login", label, selected, Change::Login(Some(id.clone())));
                }
            }
        }
        for path in &home.choices.folders {
            if std::path::Path::new(path).is_absolute() {
                offer(
                    "Folder",
                    path.clone(),
                    current.folder.as_ref() == Some(path),
                    Change::Folder(path.clone()),
                );
            }
        }
        result
    }

    pub(super) fn apply_destination(&mut self, item: &Destination, home: &Home, cx: &Cx) -> bool {
        if !self.can_pick_destination(home)
            || self.preview(&item.change, home, cx).as_ref() != Some(&item.choice)
        {
            return false;
        }
        item.change.apply(&mut self.pick, home);
        self.paid.clear();
        self.files = None;
        true
    }
}
