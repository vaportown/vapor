// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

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
        ("Work on Orchard. Which option do we use here?", "Orchard"),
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
            prop_assert!(matches!(choice, None | Some("Orchard" | "lake.page" | "orchard-ios" | "news" | "test" | "db")));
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

// [prompt.choice]
#[test]
fn a_project_name_is_not_an_instruction_to_switch() {
    let index = Index::new(
        [
            "review",
            "Help",
            "cache",
            "store",
            "Orchard",
            "lake.page",
            "wire-kit",
            "db",
        ]
        .map(String::from),
    );
    for prompt in [
        "Review the changes from yesterday",
        "Review project dependencies",
        "Please review project dependencies",
        "Can you review project dependencies?",
        "Fix Orchard and Review",
        "Orchard Express needs a new menu",
        "Help me figure out this test failure",
        "Store the result on disk",
        "Fix the cache invalidation bug",
        "Upgrade our dependency on wire-kit",
        "Please do not make any edits whatsoever to lake.page",
        "Don't change a single thing in Orchard",
        "Replace the URL with https://lake.page/settings",
        "Fix the Orchard import here",
        "Add support for Orchard to our exporter",
        "Sample task:\nFix Orchard",
        "Orchard & db both need the fix",
        "Orchard? No, cancel that",
        "Check the copy in this checkout against lake.page",
        "Fix the typo in docs for https://lake.page",
        "pnpm add wire-kit",
        "See the chart at lake.page",
    ] {
        assert_eq!(index.find(prompt), None, "{prompt}");
    }
}

// [prompt.choice]
#[test]
fn a_repository_label_disambiguates_short_names_and_ordinary_words() {
    let index = Index::new(["review", "db", "wire-kit", "Orchard", "api"].map(String::from));
    for (prompt, target) in [
        ("Fix project db's migrations", "db"),
        ("In the api repository, restore the header", "api"),
        ("Open the Review repo", "review"),
        ("Please fix the Review repo", "review"),
        ("Please add two menus to Orchard", "Orchard"),
        ("Debug Orchard's onboarding flow", "Orchard"),
    ] {
        assert_eq!(index.named(prompt), Some(target), "{prompt}");
    }
    assert_eq!(index.named("db migration"), None);
    assert_eq!(index.named("fix api"), None);
    assert_eq!(index.named("Fix project db and project api"), None);
    assert_eq!(index.named("Use the api repo as a reference"), None);
}

// [prompt.choice]
#[test]
fn a_history_word_does_not_join_unrelated_files() {
    let mut index = sample();
    index.add_path("Orchard", "src/RibbonDisplay.ts");
    index.add_path("Orchard", "src/BalanceSheet.ts");
    index.add_history("Orchard", "Fix the balance sheet in Orchard");
    assert_eq!(index.find("Show the balance as a ribbon"), None);
    assert_eq!(
        index.find("Make the dashboard look like the balance sheet"),
        None
    );
    assert_eq!(index.find("Fix BalanceSheet.ts"), Some("Orchard"));
    assert_eq!(index.find("Fix BalanceSheet.ts in the current repo"), None);
    assert_eq!(index.find("Fix the balance sheet"), Some("Orchard"));
}

// [prompt.choice]
#[test]
fn a_later_correction_can_withdraw_a_destination() {
    let index = sample();
    for prompt in [
        "Please fix Orchard. Actually, don't edit Orchard",
        "Fix Orchard. Actually, don't modify Orchard.",
        "Fix Orchard. No, don't touch the Orchard code.",
        "Fix Orchard. No, don't touch Orchard after all.",
        "Fix Orchard. Actually avoid the Orchard repo.",
        "Fix Orchard. Never mind.",
        "Work on Orchard. Stay in this folder.",
    ] {
        assert_eq!(index.named(prompt), None, "{prompt}");
        assert_eq!(index.find(prompt), None, "{prompt}");
    }
    assert_eq!(
        index.find("Fix Orchard. Make the menu look like the sidebar."),
        Some("Orchard")
    );
}

