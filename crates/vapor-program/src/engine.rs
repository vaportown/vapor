// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One run in a fresh runtime, and a step as two runs.

use std::cell::Cell;
use std::ffi::CString;
use std::mem;
use std::rc::Rc;
use std::time::Duration;

use rquickjs::context::intrinsic::{Eval, Json, MapSet, Promise, RegExp, RegExpCompiler};
use rquickjs::function::This;
use rquickjs::{Array, Context, Ctx, Function as JsFunction, Runtime, Value, qjs};
use sha2::{Digest, Sha256};

use crate::alloc::{CountingAllocator, HeapMeter};
use crate::{
    Function, HOST_POLLS, LANGUAGE_ID, Limits, MAX_INPUT_BYTES, MAX_OUTPUT_BYTES, MAX_SOURCE_BYTES,
    ProgramError, Request, Retained, Run, RunKind, StepOutcome, build_id, classify,
};

pub(crate) const PRELUDE: &str = include_str!("prelude.js");
/// The file name errors in the prelude carry.
const PRELUDE_FILE: &str = "prelude.js";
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
    /// The allowlist test only: give programs a global `wrapperKind(f)` that says whether
    /// `f` is one of the prelude's wrappers or an original it replaced.
    wrapper_probe: bool,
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
            wrapper_probe: false,
        }
    }

    /// For the allowlist test only, never for a person's program: the same engine, with a
    /// global `wrapperKind(f)` that returns `"wrapped"` for each of the prelude's
    /// wrappers, `"original"` for each built-in it replaced, and `""` otherwise, and a
    /// global `charged()` that returns the steps charged so far. The allowlist walk marks
    /// every wrapper by identity with the first, and the charge tests read the second.
    /// Only built with the test-only `wrapper-probe` feature, which the crate's own tests
    /// turn on.
    #[cfg(feature = "wrapper-probe")]
    #[doc(hidden)]
    pub fn with_wrapper_probe(mut self) -> Self {
        self.wrapper_probe = true;
        self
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

    /// Runtimes this engine has forgotten, and the requested bytes they keep. Requested
    /// bytes understate what the process holds; its owner exits on the process's
    /// measured footprint.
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
            build: build_id(),
            runs: [first, second],
        }
    }

    /// Runs the request once in a fresh runtime, which is collected and then forgotten.
    #[inline(never)]
    pub fn run_once(&mut self, request: &Request<'_>) -> Run {
        if let Some(run) = refuse_before_running(request) {
            return run;
        }
        // Refusal stays unarmed until code runs: creating the runtime and context and
        // compiling only count.
        let heap = HeapMeter::new(
            self.limits.heap_bytes(),
            self.limits.compile_ceiling_bytes(),
        );
        let Ok(runtime) = Runtime::new_with_alloc(CountingAllocator::new(heap.clone())) else {
            return limit_run(
                RunKind::MemoryLimit,
                &heap,
                "the runtime could not start: the system refused memory",
            );
        };
        runtime.set_max_stack_size(self.limits.stack_bytes());
        let gauge = Rc::new(Gauge::new(&self.limits, self.cpu_clock, heap.clone()));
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
                    "the context could not start: the system refused memory",
                );
            }
        };
        let hooks = TestHooks::of(self);
        let (finished, stack_base) =
            context.with(|ctx| execute(&ctx, request, &gauge, &heap, hooks, self.wrapper_probe));
        // Collecting frees only; no code runs, so nothing needs refusing.
        heap.arm(false);
        runtime.run_gc();
        // Never `JS_FreeRuntime`: a program can leave a runtime in a state where freeing
        // it fails an engine assertion and aborts the process. Process exit returns the
        // memory; `retained` tells the owner how many runtimes are held.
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

