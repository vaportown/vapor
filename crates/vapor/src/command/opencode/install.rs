// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use ring::digest::{Context, SHA256};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use vapor_os::{
    paths::Platform,
    private_file,
    update::{Cpu, LinuxLibc, linux_libc},
};

pub(super) const VERSION: &str = "2.6.4";

pub(super) fn require_host(platform: Platform) -> Result<(), String> {
    match platform {
        Platform::MacOs | Platform::Linux => Ok(()),
        _ => Err("Vapor runs OpenCode sessions on macOS and Linux. Open a terminal in your project folder on one of those hosts and run vapor opencode.".into()),
    }
}

pub(super) struct Release {
    archive: &'static str,
    sha256: &'static str,
    executable: &'static str,
}

// The release API publishes archive digests. Pin the enclosed file too so a
// different OpenCode version on PATH cannot change the permission semantics.
pub(super) fn release() -> Result<Release, String> {
    select(Platform::current(), Cpu::current(), linux_libc())
}

fn select(platform: Platform, cpu: Cpu, libc: Option<LinuxLibc>) -> Result<Release, String> {
    require_host(platform)?;
    // Match the CPU requirements in OpenCode's installer for this release.
    let (archive, sha256, executable) = match (platform, cpu, libc) {
        (Platform::Linux, Cpu::X64 { sse42: false, .. } | Cpu::X64 { popcnt: false, .. }, _) => {
            return Err("OpenCode on Linux x86-64 requires SSE4.2 and POPCNT.".into());
        }
        (Platform::MacOs, Cpu::X64 { avx: false, .. }, _) => {
            return Err("OpenCode on Intel Macs requires AVX.".into());
        }
        (Platform::MacOs, Cpu::X64 { avx2: false, .. }, _) => (
            "opencode-darwin-x64-baseline.zip",
            "37520894f1dbbff89f9ff72ef06bc4a2506401114f68760828885bb0bcc6ab17",
            "52f1873fef4eab7cd1b5289c6b40a71115a98467ee1f134cf4e898ba21230e58",
        ),
        (Platform::Linux, Cpu::Arm64, Some(LinuxLibc::Gnu)) => (
            "opencode-linux-arm64.tar.gz",
            "14416c34a8b777a9f4f1631eb17b6c4d075c0c7b9a715d45eb7782217437af19",
            "a1cff60557f9e7d24bf25be40f791d8ce7f588a741b18fe30878dca33558ace0",
        ),
        (Platform::Linux, Cpu::Arm64, Some(LinuxLibc::Musl)) => (
            "opencode-linux-arm64-musl.tar.gz",
            "a6a3550d8d43f33e8060be859e170cba998dda924fcc870179f0a161f05f6776",
            "428514c42a8e6cffa7329913e84073ef55136e1c847577d649e556a52eb9ae26",
        ),
        // The Linux x64 baseline and optimized archives have identical
        // SHA-256 digests on 2.6.4 for each loader.
        (Platform::Linux, Cpu::X64 { .. }, Some(LinuxLibc::Musl)) => (
            "opencode-linux-x64-musl.tar.gz",
            "44dce88b7c3c451a78b082c430b2a554fa3abcd55df67f09fb0c3a0f45fda401",
            "709bc8042c3b452b9527bb7b768df50c60b32207755f869daeb398af30a96a03",
        ),
        (Platform::Linux, Cpu::X64 { .. }, Some(LinuxLibc::Gnu)) => (
            "opencode-linux-x64.tar.gz",
            "df2551f1e95cb7f2a2582643303693faf09d0cda16689d5f9f7b1ff380bdd170",
            "8d9d02c4bc679046fe5bf91b9f6a073b35f6a0993da8d37f72b330208cb5be77",
        ),
        (Platform::MacOs, Cpu::X64 { .. }, _) => (
            "opencode-darwin-x64.zip",
            "f96d1a9c8db1c083edcff77414a8ff401449d66f388a817d3492eca99da63a18",
            "a707fa33c2be6073a571768e4f6eb4f7182f8210f0727411666b0deb53b11a01",
        ),
        (Platform::MacOs, Cpu::Arm64, _) => (
            "opencode-darwin-arm64.zip",
            "48cf893a28a3df18c03a541a2174dfe35fd0cdb316ceb841544500bcfaafc197",
            "e0b1bf9d9ff274667f11b3041672dd6ecde25e3ddd6dab2b178c3e7cdfb88593",
        ),
        (Platform::Linux, Cpu::Arm64 | Cpu::X64 { .. }, None) => {
            return Err("OpenCode needs a supported glibc or musl loader.".into());
        }
        _ => return Err("OpenCode setup supports macOS and Linux on arm64 and x86-64.".into()),
    };
    Ok(Release {
        archive,
        sha256,
        executable,
    })
}

