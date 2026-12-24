// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use proptest::prelude::*;
use std::collections::BTreeMap;
use std::sync::Barrier;
use tempfile::TempDir;
use vapor_core::SpawnSpec;
use vapor_os::private_file::link;

use crate::claude;

const MEMORY: &str = "projects/-work/memory/MEMORY.md";

/// Two logins of a client with made-up files.
struct Two {
    client: ProviderKind,
    first: PathBuf,
    second: PathBuf,
    folder: TempDir,
}

type Files<'a> = &'a [(&'a str, &'a str)];

impl Two {
    fn new(client: ProviderKind, first: Files, second: Files) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let two = Self {
            client,
            first: folder.path().join("first"),
            second: folder.path().join("second"),
            folder,
        };
        write(&two.first, first);
        write(&two.second, second);
        two
    }

    fn claude(first: Files, second: Files) -> Self {
        Self::new(ProviderKind::Claude, first, second)
    }

    fn codex(first: Files, second: Files) -> Self {
        Self::new(ProviderKind::Codex, first, second)
    }

    fn share(&self) -> io::Result<()> {
        share(self.client, &self.second, &self.first)
    }

    fn refresh(&self) {
        refresh(self.client, &self.second, &self.first).unwrap();
    }

    fn undo(&self) {
        undo(self.client, &self.second, &self.first).unwrap();
    }

    fn own(&self) -> Own {
        own(self.client, &self.second, &self.first)
    }

    fn is_done(&self, shares: bool) -> bool {
        is_done(self.client, &self.second, &self.first, shares)
    }

    /// What Vapor starts on the second login, with the person's words.
    fn start(&self, words: &[&str]) -> SpawnSpec {
        let program = match self.client {
            ProviderKind::Codex => "/opt/bin/codex",
            _ => "/opt/bin/claude",
        };
        let first = self.first.to_str().unwrap();
        self.start_as(Sharing::With(first), program, "no folder", words)
    }

    /// The same for Claude Code in a folder beside the two logins.
    fn start_in(&self, project: &str, words: &[&str]) -> SpawnSpec {
        let first = self.first.to_str().unwrap();
        self.start_as(Sharing::With(first), "claude", project, words)
    }

    fn start_as(
        &self,
        sharing: Sharing,
        program: &str,
        project: &str,
        words: &[&str],
    ) -> SpawnSpec {
        let mut spec = SpawnSpec {
            program: program.into(),
            argv: words.iter().map(|word| word.to_string()).collect(),
            env: Vec::new(),
            cwd: self.folder.path().join(project).display().to_string(),
            initial_prompt_via_queue: false,
        };
        apply(&login(self.client, Some(&self.second), sharing), &mut spec);
        spec
    }

    /// The places where the second login has a link to the same place in the first one.
    fn links(&self) -> Vec<String> {
        let files = files(&self.second).into_iter();
        let links = files
            .filter(|(place, text)| *text == format!("-> {}", self.first.join(place).display()));
        links.map(|(place, _)| place).collect()
    }
}

fn login(client: ProviderKind, folder: Option<&Path>, sharing: Sharing) -> AccountRecord {
    let row = serde_json::json!({
        "id": "x", "label": "x", "provider": client, "readiness": "ready",
        "config_dir": folder, "active_sessions": 0, "active_frontier_sessions": 0,
        "supports_images": true,
    });
    let mut row: AccountRecord = serde_json::from_value(row).unwrap();
    row.set_sharing(sharing);
    row
}

fn write(folder: &Path, files: Files) {
    fs::create_dir_all(folder).unwrap();
    for (place, text) in files {
        let file = folder.join(place);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
}

/// What a client does that saves a file without looking whether it is a link.
fn replace(folder: &Path, place: &str, text: &str) {
    fs::write(folder.join("new"), text).unwrap();
    fs::rename(folder.join("new"), folder.join(place)).unwrap();
}

/// Every file with its text, and every link with its target.
fn files(folder: &Path) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    let mut folders = vec![PathBuf::new()];
    while let Some(place) = folders.pop() {
        for entry in fs::read_dir(folder.join(&place)).unwrap() {
            let place = place.join(entry.unwrap().file_name());
            let path = folder.join(&place);
            if is_folder(&path) {
                folders.push(place);
                continue;
            }
            let text = match fs::read_link(&path) {
                Ok(target) => format!("-> {}", target.display()),
                Err(_) => fs::read_to_string(&path).unwrap(),
            };
            found.insert(place.display().to_string(), text);
        }
    }
    found
}

/// The person or a client wrote this file at that time.
fn written(folder: &Path, place: &str, secs: u64) {
    let file = File::options().write(true).open(folder.join(place));
    let at = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
    file.unwrap().set_modified(at).unwrap();
}

fn read(folder: &Path, place: &str) -> String {
    fs::read_to_string(folder.join(place)).unwrap_or_else(|e| format!("{place}: {e}"))
}

