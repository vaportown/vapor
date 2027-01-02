// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Which effort, model, and folder a choice means.
//!
//! The screen shows what these functions say and the daemon starts it, so the choice line
//! never promises something else.

use crate::mission_routing::release_parts;
use crate::strength;
use vapor_proto::home::{Choice, Choices, Client, Effort, Family, Target};

/// More than the board shows, because some of them may be the default or gone by then.
const RECENT: usize = 8;
pub const FOLDERS: usize = 40;

/// [limit.other-client] Use the same decimal syntax in the editor and the
/// allowance ledger. Ten whole digits fit in the ledger even at nanodollars.
pub fn weekly_usd(raw: &str) -> Option<&str> {
    let raw = raw.strip_prefix('$').unwrap_or(raw);
    let (whole, cents) = raw.split_once('.').unwrap_or((raw, "00"));
    ((1..=10).contains(&whole.len())
        && (1..=2).contains(&cents.len())
        && whole
            .bytes()
            .chain(cents.bytes())
            .all(|x| x.is_ascii_digit())
        && raw.bytes().any(|b| matches!(b, b'1'..=b'9')))
    .then_some(raw)
}

/// The level that a model runs at when the person wants `want`: that one, or the next lower
/// one that it offers. A model that offers no levels sets its own. `persistent` is no level,
/// so only its own name leads there.
pub fn fit(offered: &[Effort], want: Effort) -> Option<Effort> {
    if want == Effort::Persistent && offered.contains(&want) {
        return Some(want);
    }
    strength::level(want, offered)
}

/// The level that the person saved for a model.
pub fn saved_level(choices: &Choices, family: Family) -> Option<Effort> {
    let default = Some(&choices.default).filter(|c| c.target == Target::Model(family));
    let own = || choices.efforts.iter().find(|(f, _)| *f == family);
    default
        .and_then(|c| c.effort)
        .or_else(|| own().map(|(_, effort)| *effort))
}

/// Resolve a fresh start in the same order for the prompt, login list, and launch.
/// An empty list means the model sets its own level. A missing list means we don't know yet.
pub fn effort(
    choices: &Choices,
    family: Family,
    requested: Option<Effort>,
    offered: Option<&[Effort]>,
) -> Option<Effort> {
    let want = requested
        .or_else(|| saved_level(choices, family))
        .or_else(|| {
            (choices.personal.ultra.contains(&family)
                && offered.is_none_or(|levels| levels.contains(&Effort::Ultra)))
            .then_some(Effort::Max)
        });
    let client = family.client();
    match offered {
        Some(levels) => match want {
            Some(level) => fit(levels, level),
            None => strength::initial(client, choices.quality, levels),
        },
        None => want.or_else(|| {
            (client != Client::OpenCode).then(|| strength::usual(client, choices.quality))
        }),
    }
}

/// [prompt.models] Keep old IDs readable for receipts and session history.
/// Check the organization, model, and tag as words so other Flash models remain available.
pub fn deepseek_flash(id: &str) -> bool {
    let mut words = id.split(|c: char| !c.is_ascii_alphanumeric());
    words.any(|word| word.eq_ignore_ascii_case("deepseek"))
        && words.any(|word| word.eq_ignore_ascii_case("flash"))
}

/// The model that a client's name picks. OpenCode's cost money for each request, so one of them
/// starts only when the person names the client.
pub fn first_model(choices: &Choices, client: Client) -> Family {
    let chosen = choices
        .models
        .iter()
        .find(|&&f| f.client() == client && f != Family::DeepSeek);
    let first = chosen.or(strength::models(client).first());
    first.copied().unwrap_or(Family::Mistral)
}

/// The same model or mission at the same level, with the same switch, on the same login. The
/// folder doesn't count.
pub fn same(a: &Choice, b: &Choice) -> bool {
    a.target == b.target
        && a.openrouter_model == b.openrouter_model
        && a.effort == b.effort
        && a.ultra == b.ultra
        && a.login == b.login
}

/// Makes a choice the default: its client, its model for that client, and its effort for
/// that model. The folder stays the one used last, and Vapor goes on choosing the login.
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
        login: None,
        ..choice.clone()
    };
}