fn digest(path: &Path) -> io::Result<String> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut file = File::open(path)?;
    let mut context = Context::new(&SHA256);
    let mut buffer = [0u8; 32768];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        context.update(&buffer[..n]);
    }
    Ok(context
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn helper(name: &str) -> Result<Command, String> {
    let path = ["/usr/bin", "/bin"]
        .into_iter()
        .map(|p| Path::new(p).join(name))
        .find(|p| p.is_file())
        .ok_or_else(|| format!("Install {name} and run vapor opencode install again."))?;
    let mut command = Command::new(path);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null());
    Ok(command)
}

impl Release {
    fn verified(&self, path: &Path) -> bool {
        path.is_file()
            && digest(path).is_ok_and(|h| h == self.executable)
            && fs::metadata(path).is_ok_and(|m| vapor_os::process::is_executable(&m) == Some(true))
    }

    pub(super) fn managed(&self, root: &Path) -> Option<PathBuf> {
        let local = root.join(VERSION).join("opencode");
        self.verified(&local).then_some(local)
    }

    /// Preview a launch without installing or copying a binary.
    pub(super) fn on_path(&self, paths: &std::ffi::OsStr) -> Option<PathBuf> {
        std::env::split_paths(paths)
            .filter(|p| p.is_absolute())
            .filter_map(|p| p.join("opencode").canonicalize().ok())
            .find(|p| self.verified(p))
    }

    pub(super) fn find(
        &self,
        root: &Path,
        paths: &std::ffi::OsStr,
    ) -> Result<Option<PathBuf>, String> {
        let dir = root.join(VERSION);
        private_file::create_dir(&dir, true).map_err(|e| e.to_string())?;
        if let Some(local) = self.managed(root) {
            return Ok(Some(local));
        }
        let local = dir.join("opencode");
        let Some(source) = self.on_path(paths) else {
            return Ok(None);
        };
        // A package manager can replace its executable while a sign-in or
        // model chooser is open. Only execute the verified private copy.
        let stage = tempfile::tempdir_in(&dir).map_err(|e| e.to_string())?;
        let file = stage.path().join("opencode");
        fs::copy(source, &file).map_err(|e| e.to_string())?;
        self.publish(file, &local).map(Some)
    }

