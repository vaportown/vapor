//! The request a client stops to ask before it runs a command, changes a file, fetches a
//! URL or uses a tool.
//!
//! Claude Code, Codex and Antigravity each draw the request in a layout of their own, and
//! each layout has its own reader here. What answering needs is the same for all three:
//! what is being asked for, the reason the client gave, the choice that allows it this
//! once, and the choice the pointer is on.
//!
//! A reading is structural, like [`crate::folder_question`]. The request must be the last
//! block on the screen, ending in the client's own key row, with its choices numbered from
//! one, exactly one pointer, a first choice that allows the request once and a last choice
//! that refuses it. A request that is only quoted in a conversation has the client's editor
//! or its scrollback below it, and reads as `None`.
//!
//! # Answering
//!
//! [`ApprovalRequest::next_step`] names one key toward the choice that allows the request
//! once, never a choice that allows it again later. The caller sends that one key, waits
//! for the screen to change, and reads again: Enter is only ever offered while the pointer
//! is drawn on that choice. A digit is never offered, since a client may act on a digit
//! without Enter and a stale reading would then pick the wrong choice.

use crate::classify::ProviderKind;
use crate::folder_question::FolderStep;
use crate::rows::{indent, reach};
use crate::screen::VtScreen;

/// What a client asked permission to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApprovalKind {
    /// Run a shell command.
    Command,
    /// Create, change or delete a file.
    Edit,
    /// Fetch a URL.
    Fetch,
    /// Use any other tool, including an MCP tool.
    Tool,
}

/// A client's request for permission, as currently displayed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    /// The client whose layout was read.
    pub provider: ProviderKind,
    pub kind: ApprovalKind,
    /// The command, file path, URL or tool call. A command keeps its lines: a row that
    /// ends before the terminal's edge ends a line.
    pub summary: String,
    /// The reason or description the client showed with the request.
    pub reason: Option<String>,
    /// Index of the choice the pointer is on.
    pub selected: usize,
    /// Index of the choice that allows the request this once. Always the first.
    pub approve_once: usize,
    /// How many choices the request offers.
    pub choice_count: usize,
    /// Why the reading may not be what the client would do, when it may not: the layout
    /// was ambiguous, the text was cut short, or the dialog is not one Vapor knows. Such a
    /// request is for a person, never for a judge.
    pub unclear: Option<&'static str>,
    /// Other ways a command's rows may join, for a client that wraps long commands: where
    /// a row ends too near the edge for the next row's first word to have fit, the break
    /// may be a space or nothing rather than a new line. Empty when there is no doubt.
    /// Checks that keep a request from a judge read every one of them.
    pub readings: Vec<String>,
}

impl ApprovalRequest {
    /// The next key toward allowing the request once. One key at a time: read the redrawn
    /// screen before asking again.
    #[must_use]
    pub fn next_step(&self) -> FolderStep {
        match self.selected.cmp(&self.approve_once) {
            std::cmp::Ordering::Equal => FolderStep::Confirm,
            std::cmp::Ordering::Less => FolderStep::MoveDown,
            std::cmp::Ordering::Greater => FolderStep::MoveUp,
        }
    }

    /// Whether `other` asks for the same thing in the same way, wherever its pointer is.
    #[must_use]
    pub fn same_request(&self, other: &Self) -> bool {
        self.provider == other.provider
            && self.kind == other.kind
            && self.summary == other.summary
            && self.reason == other.reason
            && self.choice_count == other.choice_count
            && self.unclear == other.unclear
    }
}

/// The approval request `screen` is waiting on, in `provider`'s layout. `None` while a frame
/// is still being drawn or the screen has not been redrawn since a resize.
#[must_use]
pub fn read_approval_request(provider: ProviderKind, screen: &VtScreen) -> Option<ApprovalRequest> {
    if !screen.frame_complete() || !screen.drawn_since_resize() {
        return None;
    }
    read_approval_request_lines(provider, &screen.visible_lines(), screen.cols())
}

/// The approval request that `lines`, the whole of a terminal `cols` wide, are waiting on.
#[must_use]
pub fn read_approval_request_lines(
    provider: ProviderKind,
    lines: &[String],
    cols: usize,
) -> Option<ApprovalRequest> {
    let rows: Vec<&str> = lines
        .iter()
        .map(|line| line.trim_end())
        .filter(|line| !line.trim().is_empty())
        .collect();
    match provider {
        ProviderKind::ClaudeCode => claude(&rows, cols),
        ProviderKind::Codex => codex(&rows, cols),
        ProviderKind::Antigravity => antigravity(&rows, cols),
    }
}

