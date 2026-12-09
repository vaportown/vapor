//! One run in a fresh runtime, and a step as two runs.

use std::cell::Cell;
use std::ffi::CString;
use std::mem;
use std::rc::Rc;
use std::time::Duration;

use rquickjs::context::EvalOptions;
use rquickjs::context::intrinsic::{Eval, Json, MapSet, Promise, RegExp, RegExpCompiler};
use rquickjs::{Array, Context, Ctx, Function as JsFunction, Runtime, Value, qjs};
use sha2::{Digest, Sha256};

use crate::alloc::{CountingAllocator, HeapMeter};
use crate::{
    Function, LANGUAGE_ID, Limits, MAX_INPUT_BYTES, MAX_OUTPUT_BYTES, MAX_SOURCE_BYTES,
    ProgramError, Request, Retained, Run, RunKind, StepOutcome, classify,
};

const PRELUDE: &str = include_str!("prelude.js");
/// The file name errors in the program's own code carry.
const PROGRAM_FILE: &str = "program.js";

/// Reads the calling thread's CPU time, for the backstop.
pub type CpuClock = fn() -> Option<Duration>;

/// Runs programs, one fresh runtime per run, and counts the runtimes it never frees.
///
/// An engine is used from one thread. Each run's runtime is created inside
/// [`Engine::run_once`], so both runs of [`Engine::run_step`] measure their C stack from
/// the same native depth.
#[derive(Debug)]
pub struct Engine {
    limits: Limits,
    cpu_clock: CpuClock,
    retained: Retained,
    /// Test only: run without closing the stack-trace hook, to measure what closing it
    /// prevents.
    #[cfg(test)]
    pub(crate) open_stack_trace_hook: bool,
    /// Test only: give programs a global `tick()` that counts across runs, a real source
    /// of nondeterminism.
    #[cfg(test)]
    pub(crate) tick: bool,
}

impl Engine {
    /// An engine with these limits, reading the thread CPU clock for the backstop.
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            cpu_clock: vapor_os::process::thread_cpu_time,
            retained: Retained::default(),
            #[cfg(test)]
            open_stack_trace_hook: false,
            #[cfg(test)]
            tick: false,
        }
    }

    /// The same engine with another CPU clock: a test can make one run reach the
    /// backstop without spending the time.
    pub fn with_cpu_clock(mut self, clock: CpuClock) -> Self {
        self.cpu_clock = clock;
        self
    }

    /// The limits every run uses.
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Runtimes this engine has forgotten, and the requested bytes they keep. The owner
    /// of the process decides when that is enough to exit.
    pub fn retained(&self) -> Retained {
        self.retained
    }

    /// Runs the request twice, each time in a fresh runtime, and classifies the pair.
    pub fn run_step(&mut self, request: &Request<'_>) -> StepOutcome {
        // Both calls start from this frame, so both runtimes measure the C stack from
        // the same depth.
        let first = self.run_once(request);
        let second = self.run_once(request);
        StepOutcome {
            kind: classify(&first, &second),
            language: LANGUAGE_ID,
            runs: [first, second],
        }
    }

    /// Runs the request once in a fresh runtime, which is collected and then forgotten.
    #[inline(never)]
    pub fn run_once(&mut self, request: &Request<'_>) -> Run {
        if let Some(run) = refuse_before_running(request) {
            return run;
        }
        let heap = HeapMeter::new(self.limits.heap_bytes);
        let Ok(runtime) = Runtime::new_with_alloc(CountingAllocator::new(heap.clone())) else {
            return limit_run(
                RunKind::MemoryLimit,
                &heap,
                0,
                "the runtime could not start within the heap limit",
            );
        };
        runtime.set_max_stack_size(self.limits.stack_bytes);
        let gauge = Rc::new(Gauge::new(&self.limits, self.cpu_clock));
        let handler = gauge.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || handler.poll())));
        let context = match Context::custom::<(Eval, Json, RegExpCompiler, RegExp, MapSet, Promise)>(
            &runtime,
        ) {
            Ok(context) => context,
            Err(_) => {
                mem::forget(runtime);
                self.retain(&heap);
                return limit_run(
                    RunKind::MemoryLimit,
                    &heap,
                    0,
                    "the context could not start within the heap limit",
                );
            }
        };
        let hooks = TestHooks::of(self);
        let (finished, stack_base) = context.with(|ctx| execute(&ctx, request, &gauge, hooks));
        runtime.run_gc();
        // Never `JS_FreeRuntime`: a program can leave a runtime in a state where freeing
        // it fails an engine assertion and aborts the process. Process exit returns the
        // memory; `retained` tells the owner when to exit.
        mem::forget(context);
        mem::forget(runtime);
        self.retain(&heap);
        Run {
            stack_base,
            ..finish(finished, &gauge, &heap, &self.limits)
        }
    }

    fn retain(&mut self, heap: &HeapMeter) {
        self.retained.runtimes += 1;
        self.retained.bytes += heap.live() as u64;
    }
}

