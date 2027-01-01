//! The primer: a short, fixed note that tells a session Vapor started how to work
//! with Vapor, and points it at `vapor guide` for the rest.
//!
//! Each client takes it through its own channel for instructions, so the person's
//! prompt stays theirs and a session started with no prompt still gets it:
//!
//! - Claude Code: `--append-system-prompt`. An owner's own value is kept, with the
//!   primer added after it, because a second flag would replace the first. A launch
//!   that appends a file instead gets no primer, since the two flags cannot always be
//!   combined.
//! - Codex: `-c developer_instructions=...`, which reaches the model as a developer
//!   message. When the owner sets `developer_instructions` themselves, on the command
//!   line or in a `config.toml` Codex reads (its home, the project's `.codex` folders,
//!   or `/etc/codex`), Vapor leaves it alone and sends no primer.
//! - Antigravity: `--add-dir` naming a folder of Vapor's own that holds the primer as
//!   `AGENTS.md`, which Antigravity loads as an always-on rule. Nothing is written into
//!   the person's project or their `~/.gemini`.
//!
//! The primer is the same text in every build's sessions, so fuel metering can
//! recognize its arguments exactly and set them aside ([`launch_options`]).
//!
use std::path::{Path, PathBuf};
use vapor_core::SpawnSpec;
use vapor_proto::ProviderKind;

/// The primer text.
pub const PRIMER: &str = include_str!("primer.md");

const CLAUDE_FLAG: &str = "--append-system-prompt";
const CODEX_KEY: &str = "developer_instructions";

/// What [`apply`] did to a launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applied {
    /// The primer went in through the client's own channel.
    Added,
    /// The owner's own appended system prompt was kept, with the primer after it.
    Merged,
    /// No primer was sent, for the reason given.
    Skipped(&'static str),
}

/// The Codex override that carries the primer. Values are read as TOML, and a JSON
/// string with only these escapes is a valid TOML basic string.
pub fn codex_setting() -> String {
    format!(
        "{CODEX_KEY}={}",
        serde_json::Value::String(PRIMER.to_owned())
    )
}

/// Add the primer to a session's launch. `home` locates Codex's default config and the
/// folder that holds Antigravity's copy of the primer.
pub fn apply(kind: ProviderKind, spec: &mut SpawnSpec, home: Option<&Path>) -> Applied {
    if !runs_client(kind, &spec.program) {
        return Applied::Skipped("the launch does not run the client directly");
    }
    let end = options_end(&spec.argv);
    match kind {
        ProviderKind::Grok => {
            if spec.argv[..end].iter().any(|a| {
                matches!(
                    a.split('=').next(),
                    Some(
                        "--rules"
                            | "--system-prompt"
                            | "--system-prompt-override"
                            | "--system-prompt-file"
                    )
                )
            }) {
                return Applied::Skipped("the launch has its own instructions");
            }
            spec.argv
                .splice(0..0, ["--rules".into(), PRIMER.to_owned()]);
            Applied::Added
        }
        ProviderKind::Claude => {
            let options = &spec.argv[..end];
            let file_flag = format!("{CLAUDE_FLAG}-file");
            if options
                .iter()
                .any(|a| *a == file_flag || a.starts_with(&format!("{file_flag}=")))
            {
                return Applied::Skipped("the launch appends a system prompt file");
            }
            // The client keeps the last value it is given, in either form, so merge into that one.
            let prefix = format!("{CLAUDE_FLAG}=");
            let last = options.iter().enumerate().rev().find_map(|(i, a)| {
                if a.starts_with(&prefix) {
                    Some(i)
                } else if a == CLAUDE_FLAG && i + 1 < end {
                    Some(i + 1)
                } else {
                    None
                }
            });
            if let Some(i) = last {
                spec.argv[i] = format!("{}\n\n{PRIMER}", spec.argv[i]);
                return Applied::Merged;
            }
            spec.argv
                .splice(0..0, [CLAUDE_FLAG.to_owned(), PRIMER.to_owned()]);
            Applied::Added
        }
        ProviderKind::Codex => {
            if codex_override(&spec.argv, assigns_instructions) {
                return Applied::Skipped("developer_instructions is set on the command line");
            }
            let login = spec
                .env
                .iter()
                .rev()
                .find(|(k, _)| k == "CODEX_HOME")
                .map(|(_, v)| v.as_str());
            for folder in codex_config_folders(login, home, &spec.cwd) {
                match std::fs::read_to_string(folder.join("config.toml")) {
                    Ok(text) if config_sets_instructions(&text) => {
                        return Applied::Skipped("developer_instructions is set in config.toml");
                    }
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        return Applied::Skipped("config.toml could not be read");
                    }
                    _ => {}
                }
            }
            spec.argv.splice(0..0, ["-c".to_owned(), codex_setting()]);
            Applied::Added
        }
        ProviderKind::Antigravity => match home.map(antigravity_folder) {
            None => Applied::Skipped("there is no home folder for the primer"),
            Some(Err(_)) => Applied::Skipped("the primer folder could not be written"),
            Some(Ok(dir)) => {
                spec.argv.splice(
                    0..0,
                    ["--add-dir".to_owned(), dir.to_string_lossy().into_owned()],
                );
                Applied::Added
            }
        },
    }
}