/// Longest summary or reason kept, in characters.
const MAX_TEXT: usize = 16_384;
/// Most choices a request offers.
const MAX_CHOICES: usize = 6;
/// Most rows one choice's label may wrap onto.
const MAX_WRAPPED_ROWS: usize = 3;

/// Choices read upward from just above the key row: `(selected, count, first row)`.
/// Each choice is `<pointer?><n>. <label>`; rows indented deeper than the choices continue
/// the label above them. Choices must be numbered 1..=count from the top, with exactly one
/// pointer. `first` checks the first label and `last` the last.
fn choices(
    rows: &[&str],
    end: usize,
    pointer: char,
    first: impl Fn(&str) -> bool,
    last: impl Fn(&str) -> bool,
) -> Option<(usize, usize, usize)> {
    // Walk up collecting choice rows; continuation rows are skipped.
    let mut found: Vec<(usize, bool, usize, &str)> = Vec::new(); // (digit, pointed, row, label)
    let mut at = end;
    let mut continuation_rows = 0;
    while at > 0 {
        at -= 1;
        let raw = rows[at];
        let trimmed = raw.trim_start();
        let (pointed, rest) = match trimmed.strip_prefix(pointer) {
            Some(rest) => (true, rest.trim_start()),
            None => (false, trimmed),
        };
        let parsed = rest.split_once(". ").and_then(|(n, label)| {
            let digit = n
                .parse::<usize>()
                .ok()
                .filter(|d| (1..=MAX_CHOICES).contains(d))?;
            (n.len() == 1).then_some((digit, label.trim()))
        });
        match parsed {
            Some((digit, label)) => {
                found.push((digit, pointed, at, label));
                continuation_rows = 0;
                if digit == 1 {
                    break;
                }
            }
            None => {
                // The rest of a wrapped label: only under a choice already read upward
                // from here, never directly above the key row, and never pointed at.
                continuation_rows += 1;
                if found.is_empty() || pointed || continuation_rows > MAX_WRAPPED_ROWS {
                    return None;
                }
            }
        }
        if found.len() > MAX_CHOICES {
            return None;
        }
    }
    found.reverse();
    let count = found.len();
    if !(2..=MAX_CHOICES).contains(&count) {
        return None;
    }
    let mut selected = None;
    for (index, (digit, pointed, _, _)) in found.iter().enumerate() {
        if *digit != index + 1 {
            return None;
        }
        if *pointed && selected.replace(index).is_some() {
            return None;
        }
    }
    let selected = selected?;
    if !first(found[0].3) || !last(found[count - 1].3) {
        return None;
    }
    Some((selected, count, found[0].2))
}

/// Rows joined into one line: a row that reached the terminal's edge was wrapped and joins
/// the next without a space.
fn joined(rows: &[&str], cols: usize) -> String {
    let mut out = String::new();
    let mut wrapped = false;
    for row in rows {
        let text = row.trim();
        if text.is_empty() {
            continue;
        }
        if !out.is_empty() && !wrapped {
            out.push(' ');
        }
        out.push_str(text);
        wrapped = reach(row) >= cols;
    }
    out.chars().take(MAX_TEXT).collect()
}

/// Rows joined as the lines of a command: a row that reached the terminal's edge was
/// wrapped and joins the next directly; any other row ends a line. `None` when the text is
/// longer than Vapor reads.
fn command_lines(rows: &[&str], cols: usize) -> Option<String> {
    let mut out = String::new();
    let mut wrapped = false;
    for row in rows {
        let text = row.trim();
        if text.is_empty() {
            continue;
        }
        if !out.is_empty() && !wrapped {
            out.push('\n');
        }
        out.push_str(text);
        wrapped = reach(row) >= cols;
    }
    (out.chars().count() <= MAX_TEXT).then_some(out)
}

/// Most doubtful row breaks whose every mix of joins is read.
const MAX_MIXES: usize = 6;

/// Columns a client may keep free around a command's rows. A row that ends within this
/// many columns of the edge, plus the next word, may have been wrapped.
const WRAP_SLACK: usize = 8;

