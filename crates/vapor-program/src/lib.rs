// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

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
//!   needs more than [`Limits::polls`] polls ends as [`RunKind::StepLimit`]. The
//!   built-ins whose work grows with an operand's length are replaced by the prelude
//!   with wrappers that charge the meter for that work before the call (or, where only
//!   the result says, just after it), so a call too long for what is left ends at the
//!   step limit before the built-in starts. The charge is a pure function of the
//!   operands ([`Run::charged`]); `docs/programs.md` lists the rates.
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
//! It does not bound CPU or wall time. One poll comes about every 10,000 steps (loop
//! iterations and calls) whatever each step costs. The charged built-ins keep their
//! work in step with the meter, but operators and syntax over long values (comparisons,
//! `Map` and `Set` keys, property keys, `ToNumber` of strings, spread, long prototype
//! chains), straight-line code in a loop body, the work a built-in does before a charge
//! that follows its result, garbage collection, and, until the static check refuses
//! `BigInt` literals, `BigInt` arithmetic still run natively between two polls. They are
//! bounded only by the worker's wall-clock kill, not by the meter or the heap (strings
//! reach the engine's length cap as ropes); one poll interval of some takes seconds to
//! minutes on long operands, and `docs/programs.md` gives the figures. The thread's CPU time is read at every poll as a backstop: a run
//! that passes it ends as [`RunKind::Backstop`], which is never compared with another
//! run. The backstop is a hint, not a bound. The bound belongs to the process that runs
//! the engine: an external kill at a wall deadline and the operating system's CPU limit
//! on that process. There is no wall clock in this crate.
//!
//! # Determinism, and what depends on the build
//!
//! For one build ([`build_id`]: engine version, target, this crate's Rust profile, the C
//! compiler, and a fingerprint of how deep native recursion goes), the same program and input give the same
//! poll count, peak bytes, kind, and output every time. Stack depth is per build and per
//! target: the engine raises a stack overflow as an ordinary `RangeError`, so a program
//! can catch it and observe how deep it got, and [`RunKind::StackLimit`] is only a
//! classification of an uncaught error by its engine message, which a program can also
//! throw itself. The workspace builds the engine at one pinned optimisation level
//! ([`ENGINE_OPT_LEVEL`]) in every profile, and a repository check refuses any other
//! profile setting for it; the id does not rely on that pin alone.
//!
//! # Where the engine may run
//!
//! The engine is not assumed memory-safe when an allocation is refused while compiling,
//! so refusal is never armed there: the prelude and the program are compiled with the
//! allocator counting but not refusing, and a run whose count after compiling is past
//! the heap limit ends as [`RunKind::MemoryLimit`] without running. Refusal is armed only
//! while code runs.
//!
//! Capping the source does not bound what compiling needs: regular expressions with a
//! large compiled size are compiled with the program, and a full-size source of them can
//! need hundreds of megabytes. So compiling has a hard ceiling,
//! [`Limits::compile_ceiling_bytes`], above the heap: a request past it **ends the
//! process** (one line on stderr, then an abort), because refusing it is the unsafe case.
//! A worker ended this way has crashed and is charged as a crash. The worker's
//! operating-system memory limit must sit at or above [`Limits::worker_memory_floor`]
//! (twice the ceiling plus what runtimes already retained), so the
//! system never refuses an allocation inside the compiler first, and its core-dump limit
//! must be zero, so a deliberate abort never writes program state to disk. Ordinary
//! programs need
//! far less: the largest compile measured for an ordinary 64 KiB source is about 14.5 MB
//! (see [`MIN_COMPILE_CEILING_BYTES`]), well under the default ceiling of 64 MiB.
//!
//! The engine is meant to run only inside the confined worker, never in the daemon; a
//! repository check fails if any other crate depends on this one.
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

/// The language id a definition pins: the contract (`js2`: the script shape, the
/// prelude with its operand-length charges, and the JSON boundary) and the engine
/// version that runs it.
pub const LANGUAGE_ID: &str = "js2/quickjs-ng-0.18.0";

/// Language ids this crate once named and never accepted: `js1` ran without
/// operand-length charges and was replaced before any program was saved under it.
pub const RETIRED_LANGUAGE_IDS: &[&str] = &["js1/quickjs-ng-0.18.0"];

/// Every language id with the SHA-256 of the prelude it runs, oldest first. The prelude
/// is part of the contract (its line numbers even show in error stacks, and its charges
/// decide poll counts), so a prelude edit needs a new language id appended here; a test
/// fails otherwise.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const PRELUDES: &[(&str, &str)] = &[(
    LANGUAGE_ID,
    "037e7e46e84c658b6d3d37cd760677a8090b64c90dbc820432ffe646406c9693",
)];

/// Whether this build runs programs written for `id`: exactly [`LANGUAGE_ID`]. Every
/// other id is refused, the retired ones included. Nothing calls it yet: the worker
/// that runs the engine must check a program's id when it is saved, when it is loaded,
/// and when a step is replayed.
pub fn accepts_language(id: &str) -> bool {
    id == LANGUAGE_ID
}

