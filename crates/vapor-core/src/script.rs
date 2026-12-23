// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What a shell script runs, in a few words: `cargo test`, or `git add, commit, push`.
//!
//! A row shows this while a session's command runs. It has programs and the subcommands of
//! those that take one, and never an argument. What stands in quotes, in a here-document, or in
//! a comment is somebody's words, so [`label`] reads a script the way a shell does and can't
//! take them for programs.

use crate::activity::{
    SHELL_KEYWORDS, SHELL_SETUP, SUBCOMMAND_PROGRAMS, WrapperFlags, file_name, is_subcommand_word,
    redact, shell_script, skip_flags, strip_wrappers,
};

/// Agents write whole programs and commit messages into a script. Nobody reads more than this.
const READ: usize = 64 << 10;
/// The most programs that a label names, and its most characters.
const NAMED: usize = 3;
const LONG: usize = 60;
/// How many different ones are looked at.
const MOST: usize = 100;
/// How deep scripts and quotes inside each other are read.
const DEEP: u8 = 16;

/// These stand before a command or close a construct, beside those that `activity` knows.
const MORE_KEYWORDS: &[&str] = &[
    "and", "begin", "coproc", "done", "end", "esac", "fi", "not", "or", "{", "}",
];
/// What follows these is data.
const DATA: &[&str] = &["case", "for", "foreach", "in", "select", "switch"];
/// Parts of the shell that nobody would call the work.
const MORE_SETUP: &[&str] = &[
    ".", "[[", "alias", "autoload", "break", "builtin", "command", "continue", "eval", "exec",
    "exit", "hash", "let", "read", "return", "setopt", "shift", "source", "typeset", "ulimit",
    "umask", "unsetopt", "wait",
];
/// These run the command that follows them.
const RUNNERS: &[&str] = &[
    "builtin", "bunx", "command", "exec", "nohup", "npx", "pnpx", "setsid", "uvx",
];
/// These take a subcommand, too, beside those that `activity` knows.
const MORE_PROGRAMS: &[&str] = &[
    "bazel", "cumulus", "fly", "gradle", "jj", "just", "make", "mise", "nix", "rex", "ruff",
    "turbo", "vercel", "vlint", "wrangler", "zig",
];
/// These look at something or prepare it. A label names one only when nothing else runs.
const SMALL: &[&str] = &[
    "awk",
    "basename",
    "cat",
    "chmod",
    "clear",
    "column",
    "comm",
    "cp",
    "cut",
    "date",
    "df",
    "diff",
    "dirname",
    "du",
    "echo",
    "egrep",
    "expr",
    "fgrep",
    "file",
    "find",
    "fold",
    "grep",
    "head",
    "hexdump",
    "hostname",
    "id",
    "jq",
    "kill",
    "less",
    "ln",
    "ls",
    "lsof",
    "md5",
    "mkdir",
    "mktemp",
    "mv",
    "nl",
    "nproc",
    "od",
    "paste",
    "pgrep",
    "pkill",
    "print",
    "printenv",
    "printf",
    "ps",
    "pwd",
    "readlink",
    "realpath",
    "rev",
    "rg",
    "rm",
    "rmdir",
    "sed",
    "seq",
    "sha256sum",
    "shasum",
    "sleep",
    "sort",
    "split",
    "stat",
    "strings",
    "tac",
    "tail",
    "tee",
    "touch",
    "tr",
    "tree",
    "uname",
    "uniq",
    "wc",
    "which",
    "whoami",
    "xargs",
    "xxd",
];
/// Programs that run a file. Its name says more than theirs.
const INTERPRETERS: &[&str] = &[
    "bash", "bun", "dash", "deno", "fish", "node", "perl", "python", "python3", "ruby", "sh", "zsh",
];
const SCRIPTS: &[&str] = &[
    ".bash", ".cjs", ".fish", ".js", ".mjs", ".pl", ".py", ".rb", ".sh", ".ts", ".zsh",
];
/// Options of interpreters that take no value.
const BARE: &str = "BEIOSesuvx";

