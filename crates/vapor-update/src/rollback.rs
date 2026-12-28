// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A manual rollback must reach the older daemon through config.toml.
//! Keep the undo information separate from update.json, which it rewrites.

use std::fs;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use toml_edit::Document;
use vapor_os::private_file;

use crate::settings::Mode;
use crate::{Context, Layout, Lock, Version, write_atomic};

const NOTIFY: &str = "\"notify\"";
const LINE: &str = "mode = \"notify\"\n";

#[derive(Serialize, Deserialize)]
pub(super) struct Pause {
    from: String,
    to: String,
    // A second rollback may stop before switching current. The first
    // release is still paused, but a later reinstall gets a new folder.
    paused_folder: Option<String>,
    // Only the old mode literal, never the rest of the person's config.
    previous: Option<String>,
    added_table: bool,
}

pub(super) enum Undo {
    Nothing,
    KeepEarlier(Pause),
    RestoreConfig,
}

fn note(state: &Path) -> PathBuf {
    state.join("rollback.json")
}

fn read(path: &Path) -> io::Result<String> {
    match private_file::open_regular(path) {
        Ok(file) => io::read_to_string(file),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}

fn replace(path: &Path, original: &str, text: &str) -> io::Result<()> {
    parse(text)?;
    let _lock = private_file::lock_config(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    if read(path)? != original {
        return Err(io::Error::other("config.toml changed"));
    }
    write_atomic(path, text.as_bytes())
}

fn parse(text: &str) -> io::Result<Document<&str>> {
    Document::parse(text).map_err(|_| io::ErrorKind::InvalidData.into())
}

fn mode_span(doc: &Document<&str>) -> Option<Range<usize>> {
    doc.get("update")?
        .as_table()?
        .get("mode")?
        .as_value()?
        .span()
}

fn toml_mode(doc: &Document<&str>) -> Option<Mode> {
    let Some(item) = doc.get("update") else {
        return Some(Mode::Auto);
    };
    let table = item.as_table_like()?;
    let Some(value) = table.get("mode") else {
        return Some(Mode::Auto);
    };
    let raw = value.as_str()?;
    Some(match raw {
        "notify" => Mode::Notify,
        "off" => Mode::Off,
        // Keep unknown future mode literals editable and restorable, matching 0.7.85.
        _ => Mode::Auto,
    })
}

// Check the result with the same line reader as 0.7.85. It doesn't
// understand every spelling of a table or key that TOML allows.
fn mode(text: &str) -> Mode {
    let mut inside = false;
    for line in text.lines() {
        let line = line.split_once('#').map_or(line, |(l, _)| l).trim();
        if line.starts_with('[') {
            inside = line == "[update]";
        } else if inside
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "mode"
        {
            return match value.trim() {
                r#""notify""# | "'notify'" => Mode::Notify,
                r#""off""# | "'off'" => Mode::Off,
                _ => Mode::Auto,
            };
        }
    }
    Mode::Auto
}

impl Pause {
    fn load(state: &Path) -> io::Result<Option<Self>> {
        let text = read(&note(state))?;
        if text.is_empty() {
            return Ok(None);
        }
        serde_json::from_str(&text)
            .map(Some)
            .map_err(io::Error::other)
    }

    fn save(&self, state: &Path) -> io::Result<()> {
        write_atomic(&note(state), &serde_json::to_vec(self)?)
    }

    fn restore(&self, config: &Path, state: &Path) -> io::Result<()> {
        let path = config.join("config.toml");
        let original = read(&path)?;
        let doc = parse(&original)?;
        let mut text = original.clone();
        if let Some(span) = mode_span(&doc)
            && &text[span.clone()] == NOTIFY
            && toml_mode(&doc) == Some(Mode::Notify)
            && mode(&text) == Mode::Notify
        {
            if let Some(old) = &self.previous {
                text.replace_range(span, old);
            } else {
                let start = text[..span.start].rfind('\n').map_or(0, |i| i + 1);
                if text[start..].starts_with(LINE) {
                    text.replace_range(start..start + LINE.len(), "");
                    if self.added_table && text.ends_with("[update]\n") && text.len() == start {
                        text.truncate(start - "[update]\n".len());
                    }
                } else {
                    // Keep a comment added to the line during the rollback.
                    text.replace_range(span, "\"auto\"");
                }
            }
            replace(&path, &original, &text)?;
        }
        fs::remove_file(note(state))
    }
}

impl Context {
    /// Called under the install lock. A second rollback keeps the original mode.
    pub(super) fn pause_updates(&self, from: &Version, to: &Version) -> io::Result<Undo> {
        let path = self.config_dir.join("config.toml");
        let original = read(&path)?;
        let doc = parse(&original)?;
        let mut text = original.clone();
        let earlier = Pause::load(&self.state_dir)?;
        let mut pause = Pause {
            from: from.to_string(),
            to: to.to_string(),
            paused_folder: None,
            previous: None,
            added_table: false,
        };
        let parsed_mode = toml_mode(&doc).ok_or(io::ErrorKind::InvalidData)?;
        let legacy_mode = mode(&text);
        match (parsed_mode, legacy_mode) {
            (Mode::Off, Mode::Off) => return Ok(Undo::Nothing),
            (Mode::Off, _) => return Err(io::ErrorKind::InvalidData.into()),
            (Mode::Notify, Mode::Notify) => {
                return if let Some(old) = earlier {
                    pause.paused_folder = self.layout.current().map(|release| release.name);
                    pause.previous.clone_from(&old.previous);
                    pause.added_table = old.added_table;
                    pause.save(&self.state_dir)?;
                    Ok(Undo::KeepEarlier(old))
                } else {
                    Ok(Undo::Nothing)
                };
            }
            (Mode::Notify, _) => return Err(io::ErrorKind::InvalidData.into()),
            (Mode::Auto, _) => {}
        }

        if let Some(span) = mode_span(&doc) {
            pause.previous = Some(text[span.clone()].to_owned());
            text.replace_range(span, NOTIFY);
        } else if let Some(header) = doc
            .get("update")
            .and_then(|item| item.as_table())
            .filter(|table| !table.is_implicit() && !table.is_dotted())
            .and_then(|table| table.span())
        {
            // Insert after the header and its comment, before any other table.
            if let Some(end) = text[header.start..].find('\n') {
                text.insert_str(header.start + end + 1, LINE);
            } else {
                text.push('\n');
                text.push_str(LINE);
            }
        } else {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str("[update]\n");
            text.push_str(LINE);
            pause.added_table = true;
        }
        let edited = parse(&text)?;
        if toml_mode(&edited) != Some(Mode::Notify) || mode(&text) != Mode::Notify {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // A crash before switching leaves the newer daemon able to undo the edit.
        pause.save(&self.state_dir)?;
        if let Err(error) = replace(&path, &original, &text) {
            let _ = fs::remove_file(note(&self.state_dir));
            return Err(error);
        }
        Ok(Undo::RestoreConfig)
    }

    pub(super) fn cancel_pause(&self, undo: Undo) -> io::Result<()> {
        match undo {
            Undo::Nothing => Ok(()),
            Undo::KeepEarlier(pause) => pause.save(&self.state_dir),
            Undo::RestoreConfig => {
                if let Some(pause) = Pause::load(&self.state_dir)? {
                    pause.restore(&self.config_dir, &self.state_dir)
                } else {
                    Ok(())
                }
            }
        }
    }
}

pub(super) fn resume(layout: &Layout, config: &Path, state: &Path, running: &Version) {
    if !note(state).exists() {
        return;
    }
    if let Ok(_lock) = Lock::take(&layout.data_dir)
        && let Some(current) = layout.current()
        && &current.version == running
        && let Ok(Some(pause)) = Pause::load(state)
        && pause.paused_folder.as_ref() != Some(&current.name)
        && Version::parse(&pause.to).is_some_and(|to| running > &to)
    {
        let _ = pause.restore(config, state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Updater;
    use crate::fetch::tests::Fake;
    use crate::layout::tests::v;
    use crate::tests::{context, temp};

    fn keep(ctx: &Context, version: &str) {
        let dir = ctx.layout.versions_dir().join(version);
        fs::create_dir_all(&dir).unwrap();
        vapor_test_support::write_executable(dir.join("vapor"), "#!/bin/sh\nexit 0\n", 0o755);
    }

    fn start(ctx: &Context, version: &str) {
        resume(&ctx.layout, &ctx.config_dir, &ctx.state_dir, &v(version));
    }

    fn manual(ctx: &Context) -> Result<bool, crate::UpdateError> {
        let fake = Fake::default();
        Updater {
            ctx,
            fetch: &fake,
            keys: &[],
        }
        .manual_rollback(&[])
        .map(|(_, _, paused)| paused)
    }

    #[test]
    fn two_rollbacks_restore_the_original_mode_on_the_first_upgrade() {
        let root = temp("twice");
        let ctx = context(&root, "0.8.0");
        keep(&ctx, "0.7.85");
        keep(&ctx, "0.7.84");
        let path = ctx.config_dir.join("config.toml");
        fs::create_dir_all(&ctx.config_dir).unwrap();
        let original = "# settings\n[update] # keep\nchannel='beta'\nmode  = 'future' # mine\n[other]\nmode='off'\n";
        fs::write(&path, original).unwrap();
        assert!(manual(&ctx).unwrap());
        assert!(manual(&ctx).unwrap());
        let paused = original.replace("'future'", NOTIFY);
        start(&ctx, "0.7.84");
        start(&ctx, "0.8.0"); // A process left from before the switch.
        assert_eq!(read(&path).unwrap(), paused);
        // A reinstall stages a fresh copy even when the release is still kept.
        keep(&ctx, "0.7.85+again");
        let next = ctx.layout.rollback_target(&v("0.8.0"), &[]).unwrap();
        ctx.layout.activate(&next).unwrap();
        start(&ctx, "0.7.85");
        assert_eq!(read(&path).unwrap(), original);
        assert!(!note(&ctx.state_dir).exists());
    }

    #[test]
    fn interrupting_a_second_rollback_keeps_the_first_release_paused() {
        let root = temp("interrupted-twice");
        let ctx = context(&root, "0.8.2");
        keep(&ctx, "0.8.1");
        keep(&ctx, "0.8.0");
        assert!(manual(&ctx).unwrap());
        let path = ctx.config_dir.join("config.toml");

        // Stop after recording the second target but before switching current.
        ctx.pause_updates(&v("0.8.1"), &v("0.8.0")).unwrap();
        start(&ctx, "0.8.1");
        assert_eq!(mode(&read(&path).unwrap()), Mode::Notify);
        assert!(note(&ctx.state_dir).exists());

        keep(&ctx, "0.8.2");
        ctx.layout
            .activate(&ctx.layout.kept().pop().unwrap())
            .unwrap();
        start(&ctx, "0.8.2");
        assert_eq!(mode(&read(&path).unwrap()), Mode::Auto);
        assert!(!note(&ctx.state_dir).exists());
    }

    #[test]
    fn keeps_personal_modes_and_later_edits() {
        for before in ["off", "notify", "auto"] {
            let root = temp("choice");
            let ctx = context(&root, "0.8.0");
            keep(&ctx, "0.7.85");
            let path = ctx.config_dir.join("config.toml");
            fs::create_dir_all(&ctx.config_dir).unwrap();
            let original = format!("[update]\nmode = \"{before}\"\n");
            fs::write(&path, &original).unwrap();
            assert!(manual(&ctx).unwrap());
            if before != "auto" {
                assert_eq!(read(&path).unwrap(), original);
                assert!(!note(&ctx.state_dir).exists());
            } else {
                fs::write(&path, "[update]\nmode = 'off'\n").unwrap();
                vapor_os::update::replace_with_symlink(
                    Path::new("versions/0.8.0"),
                    &ctx.layout.current_link(),
                )
                .unwrap();
                start(&ctx, "0.8.0");
                assert_eq!(mode(&read(&path).unwrap()), Mode::Off);
                assert!(!note(&ctx.state_dir).exists());
            }
        }
    }

    #[test]
    fn a_bad_config_survives_and_the_release_still_changes() {
        for bytes in [
            b"[other]\nx = [\n".as_slice(),
            b"\xff",
            b"[update]\nmode='off'\nmode='auto'",
        ] {
            let root = temp("bad-config");
            let ctx = context(&root, "0.8.0");
            keep(&ctx, "0.7.85");
            let path = ctx.config_dir.join("config.toml");
            fs::create_dir_all(&ctx.config_dir).unwrap();
            fs::write(&path, bytes).unwrap();
            assert!(!manual(&ctx).unwrap());
            assert_eq!(fs::read(path).unwrap(), bytes);
            assert_eq!(ctx.installed(), v("0.7.85"));
            assert!(!note(&ctx.state_dir).exists());
        }
    }

    #[test]
    fn a_failed_switch_keeps_the_pause_only_if_current_changed() {
        for switched in [false, true] {
            let root = temp("interrupted");
            let ctx = context(&root, "0.8.0");
            keep(&ctx, "0.7.85");
            let obstacle = if switched {
                ctx.layout.bin_dir.join("vapor")
            } else {
                ctx.layout.current_link()
            };
            fs::create_dir_all(obstacle).unwrap();
            assert!(manual(&ctx).is_err());
            assert_eq!(ctx.installed() == v("0.7.85"), switched);
            assert_eq!(note(&ctx.state_dir).exists(), switched);
            assert_eq!(
                mode(&read(&ctx.config_dir.join("config.toml")).unwrap()) == Mode::Notify,
                switched
            );
        }
    }

    #[test]
    fn an_interruption_before_activation_can_be_undone_on_startup() {
        let root = temp("before-activation");
        let ctx = context(&root, "0.8.0");
        keep(&ctx, "0.8.0");
        ctx.layout.activate(&ctx.layout.kept()[0]).unwrap();
        let path = ctx.config_dir.join("config.toml");
        fs::create_dir_all(&ctx.config_dir).unwrap();
        let original = "[update] # preferences\nchannel = 'beta'\n[other]\nmode='off'\n";
        fs::write(&path, original).unwrap();
        ctx.pause_updates(&v("0.8.0"), &v("0.7.85")).unwrap();
        assert_eq!(mode(&read(&path).unwrap()), Mode::Notify);
        start(&ctx, "0.8.0");
        assert_eq!(read(&path).unwrap(), original);
    }

    #[test]
    fn restoring_a_pause_keeps_personal_models_edited_while_paused() {
        let root = temp("pause-with-models");
        let ctx = context(&root, "0.8.0");
        let path = ctx.config_dir.join("config.toml");
        fs::create_dir_all(&ctx.config_dir).unwrap();
        let original = "[defaults]\ncodex = 'astra'\n[update]\nmode = 'auto'\n";
        fs::write(&path, original).unwrap();
        let undo = ctx.pause_updates(&v("0.8.0"), &v("0.7.85")).unwrap();
        let paused = read(&path).unwrap();
        let changed = paused.replace("astra", "sol");
        fs::write(&path, &changed).unwrap();
        assert!(replace(&path, &paused, original).is_err());
        assert_eq!(read(&path).unwrap(), changed);
        ctx.cancel_pause(undo).unwrap();
        assert_eq!(read(&path).unwrap(), original.replace("astra", "sol"));
    }
}
