// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Finds a Claude conversation that was started outside Vapor, so `vapor sessions resume
//! <conversation-id>` can open it under the wrapper.
//!
//! Reads only directory listings, file times, the `cwd` field of transcript records near the
//! end of a transcript, and the ID of the conversation that a copy was made from. Never a
//! credential.

use std::path::{Path, PathBuf};
use vapor_proto::{AccountId, AccountRecord, ProviderKind};
use vapor_providers::claude;

/// Where and how to resume an untracked Claude conversation.
pub(crate) struct Untracked {
    /// The Claude harness whose profile holds the newest copy, which the wrapper copies
    /// the conversation from when it leases another.
    pub(crate) account: AccountId,
    /// The folder the conversation last ran in, which exists here.
    pub(crate) cwd: String,
    pub(crate) adoption: Option<Adoption>,
}

/// An unenrolled profile's files long enough to start the wrapper. A rejected
/// launch takes back only files that still match what Vapor staged.
pub(crate) struct Adoption {
    transcript: vapor_os::private_file::StagedTranscript,
    files: claude::StagedTreeCopy,
}

impl Adoption {
    pub(crate) fn keep(self) {
        self.files.keep();
        self.transcript.keep();
    }
}

/// The profile Claude Code keeps a harness's conversations in. A harness without its own
/// config dir uses the default profile.
fn profile_of(account: &AccountRecord, home: &Path) -> PathBuf {
    account
        .config_dir
        .as_deref()
        .filter(|dir| !dir.is_empty())
        .map_or_else(|| home.join(".claude"), PathBuf::from)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (a.canonicalize(), b.canonicalize()),
            (Ok(a), Ok(b)) if a == b
        )
}

fn harnesses<'a>(home: &Path, accounts: &'a [AccountRecord]) -> Vec<(&'a AccountRecord, PathBuf)> {
    let claude = accounts
        .iter()
        .filter(|a| a.provider == ProviderKind::Claude);
    claude.map(|a| (a, profile_of(a, home))).collect()
}

/// Harness profiles first, so a copy a harness owns wins a tie with the default one.
fn profiles(home: &Path, harnesses: &[(&AccountRecord, PathBuf)]) -> Vec<PathBuf> {
    let mut profiles: Vec<PathBuf> = Vec::new();
    let owned = harnesses.iter().map(|(_, dir)| dir.clone());
    for dir in owned.chain([home.join(".claude")]) {
        if !profiles.iter().any(|seen| same_dir(seen, &dir)) {
            profiles.push(dir);
        }
    }
    profiles
}

/// Whether Claude Code made conversation `id` as a copy of `original`, or of a copy of it.
pub(crate) fn is_copy(home: &Path, accounts: &[AccountRecord], id: &str, original: &str) -> bool {
    let profiles = profiles(home, &harnesses(home, accounts));
    let from = |id: &String| claude::find_conversation_anywhere(&profiles, id)?.copied_from();
    // A session keeps 32 earlier conversations. More steps than that lead in a circle.
    let mut chain = std::iter::successors(Some(id.to_owned()), from).take(33);
    chain.any(|id| id == original)
}