/// The optimisation level the workspace builds the engine's C sources at, in every
/// profile. Stack depth, and so where a deep recursion overflows, depends on it. The
/// build id does not trust this constant; see [`build_id`].
pub const ENGINE_OPT_LEVEL: &str = "z";

/// The build a run's numbers belong to. Polls, peaks, and outputs are compared only
/// within one build. It names:
///
/// - the engine version and the target;
/// - this crate's Rust optimisation level, read from the build, and whether debug
///   assertions are on: Rust frames of this crate and the engine's bindings sit between
///   the stack top and the program, so they change how deep a program can go;
/// - `cc-`: a hash of the C compiler as this crate's build script finds it; see
///   [`engine_c_compiler`];
/// - `stack-`: a hash of how deep seven native recursion paths get before their stack
///   overflow is caught, under [`Limits::PRODUCTION`]; see [`stack_depths`].
///
/// The engine's own optimisation level cannot be read by another crate's build, so the
/// id carries what it decides instead, and a repository check refuses any profile
/// override for the engine's binding crate. The fingerprint samples paths: it does not
/// prove that every path recurses equally deep in two builds with the same id. Replay
/// across hosts compares ids, and a mismatch means "re-run the step; do not trust the
/// recorded one".
///
/// The probe runs once per process, on the first thread that asks, with the production
/// stack limit whatever the engine's own limits say: that thread needs more than about
/// 256 KiB of stack plus its own frames.
pub fn build_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        let depths: String = stack_depths()
            .iter()
            .map(|(path, depth)| format!("{path}={depth};"))
            .collect();
        format!(
            "quickjs-ng-0.18.0/{}/{}/cc-{}/stack-{}",
            vapor_os::process::target(),
            rust_profile(),
            engine_c_compiler(),
            short_hash(&depths)
        )
    })
}

/// The depth, in the program's own calls or nesting levels, that each recursion path the
/// build id samples reaches before its stack overflow is caught: a plain call, a callback
/// through `Array.prototype.map`, a getter, a constructor, a to-string coercion,
/// `JSON.parse` nesting, and regular expression nesting. Measured once per process.
pub fn stack_depths() -> &'static [(&'static str, u64)] {
    static DEPTHS: std::sync::OnceLock<Vec<(&'static str, u64)>> = std::sync::OnceLock::new();
    DEPTHS.get_or_init(|| {
        engine::STACK_PATHS
            .into_iter()
            .map(|(path, _)| path)
            .zip(engine::stack_depths())
            .collect()
    })
}

/// A hash of the C compiler as this crate's build script found it, by asking the `cc`
/// crate the engine's C is built with: the compiler, its `--version` line, its flags and
/// its environment. Only the hash is built in; the values themselves never reach the
/// binary.
pub fn engine_c_compiler() -> &'static str {
    CC_HASH
}

const CC_HASH: &str = env!("VAPOR_PROGRAM_CC_HASH");
const _: () = assert!(
    is_hex12(CC_HASH),
    "the build script passes a 12-character hash only"
);

const fn is_hex12(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 12 {
        return false;
    }
    let mut i = 0;
    while i < bytes.len() {
        if !matches!(bytes[i], b'0'..=b'9' | b'a'..=b'f') {
            return false;
        }
        i += 1;
    }
    true
}