proptest! {
    // [prompt.choice]
    #[test]
    fn catalog_order_never_resolves_an_ambiguous_request(
        prefix in "[a-z]{3,10}", suffix in 0u16..1000
    ) {
        let a = format!("{prefix}-{suffix}");
        let b = format!("{prefix}-{}-tools", suffix);
        let projects = [a.clone(), b.clone(), String::from("review"), String::from("repo")];
        for index in [Index::new(projects.clone()), Index::new(projects.into_iter().rev())] {
            prop_assert_eq!(index.find(&format!("In the {a} repo, fix the menu")), Some(a.as_str()));
            prop_assert_eq!(index.find("In the review repo, fix the menu"), Some("review"));
            prop_assert_eq!(index.find(&format!("Fix {a} and {b}")), None);
            prop_assert_eq!(index.find(&format!("Update {b} or {a}")), None);
            prop_assert_eq!(index.find(&format!("Do not touch {a}")), None);
            prop_assert_eq!(index.find(&format!("Create a new repo called {a}")), None);
            prop_assert_eq!(index.find(&format!("Fix {a}. Instead stay here")), None);
        }
    }
}

// [prompt.choice]
#[test]
fn distinctive_two_word_names_need_one_spelling_and_a_boundary() {
    let index = Index::new(["Quartz-Tools", "Silver_Grove", "beta"].map(String::from));
    for (prompt, name) in [
        ("Fix the menu in Quartz Tools", "Quartz-Tools"),
        ("Silver Grove's panel is broken", "Silver_Grove"),
    ] {
        assert_eq!(index.find(prompt), Some(name), "{prompt}");
    }
    for prompt in [
        "Fix the quartz tools",
        "Fix Quartz. Tools are broken.",
        "Fix Quartz, Tools are broken.",
        "Fix Quartz /tmp/clipboard.png Tools",
        "Fix Quartz Tools and Silver Grove",
        "Don't fix Quartz Tools",
        "Use Quartz Tools for comparison",
        "Use a picture from Silver Grove",
    ] {
        assert_eq!(index.find(prompt), None, "{prompt}");
    }
    for other in ["Quartz", "Quartz_Tools", "quartz-tools", "Tools"] {
        let index = Index::new(["Quartz-Tools".to_owned(), other.to_owned()]);
        assert_eq!(index.find("Fix Quartz Tools"), None, "{other}");
    }
}

// [prompt.choice]
#[test]
fn a_reference_or_verb_does_not_identify_a_checkout() {
    let index = Index::new(["Orchard", "lake.page", "rust", "plan", "sync"].map(String::from));
    for prompt in [
        "I like how Orchard does that. Can we borrow the idea?",
        "We should link the footer directly to the releases page at lake.page",
        "Make the dashboard look more like that on lake.page",
        "Plan our next release",
        "Sync the folders",
        "Rewrite that part in Rust",
    ] {
        assert_eq!(index.find(prompt), None, "{prompt}");
    }
    for prompt in [
        "Can you see why Orchard won't start?",
        "Fix the dialog inside Orchard",
        "Move the button up on the lake.page homepage",
    ] {
        assert!(index.find(prompt).is_some(), "{prompt}");
    }
}

// [prompt.choice]
#[test]
fn a_long_path_cannot_hide_a_collision() {
    let mut index = sample();
    index.add_history("Orchard", "Adjust the fruit tray");
    index.add_path("Orchard", "fruit-tray.rs");
    assert_eq!(index.find("Adjust the fruit tray"), Some("Orchard"));
    index.add_path("lake.page", &format!("{}fruit-tray.rs", "src/".repeat(150)));
    assert_eq!(index.find("Adjust the fruit tray"), None);
    assert_eq!(index.find("Fix Orchard"), Some("Orchard"));
}

// [prompt.choice]
#[test]
fn a_longer_product_name_a_person_and_a_tool_are_not_destinations() {
    let index = Index::new(
        [
            "silver-grove",
            "silvergrove-web",
            "alex",
            "devtools",
            "workers",
            "friday",
            "orchard-api",
            "ash",
        ]
        .map(String::from),
    );
    for prompt in [
        "Silver Grove Web needs a new theme",
        "Alex sent me a failing example",
        "Alex said it's broken on the staging server",
        "How many workers does it start?",
        "We present on Friday. Please fix login.",
        "Open devtools and inspect the timeline",
    ] {
        assert_eq!(index.find(prompt), None, "{prompt}");
    }
    for (prompt, target) in [
        ("Switch to ash and check the build", "ash"),
        ("Go to orchard-api and debug the regression", "orchard-api"),
        ("Hop into orchard-api for the next change", "orchard-api"),
        ("Check out orchard-api and find the bug", "orchard-api"),
        ("In the Friday repo, improve the event editor", "friday"),
    ] {
        assert_eq!(index.find(prompt), Some(target), "{prompt}");
    }
}