fn set_effort(choices: &mut Choices, family: Family, effort: Effort) {
    choices.efforts.retain(|(f, _)| *f != family);
    choices.efforts.push((family, effort));
    choices.efforts.sort_unstable();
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

/// The release number to append to the family name in the model picker or a session.
pub fn version_number(family: Family, mut version: Vec<u32>) -> Option<String> {
    // Some callers have already removed the snapshot date.
    version.truncate(3);
    if family == Family::Grok {
        return crate::mission_routing::GrokRelease::ALL
            .into_iter()
            .find(|release| version == release.version()[..3])
            .map(|release| release.label().to_owned());
    }
    while version.len() > 1 && version.last() == Some(&0) {
        version.pop();
    }
    let parts: Vec<_> = version.iter().map(u32::to_string).collect();
    (!parts.is_empty()).then(|| parts.join("."))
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
        "grok" => Client::Grok,
        _ => return None,
    };
    release_for_parts(client, maker, name, version)
}

/// The family that an exact model belongs to on `client`, and its version.
///
/// Antigravity serves third-party Claude models (`claude-opus-*`, `claude-sonnet-*`)
/// alongside Gemini models. Passing the client disambiguates them from Claude Code's own
/// families.
pub fn release_for(client: Client, id: &str) -> Option<(Family, Vec<u32>)> {
    let (maker, name, version) = release_parts(id)?;
    release_for_parts(client, maker, name, version)
}

fn release_for_parts(
    client: Client,
    maker: &str,
    name: &str,
    version: Vec<u32>,
) -> Option<(Family, Vec<u32>)> {
    match (client, maker) {
        (Client::Grok, "grok") => Some((Family::Grok, version)),
        (Client::Claude, "claude") | (Client::Codex, "gpt") | (Client::Antigravity, "gemini") => {
            Family::ALL
                .into_iter()
                .find(|f| f.client() == client && f.name().eq_ignore_ascii_case(name))
                .map(|f| (f, version))
        }
        (Client::Antigravity, "claude") => match name.to_ascii_lowercase().as_str() {
            "opus" => Some((Family::AntigravityOpus, version)),
            "sonnet" => Some((Family::AntigravitySonnet, version)),
            _ => None,
        },
        _ => None,
    }
}

/// The family that a model identifier or display name refers to on `client`.
pub fn family_for(client: Client, model: &str) -> Option<Family> {
    if let Some((family, _)) = release_for(client, model) {
        return Some(family);
    }
    // A substring like "grok" can also name a non-subscription endpoint.
    if client == Client::Grok {
        let label = model.split(" · ").next()?;
        let known = label.eq_ignore_ascii_case(Family::Grok.name())
            || label.split_once(' ').is_some_and(|(family, version)| {
                family.eq_ignore_ascii_case(Family::Grok.name())
                    && crate::mission_routing::GrokRelease::ALL
                        .into_iter()
                        .any(|r| version.eq_ignore_ascii_case(r.label()))
            });
        return known.then_some(Family::Grok);
    }
    let words: Vec<&str> = model
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    Family::ALL.into_iter().find(|family| {
        if family.client() != client {
            return false;
        }
        let target = family.name();
        if model
            .split(" · ")
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case(target))
        {
            return true;
        }
        if let Some((first, second)) = target.split_once(' ') {
            words.windows(2).any(|pair| {
                pair[0].eq_ignore_ascii_case(first) && pair[1].eq_ignore_ascii_case(second)
            }) || words.iter().any(|word| word.eq_ignore_ascii_case(second))
        } else {
            words.iter().any(|word| word.eq_ignore_ascii_case(target))
        }
    })
}

/// Whether a name says which release it means. `opus` means the newest one, and
/// `claude-opus-5-5` means that one. A context size such as `opus[1m]` names no release.
pub fn is_exact(model: &str) -> bool {
    let name = model.split('[').next().unwrap_or(model);
    name.bytes().any(|byte| byte.is_ascii_digit())
}