const GIT: WrapperFlags = WrapperFlags {
    short_value: "Cc",
    short_bare: "Pp",
    long_value: &["--git-dir", "--namespace", "--work-tree"],
    long_bare: &[
        "--bare",
        "--literal-pathspecs",
        "--no-optional-locks",
        "--no-pager",
        "--paginate",
    ],
};

/// The programs that a script runs, the first ones first, or nothing when none is certain.
#[must_use]
pub fn label(script: &str) -> Option<String> {
    let mut names = Vec::new();
    collect(script, 0, &mut names);
    // One call can stand without its subcommand because of an option nobody here knows.
    let vague = |at: usize| {
        let (program, sub): &Name = &names[at];
        let same = |(other, clear): &Name| other == program && clear.is_some();
        sub.is_none() && names.iter().any(same)
    };
    let small = |at: &usize| SMALL.contains(&names[*at].0.as_str());
    let certain: Vec<usize> = (0..names.len()).filter(|at| !vague(*at)).collect();
    let mut shown: Vec<usize> = certain.iter().copied().filter(|at| !small(at)).collect();
    if shown.is_empty() {
        shown.extend(certain.first());
    }

    let mut label = String::new();
    let mut last: Option<&Name> = None;
    for (count, name) in shown.iter().map(|at| &names[*at]).enumerate() {
        let (program, sub) = name;
        let next = match (sub, last) {
            // `cargo fmt, clippy, test`
            (Some(sub), Some((before, Some(_)))) if before == program => sub.clone(),
            (Some(sub), _) => format!("{program} {sub}"),
            (None, _) => program.clone(),
        };
        let room = LONG.saturating_sub(label.chars().count() + ", ".len() + ", …".chars().count());
        if count == NAMED || (count > 0 && next.chars().count() > room) {
            label.push_str(", …");
            break;
        }
        if count > 0 {
            label.push_str(", ");
        }
        label.push_str(&next);
        last = Some(name);
    }
    (!label.is_empty()).then_some(label)
}

/// A program, and its subcommand when it is certain.
type Name = (String, Option<String>);

/// Adds what a script runs, in the order in which it runs, each once.
fn collect(script: &str, depth: u8, names: &mut Vec<Name>) {
    let mut end = script.len().min(READ);
    while !script.is_char_boundary(end) {
        end -= 1;
    }
    let mut scan = Scan {
        rest: &script[..end],
        cut: end < script.len(),
        depth,
        commands: Vec::new(),
        own: Vec::new(),
        here: Vec::new(),
    };
    scan.script(None);
    for words in &scan.commands {
        if let Some(inner) = shell(words) {
            if depth < DEEP {
                collect(inner, depth + 1, names);
            }
        } else if let Some(name) = name(words, &scan.own)
            && names.len() < MOST
            && !names.contains(&name)
        {
            names.push(name);
        }
    }
}

/// The words of a command without what stands before it.
fn command(mut words: &[String]) -> Result<&[String], &'static str> {
    loop {
        words = strip_wrappers(words)?;
        let runs = |word: &String| RUNNERS.contains(&word.as_str());
        let plain = |word: &String| !word.starts_with('-');
        if !(words.first().is_some_and(runs) && words.get(1).is_some_and(plain)) {
            return Ok(words);
        }
        words = &words[1..];
    }
}

fn keyword(word: &str) -> bool {
    SHELL_KEYWORDS.contains(&word) || MORE_KEYWORDS.contains(&word)
}

/// The script that `bash -c` and its like get as a word.
fn shell(words: &[String]) -> Option<&str> {
    let words = command(words).ok()?;
    let program = words.first()?.rsplit('/').next()?;
    let shell = matches!(program, "bash" | "dash" | "fish" | "sh" | "zsh");
    Some(shell_script(words.get(1..).filter(|_| shell)?)?.as_str())
}