/// The native recursion paths the build id samples, each a step body that leaves in `d`
/// how deep it got before its stack overflow was caught: a plain arrow call, a callback
/// through `Array.prototype.map`, a getter, a constructor, a to-string coercion, and, by
/// doubling then bisection, the deepest nesting `JSON.parse` and the regular expression compiler
/// accept. Each runs as its own program, exactly as a program would write it.
pub(crate) const STACK_PATHS: [(&str, &str); 7] = [
    (
        "plain",
        "let d = 0; const f = () => { d++; f(); }; try { f(); } catch (e) {}",
    ),
    (
        "map",
        "let d = 0; const f = () => { d++; [0].map(f); }; try { f(); } catch (e) {}",
    ),
    (
        "getter",
        "let d = 0; const o = { get x() { d++; return o.x; } }; try { o.x; } catch (e) {}",
    ),
    (
        "constructor",
        "let d = 0; class C { constructor() { d++; new C(); } } try { new C(); } catch (e) {}",
    ),
    (
        "coercion",
        "let d = 0; const o = { toString() { d++; return `${o}`; } }; try { `${o}`; } catch (e) {}",
    ),
    (
        "json",
        "let d = 0; const ok = (n) => { try { JSON.parse('['.repeat(n) + ']'.repeat(n)); return true; } catch (e) { return false; } }; \
      let hi = 1; while (hi < 65536 && ok(hi)) { d = hi; hi *= 2; } while (d < hi) { const mid = (d + hi + 1) >> 1; if (ok(mid)) d = mid; else hi = mid - 1; }",
    ),
    (
        "regexp",
        "let d = 0; const ok = (n) => { try { new RegExp('(?:'.repeat(n) + 'a' + ')'.repeat(n)); return true; } catch (e) { return false; } }; \
      let hi = 1; while (hi < 65536 && ok(hi)) { d = hi; hi *= 2; } while (d < hi) { const mid = (d + hi + 1) >> 1; if (ok(mid)) d = mid; else hi = mid - 1; }",
    ),
];

/// How deep each of [`STACK_PATHS`] gets under the production limits in this build:
/// what the engine's optimisation level, its C compiler, and the Rust frames below the
/// program decide together. Their runtimes are forgotten like any other, but belong to
/// no engine, so no [`crate::Retained`] counts them.
pub(crate) fn stack_depths() -> [u64; 7] {
    let limits = Limits::PRODUCTION.with_cpu_backstop(None);
    let mut engine = Engine::new(limits);
    STACK_PATHS.map(|(path, body)| {
        let source =
            format!("function step(s) {{ {body} return {{ state: {{ d }}, effects: [] }}; }}");
        let run = engine.run_once(&Request {
            source: &source,
            function: crate::Function::Step,
            input: "[{},{},{}]",
        });
        run.output
            .as_deref()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
            .and_then(|value| value["state"]["d"].as_u64())
            .unwrap_or_else(|| panic!("the {path} probe returns its depth: {:?}", run.summary()))
    })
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
        host_polls: 0,
        charged: 0,
        peak_bytes: 0,
        retained_bytes: 0,
        stack_base: 0,
    }
}

fn limit_run(kind: RunKind, heap: &HeapMeter, message: &str) -> Run {
    Run {
        peak_bytes: heap.peak(),
        retained_bytes: heap.live(),
        ..error_run(kind, message.to_owned())
    }
}

/// Whose work the engine is doing when it polls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The prelude's own code: loading, describing an error, writing the result.
    Host,
    /// The program's code, and anything it calls.
    Program,
}

/// The interrupt handler's state: the program's meter, the host's budget, and the CPU
/// backstop. It is never switched off: every poll reads the backstop, and once any limit
/// fires every later poll stops the run again.
struct Gauge {
    host_over: Cell<bool>,
    backstop: Cell<bool>,
    polls: Cell<u32>,
    cpu_limit: Option<Duration>,
    host_polls: Cell<u32>,
    heap: Rc<HeapMeter>,
    clock: CpuClock,
    mode: Cell<Mode>,
    limit: u32,
    memory_stop: Cell<bool>,
    cpu_start: Option<Duration>,
    over_limit: Cell<bool>,
    /// Steps the prelude's wrappers charged for operand length, read after the run.
    charged: Cell<u64>,
}

