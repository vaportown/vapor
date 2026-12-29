// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::home::needs;
use crate::home::usage::{act, tests::login};
use std::fs;
use std::time::Duration;
use tempfile::TempDir;
use vapor_proto::home::{Given, LoginAct, Reply};
use vapor_proto::{HostId, PoolEvent, SessionId, TaskState};

type Texts<'a> = &'a [(&'a str, &'a str)];

const RULES: Texts = &[
    ("CLAUDE.md", "First."),
    ("skills/review/SKILL.md", "First."),
];

/// A made-up home with the person's own Claude login, and others.
struct Bed {
    home: TempDir,
    state: DaemonState,
}

impl Bed {
    async fn new(first: Texts<'_>) -> Self {
        let bed = Self::auto(first).await;
        bed.set_approvals("off");
        bed
    }

    async fn auto(first: Texts<'_>) -> Self {
        let home = tempfile::tempdir().unwrap();
        let state = DaemonState::new(Default::default(), None, None);
        let state = state.with_home_dir(home.path().to_owned());
        let bed = Self { home, state };
        bed.add("claude:first", None, first).await;
        bed
    }

    fn set_approvals(&self, mode: &str) {
        let path = vapor_providers::judge::ApprovalSettings::path(self.home.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!(r#"{{"mode":"{mode}"}}"#)).unwrap();
    }

    async fn add(&self, id: &str, folder: Option<&str>, files: Texts<'_>) {
        self.add_client(ProviderKind::Claude, id, folder, files)
            .await;
    }

    async fn add_client(
        &self,
        provider: ProviderKind,
        id: &str,
        folder: Option<&str>,
        files: Texts<'_>,
    ) {
        let default_dir = match provider {
            ProviderKind::Codex => ".codex",
            _ => ".claude",
        };
        let place = self.home.path().join(folder.unwrap_or(default_dir));
        fs::create_dir_all(&place).unwrap();
        for (name, text) in files {
            let file = place.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        let row = AccountRecord {
            provider,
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
        self.settle().await;
    }

    /// The clock stands still, so this ends when nothing else is left to do.
    async fn settle(&self) {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    /// Starts a session on this login, and none of the `others`.
    async fn session(&self, id: &str, others: &[&str]) -> vapor_proto::LeaseToken {
        let request = serde_json::from_value(serde_json::json!({
            "session_id": id, "host_id": self.state.host_id(), "provider": "claude",
            "tier": "standard", "exclude_accounts": others, "allow_model_fallback": false,
            "allow_cross_provider": false, "has_queued_images": false, "ttl_secs": 3600,
        }));
        let lease = self.state.acquire_lease(request.unwrap()).await.unwrap();
        let lease = lease.unwrap();
        assert_eq!(lease.account_id.0, id);
        lease.token
    }

    /// A session on this login whose process is there.
    fn task(&self, id: &str, now: TaskState) {
        let mut task = crate::missions::bench::task("t-1");
        task.session_id = Some(SessionId("s-1".into()));
        task.account_id = Some(AccountId(id.into()));
        task.pid = Some(std::process::id());
        task.host_id = Some(self.state.host_id().clone());
        task.state = now;
        self.state.hold_tasks().upsert(task);
    }

    /// The wrapper says that the session of [`Self::task`] is over.
    fn ends(&self, id: &str) {
        let task = self.state.get_task("t-1").unwrap();
        self.state.emit_event(PoolEvent::SessionEnded {
            session_id: task.session_id.unwrap(),
            account_id: AccountId(id.into()),
            provider: ProviderKind::Claude,
            cwd: String::new(),
            exit_code: 0,
            transcript_path: None,
            duration_secs: 1,
        });
    }

    /// Presses a button on the login's page.
    async fn act(&self, id: &str, what: LoginAct) {
        act(&self.state, id.into(), what).await.ok().unwrap();
    }

    /// What the login's page says.
    fn page(&self, id: &str) -> Option<Uses> {
        let logins = crate::home::usage::read(&self.state).logins;
        let login = logins.into_iter().find(|login| login.id == id);
        login.unwrap().uses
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

// [usage.same-files]
#[tokio::test(start_paused = true)]
async fn a_login_with_other_instructions_changes_only_when_the_person_says_so() {
    let bed = Bed::new(RULES).await;
    let own: Texts = &[
        ("CLAUDE.md", "Work."),
        ("skills/review/SKILL.md", "Work."),
        ("skills/plan/SKILL.md", "Work."),
    ];
    let notes = "projects/-work/memory/MEMORY.md";
    bed.add("claude:work", Some("work"), own).await;
    bed.add("claude:work", Some("work"), &[(notes, "Work.")])
        .await;
    for _ in 0..2 {
        look(&bed.state).await;
        let asked = bed.asked();
        assert_eq!(asked.len(), 1, "{asked:?}");
        let question = "Claude work has its own instructions. Use those of Claude first?\n\
                        A session that moves there works by other rules. Claude work has its own \
                        CLAUDE.md and 2 skills. With “Use them”, Vapor puts these aside in the \
                        folder before-sharing and deletes nothing. What Claude learned there about \
                        your projects is added to what it knows on Claude first. The change waits \
                        until no session runs there. “Keep” leaves automatic switches and shared guidance on.";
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
    for folder in ["work", ".claude"] {
        assert_eq!(bed.read(&format!("{folder}/{notes}")), "Work.");
    }
}

// [usage.same-files]
#[tokio::test(start_paused = true)]
async fn the_files_of_a_login_change_once_no_session_runs_there() {
    let bed = Bed::new(RULES).await;
    let made = ".config/vapor/profiles/claude/1";
    bed.add("claude:work", Some("work"), &[("CLAUDE.md", "Work.")])
        .await;
    bed.add("claude:made", Some(made), &[]).await;
    let (work, vapor) = ("claude:work", "claude:made");
    let work = bed.session(work, &["claude:first", vapor]).await;
    let vapor = bed.session(vapor, &["claude:first", "claude:work"]).await;
    look(&bed.state).await;
    bed.press("Use them").await;
    // The person has decided, so nobody asks again.
    assert!(bed.asked().is_empty());
    for id in ["claude:work", "claude:made"] {
        assert_eq!(bed.uses(id).await, ".claude");
    }
    assert_eq!(bed.read("work/CLAUDE.md"), "Work.");
    assert!(!bed.home.path().join(made).join("CLAUDE.md").exists());

    let soon = Uses {
        files: Files::Shared,
        first: Some("claude:first".into()),
        waits: true,
    };
    assert_eq!(bed.page("claude:work"), Some(soon));
    for (lease, folder) in [(work, "work"), (vapor, made)] {
        bed.state.release_lease(lease).await.unwrap();
        bed.settle().await;
        assert_eq!(bed.read(&format!("{folder}/CLAUDE.md")), "First.");
    }
    assert_eq!(bed.read("work/before-sharing/CLAUDE.md"), "Work.");
}

#[tokio::test(start_paused = true)]
async fn a_login_kept_separate_has_its_own_files_back_until_it_shares_again() {
    let bed = Bed::new(RULES).await;
    let own: Texts = &[("CLAUDE.md", "Work."), ("skills/plan/SKILL.md", "Work.")];
    bed.add("claude:work", Some("work"), own).await;
    look(&bed.state).await;
    bed.press("Use them").await;
    let first = || Some("claude:first".to_owned());
    let page = |files, waits| {
        Some(Uses {
            files,
            first: first(),
            waits,
        })
    };
    assert_eq!(bed.page("claude:work"), page(Files::Shared, false));
    let own_page = Uses {
        files: Files::Own,
        first: None,
        waits: false,
    };
    assert_eq!(bed.page("claude:first"), Some(own_page));

    // Sessions stop moving at once. The files under a running one change when it is over.
    let session = bed.session("claude:work", &["claude:first"]).await;
    bed.act("claude:work", LoginAct::KeepSeparate).await;
    assert_eq!(bed.uses("claude:work").await, "separate");
    assert_eq!(bed.page("claude:work"), page(Files::Separate, true));
    assert_eq!(bed.read("work/CLAUDE.md"), "First.");
    bed.state.release_lease(session).await.unwrap();
    bed.settle().await;
    assert_eq!(bed.page("claude:work"), page(Files::Separate, false));
    for (file, text) in own {
        assert_eq!(bed.read(&format!("work/{file}")), *text);
    }
    assert!(!bed.home.path().join("work/skills/review").exists());
    assert!(bed.asked().is_empty());

    bed.act("claude:work", LoginAct::Share).await;
    assert_eq!(bed.page("claude:work"), page(Files::Shared, false));
    assert_eq!(bed.read("work/CLAUDE.md"), "First.");
    assert_eq!(bed.read("work/before-sharing/CLAUDE.md"), "Work.");
}

#[tokio::test(start_paused = true)]
async fn the_others_get_their_own_back_when_the_first_login_is_kept_separate() {
    let bed = Bed::new(RULES).await;
    for (id, folder) in [("claude:b", "b"), ("claude:c", "c")] {
        bed.add(id, Some(folder), &[("CLAUDE.md", folder)]).await;
    }
    look(&bed.state).await;
    bed.press("Use them").await;
    assert_eq!(bed.read("c/CLAUDE.md"), "First.");

    bed.act("claude:first", LoginAct::KeepSeparate).await;
    let page = |files, first: Option<&str>| {
        Some(Uses {
            files,
            first: first.map(str::to_owned),
            waits: false,
        })
    };
    for folder in ["b", "c"] {
        assert_eq!(bed.uses(&format!("claude:{folder}")).await, "its own");
        assert_eq!(bed.read(&format!("{folder}/CLAUDE.md")), folder);
    }
    assert_eq!(bed.read(".claude/CLAUDE.md"), "First.");
    assert_eq!(bed.page("claude:first"), page(Files::Separate, None));
    // Now these two could share with each other.
    assert_eq!(bed.page("claude:b"), page(Files::Own, None));
    assert_eq!(bed.page("claude:c"), page(Files::Own, Some("claude:b")));
    bed.act("claude:c", LoginAct::Share).await;
    assert_eq!(bed.read("c/CLAUDE.md"), "b");

    // The person's own login never takes the files of another one.
    bed.act("claude:first", LoginAct::Share).await;
    assert_eq!(bed.uses("claude:first").await, "undecided");
    assert_eq!(bed.read(".claude/CLAUDE.md"), "First.");
}

// [usage.same-files] Removing the other login must leave a way to restore guidance.
#[tokio::test(start_paused = true)]
async fn the_last_separate_login_can_resume_sharing() {
    let bed = Bed::new(RULES).await;
    bed.add("claude:work", Some("work"), &[]).await;
    look(&bed.state).await;
    bed.act("claude:first", LoginAct::KeepSeparate).await;
    let other = AccountId("claude:work".into());
    bed.state.remove_account(&other, true).await.unwrap();
    look(&bed.state).await;
    let uses = bed.page("claude:first").unwrap();
    assert_eq!(uses.files, Files::Separate);
    assert!(uses.first.is_none());
    bed.act("claude:first", LoginAct::Share).await;
    assert_eq!(bed.page("claude:first"), None);
    assert_eq!(bed.uses("claude:first").await, "undecided");
    assert_eq!(bed.read(".claude/CLAUDE.md"), "First.");
    assert!(bed.asked().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_only_login_of_a_client_shares_with_nobody() {
    let bed = Bed::new(RULES).await;
    look(&bed.state).await;
    assert_eq!(bed.page("claude:first"), None);
    // The person took the first login out of Vapor, and its folder is there.
    bed.add("claude:new", Some(".config/vapor/profiles/claude/1"), &[])
        .await;
    let first = AccountId("claude:first".into());
    bed.state.remove_account(&first, true).await.unwrap();
    look(&bed.state).await;
    let uses = Uses {
        files: Files::Shared,
        first: Some("~/.claude".into()),
        waits: false,
    };
    assert_eq!(bed.page("claude:new"), Some(uses));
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
    bed.add("claude:same", Some("same"), RULES).await;
    let notes = ("projects/-work/memory/MEMORY.md", "First.");
    bed.add("claude:first", None, &[notes]).await;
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
            "Claude bare lacks instructions and tools of Claude first. Use them there?\n\
             A session that moves there goes on without them. Claude bare lacks CLAUDE.md and \
             skills/review. The change waits until no session runs there.",
            "claude:bare",
        ),
        (
            "Claude same has its own memory. Use that of Claude first?\n\
             A session that moves there doesn't know what Claude learned about your projects on \
             Claude first. The change waits until no session runs there.",
            "claude:same",
        ),
    ] {
        look(&bed.state).await;
        let asked = bed.asked().remove(0);
        assert!(asked.starts_with(question), "{asked}");
        bed.press("Keep").await;
        assert_eq!(bed.uses(id).await, "its own");
    }
    assert!(bed.asked().is_empty());
    assert_eq!(bed.read("work/CLAUDE.md"), "Work.");
    assert!(!bed.home.path().join("work/before-sharing").exists());
}

#[tokio::test(start_paused = true)]
async fn nobody_asks_about_a_login_that_lacks_nothing() {
    let bed = Bed::new(RULES).await;
    let more = [RULES, &[("skills/plan/SKILL.md", "Mine.")]].concat();
    bed.add("claude:more", Some("more"), &more).await;
    look(&bed.state).await;
    assert!(bed.asked().is_empty());
    assert_eq!(bed.uses("claude:more").await, "undecided");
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

// [usage.same-files]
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

/// An older version of Vapor forgets the answer when it saves a login, and leaves the links.
#[tokio::test(start_paused = true)]
async fn a_login_with_links_shares_although_the_answer_is_gone() {
    let bed = Bed::new(RULES).await;
    bed.add("claude:work", Some("work"), &[("CLAUDE.md", "Work.")])
        .await;
    look(&bed.state).await;
    bed.press("Use them").await;
    let mut saved = bed.state.account(&AccountId("claude:work".into())).await;
    let saved = saved.as_mut().unwrap();
    saved.facets.clear();
    bed.state.remove_account(&saved.id, true).await.unwrap();
    bed.state.upsert_account(saved.clone()).await.unwrap();
    assert_eq!(bed.uses("claude:work").await, "undecided");
    look(&bed.state).await;
    assert!(bed.asked().is_empty());
    assert_eq!(bed.uses("claude:work").await, ".claude");
    assert_eq!(bed.read("work/before-sharing/CLAUDE.md"), "Work.");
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
async fn a_change_that_was_interrupted_starts_again() {
    let bed = Bed::new(RULES).await;
    bed.add("claude:work", Some("work"), &[("CLAUDE.md", "Work.")])
        .await;
    let first = bed.home.path().join(".claude");
    let sharing = Sharing::With(first.to_str().unwrap());
    let id = AccountId("claude:work".into());
    bed.state.set_sharing(&id, sharing).await.unwrap();
    // The daemon ended after its first step.
    let work = bed.home.path().join("work");
    fs::create_dir(work.join("before-sharing")).unwrap();
    fs::write(work.join(".vapor-sharing"), "").unwrap();
    look(&bed.state).await;
    assert_eq!(bed.read("work/CLAUDE.md"), "First.");
    assert_eq!(bed.read("work/before-sharing/CLAUDE.md"), "Work.");
    assert!(!bed.page("claude:work").unwrap().waits);
}

#[tokio::test(start_paused = true)]
async fn a_failure_changes_nothing_and_says_why() {
    let bed = Bed::new(&[("CLAUDE.md", "First."), ("settings.json", "{not json")]).await;
    bed.add("claude:work", Some("work"), &[("CLAUDE.md", "Work.")])
        .await;
    look(&bed.state).await;
    bed.press("Use them").await;
    assert_eq!(bed.read("work/CLAUDE.md"), "Work.");
    let asked = bed.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    let why = "Claude work keeps its own instructions\n\
               Vapor couldn't change its files and will try again: ";
    assert!(asked[0].starts_with(why), "{asked:?}");
    assert!(
        asked[0].ends_with("settings.json can't be read"),
        "{asked:?}"
    );

    fs::write(bed.home.path().join(".claude/settings.json"), "{}").unwrap();
    look(&bed.state).await;
    assert!(bed.asked().is_empty());
    assert_eq!(bed.read("work/CLAUDE.md"), "First.");
}

/// The older version saves the login without the person's choice, as in
/// `a_login_with_links_shares_although_the_answer_is_gone`.
#[tokio::test(start_paused = true)]
async fn a_separate_login_stays_apart_after_an_older_version_saved_it() {
    for place in [".config/vapor/profiles/claude/1", "work"] {
        let bed = Bed::new(RULES).await;
        bed.add("claude:work", Some(place), &[]).await;
        look(&bed.state).await;
        bed.act("claude:work", LoginAct::KeepSeparate).await;
        assert_eq!(bed.uses("claude:work").await, "separate");
        let id = AccountId("claude:work".into());
        let forgets = bed.state.set_sharing(&id, Sharing::Undecided);
        forgets.await.unwrap();
        look(&bed.state).await;
        assert_eq!(bed.uses("claude:work").await, "separate", "{place}");
        assert!(bed.asked().is_empty());
        // What the person says later counts.
        bed.act("claude:work", LoginAct::Share).await;
        assert_eq!(bed.uses("claude:work").await, ".claude");
        look(&bed.state).await;
        assert_eq!(bed.uses("claude:work").await, ".claude");
    }
}

/// A session that 0.8.1 started goes on with that version's code until it is idle. At a limit it
/// looks for the folder under `from`, and takes the first login's servers, plugins, and memory
/// along. It would also put the first login's settings in place of those that a login has to keep.
#[tokio::test(start_paused = true)]
async fn a_session_of_an_earlier_version_finds_the_folder_unless_the_login_keeps_its_settings() {
    let bed = Bed::new(RULES).await;
    let settings = r#"{"cleanupPeriodDays":365}"#;
    let (none, own): (Texts, Texts) = (&[], &[("settings.json", settings)]);
    for (id, files) in [("new", none), ("long", own)] {
        let place = format!(".config/vapor/profiles/claude/{id}");
        bed.add(&format!("claude:{id}"), Some(&place), files).await;
    }
    let names = async |bed: &Bed| {
        let mut names = Vec::new();
        for id in ["claude:new", "claude:long"] {
            assert_eq!(bed.uses(id).await, ".claude");
            let login = bed.state.account(&AccountId(id.into())).await.unwrap();
            let saved = &login.facets[vapor_proto::SHARING];
            names.push((saved["from"].is_string(), saved["uses"].is_string()));
        }
        names
    };
    look(&bed.state).await;
    assert_eq!(names(&bed).await, [(true, false), (false, true)]);
    // The first login keeps its conversations as long, so one file is enough for both. A start of
    // this version puts the other one where it is found again, and an earlier version wouldn't.
    let first = bed.home.path().join(".claude");
    fs::write(first.join("settings.json"), settings).unwrap();
    look(&bed.state).await;
    assert_eq!(names(&bed).await, [(true, false), (false, true)]);
    let long = bed.home.path().join(".config/vapor/profiles/claude/long");
    sharing::refresh(ProviderKind::Claude, &long, &first).unwrap();
    look(&bed.state).await;
    assert_eq!(names(&bed).await, [(true, false), (true, false)]);
    // What 0.8.2 wrote for every login that shares.
    let id = AccountId("claude:new".into());
    let mut saved = bed.state.account(&id).await.unwrap();
    let earlier = serde_json::json!({"mode": "shared", "uses": first});
    saved.facets.insert(vapor_proto::SHARING.into(), earlier);
    bed.state.remove_account(&id, true).await.unwrap();
    bed.state.upsert_account(saved).await.unwrap();
    look(&bed.state).await;
    assert_eq!(names(&bed).await, [(true, false), (true, false)]);
}

/// An agent asks which login has room for a task.
#[tokio::test(start_paused = true)]
async fn the_advice_for_a_task_leaves_a_separate_login_out() {
    let bed = Bed::new(RULES).await;
    bed.add("claude:work", Some("work"), &[]).await;
    let ask = || bed.state.trail_advice(ProviderKind::Claude, 1.0, None);
    let logins = |advice: serde_json::Value| advice["candidates"].as_array().unwrap().len();
    assert_eq!(logins(ask().await), 2);
    bed.act("claude:work", LoginAct::KeepSeparate).await;
    assert_eq!(logins(ask().await), 1);
}

/// The folder of the person's own login gets no file from Vapor.
#[tokio::test(start_paused = true)]
async fn nothing_is_written_down_in_the_clients_own_folder() {
    let bed = Bed::new(RULES).await;
    bed.add("claude:again", Some(".claude"), &[]).await;
    bed.add("claude:work", Some("work"), &[]).await;
    bed.act("claude:again", LoginAct::KeepSeparate).await;
    look(&bed.state).await;
    assert!(!bed.home.path().join(".claude/.vapor-sharing").exists());
}

#[tokio::test(start_paused = true)]
async fn a_login_that_leaves_vapor_has_its_own_files() {
    let bed = Bed::new(RULES).await;
    bed.add("claude:work", Some("work"), &[("CLAUDE.md", "Work.")])
        .await;
    look(&bed.state).await;
    bed.press("Use them").await;
    assert_eq!(bed.read("work/CLAUDE.md"), "First.");
    // Its session goes on after “Remove anyway”.
    bed.session("claude:work", &["claude:first"]).await;
    bed.task("claude:work", TaskState::Working);
    bed.act("claude:work", LoginAct::Remove { anyway: true })
        .await;
    for (now, text) in [(TaskState::Working, "First."), (TaskState::Exited, "Work.")] {
        bed.task("claude:work", now);
        look(&bed.state).await;
        assert_eq!(bed.read("work/CLAUDE.md"), text);
    }
}

/// The first login is kept separate while a session runs on one that uses its files. Before the
/// session ends, the person shares that login with another one.
#[tokio::test(start_paused = true)]
async fn a_login_has_the_files_of_the_login_that_its_page_names() {
    let bed = Bed::new(RULES).await;
    for (id, folder) in [("claude:b", "b"), ("claude:c", "c")] {
        bed.add(id, Some(folder), &[("CLAUDE.md", folder)]).await;
    }
    look(&bed.state).await;
    bed.press("Use them").await;
    let session = bed.session("claude:c", &["claude:first", "claude:b"]).await;
    bed.act("claude:first", LoginAct::KeepSeparate).await;
    bed.act("claude:c", LoginAct::Share).await;
    bed.state.release_lease(session).await.unwrap();
    bed.settle().await;
    look(&bed.state).await;
    let page = Uses {
        files: Files::Shared,
        first: Some("claude:b".into()),
        waits: false,
    };
    assert_eq!(bed.page("claude:c"), Some(page));
    assert_eq!(bed.read("c/CLAUDE.md"), "b");
}

/// One folder can be in Vapor twice, once by its path.
#[tokio::test(start_paused = true)]
async fn the_second_row_of_the_first_folder_takes_nothing_from_the_others() {
    let bed = Bed::new(RULES).await;
    bed.add("claude:first-again", Some(".claude"), &[]).await;
    bed.add("claude:work", Some("work"), &[("CLAUDE.md", "Work.")])
        .await;
    look(&bed.state).await;
    bed.press("Use them").await;
    bed.act("claude:first-again", LoginAct::KeepSeparate).await;
    let work = || (bed.page("claude:work").unwrap(), bed.read("work/CLAUDE.md"));
    let (page, rules) = work();
    // The page names the first of the two rows, and so does the question.
    assert_eq!(page.first.as_deref(), Some("claude:first"));
    assert_eq!((page.files, &*rules), (Files::Shared, "First."));
    bed.act("claude:first", LoginAct::KeepSeparate).await;
    let (page, rules) = work();
    assert_eq!((page.files, &*rules), (Files::Own, "Work."));
}

#[tokio::test(start_paused = true)]
async fn an_answer_counts_only_for_the_logins_in_the_question() {
    let bed = Bed::new(RULES).await;
    bed.add("claude:a", Some("a"), &[("CLAUDE.md", "A.")]).await;
    look(&bed.state).await;
    let asked = bed.asked().remove(0);
    assert!(!asked.contains("Claude b"), "{asked}");
    // This one joins while the person reads the question.
    bed.add("claude:b", Some("b"), &[("CLAUDE.md", "B.")]).await;
    bed.press("Use them").await;
    assert_eq!(bed.read("a/CLAUDE.md"), "First.");
    assert_eq!(bed.read("b/CLAUDE.md"), "B.", "nobody asked about it");
    let asked = bed.asked().remove(0);
    assert!(asked.starts_with("Claude b has its own instructions."));
}

/// After a sleep of five minutes each lease is over, and a session takes a new one within
/// seconds. Its process lives all the time.
#[tokio::test(start_paused = true)]
async fn files_stay_as_they_are_while_a_sessions_process_lives() {
    let bed = Bed::new(RULES).await;
    bed.add("claude:work", Some("work"), &[("CLAUDE.md", "Work.")])
        .await;
    let session = bed.session("claude:work", &["claude:first"]).await;
    bed.task("claude:work", TaskState::Working);
    look(&bed.state).await;
    bed.press("Use them").await;
    assert_eq!(bed.read("work/CLAUDE.md"), "Work.");
    // What the daemon does with a lease that is over.
    bed.state.release_lease(session).await.unwrap();
    look(&bed.state).await;
    bed.settle().await;
    assert_eq!(bed.read("work/CLAUDE.md"), "Work.", "the session runs");
    // Nobody else asks for another look.
    bed.ends("claude:work");
    bed.settle().await;
    assert_eq!(bed.read("work/CLAUDE.md"), "First.");
}

/// The person gives up the first account, and deletes its folder.
#[tokio::test(start_paused = true)]
async fn a_login_isnt_left_without_rules_when_the_first_ones_folder_is_gone() {
    let bed = Bed::new(RULES).await;
    bed.add("claude:work", Some("work"), &[("CLAUDE.md", "Work.")])
        .await;
    look(&bed.state).await;
    bed.press("Use them").await;
    assert_eq!(bed.read("work/CLAUDE.md"), "First.");
    bed.act("claude:first", LoginAct::Remove { anyway: true })
        .await;
    fs::remove_dir_all(bed.home.path().join(".claude")).unwrap();
    look(&bed.state).await;
    assert_eq!(bed.read("work/CLAUDE.md"), "Work.");
    assert_eq!(bed.uses("claude:work").await, "undecided");
    assert!(bed.asked().is_empty());
    // With another login, the person is asked about the two that are left.
    bed.add("claude:b", Some("b"), &[("CLAUDE.md", "B.")]).await;
    look(&bed.state).await;
    let question = "Claude work has its own instructions. Use those of Claude b?";
    assert!(bed.asked()[0].starts_with(question), "{:?}", bed.asked());
}

// [usage.same-files]
#[tokio::test(start_paused = true)]
async fn undecided_logins_with_own_instructions_share_automatically_when_approvals_on() {
    let bed = Bed::auto(RULES).await;
    let own: Texts = &[
        ("CLAUDE.md", "Work."),
        ("skills/review/SKILL.md", "Work."),
        ("skills/plan/SKILL.md", "Work."),
    ];
    let notes = "projects/-work/memory/MEMORY.md";
    bed.add("claude:work", Some("work"), own).await;
    bed.add("claude:work", Some("work"), &[(notes, "Work.")])
        .await;
    bed.add_client(
        ProviderKind::Codex,
        "codex:first",
        None,
        &[
            ("AGENTS.md", "Codex First."),
            ("config.toml", "model = \"a\"\n"),
        ],
    )
    .await;
    bed.add_client(
        ProviderKind::Codex,
        "codex:second",
        Some("codex-second"),
        &[("AGENTS.md", "Codex Second.")],
    )
    .await;

    let session = bed.session("claude:work", &["claude:first"]).await;
    look(&bed.state).await;
    assert!(bed.asked().is_empty(), "{:?}", bed.asked());
    assert_eq!(bed.uses("claude:work").await, ".claude");
    assert_eq!(bed.uses("codex:second").await, ".codex");
    // Busy Claude login waits until its session ends; idle Codex login shares immediately.
    assert_eq!(bed.read("work/CLAUDE.md"), "Work.");
    assert_eq!(bed.read("codex-second/AGENTS.md"), "Codex First.");
    assert_eq!(
        bed.read("codex-second/before-sharing/AGENTS.md"),
        "Codex Second."
    );

    bed.state.release_lease(session).await.unwrap();
    bed.settle().await;
    assert_eq!(bed.read("work/CLAUDE.md"), "First.");
    for (file, text) in own {
        assert_eq!(bed.read(&format!("work/before-sharing/{file}")), *text);
    }
    for folder in ["work", ".claude"] {
        assert_eq!(bed.read(&format!("{folder}/{notes}")), "Work.");
    }
}

// [usage.same-files]
#[tokio::test(start_paused = true)]
async fn kept_and_separate_logins_stay_untouched_when_approvals_on() {
    let bed = Bed::new(RULES).await;
    bed.add("claude:kept", Some("kept"), &[("CLAUDE.md", "Kept.")])
        .await;
    bed.add("claude:sep", Some("sep"), &[("CLAUDE.md", "Separate.")])
        .await;
    bed.act("claude:sep", LoginAct::KeepSeparate).await;
    look(&bed.state).await;
    bed.press("Keep").await;
    assert_eq!(bed.uses("claude:kept").await, "its own");
    assert_eq!(bed.uses("claude:sep").await, "separate");

    bed.set_approvals("auto");
    look(&bed.state).await;
    assert!(bed.asked().is_empty());
    assert_eq!(bed.uses("claude:kept").await, "its own");
    assert_eq!(bed.uses("claude:sep").await, "separate");
    assert_eq!(bed.read("kept/CLAUDE.md"), "Kept.");
    assert_eq!(bed.read("sep/CLAUDE.md"), "Separate.");
}

// [usage.same-files]
#[tokio::test(start_paused = true)]
async fn turning_approve_permissions_on_settles_existing_login_files_question() {
    let bed = Bed::new(RULES).await;
    bed.add("claude:work", Some("work"), &[("CLAUDE.md", "Work.")])
        .await;
    look(&bed.state).await;
    assert_eq!(bed.asked().len(), 1);
    assert_eq!(bed.read("work/CLAUDE.md"), "Work.");

    let mut to = std::collections::BTreeMap::new();
    to.insert(Setting::ApprovePermissions, true);
    crate::settings::set(&bed.state, to, false)
        .await
        .ok()
        .unwrap();
    bed.settle().await;
    assert!(bed.asked().is_empty(), "{:?}", bed.asked());
    assert_eq!(bed.uses("claude:work").await, ".claude");
    assert_eq!(bed.read("work/CLAUDE.md"), "First.");
    assert_eq!(bed.read("work/before-sharing/CLAUDE.md"), "Work.");
}

// [usage.same-files]
#[tokio::test(start_paused = true)]
async fn review_or_unreadable_approvals_still_asks_before_sharing() {
    for raw in [r#"{"mode":"review"}"#, "{not json"] {
        let bed = Bed::auto(RULES).await;
        let path = vapor_providers::judge::ApprovalSettings::path(bed.home.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, raw).unwrap();
        bed.add("claude:work", Some("work"), &[("CLAUDE.md", "Work.")])
            .await;
        look(&bed.state).await;
        let asked = bed.asked();
        assert!(
            asked
                .iter()
                .any(|text| text.starts_with("Claude work has its own instructions.")),
            "raw={raw}, asked={asked:?}"
        );
        assert_eq!(bed.uses("claude:work").await, "undecided", "raw={raw}");
        assert_eq!(bed.read("work/CLAUDE.md"), "Work.", "raw={raw}");
    }
}

// [usage.same-files]
#[tokio::test(start_paused = true)]
async fn auto_sharing_waits_for_live_watched_task_pid_and_reports_io_failure_safely() {
    // Active watched task PID without an active lease must defer filesystem changes.
    let bed = Bed::auto(RULES).await;
    bed.add("claude:work", Some("work"), &[("CLAUDE.md", "Work.")])
        .await;
    bed.task("claude:work", TaskState::Working);
    look(&bed.state).await;
    assert!(bed.asked().is_empty());
    assert_eq!(bed.uses("claude:work").await, ".claude");
    assert_eq!(bed.read("work/CLAUDE.md"), "Work.");
    bed.ends("claude:work");
    bed.settle().await;
    assert_eq!(bed.read("work/CLAUDE.md"), "First.");
    assert_eq!(bed.read("work/before-sharing/CLAUDE.md"), "Work.");

    // If `sharing::share` fails on bad source settings, Vapor reports `login-files-failed:` and
    // preserves the login's existing files untouched.
    let bad = Bed::auto(&[("CLAUDE.md", "First."), ("settings.json", "{bad")]).await;
    bad.add("claude:work", Some("work"), &[("CLAUDE.md", "Work.")])
        .await;
    look(&bad.state).await;
    assert_eq!(bad.read("work/CLAUDE.md"), "Work.");
    let asked = bad.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(
        asked[0].starts_with("Claude work keeps its own instructions"),
        "{asked:?}"
    );
}
