//! A projected difference-bound matrix per canonical for loop.
//! Entry (x,y) means x-y <= bound. Project out body locals: the compiler
//! freezes the stop register and the only write to i is the unit step.
use super::{Range, diagnostic};
use crate::{Result, ir::*};
use std::fmt::Write;

const Z: usize = 0;
const I: usize = 1;
const N: usize = 2;
const INF: i128 = 1 << 100;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Zone([[i128; 3]; 3]);
impl Zone {
    fn initial(start: Range, stop: Range) -> Self {
        // Independent intervals. The tightest cross bounds are the
        // two paths through zero. Widen before negating i64::MIN.
        let (a, b) = (i128::from(start.0), i128::from(start.1));
        let (c, d) = (i128::from(stop.0), i128::from(stop.1));
        Self([[0, -a, -c], [b, 0, b - c], [d, d - a, 0]])
    }
    fn close(&mut self) {
        for k in 0..3 {
            for x in 0..3 {
                for y in 0..3 {
                    let (a, b) = (self.0[x][k], self.0[k][y]);
                    if a != INF && b != INF {
                        self.0[x][y] = self.0[x][y].min(a + b)
                    }
                }
            }
        }
    }
    fn body(mut self) -> Option<Self> {
        // Incremental closure of a closed three-node DBM under i-n <= -1.
        // A negative cycle exists exactly when the reverse edge is < 1.
        // Only paths through the new edge can tighten other bounds.
        if self.0[N][I] < 1 {
            return None;
        }
        if self.0[I][N] >= 0 {
            self.0[I][N] = -1;
            self.0[I][Z] = self.0[I][Z].min(self.0[N][Z] - 1);
            self.0[Z][N] = self.0[Z][N].min(self.0[Z][I] - 1);
        }
        Some(self)
    }
    fn step(mut self) -> Self {
        for k in [Z, N] {
            self.0[I][k] += 1;
            self.0[k][I] -= 1;
        }
        self
    }
    fn invariant(self) -> Option<Self> {
        let mut header = self;
        // Only bounds with i on the left can grow. Widen them to the
        // inductive envelope max(initial, n), preserving the relation to n.
        for _ in 0..4 {
            let body = header.body()?;
            let back = body.step();
            let old = header;
            for k in [Z, N] {
                if back.0[I][k] > header.0[I][k] {
                    header.0[I][k] = self.0[I][k].max(self.0[N][k]);
                }
            }
            // The previous header was closed. At a fixed point the
            // matrix has not changed and another closure is redundant.
            if header == old {
                return Some(body);
            }
            header.close();
            if header == old {
                return Some(body);
            }
        }
        None
    }
}

pub(super) fn check(
    f: &Function,
    states: &super::States,
    trace: &mut Option<String>,
    budget: &mut usize,
) -> Result<()> {
    for &back in &f.counted {
        let Op::Jump(head) = f.code[back].op else {
            continue;
        };
        let Op::Binary(_, Bin::Lt, index, stop) = f.code[head].op else {
            continue;
        };
        // The preheader ends with the unit-step literal, after both copies.
        let Some(pre) = head.checked_sub(1).and_then(|k| states.get(k)) else {
            continue;
        };
        let first = pre[index as usize];
        let end = pre[stop as usize];
        let Some(body) = Zone::initial(first, end).invariant() else {
            continue;
        };
        // An early return anywhere in the loop may prevent the last
        // iteration. It does not invalidate a proof of safe addresses.
        let can_exit = f.code[head + 2..back]
            .iter()
            .any(|i| matches!(i.op, Op::Return(_)));
        // The structure pass limits the spill to 1024 registers.
        let mut local = [None; 32];
        let mut spill;
        let offsets = if f.types.len() <= local.len() {
            &mut local[..f.types.len()]
        } else {
            spill = vec![None; f.types.len()];
            &mut spill[..]
        };
        offsets[index as usize] = Some(0_i128);
        // Stop at conditional control flow: an endpoint witness must dominate
        // the back edge. Keep all dynamic bounds guards even after proof.
        for pc in head + 2..back - 1 {
            *budget = budget
                .checked_sub(1)
                .ok_or_else(|| crate::Error::new(1, "AnalysisLimit", "loop budget"))?;
            let Some(state) = states.get(pc) else { break };
            let inst = &f.code[pc];
            match inst.op {
                Op::Jump(_) | Op::Branch(_, _) | Op::Return(_) => break,
                Op::Copy(d, x) => offsets[d as usize] = offsets[x as usize],
                Op::Binary(d, b @ (Bin::Add | Bin::Sub), x, y) => {
                    let c = state[y as usize];
                    offsets[d as usize] = offsets[x as usize].filter(|_| c.0 == c.1).map(|k| {
                        k + if b == Bin::Add {
                            i128::from(c.0)
                        } else {
                            -i128::from(c.0)
                        }
                    });
                }
                Op::Load(_, a, x) | Op::Store(a, x, _) => {
                    let Type::Array(len) = f.types[a as usize] else {
                        continue;
                    };
                    let Some(off) = offsets[x as usize] else {
                        continue;
                    };
                    let lo = off - body.0[Z][I];
                    let hi = off + body.0[I][Z];
                    if lo >= 0 && hi < i128::from(len) {
                        if let Some(log) = trace
                            && log.len() < 990_000
                        {
                            let _ = writeln!(
                                log,
                                "DBM L{} r{index} < r{stop}, r{stop} <= {}, r{x} in [{lo}, {hi}] within length {len}",
                                inst.line, body.0[N][Z]
                            );
                        }
                    } else if !can_exit && first.1 < end.0 {
                        // An endpoint outside the array for every possible
                        // nonempty iteration range, not merely a wide interval.
                        let lower = i128::from(first.1) + off;
                        let upper = i128::from(end.0) - 1 + off;
                        if (lower < 0 || upper >= i128::from(len))
                            && lo >= i128::from(i64::MIN)
                            && hi <= i128::from(i64::MAX)
                        {
                            return Err(diagnostic(
                                inst,
                                x,
                                Range(lo as i64, hi as i64),
                                "OutOfBounds",
                                &format!("loop endpoint outside array length {len}"),
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn generic_body(mut z: Zone) -> Option<Zone> {
        z.0[I][N] = z.0[I][N].min(-1);
        z.close();
        (0..3).all(|k| z.0[k][k] >= 0).then_some(z)
    }

    #[test]
    fn incremental_guard_matches_full_closure() {
        let points = [
            i64::MIN,
            i64::MIN + 1,
            -9,
            -2,
            -1,
            0,
            1,
            2,
            9,
            i64::MAX - 1,
            i64::MAX,
        ];
        let mut ranges = vec![];
        for (i, &lo) in points.iter().enumerate() {
            for &hi in &points[i..] {
                ranges.push(Range(lo, hi));
            }
        }
        for &first in &ranges {
            for &stop in &ranges {
                let mut full = Zone([
                    [0, -i128::from(first.0), -i128::from(stop.0)],
                    [i128::from(first.1), 0, INF],
                    [i128::from(stop.1), INF, 0],
                ]);
                full.close();
                assert_eq!(Zone::initial(first, stop), full);
                let mut current = full;
                for _ in 0..4 {
                    let reference = generic_body(current);
                    assert_eq!(current.body(), reference);
                    let Some(body) = reference else { break };
                    let back = body.step();
                    for k in [Z, N] {
                        if back.0[I][k] > current.0[I][k] {
                            current.0[I][k] = full.0[I][k].max(full.0[N][k]);
                        }
                    }
                    current.close();
                }
            }
        }
    }
}
