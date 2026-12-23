// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Which instructions and tools of a login differ from those of the person's first one.

use super::Check;
use std::path::Path;
use vapor_core::usage_outlook::series;
use vapor_proto::{AccountRecord, ProviderKind, Sharing};
use vapor_providers::claude_auth::same_folder;
use vapor_providers::sharing::{self, Own};

/// `rows` are the logins of one client on this computer.
pub(super) fn checks(rows: &[AccountRecord], home: &Path) -> Vec<Check> {
    let checks = rows.iter().filter_map(|row| check(row, rows, home));
    checks.flatten().collect()
}

fn check(row: &AccountRecord, rows: &[AccountRecord], home: &Path) -> Option<Vec<Check>> {
    let id = &row.id.0;
    let folder = sharing::folder(row, home).filter(|folder| folder.is_dir())?;
    let shares = sharing::is_shared(&folder);
    let waits = " once no session runs there";
    if row.is_separate() {
        let own = if shares {
            format!(" It gets its own instructions and tools back{waits}.")
        } else {
            String::new()
        };
        let says = format!("{id} is separate. No session moves there or away.{own}");
        return Some(vec![Check::fine("logins", says)]);
    }
    let from = sharing::giver(row, rows, home)?;
    if same_folder(&folder, &from) {
        return None;
    }
    let first = sharing::in_home(&from, home);
    let choose = format!("Open {id} under Usage in Vapor, and choose");
    let uses = format!("{id} uses the instructions and tools in {first}");
    let mut checks = Vec::new();
    match row.sharing() {
        Sharing::With(_) if !from.is_dir() => {
            let says = format!("{uses}, and that folder is gone.");
            return Some(vec![Check::warn(
                "logins",
                says,
                format!("{choose} Keep separate."),
            )]);
        }
        Sharing::With(_) if !shares => {
            return Some(vec![Check::fine("logins", format!("{uses}{waits}."))]);
        }
        Sharing::Kept if shares => {
            let says = format!("{id} gets its own instructions and tools back{waits}.");
            return Some(vec![Check::fine("logins", says)]);
        }
        _ => {}
    }
    let has = sharing::own(row.provider, &folder, &from);
    if shares {
        if !has.names.is_empty() {
            checks.push(Check::warn(
                "logins",
                format!("{uses}, and also has its own {}.", has.in_short()),
                format!("Move what every login should have to {first}."),
            ));
        }
    } else {
        let lacks = sharing::lacks(row.provider, &folder, &from);
        if let Some(says) = difference(&has, lacks, &first) {
            let says = format!("{id} {says}");
            checks.push(match row.sharing() {
                Sharing::Kept => Check::fine("logins", says),
                _ => Check::warn("logins", says, format!("{choose} Share or Keep separate.")),
            });
        }
    }
    if !has.apart.is_empty() {
        let files = series(&has.apart);
        checks.push(Check::warn(
            "logins",
            format!(
                "{id} doesn't share {files} with {first}, because one of the two has a setting \
                 for one login only, such as a key, a service, or how long conversations stay."
            ),
            "Write the permission rules, hooks, and tools that both need into both.",
        ));
    }
    if row.provider == ProviderKind::Claude {
        let servers = sharing::own_servers(&folder, &from);
        if !servers.is_empty() {
            let word = if servers.len() == 1 {
                "server"
            } else {
                "servers"
            };
            checks.push(Check::warn(
                "logins",
                format!("Only {id} has the MCP {word} {}.", series(&servers)),
                "To use one on every login, run `claude mcp add` where CLAUDE_CONFIG_DIR isn't \
                 set.",
            ));
        }
    }
    if let Some(aside) = sharing::put_aside(&folder) {
        let aside = sharing::in_home(&aside, home);
        checks.push(Check::warn(
            "logins",
            format!("Files of {id} gave way to shared ones, and Vapor keeps them in {aside}."),
            "Take out what you need, and delete that folder.",
        ));
    }
    Some(checks)
}