/// Finds Claude conversation `id` in the profile of every Claude harness in `accounts`
/// and in the default profile `<home>/.claude`, and says where to resume its newest copy.
/// `Ok(None)` when no profile keeps it.
///
/// A newest copy that only the default profile keeps, with no harness using that profile,
/// is copied into the first Claude harness's profile, so the wrapper finds it under a
/// harness. A copy already there is kept as it was when it is at least as new.
pub(crate) fn locate(
    home: &Path,
    accounts: &[AccountRecord],
    id: &str,
    now_secs: u64,
) -> Result<Option<Untracked>, String> {
    let harnesses = harnesses(home, accounts);
    let profiles = profiles(home, &harnesses);
    let Some(found) = claude::find_conversation_anywhere(&profiles, id) else {
        return Ok(None);
    };
    let (source, cwd) = found
        .open_with_cwd()
        .map_err(|e| format!("cannot read conversation {id}: {e}"))?;
    let cwd = cwd.ok_or_else(|| {
        format!(
            "conversation {id} does not record the folder it ran in, so it cannot be \
                 resumed here; run `vapor claude --resume {id}` from its folder"
        )
    })?;
    if !Path::new(&cwd).is_dir() {
        return Err(format!(
            "conversation {id} last ran in {cwd}, which is not a folder on this machine"
        ));
    }
    // The wrapper looks for the conversation under the folder's own project directory.
    let kept_under = found
        .path
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str());
    if kept_under != Some(claude::slug_for_cwd(&cwd).as_str()) {
        return Err(format!(
            "conversation {id} is kept apart from the folder it records ({cwd}), so it \
             cannot be resumed here; run `vapor claude --resume {id}` from its folder"
        ));
    }
    let owner = harnesses
        .iter()
        .find(|(_, dir)| same_dir(dir, &found.profile))
        .map(|(account, _)| account.id.clone());
    let (account, adoption) = match owner {
        Some(account) => (account, None),
        None => {
            let Some((first, target)) = harnesses.iter().find(|(account, _)| {
                account.readiness == vapor_proto::AccountReadiness::Ready
                    && !vapor_core::ranking::account_limit(account, now_secs)
            }) else {
                return Err(format!(
                    "conversation {id} was found, but the pool has no Claude harness available to \
                     resume it on"
                ));
            };
            // Once the transcript appears, a restarted daemon can discover it in this
            // profile. Stage the files it refers to before publishing the transcript.
            let files = claude::stage_conversation_files(&found.profile, target, &cwd, id, id)?;
            let transcript = vapor_os::private_file::stage_transcript(
                source,
                target,
                &["projects", &claude::slug_for_cwd(&cwd)],
                &format!("{id}.jsonl"),
                &format!("{id}.jsonl.before-resume-{now_secs}"),
            )
            .map_err(|err| format!("cannot stage conversation {id}: {err}"))?;
            (first.id.clone(), Some(Adoption { transcript, files }))
        }
    };
    Ok(Some(Untracked {
        account,
        cwd,
        adoption,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, UNIX_EPOCH};
    use vapor_proto::AccountReadiness;

    const ID: &str = "0f8e6c1a-1111-4222-8333-444455556666";

    fn temp_dir(label: &str) -> crate::TempDir {
        crate::TempDir::new(&format!("vapord-untracked-{label}"))
    }

    fn harness(id: &str, provider: ProviderKind, config_dir: Option<&Path>) -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId(id.into()),
            label: id.into(),
            provider,
            host_id: None,
            pinned_host: None,
            config_dir: config_dir.map(|p| p.to_string_lossy().into_owned()),
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    }

    /// Writes a transcript of conversation `ID` that ran in `cwd` under `profile`.
    fn transcript(profile: &Path, cwd: &str, body: &str, secs: u64) -> PathBuf {
        let path = claude::conversation_path(profile, cwd, ID);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, body).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
        path
    }

    fn records(cwd: &str) -> String {
        format!("{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"sessionId\":\"{ID}\"}}\n")
    }

    #[test]
    fn the_harness_with_the_newest_copy_resumes_it_in_its_recorded_folder() {
        let root = temp_dir("newest");
        let (home, a, b) = (root.join("home"), root.join("a"), root.join("b"));
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        let cwd = project.to_str().unwrap();
        transcript(&a, cwd, &records(cwd), 100);
        transcript(&b, cwd, &records(cwd), 200);
        let accounts = [
            harness("codex:x", ProviderKind::Codex, Some(&b)),
            harness("claude:a", ProviderKind::Claude, Some(&a)),
            harness("claude:b", ProviderKind::Claude, Some(&b)),
        ];
        let found = locate(&home, &accounts, ID, 1).unwrap().unwrap();
        assert_eq!(found.account, AccountId("claude:b".into()));
        assert_eq!(found.cwd, cwd);
        assert!(found.adoption.is_none());
        assert!(
            locate(&home, &accounts, "0f8e6c1a-9999-4222-8333-444455556666", 1)
                .unwrap()
                .is_none()
        );
        let _ = fs::remove_dir_all(root);
    }

    /// Claude Code starts a copy with its own records, and each one it copied names the original.
    #[test]
    fn a_copy_leads_back_to_its_original_and_a_cleared_conversation_does_not() {
        let root = temp_dir("copies");
        let (home, a, b) = (root.join("home"), root.join("a"), root.join("b"));
        let id = |n: u8| format!("0f8e6c1a-000{n}-4222-8333-444455556666");
        let write = |profile: &Path, n: u8, from: Option<u8>| {
            let path = claude::conversation_path(profile, "/work", &id(n));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let own = serde_json::json!({"type": "session-owner", "sessionId": id(n)});
            let mut row = serde_json::json!({"type": "user", "sessionId": id(n)});
            if let Some(from) = from {
                row["forkedFrom"] = serde_json::json!({"sessionId": id(from), "messageUuid": "m"});
            }
            fs::write(path, format!("{own}\nnot json\n{row}\n")).unwrap();
        };
        write(&a, 1, None);
        write(&b, 2, Some(1));
        write(&a, 3, Some(2));
        write(&a, 4, None);
        write(&a, 5, Some(6));
        write(&b, 6, Some(5));
        let accounts = [
            harness("claude:a", ProviderKind::Claude, Some(&a)),
            harness("claude:b", ProviderKind::Claude, Some(&b)),
        ];
        let copy = |n, of| is_copy(&home, &accounts, &id(n), &id(of));
        assert!(copy(2, 1), "for another login");
        assert!(copy(3, 1), "a copy of a copy");
        assert!(!copy(1, 2), "the original is no copy");
        assert!(!copy(4, 1), "after /clear");
        assert!(!copy(5, 1), "a circle ends");
        assert!(!copy(9, 1), "a file that is gone");
    }

    #[test]
    fn adoption_refuses_a_link_at_the_destination_project_directory() {
        let root = temp_dir("adopt-link");
        let (home, target, outside) =
            (root.join("home"), root.join("target"), root.join("outside"));
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let cwd = project.to_str().unwrap();
        transcript(&home.join(".claude"), cwd, &records(cwd), 300);
        let destination = claude::conversation_path(&target, cwd, ID);
        let slug = destination.parent().unwrap();
        fs::create_dir_all(slug.parent().unwrap()).unwrap();
        if let Err(error) = vapor_os::update::symlink(&outside, slug) {
            assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
            fs::remove_dir_all(root).unwrap();
            return;
        }
        let accounts = [harness(
            "claude:target",
            ProviderKind::Claude,
            Some(&target),
        )];

        assert!(locate(&home, &accounts, ID, 7).is_err());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_copy_only_the_default_profile_keeps_moves_to_a_harness() {
        let root = temp_dir("default");
        let (home, a) = (root.join("home"), root.join("a"));
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        let cwd = project.to_str().unwrap();
        let original = transcript(&home.join(".claude"), cwd, &records(cwd), 300);
        let source_files = original.parent().unwrap().join(ID).join("subagents");
        fs::create_dir_all(&source_files).unwrap();
        fs::write(source_files.join("agent-a.jsonl"), "agent data").unwrap();
        let older = format!("{}{{\"type\":\"older-copy\"}}\n", records(cwd));
        transcript(&a, cwd, &older, 100);
        let accounts = [harness("claude:a", ProviderKind::Claude, Some(&a))];
        let found = locate(&home, &accounts, ID, 7).unwrap().unwrap();
        assert_eq!(found.account, AccountId("claude:a".into()));
        // The older copy the harness held is kept beside the newer one.
        let placed = claude::conversation_path(&a, cwd, ID);
        assert_eq!(fs::read_to_string(&placed).unwrap(), records(cwd));
        assert!(
            placed
                .with_file_name(format!("{ID}.jsonl.before-resume-7"))
                .is_file()
        );

        let copied = placed
            .parent()
            .unwrap()
            .join(ID)
            .join("subagents/agent-a.jsonl");
        assert_eq!(fs::read_to_string(&copied).unwrap(), "agent data");
        drop(found);
        assert!(
            !copied.exists(),
            "a rejected launch takes back its staged data"
        );
        assert_eq!(fs::read_to_string(&placed).unwrap(), older);

        // A harness that uses the default profile owns it: nothing is copied.
        let default_harness = [harness("claude:home", ProviderKind::Claude, None)];
        let found = locate(&home, &default_harness, ID, 8).unwrap().unwrap();
        assert_eq!(found.account, AccountId("claude:home".into()));

        // With no Claude harness, nowhere to resume it.
        let err = locate(&home, &[], ID, 9)
            .err()
            .expect("locate should refuse this conversation");
        assert!(err.contains("no Claude harness"), "{err}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_conversation_without_a_folder_here_is_refused() {
        let root = temp_dir("folder");
        let (home, a) = (root.join("home"), root.join("a"));
        let accounts = [harness("claude:a", ProviderKind::Claude, Some(&a))];

        let gone = root.join("gone");
        let gone = gone.to_str().unwrap();
        let path = transcript(&a, gone, &records(gone), 100);
        let err = locate(&home, &accounts, ID, 1)
            .err()
            .expect("locate should refuse this conversation");
        assert!(err.contains("not a folder on this machine"), "{err}");

        fs::write(&path, "{\"type\":\"summary\"}\n").unwrap();
        let err = locate(&home, &accounts, ID, 1)
            .err()
            .expect("locate should refuse this conversation");
        assert!(err.contains("does not record the folder"), "{err}");

        // A transcript whose records name a folder other than the one it is kept under.
        let elsewhere = root.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(&path, records(elsewhere.to_str().unwrap())).unwrap();
        let err = locate(&home, &accounts, ID, 1)
            .err()
            .expect("locate should refuse this conversation");
        assert!(err.contains("kept apart"), "{err}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn adoption_skips_meter_exhausted_claude_harnesses() {
        use vapor_proto::{BasisPoints, QuotaWindow, UsageSnapshot};

        let root = temp_dir("meter-exhausted");
        let (home, full_dir, spare_dir) = (
            root.join("home"),
            root.join("claude-full"),
            root.join("claude-spare"),
        );
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        let cwd = project.to_str().unwrap();
        transcript(&home.join(".claude"), cwd, &records(cwd), 300);

        let now = 1_800_000_000;
        let mut full = harness("claude:full", ProviderKind::Claude, Some(&full_dir));
        full.usage = Some(UsageSnapshot {
            observed_at_secs: now,
            five_hour: None,
            weekly: Some(QuotaWindow {
                used: BasisPoints::FULL,
                resets_at_secs: Some(now + 3_600),
                window_secs: 604_800,
            }),
            groups: vec![],
            earned_reset_available: false,
        });
        let spare = harness("claude:spare", ProviderKind::Claude, Some(&spare_dir));

        let found = locate(&home, &[full.clone(), spare], ID, now)
            .unwrap()
            .unwrap();
        assert_eq!(found.account, AccountId("claude:spare".into()));
        drop(found);

        let err = locate(&home, &[full], ID, now)
            .err()
            .expect("exhausted harness alone must not adopt untracked conversation");
        assert!(err.contains("no Claude harness available"), "{err}");
        let _ = fs::remove_dir_all(root);
    }
}
