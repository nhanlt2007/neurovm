//! Forward fixed point over reachable instruction PCs. Widen only back edges.
mod dbm;
mod interval;
mod structure;
use crate::{Error, Policy, Result, ir::*};
use interval::*;
use std::{collections::VecDeque, fmt::Write};

fn diagnostic(i: &Inst, r: Reg, range: Range, reason: &'static str, msg: &str) -> Error {
    let mut e = Error::new(i.line, reason, msg);
    e.register = Some(r);
    e.abstract_interval = Some(range.to_string());
    e
}
fn transfer(f: &Function, i: &Inst, s: &mut [Range]) -> Result<()> {
    use Op::*;
    match i.op {
        Const(d, x) => s[d as usize] = Range::val(x as i64),
        Copy(d, x) => s[d as usize] = s[x as usize],
        Binary(d, b, x, y) => {
            let rhs = s[y as usize];
            let float = f.types[x as usize] == Type::Float;
            // Correlation is exact for identical operands. Guest floats are finite.
            let v = match (x == y, b) {
                (true, Bin::Eq | Bin::Le | Bin::Ge) => Ok(Range::val(1)),
                (true, Bin::Ne | Bin::Lt | Bin::Gt | Bin::Sub) => Ok(Range::val(0)),
                _ => s[x as usize].binary(b, rhs, float),
            };
            s[d as usize] = v.unwrap_or(TOP);
            if let Err(reason) = v {
                let mut err = diagnostic(i, y, rhs, reason, &format!("{b:?} cannot succeed"));
                if float && rhs.0 == rhs.1 {
                    let v = f64::from_bits(rhs.0 as u64);
                    err.abstract_interval = Some(format!("[{v}, {v}]"))
                }
                return Err(err);
            }
        }
        Load(_, a, x) | Store(a, x, _) => {
            if let Load(d, _, _) = i.op {
                s[d as usize] = TOP
            }
            let r = s[x as usize];
            if let Type::Array(n) = f.types[a as usize]
                && (n == 0 || r.1 < 0 || r.0 >= i64::from(n))
            {
                return Err(diagnostic(
                    i,
                    x,
                    r,
                    "OutOfBounds",
                    &format!("array length {n}"),
                ));
            }
        }
        Call(d, _, _) | Cap(d, _, _) => {
            s[d as usize] = if f.types[d as usize] == Type::Bool {
                BOOL
            } else {
                TOP
            }
        }
        _ => {}
    }
    Ok(())
}
fn bounded(f: &Function, head: usize, back: usize) -> bool {
    if f.counted.contains(&back) {
        return true;
    }
    // Recognize while i < K { ...; i = i + 1; } and the descending dual.
    let body = &f.code[head..back];
    let [
        Inst {
            op: Op::Const(limit, _),
            ..
        },
        Inst {
            op: Op::Binary(test, cmp, i, k),
            ..
        },
        Inst {
            op: Op::Branch(cond, _),
            ..
        },
        middle @ ..,
        Inst {
            op: Op::Const(one, 1),
            ..
        },
        Inst {
            op: Op::Binary(tmp, step, v, r),
            ..
        },
        Inst {
            op: Op::Copy(dst, src),
            ..
        },
    ] = body
    else {
        return false;
    };
    if !matches!((cmp, step), (Bin::Lt, Bin::Add) | (Bin::Gt, Bin::Sub))
        || limit != k
        || cond != test
        || i != v
        || i != dst
        || tmp != src
        || one != r
        || f.types[*i as usize] != Type::Int
    {
        return false;
    }
    middle.iter().all(|m| match m.op {
        Op::Copy(d, _) => d != *i,
        Op::Jump(t) | Op::Branch(_, t) => t <= back - 3,
        _ => true,
    })
}
fn branch(f: &Function, pc: usize, edge: usize, s: &mut [Range]) -> bool {
    let Op::Branch(c, _) = f.code[pc].op else {
        return true;
    };
    let yes = edge == 0;
    let r = s[c as usize];
    if (yes && r.1 == 0) || (!yes && r.0 == 1) {
        return false;
    }
    s[c as usize] = Range::val(i64::from(yes));
    if pc > 0
        && let Op::Binary(d, b, x, y) = f.code[pc - 1].op
        && d == c
        && x != y
        && f.types[x as usize] == Type::Int
    {
        let (mut a, mut z) = (s[x as usize], s[y as usize]);
        refine(b, yes, &mut a, &mut z);
        if a.0 > a.1 || z.0 > z.1 {
            return false;
        }
        s[x as usize] = a;
        s[y as usize] = z;
    }
    true
}
// One contiguous row per reachable PC. The worklist only stores indices,
// so growing the arena never invalidates a live reference. The caller checks
// the instruction-register product before reserving storage.
#[derive(Default)]
struct States {
    width: usize,
    offsets: Vec<u32>,
    values: Vec<Range>,
}
impl States {
    fn get(&self, pc: usize) -> Option<&[Range]> {
        let start = self.offsets[pc];
        if start == u32::MAX {
            return None;
        }
        let start = start as usize;
        Some(&self.values[start..start + self.width])
    }
    fn merge(&mut self, pc: usize, next: &[Range], types: &[Type], widen: bool) -> bool {
        let index = self.offsets[pc];
        if index == u32::MAX {
            // analyze bounds the whole arena to one million elements.
            self.offsets[pc] = self.values.len() as u32;
            self.values.extend_from_slice(next);
            return true;
        }
        let start = index as usize;
        let mut changed = false;
        let old = &mut self.values[start..start + self.width];
        for ((a, &b), ty) in old.iter_mut().zip(next).zip(types) {
            if *a == b {
                continue;
            }
            let join = match ty {
                Type::Float => TOP,
                Type::Bool => a.join(b, false),
                _ => a.join(b, widen),
            };
            changed |= *a != join;
            *a = join;
        }
        changed
    }
}
/// Only reuses capacity. Every CFG begins with an empty worklist, an empty
/// arena, and an unreachable marker at every instruction.
#[derive(Default)]
pub(crate) struct Workspace {
    states: States,
    queued: Vec<bool>,
    work: VecDeque<usize>,
}
impl Workspace {
    fn reset(&mut self) {
        self.states.values.clear();
        self.states.offsets.clear();
        self.work.clear();
        self.queued.clear();
        if self.states.values.capacity() > 4096
            || self.states.offsets.capacity() > 512
            || self.queued.capacity() > 512
            || self.work.capacity() > 512
        {
            *self = Self::default();
        }
    }
}

