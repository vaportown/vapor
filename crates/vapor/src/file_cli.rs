// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Commands for files kept by the local daemon.
pub(crate) mod directory;
pub(crate) mod panel;
mod transport;

use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use vapor_os::private_file::{self, Create};

use crate::client::encode_path_segment;
use hyper::Method;
use serde::Deserialize;
use transport::{Client, Upload};
use vapor_files::{FileId, FileKind, manifest::FileMeta};

const HELP: &str = "Keep a copy of a finished file on this host.

  vapor files add report.md

The command prints a file ID. Read the copy with vapor files cat <id>.
Adding a file leaves the original in place. It does not post to Forum.
Use vapor files ls to check which files this session can read.

  vapor files add <file> [--kind <kind>]
  vapor files ls [--kind <kind>] [--held-by <holder>]
  vapor files ls --json [--after <id>]       Read one page of accessible files
  vapor files meta <id>                     Show size, digest, name and type as JSON
  vapor files cat <id>
  vapor files preview --stdin               Check or read one block for a nearby Files preview
  vapor files directory --stdin             Serve a read-only visit to this folder over JSON lines
  vapor tui --directory                     Browse this folder without adding it to Vapor
  vapor files path <id>
  vapor files pin <id>
  vapor files unpin <id>
  vapor files rm <id>                       Move a file to the trash
  vapor files restore <id>
  vapor files trash                         List files in the trash
  vapor files status
  vapor files export --to <folder>          Write a new folder with files and a JSON index";

#[derive(Debug)]
enum Action {
    Help,
    Add(PathBuf, FileKind),
    List {
        kind: Option<FileKind>,
        holder: Option<String>,
        trash: bool,
    },
    Catalog(Option<FileId>),
    Meta(FileId),
    Cat(FileId),
    Preview,
    Directory,
    Path(FileId),
    Change(Method, FileId, &'static str),
    Status,
    Export(PathBuf),
}

fn kind(name: &str) -> Result<FileKind, String> {
    serde_json::from_value(serde_json::Value::String(name.to_owned()))
        .map_err(|_| format!("Unknown file kind '{name}'."))
}

fn kind_name(kind: FileKind) -> String {
    serde_json::to_value(kind)
        .expect("file kind serializes")
        .as_str()
        .expect("string enum")
        .into()
}

fn file_type(path: &Path) -> (FileKind, &'static str) {
    match path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => (FileKind::Image, "image/png"),
        "jpg" | "jpeg" => (FileKind::Image, "image/jpeg"),
        "webp" => (FileKind::Image, "image/webp"),
        "gif" => (FileKind::Image, "image/gif"),
        "avif" => (FileKind::Image, "image/avif"),
        "heic" => (FileKind::Image, "image/heic"),
        "pdf" => (FileKind::Pdf, "application/pdf"),
        "md" | "markdown" => (FileKind::Markdown, "text/markdown"),
        "htm" | "html" => (FileKind::Page, "text/html"),
        "vmusic" => (FileKind::Other, "application/vnd.vapor.music+json"),
        "wav" => (FileKind::Audio, "audio/wav"),
        "mp3" => (FileKind::Audio, "audio/mpeg"),
        "m4a" => (FileKind::Audio, "audio/mp4"),
        "caf" => (FileKind::Audio, "audio/x-caf"),
        "flac" => (FileKind::Audio, "audio/flac"),
        "ogg" => (FileKind::Audio, "audio/ogg"),
        "txt" => (FileKind::Other, "text/plain"),
        "json" => (FileKind::Other, "application/json"),
        _ => (FileKind::Other, "application/octet-stream"),
    }
}
fn parse(args: &[String]) -> Result<Action, String> {
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    let wrong = "Run 'vapor files --help' for file commands.".to_owned();
    match words.as_slice() {
        [] | ["--help" | "-h" | "help"] => Ok(Action::Help),
        ["status"] => Ok(Action::Status),
        ["preview", "--stdin"] => Ok(Action::Preview),
        ["directory", "--stdin"] => Ok(Action::Directory),
        ["export", "--to", dir] => Ok(Action::Export(dir.into())),
        ["add", file] => Ok(Action::Add(file.into(), file_type(Path::new(file)).0)),
        ["add", file, "--kind", k] => Ok(Action::Add(file.into(), kind(k)?)),
        ["trash"] => Ok(Action::List {
            kind: None,
            holder: None,
            trash: true,
        }),
        ["ls", "--json"] => Ok(Action::Catalog(None)),
        ["ls", "--json", "--after", raw] => FileId::try_from((*raw).to_owned())
            .map(|id| Action::Catalog(Some(id)))
            .map_err(|e| e.to_string()),
        ["ls", filters @ ..] => {
            let (mut k, mut holder) = (None, None);
            for pair in filters.chunks(2) {
                match pair {
                    ["--kind", value] if k.is_none() => k = Some(kind(value)?),
                    ["--held-by", value] if holder.is_none() => holder = Some((*value).to_owned()),
                    _ => return Err(wrong),
                }
            }
            Ok(Action::List {
                kind: k,
                holder,
                trash: false,
            })
        }
        [
            verb @ ("meta" | "cat" | "path" | "pin" | "unpin" | "rm" | "restore"),
            raw,
        ] => {
            let id = FileId::try_from((*raw).to_owned()).map_err(|e| e.to_string())?;
            Ok(match *verb {
                "meta" => Action::Meta(id),
                "cat" => Action::Cat(id),
                "path" => Action::Path(id),
                "pin" => Action::Change(Method::POST, id, "/pin"),
                "unpin" => Action::Change(Method::POST, id, "/unpin"),
                "restore" => Action::Change(Method::POST, id, "/restore"),
                _ => Action::Change(Method::DELETE, id, ""),
            })
        }
        _ => Err(wrong),
    }
}