/// Refusals that need no runtime: the source or input is past its limit or malformed.
fn refuse_before_running(request: &Request<'_>) -> Option<Run> {
    if request.source.len() > MAX_SOURCE_BYTES {
        let message = format!(
            "the program is {} bytes; the limit is {MAX_SOURCE_BYTES}",
            request.source.len()
        );
        return Some(error_run(RunKind::Syntax, message));
    }
    let name = request.function.name();
    if !is_identifier(name) {
        return Some(error_run(
            RunKind::ProgramInput,
            format!("{name:?} is not a function name a program can declare"),
        ));
    }
    if request.input.len() > MAX_INPUT_BYTES {
        let message = format!(
            "the input is {} bytes; the limit is {MAX_INPUT_BYTES}",
            request.input.len()
        );
        return Some(error_run(RunKind::ProgramInput, message));
    }
    match serde_json::from_str::<serde_json::Value>(request.input) {
        Ok(serde_json::Value::Array(_)) => None,
        _ => Some(error_run(
            RunKind::ProgramInput,
            "the input is not a JSON array of arguments".to_owned(),
        )),
    }
}

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

fn error_run(kind: RunKind, message: String) -> Run {
    Run {
        kind,
        output: None,
        output_sha256: None,
        error: Some(ProgramError {
            message,
            line: None,
            column: None,
            stack: String::new(),
        }),
        polls: 0,
        peak_bytes: 0,
        retained_bytes: 0,
        stack_base: 0,
    }
}

fn limit_run(kind: RunKind, heap: &HeapMeter, polls: u32, message: &str) -> Run {
    Run {
        polls,
        peak_bytes: heap.peak(),
        retained_bytes: heap.live(),
        ..error_run(kind, message.to_owned())
    }
}

/// The interrupt handler's state: the meter and the CPU backstop.
struct Gauge {
    limit: u32,
    cpu_limit: Option<Duration>,
    clock: CpuClock,
    armed: Cell<bool>,
    polls: Cell<u32>,
    cpu_start: Cell<Option<Duration>>,
    over_limit: Cell<bool>,
    backstop: Cell<bool>,
}

impl Gauge {
    fn new(limits: &Limits, clock: CpuClock) -> Self {
        Self {
            limit: limits.polls,
            cpu_limit: limits.cpu_backstop,
            clock,
            armed: Cell::new(false),
            polls: Cell::new(0),
            cpu_start: Cell::new(None),
            over_limit: Cell::new(false),
            backstop: Cell::new(false),
        }
    }

    /// Starts counting: the prelude's polls are not the program's.
    fn arm(&self) {
        if self.cpu_limit.is_some() {
            self.cpu_start.set((self.clock)());
        }
        self.armed.set(true);
    }

    /// Stops counting, so the host can read an error after a limit fired.
    fn disarm(&self) {
        self.armed.set(false);
    }

    fn fired(&self) -> bool {
        self.over_limit.get() || self.backstop.get()
    }

    /// Called by QuickJS at each poll; `true` raises an uncatchable error. Once a limit
    /// fires it keeps firing, so a program cannot catch it and go on.
    fn poll(&self) -> bool {
        if !self.armed.get() {
            return false;
        }
        if self.fired() {
            return true;
        }
        let polls = self.polls.get() + 1;
        self.polls.set(polls);
        if polls > self.limit {
            self.over_limit.set(true);
            return true;
        }
        if let (Some(limit), Some(start)) = (self.cpu_limit, self.cpu_start.get())
            && let Some(now) = (self.clock)()
            && now.saturating_sub(start) > limit
        {
            self.backstop.set(true);
            return true;
        }
        false
    }
}

