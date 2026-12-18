// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A bounded, local diagram for both replies and attachments.
use super::*;

// A single left-to-right chain has an unambiguous layout. Do not interpret
// directives, markup, duplicate node IDs, branches or arbitrary Mermaid code.
pub(crate) struct Chain<'a> {
    pub(crate) nodes: Vec<&'a str>,
    pub(crate) width: usize,
}

impl<'a> Chain<'a> {
    pub(crate) fn parse(source: &'a str) -> Option<Self> {
        if source.len() > 512 {
            return None;
        }
        let source = source.trim();
        let (header, edges) = source.split_once(['\n', ';'])?;
        if !matches!(header.trim(), "graph LR" | "flowchart LR") {
            return None;
        }
        let mut nodes = Vec::new();
        let mut ids = Vec::new();
        let mut width = 0;
        for node in edges.trim().trim_end_matches(';').split("-->") {
            let node = node.trim();
            let (id, label) = if let Some((id, text)) = node.split_once('[') {
                (id, text.strip_suffix(']')?)
            } else {
                (node, node)
            };
            if id.is_empty()
                || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || ids.contains(&id)
                || label.trim().is_empty()
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b" ._-".contains(&b))
            {
                return None;
            }
            width += label.len() + 4 + if nodes.is_empty() { 0 } else { 3 };
            if width > 96 || nodes.len() >= 8 {
                return None;
            }
            ids.push(id);
            nodes.push(label);
        }
        if nodes.len() < 2 {
            return None;
        }
        Some(Self { nodes, width })
    }

    pub(crate) fn outline(&self) -> [String; 3] {
        let mut outline = [String::new(), String::new(), String::new()];
        for (i, label) in self.nodes.iter().enumerate() {
            if i != 0 {
                outline[0].push_str("   ");
                outline[1].push_str("──→");
                outline[2].push_str("   ");
            }
            let line = "─".repeat(label.len() + 2);
            outline[0].push_str(&format!("╭{line}╮"));
            outline[1].push_str(&format!("│ {label} │"));
            outline[2].push_str(&format!("╰{line}╯"));
        }
        outline
    }
}

// spec[impl markdown.diagram.inert] spec[impl markdown.client.every-form]
pub(super) fn draw(
    doc: &mut Document,
    block: &MarkdownBlock,
    source: &str,
    allowance: &mut usize,
) -> Option<usize> {
    if block.kind != MarkdownKind::Code
        || block.info != "mermaid"
        || block.quote_depth != 0
        || block.indent != 0
        || !block.marker.is_empty()
        || *allowance == 0
    {
        return None;
    }
    // Require an entire, closed fence. Inspect the original bytes so a
    // partial block or a sanitized control cannot become a different edge.
    let raw = source.get(block.start as usize..block.end as usize)?;
    if raw.len() > 544 {
        return None;
    }
    let (opening, body) = raw.trim_end().split_once('\n')?;
    let fence = match opening.trim_end() {
        "```mermaid" => "```",
        "~~~mermaid" => "~~~",
        _ => return None,
    };
    let (edges, close) = body.rsplit_once('\n')?;
    if close != fence {
        return None;
    }
    let chain = Chain::parse(edges)?;
    let rows = chain.outline();
    let bytes = rows.iter().map(|row| row.len() + 1).sum::<usize>();
    *allowance = allowance.checked_sub(bytes)?;
    let accent = Style::default().fg(color(surface::ACCENT));
    for row in rows {
        doc.push(&row, accent);
        doc.push("\n", Style::default());
    }
    Some(chain.width)
}