// [usage.same-files]
#[test]
fn a_login_gets_the_first_ones_files_and_has_its_own_back_afterwards() {
    let two = Two::claude(
        &[
            ("CLAUDE.md", "Never push."),
            (
                "settings.json",
                r#"{"permissions":{"deny":["Bash(rm:*)"]}}"#,
            ),
            ("rules/style.md", "Short words."),
            ("agents/reviewer.md", "Review."),
            ("skills/review/SKILL.md", "Read it twice."),
            ("skills/synced/cloud/SKILL.md", "From the account."),
            ("skills/.trash/old/SKILL.md", "Deleted."),
            (".claude.json", r#"{"oauthAccount":{"name":"first"}}"#),
            (".credentials.json", "made up, first"),
            ("history.jsonl", "first"),
            (MEMORY, "first"),
        ],
        &[
            ("CLAUDE.md", "Push often."),
            ("settings.json", r#"{"permissions":{"allow":["Bash"]}}"#),
            ("rules/own.md", "Long words."),
            ("commands/go.md", "Go."),
            ("skills/review/SKILL.md", "Read it once."),
            ("skills/mine/SKILL.md", "Mine."),
            ("skills/synced/cloud/SKILL.md", "From the other account."),
            (".claude.json", r#"{"oauthAccount":{"name":"second"}}"#),
            (".credentials.json", "made up, second"),
            ("history.jsonl", "second"),
            (MEMORY, "second"),
        ],
    );
    let (mut first, second) = (files(&two.first), files(&two.second));
    first.insert(MEMORY.into(), "first\nsecond\n".into());

    two.share().unwrap();
    let links = [
        "CLAUDE.md",
        "agents",
        "keybindings.json",
        "rules",
        "settings.json",
        "skills/review",
    ];
    assert_eq!(two.links(), links);
    let stays = |place: &str| {
        place.starts_with('.')
            || ["history", "projects", "skills/synced"]
                .iter()
                .any(|p| place.starts_with(p))
    };
    for (place, text) in &second {
        let kept = match stays(place) {
            true => place.clone(),
            false => format!("before-sharing/{place}"),
        };
        assert_eq!(read(&two.second, &kept), *text, "{kept}");
    }
    assert_eq!(files(&two.first), first, "it only got a note");
    assert!(two.own().names.is_empty(), "{:?}", two.own());

    // A second time changes nothing.
    let shared = files(&two.second);
    two.share().unwrap();
    two.refresh();
    assert_eq!(files(&two.second), shared);

    two.undo();
    assert_eq!(files(&two.second), second);
    assert_eq!(files(&two.first), first);
    two.undo();
    assert_eq!(files(&two.second), second);
}

#[test]
fn what_a_client_writes_in_one_login_counts_in_the_other() {
    let two = Two::claude(&[("settings.json", "{}")], &[]);
    two.share().unwrap();
    let rules = r#"{"permissions":{"deny":["Read(.env)"]}}"#;
    fs::write(two.second.join("settings.json"), rules).unwrap();
    // The first login never had instructions or keys. Whoever writes them first does it for both.
    fs::write(two.second.join("CLAUDE.md"), "Never push.").unwrap();
    fs::write(two.second.join("keybindings.json"), "[]").unwrap();
    two.refresh();
    assert_eq!(read(&two.first, "settings.json"), rules);
    assert_eq!(read(&two.first, "CLAUDE.md"), "Never push.");
    assert_eq!(read(&two.first, "keybindings.json"), "[]");
    assert!(two.own().is_empty(), "{:?}", two.own());
}

#[test]
fn a_start_links_what_is_new_and_leaves_what_the_login_got_itself() {
    let two = Two::codex(&[("AGENTS.md", "Never push."), ("hooks.json", "{}")], &[]);
    two.share().unwrap();
    // Codex writes a rule when the person allows a command, and an agent writes a skill.
    write(
        &two.second,
        &[
            ("rules/default.rules", "allow ls"),
            ("skills/review/SKILL.md", "Read it once."),
        ],
    );
    replace(&two.second, "AGENTS.md", "Push often.");
    write(
        &two.first,
        &[
            ("prompts/ask.md", "Ask."),
            ("rules/default.rules", "allow cat"),
            ("rules/team.rules", "forbid rm"),
            ("skills/review/SKILL.md", "Read it twice."),
            ("skills/review/more.md", "More."),
            ("skills/.system/own/SKILL.md", "Codex made this."),
        ],
    );
    fs::remove_file(two.first.join("hooks.json")).unwrap();
    two.refresh();
    // Half of one skill and half of another would be neither.
    let links = ["config.toml", "prompts", "rules/team.rules"];
    assert_eq!(two.links(), links);
    assert_eq!(read(&two.second, "AGENTS.md"), "Push often.");
    assert_eq!(read(&two.second, "rules/default.rules"), "allow ls");
    assert_eq!(read(&two.second, "skills/review/SKILL.md"), "Read it once.");
    let own = two.own();
    assert_eq!(own.names, ["AGENTS.md", "rules", "skills/review"]);
    assert!(own.instructions && !own.memory);
}

#[test]
fn settings_that_a_client_put_in_place_of_the_link_go_aside() {
    let two = Two::claude(
        &[("settings.json", r#"{"model":"opus"}"#)],
        &[("settings.json", r#"{"model":"sonnet"}"#)],
    );
    two.share().unwrap();
    for text in [r#"{"env":{"A":"1"}}"#, r#"{"env":{"A":"2"}}"#] {
        replace(&two.second, "settings.json", text);
        assert_eq!(two.own().names, ["settings.json"]);
        two.refresh();
        assert_eq!(
            two.links(),
            ["CLAUDE.md", "keybindings.json", "settings.json"]
        );
    }
    let kept = |place| read(&two.second, place);
    assert_eq!(
        kept("before-sharing/settings.json"),
        r#"{"model":"sonnet"}"#
    );
    assert_eq!(kept("while-sharing/settings.json"), r#"{"env":{"A":"1"}}"#);
    assert_eq!(
        kept("while-sharing-2/settings.json"),
        r#"{"env":{"A":"2"}}"#
    );

    // What stands in the way of the old file is kept, too.
    replace(&two.second, "settings.json", r#"{"env":{"A":"3"}}"#);
    two.undo();
    assert_eq!(kept("settings.json"), r#"{"model":"sonnet"}"#);
    assert_eq!(
        kept("while-sharing-3/settings.json"),
        r#"{"env":{"A":"3"}}"#
    );
}

#[test]
fn settings_that_name_an_account_stay_with_their_login() {
    let claude = [
        r#"{"apiKeyHelper":"/bin/key"}"#,
        r#"{"forceLoginMethod":"claudeai"}"#,
        r#"{"forceLoginOrgUUID":"0"}"#,
        r#"{"env":{"ANTHROPIC_API_KEY":"made up"}}"#,
        r#"{"env":{"ANTHROPIC_BASE_URL":"https://example.test"}}"#,
        r#"{"env":{"CLAUDE_CODE_USE_BEDROCK":"1"}}"#,
        r#"{"env":{"CLAUDE_CODE_USE_FOUNDRY":"1"}}"#,
    ];
    let codex = [
        "cli_auth_credentials_store = \"keyring\"",
        "forced_login_method = \"api\"",
        "model_provider = \"other\"",
        "openai_base_url = \"https://example.test\"",
        "profile = \"work\"\n[profiles.work]\nmodel_provider = \"other\"",
        "model_instructions_file = \"../base.md\"",
    ];
    let cases = (claude
        .map(|text| (ProviderKind::Claude, "settings.json", text))
        .into_iter())
    .chain(codex.map(|text| (ProviderKind::Codex, "config.toml", text)));
    for (client, place, text) in cases {
        let (fine, own) = match client {
            ProviderKind::Claude => (r#"{"env":{"EDITOR":"vi"}}"#, r#"{"tui":"inline"}"#),
            _ => (
                "model_provider = \"openai\"",
                "[mcp_servers.own]\ncommand = \"own\"",
            ),
        };
        let two = Two::new(client, &[(place, text)], &[(place, own)]);
        two.share().unwrap();
        assert_eq!(read(&two.second, place), own, "{text}");
        assert!(two.own().is_empty(), "{text}: nobody can choose these");

        fs::write(two.first.join(place), fine).unwrap();
        two.refresh();
        assert_eq!(read(&two.second, place), fine);
        // The link goes, and the login has its own rules and hooks again. In the end, it has them
        // back, however often this happened.
        fs::write(two.first.join(place), text).unwrap();
        two.refresh();
        assert_eq!(read(&two.second, place), own, "{text}");
        fs::write(two.first.join(place), fine).unwrap();
        two.refresh();
        assert_eq!(read(&two.second, place), fine);
        two.undo();
        assert_eq!(
            files(&two.second),
            BTreeMap::from([(place.into(), own.into())])
        );

        // The other way round, the login could not sign in with the first one's settings.
        let two = Two::new(client, &[(place, fine)], &[(place, text)]);
        assert!(two.own().is_empty(), "{text}: nothing of these changes");
        two.share().unwrap();
        two.refresh();
        assert_eq!(read(&two.second, place), text);
        assert!(!two.second.join(BEFORE).join(place).exists(), "{text}");
    }
}

fn settings(text: &str) -> [(&str, &str); 1] {
    [("config.toml", text)]
}

const A_SERVER: &str = "[mcp_servers.notes]\ncommand = \"notes\"\n";

/// Codex records conversations, goals, and more in the login's folder or where its settings say.
#[test]
fn codex_keeps_its_record_where_the_login_had_it() {
    let home = std::env::var("HOME").unwrap();
    for (named, place) in [
        ("/work/codex", "/work/codex".to_owned()),
        ("~/codex", format!("{home}/codex")),
        ("record", "<own>/record".to_owned()),
    ] {
        let own = format!("sqlite_home = \"{named}\"\n[mcp_servers.own]\n");
        let two = Two::codex(&settings(A_SERVER), &settings(&own));
        for differs in [two.own(), lacks(two.client, &two.second, &two.first)] {
            assert_eq!(differs.names, ["config.toml"]);
        }
        assert_eq!(two.start(&["hello"]).argv, ["hello"]);
        two.share().unwrap();
        assert_eq!(read(&two.second, "config.toml"), A_SERVER);
        let place = place.replace("<own>", two.second.to_str().unwrap());
        let spec = two.start(&["hello"]);
        let record = format!("sqlite_home=\"{place}\"");
        assert_eq!(spec.argv, ["-c", &record, "hello"]);
        // The subscription pays, as without the setting.
        let paid = crate::primer::launch_options(ProviderKind::Codex, &spec.argv);
        assert_eq!(paid, ["hello"]);

        two.undo();
        assert_eq!(read(&two.second, "config.toml"), own);
        assert_eq!(two.start(&["hello"]).argv, ["hello"]);
    }
}

/// A login has its own settings again when the first one's name a service.
#[test]
fn the_record_that_codex_settings_name_now_comes_before_the_one_aside() {
    let before = settings("sqlite_home = \"/before\"\n");
    let two = Two::codex(&settings(A_SERVER), &before);
    two.share().unwrap();
    let service = "openai_base_url = \"https://example.test\"\n";
    write(&two.first, &settings(service));
    two.refresh();
    write(&two.second, &settings("sqlite_home = \"/since\"\n"));
    assert_eq!(two.start(&["hello"]).argv, ["hello"]);
}

/// With the first login's record, a copied conversation would go on in the original.
#[test]
fn codex_settings_that_name_a_record_are_for_one_login() {
    let two = Two::codex(&settings("sqlite_home = \"/first\"\n"), &[]);
    two.share().unwrap();
    assert!(!is_there(&two.second.join("config.toml")));
    assert_eq!(two.start(&["hello"]).argv, ["hello"]);
}

#[test]
fn settings_that_nobody_can_read_change_nothing() {
    let first = [
        ("CLAUDE.md", "Never push."),
        ("settings.json", r#"{"model":"#),
    ];
    let two = Two::claude(&first, &[("settings.json", r#"{"tui":"inline"}"#)]);
    let before = files(&two.second);
    let failed = two.share().unwrap_err();
    assert_eq!(failed.kind(), io::ErrorKind::InvalidData);
    assert!(
        failed
            .to_string()
            .ends_with("first/settings.json can't be read")
    );
    assert_eq!(files(&two.second), before);
    let two = Two::claude(&[("settings.json", "{}")], &[("settings.json", first[1].1)]);
    let failed = two.share().unwrap_err().to_string();
    assert!(failed.ends_with("second/settings.json can't be read"));

    let two = Two::claude(&first, &[("settings.json", r#"{"tui":"inline"}"#)]);
    // While somebody writes them, the link stays.
    fs::write(two.first.join("settings.json"), "{}").unwrap();
    two.share().unwrap();
    fs::write(two.first.join("settings.json"), first[1].1).unwrap();
    two.refresh();
    assert!(two.links().contains(&"settings.json".into()));
}

#[test]
fn what_claude_code_learned_in_a_login_goes_along() {
    let two = Two::claude(
        &[
            (
                "projects/-work/memory/MEMORY.md",
                "# Notes\n- [Plan](plan.md): ship it\n- [House](house.md): old",
            ),
            ("projects/-work/memory/plan.md", "Ship on Monday."),
            ("projects/-work/memory/house.md", "It has two floors."),
        ],
        &[
            (
                "projects/-work/memory/MEMORY.md",
                "# Notes\n\n- [Plan](plan.md): ship it\n- [House](house.md): two floors\n\
                 - [Garden](garden.md): roses\n  and a tree\nNever ask twice.\n",
            ),
            ("projects/-work/memory/plan.md", "Ship on Friday."),
            ("projects/-work/memory/house.md", "It has two floors."),
            ("projects/-work/memory/garden.md", "Roses."),
            ("projects/-work/memory/more/tree.md", "An oak."),
            ("projects/-work/memory/.consolidate-lock", "1"),
            ("projects/-other/memory/MEMORY.md", "Other.\n"),
        ],
    );
    let garden = "projects/-work/memory/garden.md";
    written(&two.second, garden, 1_700_000_000);
    let long_ago = two.second.join(garden).metadata().unwrap().modified();
    let long_ago = long_ago.unwrap();
    let before = files(&two.second);
    assert!(two.own().memory);

    // The second time the login has its own notes again, and all of them are there.
    for _ in 0..2 {
        two.share().unwrap();
        let there = files(&two.first);
        let there: Vec<_> = there.iter().map(|(at, text)| (&**at, &**text)).collect();
        let expected = [
            ("projects/-other/memory/MEMORY.md", "Other.\n"),
            (
                "projects/-work/memory/MEMORY.md",
                "# Notes\n- [Plan](plan.md): ship it\n- [House](house.md): old\n\
                 - [Plan](plan-2.md): ship it\n- [Garden](garden.md): roses\n  and a tree\n\
                 Never ask twice.\n",
            ),
            ("projects/-work/memory/garden.md", "Roses."),
            ("projects/-work/memory/house.md", "It has two floors."),
            ("projects/-work/memory/more/tree.md", "An oak."),
            ("projects/-work/memory/plan-2.md", "Ship on Friday."),
            ("projects/-work/memory/plan.md", "Ship on Monday."),
        ];
        assert_eq!(there, expected);
        let written = two.first.join(garden).metadata().unwrap().modified();
        assert_eq!(written.unwrap(), long_ago);
        two.undo();
        assert_eq!(files(&two.second), before);
    }
}

#[test]
fn a_login_keeps_its_own_things_when_its_notes_cannot_go_along() {
    // A file is where the folder with the notes would be.
    let first = [("CLAUDE.md", "Never push."), ("projects/-work/memory", "x")];
    let two = Two::claude(
        &first,
        &[("CLAUDE.md", "Push often."), (MEMORY, "Learned.")],
    );
    let before = files(&two.second);
    two.share().unwrap_err();
    assert_eq!(files(&two.second), before);
}

/// The daemon can end in the middle, and the computer can go off.
#[test]
fn a_change_that_was_interrupted_starts_again() {
    let new = || {
        let first: Files = &[
            ("CLAUDE.md", "Ours"),
            ("rules/a.md", "A"),
            ("skills/review/SKILL.md", "Review"),
        ];
        let second: Files = &[
            ("CLAUDE.md", "Mine"),
            ("rules/b.md", "B"),
            ("skills/mail/SKILL.md", "Mail"),
        ];
        Two::claude(first, second)
    };
    let whole = new();
    let own = files(&whole.second);
    whole.share().unwrap();
    let kept = files(&whole.second.join(BEFORE));
    assert_eq!(kept, own);

    let steps = Login::new(whole.client, &whole.second, &whole.first).places();
    for done in 0..=steps.len() {
        for (undoes, shares) in [(false, true), (false, false), (true, true), (true, false)] {
            let two = new();
            if undoes {
                two.share().unwrap();
            }
            let mut login = Login::new(two.client, &two.second, &two.first);
            let ends = std::panic::AssertUnwindSafe(|| {
                login.change(|login| {
                    make_folder(&two.second.join(BEFORE))?;
                    for place in steps.iter().take(done) {
                        if !undoes {
                            login.link(place, true)?;
                        } else if login.is_ours(place) {
                            fs::remove_file(two.second.join(place))?;
                        }
                    }
                    panic!("the daemon ends here")
                })
            });
            std::panic::catch_unwind(ends).unwrap_err();
            assert!(!two.is_done(true) && !two.is_done(false));
            let left = files(&two.second);
            two.refresh();
            assert_eq!(files(&two.second), left, "a start leaves it alone");

            if shares {
                two.share().unwrap();
                assert_eq!(two.links(), whole.links());
                assert_eq!(files(&two.second.join(BEFORE)), kept);
            } else {
                two.undo();
                assert_eq!(files(&two.second), own);
            }
            assert!(two.is_done(shares));
            assert_eq!(two.second.join(MARK).exists(), shares);
        }
    }
}

#[test]
fn starts_at_the_same_time_move_a_file_once() {
    for _ in 0..20 {
        let two = Two::claude(&[("settings.json", "{}")], &[("CLAUDE.md", "Push often.")]);
        let together = |act: &(dyn Fn() + Sync)| {
            let ready = Barrier::new(8);
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| {
                        ready.wait();
                        act();
                    });
                }
            });
        };
        together(&|| two.share().unwrap());
        assert_eq!(read(&two.second, "before-sharing/CLAUDE.md"), "Push often.");
        replace(&two.second, "settings.json", r#"{"env":{}}"#);
        together(&|| two.refresh());
        assert_eq!(
            read(&two.second, "while-sharing/settings.json"),
            r#"{"env":{}}"#
        );
        let names = names(&two.second);
        assert!(
            !names
                .iter()
                .any(|name| name.to_string_lossy().ends_with("-2")),
            "{names:?}"
        );
        together(&|| two.undo());
        assert_eq!(read(&two.second, "CLAUDE.md"), "Push often.");
    }
}

#[test]
fn one_program_waits_for_another() {
    let two = Two::claude(&[], &[]);
    let mut login = Login::new(two.client, &two.second, &two.first);
    let lock = login.lock().unwrap();
    let other = File::open(&two.second).unwrap();
    assert!(matches!(other.try_lock(), Err(TryLockError::WouldBlock)));
    drop(lock);
    other.try_lock().unwrap();
}

#[test]
fn a_login_folder_can_be_a_link() {
    let two = Two::claude(
        &[("CLAUDE.md", "Never push.")],
        &[("CLAUDE.md", "Push often.")],
    );
    let folder = two.first.with_file_name("link");
    link(&two.second, &folder).unwrap();
    share(two.client, &folder, &two.first).unwrap();
    assert_eq!(read(&two.second, "CLAUDE.md"), "Never push.");
    undo(two.client, &folder, &two.first).unwrap();
    assert_eq!(read(&two.second, "CLAUDE.md"), "Push often.");

    // One that leads to the first login has the same files already.
    fs::remove_file(&folder).unwrap();
    link(&two.first, &folder).unwrap();
    let before = files(&two.first);
    share(two.client, &folder, &two.first).unwrap();
    refresh(two.client, &folder, &two.first).unwrap();
    undo(two.client, &folder, &two.first).unwrap();
    assert!(own(two.client, &folder, &two.first).is_empty());
    assert_eq!(files(&two.first), before);
}

#[test]
fn links_that_the_person_made_go_on_working() {
    let two = Two::claude(
        &[
            ("CLAUDE.md", "Never push."),
            ("skills/review/SKILL.md", "Read it twice."),
        ],
        &[("rules/own.md", "Long words.")],
    );
    let dotfiles = two.first.with_file_name("dotfiles");
    write(
        &dotfiles,
        &[("skills/mine/SKILL.md", "Mine."), ("keys.json", "[]")],
    );
    link(&two.first.join("CLAUDE.md"), &two.second.join("CLAUDE.md")).unwrap();
    link(&dotfiles.join("skills"), &two.second.join("skills")).unwrap();
    link(
        &dotfiles.join("keys.json"),
        &two.first.join("keybindings.json"),
    )
    .unwrap();
    link(
        &dotfiles.join("keys.json"),
        &two.second.join("keybindings.json"),
    )
    .unwrap();
    // The first login has its rules from the second one.
    link(&two.second.join("rules"), &two.first.join("rules")).unwrap();
    let before = files(&two.second);
    assert_eq!(two.own().names, ["skills/mine"]);

    two.share().unwrap();
    assert_eq!(read(&two.second, "rules/own.md"), "Long words.");
    assert_eq!(read(&two.first, "rules/own.md"), "Long words.");
    assert_eq!(read(&two.second, "keybindings.json"), "[]");
    assert_eq!(
        read(&two.second, "skills/review/SKILL.md"),
        "Read it twice."
    );
    assert_eq!(read(&dotfiles, "skills/mine/SKILL.md"), "Mine.");
    assert_eq!(names(&dotfiles.join("skills")), ["mine"]);
    two.undo();
    assert_eq!(files(&two.second), before);
}

#[test]
fn without_the_first_login_nothing_changes() {
    let two = Two::claude(
        &[("CLAUDE.md", "Never push.")],
        &[("CLAUDE.md", "Push often.")],
    );
    let (before, away) = (files(&two.second), two.first.with_file_name("away"));
    fs::rename(&two.first, &away).unwrap();
    assert_eq!(two.share().unwrap_err().kind(), io::ErrorKind::NotFound);
    two.refresh();
    assert_eq!(files(&two.second), before);

    // The folder of a login that Vapor forgot stays, and so do the links to it.
    fs::rename(&away, &two.first).unwrap();
    two.share().unwrap();
    let shared = files(&two.second);
    fs::rename(&two.first, &away).unwrap();
    two.refresh();
    assert_eq!(files(&two.second), shared);
    two.undo();
    assert_eq!(files(&two.second), before);
}

#[test]
fn only_what_the_first_login_lacks_is_the_logins_own() {
    let first = [
        ("CLAUDE.md", "Never push."),
        ("rules/style.md", "Short words."),
        ("settings.json", r#"{"env":{"EDITOR":"vi"}}"#),
        ("skills/review/SKILL.md", "Read it twice."),
    ];
    let nothing = [
        ("CLAUDE.md", " \n"),
        ("CLAUDE.md", "Never push."),
        ("rules/style.md", "Short words."),
        ("rules/.DS_Store", "Finder"),
        ("settings.json", r#"{"model":"opus","theme":"dark"}"#),
        ("skills/review/SKILL.md", "Read it twice."),
        ("skills/synced/cloud/SKILL.md", "From the account."),
        ("projects/-work/session.jsonl", "{}"),
        ("plugins/cache/team/review/1/x", "A plugin."),
    ];
    for file in nothing {
        let own = Two::claude(&first, &[file]).own();
        assert!(own.is_empty(), "{file:?}: {own:?}");
    }
    let some = [
        ("CLAUDE.md", "Push often.", "CLAUDE.md", true),
        ("rules/own.md", "Long words.", "rules", true),
        (
            "settings.json",
            r#"{"permissions":{}}"#,
            "settings.json",
            false,
        ),
        ("skills/review/more.md", "More.", "skills/review", false),
        ("commands/go.md", "Go.", "commands", false),
    ];
    for (place, text, name, instructions) in some {
        let own = Two::claude(&first, &[(place, text)]).own();
        assert_eq!(
            (own.names, own.instructions),
            (vec![name.into()], instructions)
        );
    }
    let own = Two::claude(&first, &[(MEMORY, "Learned.")]).own();
    assert!(own.memory && own.names.is_empty() && !own.is_empty());
    let same = Two::claude(&[(MEMORY, "Learned.")], &[(MEMORY, "Learned.")]);
    assert!(same.own().is_empty());

    // Vapor writes the first line into each home that it makes, and Codex the others.
    let made = "cli_auth_credentials_store = \"file\"\nmodel = \"gpt-6.3-astra\"\n\
                [projects.\"/work\"]\ntrust_level = \"trusted\"\n";
    let codex = |text| Two::codex(&[], &[("config.toml", text)]).own();
    assert!(codex(made).is_empty());
    let own = codex("[mcp_servers.own]\ncommand = \"own\"\n");
    assert_eq!(
        (own.names, own.instructions),
        (vec!["config.toml".into()], false)
    );
}

#[test]
fn files_of_one_kind_count_together() {
    let short = |names: &[&str]| {
        let names = names.iter().map(|name| name.to_string()).collect();
        let own = Own {
            names,
            ..Own::default()
        };
        own.in_short()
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

#[test]
fn settings_that_stay_with_their_login_are_named_when_they_differ() {
    let rules = r#"{"permissions": {"deny": ["Bash(rm:*)"]}}"#;
    let key = r#"{"apiKeyHelper": "key"}"#;
    for (first, second, apart) in [
        (rules, key, true),
        (key, rules, true),
        ("{}", key, true),
        (key, "{}", true),
        (key, key, false),
        (rules, "{}", false),
    ] {
        let two = Two::claude(&[("settings.json", first)], &[("settings.json", second)]);
        let own = two.own();
        assert_eq!(!own.apart.is_empty(), apart, "{first} and {second}");
        assert!(own.is_empty(), "{own:?}");
    }
}

#[test]
fn a_server_that_only_one_login_has_is_known_by_its_name() {
    let first =
        r#"{"mcpServers": {"notes": {}}, "projects": {"/a": {"mcpServers": {"site": {}}}}}"#;
    let second = r#"{"mcpServers": {"notes": {}, "mail": {"env": {"KEY": "secret"}}},
                     "projects": {"/b": {"mcpServers": {"site": {}, "tickets": {}}}}}"#;
    let two = Two::claude(&[(".claude.json", first)], &[(".claude.json", second)]);
    assert_eq!(own_servers(&two.second, &two.first), ["mail", "tickets"]);
    assert!(own_servers(&two.first, &two.second).is_empty());
}

#[test]
fn codex_gets_every_file_that_its_settings_name() {
    let settings = "model_instructions_file = \"./notes/base.md\"\n\
        model_catalog_json = \"/work/models.json\"\n\
        [plugins.\"review@team\"]\nenabled = true\n\
        [plugins.\"lint@team\"]\nenabled = true\n\
        [plugins.\"mail@openai-curated-remote\"]\nenabled = true\n\
        [plugins.\"../../x@team\"]\nenabled = true\n";
    let made = "cli_auth_credentials_store = \"file\"\n";
    let two = Two::codex(
        &[
            ("config.toml", settings),
            ("work.config.toml", "model_provider = \"openai\"\n"),
            ("other.config.toml", "model_provider = \"other\"\n"),
            ("notes/base.md", "Never push."),
            ("notes/private.md", "Nobody names this one."),
            ("plugins/cache/team/review/1/x", "Review."),
            ("plugins/cache/team/lint/1/x", "Lint."),
            ("plugins/cache/openai-curated-remote/mail/1/x", "Mail."),
        ],
        &[
            ("config.toml", made),
            ("plugins/cache/team/lint/2/x", "Lint, newer."),
        ],
    );
    let before = files(&two.second);
    two.share().unwrap();
    let links = [
        "AGENTS.md",
        "config.toml",
        "notes/base.md",
        "plugins/cache/team/review",
        "work.config.toml",
    ];
    assert_eq!(two.links(), links);
    assert_eq!(
        read(&two.second, "plugins/cache/team/lint/2/x"),
        "Lint, newer."
    );
    assert!(two.own().is_empty(), "{:?}", two.own());
    two.undo();
    assert_eq!(files(&two.second), before);
}

#[test]
fn a_session_that_missed_the_separation_changes_nothing() {
    let two = Two::claude(
        &[("CLAUDE.md", "First."), ("settings.json", "{}")],
        &[("settings.json", r#"{"model": "opus"}"#)],
    );
    two.share().unwrap();
    // The Finder leaves this file in every folder that somebody opens.
    fs::write(two.second.join(BEFORE).join(".DS_Store"), "").unwrap();
    two.undo();
    let alone = files(&two.second);
    let spec = two.start(&["--model", "opus"]);
    assert_eq!(files(&two.second), alone);
    assert_eq!(alone["settings.json"], r#"{"model": "opus"}"#);
    assert_eq!((spec.argv.len(), spec.env.len()), (2, 0));
    // The person can separate them while the session starts.
    two.refresh();
    assert_eq!(files(&two.second), alone);
}

#[test]
fn a_start_takes_the_servers_and_plugins_of_the_first_login_along() {
    let servers = r#"{"oauthAccount": {}, "mcpServers": {"notes": {"env": {"KEY": "secret"}}}}"#;
    let two = Two::claude(&[(".claude.json", servers), ("settings.json", "{}")], &[]);
    two.share().unwrap();
    write(&two.first, &[("rules/new.md", "New.")]);
    let words = ["--model", "opus", "--", "Try --bare"];
    let spec = two.start(&words);

    let first = two.first.display();
    let option = format!("--mcp-config={first}/.claude.json");
    assert_eq!(spec.argv[0], option);
    assert_eq!(spec.argv[1..], words);
    let (name, folder) = &spec.env[0];
    assert_eq!(name, "CLAUDE_CODE_PLUGIN_CACHE_DIR");
    assert_eq!(*folder, format!("{first}/plugins"));
    assert_eq!(read(&two.second, "rules/new.md"), "New.");
    // The subscription pays, as without the option.
    let paid = crate::primer::launch_options(ProviderKind::Claude, &spec.argv);
    assert_eq!(paid, ["--model", "opus"]);
    let own = ["--mcp-config=/work/servers.json".to_owned()];
    assert_eq!(
        crate::primer::launch_options(ProviderKind::Claude, &own),
        own
    );
}

/// What Claude Code reads for a session in `project`.
fn seen(login: &Path, project: &Path, spec: &SpawnSpec) -> [String; 5] {
    let memory = spec.argv.iter().find_map(|word| {
        let settings: serde_json::Value = serde_json::from_str(word).ok()?;
        Some(PathBuf::from(
            settings.get("autoMemoryDirectory")?.as_str()?,
        ))
    });
    let memory = memory.unwrap_or_else(|| {
        let project = claude::slug_for_cwd(project.to_str().unwrap());
        login.join("projects").join(project).join("memory")
    });
    let json = |file: &Path| -> serde_json::Value {
        serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
    };
    let servers_of = |place: &serde_json::Value| {
        let servers = place["mcpServers"].as_object().cloned();
        servers.unwrap_or_default()
    };
    // Its own ones, those that the person added only for this project, and those of the options.
    let own = json(&login.join(".claude.json"));
    let here = &own["projects"][project.to_str().unwrap()];
    let mut servers = servers_of(&own);
    servers.extend(servers_of(here));
    let off = here["disabledMcpServers"].as_array().cloned();
    for name in off.unwrap_or_default() {
        servers.remove(name.as_str().unwrap());
    }
    let options = (spec.argv.iter()).filter_map(|word| word.strip_prefix("--mcp-config="));
    for file in options {
        servers.extend(servers_of(&json(Path::new(file))));
    }
    [
        read(login, "CLAUDE.md"),
        read(login, "settings.json"),
        read(login, "skills/review/SKILL.md"),
        read(&memory, "MEMORY.md"),
        format!("{servers:?}"),
    ]
}

// [usage.same-files]
/// A session that moved to a login with a folder of its own went on with that folder's older
/// instructions and without its memory.
#[test]
fn a_move_keeps_the_instructions_settings_skills_memory_and_servers() {
    let own = [
        (".claude.json", r#"{"oauthAccount": "second"}"#),
        (".credentials.json", "second"),
        ("history.jsonl", "second"),
    ];
    let folder = tempfile::tempdir().unwrap();
    let project = folder.path().canonicalize().unwrap().join("work");
    let servers = serde_json::json!({
        "oauthAccount": "first",
        "mcpServers": {"notes": {"env": {"KEY": "secret"}}, "mail": {}, "tickets": {}},
        "projects": {
            (project.to_str().unwrap()): {
                "mcpServers": {"tickets": {"env": {"KEY": "secret"}}, "site": {}},
                "disabledMcpServers": ["mail"],
            },
            "/another": {"mcpServers": {"another": {}}},
        },
    });
    let two = Two::claude(
        &[
            ("CLAUDE.md", "New."),
            (
                "settings.json",
                r#"{"permissions": {"deny": ["Bash(rm:*)"]}}"#,
            ),
            ("skills/review/SKILL.md", "New."),
            (".claude.json", &servers.to_string()),
            (".credentials.json", "first"),
            ("history.jsonl", "first"),
        ],
        &[
            ("CLAUDE.md", "Old."),
            ("settings.json", "{}"),
            ("skills/review/SKILL.md", "Old."),
        ],
    );
    write(&two.second, &own);
    let memory = claude::slug_for_cwd(project.to_str().unwrap());
    let memory = format!("projects/{memory}/memory/MEMORY.md");
    write(&project, &[(".git/HEAD", "")]);
    write(&two.first, &[(&memory, "New.")]);
    write(&two.second, &[(&memory, "Old.")]);

    let words = ["--resume", "11111111-2222-3333-4444-555555555555"];
    let work = project.to_str().unwrap();
    let first = two.start_as(Sharing::Undecided, "claude", work, &words);
    let before = |folder| seen(folder, &project, &first);
    assert_ne!(before(&two.second), before(&two.first));
    two.share().unwrap();
    let moved = two.start_in(work, &words);
    let there = seen(&two.second, &project, &moved);
    assert_eq!(there, before(&two.first));
    assert!(there[4].contains("site") && !there[4].contains("mail"));
    // Who the person is there, and what they did there, stays apart.
    for (place, text) in own {
        assert_eq!(read(&two.second, place), text);
    }
    assert_eq!(read(&two.second, &memory), "Old.");
}

#[test]
fn all_worktrees_of_a_repository_have_one_memory() {
    let two = Two::claude(&[], &[]);
    let root = two.folder.path().canonicalize().unwrap();
    let at = root.display();
    let tree = format!("gitdir: {at}/app/.git/worktrees/tree\n");
    write(
        &root,
        &[
            ("app/deep/er/file", ""),
            (
                "app/.git/worktrees/tree/gitdir",
                &format!("{at}/tree/.git\n"),
            ),
            ("app/.git/worktrees/tree/commondir", "../..\n"),
            ("tree/.git", &tree),
            ("tree/deep/file", ""),
            ("copy/.git", &tree),
            ("app/.git/modules/part/HEAD", ""),
            ("app/part/.git", "gitdir: ../.git/modules/part\n"),
            ("only.git/worktrees/one/gitdir", &format!("{at}/one/.git\n")),
            ("only.git/worktrees/one/commondir", "../..\n"),
            (
                "one/.git",
                &format!("gitdir: {at}/only.git/worktrees/one\n"),
            ),
            ("notes/deep/file", ""),
        ],
    );
    link(&root.join("app"), &root.join("other")).unwrap();
    let login = Login::new(two.client, &two.second, &two.first);
    // Claude Code 2.1.357 does the same with each of these.
    for (folder, project) in [
        ("app", "app"),
        ("app/deep/er", "app"),
        ("other/deep", "app"),
        ("tree/deep", "app"),
        ("copy", "copy"),
        ("app/part", "app/part"),
        ("one", "only.git"),
        ("notes/deep", "notes/deep"),
    ] {
        let project = claude::slug_for_cwd(root.join(project).to_str().unwrap());
        let memory = two.first.join("projects").join(project).join("memory");
        let found = launch::memory(&login, &root.join(folder));
        assert_eq!(found.unwrap(), memory.to_str().unwrap(), "{folder}");
    }
    assert_eq!(launch::memory(&login, &root.join("no folder")), None);
}

#[test]
fn a_memory_folder_that_the_person_chose_stays() {
    let chosen = r#"{"autoMemoryDirectory": "/memory"}"#;
    let added = |files: Files, words: &[&str]| {
        let two = Two::claude(&[("settings.json", "{}")], &[]);
        write(two.folder.path(), files);
        write(
            two.folder.path(),
            &[("app/.git/HEAD", ""), ("app/deep/file", "")],
        );
        two.share().unwrap();
        let start = two.start_in("app/deep", words).argv;
        start.iter().any(|word| word.contains("/projects/"))
    };
    assert!(added(&[], &[]));
    assert!(added(
        &[("app/.claude/settings.json", "{}")],
        &["--settings", "{}"]
    ));
    // Above the repository it is no setting of the project.
    assert!(added(&[(".claude/settings.json", chosen)], &[]));
    for place in [
        "first/settings.json",
        "app/.claude/settings.json",
        "app/deep/.claude/settings.local.json",
    ] {
        assert!(!added(&[(place, chosen)], &[]), "{place}");
    }
    assert!(!added(&[("app/.claude/settings.json", "{not json")], &[]));
    // Both logins have their own settings here, because the first one's name an account.
    let own = [
        ("first/settings.json", r#"{"apiKeyHelper": "key"}"#),
        ("second/settings.json", chosen),
    ];
    assert!(added(&own[..1], &[]));
    assert!(!added(&own, &[]));
    assert!(!added(&[], &["--settings", chosen]));
}

/// Claude Code deletes conversations after 30 days, or after as many as its settings say, also
/// where the person starts it without Vapor.
#[test]
fn a_login_keeps_its_conversations_as_long_as_before() {
    let place = "settings.json";
    let settings = |days: Option<u64>| {
        let days = days.map(|days| ("cleanupPeriodDays", days));
        serde_json::to_string(&BTreeMap::from_iter(days)).unwrap()
    };
    let shares = |two: &Two| two.links().contains(&place.to_owned());
    for (own, first, one_file) in [
        (Some(3_650), None, false),
        (Some(20), Some(7), false),
        (None, Some(7), false),
        (Some(20), None, true),
        (Some(90), Some(90), true),
        (None, Some(365), true),
    ] {
        let (own, first) = (settings(own), settings(first));
        let two = Two::claude(&[(place, &first)], &[(place, &own)]);
        two.share().unwrap();
        two.refresh();
        assert_eq!(shares(&two), one_file, "{own} and {first}");
        let counts = if one_file { &first } else { &own };
        assert_eq!(read(&two.second, place), *counts);
        two.undo();
        assert_eq!(read(&two.second, place), own);
    }

    // Without settings of its own, it keeps them for 30 days, if it has any.
    let first = settings(Some(7));
    for (has, one_file) in [("projects/-work/a.jsonl", false), ("history.jsonl", true)] {
        let two = Two::claude(&[(place, &first)], &[(has, "{}")]);
        two.share().unwrap();
        write(&two.second, &[("projects/-work/b.jsonl", "{}")]);
        two.refresh();
        assert_eq!(shares(&two), one_file, "{has}");
    }

    // The first login's number can also change later.
    let own = settings(Some(20));
    let two = Two::claude(&[(place, "{}")], &[(place, &own)]);
    two.share().unwrap();
    assert!(shares(&two));
    write(&two.first, &[(place, &first)]);
    two.refresh();
    assert_eq!(read(&two.second, place), own);
}

#[test]
fn a_start_leaves_out_servers_that_would_end_it() {
    let good = r#"{"mcpServers": {"notes": {"command": "notes"}}}"#;
    let with = |first: Files, words: &[&str]| {
        let two = Two::claude(first, &[]);
        two.share().unwrap();
        two.start(words).argv.len() > words.len()
    };
    assert!(with(&[(".claude.json", good)], &["--continue"]));
    assert!(!with(&[], &[]));
    for bad in ["", "{}", r#"{"mcpServers": {}}"#, r#"{"mcpServers": []}"#] {
        assert!(!with(&[(".claude.json", bad)], &[]), "{bad}");
    }
    for word in ["--bare", "--safe-mode", "--strict-mcp-config"] {
        assert!(!with(&[(".claude.json", good)], &[word]), "{word}");
    }
}

/// The first login's `.claude.json`, with what the person did in the project `app`.
fn with_project(two: &Two, project: &str) {
    let app = two.folder.path().canonicalize().unwrap().join("app");
    let project: serde_json::Value = serde_json::from_str(project).unwrap();
    let settings = serde_json::json!({
        "mcpServers": {"notes": {"command": "notes"}},
        "projects": {(app.to_str().unwrap()): project},
    });
    write(&two.first, &[(".claude.json", &settings.to_string())]);
}

#[test]
fn the_servers_of_one_project_go_along_in_a_private_file() {
    let two = Two::claude(&[], &[]);
    write(
        two.folder.path(),
        &[("app/.git/HEAD", ""), ("app/deep/file", ""), ("b/file", "")],
    );
    two.share().unwrap();
    let started = |project: &str| {
        let spec = two.start_in(project, &["--continue"]);
        let paid = crate::primer::launch_options(ProviderKind::Claude, &spec.argv);
        assert_eq!(paid[0], "--continue");
        let file = spec.argv[0].strip_prefix("--mcp-config=");
        file.map(PathBuf::from)
    };
    let (first, copies) = (
        two.first.join(".claude.json"),
        two.second.join("project-servers"),
    );
    with_project(
        &two,
        r#"{"mcpServers": {"site": {"env": {"KEY": "secret"}}}}"#,
    );
    let copy = started("app/deep").unwrap();
    assert!(copy.starts_with(&copies));
    assert!(private_file::owned_private_regular(&File::open(&copy).unwrap()).unwrap());
    let settings =
        r#"{"mcpServers":{"notes":{"command":"notes"},"site":{"env":{"KEY":"secret"}}}}"#;
    assert_eq!(fs::read_to_string(&copy).unwrap(), settings);
    // Everywhere else the first login's own file says the same, so there is no copy of a key.
    assert_eq!(started("b").as_ref(), Some(&first));
    assert_eq!(files(&copies).len(), 1);

    with_project(&two, r#"{"disabledMcpServers": ["notes"]}"#);
    assert_eq!(started("app"), None);
    with_project(
        &two,
        r#"{"disabledMcpServers": ["notes"], "mcpServers": {"site": {}}}"#,
    );
    assert_eq!(started("app"), Some(copy.clone()));
    // A key that the person took out of Claude Code doesn't stay in the copy, wherever the
    // next session starts.
    with_project(
        &two,
        r#"{"disabledMcpServers": ["other"], "mcpServers": {}}"#,
    );
    assert_eq!(started("b").as_ref(), Some(&first));
    assert!(!copies.exists());

    with_project(&two, r#"{"mcpServers": {"site": {}}}"#);
    assert_eq!(started("app"), Some(copy));
    two.undo();
    assert!(!copies.exists());
}

#[test]
fn a_project_is_known_however_the_mac_writes_its_accents() {
    let two = Two::claude(&[], &[]);
    let root = two.folder.path().canonicalize().unwrap();
    let at = |name: &str| root.join(name).to_str().unwrap().to_owned();
    let settings = serde_json::json!({"projects": {
        (at("\u{dc}bung/a.b")): {"mcpServers": {"one": {}}},
        (at("\u{dc}bung/a-b")): {"mcpServers": {"two": {}}},
    }});
    write(&two.first, &[(".claude.json", &settings.to_string())]);
    two.share().unwrap();
    for (project, server) in [
        ("U\u{308}bung/a.b", "one"),
        ("U\u{308}bung/a-b", "two"),
        ("\u{dc}bung/a-b", "two"),
    ] {
        write(&root.join(project), &[(".git/HEAD", "")]);
        let start = two.start_in(project, &[]).argv;
        let file = start[0].strip_prefix("--mcp-config=").unwrap();
        let text = fs::read_to_string(file).unwrap();
        assert!(text.contains(server), "{project:?} has {text}");
    }
}

#[test]
fn only_the_folder_that_vapor_made_loses_files() {
    let two = Two::claude(&[(".claude.json", "{}")], &[]);
    let home = two.folder.path().join("home");
    write(&home, &[("work/.claude.json", "account")]);
    link(&home, &two.second.join("project-servers")).unwrap();
    two.share().unwrap();
    two.start(&[]);
    two.undo();
    assert_eq!(read(&home, "work/.claude.json"), "account");
}

#[test]
fn a_company_can_turn_the_servers_off() {
    let ends = |folder: &str, place: &str, text: &str| {
        let two = Two::claude(&[], &[]);
        let company = two.first.join("company");
        write(
            &company,
            &[("other.json", r#"{"disableSideloadFlags": true}"#)],
        );
        write(&two.first.join(folder), &[(place, text)]);
        let login = Login::new(two.client, &two.second, &two.first);
        servers::may_end(&login, &[company.as_path()])
    };
    let off = r#"{"disableSideloadFlags": true}"#;
    assert!(ends("../second", "remote-settings.json", off));
    assert!(!ends("../second", "remote-settings.json", "{}"));
    assert!(!ends("../second", "settings.json", off));
    assert!(ends("company", "managed-settings.json", off));
    assert!(!ends("company", "managed-settings.json", "{}"));
    assert!(ends("company", "managed-settings.d/tools.json", off));
    assert!(ends("company", "managed-mcp.json", "{}"));
    // A property list has its names as text, also in its short form.
    let list = "bplist00\u{1}_disableSideloadFlags\t";
    assert!(ends("company", "com.anthropic.claudecode.plist", list));
    assert!(ends("company", "dev/com.anthropic.claudecode.plist", list));
}

#[test]
fn plugins_come_from_the_login_that_gives_the_settings() {
    let two = Two::claude(&[("settings.json", r#"{"apiKeyHelper": "key"}"#)], &[]);
    two.share().unwrap();
    assert!(two.start(&[]).env.is_empty());
    // The first login gets its settings from the first plugin that the person turns on.
    let two = Two::claude(&[], &[]);
    two.share().unwrap();
    assert_eq!(two.start(&[]).env.len(), 1);
}

#[test]
fn a_start_on_any_other_login_stays_the_same() {
    let servers = r#"{"mcpServers": {"notes": {"command": "notes"}}}"#;
    let two = Two::claude(&[(".claude.json", servers), ("settings.json", "{}")], &[]);
    two.share().unwrap();
    for sharing in [Sharing::Undecided, Sharing::Kept, Sharing::Separate] {
        let spec = two.start_as(sharing, "claude", "", &["--continue"]);
        assert_eq!((spec.argv.len(), spec.env.len()), (1, 0));
    }
    // A script that starts the client can refuse the option. It hands the variable on.
    let first = two.first.to_str().unwrap();
    let spec = two.start_as(Sharing::With(first), "/work/start", "", &["--continue"]);
    assert_eq!((spec.argv.len(), spec.env.len()), (1, 1));
}

#[test]
fn codex_runs_the_hooks_that_the_person_trusts_without_asking_again() {
    let two = Two::codex(&[("hooks.json", "{}")], &[]);
    let (first, second) = (two.first.display(), two.second.canonicalize().unwrap());
    let second = second.display();
    let real = two.first.canonicalize().unwrap();
    let real = real.display();
    let settings = format!(
        r#"
        [hooks.state."{first}/hooks.json:pre_tool_use:0:0"]
        enabled = true # On.
        trusted_hash = "sha256:a"
        [hooks.state]
        "{real}/config.toml:stop:0:0" = {{ trusted_hash = "sha256:b", trusted_content_hash = "c" }}
        "{first}/hooks.json:stop:0:1".trusted_hash = "sha256:old"
        "{second}/hooks.json:stop:0:1".trusted_hash = "sha256:new"
        "{first}-other/hooks.json:stop:0:0".trusted_hash = "sha256:d"
        "/work/.codex/hooks.json:stop:0:0".trusted_hash = "sha256:e"
        "#
    );
    write(&two.first, &[("config.toml", &settings)]);
    two.share().unwrap();
    let spec = two.start(&["resume", "--", "Go on"]);

    assert_eq!(spec.argv[0], "-c");
    assert_eq!(spec.argv[2..], ["resume", "--", "Go on"]);
    let given = Document::parse(spec.argv[1].clone()).unwrap();
    let given = given["hooks"]["state"].as_table_like().unwrap();
    let text = |hook: &str, name: &str| given.get(hook)?.get(name)?.as_str().map(String::from);
    let hook = format!("{second}/hooks.json:pre_tool_use:0:0");
    assert_eq!(text(&hook, "trusted_hash").unwrap(), "sha256:a");
    assert_eq!(given.get(&hook).unwrap()["enabled"].as_bool(), Some(true));
    let hook = format!("{second}/config.toml:stop:0:0");
    assert_eq!(text(&hook, "trusted_hash").unwrap(), "sha256:b");
    assert_eq!(text(&hook, "trusted_content_hash").unwrap(), "c");
    // What the person answered in this login counts there, and nothing else is the first one's.
    assert_eq!(given.len(), 2);
    let paid = crate::primer::launch_options(ProviderKind::Codex, &spec.argv);
    assert_eq!(paid, ["resume"]);
}

#[test]
fn antigravity_has_one_set_of_files_already() {
    let two = Two::new(ProviderKind::Antigravity, &[("rules/a.md", "A")], &[]);
    two.share().unwrap();
    two.refresh();
    assert!(files(&two.second).is_empty());
    let none = source(&[], ProviderKind::Antigravity, &two.first);
    assert_eq!(none, None);
}

#[test]
fn the_persons_own_login_gives_the_files_unless_it_stands_alone() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    for folder in [".claude", "work", ".config/vapor/profiles/claude/1"] {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    let row = |folder: Option<&str>, sharing: Sharing| {
        let folder = folder.map(|folder| home.join(folder));
        login(ProviderKind::Claude, folder.as_deref(), sharing)
    };
    let from = |rows: &[AccountRecord]| {
        let from = source(rows, ProviderKind::Claude, home)?;
        Some(from.strip_prefix(home).unwrap().display().to_string())
    };
    let undecided = Sharing::Undecided;
    let work = home.join("work").display().to_string();
    let gone = home.join("gone").display().to_string();
    let made = row(Some(".config/vapor/profiles/claude/1"), undecided);
    let usual = row(None, undecided);
    let named = row(Some("work"), undecided);
    let alone = row(None, Sharing::Separate);

    assert_eq!(from(&[made.clone(), usual]).unwrap(), ".claude");
    assert_eq!(from(&[made.clone(), alone.clone(), named]).unwrap(), "work");
    // What a login uses goes on when its source leaves Vapor, and one that is gone doesn't count.
    let user = |from| row(Some(".config/vapor/profiles/claude/1"), Sharing::With(from));
    assert_eq!(from(&[alone.clone(), user(&work)]).unwrap(), "work");
    let left = user(&gone).config_dir.unwrap();
    assert_eq!(
        home.join(from(&[alone.clone(), user(&gone)]).unwrap())
            .display()
            .to_string(),
        left
    );
    // The person's folder is there after its login left Vapor.
    let made = [made];
    assert_eq!(from(&made).unwrap(), ".claude");
    assert_eq!(from(&[]).unwrap(), ".claude");
    assert_eq!(from(&[alone]), None, "nothing to share");
    assert_eq!(source(&made, ProviderKind::Codex, home), None);
}

/// Places of every kind, with a text that settings can have, too.
fn some_files() -> impl Strategy<Value = BTreeMap<String, String>> {
    let place = prop::sample::select(vec![
        "CLAUDE.md",
        "settings.json",
        "keybindings.json",
        "rules/a.md",
        "rules/b/c.md",
        "commands/a.md",
        "skills/a/SKILL.md",
        "skills/a/more.md",
        "skills/b/SKILL.md",
        "history.jsonl",
    ]);
    let text = prop::sample::select(vec!["{}", r#"{"env":{}}"#, r#"{"model":"opus"}"#, " "]);
    prop::collection::btree_map(place.prop_map(Into::into), text.prop_map(Into::into), 0..8)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Whatever the logins have and whatever the client writes meanwhile, no text gets lost, and
    /// the login has all of its own back.
    #[test]
    fn no_file_gets_lost(first in some_files(), second in some_files(), later in some_files()) {
        fn as_files(files: &BTreeMap<String, String>) -> Vec<(&str, &str)> {
            files.iter().map(|(place, text)| (place.as_str(), text.as_str())).collect()
        }
        let two = Two::claude(&as_files(&first), &as_files(&second));
        two.share().unwrap();
        prop_assert_eq!(&files(&two.first), &first);
        for (place, text) in &later {
            let marked = format!("{text}{place}");
            if two.second.join(place).parent().is_some_and(is_folder) {
                replace(&two.second, place, &marked);
            }
        }
        let mut written = files(&two.second);
        written.remove(MARK);
        two.refresh();
        two.undo();
        let after = files(&two.second);
        for (place, text) in &second {
            if !later.contains_key(place) || place != "history.jsonl" {
                prop_assert_eq!(after.get(place), Some(text), "{}", place);
            }
        }
        for text in written.values().filter(|text| !text.starts_with("->")) {
            prop_assert!(after.values().any(|kept| kept == text), "{} is gone", text);
        }
    }
}

/// People with two accounts often link such folders themselves.
#[test]
fn links_that_the_person_made_are_there_after_the_way_back() {
    for client in [ProviderKind::Claude, ProviderKind::Codex] {
        let two = Two::new(
            client,
            &[
                ("CLAUDE.md", "First."),
                ("AGENTS.md", "First."),
                ("projects/-work/a.jsonl", "{}"),
                ("history.jsonl", "{}"),
            ],
            &[("rules/own.md", "Own.")],
        );
        for name in ["CLAUDE.md", "AGENTS.md", "projects", "history.jsonl"] {
            link(&two.first.join(name), &two.second.join(name)).unwrap();
        }
        let before = files(&two.second);
        two.share().unwrap();
        two.undo();
        assert_eq!(files(&two.second), before, "{client:?}");
    }
}

/// `share` says that the login has its own things back after a failure.
#[test]
fn a_change_that_fails_leaves_the_persons_links() {
    let two = Two::claude(
        &[
            ("CLAUDE.md", "First."),
            ("projects/-work/a.jsonl", "{}"),
            ("settings.json", r#"{"model":"#),
        ],
        &[("rules/own.md", "Own.")],
    );
    for name in ["CLAUDE.md", "projects"] {
        link(&two.first.join(name), &two.second.join(name)).unwrap();
    }
    let before = files(&two.second);
    two.share().unwrap_err();
    assert_eq!(files(&two.second), before);
}

/// If either login has such a setting, each keeps its own file.
#[test]
fn a_login_has_its_own_settings_when_the_first_ones_get_a_key() {
    let cases = [
        (
            ProviderKind::Claude,
            "settings.json",
            r#"{"permissions":{"deny":["Bash(rm:*)"]}}"#,
            r#"{"env":{"ANTHROPIC_BASE_URL":"https://example.test"}}"#,
        ),
        (
            ProviderKind::Codex,
            "config.toml",
            "sandbox_mode = \"read-only\"\n",
            "openai_base_url = \"https://example.test\"\n",
        ),
    ];
    for (client, place, own, key) in cases {
        let two = Two::new(client, &[(place, "")], &[(place, own)]);
        two.share().unwrap();
        assert!(two.links().contains(&place.to_owned()));
        fs::write(two.first.join(place), key).unwrap();
        two.refresh();
        assert_eq!(read(&two.second, place), own, "{client:?}");

        // The computer can go off between the link and the file.
        let (here, aside) = (two.second.join(place), two.second.join(BEFORE).join(place));
        fs::rename(&here, &aside).unwrap();
        two.refresh();
        assert_eq!(read(&two.second, place), own, "{client:?}");
        // What the person changes there meanwhile is the login's own.
        fs::write(&here, "").unwrap();
        fs::write(two.first.join(place), "").unwrap();
        two.refresh();
        assert!(two.links().contains(&place.to_owned()));
        two.undo();
        assert_eq!(read(&two.second, place), "", "{client:?}");
    }
}

/// The person keeps the list of notes with their dotfiles.
#[test]
fn a_list_that_is_a_link_gets_the_notes_too() {
    let two = Two::claude(
        &[("projects/-work/memory/a.md", "A.")],
        &[
            (MEMORY, "- [B](b.md)\n"),
            ("projects/-work/memory/b.md", "B."),
        ],
    );
    let dotfiles = two.first.with_file_name("dotfiles");
    write(&dotfiles, &[("MEMORY.md", "- [A](a.md)\n")]);
    link(&dotfiles.join("MEMORY.md"), &two.first.join(MEMORY)).unwrap();
    two.share().unwrap();
    assert_eq!(read(&two.first, MEMORY), "- [A](a.md)\n- [B](b.md)\n");
}

/// Claude Code reads only the beginning of the list, and each login's own one was shorter.
#[test]
fn a_login_still_reads_the_list_of_its_own_notes() {
    let list = |who: &str| -> String {
        let line = |n| format!("- [Note {n} of {who}]({who}-{n}.md): {}\n", "x".repeat(60));
        (0..150).map(line).collect()
    };
    let lead =
        |name: &str| format!("- [More notes]({name}): another list like this one. Read it, too.\n");
    let [first, second, third, fourth] = ["first", "second", "third", "fourth"].map(list);
    let two = Two::claude(&[(MEMORY, &first)], &[(MEMORY, &second)]);
    written(&two.first, MEMORY, 2_000);
    written(&two.second, MEMORY, 3_000);
    // The list that was written last comes first. A second time changes nothing.
    for _ in 0..2 {
        two.share().unwrap();
        let whole = read(&two.first, MEMORY);
        assert_eq!(whole, format!("{}{second}", lead("MEMORY-2.md")));
        assert!(whole.lines().count() <= 200 && whole.len() <= 25_000);
        assert_eq!(read(&two.first, "projects/-work/memory/MEMORY-2.md"), first);
        two.undo();
    }
    // Two more logins, one with older notes and one with newer ones.
    for (name, list, at) in [("third", &third, 1_000), ("fourth", &fourth, 4_000)] {
        let login = two.folder.path().join(name);
        write(&login, &[(MEMORY, list)]);
        written(&login, MEMORY, at);
        share(two.client, &login, &two.first).unwrap();
    }
    let leads = ["MEMORY-4.md", "MEMORY-3.md", "MEMORY-2.md"]
        .map(lead)
        .concat();
    assert_eq!(read(&two.first, MEMORY), leads + &fourth);
    for (name, list) in [("MEMORY-3.md", third), ("MEMORY-4.md", second)] {
        let place = format!("projects/-work/memory/{name}");
        assert_eq!(read(&two.first, &place), list, "{name}");
    }
}

/// A tool for dotfiles such as GNU stow makes only relative links. In the folder below, where
/// they wait while the login shares, they lead nowhere.
#[test]
fn settings_behind_a_relative_link_count_while_the_login_shares() {
    for dotfiles in ["../dotfiles", "<full>/dotfiles"] {
        for (client, place, own, less) in [
            (
                ProviderKind::Claude,
                "settings.json",
                r#"{"cleanupPeriodDays":20}"#,
                r#"{"cleanupPeriodDays":7}"#,
            ),
            (
                ProviderKind::Codex,
                "config.toml",
                "sqlite_home = \"/its/own\"\n",
                "model_provider = \"other\"\n",
            ),
        ] {
            let two = Two::new(client, &[(place, "")], &[]);
            write(two.folder.path(), &[(&format!("dotfiles/{place}"), own)]);
            let full = two.folder.path().to_str().unwrap();
            let there = PathBuf::from(dotfiles.replace("<full>", full)).join(place);
            link(&there, &two.second.join(place)).unwrap();
            two.share().unwrap();
            assert_eq!(read(&two.second, place), "", "both use one file");
            if client == ProviderKind::Codex {
                let record = "sqlite_home=\"/its/own\"";
                assert_eq!(two.start(&["hello"]).argv, ["-c", record, "hello"]);
            }
            // The first login's settings change, and this one goes on with its own.
            write(&two.first, &[(place, less)]);
            two.refresh();
            assert_eq!(fs::read_link(two.second.join(place)).unwrap(), there);
            assert_eq!(read(&two.second, place), own);
            two.undo();
            assert_eq!(read(&two.second, place), own);
        }
    }
}

/// Another login can become the first one while a session runs here, and the change waits.
#[test]
fn a_login_goes_from_one_first_login_to_another() {
    let mine = [("CLAUDE.md", "Mine."), ("rules/own.md", "Mine.")];
    let one = [("CLAUDE.md", "One."), ("skills/one/SKILL.md", "One.")];
    // Vapor 0.8.0 and 0.8.1 wrote nothing down.
    for noted in [true, false] {
        let two = Two::claude(&one, &mine);
        let before = files(&two.second);
        two.share().unwrap();
        if !noted {
            fs::remove_file(two.second.join(MARK)).unwrap();
        }
        assert!(two.is_done(true));
        let other = two.folder.path().join("other");
        write(&other, &[("CLAUDE.md", "Other."), ("settings.json", "{}")]);
        let is_done = |shares| is_done(two.client, &two.second, &other, shares);
        assert!(!is_done(true) && !is_done(false));
        refresh(two.client, &two.second, &other).unwrap();
        assert_eq!(read(&two.second, "CLAUDE.md"), "One.", "nothing yet");

        share(two.client, &two.second, &other).unwrap();
        assert!(is_done(true) && two.links().is_empty());
        assert_eq!(read(&two.second, "CLAUDE.md"), "Other.");
        assert!(!is_there(&two.second.join("skills/one")));
        // Whichever folder the caller names, these are the links to take away.
        two.undo();
        let mut after = files(&two.second);
        after.retain(|place, _| noted || !place.starts_with(WHILE));
        assert_eq!(after, before);
    }
}

/// The names are from Claude Code's own list of variables.
#[test]
fn settings_that_name_a_profile_or_a_newer_service_stay_with_their_login() {
    let names = [
        "ANTHROPIC_PROFILE",
        "CLAUDE_CODE_USE_ANTHROPIC_AWS",
        "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
        "CLAUDE_CODE_USE_MANTLE",
    ];
    let shared = names.into_iter().filter(|name| {
        let text = format!(r#"{{"env":{{"{name}":"1"}}}}"#);
        let two = Two::claude(&[("settings.json", &text)], &[]);
        two.share().unwrap();
        is_there(&two.second.join("settings.json"))
    });
    assert_eq!(shared.collect::<Vec<_>>(), [""; 0]);
}

/// Settings that stay with their login name scripts in its own folder. A client goes on without
/// a hook that it can't find.
#[test]
fn a_login_that_keeps_its_settings_keeps_its_hooks() {
    let claude = [
        r#"{"cleanupPeriodDays":365,"hooks":{}}"#,
        r#"{"apiKeyHelper":"/bin/key","hooks":{}}"#,
    ];
    let codex = [
        "model_provider = \"work\"",
        "openai_base_url = \"https://work.test\"",
    ];
    for (client, settings, texts) in [
        (ProviderKind::Claude, "settings.json", claude),
        (ProviderKind::Codex, "config.toml", codex),
    ] {
        for own in texts {
            let mine = [
                (settings, own),
                ("hooks/guard.sh", "Guard."),
                ("hooks.json", "{}"),
            ];
            let hooks = [("hooks/other.sh", "Other."), ("hooks.json", "[]")];
            for first in [&hooks[..], &[]] {
                let two = Two::new(client, first, &mine);
                two.share().unwrap();
                for (place, text) in mine {
                    assert_eq!(read(&two.second, place), text, "{own}");
                }
            }
        }
    }
    // A login without hooks has those of the first one all the same.
    let own = [("config.toml", codex[0])];
    let two = Two::codex(&[("hooks.json", "[]")], &own);
    two.share().unwrap();
    assert_eq!(read(&two.second, "hooks.json"), "[]");
}

#[test]
fn hooks_come_back_with_the_settings_that_name_them() {
    let own = r#"{"hooks":{}}"#;
    let first = [("settings.json", "{}"), ("hooks/other.sh", "Other.")];
    let two = Two::claude(
        &first,
        &[("settings.json", own), ("hooks/guard.sh", "Guard.")],
    );
    let before = files(&two.second);
    two.share().unwrap();
    assert_eq!(read(&two.second, "hooks/other.sh"), "Other.");
    let key = r#"{"apiKeyHelper":"/bin/key"}"#;
    fs::write(two.first.join("settings.json"), key).unwrap();
    two.refresh();
    assert_eq!(read(&two.second, "settings.json"), own);
    assert_eq!(read(&two.second, "hooks/guard.sh"), "Guard.");
    two.undo();
    assert_eq!(files(&two.second), before);
}

/// The daemon ends after the last file is back, and before its own note about the change is gone.
#[test]
fn an_interruption_at_the_very_end_leaves_the_persons_links() {
    let two = Two::claude(&[("CLAUDE.md", "First."), ("settings.json", "{}")], &[]);
    link(&two.first.join("CLAUDE.md"), &two.second.join("CLAUDE.md")).unwrap();
    let before = files(&two.second);
    two.share().unwrap();
    let mut mark = Mark::read(&two.second).unwrap();
    two.undo();
    assert_eq!(files(&two.second), before);

    mark.changes = true;
    mark.write(&two.second).unwrap();
    assert!(!two.is_done(false), "the daemon goes on with the change");
    // There is nothing to take away the second time.
    for _ in 0..2 {
        two.undo();
        assert!(two.is_done(false));
        assert_eq!(files(&two.second), before);
    }
}

/// Vapor 0.8.0 and 0.8.1 wrote nothing down. Here the person had linked both logins to one file
/// before, and Vapor can't tell which of the other links were there.
#[test]
fn the_update_leaves_a_file_that_the_person_linked_to_both_logins() {
    let own = r#"{"env":{"EDITOR":"vi"}}"#;
    let first = [("settings.json", "{}"), ("agents/a.md", "First.")];
    let two = Two::claude(&first, &[("settings.json", own)]);
    write(two.folder.path(), &[("dotfiles/CLAUDE.md", "Both.")]);
    let both = two.folder.path().join("dotfiles/CLAUDE.md");
    for login in [&two.first, &two.second] {
        link(&both, &login.join("CLAUDE.md")).unwrap();
    }
    let before = files(&two.second);
    two.share().unwrap();
    fs::remove_file(two.second.join(MARK)).unwrap();
    assert!(two.is_done(true), "the daemon changes nothing");
    two.undo();
    let after = files(&two.second).into_iter();
    let (aside, after): (BTreeMap<_, _>, BTreeMap<_, _>) =
        after.partition(|(place, _)| place.starts_with(WHILE));
    assert_eq!(after, before);
    let links = ["agents", "keybindings.json", "settings.json"];
    let links = links.map(|place| format!("{WHILE}/{place}"));
    assert_eq!(aside.into_keys().collect::<Vec<_>>(), links);
}

/// Vapor 0.8.2 wrote nothing down, either. It leaves out the first login's settings where they
/// would delete the other one's conversations earlier.
#[test]
fn the_update_from_0_8_2_deletes_no_conversation_earlier() {
    let short = r#"{"cleanupPeriodDays":7}"#;
    let first = [("settings.json", short), ("CLAUDE.md", "First.")];
    let two = Two::claude(&first, &[("projects/a/b.jsonl", "{}")]);
    fs::create_dir(two.second.join(BEFORE)).unwrap();
    link(&two.first.join("CLAUDE.md"), &two.second.join("CLAUDE.md")).unwrap();
    two.refresh();
    assert!(!is_there(&two.second.join("settings.json")));
    let keeps = keeps_settings(two.client, &two.second, &two.first);
    assert_eq!(keeps, Some(true));
}

#[test]
fn a_login_has_its_longer_time_again_when_the_first_ones_gets_shorter() {
    let long = r#"{"cleanupPeriodDays":365}"#;
    for is_noted in [true, false] {
        let two = Two::claude(&[("settings.json", "{}")], &[("settings.json", long)]);
        two.share().unwrap();
        if !is_noted {
            // As Vapor 0.8.2 leaves it.
            fs::remove_file(two.second.join(MARK)).unwrap();
        }
        let keeps = || keeps_settings(two.client, &two.second, &two.first);
        write(&two.first, &[("settings.json", long)]);
        assert_eq!(keeps(), Some(true), "until a start puts them aside");
        two.refresh();
        assert_eq!(keeps(), Some(false));
        write(&two.first, &[("settings.json", "{}")]);
        assert_eq!(keeps(), Some(true));
        two.refresh();
        assert_eq!(read(&two.second, "settings.json"), long);
    }
}

/// A tool that tidies up takes `before-sharing` away while it is empty.
#[test]
fn a_login_shares_until_the_way_back_after_somebody_tidied_up() {
    let two = Two::claude(&[("CLAUDE.md", "First."), ("agents/a.md", "First.")], &[]);
    two.share().unwrap();
    fs::remove_dir(two.second.join(BEFORE)).unwrap();
    assert!(is_shared(&two.second) && two.is_done(true) && !two.is_done(false));
    two.share().unwrap();
    two.undo();
    assert_eq!(two.links(), [""; 0]);
    assert!(two.is_done(false) && files(&two.second).is_empty());
}

#[test]
fn a_note_can_get_the_name_that_another_one_had() {
    let renamed = [("a.md", "a-2.md"), ("a-2.md", "a-2-2.md")];
    let renamed = renamed.map(|(old, new)| (old.to_owned(), new.to_owned()));
    let list = "- [A](a.md): one\n- [B](a-2.md), see [C](c.md)\n[D](\n";
    assert_eq!(
        notes::with_new_names(list, &renamed.into()),
        "- [A](a-2.md): one\n- [B](a-2-2.md), see [C](c.md)\n[D](\n"
    );
}

/// The manual says how to do it by hand.
#[test]
fn look_b_a_login_that_somebody_set_back_by_hand_has_its_own_files() {
    let two = Two::claude(&[("CLAUDE.md", "First.")], &[("CLAUDE.md", "Own.")]);
    let before = files(&two.second);
    two.share().unwrap();
    for place in two.links() {
        fs::remove_file(two.second.join(place)).unwrap();
    }
    let aside = two.second.join(BEFORE);
    fs::rename(aside.join("CLAUDE.md"), two.second.join("CLAUDE.md")).unwrap();
    fs::remove_dir(aside).unwrap();
    fs::remove_file(two.second.join(MARK)).unwrap();
    assert!(!is_shared(&two.second));
    assert_eq!(files(&two.second), before);
}

/// The first login gets a key, and later it is gone again.
#[test]
fn look_b_hooks_and_settings_go_and_come_back_together() {
    let own = r#"{"hooks":{}}"#;
    let key = r#"{"apiKeyHelper":"/bin/key"}"#;
    let two = Two::claude(
        &[("settings.json", "{}"), ("hooks/other.sh", "Other.")],
        &[("settings.json", own), ("hooks/guard.sh", "Guard.")],
    );
    let before = files(&two.second);
    two.share().unwrap();
    for _ in 0..2 {
        let shared = files(&two.second);
        write(&two.first, &[("settings.json", key)]);
        two.refresh();
        assert_eq!(read(&two.second, "settings.json"), own);
        assert_eq!(read(&two.second, "hooks/guard.sh"), "Guard.");
        write(&two.first, &[("settings.json", "{}")]);
        two.refresh();
        assert_eq!(read(&two.second, "settings.json"), "{}");
        assert_eq!(read(&two.second, "hooks/other.sh"), "Other.");
        assert!(files(&two.second).keys().all(|place| {
            shared.contains_key(place) || place.starts_with("hooks") || place == MARK
        }));
    }
    two.undo();
    assert_eq!(files(&two.second), before);
}

/// 0.8.1 put the scripts aside and left the settings that name them.
#[test]
fn look_b_the_update_brings_the_scripts_back() {
    let own = r#"{"apiKeyHelper":"/bin/key"}"#;
    let two = Two::claude(
        &[("hooks/other.sh", "Other.")],
        &[("settings.json", own), ("hooks/guard.sh", "Guard.")],
    );
    let before = files(&two.second);
    make_folder(&two.second.join(BEFORE)).unwrap();
    let hooks = two.second.join("hooks");
    fs::rename(&hooks, two.second.join(BEFORE).join("hooks")).unwrap();
    for place in ["CLAUDE.md", "hooks", "keybindings.json"] {
        link(&two.first.join(place), &two.second.join(place)).unwrap();
    }
    assert!(two.is_done(true));
    two.refresh();
    assert_eq!(read(&two.second, "hooks/guard.sh"), "Guard.");
    two.undo();
    let mut after = files(&two.second);
    after.retain(|place, _| !place.starts_with(WHILE));
    assert_eq!(after, before);
}

/// A session that has worked since before the update starts its next client with the code of
/// 0.8.1, which is `sharing_081.rs` here.
fn starts_with_081(two: &Two) {
    starts_after_a_look(two, hides(two));
}

/// Whether the daemon hides from such a session whose files the login uses.
fn hides(two: &Two) -> bool {
    keeps_settings(two.client, &two.second, &two.first).unwrap()
}

/// The daemon looked a while ago, and `hides` is what it found.
fn starts_after_a_look(two: &Two, hides: bool) {
    let first = two.first.to_str().unwrap();
    let mut row = login(two.client, Some(&two.second), Sharing::With(first));
    row.hide_sharing(hides);
    let mut spec = SpawnSpec {
        program: "claude".into(),
        argv: vec!["hello".into()],
        env: Vec::new(),
        cwd: two.folder.path().display().to_string(),
        initial_prompt_via_queue: false,
    };
    crate::sharing_081::apply(&row, &mut spec);
}

/// Claude Code deletes conversations after 30 days when the settings don't say another number.
#[test]
fn look_b_a_session_of_081_leaves_the_settings_that_keep_conversations() {
    let own = r#"{"cleanupPeriodDays":365}"#;
    let mine = [("settings.json", own), ("projects/a/b.jsonl", "{}")];
    let two = Two::claude(&[("settings.json", "{}")], &mine);
    two.share().unwrap();
    assert_eq!(read(&two.second, "settings.json"), own);
    starts_with_081(&two);
    assert_eq!(read(&two.second, "settings.json"), own);
}

#[test]
fn look_b_the_next_start_repairs_what_081_did() {
    let own = r#"{"cleanupPeriodDays":365}"#;
    let mine = [("settings.json", own), ("projects/a/b.jsonl", "{}")];
    let two = Two::claude(&[("settings.json", "{}")], &mine);
    two.share().unwrap();
    starts_with_081(&two);
    two.refresh();
    assert_eq!(read(&two.second, "settings.json"), own);
}

const LONG: &str = r#"{"cleanupPeriodDays":365}"#;

/// The small release shares without a note. It leaves the first login's settings away where the
/// other login has conversations, no settings, and more days than the first one.
#[test]
fn look_b_a_login_of_the_small_release_keeps_its_usual_days() {
    let first = [
        ("settings.json", r#"{"cleanupPeriodDays":7}"#),
        ("CLAUDE.md", "Be brief."),
    ];
    let two = Two::claude(&first, &[("projects/a/b.jsonl", "{}")]);
    fs::create_dir_all(two.second.join(BEFORE)).unwrap();
    let place = "CLAUDE.md";
    link(&two.first.join(place), &two.second.join(place)).unwrap();
    two.refresh();
    assert!(!two.second.join("settings.json").exists());
    assert!(hides(&two));
}

/// The first login's number is as long as the other one's for a while.
#[test]
fn look_b_a_number_that_was_raised_and_lowered_again() {
    let mine = [("settings.json", LONG), ("projects/a/b.jsonl", "{}")];
    let two = Two::claude(&[("settings.json", "{}")], &mine);
    two.share().unwrap();
    assert!(hides(&two));
    write(&two.first, &[("settings.json", LONG)]);
    starts_with_081(&two);
    write(&two.first, &[("settings.json", "{}")]);
    two.refresh();
    assert_eq!(read(&two.second, "settings.json"), LONG);
    // A newer version's start makes the link, and then an old session finds the others.
    write(&two.first, &[("settings.json", LONG)]);
    two.refresh();
    assert!(!hides(&two));
    starts_with_081(&two);
    write(&two.first, &[("settings.json", "{}")]);
    two.refresh();
    assert_eq!(read(&two.second, "settings.json"), LONG);
}

/// The same after the small release, which writes nothing down.
#[test]
fn look_b_a_number_that_was_raised_and_lowered_after_the_small_release() {
    let mine = [("settings.json", LONG), ("projects/a/b.jsonl", "{}")];
    let two = Two::claude(&[("settings.json", "{}")], &mine);
    two.share().unwrap();
    fs::remove_file(two.second.join(MARK)).unwrap();
    fs::create_dir_all(two.second.join(BEFORE)).unwrap();
    write(&two.first, &[("settings.json", LONG)]);
    starts_with_081(&two);
    two.refresh();
    assert!(!hides(&two));
    write(&two.first, &[("settings.json", "{}")]);
    two.refresh();
    assert_eq!(read(&two.second, "settings.json"), LONG);
}