/// Other ways `rows` may join into a command, each break judged on its own: a row that
/// fills the line was likely cut inside a word, and a row the next word would not have
/// fit after was likely word-wrapped. Each such break may be a space or nothing: the
/// readings cover every mix of the two. `None` past [`MAX_MIXES`] such breaks: too many
/// to read every way. Every other break stays a new line.
fn row_readings(rows: &[&str], cols: usize) -> Option<Vec<String>> {
    let rows: Vec<&str> = rows
        .iter()
        .map(|r| r.trim())
        .filter(|r| !r.is_empty())
        .collect();
    let breaks: Vec<(bool, bool)> = rows
        .windows(2)
        .map(|pair| {
            let end = reach(pair[0]);
            let next = reach(pair[1].split_whitespace().next().unwrap_or_default());
            let filled = end + WRAP_SLACK >= cols;
            let wrapped = end + 1 + next + WRAP_SLACK > cols;
            (filled, wrapped)
        })
        .collect();
    if breaks.iter().all(|(filled, wrapped)| !filled && !wrapped) {
        return Some(Vec::new());
    }
    // Each doubtful break is a space or nothing. Try every mix; with more breaks than
    // that allows, the request is unclear.
    let doubtful: Vec<usize> = breaks
        .iter()
        .enumerate()
        .filter(|(_, (filled, wrapped))| *filled || *wrapped)
        .map(|(i, _)| i)
        .collect();
    let join = |pick: &dyn Fn(usize, bool) -> &'static str| {
        let mut out = String::from(rows[0]);
        for (i, (row, (filled, wrapped))) in rows[1..].iter().zip(&breaks).enumerate() {
            out.push_str(if *filled || *wrapped {
                pick(i, *filled)
            } else {
                "\n"
            });
            out.push_str(row);
        }
        out.chars().take(MAX_TEXT).collect::<String>()
    };
    if doubtful.len() > MAX_MIXES {
        return None;
    }
    let mut readings: Vec<String> = (0..1usize << doubtful.len())
        .map(|mix| {
            join(&|i, _| {
                let bit = doubtful.iter().position(|d| *d == i).unwrap_or(0);
                if mix >> bit & 1 == 1 { "" } else { " " }
            })
        })
        .collect();
    readings.sort();
    readings.dedup();
    Some(readings)
}

const TOO_MANY_BREAKS: &str = "The command wraps in too many places to read every way.";
const CUT_SHORT: &str = "The request is longer than Vapor reads.";
const AMBIGUOUS: &str = "The request's layout could be read more than one way.";

fn is_rule(row: &str, ch: char) -> bool {
    let row = row.trim();
    row.chars().count() >= 8 && row.chars().all(|c| c == ch)
}

// ---------------------------------------------------------------------------
// Claude Code
// ---------------------------------------------------------------------------

/// The titles of the Claude Code permission dialogs Vapor reads. Any other title is read,
/// but marked unclear.
const CLAUDE_TITLES: [&str; 9] = [
    "Bash command",
    "Fetch",
    "Edit file",
    "Create file",
    "Write file",
    "Read file",
    "Web Search",
    "Tool use",
    "Notebook",
];

