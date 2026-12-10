// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Run outside the warm workspace budget. All input and output is disposable.

use std::fs::{self, File};
use std::io::{self, Read};
use std::time::Instant;
use vapor_files::library::{Admission, Library};
use vapor_files::{DEFAULT_MAX_BYTES, FileKind, Way, manifest, open_for_import};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let dir = fs::canonicalize(temp.path())?;
    let source = dir.join("one.bin");
    io::copy(
        &mut io::repeat(b'Z').take(DEFAULT_MAX_BYTES),
        &mut File::create(&source)?,
    )?;
    let mut db = vapor_store::sqlite_ffi::open_raw_for_tests(":memory:")?;
    manifest::initialize(&db)?;
    let files = Library::open(&dir, &mut db, [17; 32])?;
    let start = Instant::now();
    let (row, hold) = files.ingest(
        &mut db,
        open_for_import(&source, DEFAULT_MAX_BYTES)?,
        Admission {
            kind: FileKind::Other,
            way: Way::Imported,
            mime: "application/octet-stream",
            name: "one.bin",
            actor: "person",
            host: "fixture-host",
            now: 1,
            holder: None,
            signed_in_page: false,
        },
        DEFAULT_MAX_BYTES,
    )?;
    let elapsed = start.elapsed();
    assert!(hold.is_none());
    assert_eq!(row.bytes, DEFAULT_MAX_BYTES);
    assert_eq!(
        row.sha256,
        "518c51314475198433d28747787109f482bd468f0125c3f342e005ea0af74e55"
    );
    assert_eq!(row.blocks.len(), 1024);
    assert_eq!(files.read(&row)?.0.metadata()?.len(), DEFAULT_MAX_BYTES);
    println!(
        "1 GiB ingested and independently verified, {:.1} MiB/s ingest",
        1024.0 / elapsed.as_secs_f64()
    );
    Ok(())
}