// The reader needs no paths, storage locations or actor identities.
fn details(meta: &FileMeta) -> serde_json::Value {
    serde_json::json!({
        "id": meta.id, "bytes": meta.bytes, "sha256": meta.sha256,
        "mime": meta.mime, "name": meta.name,
    })
}

async fn metadata(client: &Client, id: &FileId) -> Result<FileMeta, String> {
    let meta: FileMeta = client
        .json(Method::GET, &format!("/v2/files/{id}/meta"), None)
        .await?;
    if &meta.id != id || meta.trash.is_some() || vapor_files::check_name(&meta.name).is_err() {
        return Err("Invalid file metadata in the response.".into());
    }
    Ok(meta)
}

#[derive(Deserialize)]
struct Page {
    files: Vec<FileMeta>,
    revision: Option<u64>,
    next_cursor: Option<FileId>,
}

async fn page(client: &Client, filters: &str, cursor: Option<&FileId>) -> Result<Page, String> {
    let mut path = format!("/v2/files?limit=16{filters}");
    if let Some(id) = cursor {
        path.push_str(&format!("&after={id}"));
    }
    let result: Page = client.json(Method::GET, &path, None).await?;
    if result.files.len() > 16
        || result.next_cursor.as_ref().is_some_and(|n| {
            result.files.last().is_none_or(|r| r.id != *n)
                || cursor.is_some_and(|p| p.as_str() >= n.as_str())
        })
    {
        return Err("Invalid file list cursor.".into());
    }
    let mut last = cursor;
    for row in &result.files {
        vapor_files::check_name(&row.name).map_err(|e| e.to_string())?;
        if last.is_some_and(|p| p.as_str() >= row.id.as_str()) {
            return Err("Invalid file list order.".into());
        }
        last = Some(&row.id);
    }
    Ok(result)
}

