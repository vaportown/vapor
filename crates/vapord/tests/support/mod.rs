// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::sync::{Arc, Mutex, Weak};

#[must_use]
#[allow(dead_code)]
pub struct TempDir(std::path::PathBuf);

#[allow(dead_code)]
impl TempDir {
    pub fn new(prefix: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl std::ops::Deref for TempDir {
    type Target = std::path::Path;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<std::path::Path> for TempDir {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

impl AsRef<std::ffi::OsStr> for TempDir {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.0.as_os_str()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// Run under the same sibling-helper layout as a released daemon. Cargo can place an
// integration executable in deps/ or build/<crate>/<hash>/out, depending on the toolchain.
#[allow(dead_code)]
pub fn rerun_in_installed_layout(test: &str) -> bool {
    rerun_tests_in_installed_layout(&[test])
}

/// Whether this test binary runs in the installed layout, as `vapord` beside its
/// helper.
#[allow(dead_code)]
pub fn in_installed_layout() -> bool {
    let exe = std::env::current_exe().unwrap();
    exe.file_name().and_then(|name| name.to_str()) == Some("vapord")
}

/// Runs `tests` in one copy of this binary in the installed layout, so tests that
/// need it share one process. Returns `false` inside that copy.
#[allow(dead_code)]
pub fn rerun_tests_in_installed_layout(tests: &[&str]) -> bool {
    if in_installed_layout() {
        return false;
    }
    if let Err(failed) = installed_copy(tests) {
        panic!("{failed}");
    }
    true
}

/// Only active users keep the directory alive. The last one removes it.
pub(super) fn shared_layout(
    slot: &Mutex<Weak<TempDir>>,
    create: impl FnOnce() -> TempDir,
) -> Arc<TempDir> {
    let mut slot = slot.lock().unwrap();
    if let Some(dir) = slot.upgrade() {
        return dir;
    }
    let dir = Arc::new(create());
    *slot = Arc::downgrade(&dir);
    dir
}

fn installed_layout() -> TempDir {
    let exe = std::env::current_exe().unwrap();
    let dir = TempDir::new("vapor-installed-test");
    let installed = dir.join("vapord");
    let helper = std::path::Path::new(env!("CARGO_BIN_EXE_vapor-plugin-host"));
    for (source, target) in [
        (exe.as_path(), installed.clone()),
        (helper, dir.join("vapor-plugin-host")),
    ] {
        if std::fs::hard_link(source, &target).is_err() {
            vapor_test_support::copy_executable(source, target);
        }
    }
    dir
}

/// Runs `tests` in one copy of this binary in the installed layout and fails
/// unless each of them ran there and passed. The error holds the copy's output.
#[allow(dead_code)]
pub fn installed_copy(tests: &[&str]) -> Result<(), String> {
    // Keep each invocation in its own process. Share the two executables while
    // tests overlap so separate build and temp filesystems cost one pair of copies.
    static LAYOUT: Mutex<Weak<TempDir>> = Mutex::new(Weak::new());
    let dir = shared_layout(&LAYOUT, installed_layout);
    // Include the ignored tests named by the long run.
    let output = std::process::Command::new(dir.join("vapord"))
        .args(["--exact", "--include-ignored"])
        .args(tests)
        .output()
        .unwrap();
    drop(dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let missing: Vec<&&str> = tests
        .iter()
        .filter(|test| !stdout.contains(&format!("test {test} ... ok")))
        .collect();
    if output.status.success() && missing.is_empty() {
        return Ok(());
    }
    Err(format!(
        "the installed copy did not run and pass {missing:?}\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    ))
}
