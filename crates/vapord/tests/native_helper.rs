// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

#[cfg(unix)]
fn probe(args: &[String]) {
    use std::io::Read;
    use std::path::Path;
    let [policy, port] = args else {
        panic!("invalid test arguments")
    };
    // The fixture parent deliberately leaves one unrelated descriptor open across exec.
    assert_eq!(unsafe { nix::libc::fcntl(42, nix::libc::F_GETFD) }, -1);
    #[cfg(target_os = "linux")]
    {
        // A query with no result buffer has no effect. It must still be rejected for a peer.
        use nix::libc;
        let denied = unsafe {
            libc::syscall(
                libc::SYS_prlimit64,
                libc::getppid(),
                libc::RLIMIT_NOFILE,
                0usize,
                0usize,
            )
        };
        assert_eq!(denied, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EPERM)
        );
    }
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    assert_eq!(input, "fixture");
    assert_eq!(std::fs::read_to_string("asset").unwrap(), "package fixture");
    assert!(std::fs::read_to_string("../private").is_err());
    assert!(std::fs::write("../outside", b"denied").is_err());
    assert!(std::fs::write("asset", b"denied").is_err());
    assert!(std::net::TcpStream::connect(("127.0.0.1", port.parse::<u16>().unwrap())).is_err());
    assert!(
        std::process::Command::new("/usr/bin/true")
            .status()
            .is_err()
    );
    if policy == "private-data" {
        std::fs::write("data/result", b"private state").unwrap();
    } else {
        assert!(!Path::new("data/result").exists());
        assert!(std::fs::write("data/result", b"denied").is_err());
    }
    println!("confinement active");
}

#[cfg(unix)]
fn main() {
    use std::io::Write;
    use std::net::TcpListener;
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|s| s == "--probe") {
        return probe(&args[1..]);
    }
    let root = std::env::temp_dir().join(format!("vapor-native-helper-{}", std::process::id()));
    let package = root.join("package");
    std::fs::create_dir(&root).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(root.clone());
    std::fs::create_dir(&package).unwrap();
    std::fs::create_dir(package.join("data")).unwrap();
    std::fs::write(package.join("asset"), "package fixture").unwrap();
    std::fs::write(root.join("private"), "sibling fixture").unwrap();
    let exe = package.join("probe");
    vapor_test_support::copy_executable(std::env::current_exe().unwrap(), &exe);
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    for policy in ["read-only", "private-data"] {
        let public_file = std::fs::File::open(package.join("asset")).unwrap();
        let fd = public_file.as_raw_fd();
        let mut command = Command::new(env!("CARGO_BIN_EXE_vapor-plugin-host"));
        // SAFETY: dup2 is async-signal-safe, and the owned file remains live through spawn.
        unsafe {
            command.pre_exec(move || {
                if nix::libc::dup2(fd, 42) < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        let mut child = command
            .env_clear()
            .current_dir(&package)
            .args(["--native-helper", policy])
            .arg(&exe)
            .args(["--probe", policy, &port])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"fixture").unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(
            result.status.success(),
            "{}: {}",
            result.status,
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(result.stdout, b"confinement active\n");
    }
    assert_eq!(
        std::fs::read(package.join("data/result")).unwrap(),
        b"private state"
    );
    assert!(!root.join("outside").exists());
    a_folder_the_daemon_protects_cannot_be_the_root(&package);
    #[cfg(target_os = "macos")]
    a_program_that_begins_with_a_dash_cannot_set_a_sandbox_parameter(&root, &package);
}

// The daemon names its folders with --protect before the policy; a package folder that is
// one of them is refused before the program runs, whatever HOME says.
#[cfg(unix)]
fn a_folder_the_daemon_protects_cannot_be_the_root(package: &std::path::Path) {
    let run = |protect: &[&std::path::Path]| {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_vapor-plugin-host"));
        command
            .env_clear()
            .env("HOME", "/nonexistent")
            .current_dir(package);
        command.arg("--native-helper");
        for folder in protect {
            command.arg("--protect").arg(folder);
        }
        command
            .args(["read-only", "/bin/sh", "-c", "echo ran"])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    };
    let refused = run(&[package]);
    assert!(!refused.status.success(), "{}", refused.status);
    assert!(
        refused.stdout.is_empty(),
        "the program ran in a protected folder"
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("holds the home or Vapor state folder"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    // A protected folder elsewhere leaves this package free to run.
    let ran = run(&[std::path::Path::new("/nonexistent/vapor")]);
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    assert_eq!(ran.stdout, b"ran\n");
}

// sandbox-exec must read a program that begins with `-` as the program, not as `-D PACKAGE=`.
#[cfg(target_os = "macos")]
fn a_program_that_begins_with_a_dash_cannot_set_a_sandbox_parameter(
    root: &std::path::Path,
    package: &std::path::Path,
) {
    let outside = root.join("dash-outside");
    std::fs::create_dir(&outside).unwrap();
    // The sandbox matches resolved paths, so the parameter must name the resolved folder.
    let outside = std::fs::canonicalize(outside).unwrap();
    let secret = outside.join("secret");
    std::fs::write(&secret, "outside fixture").unwrap();
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_vapor-plugin-host"))
        .env_clear()
        .current_dir(package)
        .args(["--native-helper", "read-only", "-D"])
        .arg(format!("PACKAGE={}", outside.display()))
        .arg("/bin/cat")
        .arg(&secret)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(!result.status.success(), "{}", result.status);
    assert!(
        !String::from_utf8_lossy(&result.stdout).contains("outside fixture"),
        "the program read a file outside its package"
    );
}

#[cfg(not(unix))]
fn main() {}
