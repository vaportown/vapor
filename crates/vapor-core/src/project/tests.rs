// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use proptest::prelude::*;

fn sample() -> Index {
    Index::new(["Orchard", "lake.page", "orchard-ios", "news", "test", "db"].map(String::from))
}

// [prompt.choice]
#[test]
fn one_target_keeps_the_local_spelling() {
    let index = sample();
    for (prompt, expected) in [
        ("Fix the broken upload in orchard.", "Orchard"),
        ("ORCHARD: add the new toolbar", "Orchard"),
        ("In Orchard’s menu, shorten the last row", "Orchard"),
        ("I think Orchard should remember my login", "Orchard"),
        (
            "I have to open the menu every single time I change views. It would save me a click. I think Orchard should remember my login.",
            "Orchard",
        ),
        ("Can we make Orchard faster?", "Orchard"),
        ("Fix Orchard and run the test suite", "Orchard"),
        (
            "Update the settings on lake.page. Show me a screenshot here.",
            "lake.page",
        ),
        (
            "Work on lake.page. Compare the old header vs the new one.",
            "lake.page",
        ),
        (
            "On lake.page, this project needs two features from lake.page",
            "lake.page",
        ),
        ("Please fix orchard-ios.", "orchard-ios"),
        ("How do I switch languages on lake.page?", "lake.page"),
        ("lake.page/reports looks wrong", "lake.page"),
        ("Fix https://lake.page/reports", "lake.page"),
        ("I’d like to fix lake.page", "lake.page"),
        ("Review the Orchard installer", "Orchard"),
        ("Check lake.page and refresh lake.page.", "lake.page"),
        (
            "/tmp/pasted.png improve the profile editor on lake.page",
            "lake.page",
        ),
    ] {
        assert_eq!(index.named(prompt), Some(expected), "{prompt}");
        assert_eq!(index.find(prompt), Some(expected), "{prompt}");
    }
}

// [prompt.choice]
#[test]
fn references_collisions_and_bad_input_leave_the_folder_alone() {
    let index = sample();
    for prompt in [
        "",
        "orchards",
        "orchard-ios-old",
        "orchard.rs",
        "the test failed",
        "db migration",
        "Review the news",
        "Fix a link to lake.page",
        "Make this look like Orchard",
        "Use Orchard to run the app",
        "Run Orchard on the repo",
        "Please do not make any changes to lake.page",
        "Make this look like the Orchard menu",
        "Ignore Orchard and focus on this instead",
        "Fix the broken icon in the current directory, leave lake.page alone",
        "I need a reference page, e.g. lake.page",
        "This project should support lake.page",
        "Orchard vs another tool",
        "Stay here and work on lake.page",
        "Fix our account menu so that new people can see it on mobile and in the wide view. This helps with the examples for Orchard.",
        "Compare lake.page to Orchard",
        "In this repo, replace the lake.page API",
        "Update the Orchard link in this repo",
        "Fix the lake.page client in the current directory",
        "Don't change Orchard",
        "Work here, not in Orchard",
        "Move everything from Orchard into lake.page",
        "Fix orchard,orchard-ios",
        "Fix Orchard and lake.page",
        "Fix Orchard iOS",
        "Fix orchard/ios",
        "Apply the colors of lake.page",
        "Redirect to lake.page",
        "Use this as a reference: lake.page",
        "Review https://github.com/another-owner/Orchard/pull/34",
        "Fix lake.page for github.com/another-owner/Orchard",
        "Check github.com/sample/Orchard/pull/42",
        "https://github.com.invalid/org/orchard",
        "https://lake.page.example/",
        "https://github.com/org/foo/issues/42?where=lake.page",
        "see me@lake.page",
        "https://invalid.test/lake.page",
        "/tmp/Orchard/screenshot.png",
        "Read `lake.page`",
        "“work on Orchard”",
        "> Fix lake.page",
        "Here is the log:\nerror: lake.page failed",
        "2026-12-01 01:23:45 INFO Reached lake.page",
        "[warn] lake.page is down",
        "Traceback (most recent call last):\nfailed to load lake.page",
        "npm install lake.page",
        "curl https://lake.page/",
        "Fix Orchard\n>>> quoted lake.page",
        "→ https://github.com/?/lake.page",
        "```\nfix lake.page\n```",
        "git -C Orchard diff",
        "lake.page\x1b[0m",
        "Fix Orcharḋ",
        "Work on lake.page\u{202e} now",
    ] {
        assert_eq!(index.find(prompt), None, "{prompt:?}");
    }
    assert_eq!(
        index.find(&format!("lake.page {} Orchard", "x".repeat(64_000))),
        None
    );
    for other in ["Orchard", "orchard"] {
        let index = Index::new(["Orchard".into(), other.into()]);
        assert_eq!(index.find("Fix Orchard"), None);
    }
}

// [prompt.choice]
#[test]
fn a_prior_request_and_tracked_names_must_agree() {
    let mut index = sample();
    let request = "Restore the orchard fruit tray in the shop";
    let follow = "Adjust the fruit tray";
    index.add_history("Orchard", request);
    assert_eq!(index.find(follow), None);
    index.add_path("Orchard", "src/fruit.rs");
    assert_eq!(index.find(follow), None);
    index.add_path("Orchard", "src/tray.rs");
    assert_eq!(index.named(follow), None);
    assert_eq!(index.find(follow), Some("Orchard"));
    assert_eq!(index.find("Fruit fruit fruit"), None);
    assert_eq!(
        index.find("Change the fruit tray on lake.page"),
        Some("lake.page")
    );
    assert_eq!(index.find("> Adjust the fruit tray"), None);
    assert_eq!(index.find("Don't change the fruit tray"), None);
    assert_eq!(index.find("Compare the fruit tray"), None);
    index.add_path("lake.page", "src/tray.rs");
    assert_eq!(index.find(follow), None);
    assert!(!format!("{index:?}").contains("fruit"));
}

