// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::collections::{BTreeMap, BTreeSet};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

fn take_cells<'a>(parts: impl Iterator<Item = &'a str>, limit: usize) -> Vec<&'a str> {
    let mut width = 0;
    parts
        .take_while(|part| {
            width += part.width();
            width <= limit
        })
        .collect()
}

/// Preserve whole grapheme clusters on both sides of the omission.
fn middle(label: &str, limit: usize) -> String {
    if label.width() <= limit {
        return label.to_owned();
    }
    if limit == 0 {
        return String::new();
    }
    let room = limit - 1;
    let tail = take_cells(label.graphemes(true).rev(), room / 2);
    let left = room - tail.iter().map(|part| part.width()).sum::<usize>();
    let head = take_cells(label.graphemes(true), left).concat();
    format!("{head}…{}", tail.into_iter().rev().collect::<String>())
}

fn words(name: &str) -> impl DoubleEndedIterator<Item = &str> {
    name.split(|c: char| c.is_whitespace() || matches!(c, '-' | '_' | '/' | '.'))
        .filter(|w| !w.is_empty())
}

fn initial(name: &str, limit: usize) -> String {
    if name.width() <= limit {
        return name.to_owned();
    }
    let mut words = words(name);
    if let (Some(first), Some(last)) = (words.next(), words.next_back()) {
        let ends = format!("{first}…{last}");
        if ends.width() <= limit {
            return ends;
        }
    }
    middle(name, limit)
}

/// Remove words all the names have in common at each end. Comparing the
/// entire group preserves both coordinates in e.g. api/web × north/south.
fn distinct_parts(group: &[(String, &str)], limit: usize) -> Vec<String> {
    let parts: Vec<Vec<_>> = group
        .iter()
        .map(|(name, _)| words(name).collect())
        .collect();
    let first = &parts[0];
    let shortest = parts.iter().map(Vec::len).min().unwrap_or_default();
    let prefix = (0..shortest)
        .take_while(|&i| parts.iter().all(|p| p[i] == first[i]))
        .count();
    let suffix = (0..shortest - prefix)
        .take_while(|&i| {
            parts
                .iter()
                .all(|p| p[p.len() - 1 - i] == first[first.len() - 1 - i])
        })
        .count();
    parts
        .iter()
        .zip(group)
        .map(|(parts, (name, _))| {
            let inner = &parts[prefix..parts.len() - suffix];
            if inner.is_empty() {
                initial(name, limit)
            } else {
                middle(&inner.join("…"), limit)
            }
        })
        .collect()
}