async fn export(client: &Client, dest: &Path) -> Result<PathBuf, String> {
    // Create only our private subdirectory inside the requested folder. On any error the
    // partial export is removed. Existing exports and the person's files are untouched.
    private_file::create_dir(dest, true).map_err(|e| e.to_string())?;
    let dir = tempfile::Builder::new()
        .prefix("vapor-files-")
        .permissions(private_file::directory_permissions().map_err(|e| e.to_string())?)
        .tempdir_in(dest)
        .map_err(|e| e.to_string())?;
    let index = private_file::open(&dir.path().join("index.json"), Create::New)
        .map_err(|e| e.to_string())?;
    let mut index = io::BufWriter::new(index);
    index
        .write_all(b"{\"files\":[")
        .map_err(|e| e.to_string())?;
    let mut previous = false;
    let mut cursor = None;
    let mut revision = None;
    loop {
        let filter = match revision {
            Some(n) => format!("&all=true&revision={n}"),
            None => "&all=true".into(),
        };
        let batch = page(client, &filter, cursor.as_ref()).await?;
        let current = batch
            .revision
            .ok_or("The local daemon cannot provide a consistent export.")?;
        if revision.is_some_and(|prior| prior != current) {
            return Err("The file list changed during export.".into());
        }
        revision = Some(current);
        for row in batch.files {
            vapor_files::check_name(&row.name).map_err(|e| e.to_string())?;
            let sub = dir.path().join(row.id.as_str());
            private_file::create_dir(&sub, false).map_err(|e| e.to_string())?;
            let mut file =
                private_file::open(&sub.join(&row.name), Create::New).map_err(|e| e.to_string())?;
            let (size, hash) = client.copy(&row.id, &mut file).await?;
            if size != row.bytes || hash != row.sha256 {
                return Err(format!("File {} changed during export.", row.id));
            }
            file.sync_all().map_err(|e| e.to_string())?;
            if previous {
                index.write_all(b",").map_err(|e| e.to_string())?;
            }
            previous = true;
            let entry = serde_json::json!({"path":format!("{}/{}",row.id,row.name),"file":row});
            serde_json::to_writer(&mut index, &entry).map_err(|e| e.to_string())?;
        }
        cursor = batch.next_cursor;
        if cursor.is_none() {
            let check: Page = client
                .json(
                    Method::GET,
                    &format!("/v2/files?all=true&limit=1&revision={current}"),
                    None,
                )
                .await?;
            if check.revision != Some(current) {
                return Err("The file list changed during export.".into());
            }
            break;
        }
    }
    index
        .write_all(b"]}\n")
        .and_then(|_| index.flush())
        .and_then(|_| index.get_ref().sync_all())
        .map_err(|e| e.to_string())?;
    Ok(dir.keep())
}

fn valid_object_path(path: &Path, digest: &str) -> bool {
    if !path.is_absolute()
        || !path
            .to_str()
            .is_some_and(|s| !s.chars().any(char::is_control))
        || path.components().any(|c| c == Component::ParentDir)
        || digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return false;
    }
    path.file_stem().is_some_and(|s| s == digest)
        && path
            .parent()
            .is_some_and(|p| p.ends_with(Path::new("files/objects").join(&digest[..2])))
}