fn short_hash(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes())[..6]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// This crate's Rust optimisation level and debug-assertion setting, as built.
fn rust_profile() -> String {
    format!(
        "rust-opt-{}{}",
        env!("VAPOR_PROGRAM_OPT_LEVEL"),
        if cfg!(debug_assertions) {
            "-debug-assertions"
        } else {
            ""
        }
    )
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
/// The smallest heap [`Limits::new`] accepts. Most full-size programs compile well within
/// it, but not every shape: the largest measured compile of an ordinary 64 KiB source is
/// about 14.5 MB (see [`MIN_COMPILE_CEILING_BYTES`]), and such a program ends as
/// [`RunKind::MemoryLimit`] under this floor. [`Limits::PRODUCTION`] holds every measured
/// shape.
pub const MIN_HEAP_BYTES: usize = 8 * 1024 * 1024;
/// The largest heap [`Limits::new`] accepts.
pub const MAX_HEAP_BYTES: usize = 1024 * 1024 * 1024;
/// The smallest C stack [`Limits::new`] accepts.
pub const MIN_STACK_BYTES: usize = 64 * 1024;
/// The largest C stack [`Limits::new`] accepts. The thread that runs the engine must
/// have this much stack, and more for its own frames.
pub const MAX_STACK_BYTES: usize = 1024 * 1024;

/// The smallest compile ceiling [`Limits::with_compile_ceiling_bytes`] accepts: more than
/// twice the largest compile measured for an ordinary full-size source. Measured peaks for
/// 64 KiB of one shape repeated: about 14.5 MB for a short case-insensitive Unicode
/// character-class regular expression, 14.1 MB for curried arrow functions sixteen deep
/// (`a=>b=>...=>0;`), 8.31 MB for nested arrow functions, 6.71 MB for classes with
/// fields, 5.9 MB for classes with methods, and 2 MB or less for functions, literals,
/// blocks, and plain regular expressions. Regular expressions with a large compiled size
/// (Unicode property classes, above all properties of strings under the `v` flag) can
/// need far more: tens to hundreds of megabytes for a full-size source of them.
pub const MIN_COMPILE_CEILING_BYTES: usize = 32 * 1024 * 1024;
/// The compile ceiling [`Limits::new`] sets: this, or twice the heap if that is larger.
pub const DEFAULT_COMPILE_CEILING_BYTES: usize = 64 * 1024 * 1024;
/// The largest compile ceiling accepted: twice [`MAX_HEAP_BYTES`].
pub const MAX_COMPILE_CEILING_BYTES: usize = 2 * MAX_HEAP_BYTES;
/// The factor [`Limits::worker_memory_floor`] applies to requested bytes. An
/// operating-system limit counts real memory, which runs above requested bytes: the
/// allocator's headers and rounding, and the process's own code and threads. Measured
/// compiles took 1.15 times (large blocks) to 1.6 times (small blocks) their requested
/// bytes.
pub const WORKER_MEMORY_FACTOR: u64 = 2;

/// The limits for one run, validated by [`Limits::new`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    heap_bytes: usize,
    cpu_backstop: Option<Duration>,
    polls: u32,
    compile_ceiling_bytes: usize,
    stack_bytes: usize,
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
    /// Compile ceiling outside
    /// [`MIN_COMPILE_CEILING_BYTES`]..=[`MAX_COMPILE_CEILING_BYTES`], or not above the
    /// heap.
    CompileCeiling,
}

impl fmt::Display for LimitsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Polls => "the meter must be 10 to 100,000 polls",
            Self::HeapBytes => "the heap must be 8 MiB to 1 GiB",
            Self::StackBytes => "the stack must be 64 KiB to 1 MiB",
            Self::CompileCeiling => {
                "the compile ceiling must be 32 MiB to 2 GiB and above the heap"
            }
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
        let compile_ceiling_bytes = if heap_bytes > DEFAULT_COMPILE_CEILING_BYTES / 2 {
            heap_bytes * 2
        } else {
            DEFAULT_COMPILE_CEILING_BYTES
        };
        Ok(Self {
            polls,
            heap_bytes,
            stack_bytes,
            compile_ceiling_bytes,
            cpu_backstop,
        })
    }

    /// The same limits with another compile ceiling: the most bytes the engine may hold
    /// while refusal is unarmed (creating the runtime, loading the prelude, compiling).
    /// Past it the process ends; see [`Limits::compile_ceiling_bytes`].
    pub const fn with_compile_ceiling_bytes(
        mut self,
        compile_ceiling_bytes: usize,
    ) -> Result<Self, LimitsError> {
        if compile_ceiling_bytes < MIN_COMPILE_CEILING_BYTES
            || compile_ceiling_bytes > MAX_COMPILE_CEILING_BYTES
            || compile_ceiling_bytes <= self.heap_bytes
        {
            return Err(LimitsError::CompileCeiling);
        }
        self.compile_ceiling_bytes = compile_ceiling_bytes;
        Ok(self)
    }

    /// The same limits with another meter.
    pub const fn with_polls(self, polls: u32) -> Result<Self, LimitsError> {
        Self::new(polls, self.heap_bytes, self.stack_bytes, self.cpu_backstop)
    }

    /// The same limits with another heap, and the compile ceiling [`Limits::new`] sets
    /// for it.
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

    /// Requested bytes the engine may hold while refusal is unarmed. Refusing an
    /// allocation there is not safe, so a request past this ends the process: it writes
    /// one line to stderr and aborts. A worker ended this way has crashed, and its owner
    /// counts it as a crash.
    pub const fn compile_ceiling_bytes(&self) -> usize {
        self.compile_ceiling_bytes
    }

    /// The smallest operating-system memory limit the worker that runs the engine may
    /// have: [`WORKER_MEMORY_FACTOR`] times the compile ceiling plus the bytes runtimes
    /// already retained. Below it the system could refuse an allocation inside the
    /// compiler before the ceiling ends the process, which is the unsafe case the ceiling
    /// exists to prevent. The worker also sets its core-dump limit to zero, so a
    /// deliberate abort never writes the program's state to disk.
    pub const fn worker_memory_floor(&self, retained: Retained) -> u64 {
        WORKER_MEMORY_FACTOR * (self.compile_ceiling_bytes as u64 + retained.bytes)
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
    /// Steps of the meter the prelude's wrappers charged for the length of built-ins'
    /// operands, included in `polls` (about 10,000 steps make a poll). A charge that a
    /// limit cut short counts whole.
    pub charged: u64,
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
mod engine_probe;
#[cfg(test)]
mod tests;
