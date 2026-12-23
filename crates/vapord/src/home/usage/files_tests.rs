// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::home::needs;
use crate::home::usage::tests::login;
use std::fs;
use std::time::Duration;
use tempfile::TempDir;
use vapor_proto::HostId;
use vapor_proto::home::{Given, Reply};

type Files<'a> = &'a [(&'a str, &'a str)];

const RULES: Files = &[
    ("CLAUDE.md", "First."),
    ("skills/review/SKILL.md", "First."),
];

/// A made-up home with the person's own Claude login, and others.
struct Bed {
    home: TempDir,
    state: DaemonState,
}

impl Bed {
    async fn new(first: Files<'_>) -> Self {
        let home = tempfile::tempdir().unwrap();
        let state = DaemonState::new(Default::default(), None, None);
        let state = state.with_home_dir(home.path().to_owned());
        let bed = Self { home, state };
        bed.add("claude:first", None, first).await;
        bed
    }

    async fn add(&self, id: &str, folder: Option<&str>, files: Files<'_>) {
        let place = self.home.path().join(folder.unwrap_or(".claude"));
        fs::create_dir_all(&place).unwrap();
        for (name, text) in files {
            let file = place.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        let row = AccountRecord {
            provider: ProviderKind::Claude,
            config_dir: folder.map(|_| place.display().to_string()),
            ..login(id, 0, 0)
        };
        self.state.upsert_account(row).await.unwrap();
    }

    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.home.path().join(file)).unwrap_or_else(|e| e.to_string())
    }

    fn asked(&self) -> Vec<String> {
        let needs = needs::read(&self.state).into_iter();
        needs.map(|need| need.text).collect()
    }

    /// Presses the button with these words, and waits until Vapor has done it.
    async fn press(&self, label: &str) {
        let need = needs::read(&self.state).remove(0);
        let Reply::One { answers } = need.reply else {
            panic!("no buttons")
        };
        let answer = answers.into_iter().find(|answer| answer.label == label);
        let given = Given::One(answer.unwrap().id);
        let done = needs::answer(&self.state, need.id, need.seen, given).await;
        done.ok().unwrap();
        // The clock stands still, so this ends when nothing else is left to do.
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    async fn uses(&self, id: &str) -> String {
        let row = self.state.account(&AccountId(id.into())).await.unwrap();
        match row.sharing() {
            Sharing::Undecided => "undecided".into(),
            Sharing::Kept => "its own".into(),
            Sharing::Separate => "separate".into(),
            Sharing::With(from) => {
                let from = Path::new(from).strip_prefix(self.home.path());
                from.unwrap().display().to_string()
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_login_with_other_instructions_changes_only_when_the_person_says_so() {
    let bed = Bed::new(RULES).await;
    let own: Files = &[
        ("CLAUDE.md", "Work."),
        ("skills/review/SKILL.md", "Work."),
        ("skills/plan/SKILL.md", "Work."),
    ];
    bed.add("claude:work", Some("work"), own).await;
    for _ in 0..2 {
        look(&bed.state).await;
        let asked = bed.asked();
        assert_eq!(asked.len(), 1, "{asked:?}");
        let question = "Claude work has its own instructions. Use those of Claude first?\n\
                        A session that moves there works by other rules. Claude work has its own \
                        CLAUDE.md and 2 skills. With “Use them”, Vapor puts these aside in the \
                        folder before-sharing and deletes nothing.";
        assert_eq!(asked[0], question);
        assert_eq!(bed.read("work/CLAUDE.md"), "Work.");
        assert_eq!(bed.uses("claude:work").await, "undecided");
    }
    bed.press("Use them").await;
    assert!(bed.asked().is_empty());
    assert_eq!(bed.uses("claude:work").await, ".claude");
    assert_eq!(bed.read("work/CLAUDE.md"), "First.");
    for (file, text) in own {
        assert_eq!(bed.read(&format!("work/before-sharing/{file}")), *text);
    }
}

#[tokio::test(start_paused = true)]
async fn nobody_is_asked_about_a_login_with_notes_that_no_other_login_has() {
    const NOTES: &str = "projects/-work/memory/MEMORY.md";
    let bed = Bed::new(RULES).await;
    bed.add(
        "claude:work",
        Some("work"),
        &[("CLAUDE.md", "Work."), (NOTES, "Learned.")],
    )
    .await;
    look(&bed.state).await;
    assert!(bed.asked().is_empty());
    decide(&bed.state, ProviderKind::Claude, true).await;
    assert_eq!(bed.uses("claude:work").await, "undecided");
    assert_eq!(bed.read("work/CLAUDE.md"), "Work.");

    let first = bed.home.path().join(".claude").join(NOTES);
    fs::create_dir_all(first.parent().unwrap()).unwrap();
    fs::write(first, "Learned.").unwrap();
    look(&bed.state).await;
    assert_eq!(bed.asked().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn nothing_changes_for_a_login_while_a_session_runs_there() {
    let bed = Bed::new(RULES).await;
    let made = ".config/vapor/profiles/claude/1";
    bed.add("claude:work", Some("work"), &[("CLAUDE.md", "Work.")])
        .await;
    bed.add("claude:made", Some(made), &[]).await;
    let mut leases = Vec::new();
    for others in [
        ["claude:first", "claude:made"],
        ["claude:first", "claude:work"],
    ] {
        let request = serde_json::from_value(serde_json::json!({
            "session_id": others[1], "host_id": bed.state.host_id(), "provider": "claude",
            "tier": "standard", "exclude_accounts": others, "allow_model_fallback": false,
            "allow_cross_provider": false, "has_queued_images": false, "ttl_secs": 3600,
        }));
        let lease = bed.state.acquire_lease(request.unwrap()).await.unwrap();
        leases.push(lease.unwrap().token);
    }
    look(&bed.state).await;
    assert!(bed.asked().is_empty());
    decide(&bed.state, ProviderKind::Claude, true).await;
    assert_eq!(bed.read("work/CLAUDE.md"), "Work.");
    assert_eq!(bed.uses("claude:made").await, "undecided");
    assert!(!bed.home.path().join(made).join("CLAUDE.md").exists());

    for lease in leases {
        bed.state.release_lease(lease).await.unwrap();
    }
    look(&bed.state).await;
    assert_eq!(bed.asked().len(), 1);
    assert_eq!(bed.read(&format!("{made}/CLAUDE.md")), "First.");
}

#[tokio::test(start_paused = true)]
async fn a_login_that_keeps_its_own_is_never_asked_about_again() {
    let bed = Bed::new(RULES).await;
    bed.add("claude:work", Some("work"), &[("CLAUDE.md", "Work.")])
        .await;
    bed.add(
        "claude:tools",
        Some("tools"),
        &[("skills/plan/SKILL.md", "Mine.")],
    )
    .await;
    bed.add("claude:bare", Some("bare"), &[]).await;
    // One question for each kind of login, and the most important first.
    for (question, id) in [
        (
            "Claude work has its own instructions. Use those of Claude first?",
            "claude:work",
        ),
        (
            "Claude tools has its own settings. Use the instructions and tools of Claude first?",
            "claude:tools",
        ),
        (
            "Claude bare has no instructions of its own. Use those of Claude first?",
            "claude:bare",
        ),
    ] {
        look(&bed.state).await;
        assert_eq!(bed.asked()[0].lines().next().unwrap(), question);
        bed.press("Keep").await;
        assert_eq!(bed.uses(id).await, "its own");
    }
    assert!(bed.asked().is_empty());
    assert_eq!(bed.read("work/CLAUDE.md"), "Work.");
    assert!(!bed.home.path().join("work/before-sharing").exists());
}

#[tokio::test(start_paused = true)]
async fn one_question_is_for_all_logins_with_their_own_instructions() {
    let bed = Bed::new(RULES).await;
    let ask = async || {
        look(&bed.state).await;
        let asked = bed.asked().remove(0);
        asked.lines().next().unwrap().to_owned()
    };
    bed.add("claude:a", Some("a"), &[("CLAUDE.md", "A.")]).await;
    bed.add("claude:b", Some("b"), &[("rules/b.md", "B.")])
        .await;
    let two = "Claude a and Claude b have their own instructions. Use those of Claude first?";
    assert_eq!(ask().await, two);
    bed.add("claude:c", Some("c"), &[("CLAUDE.md", "C.")]).await;
    let three = "3 Claude logins have their own instructions. Use those of Claude first?";
    assert_eq!(ask().await, three);
    bed.press("Use them").await;
    assert!(bed.asked().is_empty());
    for id in ["a", "b", "c"] {
        assert_eq!(bed.uses(&format!("claude:{id}")).await, ".claude");
        assert_eq!(bed.read(&format!("{id}/CLAUDE.md")), "First.");
    }
}

#[tokio::test(start_paused = true)]
async fn a_login_from_vapor_with_nothing_of_its_own_shares_without_a_question() {
    let bed = Bed::new(RULES).await;
    let place = ".config/vapor/profiles/claude/1";
    bed.add(
        "claude:new",
        Some(place),
        &[("settings.json", r#"{"model": "opus"}"#)],
    )
    .await;
    // Another computer's login has its folder there.
    let mut other = login("claude:other", 0, 0);
    other.provider = ProviderKind::Claude;
    other.host_id = Some(HostId("elsewhere".into()));
    let folder = bed.home.path().join(".config/vapor/profiles/claude/2");
    fs::create_dir_all(&folder).unwrap();
    other.config_dir = Some(folder.display().to_string());
    bed.state.upsert_account(other).await.unwrap();

    look(&bed.state).await;
    assert!(bed.asked().is_empty());
    assert_eq!(bed.uses("claude:new").await, ".claude");
    assert_eq!(bed.read(&format!("{place}/CLAUDE.md")), "First.");
    assert_eq!(bed.uses("claude:other").await, "undecided");
    assert_eq!(fs::read_dir(folder).unwrap().count(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_new_logins_links_come_with_the_next_look() {
    let bed = Bed::new(RULES).await;
    bed.add("claude:new", Some("new"), &[]).await;
    let first = bed.home.path().join(".claude");
    let sharing = Sharing::With(first.to_str().unwrap());
    let id = AccountId("claude:new".into());
    bed.state.set_sharing(&id, sharing).await.unwrap();
    look(&bed.state).await;
    assert_eq!(bed.read("new/CLAUDE.md"), "First.");
}

#[tokio::test(start_paused = true)]
async fn a_failure_changes_nothing_and_says_why() {
    let bed = Bed::new(&[("CLAUDE.md", "First."), ("settings.json", "{not json")]).await;
    bed.add("claude:work", Some("work"), &[("CLAUDE.md", "Work.")])
        .await;
    look(&bed.state).await;
    bed.press("Use them").await;
    assert_eq!(bed.read("work/CLAUDE.md"), "Work.");
    assert_eq!(bed.uses("claude:work").await, "undecided");
    let asked = bed.asked();
    assert_eq!(asked.len(), 2, "{asked:?}");
    let why = asked.iter().find(|text| text.contains("changed nothing"));
    let why = why.unwrap();
    assert!(
        why.starts_with("Claude work keeps its own instructions\n"),
        "{why}"
    );
    assert!(why.ends_with("settings.json can't be read"), "{why}");

    fs::write(bed.home.path().join(".claude/settings.json"), "{}").unwrap();
    decide(&bed.state, ProviderKind::Claude, true).await;
    look(&bed.state).await;
    assert!(bed.asked().is_empty());
    assert_eq!(bed.read("work/CLAUDE.md"), "First.");
}

#[test]
fn files_of_one_kind_count_together() {
    let short = |names: &[&str]| {
        let names: Vec<_> = names.iter().map(|name| name.to_string()).collect();
        in_short(&names)
    };
    assert_eq!(short(&["AGENTS.md"]), "AGENTS.md");
    assert_eq!(short(&["skills/a", "rules"]), "skills/a and rules");
    let many = [
        "CLAUDE.md",
        "settings.json",
        "skills/a",
        "skills/b",
        "skills/c",
    ];
    assert_eq!(short(&many), "CLAUDE.md, settings.json, and 3 skills");
}

/// What the item says after a change that failed, and what is there.
#[tokio::test(start_paused = true)]
async fn look_b_changed_nothing_means_nothing() {
    let bed = Bed::new(&[
        ("CLAUDE.md", "First."),
        ("agents/a.md", "First."),
        ("projects/-work/a.jsonl", "{}"),
        ("settings.json", "{not json"),
    ])
    .await;
    bed.add("claude:work", Some("work"), &[("rules/own.md", "Work.")])
        .await;
    let (first, work) = (
        bed.home.path().join(".claude"),
        bed.home.path().join("work"),
    );
    vapor_os::private_file::link(&first.join("projects"), &work.join("projects")).unwrap();
    look(&bed.state).await;
    bed.press("Use them").await;
    let asked = bed.asked();
    assert!(asked[0].contains("and changed nothing"), "{asked:?}");
    assert_eq!(bed.read("work/projects/-work/a.jsonl"), "{}");
}
