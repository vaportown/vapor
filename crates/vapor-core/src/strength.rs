// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Which models Vapor chooses by itself, how hard they think, and what counts as equal
//! elsewhere.
//!
//! The person's choice goes first. These lists answer when they made none, and when a session
//! has to go on with another login. Every start, move, dispatch, and mission asks here.

use vapor_proto::dispatch::Started;
use vapor_proto::home::{Client, Effort, Family};
use vapor_proto::settings::Quality;

/// The models that Vapor may choose by itself, strongest first. Fable and all of OpenCode run
/// only when the person names them.
pub const fn models(client: Client) -> &'static [Family] {
    match client {
        Client::Claude => &[Family::Opus, Family::Sonnet],
        Client::Codex => &[Family::Astra, Family::Sol, Family::Terra],
        Client::Antigravity => &[Family::Neon, Family::Carbon, Family::Helium],
        Client::Grok => &[Family::Grok],
        Client::OpenCode => &[],
    }
}

/// The highest step that a client offers.
const fn deepest(client: Client) -> Effort {
    match client {
        Client::Antigravity => Effort::Xhigh,
        _ => Effort::Max,
    }
}

/// The numeric level for comparisons, including moves between clients.
pub const fn usual(client: Client, quality: Quality) -> Effort {
    match quality {
        Quality::Best => deepest(client),
        Quality::Balanced => Effort::Medium,
    }
}

/// A fresh session can use Codex's long-running mode. Never infer it from the
/// strength of a session that is moving between logins or clients.
pub fn initial(client: Client, quality: Quality, offered: &[Effort]) -> Option<Effort> {
    if client == Client::Codex && quality == Quality::Best && offered.contains(&Effort::Persistent)
    {
        return Some(Effort::Persistent);
    }
    level(usual(client, quality), offered)
}

/// Baseline for comparing clients when the session hasn't reported a model.
/// A new session with a model list uses [`initial`].
pub fn start(client: Client, quality: Quality) -> Option<Started> {
    let first = models(client).first()?;
    Some(Started::new(*first, Some(usual(client, quality))))
}

/// The level that runs where only `offered` is there: the wanted one, else the next lower one,
/// else the lowest. Never one that starts helpers or keeps a turn open, because those are no
/// steps.
pub fn level(want: Effort, offered: &[Effort]) -> Option<Effort> {
    let steps = || offered.iter().copied().filter(|e| e.is_step());
    steps()
        .filter(|e| *e <= want)
        .max()
        .or_else(|| steps().min())
}

/// One step up, and from the highest back to the lowest.
pub fn raise(from: Effort, offered: &[Effort]) -> Option<Effort> {
    let steps = || offered.iter().copied().filter(|e| e.is_step());
    steps()
        .filter(|e| *e > from)
        .min()
        .or_else(|| steps().min())
}

/// How strong a login's answer to a wish is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fit {
    /// Less than the person wished for. Only where nothing better is left.
    Weaker,
    /// The strongest model of the login's client at the same level.
    Equal,
    /// The wished model at the wished level.
    Same,
}

/// What a session goes on with on one login.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Counterpart {
    pub runs: Started,
    pub fit: Fit,
}

