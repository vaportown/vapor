// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Which effort, model, and folder a choice means.
//!
//! The screen shows what these functions say and the daemon starts it, so the choice line
//! never promises something else.

use crate::mission_routing::release_parts;
use vapor_proto::home::{Choice, Choices, Client, Effort, Family, Target};

/// Every model starts here until the person makes another level its default.
pub const USUAL: Effort = Effort::High;
/// More than the board shows, because some of them may be the default or gone by then.
const RECENT: usize = 8;
pub const FOLDERS: usize = 40;

/// The level that a model runs at when the person wants `want`: that one, or the next lower
/// one that it offers. A model that offers no levels sets its own.
pub fn fit(offered: &[Effort], want: Effort) -> Option<Effort> {
    let lower = offered.iter().filter(|e| **e <= want).max();
    lower.or_else(|| offered.iter().min()).copied()
}

/// One level up, and from the highest back to the lowest.
pub fn raise(offered: &[Effort], from: Effort) -> Option<Effort> {
    let higher = offered.iter().filter(|e| **e > from).min();
    higher.or_else(|| offered.iter().min()).copied()
}

/// The level that a model starts with until the person picks one.
pub fn usual(choices: &Choices, family: Family) -> Effort {
    let default = &choices.default;
    if default.target == Target::Model(family)
        && let Some(effort) = default.effort
    {
        return effort;
    }
    let own = choices.efforts.iter().find(|(f, _)| *f == family);
    own.map_or(USUAL, |(_, effort)| *effort)
}

/// The model that a client's name picks.
pub fn first_model(choices: &Choices, client: Client) -> Family {
    let chosen = choices.models.iter().find(|f| f.client() == client);
    chosen.copied().unwrap_or(match client {
        Client::Claude => Family::Opus,
        Client::Codex => Family::Sol,
        Client::Antigravity => Family::Neon,
        Client::OpenCode => Family::DeepSeek,
    })
}

/// The same model or mission at the same level. The folder doesn't count.
pub fn same(a: &Choice, b: &Choice) -> bool {
    a.target == b.target && a.effort == b.effort
}

/// Makes a choice the default: its client, its model for that client, and its effort for
/// that model. The folder stays the one used last.
pub fn make_default(choices: &mut Choices, choice: &Choice) {
    // The effort of the old default belongs to its model from here on.
    if let (Target::Model(family), Some(effort)) = (choices.default.target, choices.default.effort)
    {
        set_effort(choices, family, effort);
    }
    if let Target::Model(family) = choice.target {
        choices.models.retain(|f| f.client() != family.client());
        choices.models.push(family);
        choices.models.sort_unstable();
        if let Some(effort) = choice.effort {
            set_effort(choices, family, effort);
        }
    }
    choices.default = Choice {
        folder: None,
        ..choice.clone()
    };
}

fn set_effort(choices: &mut Choices, family: Family, effort: Effort) {
    choices.efforts.retain(|(f, _)| *f != family);
    if effort != USUAL {
        choices.efforts.push((family, effort));
        choices.efforts.sort_unstable();
    }
}

/// Puts what was started at the front of the recent choices, and its folder at the front of
/// the folders.
pub fn remember(choices: &mut Choices, choice: &Choice) {
    choices.recent.retain(|c| !same(c, choice));
    choices.recent.insert(
        0,
        Choice {
            folder: None,
            ..choice.clone()
        },
    );
    choices.recent.truncate(RECENT);
    if let Some(folder) = &choice.folder {
        choices.folders.retain(|f| f != folder);
        choices.folders.insert(0, folder.clone());
        choices.folders.truncate(FOLDERS);
    }
}

