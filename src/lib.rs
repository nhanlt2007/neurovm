//! Compile untrusted source to a checked, opaque executable.
pub mod frontend;
pub mod ir;
#[cfg(feature = "jit")]
#[allow(unsafe_code)]
mod jit;
#[cfg(unix)]
pub mod transport;
pub mod vm;
use std::{
    fmt,
    sync::atomic::{AtomicBool, Ordering},
};
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub line: usize,
    pub register: Option<u16>,
    pub abstract_interval: Option<String>,
    pub reason: &'static str,
    pub detail: String,
}
impl Error {
    pub(crate) fn new(line: usize, reason: &'static str, detail: impl Into<String>) -> Self {
        Self {
            line,
            reason,
            register: None,
            abstract_interval: None,
            detail: detail.into(),
        }
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}: {}", self.line, self.reason, self.detail)
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;
#[derive(Clone, Debug)]
pub struct Policy {
    pub max_fuel: u64,
    pub max_bytes: usize,
    pub max_depth: usize,
    pub strict: bool,
    pub allow_sin: bool,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            max_fuel: 100_000,
            max_bytes: 4 * 1024 * 1024,
            max_depth: 64,
            strict: false,
            allow_sin: true,
        }
    }
}
pub mod verifier;
use std::time::Instant;
#[derive(Debug)]
pub struct Report {
    pub backend: Backend,
    pub compile_us: Option<f64>,
    pub verify_us: f64,
    pub exec_us: Option<f64>,
    pub elapsed_us: f64,
    pub stats: vm::Stats,
    pub trace: Option<String>,
    pub outcome: Result<Option<vm::Value>>,
}

#[derive(Default, Debug, Copy, Clone, PartialEq, Eq)]
pub enum Backend {
    #[default]
    Interpreter,
    #[cfg(feature = "jit")]
    Jit,
    #[cfg(feature = "jit")]
    Cranelift,
}
impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Self::Interpreter => "interpreter",
            #[cfg(feature = "jit")]
            Self::Jit => "jit",
            #[cfg(feature = "jit")]
            Self::Cranelift => "cranelift",
        }
    }
    pub fn parse(name: &str) -> std::result::Result<Self, &'static str> {
        match name {
            "interpreter" => Ok(Self::Interpreter),
            #[cfg(feature = "jit")]
            "jit" => Ok(Self::Jit),
            #[cfg(feature = "jit")]
            "cranelift" => Ok(Self::Cranelift),
            _ => Err("unavailable backend (use interpreter or build with --features jit)"),
        }
    }
}
/// Cache only lowering, never outcomes or the policy decision. Each request
/// reparses and verifies its complete source with the supplied policy.
pub struct Engine {
    backend: Backend,
    cached: Option<(String, bool, vm::Executable)>,
}
impl Engine {
    pub fn new(backend: Backend) -> Self {
        Self {
            backend,
            cached: None,
        }
    }
    fn lower(&self, ir: &ir::Program, _trace: bool) -> Result<vm::Executable> {
        let code = vm::Executable::lower(ir);
        #[cfg(feature = "jit")]
        if self.backend != Backend::Interpreter {
            let mut code = code;
            code.compile(ir, _trace, self.backend == Backend::Cranelift)?;
            return Ok(code);
        }
        Ok(code)
    }
    pub fn evaluate(&mut self, src: &str, p: &Policy, execute: bool, inspect: bool) -> Report {
        self.evaluate_inner(src, p, execute, inspect, None, None)
    }
    fn evaluate_inner(
        &mut self,
        src: &str,
        p: &Policy,
        execute: bool,
        inspect: bool,
        spare: Option<&mut Vec<u64>>,
        cancel: Option<&AtomicBool>,
    ) -> Report {
        let start = Instant::now();
        let mut trace = inspect.then(String::new);
        let mut stats = vm::Stats::default();
        let check = || {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                Err(Error::new(0, "Cancelled", "request cancelled by host"))
            } else {
                Ok(())
            }
        };
        let checked = check().and_then(|()| frontend::parse(src)).and_then(|ir| {
            check()?;
            verifier::verify(&ir, p, &mut trace)?;
            check()?;
            Ok(ir)
        });
        let verify_us = start.elapsed().as_secs_f64() * 1e6;
        let mut exec_us = None;
        let mut compile_us = None;
        let outcome = checked.and_then(|ir| {
            if !execute {
                return Ok(None);
            }
            if !matches!(&self.cached,Some((key,mode,_)) if key==src && *mode==inspect) {
                let now = Instant::now();
                let code = self.lower(&ir, inspect);
                compile_us = Some(now.elapsed().as_secs_f64() * 1e6);
                self.cached = Some((src.to_owned(), inspect, code?));
            }
            let (_, _, code) = self
                .cached
                .as_mut()
                .ok_or_else(|| Error::new(0, "CompileError", "missing code"))?;
            // Only lend storage after successful verification and lowering.
            // Admission, fuel precharge and zeroing still run in Frame::new.
            if let Some(spare) = spare {
                code.set_scratch(std::mem::take(spare));
            }
            let now = Instant::now();
            let result = if cancel.is_some() {
                code.run_checked(p, &mut stats, inspect, check)
            } else {
                code.run(p, &mut stats, inspect)
            };
            exec_us = Some(now.elapsed().as_secs_f64() * 1e6);
            result.map(Some)
        });
        Report {
            backend: self.backend,
            verify_us,
            compile_us,
            exec_us,
            elapsed_us: start.elapsed().as_secs_f64() * 1e6,
            stats,
            trace,
            outcome,
        }
    }
}
pub fn evaluate(src: &str, p: &Policy, execute: bool, inspect: bool) -> Report {
    Engine::new(Backend::Interpreter).evaluate(src, p, execute, inspect)
}