/// What `wish` runs as on a login of `client`. `offered` gives the levels that this login lists
/// for a model, or `None` when it doesn't list the model.
///
/// `None` means that the login can't take the session. The wish itself stays as it is, so a
/// session that comes home runs what it ran before.
pub fn counterpart(
    wish: &Started,
    client: Client,
    quality: Quality,
    offered: impl Fn(Family) -> Option<Vec<Effort>>,
) -> Option<Counterpart> {
    let home = wish.family.client();
    let own = (home == client).then_some(wish.family);
    let wished = wish.effort.filter(|e| e.is_step());
    let mut want = wished.unwrap_or(usual(home, quality));
    if own.is_none() {
        // The deepest step counts as the deepest elsewhere, whatever its name is.
        if want >= deepest(home) {
            want = Effort::Max;
        }
        want = want.clamp(Effort::Medium, deepest(client));
    }
    let listed = |family: Family| offered(family).map(|levels| (family, levels));
    let mut order = own.into_iter().chain(models(client).iter().copied());
    let (family, levels) = order.find_map(listed)?;
    let effort = level(want, &levels);
    let has = |mode| levels.contains(&mode);
    let runs = Started {
        // Claude Code takes the switch with every model, and its lists don't name it.
        ultra: wish.ultra.map(|on| {
            on && match client {
                Client::Claude => true,
                Client::Codex => has(Effort::Ultra),
                Client::Antigravity | Client::Grok | Client::OpenCode => false,
            }
        }),
        persistent: wish.persistent && client == Client::Codex && has(Effort::Persistent),
        release: wish.release.clone().filter(|_| own == Some(family)),
        ..Started::new(family, effort)
    };
    let same = own == Some(family);
    // A model without levels sets its own. On its own client a session without a chosen level
    // runs as high as the model goes.
    let deep = (same && wished.is_none()) || effort.is_none_or(|level| level >= want);
    let fit = match deep {
        true if same => Fit::Same,
        true if models(client).first() == Some(&family) => Fit::Equal,
        _ => Fit::Weaker,
    };
    Some(Counterpart { runs, fit })
}

