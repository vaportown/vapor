// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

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
    "Want me to leave it here?",
    "OK to send it?",
    "Is this what you expected?",
    "Ready to publish?",
    "How many do you need?",
    "Mind if I start?",
    "Would you mind choosing a name?",
    "Please confirm before I proceed.",
    "Do you want to keep that value?",
    "Pick the target folder.",
    "Select the destination.",
    "One, two, or three?",
    "¿Prefieres otro color?",
    "¿Quieres que use otro nombre?",
    "¿Debo continuar?",
    "Voulez-vous essayer la suite ?",
    "Send a copy or leave it alone?",
    "What do you think of that?",
    "What would be a good name?",
    "Pick any two items.",
    "Select all that apply.",
    "Please choose your favorite.",
    "Which would you rather keep?",
    "Is it time to try again?",
    "What if we move it to next week?",
    "Should we stop if one fails?",
    "Is that what you had in mind?",
    "このまま進めましょうか？",
    "いつ始めますか？",
    "你更喜欢哪个？",
    "어느 쪽을 선택하시겠어요?",
    "계속할까요?",
    "Вы хотите продолжить?",
    "Can I go ahead?",
    "What date works for you?",
    "Who should I invite?",
    "What's your preferred format?",
    "Which do you like best?",
    "Should we include it by default?",
    "Is there another time you prefer?",
    "What name would fit?",
    "Would a shorter delay work for you?",
    "Can you confirm the details?",
    "Send me your choice.",
    "Tell me where to start.",
    "Say yes or no.",
    "Do u want a copy?",
    "OK to keep this?",
    "Soll ich weitermachen?",
    "Welche Variante möchtest du?",
    "Zal ik doorgaan?",
    "Czy mam zacząć?",
    "¿Qué opción prefieres?",
    "要继续吗？",
    "你喜欢哪一个？",
    "請選擇一個項目",
    "진행할까요?",
    "어떤 걸 원하세요?",
    "Какой вариант вам подходит?",
    "هل تريد الاستمرار؟",
    "क्या मैं आगे बढ़ूँ?",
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
    "Please note this detail.",
    "Please wait a moment.",
    "Please check the manual.",
    "Please restart after the update.",
    "Let me know if you need anything else.",
    "Select is a keyword.",
    "Pick is the default value.",
    "Was this the cause?",
    "What does this error mean?",
    "How do the tests work?",
    "Did that work?",
    "Where did the job fail?",
    "Has the upload finished?",
    "Which file is missing?",
    "¿Por qué cambió eso?",
    "なぜ処理が止まったのか？",
    "何が起こりましたか？",
    "为什么会出错？",
    "어떻게 실행하나요?",
    "Почему так произошло?",
    "ماذا حدث؟",
    "لماذا فشل الاختبار؟",
    "यह क्यों हुआ?",
    "Co się zmieniło?",
    "¿Qué pasó aquí?",
    "Let me know if anything else comes up.",
    "Select all is available.",
    "I can do that whenever you like.",
    "Can you believe the timing?",
    "Is that any surprise?",
    "How would a race happen?",
    "Would a timeout affect the result?",
    "What does this option do?",
    "Do you remember what it was?",
    "What would that require?",
    "How could this be possible?",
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

/// [queue.changed] Run the same check in the editor and at dispatch
/// so a refused answer stays available for correction in Needs you.
#[must_use]
pub fn terminal_edit_problem(text: &str) -> Option<&'static str> {
    if text.len() > 4000 {
        Some("Use up to 4,000 bytes, or choose Open to finish in the client.")
    } else if text.is_empty()
        || text.trim() != text
        || text.contains('\t')
        || crate::typed_input::check(text).is_err()
    {
        Some("Write one line, or choose Open to finish in the client.")
    } else {
        None
    }
}

/// [queue.unsure] The session can hand an answer to the person's local
/// editor on request. Never export a partial or redacted draft.
#[must_use]
pub fn shareable(text: &str) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= 4000
        && text
            .split('\n')
            .all(|line| crate::typed_input::check(line).is_ok())
        && crate::secrets::hidden(text).is_empty()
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
    if s.contains(". ")
        || s.contains(": ")
        || ["why ", "¿por qué ", "なぜ", "لماذا ", "почему "]
            .iter()
            .any(|prefix| lower.starts_with(prefix))
    {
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
        "would you believe",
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
    s.ends_with(['?', '？', '؟'])
        || [
            "please ",
            "choose ",
            "pick ",
            "select ",
            "let me know ",
            "i need your ",
            "请选择",
            "請選擇",
            "send me ",
            "tell me ",
            "say yes ",
            "do u want ",
            "do you want ",
        ]
        .iter()
        .any(|word| lower.starts_with(word))
}

/// Rank the uncertain lines locally before asking for a second opinion.
/// The caller filters the whole preview for secrets and code blocks.
/// A larger preview or a confident match needs no second reader.
#[must_use]
pub fn uncertain(text: &str) -> Option<&str> {
    if text.len() > 4096 || text.lines().count() > 32 || possible(text).is_some() {
        return None;
    }
    text.lines()
        .filter(|s| !s.starts_with("    "))
        .map(str::trim)
        .filter(|s| eligible(s))
        .max_by_key(|s| score(s))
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

    // [queue.unsure] Keep the original line breaks, including a final one.
    #[test]
    fn a_private_answer_is_shared_only_if_its_whole_text_can_be_edited() {
        assert!(shareable("Both 🧭\nOne more line\n"));
        assert!(shareable(&"東".repeat(4000)));
        for refused in [
            "",
            " \n ",
            "a\u{1b}b",
            "a\rb",
            "one\npassword=example-marker-123",
            "\u{202e}abc",
            &"a".repeat(4001),
        ] {
            assert!(!shareable(refused));
        }
    }
    // [queue.unsure]
    #[test]
    fn only_uncertain_requests_get_a_second_look() {
        assert_eq!(uncertain("Where should I save this?"), None);
        assert_eq!(uncertain("    What happened?"), None);
        assert_eq!(uncertain(&"What happened?\n".repeat(33)), None);
        assert_eq!(
            uncertain("When does the meter refill?\nOption two then?"),
            Some("Option two then?")
        );
    }

    #[test]
    fn decision_benchmark() {
        let mut seen = std::collections::BTreeSet::new();
        let mut counts = [0_usize; 4];
        for row in include_str!("../tests/fixtures/question-lines.txt").lines() {
            if row.starts_with("# ") {
                continue;
            }
            let (label, text) = row.split_once(' ').unwrap();
            assert!(matches!(label, "+" | "-"));
            assert!(
                seen.insert(text) && !ASKS.contains(&text) && !OTHER.contains(&text),
                "duplicate {text}"
            );
            let pick = possible(text);
            assert!(pick.is_none_or(|line| line == text));
            counts[usize::from(label == "+") * 2 + usize::from(pick.is_some())] += 1;
        }
        let [quiet, false_alerts, missed, found] = counts;
        assert_eq!((quiet + false_alerts, missed + found), (100, 100));
        println!("[TN FP FN TP] {counts:?}");
        assert!(found >= 75 && false_alerts <= 6, "{counts:?}");
    }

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
            let certain = possible(&text);
            let tentative = uncertain(&text);
            proptest::prop_assert!(certain.is_none() || tentative.is_none());
            if let Some(choice) = certain.or(tentative) {
                proptest::prop_assert!(text.lines().any(|row|row.trim()==choice));
                proptest::prop_assert!(eligible(choice));
            }
        }
    }
}