/// Interruptible interpreter for host-controlled requests. Checks between
/// compiler phases and at interpreter dispatch. Fuel accounting is unchanged.
pub fn evaluate_cancellable(src: &str, p: &Policy, execute: bool, cancel: &AtomicBool) -> Report {
    Engine::new(Backend::Interpreter).evaluate_inner(src, p, execute, false, None, Some(cancel))
}

/// A bounded, single-tenant code cache. Reuse executable images only,
/// never an authorization decision, guest result, or initialized frame.
pub struct Resident {
    backend: Backend,
    entries: Vec<Engine>,
    next: usize,
    scratch: Vec<u64>,
}

impl Resident {
    const SLOTS: usize = 32;
    const KEY_LIMIT: usize = 1024;
    pub fn new(backend: Backend) -> Self {
        Self {
            backend,
            entries: Vec::with_capacity(Self::SLOTS),
            next: 0,
            scratch: Vec::new(),
        }
    }

    pub fn run(&mut self, source: &str, policy: &Policy) -> Report {
        self.run_with_reply(source, policy, std::convert::identity)
    }

    /// Submit a completed receipt before dropping an evicted code image.
    /// The callback runs synchronously while the cache remains exclusively
    /// borrowed. Replacement and cleanup finish before this method returns.
    pub fn run_with_reply<T>(
        &mut self,
        source: &str,
        policy: &Policy,
        reply: impl FnOnce(Report) -> T,
    ) -> T {
        if source.len() > Self::KEY_LIMIT {
            return reply(Engine::new(self.backend).evaluate(source, policy, true, false));
        }
        let mut fresh = Engine::new(self.backend);
        let hit = self
            .entries
            .iter_mut()
            .find(|e| matches!(&e.cached,Some((key,false,_)) if key == source));
        let engine = hit.unwrap_or(&mut fresh);
        let report =
            engine.evaluate_inner(source, policy, true, false, Some(&mut self.scratch), None);
        if let Some((_, _, code)) = &mut engine.cached {
            let words = code.take_scratch();
            // All entries share at most one reusable main frame.
            if words.capacity() >= self.scratch.capacity() && words.capacity() <= 524288 {
                self.scratch = words;
            }
        }
        // A cold miss already owns the fresh engine alongside the old slots.
        // Let the peer decode the response while the old RX mapping is freed.
        // Publish no guest state, and keep no asynchronous cleanup backlog.
        let result = reply(report);
        if fresh.cached.is_some() {
            if self.entries.len() < Self::SLOTS {
                self.entries.push(fresh);
            } else {
                self.entries[self.next] = fresh;
                self.next = (self.next + 1) % Self::SLOTS;
            }
        }
        result
    }
}
