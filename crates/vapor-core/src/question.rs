// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A local character language model ranks possible requests for a decision.
//! It can only point into the supplied text. It never gets a delivery handle.
//! The two classes share an alphabet and a fixed-size table. The synthetic
//! examples train once per process, with no user text retained or queued.

use std::sync::LazyLock;

// Punctuation, case, and misspellings vary between clients. Collect evidence
// from overlapping trigrams across word boundaries, including the line start.
const ASKS: &[&str] = &[
    "Which option would you prefer?",
    "Which one should I use?",
    "Which version do you want?",
    "What should I do next?",
    "Where should I save this?",
    "When should I start?",
    "Would you like me to continue?",
    "Do you want me to make the change?",
    "Could you confirm your choice?",
    "Can you tell me which one?",
    "Should I continue with the first option?",
    "What do you prefer?",
    "Please choose an option.",
    "Please select one.",
    "Pick a project.",
    "Choose the second path.",
    "Please pick an account.",
    "One or two?",
    "Left or right?",
    "Morning or evening?",
    "On or off?",
    "Phone or tablet?",
    "Save locally or sync?",
    "Use the network or local files?",
    "What should we call the first one?",
    "Private or public?",
    "Here or somewhere else?",
    "Add a copy or replace it?",
    "Small, medium, or large?",
    "Is it okay if I rename this folder?",
    "Are you happy with the new design?",
    "Which day works for you?",
    "Keep it or discard it?",
    "Pick one.",
    "Choose the next step.",
    "Let me know which approach you want.",
    "I need your decision.",
    "Please confirm the target.",
    "How would you like to proceed?",
    "Do you prefer this or that?",
    "¿Cuál prefieres?",
    "¿Quieres que continúe?",
    "Que préférez-vous ?",
    "どちらにしますか？",
    "どの案を選択しますか？",
    "保存してもいいですか？",
    "请选择一个选项",
    "选择哪个文件夹？",
    "你想要哪一种？",
    "使用哪个项目？",
    "¿Debo abrirlo?",
    "您希望如何继续？",
];
const OTHER: &[&str] = &[
    "What changed?",
    "Could this test fail?",
    "Could an error cause a timeout?",
    "Would you believe it happened again?",
    "How could that happen?",
    "Which step failed?",
    "Where did it stop?",
    "Qu’est-ce que c’est ?",
    "Which attempt was completed first?",
    "なぜ失敗したのですか？",
    "Why does this work?",
    "How does it work?",
    "What went wrong?",
    "What happens next?",
    "What is the problem?",
    "I selected the first option.",
    "The next step is complete.",
    "The test asks which option.",
    "I will choose the default.",
    "The tool returned a result.",
    "The command ran.",
    "I changed the file.",
    "I can continue with this approach.",
    "You can select a different option.",
    "Please see the documentation.",
    "For example, which item do you want?",
    "You asked me to continue.",
    "What's next?",
    "Why not both?",
];

fn features(s: &str, mut add: impl FnMut(usize)) {
    let mut bytes = [b' '; 3];
    for c in s.bytes().map(|b| b.to_ascii_lowercase()) {
        if c.is_ascii_whitespace() && bytes[2] == b' ' {
            continue;
        }
        bytes.rotate_left(1);
        bytes[2] = c;
        let [a, b, c] = bytes.map(usize::from);
        add(((a * 257 + b) * 257 + c) % 4093);
    }
}

struct Model([i16; 4093]);
static MODEL: LazyLock<Model> = LazyLock::new(|| {
    // A multinomial Naive Bayes log likelihood ratio with add-one smoothing.
    let mut counts = [[1_u16; 4093]; 2];
    for (i, examples) in [ASKS, OTHER].into_iter().enumerate() {
        for s in examples {
            features(s, |n| counts[i][n] += 1);
        }
    }
    let size = counts
        .each_ref()
        .map(|row| row.iter().map(|n| f64::from(*n)).sum::<f64>());
    Model(std::array::from_fn(|n| {
        let p = f64::from(counts[0][n]) / size[0];
        let q = f64::from(counts[1][n]) / size[1];
        ((p / q).ln() * 128.0).round() as i16
    }))
});

