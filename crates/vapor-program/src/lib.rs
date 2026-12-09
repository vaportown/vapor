//! Runs a mission's program: one pure JavaScript function on QuickJS-NG, with limits
//! that give the same outcome on a busy machine as on an idle one.
//!
//! A program is a script that declares `step(state, entry, context)` and returns
//! `{state, effects, note}` as JSON. It has no host function of any kind: no clock,
//! randomness, locale, file, network, timer, module loader, or compiler. It acts only by
//! returning effects, which its caller checks and carries out.
//!
//! This crate is the engine alone. It starts no process and confines nothing; a later
//! worker runs it inside a confined helper, and nothing in Vapor calls it yet.
//!
//! # How a run is counted
//!
//! Every run gets a fresh runtime and context, so no state survives from one run to the
//! next. Two limits decide an outcome, and both count the engine's own work:
//!
//! - **The meter** counts QuickJS's interrupt polls. The engine polls after about 10,000
//!   steps of its own counter (backward jumps, calls, and a few array built-ins), and a
//!   regular expression polls on its own counter. The output replacer also runs as
//!   JavaScript, so a large result spends a little meter. A run that needs more than
//!   [`Limits::polls`] polls ends as [`RunKind::StepLimit`].
//! - **The heap** counts the bytes QuickJS requests, through an allocator that belongs
//!   to that one runtime and reports each block's requested size as its usable size.
//!   A request past [`Limits::heap_bytes`] fails, and the run ends as
//!   [`RunKind::MemoryLimit`] even if the program catches the error.
//!
//! The C stack is limited to [`Limits::stack_bytes`], measured from a runtime created at
//! the same native depth for both runs of a step. The thread's CPU time is read at each
//! poll as a backstop only: a run that passes it ends as [`RunKind::Backstop`], which is
//! never compared with another run. There is no wall clock in this crate.
//!
//! For one engine build on one target, the same program and input give the same poll
//! count, peak bytes, kind, and output every time.
//!
//! # Runtimes are never freed
//!
//! A QuickJS runtime is collected and then forgotten after each run, never freed:
//! freeing it can reach an engine assertion that aborts the process. [`Engine::retained`]
//! reports how many runtimes and bytes are held this way, so the process that owns the
//! engine can exit before they grow too large.

mod alloc;
mod engine;

use std::fmt;
use std::time::Duration;

pub use engine::Engine;

/// The language id a definition pins: the contract (`js1`: the script shape, the
/// prelude, and the JSON boundary) and the engine build that runs it.
pub const LANGUAGE_ID: &str = "js1/quickjs-ng-0.18.0";

/// The largest program source, in bytes.
pub const MAX_SOURCE_BYTES: usize = 64 * 1024;
/// The largest input (the JSON array of arguments), in bytes.
pub const MAX_INPUT_BYTES: usize = 384 * 1024;
/// The largest serialized output, in bytes.
pub const MAX_OUTPUT_BYTES: usize = 256 * 1024;
/// The deepest nesting the output may have.
pub const MAX_OUTPUT_DEPTH: usize = 64;

/// The limits for one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Interrupt polls allowed; one more ends the run as [`RunKind::StepLimit`].
    pub polls: u32,
    /// Requested bytes that may be live at once.
    pub heap_bytes: usize,
    /// Bytes of C stack the engine may use.
    pub stack_bytes: usize,
    /// Thread CPU time after which a run is stopped as [`RunKind::Backstop`]. A backstop
    /// never decides between two completed runs. `None` reads no clock at all.
    pub cpu_backstop: Option<Duration>,
}

impl Limits {
    /// The limits a mission's program runs under.
    pub const PRODUCTION: Self = Self {
        polls: 200,
        heap_bytes: 32 * 1024 * 1024,
        stack_bytes: 256 * 1024,
        cpu_backstop: Some(Duration::from_millis(500)),
    };