impl Gauge {
    fn new(limits: &Limits, clock: CpuClock, heap: Rc<HeapMeter>) -> Self {
        let cpu_limit = limits.cpu_backstop();
        Self {
            limit: limits.polls(),
            cpu_limit,
            clock,
            heap,
            mode: Cell::new(Mode::Host),
            polls: Cell::new(0),
            host_polls: Cell::new(0),
            cpu_start: cpu_limit.and_then(|_| clock()),
            over_limit: Cell::new(false),
            host_over: Cell::new(false),
            charged: Cell::new(0),
            memory_stop: Cell::new(false),
            backstop: Cell::new(false),
        }
    }

    fn enter(&self, mode: Mode) {
        self.mode.set(mode);
    }

    /// Whether a limit of the program's, or the backstop, has fired.
    fn program_stopped(&self) -> bool {
        self.over_limit.get() || self.memory_stop.get() || self.backstop.get()
    }

    /// Whether any limit has fired, the host's budget included.
    fn stopped(&self) -> bool {
        self.program_stopped() || self.host_over.get()
    }

    /// Called by QuickJS at each poll; `true` raises an uncatchable error. Once a limit
    /// fires it keeps firing, so no code goes on past the next poll.
    fn poll(&self) -> bool {
        if self.backstop.get() {
            return true;
        }
        if let (Some(limit), Some(start)) = (self.cpu_limit, self.cpu_start)
            && let Some(now) = (self.clock)()
            && now.saturating_sub(start) > limit
        {
            self.backstop.set(true);
            return true;
        }
        if self.stopped() {
            return true;
        }
        // The out-of-memory error a refused request raises can be caught; the next poll
        // ends the run.
        if self.heap.refused() {
            self.memory_stop.set(true);
            return true;
        }
        let (count, limit, over) = match self.mode.get() {
            Mode::Program => (&self.polls, self.limit, &self.over_limit),
            Mode::Host => (&self.host_polls, HOST_POLLS, &self.host_over),
        };
        count.set(count.get() + 1);
        if count.get() > limit {
            over.set(true);
            return true;
        }
        false
    }
}

/// What the run produced inside the context, before limits are applied.
enum Finished {
    Output(String),
    Failed(RunKind, ProgramError),
    /// A limit stopped the run; [`finish`] names it. Where the program was, if known.
    Stopped(ProgramError),
    /// Compiling, which never refuses, left the count past the heap limit.
    CompiledPastLimit,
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
    heap: &HeapMeter,
    hooks: TestHooks,
    wrapper_probe: bool,
) -> (Finished, usize) {
    let stack_base = mark_stack_top(ctx);
    let tools = match load_prelude(ctx, heap, hooks) {
        Ok(tools) => tools,
        Err(stop) => return (stop, stack_base),
    };
    #[cfg(test)]
    if hooks.tick {
        install_tick(ctx);
    }
    if wrapper_probe {
        let _ = ctx.globals().set("wrapperKind", tools.wrapper_kind.clone());
        let _ = ctx.globals().set("charged", tools.charged.clone());
    }
    let finished = run_in_context(ctx, request, gauge, heap, &tools);
    // An own data property of an array only the prelude holds: reading it runs no code.
    let charged = tools.fuel.get::<f64>(0).unwrap_or(0.0);
    gauge.charged.set(charged as u64);
    (finished, stack_base)
}