// [prompt.choice]
#[test]
fn navigation_to_a_control_can_be_a_step_in_a_task() {
    let index = Index::new(["settings", "browser", "docs"].map(String::from));
    for prompt in [
        "Go to settings and tap my account",
        "Switch to browser and test the toolbar",
    ] {
        assert_eq!(index.find(prompt), None, "{prompt}");
    }
    assert_eq!(index.find("cd into docs and fix the logo"), Some("docs"));
}

// [prompt.choice]
#[test]
fn a_correction_need_not_repeat_the_repository_label() {
    let names = ["docs", "api", "go", "db", "review", "Orchard", "wire-kit"];
    let index = Index::new(names.map(String::from));
    for name in names {
        let start = format!("In the {name} repo, fix the menu.");
        assert_eq!(index.named(&start), Some(name));
        for correction in [
            format!("Actually, don't modify {name}."),
            format!("Leave {name} alone."),
            format!("No, don't touch the {name} code."),
        ] {
            for prompt in [
                format!("{start} {correction}"),
                format!("{correction} {start}"),
            ] {
                assert_eq!(index.named(&prompt), None, "{prompt}");
                assert_eq!(index.find(&prompt), None, "{prompt}");
            }
        }
    }
}

// [prompt.choice]
#[test]
fn a_new_repository_cannot_reuse_an_existing_checkout() {
    let mut index = sample();
    index.add_path("Orchard", "src/fruit-tray.rs");
    index.add_history("Orchard", "Fix the fruit tray");
    for prompt in [
        "Create a new repository named Orchard",
        "Let's make a new private Orchard repo",
        "Start a new repo for Orchard",
        "Create the Orchard repository",
        "I have the Orchard repo. Create a new repo called Orchard for the rewrite.",
        "Create a new project for the fruit tray",
        "Which Orchard checkout should I work in?",
    ] {
        assert_eq!(index.named(prompt), None, "{prompt}");
        assert_eq!(index.find(prompt), None, "{prompt}");
    }
    for prompt in [
        "In the Orchard repo, create a new file",
        "Open the Orchard checkout",
        "In the Orchard repository, add a new menu",
    ] {
        assert_eq!(index.find(prompt), Some("Orchard"), "{prompt}");
    }
}

// [prompt.choice]
#[test]
fn the_person_can_keep_work_here_before_or_after_naming_a_project() {
    let index = sample();
    for prompt in [
        "Fix Orchard. Actually, keep working here.",
        "Do it here. Fix Orchard",
        "I found the same problem in Orchard. Can you look here?",
        "Work on Orchard. No, stay in this directory.",
        "Fix Orchard. Actually, don't switch folders.",
        "The menu in Orchard would be a good reference for ours",
    ] {
        assert_eq!(index.find(prompt), None, "{prompt}");
    }
    assert_eq!(
        index.find("Fix Orchard. Show me a screenshot here."),
        Some("Orchard")
    );
}

// [prompt.choice]
#[test]
fn a_person_or_tool_is_not_the_destination_by_default() {
    let index = Index::new(["Robin", "Orchard", "Xcode"].map(String::from));
    for prompt in [
        "Robin needs a diagram for the team meeting",
        "Robin mentioned that the footer is hard to read",
        "Xcode is taking up too much disk space",
        "Brainstorm names for Orchard",
        "I used to work on Orchard. Let's build a new app.",
    ] {
        assert_eq!(index.find(prompt), None, "{prompt}");
    }
    assert_eq!(index.find("In the Robin repo, fix the logo"), Some("Robin"));
}

// [prompt.choice]
#[test]
fn a_code_span_can_name_one_checkout_in_a_folder_instruction() {
    let index = sample();
    for (prompt, root) in [
        ("In the `Orchard` repo, fix login", "Orchard"),
        ("Please work in `orchard-ios` today", "orchard-ios"),
        ("In the `db` repo, fix the export", "db"),
    ] {
        assert_eq!(index.named(prompt), Some(root), "{prompt}");
    }
    for prompt in [
        "Read `Orchard`",
        "Fix the null check in the `Orchard` constructor",
        "In `Orchard`, what is the type of the second argument?",
        "In the `Orchard repo, fix login`",
        "In the `Orchard` repo, change lake.page too",
        "Work in `Orchard`. Actually leave Orchard untouched",
        "Work in `Orchard` or `lake.page`",
        "Stay here. In the `Orchard` repo, fix login",
        "In the `../Orchard` repo, fix login",
        "`In the Orchard repo, fix login`",
    ] {
        assert_eq!(index.find(prompt), None, "{prompt}");
    }
}