    pub(super) fn install(&self, root: &Path) -> Result<PathBuf, String> {
        let dir = root.join(VERSION);
        private_file::create_dir(&dir, true).map_err(|e| e.to_string())?;
        let stage = tempfile::tempdir_in(&dir).map_err(|e| e.to_string())?;
        let archive = stage.path().join(self.archive);
        let url = format!(
            "https://github.com/anomalyco/opencode/releases/download/v{VERSION}/{}",
            self.archive
        );
        eprintln!("Downloading OpenCode {VERSION} from GitHub.");
        let status = helper("curl")?
            .args([
                "-q",
                "--fail",
                "--location",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--max-time",
                "300",
                "--max-filesize",
                "150000000",
                "--output",
            ])
            .arg(&archive)
            .arg(url)
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err("Download failed. Run vapor opencode install to retry.".into());
        }
        self.unpack(stage.path(), &archive, &dir.join("opencode"))
    }

    fn unpack(&self, stage: &Path, archive: &Path, destination: &Path) -> Result<PathBuf, String> {
        if digest(archive).map_err(|e| e.to_string())? != self.sha256 {
            return Err(
                "The OpenCode archive failed SHA-256 verification. Installation stopped.".into(),
            );
        }
        let mut unpack = if self.archive.ends_with(".zip") {
            let mut cmd = helper("unzip")?;
            cmd.arg("-q");
            cmd
        } else {
            let mut cmd = helper("tar")?;
            cmd.arg("-xzf");
            cmd
        };
        let status = unpack
            .current_dir(stage)
            .arg(archive)
            .arg("opencode")
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err("Could not extract the OpenCode executable.".into());
        }
        self.publish(stage.join("opencode"), destination)
    }

    fn publish(&self, file: PathBuf, destination: &Path) -> Result<PathBuf, String> {
        if !self.verified(&file) {
            return Err("Could not verify the OpenCode executable. Installation stopped.".into());
        }
        fs::rename(file, destination).map_err(|e| e.to_string())?;
        Ok(destination.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_opencode_to_the_cpu_and_runtime_before_installing() {
        let intel = |avx, avx2| Cpu::X64 {
            sse42: true,
            popcnt: true,
            avx,
            avx2,
        };
        let mac = |cpu| select(Platform::MacOs, cpu, None);
        assert!(mac(intel(false, false)).is_err());
        assert_eq!(
            mac(intel(true, false)).unwrap().archive,
            "opencode-darwin-x64-baseline.zip"
        );
        assert_eq!(
            mac(intel(true, true)).unwrap().archive,
            "opencode-darwin-x64.zip"
        );
        assert_eq!(
            mac(Cpu::Arm64).unwrap().archive,
            "opencode-darwin-arm64.zip"
        );
        for cpu in [Cpu::Arm64, intel(false, false)] {
            for platform in [Platform::Windows, Platform::Other] {
                assert!(require_host(platform).is_err());
                assert!(select(platform, cpu, None).is_err());
            }
            assert!(select(Platform::Linux, cpu, None).is_err());
            for libc in [LinuxLibc::Musl, LinuxLibc::Gnu] {
                let file = select(Platform::Linux, cpu, Some(libc)).unwrap();
                assert_eq!(file.archive.contains("musl"), libc == LinuxLibc::Musl);
                assert_eq!(file.archive.contains("arm64"), cpu == Cpu::Arm64);
            }
        }
        let old = Cpu::X64 {
            sse42: false,
            popcnt: true,
            avx: false,
            avx2: false,
        };
        assert!(select(Platform::Linux, old, Some(LinuxLibc::Gnu)).is_err());
    }

    #[test]
    fn a_path_upgrade_cannot_replace_the_selected_client() {
        if !matches!(Platform::current(), Platform::MacOs | Platform::Linux) {
            assert!(release().is_err());
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let source = bin.path().join("opencode");
        let release = Release {
            archive: "test.zip",
            sha256: "invalid",
            executable: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        };
        let find = || release.find(home.path(), bin.path().as_os_str()).unwrap();
        fs::write(&source, "different").unwrap();
        fs::set_permissions(&source, private_file::directory_permissions().unwrap()).unwrap();
        assert!(find().is_none());
        fs::write(&source, "abc").unwrap();
        let selected = find().unwrap();
        fs::write(&source, "updated").unwrap();
        assert_eq!(fs::read(&selected).unwrap(), b"abc");
        assert_eq!(find(), Some(selected.clone()));
        fs::write(selected, "changed").unwrap();
        assert!(find().is_none());
    }

    #[test]
    fn corrupt_archive_leaves_the_installation_intact() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("opencode");
        let archive = temp.path().join("test.zip");
        fs::write(&path, "old").unwrap();
        fs::write(&archive, "partial").unwrap();
        let release = Release {
            archive: "test.zip",
            sha256: "invalid",
            executable: "invalid",
        };
        assert!(
            release
                .unpack(temp.path(), &archive, &path)
                .unwrap_err()
                .contains("SHA-256")
        );
        assert_eq!(fs::read_to_string(path).unwrap(), "old");
    }
}