/// What changes for a session that moves to a login with other files.
fn difference(has: &Own, mut lacks: Own, first: &str) -> Option<String> {
    let instructions = has.instructions || lacks.instructions;
    lacks.names.retain(|name| !has.names.contains(name));
    let its = format!("has its own {}", has.in_short());
    let less = format!("lacks {} of {first}", lacks.in_short());
    let (says, moved) = match (has.names.is_empty(), lacks.names.is_empty()) {
        (true, true) if has.memory || lacks.memory => {
            let own = "has its own memory of your projects".to_owned();
            (own, "goes on with that one")
        }
        (true, true) => return None,
        (true, false) => (less, "goes on without them"),
        (false, no_less) => {
            let says = if no_less {
                its
            } else {
                format!("{its}, and {less}")
            };
            let moved = match instructions {
                true => "works by other rules",
                false => "goes on with other settings and tools",
            };
            (says, moved)
        }
    };
    Some(format!("{says}. A session that moves there {moved}."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doctor::{CheckStatus, DoctorReport, format_doctor_report};
    use std::fs;
    use std::path::PathBuf;
    use tempfile::TempDir;

    type Files<'a> = &'a [(&'a str, &'a str)];

    /// A made-up home with the person's own login of a client, and one more in `work`.
    struct Bed {
        home: TempDir,
        rows: Vec<AccountRecord>,
    }

    impl Bed {
        fn new(client: ProviderKind, first: Files, work: Files) -> Self {
            let home = tempfile::tempdir().unwrap();
            let row = |id: &str, folder: Option<PathBuf>| {
                let row = serde_json::json!({
                    "id": format!("{}:{id}", client.as_str()), "label": "dev@example.com",
                    "provider": client, "readiness": "ready", "config_dir": folder,
                    "active_sessions": 0, "active_frontier_sessions": 0, "supports_images": true,
                });
                serde_json::from_value(row).unwrap()
            };
            let rows = vec![row("a", None), row("b", Some(home.path().join("work")))];
            let bed = Self { home, rows };
            bed.write(&format!(".{}", client.as_str()), first);
            bed.write("work", work);
            bed
        }

        fn write(&self, folder: &str, files: Files) {
            let folder = self.home.path().join(folder);
            fs::create_dir_all(&folder).unwrap();
            for (place, text) in files {
                let file = folder.join(place);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }
        }

        fn first(&self) -> PathBuf {
            self.home
                .path()
                .join(format!(".{}", self.rows[0].provider.as_str()))
        }

        fn decide(&mut self, sharing: Sharing<'_>) {
            self.rows[1].set_sharing(sharing);
        }

        fn share(&mut self) {
            let first = self.first();
            self.decide(Sharing::With(first.to_str().unwrap()));
            let work = self.home.path().join("work");
            sharing::share(self.rows[1].provider, &work, &first).unwrap();
        }

        /// The doctor's lines about these logins.
        fn says(&self) -> String {
            let checks = checks(&self.rows, self.home.path());
            let overall = CheckStatus::Ok;
            format_doctor_report(&DoctorReport { overall, checks })
        }
    }

    const RULES: Files = &[
        ("CLAUDE.md", "First."),
        ("skills/review/SKILL.md", "First."),
        ("skills/plan/SKILL.md", "First."),
    ];

    #[test]
    fn a_login_with_other_files_is_named_with_what_differs() {
        let choose = "Open claude:b under Usage in Vapor, and choose Share or Keep separate.";
        let own: Files = &[("CLAUDE.md", "Work."), ("skills/mail/SKILL.md", "Work.")];
        let none: Files = &[];
        for (work, says) in [
            (
                own,
                "claude:b has its own CLAUDE.md and skills/mail, and lacks 2 skills of ~/.claude. \
                 A session that moves there works by other rules.",
            ),
            (
                none,
                "claude:b lacks CLAUDE.md and 2 skills of ~/.claude. A session that moves there \
                 goes on without them.",
            ),
        ] {
            let mut bed = Bed::new(ProviderKind::Claude, RULES, work);
            let shown = bed.says();
            assert!(shown.contains(says) && shown.contains(choose), "{shown}");
            assert!(
                !shown.contains("claude:a") && !shown.contains('@'),
                "{shown}"
            );
            // The person decided that it stays like this.
            bed.decide(Sharing::Kept);
            let shown = bed.says();
            assert!(shown.contains(says) && !shown.contains(choose), "{shown}");
            bed.share();
            assert_eq!(
                bed.says(),
                Bed::new(ProviderKind::Claude, RULES, RULES).says()
            );
        }
        let settings = r#"{"permissions": {"deny": ["Bash(rm:*)"]}}"#;
        let bed = Bed::new(ProviderKind::Claude, &[], &[("settings.json", settings)]);
        let moved = "claude:b has its own settings.json. A session that moves there goes on with \
                     other settings and tools.";
        assert!(bed.says().contains(moved), "{}", bed.says());
        let notes = [("projects/-work/memory/MEMORY.md", "Learned.")];
        let bed = Bed::new(ProviderKind::Claude, &notes, &[]);
        let moved = "claude:b has its own memory of your projects. A session that moves there \
                     goes on with that one.";
        assert!(bed.says().contains(moved), "{}", bed.says());
    }

    #[test]
    fn a_login_that_shares_is_named_only_for_what_it_has_alone() {
        let mut bed = Bed::new(ProviderKind::Claude, RULES, &[("CLAUDE.md", "Work.")]);
        bed.share();
        let nothing = bed.says();
        assert!(!nothing.contains("claude:b"), "{nothing}");
        let servers = r#"{"mcpServers": {"notes": {"env": {"KEY": "secret"}}}}"#;
        bed.write(
            "work",
            &[("skills/new/SKILL.md", "New."), (".claude.json", servers)],
        );
        bed.write("work/while-sharing", &[("CLAUDE.md", "Old.")]);
        let shown = bed.says();
        for says in [
            "claude:b uses the instructions and tools in ~/.claude, and also has its own \
             skills/new.",
            "Move what every login should have to ~/.claude.",
            "Only claude:b has the MCP server notes.",
            "Files of claude:b gave way to shared ones, and Vapor keeps them in \
             ~/work/while-sharing.",
        ] {
            assert!(shown.contains(says), "{shown}");
        }
        assert!(!shown.contains("secret"), "{shown}");
    }

    #[test]
    fn settings_for_one_login_only_are_named() {
        let first = [("config.toml", "[mcp_servers.notes]\ncommand = \"notes\"\n")];
        let work = [(
            "config.toml",
            "openai_base_url = \"https://example.test\"\n",
        )];
        let mut bed = Bed::new(ProviderKind::Codex, &first, &work);
        let says = "codex:b doesn't share config.toml with ~/.codex, because one of the two has a \
                    setting for one login only, such as a key, a service, or how long \
                    conversations stay.";
        assert!(bed.says().contains(says), "{}", bed.says());
        bed.share();
        assert!(bed.says().contains(says), "{}", bed.says());
    }

    #[test]
    fn a_change_that_waits_and_a_folder_that_is_gone_are_named() {
        let mut bed = Bed::new(ProviderKind::Claude, RULES, &[("CLAUDE.md", "Work.")]);
        let first = bed.first();
        bed.decide(Sharing::With(first.to_str().unwrap()));
        let says = "claude:b uses the instructions and tools in ~/.claude once no session runs \
                    there.";
        assert!(bed.says().contains(says), "{}", bed.says());
        bed.share();
        bed.decide(Sharing::Kept);
        let back = "gets its own instructions and tools back once no session runs there.";
        assert!(
            bed.says().contains(&format!("claude:b {back}")),
            "{}",
            bed.says()
        );
        bed.decide(Sharing::Separate);
        let separate = format!("claude:b is separate. No session moves there or away. It {back}");
        assert!(bed.says().contains(&separate), "{}", bed.says());

        bed.decide(Sharing::With(first.to_str().unwrap()));
        fs::rename(&first, bed.home.path().join("away")).unwrap();
        let shown = bed.says();
        for says in [
            "claude:b uses the instructions and tools in ~/.claude, and that folder is gone.",
            "Open claude:b under Usage in Vapor, and choose Keep separate.",
        ] {
            assert!(shown.contains(says), "{shown}");
        }
    }
}
