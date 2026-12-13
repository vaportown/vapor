// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A short file can contain thousands of style runs or lines. Bound work for
//! each native layout, including unformatted documents and narrow table labels.

use super::{MarkdownBlock, MarkdownKind, MarkdownRun, push_visible};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

const BYTES: usize = 3072;
const LINES: usize = 48;
const RUNS: usize = 96;

// spec[impl markdown.budget.degrade]
pub(super) fn project(source: &str, blocks: Vec<MarkdownBlock>) -> Vec<MarkdownBlock> {
    let mut result = Vec::with_capacity(blocks.len());
    let mut cursor = 0;
    let mut iter = blocks.into_iter().peekable();
    while let Some(block) = iter.next() {
        let start = block.start as usize;
        let end = block.end as usize;
        preserve_notes(source, cursor..start, &mut result);
        cursor = end;
        if block.kind == MarkdownKind::TableHeader {
            let before = result.len();
            let mut fits = within_limits(&block);
            result.push(block);
            while let Some(row) = iter.next_if(|r| r.kind == MarkdownKind::TableRow) {
                fits &= within_limits(&row);
                cursor = row.end as usize;
                result.push(row);
            }
            if !fits {
                // Keep every value with its own column, including the separator.
                result.truncate(before);
                if iter.peek().is_none() {
                    cursor = source.len();
                }
                literal(source, start..cursor, &mut result);
            }
        } else if within_limits(&block) {
            result.push(block);
        } else {
            if iter.peek().is_none() {
                cursor = source.len();
            }
            literal(source, start..cursor, &mut result);
        }
    }
    if cursor == 0 {
        literal(source, 0..source.len(), &mut result);
    } else {
        preserve_notes(source, cursor..source.len(), &mut result);
    }
    result
}

fn within_limits(block: &MarkdownBlock) -> bool {
    let mut bytes = block.info.len();
    let mut breaks = 0;
    let mut count = 0;
    for run in block
        .runs
        .iter()
        .chain(block.cells.iter().flat_map(|c| &c.runs))
    {
        count += 1;
        bytes += run.text.len();
        breaks += run.text.bytes().filter(|b| *b == b'\n').count();
    }
    // A stacked table draws the header once per visible row.
    if block.kind == MarkdownKind::TableHeader && (bytes > 256 || count > 24) {
        return false;
    }
    count <= RUNS && bytes <= BYTES && breaks < LINES
}

fn preserve_notes(source: &str, gap: Range<usize>, out: &mut Vec<MarkdownBlock>) {
    // A label like "[Stage]: Quarantine" is valid reference syntax. The parser
    // omits definitions, even unused and duplicate ones. Keep the author's text.
    if source[gap.clone()].contains("]:") {
        literal(source, gap, out);
    }
}

fn literal(source: &str, span: Range<usize>, out: &mut Vec<MarkdownBlock>) {
    if span.is_empty() {
        return;
    }
    let mut buf = String::new();
    let mut lines = 0;
    let mut start = span.start;
    for (base, cluster) in source[span.clone()].grapheme_indices(true) {
        let pos = span.start + base;
        if lines == LINES || (!buf.is_empty() && buf.len() + cluster.len() > BYTES) {
            emit(out, start..pos, std::mem::take(&mut buf));
            start = pos;
            lines = 0;
        }
        let before = buf.len();
        for (inner, ch) in cluster.char_indices() {
            let keep = buf.len();
            push_visible(&mut buf, ch, true);
            if buf.len() > BYTES {
                // Avoid a split inside a grapheme unless the grapheme itself is
                // larger than the budget, e.g. an unbounded combining sequence.
                // A scalar can expand from three bytes to twelve. Removing
                // the prefix only helps if the expanded cluster also fits.
                let (cut, at) = if start < pos && buf.len() - before <= BYTES {
                    (before, pos)
                } else {
                    (keep, pos + inner)
                };
                let rest = buf.split_off(cut);
                emit(out, start..at, std::mem::replace(&mut buf, rest));
                start = at;
                lines = 0;
            }
            lines += usize::from(ch == '\n');
        }
    }
    emit(out, start..span.end, buf);
}

fn emit(out: &mut Vec<MarkdownBlock>, span: Range<usize>, text: String) {
    let mut block = MarkdownBlock::new(MarkdownKind::Literal, &span);
    block.runs.push(MarkdownRun {
        text,
        ..Default::default()
    });
    out.push(block);
}
