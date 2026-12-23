// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What Vapor does by itself, and where the person keeps each choice.

use crate::home::{self, No, Reply, sessions, usage};
use crate::state::{DaemonState, save_snapshot_atomic};
use serde_json::{Map, Value};
use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use vapor_proto::home::{HomeReply, Refusal};
use vapor_proto::settings::{Row, Saved, Setting, Settings};
use vapor_providers::judge::{ApprovalMode, ApprovalSettings};

fn disabled_by(setting: Setting, get: impl FnOnce(&str) -> Option<String>) -> Option<String> {
    let name = match setting {
        Setting::ClaimResets => "VAPOR_AUTO_CLAIM_RESET",
        Setting::SwitchLogins => "VAPOR_AUTO_SWITCH_SLOT",
        Setting::RenewSignIns => "VAPOR_AUTO_RENEW_SIGN_IN",
        Setting::ApprovePermissions => "VAPOR_APPROVALS",
        _ => return None,
    };
    let value = get(name)?;
    let on = if setting == Setting::ApprovePermissions {
        value.trim().is_empty() || ApprovalMode::parse(&value) == Some(ApprovalMode::Auto)
    } else {
        crate::auto_claim::enabled(Some(&value))
    };
    (!on).then(|| format!("{name} turns this off in the Vapor service."))
}

fn service_override(setting: Setting) -> Option<String> {
    disabled_by(setting, |name| std::env::var(name).ok())
}

fn text(path: &Path) -> Result<Option<String>, String> {
    // A dangling link is a choice we can't read, not an absent file.
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
        Ok(_) if !path.is_file() => Err("Check that it points to a regular file.".into()),
        Ok(_) => fs::read_to_string(path)
            .map(Some)
            .map_err(|e| e.to_string()),
    }
}

type Approvals = (bool, Map<String, Value>);

fn approvals(path: &Path) -> Result<Approvals, String> {
    let file = text(path)?;
    let (settings, problems) = ApprovalSettings::resolve(file.as_deref().map(Ok), None);
    if !problems.is_empty() {
        return Err("Check the approval mode and the JSON fields.".into());
    }
    let fields =
        serde_json::from_str(file.as_deref().unwrap_or("{}")).map_err(|e| e.to_string())?;
    Ok((settings.mode == ApprovalMode::Auto, fields))
}

/// One read per file for a screen, and only the file in question for a daemon decision.
struct Current<'a> {
    state: &'a DaemonState,
    saved: OnceCell<Result<Saved, String>>,
    approvals: OnceCell<Result<Approvals, String>>,
}

impl<'a> Current<'a> {
    fn new(state: &'a DaemonState) -> Self {
        Self {
            state,
            saved: OnceCell::new(),
            approvals: OnceCell::new(),
        }
    }