/// What the run produced inside the context, before limits are applied.
enum Finished {
    Output(String),
    Failed(RunKind, ProgramError),
}

/// Switches only tests can turn on; empty in every other build.
#[derive(Clone, Copy, Default)]
struct TestHooks {
    #[cfg(test)]
    open_stack_trace_hook: bool,
    #[cfg(test)]
    tick: bool,
}

impl TestHooks {
    fn of(_engine: &Engine) -> Self {
        Self {
            #[cfg(test)]
            open_stack_trace_hook: _engine.open_stack_trace_hook,
            #[cfg(test)]
            tick: _engine.tick,
        }
    }
}

fn execute(
    ctx: &Ctx<'_>,
    request: &Request<'_>,
    gauge: &Gauge,
    hooks: TestHooks,
) -> (Finished, usize) {
    let stack_base = mark_stack_top(ctx);
    (run_in_context(ctx, request, gauge, hooks), stack_base)
}

fn run_in_context<'js>(
    ctx: &Ctx<'js>,
    request: &Request<'_>,
    gauge: &Gauge,
    hooks: TestHooks,
) -> Finished {
    let tools = match load_prelude(ctx, hooks) {
        Ok(tools) => tools,
        Err(message) => return Finished::Failed(RunKind::Exception, plain_error(message)),
    };
    #[cfg(test)]
    if hooks.tick {
        install_tick(ctx);
    }
    gauge.arm();

    if let Err(error) = compile_and_run(ctx, request.source) {
        return failure(ctx, gauge, &tools, error);
    }
    let result = match tools
        .invoke
        .call::<_, Value>((request.function.name(), request.input))
    {
        Ok(value) => value,
        Err(_) => return failure(ctx, gauge, &tools, Phase::Call),
    };
    let serialized = match tools.serialize.call::<_, Value>((result,)) {
        Ok(value) => value,
        Err(_) => return failure(ctx, gauge, &tools, Phase::Call),
    };
    if let Some(text) = serialized.as_string() {
        return match text.to_string() {
            Ok(text) => check_shape(request.function, text),
            Err(_) => Finished::Failed(
                RunKind::InvalidOutput,
                plain_error("the result is not valid UTF-8 text".to_owned()),
            ),
        };
    }
    let reason = serialized
        .as_array()
        .and_then(|a| a.get::<String>(0).ok())
        .unwrap_or_else(|| "the result is undefined".to_owned());
    Finished::Failed(RunKind::InvalidOutput, plain_error(reason))
}

/// Sets the runtime's stack top to this frame and returns its address, so the C stack
/// limit is measured from the same depth in every run.
#[inline(never)]
fn mark_stack_top(ctx: &Ctx<'_>) -> usize {
    let marker = 0u8;
    // SAFETY: the context's runtime is live and locked by `Context::with`.
    unsafe { qjs::JS_UpdateStackTop(qjs::JS_GetRuntime(ctx.as_raw().as_ptr())) };
    std::ptr::addr_of!(marker) as usize
}

struct Tools<'js> {
    invoke: JsFunction<'js>,
    serialize: JsFunction<'js>,
    describe: JsFunction<'js>,
}

fn load_prelude<'js>(ctx: &Ctx<'js>, _hooks: TestHooks) -> Result<Tools<'js>, String> {
    let mut options = EvalOptions::default();
    options.global = true;
    options.strict = true;
    options.filename = Some("prelude.js".to_owned());
    #[cfg(test)]
    let source = if _hooks.open_stack_trace_hook {
        let open = PRELUDE.replace(
            "delete Error[name];\n    defineProperty",
            "if (false) defineProperty",
        );
        assert_ne!(open, PRELUDE, "the prelude's stack-trace lines moved");
        open
    } else {
        PRELUDE.to_owned()
    };
    #[cfg(not(test))]
    let source = PRELUDE;
    let tools: Array = ctx.eval_with_options(source, options).map_err(|e| {
        let detail = ctx
            .catch()
            .into_exception()
            .map(|x| {
                format!(
                    "{} {}",
                    x.message().unwrap_or_default(),
                    x.stack().unwrap_or_default()
                )
            })
            .unwrap_or_default();
        format!("the prelude failed to load: {e} {detail}")
    })?;
    let get = |i: usize| -> Result<JsFunction<'js>, String> {
        tools
            .get(i)
            .map_err(|e| format!("the prelude returned no function {i}: {e}"))
    };
    Ok(Tools {
        invoke: get(0)?,
        serialize: get(1)?,
        describe: get(2)?,
    })
}