/// Whether a launch runs the client itself. A managed launcher or a wrapper script may not take
/// the client's flags.
pub(crate) fn runs_client(kind: ProviderKind, program: &str) -> bool {
    let expected = kind.command();
    Path::new(program).file_name() == Some(std::ffi::OsStr::new(expected))
        || program == crate::program(kind)
}

/// Options before `--`, excluding the primer, what a login shares, and the Codex flags that
/// suppress update and model questions. These flags do not affect metering.
pub fn launch_options(kind: ProviderKind, argv: &[String]) -> Vec<&str> {
    let options = &argv[..options_end(argv)];
    let [flag, no_question] = crate::codex::NO_UPDATE_QUESTION;
    let own = match kind {
        ProviderKind::Grok => vec![("--rules", PRIMER.to_owned())],
        ProviderKind::Claude => vec![(CLAUDE_FLAG, PRIMER.to_owned())],
        ProviderKind::Codex => vec![
            (flag, codex_setting()),
            (flag, no_question.to_owned()),
            (flag, crate::codex::NO_MODEL_NUDGE[1].to_owned()),
        ],
        ProviderKind::Antigravity => Vec::new(),
    };
    let mut out = Vec::with_capacity(options.len());
    let mut i = 0;
    while let Some(option) = options.get(i) {
        let value = options.get(i + 1);
        let is_own = own.iter().any(|(f, v)| option == f && value == Some(v))
            || kind == ProviderKind::Codex
                && option == flag
                && value.is_some_and(|v| v.starts_with(crate::codex::DECLINED_MODELS));
        let words = match is_own {
            true => 2,
            false => crate::sharing::added_words(kind, &options[i..]),
        };
        if words == 0 {
            out.push(option.as_str());
        }
        i += words.max(1);
    }
    out
}

pub(crate) fn options_end(argv: &[String]) -> usize {
    argv.iter().position(|a| a == "--").unwrap_or(argv.len())
}

pub(crate) fn codex_override(options: &[String], assigns: fn(&str) -> bool) -> bool {
    let mut iter = options[..options_end(options)].iter();
    while let Some(arg) = iter.next() {
        let value = match arg.as_str() {
            "-c" | "--config" => iter.next().map(String::as_str),
            other => other
                .strip_prefix("--config=")
                .or_else(|| other.strip_prefix("-c")),
        };
        if value.is_some_and(assigns) {
            return true;
        }
    }
    false
}

/// A line that assigns `developer_instructions` anywhere in the file: in any table, as a
/// dotted or quoted key, or inside an inline table. Reading more than that would need a
/// TOML parser; a false match only means no primer for that harness.
fn config_sets_instructions(text: &str) -> bool {
    text.lines().any(assigns_instructions)
}

fn assigns_instructions(line: &str) -> bool {
    line.match_indices(CODEX_KEY).any(|(at, _)| {
        line[at + CODEX_KEY.len()..]
            .trim_start_matches(['"', '\''])
            .trim_start()
            .starts_with('=')
    })
}

