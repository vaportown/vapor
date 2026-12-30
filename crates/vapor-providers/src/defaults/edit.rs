// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Edit parsed spans so comments and unrelated settings keep their spelling.
//! Each literal comes from an enum. Read back the result before publishing it.

use super::*;
use std::fmt::Write as _;

type Fields = Vec<(&'static str, String)>;

fn quoted(name: &str) -> String {
    format!("\"{name}\"")
}

fn fields(prefs: &Personal) -> [Fields; 2] {
    let mut defaults = Vec::new();
    if let Some((name, _)) = CLIENTS.into_iter().find(|(_, c)| Some(*c) == prefs.home) {
        defaults.push(("home", quoted(name)));
    }
    if let Some(order) = prefs.order {
        let names = order.clients().map(|client| {
            let (name, _) = CLIENTS
                .into_iter()
                .find(|(_, c)| *c == client)
                .expect("every subscription has a settings key");
            quoted(name)
        });
        defaults.push(("order", format!("[{}]", names.join(", "))));
    }
    for (name, client) in CLIENTS {
        if let Some(&model) = prefs.models.iter().find(|f| f.client() == client) {
            defaults.push((name, quoted(model_name(model))));
        }
    }
    if let Some(quality) = prefs.quality {
        defaults.push(("effort", quoted(quality.name())));
    }
    if !prefs.ultra.is_empty() {
        let names: Vec<_> = prefs.ultra.iter().map(|&f| quoted(model_name(f))).collect();
        defaults.push(("ultra", format!("[{}]", names.join(", "))));
    }
    let efforts = prefs
        .efforts
        .iter()
        .map(|&(f, e)| (model_name(f), quoted(e.name())))
        .collect();
    [defaults, efforts]
}

const TABLES: &str =
    "Use [defaults] and [defaults.efforts] tables in Vapor's config.toml to edit from Settings.";

fn value<'a>(fields: &'a Fields, key: &str) -> Option<&'a str> {
    fields
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

struct Edit<'a> {
    raw: &'a str,
    newline: &'static str,
    patches: Vec<(Range<usize>, String)>,
    append: String,
}

impl Edit<'_> {
    fn section(
        &mut self,
        name: &str,
        section: Option<&Item>,
        old: Fields,
        new: Fields,
    ) -> Result<(), String> {
        if old == new && (section.is_some() || name != "defaults") {
            return Ok(());
        }
        let mut added = String::new();
        let newline = self.newline;
        let table = section
            .map(|item| item.as_table().filter(|t| !t.is_dotted()).ok_or(TABLES))
            .transpose()?;
        if let Some(table) = table {
            for (key, item) in table.iter() {
                if value(&old, key).is_some() && value(&new, key).is_none() {
                    self.rewrite(item.span().ok_or(TABLES)?, None);
                }
            }
        }
        for (key, literal) in new {
            if let Some((actual, item)) =
                table.and_then(|t| t.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)))
            {
                if value(&old, actual) != Some(literal.as_str()) {
                    self.rewrite(item.span().ok_or(TABLES)?, Some(&literal));
                }
            } else {
                write!(added, "{key} = {literal}{newline}").unwrap();
            }
        }
        if !added.is_empty() || section.is_none() {
            if let Some(span) = table.filter(|t| !t.is_implicit()).and_then(|t| t.span()) {
                if let Some(end) = self.raw[span.start..].find('\n') {
                    let at = span.start + end + 1;
                    self.patches.push((at..at, added));
                } else {
                    self.append.push_str(newline);
                    self.append.push_str(&added);
                }
            } else {
                if self.append.is_empty() && !self.raw.is_empty() && !self.raw.ends_with('\n') {
                    self.append.push_str(newline);
                }
                write!(self.append, "[{name}]{newline}{added}").unwrap();
            }
        }
        Ok(())
    }

    fn rewrite(&mut self, span: Range<usize>, literal: Option<&str>) {
        let start = self.raw[..span.start].rfind('\n').map_or(0, |i| i + 1);
        let end = self.raw[span.end..]
            .find('\n')
            .map_or(self.raw.len(), |i| span.end + i + 1);
        let mut replacement = String::new();
        // Only comments can contain a # in an array of known model names.
        let through = if literal.is_some() { span.end } else { end };
        for line in self.raw[span.start..through].lines() {
            if let Some(pos) = line.find('#') {
                replacement.push_str(&line[pos..]);
                replacement.push_str(self.newline);
            }
        }
        if let Some(new) = literal {
            replacement.push_str(&self.raw[start..span.start]);
            replacement.push_str(new);
            self.patches.push((start..span.end, replacement));
        } else {
            self.patches.push((start..end, replacement));
        }
    }

    fn finish(mut self) -> String {
        let mut text = self.raw.to_owned();
        self.patches
            .sort_unstable_by_key(|(range, _)| (range.start, range.end));
        for (span, new) in self.patches.into_iter().rev() {
            text.replace_range(span, &new);
        }
        text.push_str(&self.append);
        text
    }
}

pub(super) fn apply(
    raw: &str,
    preferences: &Personal,
    expected: Option<&str>,
) -> Result<String, String> {
    let doc = parse(raw)?;
    let current = personal(&doc, raw);
    if current.as_ref().map(|p| p.revision.as_str()) != expected {
        return Err(CHANGED.into());
    }
    let old = current.unwrap_or_default();
    if let Some(error) = old.error.as_ref().or_else(|| old.problems.values().next()) {
        return Err(error.clone());
    }
    let mut next = preferences.clone();
    next.revision.clear();
    sort(&mut next);
    let defaults = doc.get("defaults");
    let mut edit = Edit {
        raw,
        newline: if raw.contains("\r\n") { "\r\n" } else { "\n" },
        patches: Vec::new(),
        append: String::new(),
    };
    let [before, levels] = fields(&old);
    let [after, efforts] = fields(&next);
    edit.section("defaults", defaults, before, after)?;
    edit.section(
        "defaults.efforts",
        defaults.and_then(|t| t.get("efforts")),
        levels,
        efforts,
    )?;
    let text = edit.finish();
    if text.len() > MAX_BYTES {
        return Err(TOO_LARGE.into());
    }
    let edited = parse(&text).map_err(|_| INVALID)?;
    let mut found = personal(&edited, &text).ok_or(INVALID)?;
    found.revision.clear();
    if found != next || found.error.is_some() || !found.problems.is_empty() {
        return Err(INVALID.into());
    }
    Ok(text)
}