/// Whether two names mean the same release. A client can add the day that it came out.
pub fn same_release(a: &str, b: &str) -> bool {
    let version = |id| {
        release(id).map(|(family, mut parts)| {
            parts.truncate(3);
            (family, parts)
        })
    };
    a == b || version(a).is_some_and(|a| version(b) == Some(a))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use vapor_proto::home::Home;
    use vapor_proto::settings::Quality;

    #[test]
    fn grok_beta_display_and_exact_release_choose_the_same_model() {
        for name in [
            "Grok 5 Beta",
            "grok-5-beta",
            "Grok 5 Beta · high",
            "Grok 4.7",
            "Grok 4.7 · xhigh",
            "grok-4.7",
        ] {
            assert_eq!(family_for(Client::Grok, name), Some(Family::Grok));
        }
        for (id, expected) in [("grok-4.7", "4.7"), ("grok-5-beta", "5 Beta")] {
            let (family, version) = release(id).unwrap();
            // The daemon compares the release without the date field.
            let number = version[..3].to_vec();
            assert_eq!(version_number(family, number).as_deref(), Some(expected));
            assert_eq!(version_number(family, version).as_deref(), Some(expected));
        }
        for name in [
            "grok-5-beta-paid",
            "grok-5",
            "Grok 4",
            "xai/grok-5-beta",
            "grok-4.6",
            "Grok 4.7 Fast",
        ] {
            assert_eq!(family_for(Client::Grok, name), None);
        }
    }

    fn usual(choices: &Choices, family: Family) -> Effort {
        effort(choices, family, None, None).unwrap()
    }

    fn model(family: Family, effort: Effort) -> Choice {
        Choice {
            openrouter_model: None,
            target: Target::Model(family),
            effort: Some(effort),
            ultra: false,
            folder: None,
            login: None,
        }
    }

    #[test]
    fn recent_choices_distinguish_two_openrouter_models() {
        let mut choices = Home::empty().choices;
        for id in ["lab/a", "lab/b", "lab/a"] {
            let mut choice = model(Family::OpenRouter, Effort::Low);
            choice.effort = None;
            choice.openrouter_model = Some(id.to_owned().try_into().unwrap());
            remember(&mut choices, &choice);
        }
        assert_eq!(choices.recent.len(), 2);
        assert_eq!(
            choices.recent[0]
                .openrouter_model
                .as_ref()
                .unwrap()
                .as_str(),
            "lab/a"
        );
    }

    #[test]
    fn a_name_means_the_newest_release_and_an_id_means_one() {
        for exact in [
            "claude-opus-5-5",
            "gpt-6.2-sol",
            "Gemini 4 Neon",
            "claude-haiku-5-5",
        ] {
            assert!(is_exact(exact), "{exact}");
        }
        for name in ["opus", "opus[1m]", "opusplan", "gemini-helium-high", ""] {
            assert!(!is_exact(name), "{name}");
        }
        assert!(same_release("claude-opus-5-5", "claude-opus-5-5-20261103"));
        assert!(same_release("claude-haiku-5-5", "claude-haiku-5-5"));
        for (a, b) in [
            ("claude-opus-5-5", "claude-opus-5-6"),
            ("claude-opus-5-5", "claude-sonnet-5-5"),
            ("claude-haiku-5-5", "claude-haiku-5-6"),
            ("opus", "claude-opus-5-6"),
        ] {
            assert!(!same_release(a, b), "{a} and {b}");
        }
    }

    #[test]
    fn a_level_the_model_lacks_becomes_the_next_lower_one() {
        use Effort::*;
        let opus = [Low, Medium, High, Xhigh, Max];
        let astra = [Low, Medium, High, Xhigh, Persistent, Max, Ultra];
        assert_eq!(fit(&opus, Persistent), Some(Xhigh));
        assert_eq!(fit(&astra, Persistent), Some(Persistent), "its own name");
        assert_eq!(fit(&[Low, Persistent, Ultra], High), Some(Low));
        assert_eq!(fit(&[], High), None, "the model sets its own");
    }

    // [prompt.default] Ultra is explicit, and needs a compatible numeric level.
    #[test]
    fn ultra_without_an_explicit_level_uses_the_highest_numeric_offer() {
        let mut choices = Home::empty().choices;
        choices.personal.ultra.push(Family::Sol);
        choices.quality = vapor_proto::settings::Quality::Balanced;
        let levels = [
            Effort::Medium,
            Effort::Xhigh,
            Effort::Persistent,
            Effort::Ultra,
        ];
        assert_eq!(
            effort(&choices, Family::Sol, None, Some(&levels)),
            Some(Effort::Xhigh)
        );
        assert_eq!(
            effort(&choices, Family::Sol, Some(Effort::Medium), Some(&levels)),
            Some(Effort::Medium)
        );
        assert_eq!(
            effort(&choices, Family::Sol, None, Some(&levels[..2])),
            Some(Effort::Medium)
        );
    }

    // [prompt.default]
    #[test]
    fn what_nobody_saved_follows_the_quality() {
        let mut choices = Home::empty().choices;
        choices.default.effort = None;
        assert_eq!(usual(&choices, Family::Opus), Effort::Max);
        assert_eq!(usual(&choices, Family::Neon), Effort::Xhigh);
        choices.quality = Quality::Balanced;
        for family in [Family::Opus, Family::Astra, Family::Neon] {
            assert_eq!(usual(&choices, family), Effort::Medium);
            assert_eq!(saved_level(&choices, family), None);
        }
        // A level that somebody saved stays, also when it is the usual one of the quality.
        make_default(&mut choices, &model(Family::Opus, Effort::Medium));
        make_default(&mut choices, &model(Family::Astra, Effort::Low));
        choices.quality = Quality::Best;
        assert_eq!(usual(&choices, Family::Opus), Effort::Medium);
        assert_eq!(usual(&choices, Family::Astra), Effort::Low);
        assert_eq!(usual(&choices, Family::Sol), Effort::Max);
        let astra = |explicit| effort(&choices, Family::Astra, explicit, Some(&Effort::ALL));
        assert_eq!(astra(None), Some(Effort::Low));
        assert_eq!(astra(Some(Effort::Max)), Some(Effort::Max));
    }

    // [prompt.default]
    #[test]
    fn a_default_covers_the_client_the_model_and_the_effort() {
        let mut choices = Home::empty().choices;
        let first = Client::ALL.map(|client| first_model(&choices, client));
        let models = [
            Family::Opus,
            Family::Astra,
            Family::Neon,
            Family::Grok,
            Family::Mistral,
        ];
        assert_eq!(first, models);
        choices.models.push(Family::DeepSeek);
        assert_eq!(first_model(&choices, Client::OpenCode), Family::Mistral);

        make_default(&mut choices, &model(Family::Sol, Effort::Persistent));
        assert_eq!(choices.default, model(Family::Sol, Effort::Persistent));
        assert_eq!(first_model(&choices, Client::Codex), Family::Sol);
        assert_eq!(first_model(&choices, Client::Claude), Family::Opus);
        assert_eq!(usual(&choices, Family::Sol), Effort::Persistent);
        assert_eq!(usual(&choices, Family::Astra), Effort::Max);

        // Going back keeps the effort that Sol was given.
        make_default(&mut choices, &model(Family::Opus, Effort::High));
        assert_eq!(usual(&choices, Family::Sol), Effort::Persistent);
        assert_eq!(usual(&choices, Family::Opus), Effort::High);

        make_default(
            &mut choices,
            &Choice {
                openrouter_model: None,
                target: Target::Mission,
                effort: None,
                ultra: false,
                folder: Some("/src/api".into()),
                login: None,
            },
        );
        assert_eq!(choices.default.target, Target::Mission);
        assert_eq!(
            choices.default.folder, None,
            "the folder is the one used last"
        );
        assert_eq!(usual(&choices, Family::Opus), Effort::High);
        assert_eq!(first_model(&choices, Client::Claude), Family::Opus);
    }

    #[test]
    fn a_chosen_login_is_another_choice_and_never_the_default() {
        let mut choices = Home::empty().choices;
        let opus = model(Family::Opus, Effort::High);
        let on_b = Choice {
            login: Some("claude:b".into()),
            ..opus.clone()
        };
        assert!(!same(&opus, &on_b));
        remember(&mut choices, &opus);
        remember(&mut choices, &on_b);
        assert_eq!(choices.recent, [on_b.clone(), opus.clone()]);
        make_default(&mut choices, &on_b);
        assert_eq!(choices.default, opus);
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

    #[test]
    fn antigravity_third_party_claude_models_resolve_for_antigravity_only() {
        assert_eq!(
            release_for(Client::Antigravity, "claude-opus-5-5"),
            Some((Family::AntigravityOpus, vec![5, 5, 0, 0]))
        );
        assert_eq!(
            release_for(Client::Antigravity, "claude-sonnet-5-5"),
            Some((Family::AntigravitySonnet, vec![5, 5, 0, 0]))
        );
        assert_eq!(
            release_for(Client::Claude, "claude-opus-5-5"),
            Some((Family::Opus, vec![5, 5, 0, 0]))
        );
        assert_eq!(release_for(Client::Antigravity, "claude-fable-5-5"), None);
        assert_eq!(
            family_for(Client::Antigravity, "claude-opus-5-5"),
            Some(Family::AntigravityOpus)
        );
        assert_eq!(
            family_for(Client::Antigravity, "Claude Sonnet 5.5"),
            Some(Family::AntigravitySonnet)
        );
        assert_eq!(
            family_for(Client::Claude, "claude-opus-5-5"),
            Some(Family::Opus)
        );
    }

    proptest! {
        #[test]
        fn any_text_can_be_offered_as_a_release(id in ".{0,60}") {
            let _ = release(&id);
        }
    }
}
