// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A live manifest of the selected folder. Names are never accepted as input.
//! Retain metadata only. A block is always taken from a newly verified file.

use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};
use unicode_normalization::UnicodeNormalization;
use vapor_files::{
    FileKind,
    preview::{MAX_BYTES, PreviewKind},
};
use vapor_os::import_file::directory::Entry;
use vapor_tui::directory::{Content, Kind, PAGE_SIZE, Page, Row};
use zeroize::Zeroizing;

const MAX_NODES: usize = 512;
const SCAN_BYTES: u64 = 16 << 20;

struct Node {
    entry: Entry,
    row: Row,
    parent: Option<String>,
    children: Option<Vec<String>>,
    limited: bool,
    visible: usize,
}

pub(super) struct Visit {
    pub(super) root: String,
    nodes: BTreeMap<String, Node>,
}

fn safe_name(raw: &str) -> Option<String> {
    let display: String = raw.nfc().collect();
    let name = display.as_str();
    (vapor_files::check_name(name).is_ok()
        && vapor_proto::selection_effects::identity_text(name, 255)
        && name.chars().eq(name.nfkc())
        && name.trim() == name
        && !name.starts_with('.')
        && !name.ends_with('.')
        && name.chars().all(|c| {
            (c.is_alphanumeric()
                && !unicode_normalization::char::is_combining_mark(c)
                && !matches!(c, '\u{115f}' | '\u{1160}'))
                || " -_.()'".contains(c)
        })
        && matches!(
            vapor_files::screening::screen(
                FileKind::Page,
                name,
                name.len() as u64,
                name.as_bytes()
            ),
            Ok(None)
        ))
    .then_some(display)
}

fn unique_names<T>(entries: impl Iterator<Item = (String, T)>) -> Vec<(String, T)> {
    let mut unique = BTreeMap::new();
    for (label, entry) in entries {
        let key = label
            .to_uppercase()
            .to_lowercase()
            .nfc()
            .collect::<String>();
        // Hide both sides of collisions, even when one entry is unsupported.
        unique
            .entry(key)
            .and_modify(|v| *v = None)
            .or_insert(Some((label, entry)));
    }
    unique.into_values().flatten().collect()
}

// Avoid decoding arbitrary embedded profiles, text or animation frames.
// The terminal decoder then checks the actual still image.
fn bounded_png(data: &[u8]) -> Option<()> {
    let word = |b: &[u8]| Some(u32::from_be_bytes(b.get(..4)?.try_into().ok()?));
    let (w, h) = (word(data.get(16..)?)?, word(data.get(20..)?)?);
    if w == 0 || h == 0 || w > 4096 || h > 4096 || w * h > 4_194_304 {
        return None;
    }
    let mut chunks = data.get(33..)?;
    for _ in 0..1024 {
        let size = word(chunks)? as usize;
        let kind = chunks.get(4..8)?;
        chunks = chunks.get(size.checked_add(12)?..)?;
        match kind {
            b"IDAT" => {}
            b"PLTE" | b"tRNS" if size <= 768 => {}
            b"gAMA" | b"pHYs" | b"cHRM" | b"sRGB" if size <= 32 => {}
            b"IEND" if size == 0 && chunks.is_empty() => return Some(()),
            _ => return None,
        }
    }
    None
}

fn load(entry: &Entry) -> Option<Zeroizing<Vec<u8>>> {
    if entry.is_folder() || !(1..=MAX_BYTES).contains(&entry.bytes()) {
        return None;
    }
    let mut bytes = Zeroizing::new(vec![0; entry.bytes() as usize]);
    entry.read(&mut bytes).ok()?;
    Some(bytes)
}

fn describe(entry: &Entry, left: &mut u64, limited: &mut bool) -> Option<Kind> {
    if entry.is_folder() {
        return Some(Kind::Folder);
    }
    let name = entry.name()?;
    let (_, mime) = super::super::file_type(Path::new(name));
    let kind = match mime {
        "text/markdown" | "text/plain" | "application/json" => PreviewKind::Text,
        "image/png" => PreviewKind::Png,
        _ => return None,
    };
    if entry.bytes() > *left || entry.bytes() > MAX_BYTES {
        *limited = true;
        return None;
    }
    *left -= entry.bytes();
    let bytes = load(entry)?;
    if kind.screen(name, &bytes).ok()?.is_some() {
        return None;
    }
    if kind == PreviewKind::Png {
        bounded_png(&bytes)?;
        Content::decode(mime, &bytes)?;
    }
    Some(Kind::File {
        mime: mime.into(),
        bytes: entry.bytes(),
        sha256: format!("{:x}", Sha256::digest(&*bytes)),
    })
}

fn handle() -> Option<String> {
    let mut id = [0; 16];
    SystemRandom::new().fill(&mut id).ok()?;
    Some(format!("{:032x}", u128::from_be_bytes(id)))
}

impl Visit {
    pub(super) fn selected(&self) -> Option<()> {
        let root = &self.nodes.get(&self.root)?.entry;
        if let Some(expected) = std::env::var_os("VAPOR_DIRECTORY_ROOT_ID") {
            return root.matches_root(&expected).then_some(());
        }
        root.check().ok()
    }