/// Where a run failed with a thrown value.
enum Phase {
    Compile,
    Call,
}

/// Compiles the source as a script, then runs its top level. A compile failure is a
/// syntax error; anything thrown after that is the program's exception.
fn compile_and_run(ctx: &Ctx<'_>, source: &str) -> Result<(), Phase> {
    let mut text = Vec::with_capacity(source.len() + 1);
    text.extend_from_slice(source.as_bytes());
    text.push(0);
    let file = CString::new(PROGRAM_FILE).expect("the file name has no NUL byte");
    let raw = ctx.as_raw().as_ptr();
    let flags = (qjs::JS_EVAL_TYPE_GLOBAL | qjs::JS_EVAL_FLAG_COMPILE_ONLY) as i32;
    // SAFETY: `text` is NUL-terminated past `source.len()` bytes, as QuickJS requires, and
    // the context is live and locked by `Context::with`.
    let compiled = unsafe {
        qjs::JS_Eval(
            raw,
            text.as_ptr().cast(),
            source.len() as _,
            file.as_ptr(),
            flags,
        )
    };
    // SAFETY: `compiled` is a value this context just returned.
    if unsafe { qjs::JS_IsException(compiled) } {
        return Err(Phase::Compile);
    }
    // SAFETY: `JS_EvalFunction` takes ownership of the compiled function.
    let value = unsafe { qjs::JS_EvalFunction(raw, compiled) };
    // SAFETY: `value` is owned here; wrapping it frees it when dropped.
    let failed = unsafe { qjs::JS_IsException(value) };
    if !failed {
        // SAFETY: `value` is an owned, live value of this context.
        drop(unsafe { Value::from_raw(ctx.clone(), value) });
    }
    if failed { Err(Phase::Call) } else { Ok(()) }
}

fn failure<'js>(ctx: &Ctx<'js>, gauge: &Gauge, tools: &Tools<'js>, phase: Phase) -> Finished {
    let thrown = ctx.catch();
    // Reading the error runs prelude code only, so the meter is not needed for it, and
    // after a limit fires the sticky interrupt would stop it.
    gauge.disarm();
    let described = tools
        .describe
        .call::<_, Array>((thrown,))
        .ok()
        .and_then(|parts| {
            Some((
                parts.get::<String>(0).ok()?,
                parts.get::<String>(1).ok()?,
                parts.get::<String>(2).ok()?,
            ))
        });
    let _ = ctx.catch();
    let (name, message, stack) = described.unwrap_or_default();
    let kind = match phase {
        Phase::Compile => RunKind::Syntax,
        Phase::Call if name == "RangeError" && message == "Maximum call stack size exceeded" => {
            RunKind::StackLimit
        }
        Phase::Call => RunKind::Exception,
    };
    let message = match (name.is_empty(), message.is_empty()) {
        (_, true) => "the program failed without a message".to_owned(),
        (true, false) => message,
        (false, false) => format!("{name}: {message}"),
    };
    let (line, column, stack) = program_frames(&stack);
    Finished::Failed(
        kind,
        ProgramError {
            message,
            line,
            column,
            stack,
        },
    )
}

/// The frames of a stack that are inside the program, and the first one's position.
fn program_frames(stack: &str) -> (Option<u32>, Option<u32>, String) {
    let frames: Vec<&str> = stack
        .lines()
        .map(str::trim)
        .filter(|line| line.contains(PROGRAM_FILE))
        .collect();
    let position = frames.first().and_then(|frame| {
        let at = frame.rfind(PROGRAM_FILE)? + PROGRAM_FILE.len();
        let rest = frame[at..].strip_prefix(':')?;
        let rest = rest.trim_end_matches(')');
        let mut parts = rest.split(':');
        let line = parts.next()?.parse().ok()?;
        let column = parts.next().and_then(|c| c.parse().ok());
        Some((line, column))
    });
    (
        position.map(|p| p.0),
        position.and_then(|p| p.1),
        frames.join("\n"),
    )
}