    fn saved(&self) -> Result<&Saved, String> {
        self.saved
            .get_or_init(|| {
                let home = self.state.effective_home_dir();
                if cfg!(test) && home == crate::state::default_home_dir() {
                    return Ok(Saved::default());
                }
                text(&home.join(Saved::FILE))
                    .and_then(|file| Saved::read(file.as_deref()))
                    .map_err(|why| format!("Vapor couldn't read ~/{}. {why}", Saved::FILE))
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    fn approvals(&self) -> Result<&Approvals, String> {
        self.approvals
            .get_or_init(|| {
                let home = self.state.effective_home_dir();
                if cfg!(test) && home == crate::state::default_home_dir() {
                    return Ok((true, Map::new()));
                }
                approvals(&ApprovalSettings::path(&home)).map_err(|why| {
                    format!("Vapor couldn't read ~/.config/vapor/approvals.json. {why}")
                })
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    fn value(&self, setting: Setting) -> Result<Option<bool>, String> {
        if let Some(why) = service_override(setting) {
            return Err(why);
        }
        self.stored(setting)
    }

    /// Only summaries have a third state. Suggest yes, but wait for the answer.
    fn stored(&self, setting: Setting) -> Result<Option<bool>, String> {
        match setting {
            Setting::ApprovePermissions => Ok(Some(self.approvals()?.0)),
            Setting::SummarizeSessions => sessions::summary_choice(self.state)
                .map_err(|_| "Vapor couldn't read the summary setting in vapor.db.".into()),
            Setting::OtherClients if !self.state.policy().allow_cross_provider => {
                Err("The Vapor service only allows the same client.".into())
            }
            Setting::OtherClients => Ok(Some(!self.state.usage_notes().same_client())),
            _ => Ok(self.saved()?.is_on(setting)),
        }
    }
}

pub(crate) fn is_on(state: &DaemonState, setting: Setting) -> bool {
    Current::new(state).value(setting) == Ok(Some(true))
}

pub(crate) fn read(state: &DaemonState) -> Settings {
    let current = Current::new(state);
    let confirmed = current.saved().is_ok_and(|saved| saved.confirmed.is_some());
    let rows = Setting::ALL
        .into_iter()
        .map(|setting| {
            let value = current.value(setting);
            Row {
                setting,
                on: value.as_ref().is_ok_and(|on| on.unwrap_or(!confirmed)),
                fixed: value.err(),
            }
        })
        .collect();
    Settings { confirmed, rows }
}

fn failed(why: impl Into<String>) -> No {
    No::new(Refusal::Failed, why)
}

fn save(path: &Path, data: &impl serde::Serialize) -> Result<(), No> {
    let write = || {
        if path.is_symlink() {
            save_snapshot_atomic(&path.canonicalize()?, data)
        } else {
            save_snapshot_atomic(path, data)
        }
    };
    write().map_err(|error| {
        let file = path.file_name().unwrap_or_default().to_string_lossy();
        failed(format!("Vapor couldn't save {file}. {error}"))
    })
}

#[derive(Default)]
struct Changes {
    saved: Option<Saved>,
    summaries: Option<bool>,
    other_clients: Option<bool>,
}

/// The first run includes unchanged rows, including ones the service has turned off.
fn prepare(state: &DaemonState, to: BTreeMap<Setting, bool>, confirm: bool) -> Result<Changes, No> {
    let current = Current::new(state);
    let mut changes = Changes::default();
    let mut fields = None;
    for (setting, on) in to {
        if let Some(why) = service_override(setting) {
            if on {
                return Err(failed(why));
            }
            continue;
        }
        if current.stored(setting).map_err(failed)? == Some(on) {
            continue;
        }
        match setting {
            Setting::OtherClients => changes.other_clients = Some(on),
            Setting::SummarizeSessions => changes.summaries = Some(on),
            Setting::ApprovePermissions => {}
            _ => {
                let before = current.saved().map_err(failed)?;
                changes
                    .saved
                    .get_or_insert_with(|| before.clone())
                    .set(setting, on);
            }
        }
        // Older wrappers still read auto_followup. Leave a separate no alone
        // unless the person changed continuation.
        let (key, value) = match setting {
            Setting::ContinueTurns => ("auto_followup", Value::Bool(on)),
            Setting::ApprovePermissions => {
                let mode = if on {
                    ApprovalMode::Auto
                } else {
                    ApprovalMode::Off
                };
                ("mode", mode.as_str().into())
            }
            _ => continue,
        };
        let before = &current.approvals().map_err(failed)?.1;
        let file = fields.get_or_insert_with(|| before.clone());
        file.insert(key.into(), value);
    }
    if confirm {
        let before = current.saved().map_err(failed)?;
        if before.confirmed.is_none() {
            let file = changes.saved.get_or_insert_with(|| before.clone());
            file.confirmed = Some(DaemonState::now_secs());
        }
    }
    // The pool writer replaces the whole snapshot. Don't let a settings change
    // replace a link or discard a file the daemon can no longer read.
    if changes.other_clients.is_some()
        && let Some(path) = state.state_path()
    {
        if path.is_symlink() {
            return Err(failed(
                "Vapor can't save this choice through a link to pool.json.",
            ));
        }
        if let Err(error) = crate::state::load_snapshot(path)
            && error.kind() != ErrorKind::NotFound
        {
            return Err(failed(
                "Vapor couldn't read pool.json. Check the file and try again.",
            ));
        }
    }
    if let Some(fields) = fields
        && fields != current.approvals().map_err(failed)?.1
    {
        save(
            &ApprovalSettings::path(&state.effective_home_dir()),
            &fields,
        )?;
    }
    Ok(changes)
}

async fn change(state: &DaemonState, to: BTreeMap<Setting, bool>, confirm: bool) -> Reply {
    let _writer = state.usage_notes().settings_writer.lock().await;
    let reader = state.clone();
    let changes = crate::blocking::run(move || prepare(&reader, to, confirm))
        .await
        .map_err(|_| failed("Vapor couldn't read the settings. Try again."))??;
    if let Some(on) = changes.other_clients {
        usage::set_same_client(state, !on).await?;
    }
    if let Some(on) = changes.summaries {
        sessions::set_summaries(state, on).await?;
    }
    // If anything failed, ask again on the next visit.
    if let Some(saved) = changes.saved {
        let path = state.effective_home_dir().join(Saved::FILE);
        crate::blocking::run(move || save(&path, &saved))
            .await
            .map_err(|_| failed("Vapor couldn't save the settings. Try again."))??;
    }
    Ok(HomeReply::Done)
}

pub(crate) async fn set(state: &DaemonState, to: BTreeMap<Setting, bool>, confirm: bool) -> Reply {
    #[cfg(test)]
    assert_ne!(state.effective_home_dir(), crate::state::default_home_dir());
    // A dropped connection must not release the lock while a file is still being written.
    let state = state.clone();
    crate::spawn_background(async move {
        let result = change(&state, to, confirm).await;
        home::touch(&state);
        result
    })
    .await
    .map_err(|_| failed("Vapor couldn't save the settings. Try again."))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use Setting::*;

    fn daemon(home: &Path) -> DaemonState {
        let pool = home.join(".config/vapor/pool.json");
        fs::create_dir_all(pool.parent().unwrap()).unwrap();
        DaemonState::load_or_new(Default::default(), Some(pool), None)
            .unwrap()
            .with_home_dir(home.to_owned())
    }

    #[tokio::test]
    async fn settings_on_but_summaries_wait_for_the_person() {
        let dir = crate::TempDir::new("settings");
        let state = daemon(&dir);
        let first = read(&state);
        assert!(!first.confirmed);
        assert_eq!(first.rows.len(), Setting::ALL.len());
        for (row, setting) in first.rows.iter().zip(Setting::ALL) {
            assert_eq!(row.setting, setting);
            assert!(row.on && row.fixed.is_none());
            assert_eq!(is_on(&state, setting), setting != SummarizeSessions);
        }

        let keep = Setting::FIRST_RUN.map(|setting| (setting, true));
        set(&state, keep.into(), true).await.unwrap();
        let again = daemon(&dir);
        assert!(read(&again).confirmed);
        assert!(is_on(&again, SummarizeSessions));
        assert!(!ApprovalSettings::path(&dir).exists());
        let saved = fs::read_to_string(dir.join(Saved::FILE)).unwrap();
        assert!(Saved::read(Some(&saved)).unwrap().confirmed.is_some());
    }

    #[tokio::test]
    async fn a_broken_file_turns_off_only_its_settings_and_is_never_replaced() {
        let dir = crate::TempDir::new("settings-broken");
        let state = daemon(&dir);
        let path = dir.join(Saved::FILE);
        fs::write(&path, "{").unwrap();
        let settings = read(&state);
        for row in settings.rows {
            if Saved::default().is_on(row.setting).is_some() {
                assert!(!row.on && !is_on(&state, row.setting));
                assert!(row.fixed.unwrap().contains("settings.json"));
            } else {
                assert!(row.on && row.fixed.is_none());
            }
        }
        assert!(
            set(&state, [(ClaimResets, true)].into(), true)
                .await
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "{");

        fs::write(&path, "{}").unwrap();
        let approvals = ApprovalSettings::path(&dir);
        let broken = r#"{"mode":"typo"}"#;
        fs::write(&approvals, broken).unwrap();
        assert!(!is_on(&state, ApprovePermissions));
        assert!(
            read(&state)
                .row(ApprovePermissions)
                .unwrap()
                .fixed
                .as_ref()
                .unwrap()
                .contains("approvals.json")
        );
        let change = [(ClaimResets, false), (ContinueTurns, false)];
        assert!(set(&state, change.into(), true).await.is_err());
        assert_eq!(fs::read_to_string(approvals).unwrap(), broken);
        assert_eq!(fs::read_to_string(&path).unwrap(), "{}");
        assert!(!read(&state).confirmed);
    }

    #[tokio::test]
    async fn keeping_review_writes_nothing_and_changing_continuation_keeps_review() {
        let dir = crate::TempDir::new("settings-review");
        let state = daemon(&dir);
        let path = ApprovalSettings::path(&dir);
        let original = r#"{"mode":"review","timeout_secs":53,"auto_followup":false}"#;
        fs::write(&path, original).unwrap();
        let keep = [(ApprovePermissions, false), (ContinueTurns, true)];
        set(&state, keep.into(), false).await.unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert!(!dir.join(Saved::FILE).exists());
        for on in [false, true] {
            set(&state, [(ContinueTurns, on)].into(), false)
                .await
                .unwrap();
            let file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(file["mode"], "review");
            assert_eq!(file["timeout_secs"], 53);
            assert_eq!(file["auto_followup"], on);
            assert_eq!(is_on(&state, ContinueTurns), on);
        }
    }

    #[tokio::test]
    async fn confirmation_waits_for_the_last_save_and_a_retry_finishes_it() {
        let dir = crate::TempDir::new("settings-retry");
        let state = daemon(&dir);
        let pool = state.state_path().unwrap();
        fs::create_dir(pool).unwrap();
        let change = [(ApprovePermissions, false), (OtherClients, false)];
        assert!(set(&state, change.into(), true).await.is_err());
        assert!(!dir.join(Saved::FILE).exists());
        assert!(!read(&state).confirmed);
        assert!(is_on(&state, OtherClients));
        fs::remove_dir(pool).unwrap();
        set(&state, change.into(), true).await.unwrap();
        let again = daemon(&dir);
        assert!(read(&again).confirmed);
        assert!(!is_on(&again, OtherClients));
        assert!(!is_on(&again, ApprovePermissions));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn concurrent_changes_keep_the_link_and_unknown_fields() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = crate::TempDir::new("settings-link");
        let state = daemon(&dir);
        let path = dir.join(Saved::FILE);
        let target = path.with_file_name("choices");
        fs::write(&target, r#"{"later":{"a":1}}"#).unwrap();
        symlink("choices", &path).unwrap();
        let first = set(&state, [(SwitchLogins, false)].into(), false);
        let second = set(&state, [(RenewSignIns, false)].into(), false);
        tokio::try_join!(first, second).unwrap();
        assert!(path.is_symlink());
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let file: Value = serde_json::from_slice(&fs::read(target).unwrap()).unwrap();
        assert_eq!(file["later"]["a"], 1);
        assert_eq!(file["switch-logins"], false);
        assert_eq!(file["renew-sign-ins"], false);
    }

    #[test]
    fn a_service_variable_that_turns_a_setting_off_is_named() {
        for (setting, name) in [
            (ClaimResets, "VAPOR_AUTO_CLAIM_RESET"),
            (SwitchLogins, "VAPOR_AUTO_SWITCH_SLOT"),
            (RenewSignIns, "VAPOR_AUTO_RENEW_SIGN_IN"),
            (ApprovePermissions, "VAPOR_APPROVALS"),
        ] {
            let why = disabled_by(setting, |_| Some("off".into())).unwrap();
            assert!(why.contains(name));
            assert!(disabled_by(setting, |_| Some("on".into())).is_none());
        }
        assert!(disabled_by(ApprovePermissions, |_| Some("review".into())).is_some());
    }
}