    /// Limits scaled down for in-process tests, so a case that runs to its limit takes a
    /// few milliseconds: a tenth of the meter and an eighth of the heap.
    pub const SCALED: Self = Self {
        polls: 20,
        heap_bytes: 4 * 1024 * 1024,
        stack_bytes: 256 * 1024,
        cpu_backstop: Some(Duration::from_millis(500)),
    };
}

impl Default for Limits {
    fn default() -> Self {
        Self::PRODUCTION
    }
}

/// The function a request calls, which also decides the shape its result must have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Function<'a> {
    /// `step(state, entry, context)`, returning `{state, effects, note}`.
    Step,
    /// A check function a rule names, returning `"allow"`, `"defer"`, or `"deny"`.
    Check(&'a str),
    /// `migrate(state, from, to)`, returning the new state object.
    Migrate,
}

impl Function<'_> {
    /// The global function name the request calls.
    pub fn name(&self) -> &str {
        match self {
            Self::Step => "step",
            Self::Check(name) => name,
            Self::Migrate => "migrate",
        }
    }
}

/// One call into a program.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// The program's source text.
    pub source: &'a str,
    /// The function to call.
    pub function: Function<'a>,
    /// A JSON array whose items are the function's arguments.
    pub input: &'a str,
}

/// How one run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunKind {
    /// The function returned a valid result.
    Ok,
    /// The source does not parse, or is larger than [`MAX_SOURCE_BYTES`].
    Syntax,
    /// The program threw, at the top level or in the function.
    Exception,
    /// The run needed more polls of the meter than [`Limits::polls`].
    StepLimit,
    /// The run requested more live bytes than [`Limits::heap_bytes`].
    MemoryLimit,
    /// The run used more C stack than [`Limits::stack_bytes`].
    StackLimit,
    /// The result cannot be serialized as the function's output.
    InvalidOutput,
    /// The input is larger than [`MAX_INPUT_BYTES`], not a JSON array, or names a
    /// function that cannot be a global name.
    ProgramInput,
    /// The thread CPU backstop stopped the run. Host load can cause this.
    Backstop,
}

impl RunKind {
    /// The kind's name in journals and error text.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Syntax => "syntax",
            Self::Exception => "exception",
            Self::StepLimit => "step_limit",
            Self::MemoryLimit => "memory_limit",
            Self::StackLimit => "stack_limit",
            Self::InvalidOutput => "invalid_output",
            Self::ProgramInput => "program_input",
            Self::Backstop => "backstop",
        }
    }

    /// Whether the run finished in a way that depends only on program, input, and engine
    /// build: every kind except [`RunKind::Backstop`].
    pub fn is_complete(self) -> bool {
        self != Self::Backstop
    }

    /// The sentence that tells an author what to change.
    pub fn hint(self) -> &'static str {
        match self {
            Self::Ok => "",
            Self::Syntax => {
                "Write a plain script (no import, export, or top-level await) of at most 64 KiB."
            }
            Self::Exception => "Fix the error at this line, or catch it and return a state.",
            Self::StepLimit => {
                "The step did more operations than its meter allows: keep per-step work small and carry progress in state."
            }
            Self::MemoryLimit => {
                "The step built more data than its heap allows: keep state small and drop what the step does not return."
            }
            Self::StackLimit => {
                "The step recursed too deeply: use a loop with an explicit list instead of recursion."
            }
            Self::InvalidOutput => {
                "Return {state, effects, note} made of JSON values only: no undefined, functions, symbols, BigInt, NaN, Infinity, or cycles, nested at most 64 deep."
            }
            Self::ProgramInput => {
                "The input is too large or malformed; this is the caller's limit, not the program's."
            }
            Self::Backstop => {
                "The step took too long on the clock, which can be host load; it will be retried. If it repeats, look for a built-in call over a huge array or string."
            }
        }
    }
}