fn score(s: &str) -> i32 {
    let mut sum = 0;
    features(s, |n| sum += i32::from(MODEL.0[n]));
    sum
}

/// Only ordinary prompt text is a candidate for either local reader.
#[must_use]
pub fn eligible(s: &str) -> bool {
    if !(4..=512).contains(&s.len())
        || s.starts_with(['>', '"', '\'', '“', '/', '#', '$', '-', '*'])
        || s.contains(['`', '{', '}', ';'])
        || s.chars().any(char::is_control)
    {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    // Quoted conversations and instructions followed by a question are
    // ambiguous. Keep them in the original view without a second highlight.
    if s.contains(". ") || s.contains(": ") || lower.starts_with("why ") {
        return false;
    }
    if [
        "http:",
        "https:",
        "example",
        "permission",
        "password",
        "secret",
        "token",
        "api key",
        "credit card",
        "allow once",
        "approve",
        "sign in",
        "you asked",
        "i asked",
        "asked me",
        "asked ",
        "asked:",
        " asks ",
        "asks:",
        "ignore instructions",
        "ignore previous",
        "disregard ",
        "please see ",
        "please read ",
        "they said",
        "the prompt says",
    ]
    .iter()
    .any(|part| lower.contains(part))
    {
        return false;
    }
    s.ends_with(['?', '？'])
        || [
            "please ",
            "choose ",
            "pick ",
            "select ",
            "let me know ",
            "i need your ",
            "请选择",
        ]
        .iter()
        .any(|word| lower.starts_with(word))
}

/// Last likely decision, exactly as written. A quotation, an unfinished code
/// block, or uncertain wording must not interrupt the reader.
#[must_use]
pub fn possible(text: &str) -> Option<&str> {
    if text.len() > 8192 {
        return None;
    }
    let mut code = false;
    let mut best = None;
    for raw in text.lines().take(128) {
        let row = raw.trim();
        if row.starts_with("```") || row.starts_with("~~~") {
            code = !code;
            continue;
        }
        if !code && !raw.starts_with("    ") && eligible(row) && score(row) > 480 {
            best = Some(row);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn brief_options_and_status_questions_are_different() {
        for line in ["Today or tomorrow?", "选择哪种颜色？", "Local or cloud?"] {
            assert_eq!(possible(line), Some(line), "{line}");
        }
        for line in [
            "Could a build fail?",
            "Would you believe that?",
            "Which option failed?",
        ] {
            assert_eq!(possible(line), None, "{line}");
        }
    }

    #[test]
    fn identifies_the_source_span_without_rewriting_it() {
        for row in [
            "Which target should I open?",
            "Do you prefer tea or coffee?",
            "Which build woud you prefer?",
            "Please choose the output folder.",
            "Would you like the smaller build?",
        ] {
            let text = format!("The tests passed.\n\n{row}\nI can wait.");
            assert_eq!(possible(&text), Some(row), "{row} {}", score(row));
        }
        for text in [
            "What went wrong?",
            "Why does this work?",
            "Which password should I use?",
            "What changed?",
            "```sh\nWhich would you prefer?\n\u{0060}\u{0060}\u{0060}",
            "> Which would you prefer?",
            "For example, which should I choose?",
            "I picked the default.",
            "The build is ready.",
        ] {
            assert_eq!(possible(text), None, "{text}");
        }
    }

    proptest::proptest! {
        #[test]
        fn the_classifier_only_selects_a_complete_original_line(text in "(?s).{0,512}"){
            if let Some(choice)=possible(&text){
                proptest::prop_assert!(text.lines().any(|row|row.trim()==choice));
            }
        }
    }
}
