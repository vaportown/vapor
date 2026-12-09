//! Provider adapters for Claude Code, Codex, and Antigravity (`agy`).

pub mod antigravity;
pub mod claude;
pub mod claude_auth;
pub mod claude_reset;
pub mod claude_usage;
pub mod codex;
pub mod codex_rpc;
pub mod conversation;
pub mod host_identity;
pub mod import;
pub mod interrupted;
pub mod judge;
pub mod managed_codex;
pub mod mission_receipts;
pub mod mission_routing;
pub mod native_codex_display;
mod native_output;
pub mod onboarding;
pub mod stage;
pub mod trail;

#[cfg(all(test, unix))]
pub(crate) mod test_scripts {
    use std::io::Write;
    use std::path::Path;
    use std::process::{Command, Stdio};

    /// Writes an executable script for a test to run directly. A child process writes
    /// it, never this one: another test thread that forks while this process holds the
    /// file open for writing carries the writer into its child until that child execs,
    /// and running the script meanwhile fails with "Text file busy" (ETXTBSY on Linux).
    pub(crate) fn write_executable(path: &Path, body: &str) {
        let mut writer = Command::new("/bin/sh")
            .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
            .arg(path)
            .stdin(Stdio::piped())
            .spawn()
            .expect("start the script writer");
        writer
            .stdin
            .take()
            .expect("writer stdin")
            .write_all(body.as_bytes())
            .expect("write script");
        assert!(
            writer.wait().expect("script writer").success(),
            "write {}",
            path.display()
        );
    }
}

pub use antigravity::AntigravityAdapter;
pub use claude::ClaudeAdapter;
pub use codex::CodexAdapter;
pub use import::discover_local_accounts;

use vapor_core::ProviderAdapter;
use vapor_proto::ProviderKind;

/// Construct the default adapter for a given provider kind.
pub fn adapter_for(kind: ProviderKind) -> Box<dyn ProviderAdapter> {
    match kind {
        ProviderKind::Claude => Box::new(ClaudeAdapter::new()),
        ProviderKind::Codex => Box::new(CodexAdapter::new()),
        ProviderKind::Antigravity => Box::new(AntigravityAdapter::new()),
    }
}