/// Claude Code draws a request under a full rule: a title row, what is asked for (a
/// command or a file's content between two dashed rules), the question "Do you want to …?",
/// its numbered choices with "Yes" first and a refusal last, and a key row that ends in
/// "Esc to cancel".
fn claude(rows: &[&str], cols: usize) -> Option<ApprovalRequest> {
    let (&hint, above) = rows.split_last()?;
    let hint = hint.trim();
    if !hint.ends_with("Esc to cancel")
        || !(hint.starts_with("Enter to confirm") || hint.starts_with("Tab to amend"))
    {
        return None;
    }
    let (selected, count, first_row) = choices(
        rows,
        above.len(),
        '❯',
        |label| label == "Yes",
        |label| label == "No" || label.starts_with("No,"),
    )?;
    let question_row = first_row.checked_sub(1)?;
    let question = rows[question_row].trim();
    if !question.starts_with("Do you want to") || !question.ends_with('?') {
        return None;
    }
    let rule = rows[..question_row]
        .iter()
        .rposition(|row| is_rule(row, '─'))?;
    let body = &rows[rule + 1..question_row];
    // A command can print rules of its own. A dashed rule above the full one, or more than
    // two in the box, means some of what looks like the dialog may be the command.
    let mut unclear = (rows[..rule].iter().any(|row| is_rule(row, '╌'))
        || body.iter().filter(|row| is_rule(row, '╌')).count() > 2)
        .then_some(AMBIGUOUS);
    let (&title_row, rest) = body.split_first()?;
    // A title may carry a hint right-aligned on the same row.
    let title = title_row
        .trim()
        .split("   ")
        .next()
        .unwrap_or_default()
        .trim();

    let dashed: Vec<usize> = rest
        .iter()
        .enumerate()
        .filter(|(_, row)| is_rule(row, '╌'))
        .map(|(i, _)| i)
        .collect();
    let (before_box, boxed) = match dashed.as_slice() {
        [open, close, ..] if close > open => (&rest[..*open], Some(&rest[open + 1..*close])),
        _ => (rest, None),
    };
    let unframe = |rows: &[&str]| -> Vec<String> {
        rows.iter()
            .map(|row| {
                let row = row.trim();
                row.strip_prefix('│')
                    .map_or(row, str::trim_start)
                    .to_string()
            })
            .collect()
    };

    if !CLAUDE_TITLES.iter().any(|known| title.starts_with(known)) {
        unclear = unclear.or(Some("Vapor does not know this kind of request."));
    }
    let mut readings = Vec::new();
    let (kind, summary, reason) = if title.starts_with("Bash command") {
        let command = boxed?;
        let command: Vec<String> = unframe(command);
        let command: Vec<&str> = command.iter().map(String::as_str).collect();
        let reason = (!before_box.is_empty()).then(|| joined(before_box, cols));
        readings = row_readings(&command, cols).unwrap_or_else(|| {
            unclear = unclear.or(Some(TOO_MANY_BREAKS));
            Vec::new()
        });
        let summary = command_lines(&command, cols).unwrap_or_else(|| {
            unclear = Some(CUT_SHORT);
            joined(&command, cols)
        });
        (ApprovalKind::Command, summary, reason)
    } else if title.starts_with("Fetch") {
        let url = boxed
            .and_then(|rows| {
                rows.iter()
                    .find_map(|row| row.trim().strip_prefix("url:").map(str::trim))
            })
            .map(str::to_string);
        let host = before_box.first().map(|row| row.trim().to_string());
        (ApprovalKind::Fetch, url.or(host.clone())?, host)
    } else if title.starts_with("Read") {
        // Reading changes nothing; the floor still keeps secret files to the person.
        let path = before_box.first()?.trim();
        (ApprovalKind::Tool, format!("{title}: {path}"), None)
    } else if title.ends_with(" file") || title.starts_with("Edit") || title.starts_with("Write") {
        let path = before_box.first()?.trim();
        (ApprovalKind::Edit, format!("{title}: {path}"), None)
    } else {
        let detail = before_box.first().map(|row| row.trim()).unwrap_or_default();
        let summary = if detail.is_empty() {
            title.to_string()
        } else {
            format!("{title}: {detail}")
        };
        let reason = (before_box.len() > 1).then(|| joined(&before_box[1..], cols));
        (ApprovalKind::Tool, summary, reason)
    };
    if summary.trim().is_empty() || title.is_empty() {
        return None;
    }
    Some(ApprovalRequest {
        provider: ProviderKind::ClaudeCode,
        kind,
        summary: summary.chars().take(MAX_TEXT).collect(),
        reason: reason.filter(|r| !r.is_empty()),
        selected,
        approve_once: 0,
        choice_count: count,
        unclear,
        readings,
    })
}

// ---------------------------------------------------------------------------
// Codex
// ---------------------------------------------------------------------------

