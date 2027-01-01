// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.search] Reuse Unicode preparation only for identical ordered
//! fields. A feed can edit, reorder, hide, or remove a row between keys.

use super::{Found, Query, SearchCache, batch};

// Limit retained buffer payload per open filter. A larger search uses the
// streaming matcher, which needs space only for the page it is processing.
const LIMIT: usize = 4 * 1024 * 1024;

pub(super) struct Rows {
    source: Box<[u8]>,
    pub(super) lines: Box<[u32]>,
    // End of each encoded row and number of chapters for result validation.
    ends: Box<[(usize, usize)]>,
}

/// The two separators are impossible UTF-8 bytes. Distinct fields must not
/// alias even if their concatenations coincide or contain NULs. Every field
/// and every row has one length word in the encoded input. One scalar takes
/// at least one UTF-8 byte, so five bytes per key byte bounds both buffers.
fn source<'a, C>(rows: impl Iterator<Item = (&'a str, C, &'a str)>) -> Option<Vec<u8>>
where
    C: Iterator<Item = (&'a str, &'a str)>,
{
    let mut key = Vec::new();
    let mut left = LIMIT;
    for (title, chapters, summary) in rows {
        left = left.checked_sub(size_of::<(usize, usize)>() + 5)?;
        let mut append = |text: &str| -> Option<()> {
            left = left.checked_sub(text.len().checked_add(1)?.checked_mul(5)?)?;
            key.extend_from_slice(text.as_bytes());
            key.push(0xff);
            Some(())
        };
        append(title)?;
        append(summary)?;
        for (head, last) in chapters {
            append(head)?;
            append(last)?;
        }
        key.push(0xfe);
    }
    Some(key)
}

impl SearchCache {
    pub(super) fn search<'a, C>(
        &mut self,
        query: &Query,
        rows: impl Iterator<Item = (&'a str, C, &'a str)> + Clone,
    ) -> Option<Vec<Option<Found>>>
    where
        C: Iterator<Item = (&'a str, &'a str)> + Clone,
    {
        if self.rows.is_none()
            && let Some(current) = query.1.current(rows.clone())
        {
            return Some(current);
        }
        let key = source(rows.clone())?;
        if self.rows.as_ref().is_none_or(|saved| *saved.source != *key) {
            self.rows = None;
            let mut lines = Vec::with_capacity(key.len());
            let mut ends = Vec::with_capacity(rows.size_hint().0);
            for (title, chapters, summary) in rows {
                let n = batch::row(&mut lines, title, chapters, summary)?;
                ends.push((lines.len(), n));
            }
            self.rows = Some(Rows {
                source: key.into_boxed_slice(),
                lines: lines.into_boxed_slice(),
                ends: ends.into_boxed_slice(),
            });
        }
        let saved = self.rows.as_ref()?;
        let mut results = Vec::with_capacity(saved.ends.len());
        let mut start = 0;
        for page in saved.ends.chunks(batch::PAGE) {
            let mut counts = [0; batch::PAGE];
            for (count, &(_, n)) in counts.iter_mut().zip(page) {
                *count = n;
            }
            let end = page.last()?.0;
            query.1.page(
                &saved.lines[start..end],
                &counts[..page.len()],
                &mut results,
            )?;
            start = end;
        }
        Some(results)
    }
}