pub(crate) fn codex_config_folders(
    login: Option<&str>,
    home: Option<&Path>,
    cwd: &str,
) -> Vec<PathBuf> {
    let folder = login
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("CODEX_HOME").map(PathBuf::from))
        .or_else(|| home.map(|h| h.join(".codex")));
    let mut configs: Vec<_> = folder.into_iter().collect();
    configs.extend(project_codex_folders(Path::new(cwd)));
    configs.push(PathBuf::from("/etc/codex"));
    configs
}

/// The `.codex` folders Codex reads project settings from: the launch folder and each
/// folder above it, up to the repository root that holds `.git`.
pub(crate) fn project_codex_folders(cwd: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for dir in cwd.ancestors() {
        out.push(dir.join(".codex"));
        if dir.join(".git").exists() {
            break;
        }
    }
    if !cwd.ancestors().any(|d| d.join(".git").exists()) {
        out.truncate(1);
    }
    out
}

/// Write the primer as `AGENTS.md` in a folder named by its digest, once, and return
/// the folder. A folder of Vapor's own keeps the person's files untouched.
fn antigravity_folder(home: &Path) -> std::io::Result<PathBuf> {
    use sha2::{Digest, Sha256};
    let digest = format!("{:x}", Sha256::digest(PRIMER.as_bytes()));
    let dir = home.join(".local/state/vapor/primer").join(&digest[..16]);
    let file = dir.join("AGENTS.md");
    if std::fs::read_to_string(&file).is_ok_and(|text| text == PRIMER) {
        return Ok(dir);
    }
    std::fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!(".AGENTS.md.{}", std::process::id()));
    std::fs::write(&tmp, PRIMER)?;
    std::fs::rename(&tmp, &file)?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(program: &str, argv: &[&str]) -> SpawnSpec {
        SpawnSpec {
            program: program.into(),
            argv: argv.iter().map(|s| s.to_string()).collect(),
            env: Vec::new(),
            cwd: "/tmp".into(),
            initial_prompt_via_queue: true,
        }
    }

    #[must_use]
    struct TempDir(PathBuf);

    impl std::ops::Deref for TempDir {
        type Target = Path;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl AsRef<Path> for TempDir {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn tmp_home(name: &str) -> TempDir {
        let dir = std::env::temp_dir().join(format!(
            "vapor-primer-{name}-{}-{}",
            std::process::id(),
            rand::random::<u32>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    #[test]
    fn primer_stays_short_and_follows_the_style() {
        let words = PRIMER.split_whitespace().count();
        assert!(words <= 110, "primer has {words} words");
        assert!(!PRIMER.contains('\u{2014}'), "no em dashes");
        assert!(PRIMER.contains("vapor guide"));
        assert!(PRIMER.contains("vapor guidance")); // [field.project]
        let guidance = PRIMER
            .lines()
            .find(|line| line.contains("vapor guidance"))
            .unwrap();
        assert!(guidance.contains("start") && guidance.contains("switch"));
        assert!(PRIMER.contains("standing permission") && PRIMER.contains("review")); // [land.commit]
        assert!(PRIMER.contains("without asking again"));
        assert!(
            PRIMER.contains("Before pushing") && PRIMER.contains("preference <repo-url> <base>")
        );
        assert!(PRIMER.contains("vapor mission create"));
        assert!(PRIMER.contains("`vapor monitor` wakes this session"));
        assert!(PRIMER.contains("outlives it"));
        assert_eq!(PRIMER.matches("`vapor work`").count(), 1);
        assert!(PRIMER.contains("vapor field status --file PATH")); // [field.project]
        assert!(PRIMER.contains("vapor land --no-merge"));
        assert!(PRIMER.contains("Keep sessions running during harness cleanup"));
    }

    #[test]
    fn claude_gets_the_primer_before_the_prompt() {
        let home = tmp_home("claude");
        let mut s = spec("claude", &["--model", "m", "--", "fix the bug"]);
        assert_eq!(
            apply(ProviderKind::Claude, &mut s, Some(&home)),
            Applied::Added
        );
        assert_eq!(s.argv[0], CLAUDE_FLAG);
        assert_eq!(s.argv[1], PRIMER);
        assert_eq!(&s.argv[4..], ["--", "fix the bug"]);
        assert_eq!(
            launch_options(ProviderKind::Claude, &s.argv),
            ["--model", "m"]
        );
    }

    #[test]
    fn claude_keeps_the_owners_appended_prompt() {
        let home = tmp_home("claude-own");
        let mut s = spec(
            "claude",
            &[CLAUDE_FLAG, "Be brief.", "--", "--append-system-prompt"],
        );
        assert_eq!(
            apply(ProviderKind::Claude, &mut s, Some(&home)),
            Applied::Merged
        );
        assert_eq!(s.argv.len(), 4);
        assert_eq!(s.argv[1], format!("Be brief.\n\n{PRIMER}"));
        assert_eq!(
            s.argv[3], "--append-system-prompt",
            "the prompt is untouched"
        );

        let mut s = spec("claude", &["--append-system-prompt=Be brief."]);
        assert_eq!(
            apply(ProviderKind::Claude, &mut s, Some(&home)),
            Applied::Merged
        );
        assert_eq!(
            s.argv,
            [format!("--append-system-prompt=Be brief.\n\n{PRIMER}")]
        );
    }

    #[test]
    fn a_launch_that_does_not_run_the_client_is_left_alone() {
        let home = tmp_home("wrapped");
        let mut s = spec("/usr/local/bin/node", &["bridge.mjs", "launch"]);
        let before = s.argv.clone();
        assert!(matches!(
            apply(ProviderKind::Codex, &mut s, Some(&home)),
            Applied::Skipped(_)
        ));
        assert_eq!(s.argv, before);
    }

    #[test]
    fn codex_gets_developer_instructions_unless_the_owner_set_them() {
        let home = tmp_home("codex");
        let mut s = spec(
            "codex",
            &["--model", "m", "-c", "model_reasoning_effort=\"high\""],
        );
        s.env.push((
            "CODEX_HOME".into(),
            home.join("seat").to_string_lossy().into_owned(),
        ));
        assert_eq!(
            apply(ProviderKind::Codex, &mut s, Some(&home)),
            Applied::Added
        );
        assert_eq!(s.argv[..2], ["-c".to_owned(), codex_setting()]);
        assert_eq!(
            launch_options(ProviderKind::Codex, &s.argv),
            ["--model", "m", "-c", "model_reasoning_effort=\"high\""]
        );

        let mut s = spec("codex", &["-c", "developer_instructions=\"mine\""]);
        assert!(matches!(
            apply(ProviderKind::Codex, &mut s, Some(&home)),
            Applied::Skipped(_)
        ));
        assert_eq!(s.argv.len(), 2);

        let seat = home.join("seat2");
        std::fs::create_dir_all(&seat).unwrap();
        std::fs::write(
            seat.join("config.toml"),
            "model = \"x\"\n[profiles.p]\n  developer_instructions = \"\"\"mine\"\"\"\n",
        )
        .unwrap();
        let mut s = spec("codex", &[]);
        s.env
            .push(("CODEX_HOME".into(), seat.to_string_lossy().into_owned()));
        assert!(matches!(
            apply(ProviderKind::Codex, &mut s, Some(&home)),
            Applied::Skipped(_)
        ));
        assert!(s.argv.is_empty());
    }

    #[test]
    fn codex_setting_is_one_toml_basic_string() {
        let setting = codex_setting();
        let value = setting.strip_prefix("developer_instructions=").unwrap();
        assert!(value.starts_with('"') && value.ends_with('"'));
        assert!(!value.contains('\n'), "newlines are escaped");
        let back: String = serde_json::from_str(value).unwrap();
        assert_eq!(back, PRIMER);
    }

    #[test]
    fn antigravity_reads_the_primer_from_a_folder_of_vapors_own() {
        let home = tmp_home("agy");
        let mut s = spec("agy", &["--model", "m", "--", "go"]);
        assert_eq!(
            apply(ProviderKind::Antigravity, &mut s, Some(&home)),
            Applied::Added
        );
        assert_eq!(s.argv[0], "--add-dir");
        let dir = PathBuf::from(&s.argv[1]);
        assert!(dir.starts_with(home.join(".local/state/vapor/primer")));
        assert_eq!(
            std::fs::read_to_string(dir.join("AGENTS.md")).unwrap(),
            PRIMER
        );
        assert_eq!(&s.argv[4..], ["--", "go"]);
        // A second launch reuses the folder.
        let mut again = spec("agy", &[]);
        apply(ProviderKind::Antigravity, &mut again, Some(&home));
        assert_eq!(again.argv[1], s.argv[1]);
    }

    #[test]
    fn claude_merges_into_the_value_it_keeps_and_leaves_a_prompt_file_alone() {
        let home = tmp_home("claude-forms");
        let mut s = spec(
            "claude",
            &["--append-system-prompt", "A", "--append-system-prompt=B"],
        );
        assert_eq!(
            apply(ProviderKind::Claude, &mut s, Some(&home)),
            Applied::Merged
        );
        assert_eq!(s.argv[1], "A");
        assert_eq!(s.argv[2], format!("--append-system-prompt=B\n\n{PRIMER}"));

        let mut s = spec(
            "claude",
            &["--append-system-prompt=B", "--append-system-prompt", "A"],
        );
        assert_eq!(
            apply(ProviderKind::Claude, &mut s, Some(&home)),
            Applied::Merged
        );
        assert_eq!(s.argv[0], "--append-system-prompt=B");
        assert_eq!(s.argv[2], format!("A\n\n{PRIMER}"));

        for argv in [
            &["--append-system-prompt-file", "notes.md"][..],
            &["--append-system-prompt-file=notes.md"][..],
        ] {
            let mut s = spec("claude", argv);
            assert!(matches!(
                apply(ProviderKind::Claude, &mut s, Some(&home)),
                Applied::Skipped(_)
            ));
            assert_eq!(s.argv, argv);
        }
        // Claude needs no home folder.
        let mut s = spec("claude", &[]);
        assert_eq!(apply(ProviderKind::Claude, &mut s, None), Applied::Added);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn codex_finds_the_owners_instructions_in_every_form_and_project_config() {
        let home = tmp_home("codex-forms");
        let seat = home.join("seat");
        for argv in [
            &["-cdeveloper_instructions=\"mine\""][..],
            &["--config", " developer_instructions = \"mine\""][..],
        ] {
            let mut s = spec("codex", argv);
            s.env
                .push(("CODEX_HOME".into(), seat.to_string_lossy().into_owned()));
            assert!(matches!(
                apply(ProviderKind::Codex, &mut s, Some(&home)),
                Applied::Skipped(_)
            ));
        }
        for text in [
            "profiles.p.developer_instructions = \"mine\"\n",
            "\"developer_instructions\" = \"mine\"\n",
            "p = { developer_instructions = \"mine\" }\n",
        ] {
            assert!(config_sets_instructions(text), "{text}");
        }
        assert!(!config_sets_instructions(
            "model_instructions_file = \"x\"\n"
        ));

        // A project's own .codex/config.toml, found from a folder inside the repository.
        let repo = home.join("repo");
        let inner = repo.join("src/app");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::create_dir_all(repo.join(".codex")).unwrap();
        std::fs::write(
            repo.join(".codex/config.toml"),
            "developer_instructions = \"project\"\n",
        )
        .unwrap();
        let mut s = spec("codex", &[]);
        s.cwd = inner.to_string_lossy().into_owned();
        s.env
            .push(("CODEX_HOME".into(), seat.to_string_lossy().into_owned()));
        assert!(matches!(
            apply(ProviderKind::Codex, &mut s, Some(&home)),
            Applied::Skipped(_)
        ));
        assert!(s.argv.is_empty());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn antigravity_without_a_home_folder_gets_no_primer() {
        let mut s = spec("agy", &[]);
        assert!(matches!(
            apply(ProviderKind::Antigravity, &mut s, None),
            Applied::Skipped(_)
        ));
        assert!(s.argv.is_empty());
    }
}
