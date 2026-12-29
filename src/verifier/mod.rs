//! Forward fixed point over reachable instruction PCs. Widen only back edges.
mod interval;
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
            let v = s[x as usize].binary(b, rhs, float);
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
fn analyze(
    f: &Function,
    id: usize,
    p: &Policy,
    trace: &mut Option<String>,
    budget: &mut usize,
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
    let mut states: Vec<Option<Vec<Range>>> = vec![None; n];
    states[0] = Some(
        f.types
            .iter()
            .map(|t| if *t == Type::Bool { BOOL } else { TOP })
            .collect(),
    );
    let mut queued = vec![false; n];
    let mut work = VecDeque::from([0]);
    while let Some(pc) = work.pop_front() {
        *budget = budget.checked_sub(width).ok_or_else(limit)?;
        queued[pc] = false;
        let Some(mut out) = states[pc].clone() else {
            continue;
        };
        let i = &f.code[pc];
        // Wait for convergence before reporting faults. A later predecessor may widen the state.
        let _ = transfer(f, i, &mut out);
        for (edge, target) in i.op.successors(pc).into_iter().enumerate() {
            let Some(t) = target else { continue };
            let mut next = out.clone();
            if !branch(f, pc, edge, &mut next) {
                continue;
            }
            let changed = if let Some(old) = &mut states[t] {
                let mut any = false;
                for (a, b) in old.iter_mut().zip(next) {
                    let join = a.join(b, t <= pc);
                    any |= *a != join;
                    *a = join;
                }
                any
            } else {
                states[t] = Some(next);
                true
            };
            if changed && !queued[t] {
                queued[t] = true;
                work.push_back(t)
            }
        }
    }
    for (pc, (i, state)) in f.code.iter().zip(states).enumerate() {
        if let Some(log) = trace {
            if log.len() > 1_000_000 {
                return Err(limit());
            }
            let _ = write!(
                log,
                "{}:{pc} L{} {:?} -> {:?} ",
                f.name,
                i.line,
                i.op,
                i.op.successors(pc)
            );
            if let Some(s) = &state {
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
            log.push('\n')
        }
        if let Some(mut s) = state {
            transfer(f, i, &mut s)?
        }
    }
    Ok(())
}
pub fn verify(program: &Program, p: &Policy, trace: &mut Option<String>) -> Result<()> {
    let mut budget = 12_000_000;
    for (id, f) in program.functions.iter().enumerate() {
        analyze(f, id, p, trace, &mut budget)?
    }
    Ok(())
}
