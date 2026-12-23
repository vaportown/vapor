// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Three letters for each login, so that every row can name it in the same few cells.
//!
//! A code comes from the part of the address before the @. Logins with similar addresses get
//! the letters that tell them apart. Somebody who signs in to several clients with one address
//! has one code in all of them. The order of the logins changes nothing, so a code stays until
//! a login with a similar address comes or goes.

use std::collections::{BTreeMap, BTreeSet};
use vapor_proto::home::Client;

/// The code of each login, by its ID. A login comes with its client, its ID, and its address.
/// One without a known address goes by the name that the person gave it.
pub fn codes<'a>(
    logins: impl IntoIterator<Item = (Client, &'a str, &'a str)>,
) -> BTreeMap<&'a str, String> {
    let mut named = BTreeMap::<String, BTreeMap<Client, BTreeSet<&'a str>>>::new();
    for (client, id, name) in logins {
        // Without a name of its own, a login goes by its ID, such as `codex:work`.
        let own = name.rsplit(':').next().unwrap_or(name).trim();
        let clients = named.entry(own.to_lowercase()).or_default();
        clients.entry(client).or_default().insert(id);
    }
    let names: Vec<_> = named.keys().map(|name| Name::new(name)).collect();
    let mut given = Given::new(&names);

    let mut codes = BTreeMap::new();
    for ((at, name), clients) in names.iter().enumerate().zip(named.values()) {
        let most = clients.values().map(BTreeSet::len).max().unwrap_or(0);
        let mut own = vec![given.codes[at].clone().unwrap_or_default()];
        // One client can have two logins of the same address, such as one for a team. The
        // second one of `ale` is `al2`.
        for nth in 2..=most {
            let free = |code: &String| given.taken.insert(code.clone());
            own.extend(name.numbers(nth).find(free));
        }
        for ids in clients.values() {
            codes.extend(ids.iter().copied().zip(own.iter().cloned()));
        }
    }
    codes
}

/// The codes that the names have so far, and all that are taken.
struct Given {
    codes: Vec<Option<String>>,
    taken: BTreeSet<String>,
}

impl Given {
    fn new(names: &[Name]) -> Self {
        let mut given = Self {
            codes: vec![None; names.len()],
            taken: BTreeSet::new(),
        };
        let mut alike = BTreeMap::<String, Vec<usize>>::new();
        for (at, name) in names.iter().enumerate() {
            alike.entry(name.plain()).or_default().push(at);
        }
        // A plain code that only one login wants is the easiest to guess, so it comes first.
        alike.retain(|plain, who| who.len() > 1 || !given.give(who[0], plain));
        for (plain, who) in alike {
            given.tell_apart(names, &plain, who);
        }
        given
    }

    /// Says whether the code was free.
    fn give(&mut self, at: usize, code: &str) -> bool {
        let free = self.taken.insert(code.to_owned());
        if free {
            self.codes[at] = Some(code.to_owned());
        }
        free
    }

    /// Gives each of these names a code. They all have the same plain one.
    fn tell_apart(&mut self, names: &[Name], plain: &str, mut left: Vec<usize>) {
        // Each round compares those that the last one didn't tell apart.
        loop {
            let round = left.clone();
            for rule in [Name::by_part, Name::by_letter] {
                // Nothing is like the last one any more.
                let last = left.len() == 1 && !self.taken.contains(plain);
                let code = |at: usize| {
                    let others = round.iter().filter(|other| **other != at);
                    let others: Vec<_> = others.map(|other| &names[*other]).collect();
                    rule(&names[at], &others, &self.taken)
                };
                let wanted: Vec<_> = left
                    .iter()
                    .filter_map(|at| {
                        let code = if last {
                            Some(plain.to_owned())
                        } else {
                            code(*at)
                        };
                        Some((*at, code?))
                    })
                    .collect();
                for (at, code) in &wanted {
                    if wanted.iter().filter(|(_, other)| other == code).count() == 1 {
                        self.give(*at, code);
                    }
                }
                left.retain(|at| self.codes[*at].is_none());
            }
            if left.len() == round.len() {
                break;
            }
        }
        for at in left {
            for code in names[at].numbers(1) {
                if self.give(at, &code) {
                    break;
                }
            }
        }
    }
}

