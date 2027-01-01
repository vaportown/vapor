// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The platform supplies Unicode tables. Blood matches, ranks and selects
//! highlights. Original UTF-8 never crosses in place of a normalized scalar.

use super::{At, Found, How, Text, Word, lower};
use std::ops::Range;

#[derive(Clone, Debug, Default)]
pub(super) struct Prepared(Vec<u64>);

const FIRST: u32 = 1 << 31;
const PAGE: usize = 16;

fn append(out: &mut Vec<u32>, line: &str) {
    out.reserve(line.len());
    if line.is_ascii() {
        let Some((&first, rest)) = line.as_bytes().split_first() else {
            return;
        };
        out.push(u32::from(first.to_ascii_lowercase()) | FIRST);
        out.extend(line.bytes().zip(rest).map(|(last, &ch)| {
            let start = !last.is_ascii_alphanumeric()
                || (last.is_ascii_lowercase() && ch.is_ascii_uppercase());
            u32::from(ch.to_ascii_lowercase()) | if start { FIRST } else { 0 }
        }));
    } else {
        let mut last = '\0';
        for ch in line.chars() {
            let start = !last.is_alphanumeric() || (last.is_lowercase() && ch.is_uppercase());
            out.push(u32::from(lower(ch)) | if start { FIRST } else { 0 });
            last = ch;
        }
    }
}

fn field(out: &mut Vec<u32>, line: &str) -> Option<()> {
    let pos = out.len();
    out.push(0);
    append(out, line);
    out[pos] = u32::try_from(out.len() - pos - 1).ok()?;
    Some(())
}

/// Even an apparently successful call cannot refer to another session's chapter.
fn decode(answer: u64, chapters: usize) -> Option<Option<Found>> {
    if answer == 1 {
        return Some(None);
    }
    let packed = answer.checked_sub(2)?;
    let how = match packed % 4 {
        0 => How::Start,
        1 => How::Middle,
        2 => How::Apart,
        _ => return None,
    };
    let at = match usize::try_from(packed / 4).ok()? {
        0 => At::Title,
        1 if chapters > 0 => At::Chapter(0),
        2 => At::Summary,
        n if n >= 3 && n - 2 < chapters => At::Chapter(n - 2),
        _ => return None,
    };
    Some(Some(Found { at, how }))
}

impl Prepared {
    pub(super) fn new(words: &[Word]) -> Self {
        let mut packed = Vec::new();
        for word in words {
            packed.push((word.letters.len() + word.tail.len()) as u64);
            packed.extend(word.fits);
            packed.extend(
                word.letters
                    .iter()
                    .chain(&word.tail)
                    .map(|&ch| u64::from(ch)),
            );
        }
        Self(packed)
    }

    pub(super) fn search<'a, 't, 's, C>(
        &self,
        mut rows: impl Iterator<Item = (&'t str, C, &'s str)>,
    ) -> Option<Vec<Option<Found>>>
    where
        C: Iterator<Item = (&'a str, &'a str)>,
    {
        let mut results = Vec::with_capacity(rows.size_hint().0);
        let mut lines = Vec::new();
        loop {
            lines.clear();
            let mut counts = [0; PAGE];
            let mut n = 0;
            for (title, mut chapters, summary) in rows.by_ref().take(PAGE) {
                let base = lines.len();
                lines.push(0);
                field(&mut lines, title)?;
                if let Some((head, last)) = chapters.next() {
                    field(&mut lines, head)?;
                    field(&mut lines, last)?;
                    counts[n] += 1;
                }
                field(&mut lines, summary)?;
                for (head, last) in chapters {
                    field(&mut lines, head)?;
                    field(&mut lines, last)?;
                    counts[n] += 1;
                }
                lines[base] = u32::try_from(2 + counts[n] * 2).ok()?;
                n += 1;
            }
            if n == 0 {
                break;
            }
            let mut hits = [0; PAGE];
            let _looked = crate::blood::search(&self.0, &lines, &mut hits[..n])?;
            #[cfg(test)]
            super::tests::LOOKED.with(|counter| counter.set(counter.get() + _looked as usize));
            for i in 0..n {
                results.push(decode(hits[i], counts[i])?);
            }
            if n != PAGE {
                break;
            }
        }
        Some(results)
    }

    pub(super) fn marks(&self, text: &str, kind: Text, how: How) -> Option<Vec<Range<usize>>> {
        let mut line = Vec::new();
        append(&mut line, text);
        let flags = u8::from(kind == Text::Title) | (u8::from(how == How::Apart) << 1);
        let marks = crate::blood::marks(&self.0, &line, flags)?;
        let mut ranges = Vec::new();
        let mut start = None;
        for ((at, _), marked) in text.char_indices().zip(marks) {
            if marked == 1 {
                start.get_or_insert(at);
            } else if let Some(from) = start.take() {
                ranges.push(from..at);
            }
        }
        if let Some(from) = start {
            ranges.push(from..text.len());
        }
        Some(ranges)
    }
}
