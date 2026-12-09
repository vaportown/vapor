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
//! - **The meter** counts QuickJS's interrupt polls while program code runs. The engine
//!   polls after about 10,000 steps of its own counter (backward jumps, calls, and a few
//!   array built-ins), and a regular expression polls on its own counter. A run that
//!   needs more than [`Limits::polls`] polls ends as [`RunKind::StepLimit`].
//! - **The heap** counts the bytes QuickJS requests, through an allocator that belongs
//!   to that one runtime and reports each block's requested size as its usable size.
//!   While code runs, a request past [`Limits::heap_bytes`] fails and the run ends as
//!   [`RunKind::MemoryLimit`], even if the program catches the error.
//!
//! The work the host does in the context (loading the prelude, describing an error, and
//! writing the result) runs prelude code only, never program code, under a small fixed
//! budget of its own ([`HOST_POLLS`]), counted apart from the program's meter.
//!
//! The C stack is limited to [`Limits::stack_bytes`], measured from a runtime created at
//! the same native depth for both runs of a step.
//!
//! Once a limit fires, the run's kind is fixed and its output is discarded. Program code
//! can still run until the next poll at each place the engine unwinds through (a
//! `catch` after a refused allocation, an iterator's `return`), but it cannot change the
//! outcome. Promise jobs never run.
//!
//! # What this crate does not bound
//!
//! It does not bound CPU or wall time. One poll comes about every 10,000 steps whatever
//! each step costs, so a built-in call over a large string or array can run for seconds
//! between two polls. The thread's CPU time is read at every poll as a backstop: a run
//! that passes it ends as [`RunKind::Backstop`], which is never compared with another
//! run. The backstop is a hint, not a bound. The bound belongs to the process that runs
//! the engine: an external kill at a wall deadline and the operating system's CPU limit
//! on that process. There is no wall clock in this crate.
//!
//! # Determinism, and what depends on the build
//!
//! For one build ([`build_id`]: engine version, target, and the engine's optimisation
//! level), the same program and input give the same poll count, peak bytes, kind, and
//! output every time. Stack depth is per build and per target: the engine raises a stack
//! overflow as an ordinary `RangeError`, so a program can catch it and observe how deep
//! it got, and [`RunKind::StackLimit`] is only a classification of an uncaught error by
//! its engine message, which a program can also throw itself. The workspace builds the
//! engine at one pinned optimisation level ([`ENGINE_OPT_LEVEL`]) in every profile.
//!
//! # Where the engine may run
//!
//! The engine is not assumed memory-safe when an allocation is refused while compiling,
//! so refusal is never armed there: the prelude and the program are compiled with the
//! allocator counting but not refusing (the source is capped, so compiling is bounded),
//! and a run whose count after compiling is past the heap limit ends as
//! [`RunKind::MemoryLimit`] without running. Refusal is armed only while code runs.
//! [`Limits`] are validated against floors that leave a full-size program room to
//! compile. Even so, the engine is meant to run only inside the confined worker, never in
//! the daemon; a repository check fails if any other crate depends on this one.
//!
//! # Runtimes are never freed
//!
//! A QuickJS runtime is collected and then forgotten after each run, never freed:
//! freeing it can reach an engine assertion that aborts the process. [`Engine::retained`]
//! reports how many runtimes are held this way and the bytes they requested; the process
//! that owns the engine exits on its own measured footprint, which is larger.

mod alloc;
mod engine;

use std::fmt;
use std::time::Duration;

pub use engine::Engine;

/// The language id a definition pins: the contract (`js1`: the script shape, the
/// prelude, and the JSON boundary) and the engine version that runs it.
pub const LANGUAGE_ID: &str = "js1/quickjs-ng-0.18.0";

/// Every language id with the SHA-256 of the prelude it runs, oldest first. The prelude
/// is part of the contract (its line numbers even show in error stacks), so a prelude
/// edit needs a new language id appended here; a test fails otherwise.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const PRELUDES: &[(&str, &str)] = &[(
    LANGUAGE_ID,
    "76b5f53192ab178ed20555f0c16e37d988b47ae9dcd70d4088775898b5f45d5b",
)];

