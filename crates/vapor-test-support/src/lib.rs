//! Helpers shared by the workspace's tests. Nothing here is built into a shipped binary.

#![cfg(unix)]

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Writes an executable script with permission bits `mode` for a test to run directly.
///
/// A child process writes it, never the test's own process. Another test thread that
/// forks while this process holds the file open for writing carries the writer into its
/// child until that child execs, and running the script meanwhile fails with "Text file
/// busy" (`ETXTBSY` on Linux). Writing to another name and renaming it does not help:
/// the busy count belongs to the file, which keeps it through a rename.
///
/// # Panics
///
/// If the script cannot be written.
pub fn write_executable(path: impl AsRef<Path>, body: impl AsRef<[u8]>, mode: u32) {
    let path = path.as_ref();
    let mut writer = Command::new("/bin/sh")
        .args(["-c", r#"cat > "$1" && chmod "$2" "$1""#, "sh"])
        .arg(path)
        .arg(format!("{mode:o}"))
        .stdin(Stdio::piped())
        .spawn()
        .expect("start the script writer");
    writer
        .stdin
        .take()
        .expect("writer stdin")
        .write_all(body.as_ref())
        .expect("write script");
    assert!(
        writer.wait().expect("script writer").success(),
        "write {}",
        path.display()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_written_script_runs_with_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("vapor-test-support-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("say");
        write_executable(&script, "#!/bin/sh\necho \"it's $1\"\n", 0o700);
        let mode = std::fs::metadata(&script).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let out = Command::new(&script).arg("ok").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "it's ok\n");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