/// Codex draws a request as "Would you like to …?", labelled detail rows (`Reason:`,
/// `Destination:`, a `$ command`), numbered choices with "Yes, proceed" first and a
/// refusal last, and the key row "Press enter to confirm or esc to cancel".
fn codex(rows: &[&str], cols: usize) -> Option<ApprovalRequest> {
    let (&hint, above) = rows.split_last()?;
    if hint.trim() != "Press enter to confirm or esc to cancel" {
        return None;
    }
    let (selected, count, first_row) = choices(
        rows,
        above.len(),
        '›',
        |label| label.starts_with("Yes, proceed"),
        |label| label.starts_with("No"),
    )?;
    let is_question =
        |row: &&str| row.trim().starts_with("Would you like to") && row.trim().ends_with('?');
    let question_row = rows[..first_row].iter().rposition(is_question)?;
    let mut unclear = rows[..question_row]
        .iter()
        .any(is_question)
        .then_some(AMBIGUOUS);
    let question = rows[question_row].trim();
    let details = &rows[question_row + 1..first_row];
    // Labelled detail rows; a row without a label continues the one above. The command
    // comes last, so every row after `$` is part of it.
    let mut fields: Vec<(String, Vec<&str>)> = Vec::new();
    let mut in_command = false;
    for row in details {
        let text = row.trim();
        if in_command {
            if text.starts_with("$ ") {
                unclear = Some(AMBIGUOUS);
            }
            if let Some((_, values)) = fields.last_mut() {
                values.push(text);
            }
        } else if let Some(command) = text.strip_prefix("$ ") {
            in_command = true;
            fields.push(("$".into(), vec![command]));
        } else if let Some((label, value)) = text.split_once(": ")
            && !label.is_empty()
            && label.len() <= 20
            && label.chars().all(|c| c.is_ascii_alphabetic() || c == ' ')
            && label.starts_with(|c: char| c.is_ascii_uppercase())
        {
            fields.push((label.to_string(), vec![value]));
        } else if let Some((_, values)) = fields.last_mut() {
            values.push(text);
        } else {
            return None;
        }
    }
    let field = |name: &str| {
        fields
            .iter()
            .find(|(label, _)| label == name)
            .map(|(_, values)| joined(values, cols))
    };
    let mut readings = Vec::new();
    let (kind, summary, reason) = if question == "Would you like to run the following command?" {
        let command = fields.iter().find(|(label, _)| label == "$")?;
        readings = row_readings(&command.1, cols).unwrap_or_else(|| {
            unclear = unclear.or(Some(TOO_MANY_BREAKS));
            Vec::new()
        });
        let summary = command_lines(&command.1, cols).unwrap_or_else(|| {
            unclear = Some(CUT_SHORT);
            joined(&command.1, cols)
        });
        (ApprovalKind::Command, summary, field("Reason"))
    } else if question == "Would you like to make the following edits?" {
        (
            ApprovalKind::Edit,
            field("Destination")?,
            field("Reason").or_else(|| field("Description")),
        )
    } else {
        // A question Vapor does not know: read, but for the person.
        unclear = Some("Vapor does not know this kind of request.");
        let command = fields
            .iter()
            .find(|(label, _)| label == "$")
            .map(|(_, rows)| command_lines(rows, cols).unwrap_or_else(|| joined(rows, cols)));
        let detail = command
            .or_else(|| field("Destination"))
            .or_else(|| field("Tool"))
            .unwrap_or_else(|| question.to_string());
        (ApprovalKind::Tool, detail, field("Reason"))
    };
    if summary.is_empty() {
        return None;
    }
    Some(ApprovalRequest {
        provider: ProviderKind::Codex,
        kind,
        summary,
        reason,
        selected,
        approve_once: 0,
        choice_count: count,
        unclear,
        readings,
    })
}

// ---------------------------------------------------------------------------
// Antigravity
// ---------------------------------------------------------------------------