fn plain_error(message: String) -> ProgramError {
    ProgramError {
        message,
        line: None,
        column: None,
        stack: String::new(),
    }
}

/// Checks the serialized result against what the function must return.
fn check_shape(function: Function<'_>, text: String) -> Finished {
    if text.len() > MAX_OUTPUT_BYTES {
        let message = format!(
            "the result is {} bytes; the limit is {MAX_OUTPUT_BYTES}",
            text.len()
        );
        return Finished::Failed(RunKind::InvalidOutput, plain_error(message));
    }
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(e) => {
            return Finished::Failed(
                RunKind::InvalidOutput,
                plain_error(format!("the result does not read back as JSON: {e}")),
            );
        }
    };
    match shape_problem(function, &value) {
        Some(problem) => Finished::Failed(RunKind::InvalidOutput, plain_error(problem)),
        None => Finished::Output(text),
    }
}

fn shape_problem(function: Function<'_>, value: &serde_json::Value) -> Option<String> {
    use serde_json::Value as J;
    match function {
        Function::Step => {
            let J::Object(fields) = value else {
                return Some("step must return an object {state, effects, note}".to_owned());
            };
            if let Some(key) = fields
                .keys()
                .find(|k| !matches!(k.as_str(), "state" | "effects" | "note"))
            {
                return Some(format!(
                    "step returned the key {key:?}; only state, effects, and note are read"
                ));
            }
            if !matches!(fields.get("state"), Some(J::Object(_))) {
                return Some("step must return state as an object".to_owned());
            }
            match fields.get("effects") {
                Some(J::Array(effects)) if effects.iter().all(J::is_object) => {}
                _ => return Some("step must return effects as an array of objects".to_owned()),
            }
            if !matches!(fields.get("note"), None | Some(J::String(_))) {
                return Some("step must return note as a string".to_owned());
            }
            None
        }
        Function::Check(name) => match value {
            J::String(s) if matches!(s.as_str(), "allow" | "defer" | "deny") => None,
            _ => Some(format!(
                "{name} must return \"allow\", \"defer\", or \"deny\""
            )),
        },
        Function::Migrate => match value {
            J::Object(_) => None,
            _ => Some("migrate must return the new state as an object".to_owned()),
        },
    }
}

/// Applies the deciding limits, which win over whatever the run reported.
fn finish(finished: Finished, gauge: &Gauge, heap: &HeapMeter, limits: &Limits) -> Run {
    let polls = gauge.polls.get();
    let base = Run {
        kind: RunKind::Ok,
        output: None,
        output_sha256: None,
        error: None,
        polls,
        peak_bytes: heap.peak(),
        retained_bytes: heap.live(),
        stack_base: 0,
    };
    let limit = if gauge.backstop.get() {
        Some((
            RunKind::Backstop,
            "the step passed its CPU time backstop".to_owned(),
        ))
    } else if gauge.over_limit.get() {
        Some((
            RunKind::StepLimit,
            format!(
                "the step needed more than {} polls of the meter",
                limits.polls
            ),
        ))
    } else if heap.refused() {
        Some((
            RunKind::MemoryLimit,
            format!(
                "the step requested more than {} bytes of heap",
                limits.heap_bytes
            ),
        ))
    } else {
        None
    };
    match (limit, finished) {
        (Some((kind, message)), finished) => {
            // Keep where the program was when the limit fired.
            let (line, column, stack) = match finished {
                Finished::Failed(_, e) => (e.line, e.column, e.stack),
                Finished::Output(_) => (None, None, String::new()),
            };
            Run {
                kind,
                error: Some(ProgramError {
                    message,
                    line,
                    column,
                    stack,
                }),
                ..base
            }
        }
        (None, Finished::Output(text)) => Run {
            output_sha256: Some(hex(&Sha256::digest(text.as_bytes()))),
            output: Some(text),
            ..base
        },
        (None, Finished::Failed(kind, error)) => Run {
            kind,
            error: Some(error),
            ..base
        },
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
fn install_tick(ctx: &Ctx<'_>) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static TICKS: AtomicU32 = AtomicU32::new(0);
    let tick = JsFunction::new(ctx.clone(), || TICKS.fetch_add(1, Ordering::Relaxed))
        .expect("tick is created");
    ctx.globals().set("tick", tick).expect("tick is set");
}