/// The family that an exact model belongs to, and its version for comparing two of them.
///
/// Antigravity serves Helium as `gemini-helium`, with no version. A name without one is
/// older than any name with one. Hydrogen is another model, so it is never Helium.
pub fn release(id: &str) -> Option<(Family, Vec<u32>)> {
    let (maker, name, version) = release_parts(id)?;
    let client = match maker {
        "claude" => Client::Claude,
        "gpt" => Client::Codex,
        "gemini" => Client::Antigravity,
        _ => return None,
    };
    Family::ALL
        .into_iter()
        .find(|f| f.client() == client && f.name().eq_ignore_ascii_case(name))
        .map(|f| (f, version))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use vapor_proto::home::Home;

    fn model(family: Family, effort: Effort) -> Choice {
        Choice {
            target: Target::Model(family),
            effort: Some(effort),
            folder: None,
        }
    }

    #[test]
    fn a_level_the_model_lacks_becomes_the_next_lower_one() {
        use Effort::*;
        let opus = [Low, Medium, High, Xhigh, Max];
        assert_eq!(fit(&opus, Ultra), Some(Max));
        assert_eq!(fit(&opus, Persistent), Some(Xhigh));
        assert_eq!(fit(&opus, Medium), Some(Medium));
        assert_eq!(fit(&[Medium, High], Low), Some(Medium), "nothing is lower");
        assert_eq!(fit(&[], High), None, "the model sets its own");
    }

    #[test]
    fn raising_goes_through_every_level_and_wraps() {
        use Effort::*;
        let opus = [Low, Medium, High, Xhigh, Max];
        let mut at = High;
        let seen = [0; 5].map(|_| {
            at = raise(&opus, at).unwrap();
            at
        });
        assert_eq!(seen, [Xhigh, Max, Low, Medium, High]);
        assert_eq!(raise(&[], High), None);
    }

    #[test]
    fn a_default_covers_the_client_the_model_and_the_effort() {
        let mut choices = Home::empty().choices;
        assert_eq!(usual(&choices, Family::Opus), Effort::High);
        assert_eq!(first_model(&choices, Client::Codex), Family::Sol);

        make_default(&mut choices, &model(Family::Astra, Effort::Persistent));
        assert_eq!(choices.default, model(Family::Astra, Effort::Persistent));
        assert_eq!(first_model(&choices, Client::Codex), Family::Astra);
        assert_eq!(first_model(&choices, Client::Claude), Family::Opus);
        assert_eq!(usual(&choices, Family::Astra), Effort::Persistent);
        assert_eq!(usual(&choices, Family::Sol), Effort::High);

        // Going back keeps the effort that Astra was given.
        make_default(&mut choices, &model(Family::Opus, Effort::Max));
        assert_eq!(usual(&choices, Family::Astra), Effort::Persistent);
        assert_eq!(usual(&choices, Family::Opus), Effort::Max);

        make_default(
            &mut choices,
            &Choice {
                target: Target::Mission,
                effort: None,
                folder: Some("/src/api".into()),
            },
        );
        assert_eq!(choices.default.target, Target::Mission);
        assert_eq!(
            choices.default.folder, None,
            "the folder is the one used last"
        );
        assert_eq!(usual(&choices, Family::Opus), Effort::Max);
        assert_eq!(first_model(&choices, Client::Claude), Family::Opus);
    }

    #[test]
    fn a_client_without_a_saved_model_starts_with_its_best_one() {
        let choices = Home::empty().choices;
        assert_eq!(first_model(&choices, Client::Claude), Family::Opus);
        assert_eq!(first_model(&choices, Client::Codex), Family::Astra);
        assert_eq!(first_model(&choices, Client::Antigravity), Family::Neon);
    }

    #[test]
    fn a_start_puts_its_choice_and_its_folder_first() {
        let mut choices = Home::empty().choices;
        let in_folder = |choice: Choice, folder: &str| Choice {
            folder: Some(folder.into()),
            ..choice
        };
        let sol = model(Family::Sol, Effort::Xhigh);
        let opus = model(Family::Opus, Effort::High);
        remember(&mut choices, &in_folder(sol.clone(), "/src/api"));
        remember(&mut choices, &in_folder(opus.clone(), "/src/site"));
        remember(&mut choices, &in_folder(opus.clone(), "/src/api"));
        let kept: Vec<_> = choices.recent.iter().map(|c| c.target).collect();
        assert_eq!(kept, [opus.target, sol.target], "each choice is kept once");
        assert_eq!(choices.folders, ["/src/api", "/src/site"]);
    }

    #[test]
    fn helium_needs_no_version_and_hydrogen_is_not_helium() {
        assert_eq!(release("gemini-helium"), Some((Family::Helium, vec![])));
        assert_eq!(release("gemini-4-hydrogen"), None);
        let newer = release("gemini-5-helium").unwrap();
        assert!(newer.0 == Family::Helium && newer.1 > vec![]);

        assert_eq!(release("claude-opus-5-6").unwrap().0, Family::Opus);
        assert_eq!(release("gpt-6.3-astra").unwrap().0, Family::Astra);
        assert_eq!(release("gemini-4-neon").unwrap().0, Family::Neon);
        assert!(release("gpt-6.2-sol").unwrap().1 > release("gpt-6.1-sol").unwrap().1);
        for other in [
            "gpt-6-luna",
            "gpt-6.2-sol-mini",
            "claude-sol-5",
            "gemini-4-opus",
            "gpt-reserve",
            "helium",
            "",
        ] {
            assert_eq!(release(other), None, "{other}");
        }
    }

    fn efforts() -> impl Strategy<Value = Vec<Effort>> {
        proptest::sample::subsequence(Effort::ALL.to_vec(), 0..=7)
    }

    fn effort() -> impl Strategy<Value = Effort> {
        proptest::sample::select(Effort::ALL.to_vec())
    }

    proptest! {
        #[test]
        fn a_fitted_level_is_one_the_model_offers(offered in efforts(), want in effort()) {
            match fit(&offered, want) {
                None => prop_assert!(offered.is_empty()),
                Some(level) => {
                    prop_assert!(offered.contains(&level));
                    // It is higher than asked only when the model has nothing lower.
                    prop_assert!(level <= want || offered.iter().all(|e| *e > want));
                    prop_assert!(!offered.contains(&want) || level == want);
                }
            }
        }

        #[test]
        fn any_text_can_be_offered_as_a_release(id in ".{0,60}") {
            let _ = release(&id);
        }
    }
}