impl fmt::Display for RunKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What went wrong in a run, with the fields an author or a model can act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramError {
    /// The engine's or the program's message.
    pub message: String,
    /// The line in the program, where known.
    pub line: Option<u32>,
    /// The column in the program, where known.
    pub column: Option<u32>,
    /// Stack frames inside the program only, one per line.
    pub stack: String,
}

/// One run of one request in a fresh runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    /// How the run ended.
    pub kind: RunKind,
    /// The serialized result, for [`RunKind::Ok`].
    pub output: Option<String>,
    /// The SHA-256 of `output`, lowercase hex.
    pub output_sha256: Option<String>,
    /// The error, for every kind except [`RunKind::Ok`].
    pub error: Option<ProgramError>,
    /// Interrupt polls the program used (the prelude's are not counted).
    pub polls: u32,
    /// The most requested bytes live at once in this run's runtime.
    pub peak_bytes: usize,
    /// Requested bytes still live after the run's final collection: what forgetting
    /// the runtime keeps.
    pub retained_bytes: usize,
    /// Where the run's runtime measured its C stack from; equal for both runs of a step.
    pub(crate) stack_base: usize,
}

impl Run {
    /// The line an author reads: `<kind> at line L, column C: <message>. <hint>`.
    pub fn summary(&self) -> Option<String> {
        let error = self.error.as_ref()?;
        let at = match (error.line, error.column) {
            (Some(line), Some(column)) => format!(" at line {line}, column {column}"),
            (Some(line), None) => format!(" at line {line}"),
            _ => String::new(),
        };
        Some(format!(
            "{}{at}: {}. {}",
            self.kind,
            error.message.trim_end_matches('.'),
            self.kind.hint()
        ))
    }

    /// What two completed runs are compared on: kind, output, and error text.
    fn comparable(&self) -> (RunKind, Option<&str>, Option<&ProgramError>) {
        (
            self.kind,
            self.output_sha256.as_deref(),
            self.error.as_ref(),
        )
    }
}

/// How a step, run twice, is classified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StepKind {
    /// Both runs agree; this is their kind.
    Run(RunKind),
    /// Both runs completed and differ in kind, output, or error. This means a bug in the
    /// engine or the allowlist, never host load.
    Nondeterministic,
}

impl StepKind {
    /// The kind's name in journals and error text.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Run(kind) => kind.as_str(),
            Self::Nondeterministic => "nondeterministic",
        }
    }
}

impl fmt::Display for StepKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A step run twice in two fresh runtimes, and its classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepOutcome {
    /// The classification of the two runs.
    pub kind: StepKind,
    /// The language id that ran the step.
    pub language: &'static str,
    /// Both runs, in order.
    pub runs: [Run; 2],
}

impl StepOutcome {
    /// The output both runs agreed on, when the step is ok.
    pub fn output(&self) -> Option<&str> {
        match self.kind {
            StepKind::Run(RunKind::Ok) => self.runs[0].output.as_deref(),
            _ => None,
        }
    }

    /// The error to show, when the step is not ok: the first run that has one.
    pub fn error(&self) -> Option<&ProgramError> {
        self.runs.iter().find_map(|run| run.error.as_ref())
    }
}

/// Classifies two runs of one step.
///
/// - If either run hit the backstop, the step is a backstop, whatever the other did.
/// - Two completed runs that differ in kind, output, or error are nondeterministic.
/// - Otherwise the step has the runs' common kind.
pub fn classify(first: &Run, second: &Run) -> StepKind {
    if !first.kind.is_complete() || !second.kind.is_complete() {
        return StepKind::Run(RunKind::Backstop);
    }
    if first.comparable() != second.comparable() {
        return StepKind::Nondeterministic;
    }
    StepKind::Run(first.kind)
}

/// Runtimes forgotten so far by one [`Engine`], and the bytes they keep.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Retained {
    /// Runtimes created and never freed.
    pub runtimes: u64,
    /// Requested bytes those runtimes still hold.
    pub bytes: u64,
}

#[cfg(test)]
mod tests;