/// The optimisation level the workspace builds the engine's C sources at, in every
/// profile. Stack depth, and so where a deep recursion overflows, depends on it.
pub const ENGINE_OPT_LEVEL: &str = "z";

/// The build a run's numbers belong to: engine version, target, and the engine's
/// optimisation level. Polls, peaks, and outputs are compared only within one build.
pub fn build_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        format!(
            "quickjs-ng-0.18.0/{}/opt-{ENGINE_OPT_LEVEL}",
            vapor_os::process::target()
        )
    })
}

/// The largest program source, in bytes.
pub const MAX_SOURCE_BYTES: usize = 64 * 1024;
/// The largest input (the JSON array of arguments), in bytes.
pub const MAX_INPUT_BYTES: usize = 384 * 1024;
/// The largest serialized output, in bytes.
pub const MAX_OUTPUT_BYTES: usize = 256 * 1024;
/// The deepest nesting the output may have.
pub const MAX_OUTPUT_DEPTH: usize = 64;
/// Interrupt polls the host's own work in one run may use: loading the prelude,
/// describing an error, and writing a result of up to [`MAX_OUTPUT_BYTES`].
pub const HOST_POLLS: u32 = 1_000;

/// The smallest meter [`Limits::new`] accepts.
pub const MIN_POLLS: u32 = 10;
/// The largest meter [`Limits::new`] accepts.
pub const MAX_POLLS: u32 = 100_000;
/// The smallest heap [`Limits::new`] accepts: room for a full-size program to compile,
/// with margin.
pub const MIN_HEAP_BYTES: usize = 8 * 1024 * 1024;
/// The largest heap [`Limits::new`] accepts.
pub const MAX_HEAP_BYTES: usize = 1024 * 1024 * 1024;
/// The smallest C stack [`Limits::new`] accepts.
pub const MIN_STACK_BYTES: usize = 64 * 1024;
/// The largest C stack [`Limits::new`] accepts. The thread that runs the engine must
/// have this much stack, and more for its own frames.
pub const MAX_STACK_BYTES: usize = 1024 * 1024;

/// The limits for one run, validated by [`Limits::new`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    polls: u32,
    heap_bytes: usize,
    stack_bytes: usize,
    cpu_backstop: Option<Duration>,
}

/// A limit outside the range [`Limits::new`] accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitsError {
    /// Polls outside [`MIN_POLLS`]..=[`MAX_POLLS`].
    Polls,
    /// Heap outside [`MIN_HEAP_BYTES`]..=[`MAX_HEAP_BYTES`].
    HeapBytes,
    /// Stack outside [`MIN_STACK_BYTES`]..=[`MAX_STACK_BYTES`].
    StackBytes,
}

impl fmt::Display for LimitsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Polls => "the meter must be 10 to 100,000 polls",
            Self::HeapBytes => "the heap must be 8 MiB to 1 GiB",
            Self::StackBytes => "the stack must be 64 KiB to 1 MiB",
        })
    }
}

impl std::error::Error for LimitsError {}

impl Limits {
    /// The limits a mission's program runs under.
    pub const PRODUCTION: Self = Self::valid(200, 32 * 1024 * 1024, 256 * 1024, 500);

    /// Limits scaled down for in-process tests, so a case that runs to its limit takes a
    /// few milliseconds: a tenth of the meter and a quarter of the heap. They obey the
    /// same floors.
    pub const SCALED: Self = Self::valid(20, 8 * 1024 * 1024, 256 * 1024, 500);

    const fn valid(polls: u32, heap_bytes: usize, stack_bytes: usize, backstop_ms: u64) -> Self {
        match Self::new(
            polls,
            heap_bytes,
            stack_bytes,
            Some(Duration::from_millis(backstop_ms)),
        ) {
            Ok(limits) => limits,
            Err(_) => panic!("built-in limits are within the floors"),
        }
    }

