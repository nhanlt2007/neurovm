//! Compile untrusted source to a checked, opaque executable.
pub mod frontend;
pub mod ir;
pub mod vm;
use std::fmt;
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
    pub verify_us: f64,
    pub exec_us: Option<f64>,
    pub elapsed_us: f64,
    pub stats: vm::Stats,
    pub trace: Option<String>,
    pub outcome: Result<Option<vm::Value>>,
}
pub fn evaluate(src: &str, p: &Policy, execute: bool, inspect: bool) -> Report {
    let start = Instant::now();
    let mut trace = inspect.then(String::new);
    let mut stats = vm::Stats::default();
    let checked = frontend::parse(src).and_then(|ir| {
        verifier::verify(&ir, p, &mut trace)?;
        Ok(ir)
    });
    let verify_us = start.elapsed().as_secs_f64() * 1e6;
    let mut exec_us = None;
    let outcome = checked.and_then(|ir| {
        if !execute {
            return Ok(None);
        }
        let now = Instant::now();
        let result = vm::Executable::lower(&ir).run(p, &mut stats, inspect);
        exec_us = Some(now.elapsed().as_secs_f64() * 1e6);
        result.map(Some)
    });
    Report {
        verify_us,
        exec_us,
        elapsed_us: start.elapsed().as_secs_f64() * 1e6,
        stats,
        trace,
        outcome,
    }
}