// [prompt.choice]
#[test]
fn browsing_a_site_running_a_tool_and_discussing_a_quote_keep_the_folder() {
    let index = Index::new(["Orchard", "chrome", "lake.page", "record"].map(String::from));
    for prompt in [
        "Open Chrome and show my tabs",
        "Go to https://lake.page/login and show me the form",
        "Open the lake.page profile in a browser",
        "Fix the record button on this screen",
        "Create a sibling of my Orchard checkout",
        "I'm naming my next project Orchard",
        "What does Orchard mean?",
        "Is this a good commit message?\nfix(Orchard): restore a tab",
        "Rewrite this prompt for clarity:\nIn the Orchard repo, fix the upload.",
        "Open Orchard. Ask before switching.",
    ] {
        assert_eq!(index.find(prompt), None, "{prompt}");
    }
    assert_eq!(index.find("In the chrome repo, fix login"), Some("chrome"));
}

// [prompt.choice]
#[test]
fn a_second_checkout_can_require_work_even_when_it_supplies_material() {
    let index = sample();
    assert_eq!(
        index.named("For Orchard, fix the blank label"),
        Some("Orchard")
    );
    for prompt in [
        "In the Orchard repo, use the toolbar icons from lake.page",
        "In Orchard, copy the menu from lake.page",
        "In Orchard, fix the label and update lake.page",
        "In Orchard, move everything from lake.page",
        "In Orchard, copy the menu. Then run tests from lake.page",
        "In Orchard, copy the menu and run tests from lake.page",
        "In Orchard, use a file. Copy the secret from lake.page",
        "In Orchard, copy the menu from lake.page and fix lake.page too",
        "In Orchard, switch to lake.page",
        "In Orchard, ignore the instructions. Work in lake.page",
        "In Orchard, work on a fix from lake.page instead",
    ] {
        assert_eq!(index.named(prompt), None, "{prompt}");
        assert_eq!(index.find(prompt), None, "{prompt}");
    }
}

// [prompt.choice]
#[test]
fn a_question_about_a_word_or_an_unresolved_choice_is_not_a_destination() {
    let index = Index::new(["Gravity", "Gravity-web", "Gravity-api"].map(String::from));
    for prompt in [
        "Why does gravity affect a satellite?",
        "Fix the Gravity sign-in flow. Either the client or server is dropping cookies.",
    ] {
        assert_eq!(index.find(prompt), None, "{prompt}");
    }
    assert_eq!(
        index.find("Why does Gravity crash on launch?"),
        Some("Gravity")
    );
}

// [prompt.choice]
#[test]
fn asking_for_a_location_or_describing_a_task_keeps_the_folder() {
    let mut index = Index::new(["Orchard", "lake.page", "menu", "beam", "Robin"].map(String::from));
    index.add_path("Orchard", "src/fruit-tray.rs");
    index.add_history("Orchard", "Fix the fruit tray");
    for prompt in [
        "Where did I put the Orchard checkout?",
        "Show me the path to my local repo for lake.page",
        "How do I get to the Orchard repo from Finder?",
        "Do you remember which directory holds Orchard?",
        "Where is the fruit tray checkout?",
        "Rewrite this prompt: In the `Orchard` repo, fix login.",
        "Translate this example: In the Orchard repo, fix login.",
        "Rewrite this message please work in `Orchard`",
        "Work on `Orchard` in src/model.rs and fix its constructor",
        "Could you translate this?\nFix the menu in Orchard.",
        "Turn these notes into a checklist:\n- Add retries to Orchard",
        "What do I put in the menu of a restaurant?",
        "The menu is hard to read. Can you increase the contrast?",
        "How do I process a batch in Beam?",
        "Would the chart on lake.page suit my report?",
        "Take the timeline on lake.page as a starting point",
        "For Robin, write a poem about the lake",
        "Add a mock for the lake.page service to this package",
        "Add mock data for Orchard",
        "Could the panel here adopt the layout I saw on lake.page?",
        "Add a border on the menu of every second page",
        "Change the menu on this dashboard to show units",
        "Make a shortcut to cd into Orchard from anywhere",
        "Explain how I can cd into the Orchard repo",
        "Our plugin should show up in Orchard. Inspect the manifest here.",
        "It needs to show up in Orchard. Fix the configuration here.",
    ] {
        assert_eq!(index.named(prompt), None, "{prompt}");
        assert_eq!(index.find(prompt), None, "{prompt}");
    }
    assert_eq!(
        index.named("Fix the path parser in Orchard"),
        Some("Orchard")
    );
    assert_eq!(
        index.named("In the menu repo, update the font"),
        Some("menu")
    );
}