/// Group the models that start with the same choice in Settings.
pub fn words(starts: &[Started]) -> String {
    let mut groups: Vec<(Effort, Vec<&str>)> = Vec::new();
    for start in starts {
        let Some(level) = start.word() else { continue };
        match groups.iter_mut().find(|(at, _)| *at == level) {
            Some((_, names)) => names.push(start.family.name()),
            None => groups.push((level, vec![start.family.name()])),
        }
    }
    let list = |names: &[&str]| match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [one, two] => format!("{one} and {two}"),
        [first @ .., last] => format!("{}, and {last}", first.join(", ")),
    };
    if let [(level, names)] = &groups[..] {
        return format!("{} at {}", list(names), level.name());
    }
    let pair = groups.len() == 2 && groups.iter().all(|(_, names)| names.len() == 1);
    let parts: Vec<_> = groups
        .iter()
        .map(|(level, names)| format!("{} {}", list(names), level.name()))
        .collect();
    let parts: Vec<_> = parts.iter().map(String::as_str).collect();
    if pair { list(&parts) } else { parts.join(", ") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Effort::{High, Low, Max, Medium, Persistent, Ultra, Xhigh};
    use proptest::prelude::*;
    use std::collections::BTreeMap;

    const STEPS: [Effort; 5] = [Low, Medium, High, Xhigh, Max];

    /// What the clients offered in December 2026.
    fn everything(family: Family) -> Option<Vec<Effort>> {
        Some(match family {
            Family::Fable | Family::Opus | Family::Sonnet => STEPS.to_vec(),
            Family::Astra => vec![Low, Medium, High, Xhigh, Persistent, Max, Ultra],
            Family::Sol | Family::Terra => vec![Low, Medium, High, Xhigh, Max, Ultra],
            Family::Neon | Family::Helium => vec![Low, Medium, High, Xhigh],
            Family::Carbon => vec![Low, Medium, High],
            Family::Grok => vec![Low, Medium, High, Max],
            _ => return None,
        })
    }

    fn say(start: &Started) -> String {
        let level = start.effort.map_or("its own", Effort::name);
        let ultra = if start.ultra == Some(true) {
            " Ultra"
        } else {
            ""
        };
        let open = if start.persistent { " persistent" } else { "" };
        format!("{} {level}{ultra}{open}", start.family.name())
    }

    /// The whole table. A new model or level changes it here.
    #[test]
    fn what_a_session_goes_on_with_in_each_client() {
        let row = |family, effort| {
            let wish = Started::new(family, effort);
            let on = |client| {
                let found = counterpart(&wish, client, Quality::Best, everything).unwrap();
                let mark = match found.fit {
                    Fit::Same => "",
                    Fit::Equal => " =",
                    Fit::Weaker => " <",
                };
                format!("{}{mark}", say(&found.runs))
            };
            let [claude, codex, agy] = [Client::Claude, Client::Codex, Client::Antigravity].map(on);
            format!("{claude}, {codex}, {agy}")
        };
        for (family, effort, runs) in [
            (
                Family::Opus,
                Some(Max),
                "Opus max, Astra max =, Neon xhigh =",
            ),
            (
                Family::Opus,
                Some(Xhigh),
                "Opus xhigh, Astra xhigh =, Neon xhigh =",
            ),
            (
                Family::Opus,
                Some(High),
                "Opus high, Astra high =, Neon high =",
            ),
            (
                Family::Opus,
                Some(Medium),
                "Opus medium, Astra medium =, Neon medium =",
            ),
            (
                Family::Opus,
                Some(Low),
                "Opus low, Astra medium =, Neon medium =",
            ),
            (Family::Opus, None, "Opus max, Astra max =, Neon xhigh ="),
            (
                Family::Fable,
                Some(Max),
                "Fable max, Astra max =, Neon xhigh =",
            ),
            (
                Family::Sonnet,
                Some(High),
                "Sonnet high, Astra high =, Neon high =",
            ),
            (
                Family::Astra,
                Some(Max),
                "Opus max =, Astra max, Neon xhigh =",
            ),
            (
                Family::Astra,
                Some(Ultra),
                "Opus max Ultra =, Astra max Ultra, Neon xhigh =",
            ),
            (
                Family::Astra,
                Some(Persistent),
                "Opus max =, Astra max persistent, Neon xhigh =",
            ),
            (
                Family::Terra,
                Some(Low),
                "Opus medium =, Terra low, Neon medium =",
            ),
            (
                Family::Neon,
                Some(Xhigh),
                "Opus max =, Astra max =, Neon xhigh",
            ),
            (
                Family::Neon,
                Some(High),
                "Opus high =, Astra high =, Neon high",
            ),
            (Family::Carbon, None, "Opus max =, Astra max =, Carbon high"),
            (
                Family::Carbon,
                Some(High),
                "Opus high =, Astra high =, Carbon high",
            ),
        ] {
            assert_eq!(row(family, effort), runs, "{family:?} {effort:?}");
        }
    }

    #[test]
    fn a_login_with_less_is_weaker_and_says_which_model_runs() {
        let on = |wish: &Started, lists: &[(Family, &[Effort])]| {
            let offered = |family| {
                let own = lists.iter().find(|(f, _)| *f == family);
                own.map(|(_, levels)| levels.to_vec())
            };
            let client = lists.first().map_or(Client::Claude, |(f, _)| f.client());
            let found = counterpart(wish, client, Quality::Best, offered)?;
            Some((say(&found.runs), found.fit))
        };
        let fable = Started::new(Family::Fable, Some(High));
        let opus = Started::new(Family::Opus, Some(Max));
        let some = |words: &str, fit| Some((words.to_owned(), fit));
        // The client's strongest model at the same level is no loss.
        assert_eq!(
            on(&fable, &[(Family::Opus, &STEPS)]),
            some("Opus high", Fit::Equal)
        );
        assert_eq!(
            on(&opus, &[(Family::Sonnet, &STEPS)]),
            some("Sonnet max", Fit::Weaker)
        );
        assert_eq!(
            on(&opus, &[(Family::Opus, &[Low, High])]),
            some("Opus high", Fit::Weaker)
        );
        assert_eq!(
            on(&opus, &[(Family::Astra, &[Low, High])]),
            some("Astra high", Fit::Weaker)
        );
        assert_eq!(
            on(&opus, &[(Family::Sol, &STEPS)]),
            some("Sol max", Fit::Weaker)
        );
        // A model without levels sets its own, and nobody starts Fable or OpenCode unasked.
        assert_eq!(
            on(&opus, &[(Family::Opus, &[])]),
            some("Opus its own", Fit::Same)
        );
        assert_eq!(on(&opus, &[(Family::Fable, &STEPS)]), None);
        assert_eq!(on(&opus, &[(Family::DeepSeek, &[])]), None);
        assert_eq!(on(&opus, &[]), None);
    }

    #[test]
    fn only_the_exact_model_keeps_its_release() {
        let wish = Started {
            release: Some("claude-opus-5-5".into()),
            ..Started::new(Family::Opus, Some(High))
        };
        let release = |client| {
            let found = counterpart(&wish, client, Quality::Best, everything);
            found.unwrap().runs.release
        };
        assert_eq!(release(Client::Claude), wish.release);
        assert_eq!(release(Client::Codex), None);
    }

    #[test]
    fn the_settings_name_what_starts() {
        let open = Started::new(Family::Astra, Some(Persistent));
        assert_eq!(words(&[open]), "Astra at persistent");
        let clients = [Client::Claude, Client::Codex, Client::Antigravity];
        let says = |quality, clients: &[Client]| {
            let starts: Vec<_> = clients
                .iter()
                .filter_map(|c| {
                    let family = *models(*c).first()?;
                    Some(Started::new(
                        family,
                        initial(*c, quality, &everything(family)?),
                    ))
                })
                .collect();
            words(&starts)
        };
        assert_eq!(
            says(Quality::Best, &clients),
            "Opus max, Astra persistent, Neon xhigh"
        );
        assert_eq!(
            says(Quality::Best, &clients[1..]),
            "Astra persistent and Neon xhigh"
        );
        assert_eq!(says(Quality::Best, &clients[..1]), "Opus at max");
        assert_eq!(
            says(Quality::Balanced, &clients),
            "Opus, Astra, and Neon at medium"
        );
        assert_eq!(says(Quality::Best, &[Client::OpenCode]), "");
    }

    // [prompt.default]
    #[test]
    fn only_a_fresh_codex_start_can_default_to_persistent() {
        let codex = Client::Codex;
        assert_eq!(
            initial(codex, Quality::Best, &Effort::ALL),
            Some(Persistent)
        );
        assert_eq!(
            initial(codex, Quality::Balanced, &Effort::ALL),
            Some(Medium)
        );
        assert_eq!(
            initial(codex, Quality::Best, &[Xhigh, Max, Ultra]),
            Some(Max)
        );
        assert_eq!(initial(codex, Quality::Best, &[High, Ultra]), Some(High));
        assert_eq!(
            initial(Client::Claude, Quality::Best, &Effort::ALL),
            Some(Max)
        );
        assert_eq!(
            initial(Client::Antigravity, Quality::Best, &Effort::ALL),
            Some(Xhigh)
        );
        assert_eq!(initial(Client::OpenCode, Quality::Best, &[]), None);
    }

    #[test]
    fn raising_goes_through_every_step_and_wraps() {
        let astra = everything(Family::Astra).unwrap();
        let mut at = High;
        let seen = [0; 5].map(|_| {
            at = raise(at, &astra).unwrap();
            at
        });
        assert_eq!(seen, [Xhigh, Max, Low, Medium, High]);
        assert_eq!(raise(Persistent, &astra), Some(Max));
        assert_eq!(raise(High, &[Ultra]), None, "a switch is no step");
    }

    fn effort() -> impl Strategy<Value = Effort> {
        proptest::sample::select(Effort::ALL.to_vec())
    }

    fn levels() -> impl Strategy<Value = Vec<Effort>> {
        proptest::sample::subsequence(Effort::ALL.to_vec(), 0..=Effort::ALL.len())
    }

    fn wish() -> impl Strategy<Value = Started> {
        let family = proptest::sample::select(Family::ALL.to_vec());
        let ultra = proptest::option::of(any::<bool>());
        (family, proptest::option::of(effort()), ultra).prop_map(|(family, effort, ultra)| {
            let start = Started::new(family, effort);
            Started {
                ultra: start.ultra.or(ultra),
                ..start
            }
        })
    }

    /// Any list that a login could send, also one with models of other clients.
    fn lists() -> impl Strategy<Value = BTreeMap<usize, Vec<Effort>>> {
        proptest::collection::btree_map(0..Family::ALL.len(), levels(), 0..=Family::ALL.len())
    }

    fn client() -> impl Strategy<Value = Client> {
        proptest::sample::select(Client::ALL.to_vec())
    }

    fn quality() -> impl Strategy<Value = Quality> {
        proptest::sample::select(Quality::ALL.to_vec())
    }

    proptest! {
        #[test]
        fn a_level_is_a_step_that_the_model_offers(
            offered in levels(), want in effort(), more in effort(),
        ) {
            let steps: Vec<_> = offered.iter().copied().filter(|e| e.is_step()).collect();
            match level(want, &offered) {
                None => prop_assert!(steps.is_empty()),
                Some(found) => {
                    prop_assert!(steps.contains(&found));
                    // It is higher than asked only when the model has nothing lower.
                    prop_assert!(found <= want || steps.iter().all(|e| *e > want));
                    prop_assert!(!steps.contains(&want) || found == want);
                }
            }
            // Asking for more never gives less.
            prop_assert!(want > more || level(want, &offered) <= level(more, &offered));
        }

        #[test]
        fn a_session_goes_on_with_what_the_login_lists(
            wish in wish(), client in client(), quality in quality(), lists in lists(),
        ) {
            let offered = |family: Family| {
                let at = Family::ALL.iter().position(|f| *f == family)?;
                lists.get(&at).cloned()
            };
            let home = wish.family.client() == client;
            let own = |family: &Family| home && *family == wish.family;
            let may = |family: &Family| own(family) || models(client).contains(family);
            let Some(Counterpart { runs, fit }) = counterpart(&wish, client, quality, offered)
            else {
                let any = Family::ALL.iter().any(|f| may(f) && offered(*f).is_some());
                prop_assert!(!any, "a login that could take the session was left out");
                return Ok(());
            };
            let listed = offered(runs.family);
            prop_assert!(may(&runs.family), "nobody named {:?}", runs.family);
            prop_assert!(listed.is_some());
            let listed = listed.unwrap();
            prop_assert_eq!(runs.family.client(), client);
            prop_assert!(runs.effort.is_none_or(|e| e.is_step() && listed.contains(&e)));
            prop_assert_eq!(runs.effort.is_none(), !listed.iter().any(|e| e.is_step()));

            // Both switches run only when the person turned them on.
            prop_assert!(runs.ultra != Some(true) || wish.ultra == Some(true));
            prop_assert!(!runs.persistent || wish.persistent);
            prop_assert!(client != Client::Antigravity || runs.ultra != Some(true));

            // Elsewhere never below medium, unless the login has nothing else.
            if !home && listed.contains(&Medium) {
                prop_assert!(runs.effort >= Some(Medium));
            }
            // A session that runs less than the person asked for says so.
            let less = runs.family != wish.family && models(client).first() != Some(&runs.family);
            prop_assert!(!less || fit == Fit::Weaker);
            prop_assert_eq!(fit == Fit::Same, own(&runs.family) && fit != Fit::Weaker);
            if fit != Fit::Weaker && home && wish.effort.is_some() && runs.effort.is_some() {
                prop_assert!(runs.effort >= wish.effort);
            }
        }

        #[test]
        fn a_login_that_offers_everything_runs_the_wish(wish in wish(), quality in quality()) {
            let all = |_| Some(Effort::ALL.to_vec());
            let client = wish.family.client();
            let found = counterpart(&wish, client, quality, all).unwrap();
            prop_assert_eq!(found.fit, Fit::Same);
            let usual = usual(client, quality);
            let mut same = wish.clone();
            same.effort = same.effort.or(Some(usual));
            // Only Claude Code and Codex have the switch, and only Codex keeps a turn open.
            let has = matches!(client, Client::Claude | Client::Codex);
            same.ultra = same.ultra.map(|on| on && has);
            same.persistent &= client == Client::Codex;
            prop_assert_eq!(found.runs, same);
        }

        #[test]
        fn without_a_level_each_client_runs_what_the_setting_starts_there(
            from in client(), to in client(), quality in quality(),
        ) {
            prop_assume!(from != Client::OpenCode && to != Client::OpenCode);
            let wish = Started::new(models(from)[0], None);
            let found = counterpart(&wish, to, quality, everything).unwrap();
            prop_assert_eq!(Some(found.runs), start(to, quality));
        }
    }
}