    /// Limits for one run: `polls` of the meter, `heap_bytes` of requested heap,
    /// `stack_bytes` of C stack, and a CPU backstop (`None` reads no clock at all).
    pub const fn new(
        polls: u32,
        heap_bytes: usize,
        stack_bytes: usize,
        cpu_backstop: Option<Duration>,
    ) -> Result<Self, LimitsError> {
        if polls < MIN_POLLS || polls > MAX_POLLS {
            return Err(LimitsError::Polls);
        }
        if heap_bytes < MIN_HEAP_BYTES || heap_bytes > MAX_HEAP_BYTES {
            return Err(LimitsError::HeapBytes);
        }
        if stack_bytes < MIN_STACK_BYTES || stack_bytes > MAX_STACK_BYTES {
            return Err(LimitsError::StackBytes);
        }
        Ok(Self {
            polls,
            heap_bytes,
            stack_bytes,
            cpu_backstop,
        })
    }

    /// The same limits with another meter.
    pub const fn with_polls(self, polls: u32) -> Result<Self, LimitsError> {
        Self::new(polls, self.heap_bytes, self.stack_bytes, self.cpu_backstop)
    }

    /// The same limits with another heap.
    pub const fn with_heap_bytes(self, heap_bytes: usize) -> Result<Self, LimitsError> {
        Self::new(self.polls, heap_bytes, self.stack_bytes, self.cpu_backstop)
    }

    /// The same limits with another CPU backstop, or none.
    pub const fn with_cpu_backstop(mut self, cpu_backstop: Option<Duration>) -> Self {
        self.cpu_backstop = cpu_backstop;
        self
    }

    /// Interrupt polls allowed; one more ends the run as [`RunKind::StepLimit`].
    pub const fn polls(&self) -> u32 {
        self.polls
    }

    /// Requested bytes that may be live at once while code runs.
    pub const fn heap_bytes(&self) -> usize {
        self.heap_bytes
    }

    /// Bytes of C stack the engine may use.
    pub const fn stack_bytes(&self) -> usize {
        self.stack_bytes
    }

    /// Thread CPU time after which a run is stopped as [`RunKind::Backstop`]. Read only at
    /// polls, so it is a hint, not a bound.
    pub const fn cpu_backstop(&self) -> Option<Duration> {
        self.cpu_backstop
    }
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
    /// The run requested more live bytes than [`Limits::heap_bytes`] while code ran, or
    /// compiling left more than that.
    MemoryLimit,
    /// An uncaught `RangeError` with the engine's stack overflow message. A program can
    /// catch a real overflow or throw such an error itself, so this is a classification
    /// of an exception, and nothing may treat it differently from one.
    StackLimit,
    /// The result is not plain JSON data of the function's shape: it is refused, never
    /// rewritten.
    InvalidOutput,
    /// The input is larger than [`MAX_INPUT_BYTES`], not a JSON array, or names a
    /// function that cannot be a global name.
    ProgramInput,
    /// The thread CPU backstop stopped the run. It is read only at polls and is not a
    /// bound; host load can cause it, and so can a program that is slow between polls.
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
                "Return {state, effects, note} made of plain objects, arrays, strings, finite numbers, booleans, and null only, nested at most 64 deep, with no cycles."
            }
            Self::ProgramInput => {
                "The input is too large or malformed; this is the caller's limit, not the program's."
            }
            Self::Backstop => {
                "The step passed its CPU time backstop. Look for a built-in call over a huge array or string, which runs long between polls of the meter."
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
    /// Interrupt polls the program used.
    pub polls: u32,
    /// Interrupt polls the host's own work used, under [`HOST_POLLS`].
    pub host_polls: u32,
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
    /// The build that ran it; see [`build_id`].
    pub build: &'static str,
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
    /// Requested bytes those runtimes still hold. Requested bytes only: not the
    /// allocator's headers, the system allocator's rounding, or the engine's own boxes,
    /// so the process holds more. Exit on the process's measured footprint, not on this.
    pub bytes: u64,
}

#[cfg(test)]
mod tests;