fn run_in_context<'js>(
    ctx: &Ctx<'js>,
    request: &Request<'_>,
    gauge: &Gauge,
    heap: &HeapMeter,
    tools: &Tools<'js>,
) -> Finished {
    let compiled = match compile(ctx, request.source, PROGRAM_FILE, heap) {
        Compiled::Ready(compiled) => compiled,
        Compiled::PastLimit => return Finished::CompiledPastLimit,
        Compiled::Failed => return failure(ctx, gauge, heap, tools, Phase::Compile),
    };
    gauge.enter(Mode::Program);
    if run_compiled(ctx, compiled, heap).is_err() {
        return failure(ctx, gauge, heap, tools, Phase::Call);
    }
    let result = match tools
        .invoke
        .call::<_, Value>((request.function.name(), request.input))
    {
        Ok(value) => value,
        Err(_) => return failure(ctx, gauge, heap, tools, Phase::Call),
    };
    gauge.enter(Mode::Host);
    // A program that caught a refused request and returned is still out of memory; its
    // result is not read.
    if gauge.stopped() || heap.refused() {
        return Finished::Stopped(plain_error(String::new()));
    }
    let serialized = match tools.serialize.call::<_, Value>((result,)) {
        Ok(value) => value,
        Err(_) => return failure(ctx, gauge, heap, tools, Phase::Serialize),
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
        .unwrap_or_else(|| "the result could not be written".to_owned());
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
    /// The engine's own `Error.prototype.stack` getter, a native function.
    stack_of: JsFunction<'js>,
    /// `fuel[0]`: the steps the wrappers charged so far.
    fuel: Array<'js>,
    /// Whether a function is a wrapper, an original, or neither.
    wrapper_kind: JsFunction<'js>,
    /// The steps charged so far, as a function a test program can call.
    charged: JsFunction<'js>,
}

/// The prelude as bytecode. Parsing it is most of what a short run costs, so it is
/// compiled once per process and every run reads the same bytes, which keeps both runs of
/// a step, and every engine, doing the same work.
fn prelude_bytecode(_hooks: TestHooks) -> std::borrow::Cow<'static, [u8]> {
    #[cfg(test)]
    if _hooks.open_stack_trace_hook {
        let open = PRELUDE.replace(
            "delete Error[name];\n    defineProperty",
            "if (false) defineProperty",
        );
        assert_ne!(open, PRELUDE, "the prelude's stack-trace lines moved");
        return bytecode_of(&open).into();
    }
    static BYTES: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    BYTES.get_or_init(|| bytecode_of(PRELUDE)).as_slice().into()
}

/// Compiles the prelude in a scratch runtime of its own, with no limit, and writes the
/// compiled script as bytecode without its source text or line tables, which every run
/// would otherwise read in and retain (about 55 KB of each forgotten runtime). Bytecode
/// belongs to one runtime, so each run reads its own copy. The scratch runtime is
/// forgotten like every other.
fn bytecode_of(source: &str) -> Vec<u8> {
    let runtime = Runtime::new().expect("a scratch runtime starts");
    let context =
        Context::custom::<(Eval, Json, RegExpCompiler, RegExp, MapSet, Promise)>(&runtime)
            .expect("a scratch context starts");
    let bytes = context.with(|ctx| {
        let heap = HeapMeter::new(usize::MAX, usize::MAX);
        let Compiled::Ready(compiled) = compile(&ctx, source, PRELUDE_FILE, &heap) else {
            panic!("the prelude compiles");
        };
        let raw = ctx.as_raw().as_ptr();
        let mut size = 0;
        // SAFETY: `compiled` is a live compiled script of this context; the returned
        // buffer is `size` bytes allocated by this context, copied and then freed here.
        let bytes = unsafe {
            let buffer = qjs::JS_WriteObject(
                raw,
                &mut size,
                compiled,
                (qjs::JS_WRITE_OBJ_BYTECODE
                    | qjs::JS_WRITE_OBJ_STRIP_SOURCE
                    | qjs::JS_WRITE_OBJ_STRIP_DEBUG) as i32,
            );
            assert!(!buffer.is_null(), "the prelude writes as bytecode");
            let bytes = std::slice::from_raw_parts(buffer, size as usize).to_vec();
            qjs::js_free(raw, buffer.cast());
            bytes
        };
        // SAFETY: `compiled` is owned here; wrapping it frees it when dropped.
        drop(unsafe { Value::from_raw(ctx.clone(), compiled) });
        bytes
    });
    mem::forget(context);
    mem::forget(runtime);
    bytes
}