fn analyze(
    f: &Function,
    id: usize,
    p: &Policy,
    trace: &mut Option<String>,
    budget: &mut usize,
    workspace: &mut Workspace,
) -> Result<()> {
    for (pc, i) in f.code.iter().enumerate() {
        match &i.op {
            Op::Cap(_, name, r) if name != "math.sin" || !p.allow_sin => {
                return Err(diagnostic(i, *r, TOP, "UnauthorizedCapability", name));
            }
            Op::Jump(head) if *head <= pc && p.strict && !bounded(f, *head, pc) => {
                return Err(Error::new(
                    i.line,
                    "UnboundedLoop",
                    "no recognized induction bound",
                ));
            }
            Op::Call(_, callee, _) if p.strict && *callee as usize == id => {
                return Err(Error::new(i.line, "UnboundedLoop", "recursive call"));
            }
            _ => {}
        }
    }
    let limit = || Error::new(1, "AnalysisLimit", "CFG exceeds analysis budget");
    let n = f.code.len();
    let width = f.types.len();
    if n * width > 1_000_000 {
        return Err(limit());
    }
    // Two scratch rows suffice for all transfers and edge refinements.
    // Keep small rows on the stack and allocate a single spill for wide IR.
    let mut local = [TOP; 64];
    let mut spill;
    let scratch = if 2 * width <= local.len() {
        &mut local[..2 * width]
    } else {
        spill = vec![TOP; 2 * width];
        &mut spill[..]
    };
    let (out, refined) = scratch.split_at_mut(width);
    for (r, t) in out.iter_mut().zip(&f.types) {
        if *t == Type::Bool {
            *r = BOOL;
        }
    }
    // No joins or back edges: transfer once, with the same work charge.
    // The policy scan above still visits instructions after an early return.
    if trace.is_none()
        && !f
            .code
            .iter()
            .any(|i| matches!(i.op, Op::Branch(..) | Op::Jump(_)))
    {
        for i in &f.code {
            *budget = budget.checked_sub(width).ok_or_else(limit)?;
            transfer(f, i, out)?;
            if matches!(i.op, Op::Return(_)) {
                break;
            }
        }
        return Ok(());
    }
    let Workspace {
        states,
        queued,
        work,
    } = workspace;
    states.width = width;
    states.offsets.resize(n, u32::MAX);
    states.values.reserve_exact(n * width);
    states.merge(0, out, &f.types, false);
    queued.resize(n, false);
    work.push_back(0);

    let mut saw_fault = false;
    while let Some(pc) = work.pop_front() {
        *budget = budget.checked_sub(width).ok_or_else(limit)?;
        queued[pc] = false;
        let Some(input) = states.get(pc) else {
            continue;
        };
        out.copy_from_slice(input);
        let i = &f.code[pc];
        // A certain trap has no normal successor. Later inputs may widen
        // the state, so defer diagnostics until convergence.
        if transfer(f, i, out).is_err() {
            saw_fault = true;
            continue;
        }
        for (edge, target) in i.op.successors(pc).into_iter().enumerate() {
            let Some(t) = target else { continue };
            let next = if matches!(i.op, Op::Branch(..)) {
                refined.copy_from_slice(out);
                if !branch(f, pc, edge, refined) {
                    continue;
                }
                &*refined
            } else {
                &*out
            };
            if states.merge(t, next, &f.types, t <= pc) && !queued[t] {
                queued[t] = true;
                work.push_back(t)
            }
        }
    }
    dbm::check(f, states, trace, budget)?;
    // Every changed reachable row was processed to convergence. If all
    // transfers succeeded there is no deferred diagnostic to reconstruct.
    if !saw_fault && trace.is_none() {
        return Ok(());
    }
    finish(f, trace, states, out)
}
// Keep formatting and the deferred diagnostic replay out of the common
// path. Both still use converged states in source order.
#[inline(never)]
fn finish(
    f: &Function,
    trace: &mut Option<String>,
    states: &States,
    out: &mut [Range],
) -> Result<()> {
    const TRUNCATED: &str = "[trace truncated]\n";
    let mut tracing = trace.as_ref().is_some_and(|s| !s.ends_with(TRUNCATED));
    for (pc, i) in f.code.iter().enumerate() {
        let state = states.get(pc);
        const MAX_TRACE: usize = 1_000_000;
        if tracing
            && let Some(log) = trace
            && log.len() + TRUNCATED.len() <= MAX_TRACE
        {
            let start = log.len();
            let _ = write!(
                log,
                "{}:{pc} L{} {:?} -> {:?} ",
                f.name,
                i.line,
                i.op,
                i.op.successors(pc)
            );
            if let Some(s) = state {
                for (k, v) in s.iter().enumerate() {
                    match f.types[k] {
                        Type::Array(n) => {
                            let _ = write!(log, "r{k}:len={n} ");
                        }
                        Type::Float if v.0 == v.1 => {
                            let _ = write!(log, "r{k}:{} ", f64::from_bits(v.0 as u64));
                        }
                        Type::Float => {
                            let _ = write!(log, "r{k}:f64? ");
                        }
                        _ if *v == TOP => {
                            let _ = write!(log, "r{k}:? ");
                        }
                        _ => {
                            let _ = write!(log, "r{k}:{v} ");
                        }
                    }
                }
            } else {
                log.push_str("unreachable")
            }
            log.push('\n');
            if log.len() + TRUNCATED.len() > MAX_TRACE {
                log.truncate(start);
                log.push_str(TRUNCATED);
                // Keep error detection independent of tracing.
                tracing = false;
            }
        }
        if let Some(s) = state {
            out.copy_from_slice(s);
            transfer(f, i, out)?
        }
    }
    Ok(())
}
pub fn verify(program: &Program, p: &Policy, trace: &mut Option<String>) -> Result<()> {
    verify_with(program, p, trace, &mut Workspace::default())
}

pub(crate) fn verify_with(
    program: &Program,
    p: &Policy,
    trace: &mut Option<String>,
    workspace: &mut Workspace,
) -> Result<()> {
    structure::validate(program)?;
    let mut budget = 12_000_000;
    for (id, f) in program.functions.iter().enumerate() {
        let result = analyze(f, id, p, trace, &mut budget, workspace);
        // Clear on error too, before a caller can reuse this workspace.
        workspace.reset();
        result?;
    }
    Ok(())
}