pub(crate) async fn run(args: &[String]) -> Result<i32, String> {
    let action = parse(args)?;
    if matches!(action, Action::Help) {
        println!("{HELP}");
        return Ok(0);
    }
    if matches!(action, Action::Directory) {
        return directory::serve().await;
    }
    if matches!(action, Action::Preview) {
        use std::io::Read;
        crate::client::local_history_home("Nearby Files previews")?;
        let mut input = Vec::new();
        io::stdin()
            .take(4097)
            .read_to_end(&mut input)
            .map_err(|_| "Cannot read preview selection")?;
        if input.is_empty() || input.len() > 4096 {
            return Err("Invalid preview selection".into());
        }
        let bytes = crate::sessions_view::person_view_bytes("/v2/files/preview", &input)
            .await
            .map_err(|_| "Cannot verify this session and file for preview")?;
        if bytes.len() > vapor_files::preview::BLOCK_BYTES {
            return Err("Invalid preview block".into());
        }
        io::stdout()
            .lock()
            .write_all(&bytes)
            .map_err(|_| "Cannot write preview block")?;
        return Ok(0);
    }
    let client = Client::from_env().await?;
    match action {
        Action::Help | Action::Preview | Action::Directory => unreachable!(),
        Action::Add(path, kind) => {
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or("Expected a UTF-8 file name.")?;
            vapor_files::check_name(name).map_err(|e| e.to_string())?;
            let file = Upload::prepare(&path).await?;
            let url = format!(
                "/v2/files?way=imported&name={}&kind={}&mime={}",
                encode_path_segment(name),
                kind_name(kind),
                encode_path_segment(file_type(&path).1)
            );
            let result: FileMeta = client.json(Method::POST, &url, Some(file)).await?;
            println!("{}", result.id);
        }
        Action::List {
            kind,
            holder,
            trash,
        } => {
            let mut filters = String::new();
            if trash {
                filters.push_str("&trash=true");
            }
            if let Some(k) = kind {
                filters.push_str(&format!("&kind={}", kind_name(k)));
            }
            if let Some(h) = holder {
                filters.push_str(&format!("&held_by={}", encode_path_segment(&h)));
            }
            let mut cursor = None;
            loop {
                let batch = page(&client, &filters, cursor.as_ref()).await?;
                for row in batch.files {
                    println!(
                        "{}\t{}\t{}\t{}",
                        row.id,
                        kind_name(row.kind),
                        row.bytes,
                        row.name
                    );
                }
                cursor = batch.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
        }
        Action::Catalog(after) => {
            let batch = page(&client, "", after.as_ref()).await?;
            if batch.files.iter().any(|entry| entry.trash.is_some()) {
                return Err("Invalid file list in the response.".into());
            }
            let files = batch.files.iter().map(details).collect::<Vec<_>>();
            println!(
                "{}",
                serde_json::json!({"files":files,"next_cursor":batch.next_cursor})
            );
        }
        Action::Meta(id) => {
            println!("{}", details(&metadata(&client, &id).await?));
        }
        Action::Cat(id) => {
            client.copy(&id, &mut io::stdout().lock()).await?;
        }
        Action::Path(id) => {
            #[derive(Deserialize)]
            struct LocalPath {
                id: FileId,
                sha256: String,
                path: PathBuf,
            }
            let meta: LocalPath = client
                .json(Method::GET, &format!("/v2/files/{id}/meta?path=true"), None)
                .await?;
            if meta.id != id || !valid_object_path(&meta.path, &meta.sha256) {
                return Err("Invalid local file path in the response.".into());
            }
            println!("{}", meta.path.display());
        }
        Action::Change(method, id, suffix) => {
            let _: serde_json::Value = client
                .json(method, &format!("/v2/files/{id}{suffix}"), None)
                .await?;
            println!("{id}");
        }
        Action::Status => {
            let status: serde_json::Value =
                client.json(Method::GET, "/v2/files/status", None).await?;
            println!(
                "{}",
                serde_json::to_string_pretty(&status).map_err(|e| e.to_string())?
            );
        }
        Action::Export(path) => println!("{}", export(&client, &path).await?.display()),
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn command(line: &str) -> Result<Action, String> {
        parse(
            &line
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn preview_uses_only_bounded_standard_input() {
        assert!(matches!(command("preview --stdin"), Ok(Action::Preview)));
        assert!(matches!(
            command("directory --stdin"),
            Ok(Action::Directory)
        ));
        for bad in ["directory", "directory ..", "directory --stdin ./drafts"] {
            assert!(command(bad).is_err());
        }
        for invalid in [
            "preview",
            "preview /path",
            "preview --stdin /path",
            "preview --url",
        ] {
            assert!(command(invalid).is_err());
        }
    }

    #[test]
    fn local_paths_identify_the_expected_immutable_object() {
        let digest = "ab".repeat(32);
        let path = Path::new("/store/files/objects/ab").join(format!("{digest}.md"));
        assert!(valid_object_path(&path, &digest));
        for invalid in [
            PathBuf::from("file"),
            PathBuf::from("/store/unrelated"),
            path.join(".."),
            Path::new("/other").join(format!("{digest}.md")),
        ] {
            assert!(!valid_object_path(&invalid, &digest));
        }
        assert!(!valid_object_path(&path, &"cd".repeat(32)));
    }

    #[test]
    fn import_and_list_options_are_checked_before_contacting_the_daemon() {
        assert!(matches!(
            command("add note.MD"),
            Ok(Action::Add(_, FileKind::Markdown))
        ));
        assert!(matches!(
            command("add notes --kind transcript"),
            Ok(Action::Add(_, FileKind::Transcript))
        ));
        assert!(
            matches!(command("ls --held-by x --kind pdf"),Ok(Action::List{kind:Some(FileKind::Pdf),holder:Some(h),trash:false}) if h=="x")
        );
        assert!(matches!(
            command("meta f_00000000000000000000000000"),
            Ok(Action::Meta(_))
        ));
        assert!(matches!(command("ls --json"), Ok(Action::Catalog(None))));
        assert!(matches!(
            command("ls --json --after f_00000000000000000000000000"),
            Ok(Action::Catalog(Some(_)))
        ));
        for invalid in [
            "ls --json --after",
            "ls --json --after ../bad",
            "ls --after f_00000000000000000000000000",
            "add x --kind folder",
            "ls --kind",
            "ls --kind pdf --kind image",
            "meta ../bad",
            "cat ../bad",
            "rm f_bad",
            "export .",
            "purge",
        ] {
            assert!(command(invalid).is_err(), "{invalid}");
        }
    }
}
