//! Enter a platform-enforced sandbox in the isolated child before executing native plugin code.
use vapor_os::private_file;
use vapor_os::sandbox::{Confinement, Profile, exec_confined};

pub(super) fn run(args: &[String]) -> Result<(), String> {
    let [policy, program, argv @ ..] = args else {
        return Err("missing native helper policy or executable".into());
    };
    if !matches!(policy.as_str(), "read-only" | "private-data") {
        return Err("unknown native helper policy".into());
    }
    let root = std::env::current_dir()
        .and_then(std::fs::canonicalize)
        .map_err(|e| e.to_string())?;
    if root.parent().is_none() {
        return Err("sandbox needs a package directory".into());
    }
    let data = if policy == "private-data" {
        let dir = root.join("data");
        match private_file::create_dir(&dir, false) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.to_string()),
        }
        if !std::fs::symlink_metadata(&dir)
            .map_err(|e| e.to_string())?
            .file_type()
            .is_dir()
        {
            return Err("data must be a real package directory".into());
        }
        Some(dir)
    } else {
        None
    };
    // Plugins and trigger commands never reach the network.
    let confinement = Confinement {
        profile: Profile::NoNetwork,
        root: &root,
        writable: data.as_deref(),
    };
    match exec_confined(&confinement, program, argv)? {}
}