/// Compact labels for projects shown together. The full identifiers remain
/// available for actions, search and accessibility.
// spec[impl ui.chip.project-label]
pub fn project_labels<'a>(
    names: impl Iterator<Item = &'a str>,
    limit: usize,
) -> BTreeMap<&'a str, String> {
    let mut groups: BTreeMap<String, Vec<(String, &str)>> = BTreeMap::new();
    for original in names.collect::<BTreeSet<_>>() {
        let name = original
            .chars()
            // Keep the text's intrinsic direction and joined graphemes. Explicit
            // bidi controls can instead reorder other text in the session row.
            .filter(|c| {
                !c.is_control()
                    && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
            .collect::<String>()
            .trim()
            .to_lowercase();
        groups
            .entry(initial(&name, limit))
            .or_default()
            .push((name, original));
    }

    let mut labels = BTreeMap::new();
    let mut used = BTreeSet::new();
    // Reserve all unambiguous literal labels first. An elision can match
    // another project's real name, including one containing an ellipsis.
    for (base, group) in &groups {
        if let [(_, original)] = group.as_slice() {
            labels.insert(*original, base.clone());
            used.insert(base.clone());
        }
    }
    let mut ordinal = 1usize;
    for (_, group) in groups.into_iter().filter(|(_, g)| g.len() > 1) {
        let candidates = distinct_parts(&group, limit);
        for ((_, original), mut candidate) in group.into_iter().zip(candidates) {
            if limit > 0 && !used.insert(candidate.clone()) {
                // Only identical normalized text or a final, width-limited
                // collision needs a numbered label. Keep the readable prefix.
                loop {
                    let suffix = ordinal.to_string();
                    ordinal += 1;
                    if suffix.len() > limit {
                        break;
                    }
                    let head = take_cells(
                        candidate.graphemes(true),
                        limit.saturating_sub(suffix.len() + 1),
                    )
                    .concat();
                    let marked = if head.width() == 0 {
                        suffix
                    } else {
                        format!("{head}…{suffix}")
                    };
                    if used.insert(marked.clone()) {
                        candidate = marked;
                        break;
                    }
                }
            }
            labels.insert(original, candidate);
        }
    }
    labels
}

#[cfg(test)]
mod tests {
    use super::*;

    proptest::proptest! {
        #[test]
        fn labels_are_deterministic_and_fit_for_arbitrary_names(
            // Compile the default String pattern once for the entire test.
            names in proptest::collection::vec(
                proptest::string::string_regex(proptest::prelude::any::<String>()).unwrap(),
                0..24,
            ),
            cells in 0usize..48,
        ) {
            let names = names.iter().map(String::as_str);
            let labels = project_labels(names.clone(), cells);
            proptest::prop_assert!(labels.values().all(|label| label.width() <= cells));
            proptest::prop_assert_eq!(labels, project_labels(names.rev(), cells));
        }
    }

    #[test]
    fn a_zero_width_prefix_leaves_the_last_cell_for_the_collision_number() {
        let names = ["\u{0bd7} \u{fffc}", "\u{0bd7}🪀", ""];
        let labels = project_labels(names.into_iter(), 1);
        assert!(
            labels.values().all(|label| label.width() <= 1),
            "{labels:?}"
        );
        assert_eq!(labels[names[1]], "1");
    }

    #[test]
    fn keeps_short_labels_and_disambiguates_matching_slug_ends() {
        let names = [
            "Some-long-Slug",
            "VAPOR",
            "plan-client-north-work",
            "plan-client-south-work",
            "plan-client-north-work",
        ];
        let labels = project_labels(names.into_iter(), 11);
        assert_eq!(labels[names[0]], "some…slug");
        assert_eq!(labels[names[1]], "vapor");
        assert_ne!(labels[names[2]], labels[names[3]]);
        assert!(labels[names[2]].contains("nor"));
        assert!(labels[names[3]].contains("sou"));
        assert!(labels.values().all(|label| label.width() <= 11));
        assert_eq!(labels, project_labels(names.into_iter().rev(), 11));
    }

    #[test]
    fn two_shared_middle_words_still_distinguish_all_four_projects() {
        let names = [
            "plan-api-north-work",
            "plan-api-south-work",
            "plan-web-north-work",
            "plan-web-south-work",
        ];
        let labels = project_labels(names.into_iter(), 12);
        assert_eq!(
            labels.values().collect::<BTreeSet<_>>().len(),
            4,
            "{labels:?}"
        );
        assert!(labels.values().all(|label| label.width() <= 12));
    }

    #[test]
    fn embedded_direction_controls_do_not_change_neighboring_session_labels() {
        let name = "عَرَبِيّ\u{061c}\u{200e}\u{200f}-\u{202a}\u{202b}\u{202c}\u{202d}\u{202e}API\u{2066}\u{2067}\u{2068}\u{2069}-👩‍💻";
        let labels = project_labels([name, "Neighbor"].into_iter(), 32);
        assert_eq!(labels[name], "عَرَبِيّ-api-👩‍💻");
        assert_eq!(labels["Neighbor"], "neighbor");
    }

    #[test]
    fn clipping_preserves_graphemes_and_respects_terminal_width() {
        for limit in 0..17 {
            let labels = project_labels(
                [
                    "界面-👩‍💻-工具",
                    "界面-🧑‍🔬-工具",
                    "e\u{301}clair-long",
                    "mixed\ntext",
                ]
                .into_iter(),
                limit,
            );
            assert!(
                labels
                    .values()
                    .all(|label| label.width() <= limit && !label.contains(['\n', '\u{fffd}']))
            );
            assert!(
                !labels
                    .values()
                    .any(|label| label.starts_with('\u{301}') || label.ends_with('\u{200d}'))
            );
        }
    }
}