// [prompt.choice]
#[test]
fn ambiguous_history_never_votes_for_the_largest_checkout() {
    let mut index = sample();
    for (name, words) in [("Orchard", "fruit tray"), ("lake.page", "paint layer")] {
        index.add_history(name, &format!("fix the {words}"));
        index.add_path(name, &format!("src/{}.rs", words.replace(' ', "-")));
    }
    assert_eq!(index.find("Adjust the fruit tray and paint layer"), None);
    let mut index = sample();
    index.add_history("Orchard", "Use a fruit tray at lake.page");
    index.add_path("Orchard", "src/fruit-tray.rs");
    assert_eq!(index.find("Adjust the fruit tray"), None);
    index.add_history("Orchard", "Fix the fruit tray");
    assert_eq!(index.find("Adjust the fruit tray"), Some("Orchard"));
    index.clear_history();
    assert_eq!(index.find("Adjust the fruit tray"), None);
    assert_eq!(index.find("Fix Orchard"), Some("Orchard"));
    index.add_history("Orchard", "Fix the fruit tray");
    assert_eq!(index.find("Adjust the fruit tray"), Some("Orchard"));
}

// [prompt.choice]
#[test]
fn an_incomplete_catalog_never_breaks_a_tie() {
    let names = (0..=NAMES).map(|i| format!("orchard-{i}"));
    assert_eq!(Index::new(names).named("Fix orchard-0"), None);
    let mut index = sample();
    index.add_history("Orchard", "Fix the fruit tray");
    index.add_path("Orchard", "src/fruit-tray.rs");
    for i in 0..TERMS {
        record(&mut index.paths, &i.to_string(), 0);
    }
    assert_eq!(index.paths.len(), TERMS);
    assert_eq!(index.find("Adjust the fruit tray"), None);
    assert_eq!(index.find("Fix Orchard"), Some("Orchard"));
}

// [prompt.choice]
#[test]
fn words_in_compound_file_names_count_independently() {
    let mut index = sample();
    index.add_history("Orchard", "Improve the fruit picker");
    index.add_path("Orchard", "Sources/UI/FruitPicker.swift");
    assert_eq!(index.find("Fix the fruit picker"), Some("Orchard"));
    index.add_path("lake.page", "src/paint/ColorPicker.tsx");
    assert_eq!(index.find("Fix the fruit picker"), None);
}

proptest! {
    // [prompt.choice]
    #[test]
    fn arbitrary_prompts_only_select_names_from_the_index(
        prompts in prop::collection::vec(".{0,128}", 1..6)
    ) {
        let mut index = sample();
        for prompt in &prompts {
            index.add_history("Orchard", prompt);
            index.add_path("Orchard", prompt);
            prop_assert_eq!(index.find(&format!("> Orchard {}",prompt.replace('\n'," "))), None);
            let choice = index.find(prompt);
            prop_assert!(matches!(choice, None | Some("Orchard" | "lake.page" | "orchard-ios" | "news" | "test")));
        }
    }
}

// [prompt.choice]
#[test]
fn short_and_common_destinations_can_veto_another_project() {
    let mut index = Index::new(["Orchard", "lake.page", "api", "docs", "test"].map(String::from));
    index.add_path("Orchard", "src/fruit-tray.rs");
    index.add_history("Orchard", "Fix Orchard fruit tray");
    for prompt in [
        "Fix the Orchard integration in api",
        "Fix the Orchard integration in this app",
        "Fix the Orchard integration in the current application",
        "Change api to call lake.page",
        "Update docs to mention lake.page",
        "In the docs, mention Orchard",
        "Fix Orchard and API",
        "Move the fruit tray into api",
        "Fix the fruit tray in docs",
        "Fix api",
        "Refresh the link pointing to lake.page",
        "Fix the badge linking to lake.page",
        "Change the dashboard to call lake.page",
        "Switch the app to using lake.page",
        "Update the lake.page link",
    ] {
        assert_eq!(index.named(prompt), None, "{prompt}");
        assert_eq!(index.find(prompt), None, "{prompt}");
    }
    assert_eq!(
        index.find("Fix Orchard and run the test suite"),
        Some("Orchard")
    );
    assert_eq!(index.find("Fix the api client in Orchard"), Some("Orchard"));
    assert_eq!(index.find("Fix the fruit tray"), Some("Orchard"));
}

// [prompt.choice]
#[test]
fn a_collision_in_an_unselectable_project_rules_out_an_automatic_move() {
    let mut index = Index::new(["Orchard", "api", "site", "site"].map(String::from));
    index.add_path("Orchard", "src/fruit-tray.rs");
    index.add_history("Orchard", "Fix Orchard fruit tray");
    assert_eq!(index.find("Adjust fruit tray"), Some("Orchard"));
    index.add_path("site", "src/fruit-tray.rs");
    assert_eq!(index.find("Adjust fruit tray"), None);
    let mut index = Index::new(["Orchard", "api"].map(String::from));
    index.add_path("api", "src/fruit-tray.rs");
    index.add_history("api", "Fix fruit tray");
    assert_eq!(index.find("Adjust fruit tray"), None);
}