/// What a command shows as. `own` are the functions that the script itself has.
fn name(words: &[String], own: &[String]) -> Option<Name> {
    let words = match command(words) {
        Ok(words) => words,
        // An option of the wrapper is unknown, so where the program stands is, too.
        Err(wrapper) => return Some((wrapper.into(), None)),
    };
    let first = words.first()?.as_str();
    let program = if first.contains('/') {
        file_name(first)?
    } else {
        first.to_owned()
    };
    let shell = [DATA, SHELL_SETUP, MORE_SETUP];
    if shell.iter().any(|part| part.contains(&first))
        || own.contains(&program)
        || !presentable(&program)
    {
        return None;
    }
    if INTERPRETERS.contains(&program.as_str())
        && let Some(file) = runs(words)
    {
        return Some((file, None));
    }
    let known = [SUBCOMMAND_PROGRAMS, MORE_PROGRAMS];
    let known = known.iter().any(|list| list.contains(&program.as_str()));
    let at = match program.as_str() {
        "git" => skip_flags(words, 1, &GIT, false),
        // `cargo +nightly test`
        "cargo" if words.get(1).is_some_and(|word| word.starts_with('+')) => Some(2),
        _ => Some(1),
    };
    let sub = at.filter(|_| known).and_then(|at| words.get(at));
    let sub = sub.filter(|word| is_subcommand_word(word)).cloned();
    Some((program, sub))
}

/// The file or the Python module that an interpreter runs.
fn runs(words: &[String]) -> Option<String> {
    let python = words[0].ends_with("python") || words[0].ends_with("python3");
    let mut rest = words[1..].iter();
    let word = loop {
        let word = rest.next()?;
        if python && word == "-m" {
            return rest.next().filter(|module| presentable(module)).cloned();
        }
        match word.strip_prefix('-') {
            Some("") | None => break word,
            Some(options) if options.chars().all(|c| BARE.contains(c)) => {}
            Some(_) => return None,
        }
    };
    let file = file_name(word)?;
    let script = SCRIPTS.iter().any(|end| file.ends_with(end));
    (script && presentable(&file)).then_some(file)
}

/// Whether a word can stand in a label as a program's name.
fn presentable(name: &str) -> bool {
    let fine = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-');
    name.len() <= 32
        && !name.starts_with('-')
        && name.chars().any(|c| c.is_ascii_alphabetic())
        && name.chars().all(fine)
        && redact(name) == name
}

/// Reads a script. It follows the shell's rules for what is a command, and drops the rest.
struct Scan<'a> {
    rest: &'a str,
    /// Whether the script goes on where `rest` ends.
    cut: bool,
    /// How many scripts and quotes stand around this place.
    depth: u8,
    /// The words of each command. One inside another ends first and stands first.
    commands: Vec<Vec<String>>,
    /// The functions that the script defines.
    own: Vec<String>,
    /// The here-documents that begin after this line: how each ends, and whether tabs before
    /// that count.
    here: Vec<(String, bool)>,
}

/// The command that is being read. What a script fills in leaves a `$` in its word, so no word
/// with one passes for a name.
#[derive(Default)]
struct Reading {
    words: Vec<String>,
    word: Option<String>,
    /// The next word belongs to a redirection.
    file: bool,
    /// The open `case` constructs.
    cases: usize,
}

impl Reading {
    fn push(&mut self, c: char) {
        self.word.get_or_insert_default().push(c);
    }

    /// Whether a command begins here.
    fn begins(&self) -> bool {
        self.word.is_none() && self.words.is_empty()
    }
}