/// Reads the prelude's bytecode and runs it; it returns the host's functions. Reading
/// counts like compiling and never refuses.
fn load_prelude<'js>(
    ctx: &Ctx<'js>,
    heap: &HeapMeter,
    hooks: TestHooks,
) -> Result<Tools<'js>, Finished> {
    let bytes = prelude_bytecode(hooks);
    let failed = |what: &str| {
        let _ = ctx.catch();
        Finished::Failed(
            RunKind::Exception,
            plain_error(format!("the prelude failed to {what}")),
        )
    };
    heap.arm(false);
    // SAFETY: `bytes` is bytecode this build wrote from the prelude, and the context is
    // live and locked by `Context::with`.
    let compiled = unsafe {
        qjs::JS_ReadObject(
            ctx.as_raw().as_ptr(),
            bytes.as_ptr(),
            bytes.len() as _,
            qjs::JS_READ_OBJ_BYTECODE as i32,
        )
    };
    // SAFETY: `compiled` is a value this context just returned.
    if unsafe { qjs::JS_IsException(compiled) } {
        return Err(failed("load"));
    }
    if heap.peak_past_limit() {
        // SAFETY: `compiled` is owned here; wrapping it frees it when dropped.
        drop(unsafe { Value::from_raw(ctx.clone(), compiled) });
        return Err(Finished::CompiledPastLimit);
    }
    let tools: Array = run_compiled(ctx, compiled, heap)
        .ok()
        .and_then(|value| value.into_array())
        .ok_or_else(|| failed("run"))?;
    let get = |i: usize| {
        tools
            .get::<JsFunction<'js>>(i)
            .map_err(|_| failed("return its functions"))
    };
    Ok(Tools {
        invoke: get(0)?,
        serialize: get(1)?,
        describe: get(2)?,
        stack_of: get(3)?,
        fuel: tools
            .get::<Array<'js>>(4)
            .map_err(|_| failed("return its fuel"))?,
        wrapper_kind: get(5)?,
        charged: get(6)?,
    })
}

/// Where a run failed with a thrown value.
#[derive(Clone, Copy)]
enum Phase {
    Compile,
    Call,
    Serialize,
}

enum Compiled {
    Ready(qjs::JSValue),
    PastLimit,
    Failed,
}

/// Compiles a script without running it. The heap meter counts but never refuses here:
/// the engine is not assumed memory-safe when an allocation is refused while compiling.
/// Past the compile ceiling it ends the process instead.
fn compile(ctx: &Ctx<'_>, source: &str, file: &str, heap: &HeapMeter) -> Compiled {
    heap.arm(false);
    let mut text = Vec::with_capacity(source.len() + 1);
    text.extend_from_slice(source.as_bytes());
    text.push(0);
    let file = CString::new(file).expect("the file name has no NUL byte");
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
        return Compiled::Failed;
    }
    if heap.peak_past_limit() {
        // SAFETY: `compiled` is owned here; wrapping it frees it when dropped.
        drop(unsafe { Value::from_raw(ctx.clone(), compiled) });
        return Compiled::PastLimit;
    }
    Compiled::Ready(compiled)
}

/// Runs a compiled script's top level with refusal armed, and returns its value.
fn run_compiled<'js>(
    ctx: &Ctx<'js>,
    compiled: qjs::JSValue,
    heap: &HeapMeter,
) -> Result<Value<'js>, ()> {
    heap.arm(true);
    // SAFETY: `JS_EvalFunction` takes ownership of the compiled function, which this
    // context returned.
    let value = unsafe { qjs::JS_EvalFunction(ctx.as_raw().as_ptr(), compiled) };
    // SAFETY: `value` is a value this context just returned.
    if unsafe { qjs::JS_IsException(value) } {
        return Err(());
    }
    // SAFETY: `value` is an owned, live value of this context; wrapping it frees it.
    Ok(unsafe { Value::from_raw(ctx.clone(), value) })
}

