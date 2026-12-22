// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The bounded PATH search behind `vapor doctor codex`.
use std::ffi::OsStr;
use std::time::Duration;

const MAX_DIRECTORIES: usize = 64;

pub(crate) fn search_directories(path: Option<&OsStr>) -> Option<(Vec<std::path::PathBuf>, bool)> {
    let path = path.filter(|p| !p.is_empty() && p.len() <= 32768)?;
    let mut directories = std::env::split_paths(path);
    let searched: Vec<_> = directories.by_ref().take(MAX_DIRECTORIES).collect();
    Some((searched, directories.next().is_none()))
}

pub(crate) fn bounded_scan<T: Send + 'static>(scan: fn(Option<&OsStr>) -> T) -> Option<T> {
    // A mounted directory can stall in metadata(). This worker belongs to the one-shot CLI.
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let worker = std::thread::Builder::new()
        .name("vapor-command-files".into())
        .spawn(move || {
            let _ = tx.send(scan(std::env::var_os("PATH").as_deref()));
        });
    worker
        .ok()
        .and_then(|_| rx.recv_timeout(Duration::from_millis(250)).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_search_path_is_reported_as_incomplete() {
        assert!(search_directories(None).is_none());
        let long =
            std::env::join_paths(std::iter::repeat_n("/nowhere", MAX_DIRECTORIES + 1)).unwrap();
        let (searched, complete) = search_directories(Some(&long)).unwrap();
        assert_eq!((searched.len(), complete), (MAX_DIRECTORIES, false));
    }
}