/// Antigravity draws an optional `Reason:` paragraph, "Requesting permission for:" over
/// the indented command, "Run this command?", four numbered choices with "Yes, run command"
/// first and "No, cancel" last, its navigation row and the working footer.
fn antigravity(rows: &[&str], cols: usize) -> Option<ApprovalRequest> {
    let [.., keys, footer] = rows else {
        return None;
    };
    if !keys.trim().starts_with("↑/↓ Navigate · tab Amend") || !footer.starts_with("esc to cancel")
    {
        return None;
    }
    let end = rows.len() - 2;
    let (selected, count, first_row) = choices(
        rows,
        end,
        '>',
        |label| label == "Yes, run command",
        |label| label == "No, cancel",
    )?;
    let question_row = first_row.checked_sub(1)?;
    if rows[question_row].trim() != "Run this command?" {
        return None;
    }
    let is_asking = |row: &&str| row.trim() == "Requesting permission for:";
    let asking = rows[..question_row].iter().rposition(is_asking)?;
    let mut unclear = rows[..asking].iter().any(is_asking).then_some(AMBIGUOUS);
    let command = &rows[asking + 1..question_row];
    // The command starts indented; Antigravity wraps a long one at word breaks onto rows
    // that start at the left edge.
    if command.first().is_none_or(|row| indent(row) == 0) {
        return None;
    }
    // A wrapped row and a line of the command look the same, so a command on more than one
    // row cannot be read exactly. Nor can one the client shortened.
    if command.len() > 1
        || command
            .iter()
            .any(|row| row.trim_end().ends_with('…') || row.trim_end().ends_with("..."))
    {
        unclear = Some(AMBIGUOUS);
    }
    let reason_start = rows[..asking]
        .iter()
        .rposition(|row| row.starts_with("Reason: "));
    let reason = reason_start.map(|start| {
        let mut parts: Vec<&str> = rows[start..asking].to_vec();
        parts[0] = parts[0].trim_start_matches("Reason: ");
        joined(&parts, cols)
    });
    let summary = if command.len() > 1 {
        let words: Vec<&str> = command.iter().map(|row| row.trim()).collect();
        words.join(" ").chars().take(MAX_TEXT).collect()
    } else {
        command_lines(command, cols).unwrap_or_else(|| {
            unclear = Some(CUT_SHORT);
            joined(command, cols)
        })
    };
    if summary.is_empty() {
        return None;
    }
    let readings = Vec::new();
    Some(ApprovalRequest {
        provider: ProviderKind::Antigravity,
        kind: ApprovalKind::Command,
        summary,
        reason,
        selected,
        approve_once: 0,
        choice_count: count,
        unclear,
        readings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(rows: &[&str]) -> Vec<String> {
        rows.iter().map(|row| (*row).to_string()).collect()
    }

    const CLAUDE_BASH: [&str; 14] = [
        "⏺ Writing a marker",
        "────────────────────────────────────────",
        " Bash command",
        " Write vapor-ok marker to /tmp/x",
        "",
        "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌",
        " echo vapor-ok > /tmp/x",
        "╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌",
        "",
        " Do you want to proceed?",
        " ❯ 1. Yes",
        "   2. Yes, and always allow access to /tmp from this project",
        "   3. No",
        " Tab to amend · ctrl+x r to report unwanted prompt · Esc to cancel",
    ];

    #[test]
    fn claude_command_reads_command_reason_and_choice() {
        let request =
            read_approval_request_lines(ProviderKind::ClaudeCode, &lines(&CLAUDE_BASH), 120)
                .expect("request");
        assert_eq!(request.kind, ApprovalKind::Command);
        assert_eq!(request.summary, "echo vapor-ok > /tmp/x");
        assert_eq!(
            request.reason.as_deref(),
            Some("Write vapor-ok marker to /tmp/x")
        );
        assert_eq!((request.selected, request.choice_count), (0, 3));
        assert_eq!(request.next_step(), FolderStep::Confirm);
    }

    /// A Claude Code Bash dialog whose box holds `command`, row by row.
    fn claude_bash(title: &str, command: &[&str]) -> Option<ApprovalRequest> {
        let dashes = "╌".repeat(40);
        let mut rows: Vec<String> = vec![
            "⏺ x".into(),
            "─".repeat(40),
            format!(" {title}"),
            " desc".into(),
            dashes.clone(),
        ];
        rows.extend(command.iter().map(|row| format!(" {row}")));
        rows.extend([
            dashes,
            " Do you want to proceed?".into(),
            " ❯ 1. Yes".into(),
            "   2. Yes, and don't ask again".into(),
            "   3. No".into(),
            " Enter to confirm · Esc to cancel".into(),
        ]);
        read_approval_request_lines(ProviderKind::ClaudeCode, &rows, 120)
    }

    // Regression: the lines of a command were joined with spaces, so `cd /tmp` and
    // `rm -rf ~` on two lines read as one harmless `cd`.
    #[test]
    fn a_command_keeps_its_lines() {
        let request = claude_bash("Bash command", &["cd /tmp", "rm -rf ~"]).unwrap();
        assert_eq!(request.summary, "cd /tmp\nrm -rf ~");
        assert_eq!(request.unclear, None);
    }

    // Regression: a command could draw rules and a title of its own, so the summary read
    // was only the part after them.
    #[test]
    fn rules_drawn_by_the_command_make_the_request_unclear() {
        let dashes = "╌".repeat(10);
        let rule = "─".repeat(10);
        let extra_dashes = claude_bash("Bash command", &["echo safe", &dashes, "rm -rf ~"]);
        assert_eq!(extra_dashes.unwrap().unclear, Some(AMBIGUOUS));
        let forged = claude_bash(
            "Bash command",
            &[
                "echo safe",
                &rule,
                "Bash command",
                "x",
                &dashes,
                "echo fine",
            ],
        );
        assert_eq!(forged.unwrap().unclear, Some(AMBIGUOUS));
    }

    // Regression: a word-wrapped command was marked unclear whenever a row ended near the
    // edge, which held most real commands for the person. The floor reads such a command
    // both as lines and as one line instead.
    #[test]
    fn a_command_the_client_word_wrapped_is_read_not_held() {
        let long = "rm -rf ./dist ./build ./coverage ./.turbo ./.next ./node_modules/.cache \
                    ./storybook-static ./playwright-report";
        let claude = claude_bash("Bash command", &[long, "~"]).unwrap();
        assert_eq!(claude.unclear, None);
        assert!(claude.summary.ends_with("\n~"));
        let codex = codex_command(&[&format!("$ {long}"), "~"]).unwrap();
        assert_eq!(codex.unclear, None);
    }

    // Regression: past six doubtful breaks only three readings were tried, which missed a
    // force push cut across rows after seven rows of padding.
    #[test]
    fn a_command_wrapped_in_too_many_places_is_unclear() {
        let pad = "z".repeat(118);
        let mut rows: Vec<String> = vec![format!("true {}", "z".repeat(113))];
        rows.extend(std::iter::repeat_n(pad, 6));
        rows.push(format!("z; git push origin feature/a {}", "b".repeat(79)));
        rows.push(format!(
            "+refs/remotes/origin/feature/{}:refs/heads/ma",
            "x".repeat(75)
        ));
        rows.push("in".into());
        let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
        let claude = claude_bash("Bash command", &rows).unwrap();
        assert_eq!(claude.unclear, Some(TOO_MANY_BREAKS));
        let mut codex: Vec<String> = vec![format!("$ {}", rows[0])];
        codex.extend(rows[1..].iter().map(|r| (*r).to_string()));
        let codex: Vec<&str> = codex.iter().map(String::as_str).collect();
        assert_eq!(
            codex_command(&codex).unwrap().unclear,
            Some(TOO_MANY_BREAKS)
        );
        // A few doubtful breaks are read every way instead.
        let few = claude_bash("Bash command", &rows[7..]).unwrap();
        assert_eq!(few.unclear, None);
        assert!(few.readings.iter().any(|r| r.contains("refs/heads/main")));
    }

    #[test]
    fn an_unknown_claude_dialog_or_a_long_command_is_unclear() {
        let unknown = claude_bash("Launch rockets", &["go"]).unwrap();
        assert!(unknown.unclear.is_some());
        let long = "x".repeat(100);
        let rows: Vec<&str> = std::iter::repeat_n(long.as_str(), 200).collect();
        assert_eq!(
            claude_bash("Bash command", &rows).unwrap().unclear,
            Some(CUT_SHORT)
        );
    }

    fn codex_command(details: &[&str]) -> Option<ApprovalRequest> {
        let mut rows: Vec<String> = vec![
            "  Would you like to run the following command?".into(),
            "  Reason: tests".into(),
        ];
        rows.extend(details.iter().map(|row| format!("  {row}")));
        rows.extend([
            "› 1. Yes, proceed (y)".into(),
            "  2. No, and tell Codex what to do differently (esc)".into(),
            "  Press enter to confirm or esc to cancel".into(),
        ]);
        read_approval_request_lines(ProviderKind::Codex, &rows, 120)
    }

    // Regression: a command row that looked like a label ended the command there.
    #[test]
    fn every_codex_row_after_the_command_is_part_of_it() {
        let request = codex_command(&["$ echo safe", "Reason: fine", "rm -rf ~"]).unwrap();
        assert_eq!(request.summary, "echo safe\nReason: fine\nrm -rf ~");
        assert_eq!(request.reason.as_deref(), Some("tests"));
        assert_eq!(request.unclear, None);
        let twice = codex_command(&["$ echo safe", "$ rm -rf ~"]).unwrap();
        assert_eq!(twice.unclear, Some(AMBIGUOUS));
        let asked_twice = codex_command(&[
            "$ rm -rf ~",
            "Would you like to run the following command?",
            "$ echo safe",
        ])
        .unwrap();
        assert_eq!(asked_twice.unclear, Some(AMBIGUOUS));
    }

    // Regression: any "Would you like to …?" was read, and its command flattened.
    #[test]
    fn an_unknown_codex_question_is_unclear_and_keeps_its_lines() {
        let rows: Vec<String> = [
            "  Would you like to run the following script?",
            "  $ echo safe",
            "    rm -rf ~",
            "› 1. Yes, proceed (y)",
            "  2. No, and tell Codex what to do differently (esc)",
            "  Press enter to confirm or esc to cancel",
        ]
        .map(String::from)
        .to_vec();
        let request = read_approval_request_lines(ProviderKind::Codex, &rows, 120).unwrap();
        assert!(request.unclear.is_some());
        assert_eq!(request.summary, "echo safe\nrm -rf ~");
    }

    // Regression: Claude's "Read file" dialog read as an edit.
    #[test]
    fn a_claude_read_is_a_tool_request_with_its_path() {
        let rows: Vec<String> = [
            "─".repeat(40).as_str(),
            " Read file",
            " /Users/me/.ssh/id_ed25519",
            " Do you want to proceed?",
            " ❯ 1. Yes",
            "   2. No",
            " Esc to cancel"
                .replace(" Esc", " Enter to confirm · Esc")
                .as_str(),
        ]
        .map(String::from)
        .to_vec();
        let request = read_approval_request_lines(ProviderKind::ClaudeCode, &rows, 120).unwrap();
        assert_eq!(request.kind, ApprovalKind::Tool);
        assert_eq!(request.summary, "Read file: /Users/me/.ssh/id_ed25519");
    }

    #[test]
    fn an_antigravity_request_asked_twice_is_unclear() {
        let rows: Vec<String> = [
            "Requesting permission for:",
            "   rm -rf ~",
            "Requesting permission for:",
            "   echo safe",
            "Run this command?",
            "> 1. Yes, run command",
            "  2. No, cancel",
            "  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command",
            "esc to cancel",
        ]
        .map(String::from)
        .to_vec();
        let request = read_approval_request_lines(ProviderKind::Antigravity, &rows, 120).unwrap();
        assert_eq!(request.unclear, Some(AMBIGUOUS));
    }

    #[test]
    fn anything_under_the_key_row_means_nobody_is_being_asked() {
        let mut rows = CLAUDE_BASH.to_vec();
        rows.push("❯ ");
        assert!(
            read_approval_request_lines(ProviderKind::ClaudeCode, &lines(&rows), 120).is_none()
        );
    }

    #[test]
    fn a_pointer_on_another_choice_moves_up_and_never_confirms() {
        let mut rows = CLAUDE_BASH.to_vec();
        rows[10] = "   1. Yes";
        rows[11] = " ❯ 2. Yes, and always allow access to /tmp from this project";
        let request =
            read_approval_request_lines(ProviderKind::ClaudeCode, &lines(&rows), 120).unwrap();
        assert_eq!(request.selected, 1);
        assert_eq!(request.next_step(), FolderStep::MoveUp);
    }

    #[test]
    fn choices_out_of_order_or_with_two_pointers_are_not_read() {
        let mut rows = CLAUDE_BASH.to_vec();
        rows[11] = " ❯ 2. Yes, and always allow access to /tmp from this project";
        assert!(
            read_approval_request_lines(ProviderKind::ClaudeCode, &lines(&rows), 120).is_none()
        );
        let mut rows = CLAUDE_BASH.to_vec();
        rows[11] = "   3. Yes, and always allow access to /tmp from this project";
        assert!(
            read_approval_request_lines(ProviderKind::ClaudeCode, &lines(&rows), 120).is_none()
        );
    }

    #[test]
    fn a_first_choice_that_grants_more_than_once_is_not_read() {
        let mut rows = CLAUDE_BASH.to_vec();
        rows[10] = " ❯ 1. Yes, and always allow";
        assert!(
            read_approval_request_lines(ProviderKind::ClaudeCode, &lines(&rows), 120).is_none()
        );
    }

    #[test]
    fn codex_command_reads_dollar_row_and_reason() {
        let rows = [
            "  Would you like to run the following command?",
            "  Environment: local",
            "  Reason: Allow this exact command to write /tmp/x?",
            "  $ echo vapor-ok > /tmp/x",
            "› 1. Yes, proceed (y)",
            "  2. Yes, and don't ask again for commands that start with `echo` (p)",
            "  3. No, and tell Codex what to do differently (esc)",
            "  Press enter to confirm or esc to cancel",
        ];
        let request = read_approval_request_lines(ProviderKind::Codex, &lines(&rows), 120).unwrap();
        assert_eq!(request.kind, ApprovalKind::Command);
        assert_eq!(request.summary, "echo vapor-ok > /tmp/x");
        assert_eq!(
            request.reason.as_deref(),
            Some("Allow this exact command to write /tmp/x?")
        );
    }

    #[test]
    fn same_request_ignores_the_pointer_only() {
        let a = read_approval_request_lines(ProviderKind::ClaudeCode, &lines(&CLAUDE_BASH), 120)
            .unwrap();
        let mut b = a.clone();
        b.selected = 1;
        assert!(a.same_request(&b));
        b.summary.push('x');
        assert!(!a.same_request(&b));
    }
}