/// What a code can be made of.
struct Name<'a> {
    /// The first word of the address, such as `alex` in `alex2-dev@example.com`.
    stem: &'a str,
    /// The digits at the end of that word.
    digits: &'a str,
    /// The first letter of the second word before the @.
    part: Option<char>,
    /// All letters and digits before the @, and those after it.
    letters: [String; 2],
}

impl<'a> Name<'a> {
    fn new(name: &'a str) -> Self {
        fn words(text: &str) -> impl Iterator<Item = &str> {
            text.split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|word| !word.is_empty())
        }
        let (who, domain) = name.split_once('@').unwrap_or((name, ""));
        let mut parts = words(who);
        let first = parts.next().unwrap_or_default();
        let stem = first.trim_end_matches(|c: char| c.is_ascii_digit());
        Self {
            stem,
            digits: &first[stem.len()..],
            part: parts.next().and_then(|part| part.chars().next()),
            letters: [words(who).collect(), words(domain).collect()],
        }
    }

    /// The code it has when no other login is like it: its first three letters, where a number
    /// at the end of the word stays at the right edge. A name with fewer letters goes on with
    /// the domain, and then with a number.
    fn plain(&self) -> String {
        let most = if self.stem.is_empty() { 3 } else { 2 };
        let digits = &self.digits[self.digits.len().saturating_sub(most)..];
        let [who, domain] = &self.letters;
        let more = &who[self.stem.len() + self.digits.len()..];
        let letters = [self.stem, more, domain.as_str()];
        let letters = letters.into_iter().flat_map(str::chars);
        let code: String = letters.take(3 - digits.len()).collect();
        let none = digits.is_empty() && code.len() < 3;
        let digits = if none { "1" } else { digits };
        let rest = 3 - code.len();
        format!("{code}{digits:0>rest$}")
    }

    /// The code with a letter that tells it apart, beside the number at the right edge.
    fn with(&self, letter: char) -> String {
        let at = 2 - self.digits.len().min(2);
        let plain = self.plain();
        format!("{}{letter}{}", &plain[..at], &plain[at + 1..])
    }

    /// `alex-dev` and `alex-ops` are `ald` and `alo`.
    fn by_part(&self, _others: &[&Self], _taken: &BTreeSet<String>) -> Option<String> {
        self.part.map(|letter| self.with(letter))
    }

    /// `charles` and `charlie` are `che` and `chi`. The same name at two domains has the first
    /// letter in which the domains differ.
    fn by_letter(&self, others: &[&Self], taken: &BTreeSet<String>) -> Option<String> {
        for (side, letters) in self.letters.iter().enumerate() {
            for (at, letter) in letters.char_indices() {
                let same = |other: &&Self| other.letters[side].chars().nth(at) == Some(letter);
                let code = self.with(letter);
                if !others.iter().any(same) && !taken.contains(&code) {
                    return Some(code);
                }
            }
        }
        None
    }

    /// The last resort, from this number on. Nobody has a thousand logins that are all alike.
    fn numbers(&self, from: usize) -> impl Iterator<Item = String> + use<> {
        let plain = self.plain();
        let (two, one) = (plain[..2].to_owned(), plain[..1].to_owned());
        let short = (from..10).map(move |n| format!("{two}{n}"));
        let long = (10..100).map(move |n| format!("{one}{n}"));
        short
            .chain(long)
            .chain((0..1000).map(|n| format!("{n:03}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// The codes of these names in one client, in their order.
    fn of(names: &[&str]) -> Vec<String> {
        let ids: Vec<_> = (0..names.len()).map(|n| format!("id-{n:03}")).collect();
        let logins = ids.iter().zip(names);
        let given = codes(logins.map(|(id, name)| (Client::Claude, id.as_str(), *name)));
        ids.iter().map(|id| given[id.as_str()].clone()).collect()
    }

    #[test]
    fn a_code_is_the_start_of_the_name_and_keeps_its_number() {
        assert_eq!(of(&["benjamin@example.com"]), ["ben"]);
        assert_eq!(of(&["Violet.Reed@example.com"]), ["vio"]);
        let numbered = ["sample1@example.com", "sample2@example.com"];
        assert_eq!(of(&numbered), ["sa1", "sa2"]);
        assert_eq!(of(&["sample10@example.com"]), ["s10"]);
        assert_eq!(of(&["sample2026@example.com"]), ["s26"]);
        assert_eq!(of(&["12345@example.com"]), ["345"]);
        // A name that the person chose, and one that is only an ID.
        assert_eq!(of(&["Work laptop", "codex:spare"]), ["wor", "spa"]);
    }

    #[test]
    fn a_short_name_goes_on_with_the_domain_and_then_with_a_number() {
        let names = ["jo.smith@example.com", "al@example.com", "a1@example.com"];
        assert_eq!(of(&names), ["jos", "ale", "ae1"]);
        assert_eq!(of(&["me", "b", "", "工作"]), ["me1", "b01", "001", "002"]);
    }

    #[test]
    fn similar_names_get_the_letters_that_tell_them_apart() {
        let parts = ["alex-dev@example.com", "alex-ops@example.com"];
        assert_eq!(of(&parts), ["ald", "alo"]);
        let letters = ["charles@example.com", "charlie@example.com"];
        assert_eq!(of(&letters), ["che", "chi"]);
        let domains = ["sam@example.com", "sam@home.test", "sam@work.test"];
        assert_eq!(of(&domains), ["sae", "sah", "saw"]);
        // The number stays where it is.
        let numbered = ["sample1@example.com", "sample1@work.test"];
        assert_eq!(of(&numbered), ["se1", "sw1"]);
        // The next round tells apart what the first one didn't.
        let three = ["chaim@work.test", "charles@work.test", "charlie@work.test"];
        assert_eq!(of(&three), ["chi", "che", "chr"]);
        // Once the other one has its code, nothing is like this one.
        let two = ["alex@example.com", "alex-dev@example.com"];
        assert_eq!(of(&two), ["ale", "ald"]);
    }

    #[test]
    fn a_plain_code_stays_with_the_only_login_that_wants_it() {
        let names = ["alex-dev@work.test", "alex-ops@work.test", "ald@work.test"];
        assert_eq!(of(&names), ["ale", "alo", "ald"]);
    }

    #[test]
    fn one_address_has_one_code_in_every_client() {
        let given = codes([
            (Client::Claude, "claude:a", "alex@example.com"),
            (Client::Claude, "claude:b", "alex@work.test"),
            (Client::Codex, "codex:a", "Alex@Example.com"),
            (Client::Antigravity, "agy:b", "alex@work.test"),
            // The same address again, such as for a team.
            (Client::Claude, "claude:a-2", "alex@example.com"),
            (Client::Codex, "codex:a-2", "alex@example.com"),
        ]);
        let of = |ids: [&str; 2]| ids.map(|id| given[id].as_str());
        assert_eq!(of(["claude:a", "codex:a"]), ["ale", "ale"]);
        assert_eq!(of(["claude:b", "agy:b"]), ["alw", "alw"]);
        assert_eq!(of(["claude:a-2", "codex:a-2"]), ["al2", "al2"]);
    }

    fn a_name() -> impl Strategy<Value = String> {
        prop_oneof![
            // Many of these are alike.
            "(alex|alexa|al|ben|b)[.-]?(dev|ops|1|2|12)?@(example|work|home)\\.(com|test)",
            "[a-c]{0,4}[0-9]{0,3}(@[a-c]{1,2}\\.x)?",
            ".{0,12}",
        ]
    }

    proptest! {
        #[test]
        fn a_code_has_three_cells_and_names_one_login_of_a_client(
            names in proptest::collection::vec((0_usize..3, a_name()), 0..40),
        ) {
            type Login = (Client, String, String);
            fn row((client, id, name): &Login) -> (Client, &str, &str) {
                (*client, id, name)
            }
            let named = names.into_iter().enumerate();
            let logins: Vec<Login> = named
                .map(|(n, (client, name))| (Client::ALL[client], format!("id-{n}"), name))
                .collect();
            let given = codes(logins.iter().map(row));
            let mut seen = BTreeSet::new();
            for (client, id, _) in &logins {
                let code = given[id.as_str()].as_str();
                let plain = code.bytes().all(|b| b.is_ascii_alphanumeric());
                prop_assert!(code.len() == 3 && plain, "{}", code);
                prop_assert!(seen.insert((*client, code)), "{} names two logins", code);
            }
            prop_assert_eq!(&given, &codes(logins.iter().rev().map(row)));
        }
    }
}