impl Scan<'_> {
    fn peek(&self) -> Option<char> {
        self.rest.chars().next()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.rest = &self.rest[c.len_utf8()..];
        Some(c)
    }

    fn eat(&mut self, text: &str) -> bool {
        let rest = self.rest.strip_prefix(text);
        self.rest = rest.unwrap_or(self.rest);
        rest.is_some()
    }

    /// Reads something that stands inside something else.
    fn inside(&mut self, read: impl FnOnce(&mut Self)) {
        if self.depth >= DEEP {
            // Nothing after this is certain.
            self.rest = "";
            return;
        }
        self.depth += 1;
        read(self);
        self.depth -= 1;
    }

    /// Reads commands up to `close`, or to the end.
    fn script(&mut self, close: Option<char>) {
        let mut now = Reading::default();
        while let Some(c) = self.next() {
            match c {
                _ if Some(c) == close => {
                    self.end_word(&mut now);
                    self.end(&mut now);
                    return;
                }
                ' ' | '\t' | '\r' => self.end_word(&mut now),
                '&' if self.peek() == Some('>') => self.end_word(&mut now),
                '\n' | ';' | '&' | '|' => {
                    self.end_word(&mut now);
                    self.end(&mut now);
                    if c == '\n' {
                        self.skip_here();
                    }
                    let over = c == ';' && (self.eat(";&") || self.eat(";") || self.eat("&"));
                    if over && now.cases > 0 {
                        self.skip_pattern();
                    }
                }
                '\\' => match self.next() {
                    Some('\n') | None => {}
                    Some(c) => now.push(c),
                },
                '#' if now.word.is_none() => self.skip_line(),
                '<' | '>' => self.redirection(c, &mut now),
                '(' => self.bracket(&mut now),
                ')' => {
                    // The end of a pattern, or a mistake.
                    now.word = None;
                    now.words.clear();
                }
                _ => self.part(c, now.word.get_or_insert_default()),
            }
        }
        if !self.cut {
            self.end_word(&mut now);
        }
        self.end(&mut now);
    }

    fn end_word(&mut self, now: &mut Reading) {
        let Some(word) = now.word.take() else {
            return;
        };
        if std::mem::take(&mut now.file) {
            return;
        }
        match now.words.first().map(String::as_str) {
            None if keyword(&word) => {
                if word == "esac" {
                    now.cases = now.cases.saturating_sub(1);
                }
            }
            Some("function") => {
                self.own.push(word);
                now.words.clear();
            }
            Some("case") if word == "in" && now.words.len() > 1 => {
                now.words.clear();
                now.cases += 1;
                self.skip_pattern();
            }
            None if word == "[[" => {
                now.words.push(word);
                self.skip_to("]]");
            }
            _ => now.words.push(word),
        }
    }

    fn end(&mut self, now: &mut Reading) {
        now.file = false;
        if !now.words.is_empty() {
            self.commands.push(std::mem::take(&mut now.words));
        }
    }

    /// Adds what begins with `c` to a word.
    fn part(&mut self, c: char, word: &mut String) {
        match c {
            '\'' => self.quoted(false, word),
            '"' => self.double(word),
            '`' => {
                self.inside(|scan| scan.script(Some('`')));
                word.push('$');
            }
            '$' if self.eat("'") => self.quoted(true, word),
            '$' if self.eat("\"") => self.double(word),
            '$' => self.expansion(word, false),
            c => word.push(c),
        }
    }

    fn expansion(&mut self, word: &mut String, quoted: bool) {
        word.push('$');
        if self.eat("((") {
            self.skip_pairs('(', ')', 2, quoted);
        } else if self.eat("(") {
            self.inside(|scan| scan.script(Some(')')));
        } else if self.eat("{") {
            self.skip_pairs('{', '}', 1, quoted);
        }
    }

    /// The rest of a text in single quotes.
    fn quoted(&mut self, escapes: bool, word: &mut String) {
        while let Some(c) = self.next() {
            match c {
                '\'' => return,
                '\\' if escapes => {
                    self.next();
                    word.push('$');
                }
                c => word.push(c),
            }
        }
    }

    /// The rest of a text in double quotes. A script inside has quotes of its own.
    fn double(&mut self, word: &mut String) {
        self.inside(|scan| {
            while let Some(c) = scan.next() {
                match c {
                    '"' => return,
                    '\\' => word.extend(scan.next()),
                    '$' => scan.expansion(word, true),
                    '`' => scan.part(c, word),
                    c => word.push(c),
                }
            }
        });
    }

    fn redirection(&mut self, c: char, now: &mut Reading) {
        // `2>`
        let number = |word: &String| word.chars().all(|c| c.is_ascii_digit());
        if now.word.as_ref().is_some_and(number) {
            now.word = None;
        }
        self.end_word(now);
        if self.eat("(") {
            self.inside(|scan| scan.script(Some(')')));
            now.words.push("$".into());
        } else if c == '<' && !self.rest.starts_with("<<") && self.eat("<") {
            let tabs = self.eat("-");
            while self.eat(" ") || self.eat("\t") {}
            let mut end = String::new();
            while let Some(c) = self.peek().filter(|c| !" \t\r\n;&|<>()".contains(*c)) {
                self.next();
                match c {
                    '\\' => end.extend(self.next()),
                    '\'' | '"' => {
                        while let Some(inside) = self.next().filter(|inside| *inside != c) {
                            end.push(inside);
                        }
                    }
                    c => end.push(c),
                }
            }
            self.here.push((end, tabs));
        } else {
            // `<<<`, `>>`, `>|`, `>&`, `<&`, and `<>`
            let _ = self.eat("<<") || self.eat(">") || self.eat("|") || self.eat("&");
            now.file = true;
        }
    }

    fn bracket(&mut self, now: &mut Reading) {
        if now.begins() {
            if self.eat("(") {
                self.skip_pairs('(', ')', 2, false);
            } else {
                self.inside(|scan| scan.script(Some(')')));
            }
        } else if let Some(rest) = self.rest.trim_start_matches([' ', '\t']).strip_prefix(')') {
            // `check() { … }`
            self.rest = rest;
            self.end_word(now);
            self.own.extend(now.words.pop());
            now.words.clear();
        } else {
            // An array, a pattern for file names, or the head of a loop.
            self.skip_pairs('(', ')', 1, false);
            now.push('$');
        }
    }

    /// Passes everything until as many brackets are closed as are open.
    fn skip_pairs(&mut self, open: char, close: char, mut count: usize, quoted: bool) {
        while count > 0
            && let Some(c) = self.next()
        {
            if c == open {
                count += 1;
            } else if c == close {
                count -= 1;
            } else if !(quoted && c == '\'') {
                self.skip(c);
            }
        }
    }

    /// Passes everything up to `end`.
    fn skip_to(&mut self, end: &str) {
        while !self.eat(end)
            && let Some(c) = self.next()
        {
            self.skip(c);
        }
    }

    /// Passes the quotes that begin with `c`. Scripts in them run, too, but nobody misses them.
    fn skip(&mut self, c: char) {
        let known = self.commands.len();
        let mut word = String::new();
        match c {
            '\\' => word.extend(self.next()),
            '\'' => self.quoted(false, &mut word),
            '"' => self.double(&mut word),
            _ => {}
        }
        self.commands.truncate(known);
    }

    fn skip_line(&mut self) {
        let end = self.rest.find('\n').unwrap_or(self.rest.len());
        self.rest = &self.rest[end..];
    }

    /// Passes the patterns of a `case` up to the command they belong to.
    fn skip_pattern(&mut self) {
        self.rest = self.rest.trim_start();
        while self.rest.starts_with('#') {
            self.skip_line();
            self.rest = self.rest.trim_start();
        }
        if !self.rest.starts_with("esac") {
            self.eat("(");
            self.skip_pairs('(', ')', 1, false);
        }
    }

    /// Passes the lines of the here-documents that this line began.
    fn skip_here(&mut self) {
        for (end, tabs) in std::mem::take(&mut self.here) {
            while !self.rest.is_empty() {
                let (line, rest) = self.rest.split_once('\n').unwrap_or((self.rest, ""));
                self.rest = rest;
                let line = line.strip_suffix('\r').unwrap_or(line);
                let before: &[char] = if tabs { &['\t'] } else { &[] };
                if line.trim_start_matches(before) == end {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "script_tests.rs"]
mod tests;