    pub(super) fn open(entry: Entry) -> Option<Self> {
        let root = handle()?;
        let folder = Node {
            entry,
            row: Row {
                handle: root.clone(),
                name: "Selected folder".into(),
                kind: Kind::Folder,
            },
            parent: None,
            children: None,
            limited: false,
            visible: 0,
        };
        Some(Self {
            nodes: BTreeMap::from([(root.clone(), folder)]),
            root,
        })
    }

    fn issued(&self, id: &str) -> Option<&Node> {
        let node = self.nodes.get(id)?;
        if let Some(parent) = &node.parent {
            let folder = self.nodes.get(parent)?;
            if !folder
                .children
                .as_ref()?
                .get(..folder.visible)?
                .iter()
                .any(|h| h == id)
            {
                return None;
            }
        }
        Some(node)
    }

    fn scan(&mut self, id: &str) -> Option<()> {
        let (entries, mut limited) = self.issued(id)?.entry.children().ok()?;
        let mut entries = unique_names(
            entries
                .into_iter()
                .filter_map(|entry| Some((safe_name(entry.name()?)?, entry))),
        );
        let mut left = SCAN_BYTES;
        entries.sort_by_key(|(_, e)| !e.is_folder());
        let mut children = Vec::new();
        for (name, entry) in entries {
            if self.nodes.len() >= MAX_NODES {
                limited = true;
                break;
            }
            let Some(kind) = describe(&entry, &mut left, &mut limited) else {
                continue;
            };
            let key = handle()?;
            if self.nodes.contains_key(&key) {
                return None;
            }
            let row = Row {
                name,
                kind,
                handle: key.clone(),
            };
            self.nodes.insert(
                key.clone(),
                Node {
                    entry,
                    row,
                    parent: Some(id.into()),
                    children: None,
                    limited: false,
                    visible: 0,
                },
            );
            children.push(key);
        }
        let folder = self.nodes.get_mut(id)?;
        folder.children = Some(children);
        folder.limited = limited;
        Some(())
    }

    // spec[impl files.preview.directory]
    pub(super) fn list(&mut self, id: &str, after: Option<&str>) -> Option<Page> {
        if self.issued(id)?.children.is_none() {
            self.scan(id)?;
        }
        let node = self.issued(id)?;
        let children = node.children.as_ref()?;
        let start = match after {
            None => 0,
            Some(cursor) => {
                let n = children.iter().position(|h| h == cursor)? + 1;
                if n > node.visible || !n.is_multiple_of(PAGE_SIZE) || n == children.len() {
                    return None;
                }
                n
            }
        };
        let end = (start + PAGE_SIZE).min(children.len());
        let mut entries = Vec::new();
        for key in &children[start..end] {
            let child = self.nodes.get(key)?;
            child.entry.check().ok()?;
            entries.push(child.row.clone());
        }
        node.entry.check().ok()?;
        let page = Page {
            handle: id.into(),
            name: node.row.name.clone(),
            parent: node.parent.clone(),
            entries,
            limited: node.limited,
            next: (end < children.len()).then(|| children[end - 1].clone()),
        };
        let node = self.nodes.get_mut(id)?;
        node.visible = node.visible.max(end);
        Some(page)
    }

    pub(super) fn check(&self, id: &str) -> Option<()> {
        let node = self.issued(id)?;
        if let Some(children) = &node.children {
            for key in children.get(..node.visible)? {
                self.nodes.get(key)?.entry.check().ok()?;
            }
        }
        node.entry.check().ok()
    }

    pub(super) fn read(&self, id: &str) -> Option<(&str, Zeroizing<Vec<u8>>)> {
        let node = self.issued(id)?;
        let Kind::File { mime, sha256, .. } = &node.row.kind else {
            return None;
        };
        let bytes = load(&node.entry)?;
        if format!("{:x}", Sha256::digest(&*bytes)) != *sha256 {
            return None;
        }
        Some((mime, bytes))
    }
}

#[test]
fn collisions_hide_every_alias_even_on_case_insensitive_filesystems() {
    let names = [
        "Résumé.md",
        "RE\u{301}SUME\u{301}.md",
        "résumé.MD",
        "Straße.txt",
        "STRASSE.txt",
        "Ｃover.txt",
        "Cover.txt",
        "A\u{2066}B.txt",
    ];
    let visible = unique_names(names.into_iter().filter_map(|s| Some((safe_name(s)?, s))));
    assert_eq!(visible, vec![("Cover.txt".to_owned(), "Cover.txt")]);
}

#[test]
fn decoding_rejects_huge_rasters_and_untrusted_embedded_png_blocks() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let sample = STANDARD.decode(super::tests::PNG).unwrap();
    assert_eq!(bounded_png(&sample), Some(()));
    for (width, height) in [(0u32, 1u32), (1, 4097), (4097, 1), (2049, 2048)] {
        let mut png = sample.clone();
        png[16..20].copy_from_slice(&width.to_be_bytes());
        png[20..24].copy_from_slice(&height.to_be_bytes());
        assert!(bounded_png(&png).is_none());
    }
    for kind in [b"iCCP", b"tEXt", b"iTXt", b"acTL", b"fcTL", b"eXIf"] {
        let mut png = sample.clone();
        png[37..41].copy_from_slice(kind);
        assert!(bounded_png(&png).is_none());
    }
}