fn failure<'js>(
    ctx: &Ctx<'js>,
    gauge: &Gauge,
    heap: &HeapMeter,
    tools: &Tools<'js>,
    phase: Phase,
) -> Finished {
    let thrown = ctx.catch();
    gauge.enter(Mode::Host);
    if gauge.program_stopped() || heap.refused() {
        // A limit fired, so no JavaScript runs again, not even the prelude's. Where the
        // program was comes from the engine's native stack getter.
        heap.arm(false);
        let stack = native_stack(tools, thrown);
        let _ = ctx.catch();
        let (line, column, stack) = program_frames(&stack);
        return Finished::Stopped(ProgramError {
            message: String::new(),
            line,
            column,
            stack,
        });
    }
    if gauge.host_over.get() {
        let message =
            format!("the host's own work on this run needed more than {HOST_POLLS} polls");
        let kind = match phase {
            Phase::Serialize => RunKind::InvalidOutput,
            Phase::Compile => RunKind::Syntax,
            Phase::Call => RunKind::Exception,
        };
        return Finished::Failed(kind, plain_error(message));
    }
    heap.arm(true);
    // The prelude's describe reads own data properties only and calls no program value,
    // so no program code runs here; it spends the host's budget.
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
    let Some((name, message, stack)) = described else {
        if gauge.stopped() || heap.refused() {
            return Finished::Stopped(plain_error(String::new()));
        }
        return Finished::Failed(
            phase_kind(phase),
            plain_error("the error could not be described".to_owned()),
        );
    };
    let kind = match phase {
        Phase::Call if name == "RangeError" && message == "Maximum call stack size exceeded" => {
            RunKind::StackLimit
        }
        phase => phase_kind(phase),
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

fn phase_kind(phase: Phase) -> RunKind {
    match phase {
        Phase::Compile => RunKind::Syntax,
        Phase::Call => RunKind::Exception,
        Phase::Serialize => RunKind::InvalidOutput,
    }
}

/// The stack an error recorded when it was built, read by calling the engine's native
/// getter directly; no JavaScript runs.
fn native_stack<'js>(tools: &Tools<'js>, thrown: Value<'js>) -> String {
    if !thrown.is_object() {
        return String::new();
    }
    tools
        .stack_of
        .call::<_, Value>((This(thrown),))
        .ok()
        .and_then(|value| value.as_string().and_then(|s| s.to_string().ok()))
        .unwrap_or_default()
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
    let base = Run {
        kind: RunKind::Ok,
        output: None,
        output_sha256: None,
        error: None,
        polls: gauge.polls.get(),
        host_polls: gauge.host_polls.get(),
        charged: gauge.charged.get(),
        peak_bytes: heap.peak(),
        retained_bytes: heap.live(),
        stack_base: 0,
    };
    let limit = if gauge.backstop.get() {
        Some((
            RunKind::Backstop,
            "the run passed its CPU time backstop, which is read only at polls of the meter"
                .to_owned(),
        ))
    } else if gauge.over_limit.get() {
        Some((
            RunKind::StepLimit,
            format!(
                "the step needed more than {} polls of the meter",
                limits.polls()
            ),
        ))
    } else if matches!(finished, Finished::CompiledPastLimit) {
        Some((
            RunKind::MemoryLimit,
            format!(
                "compiling the program needed more than {} bytes of heap",
                limits.heap_bytes()
            ),
        ))
    } else if heap.refused() || gauge.memory_stop.get() {
        Some((
            RunKind::MemoryLimit,
            format!(
                "the step requested more than {} bytes of heap",
                limits.heap_bytes()
            ),
        ))
    } else {
        None
    };
    match (limit, finished) {
        (Some((kind, message)), finished) => {
            // Keep where the program was when the limit fired.
            let (line, column, stack) = match finished {
                Finished::Failed(_, e) | Finished::Stopped(e) => (e.line, e.column, e.stack),
                Finished::Output(_) | Finished::CompiledPastLimit => (None, None, String::new()),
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
        // Only the host's budget stops a run without a limit of the program's: that is
        // writing a result too costly to check.
        (None, Finished::Stopped(_) | Finished::CompiledPastLimit) => Run {
            kind: RunKind::InvalidOutput,
            error: Some(plain_error(format!(
                "the host's own work on this run needed more than {HOST_POLLS} polls"
            ))),
            ..base
        },
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// Test only: how often programs on this thread have called `tick()`.
#[cfg(test)]
thread_local! {
    pub(crate) static TICKS: Cell<u32> = const { Cell::new(0) };
}

#[cfg(test)]
fn install_tick(ctx: &Ctx<'_>) {
    let tick = JsFunction::new(ctx.clone(), || {
        TICKS.with(|t| {
            t.set(t.get() + 1);
            t.get()
        })
    })
    .expect("tick is created");
    ctx.globals().set("tick", tick).expect("tick is set");
}
