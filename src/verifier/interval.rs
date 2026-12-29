use crate::{ir::Bin, vm};
const MIN: i64 = i64::MIN;
const MAX: i64 = i64::MAX;
use std::fmt;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Range(pub i64, pub i64);
pub(super) const TOP: Range = Range(MIN, MAX);
pub(super) const BOOL: Range = Range(0, 1);
impl fmt::Display for Range {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}, {}]", self.0, self.1)
    }
}
impl Range {
    pub fn val(x: i64) -> Self {
        Self(x, x)
    }
    pub fn join(self, r: Self, widen: bool) -> Self {
        let lo = if widen && r.0 < self.0 {
            MIN
        } else {
            self.0.min(r.0)
        };
        let hi = if widen && r.1 > self.1 {
            MAX
        } else {
            self.1.max(r.1)
        };
        Self(lo, hi)
    }
    pub fn binary(self, b: Bin, y: Self, float: bool) -> std::result::Result<Self, &'static str> {
        use Bin::*;
        let singleton = self.0 == self.1 && y.0 == y.1;
        if float {
            if singleton {
                return vm::real(b, f64::from_bits(self.0 as u64), f64::from_bits(y.0 as u64))
                    .map(|v| Self::val(v as i64));
            }
            if matches!(b, Div | Rem) && y.0 == y.1 && f64::from_bits(y.0 as u64) == 0.0 {
                return Err("DivisionByZero");
            }
            return Ok(if matches!(b, Lt | Le | Gt | Ge | Eq | Ne) {
                BOOL
            } else {
                TOP
            });
        }
        if singleton {
            return vm::integer(b, self.0, y.0).map(Self::val);
        }
        let (a, c, d, e) = (self.0 as i128, self.1 as i128, y.0 as i128, y.1 as i128);
        let cmp = |always: bool, never: bool| {
            if always {
                Self(1, 1)
            } else if never {
                Self(0, 0)
            } else {
                BOOL
            }
        };
        let (lo, hi) = match b {
            Add => (a + d, c + e),
            Sub => (a - e, c - d),
            Mul => (
                (a * d).min(a * e).min(c * d).min(c * e),
                (a * d).max(a * e).max(c * d).max(c * e),
            ),
            Div | Rem if d == 0 && e == 0 => return Err("DivisionByZero"),
            Rem => {
                // Successful remainders have the sign of the dividend.
                let bound = d.abs().max(e.abs()) - 1;
                (a.min(0).max(-bound), c.max(0).min(bound))
            }
            Div if d > 0 || e < 0 => (
                (a / d).min(a / e).min(c / d).min(c / e),
                (a / d).max(a / e).max(c / d).max(c / e),
            ),
            Lt => return Ok(cmp(c < d, a >= e)),
            Le => return Ok(cmp(c <= d, a > e)),
            Gt => return Ok(cmp(a > e, c <= d)),
            Ge => return Ok(cmp(a >= e, c < d)),
            Eq => return Ok(cmp(false, c < d || e < a)),
            Ne => return Ok(cmp(c < d || e < a, false)),
            And | Or => return Ok(BOOL),
            _ => return Ok(TOP),
        };
        if lo > MAX as i128 || hi < MIN as i128 {
            return Err("Overflow");
        }
        Ok(Self(lo.max(MIN as i128) as i64, hi.min(MAX as i128) as i64))
    }
}
// Narrow the two operands on each edge of an integer comparison.
pub(super) fn refine(b: Bin, yes: bool, x: &mut Range, y: &mut Range) {
    use Bin::*;
    let b = if yes {
        b
    } else {
        match b {
            Lt => Ge,
            Le => Gt,
            Gt => Le,
            Ge => Lt,
            Eq => Ne,
            Ne => Eq,
            _ => return,
        }
    };
    match b {
        Gt => refine(Lt, true, y, x),
        Ge => refine(Le, true, y, x),
        Lt | Le => {
            let step = i64::from(b == Lt);
            x.1 = x.1.min(y.1.saturating_sub(step));
            y.0 = y.0.max(x.0.saturating_add(step))
        }
        Ne => {
            if x.0 == x.1 {
                if y.0 == x.0 {
                    y.0 = y.0.saturating_add(1)
                } else if y.1 == x.0 {
                    y.1 = y.1.saturating_sub(1)
                }
            }
            if y.0 == y.1 {
                if x.0 == y.0 {
                    x.0 = x.0.saturating_add(1)
                } else if x.1 == y.0 {
                    x.1 = x.1.saturating_sub(1)
                }
            }
        }
        Eq => {
            *x = Range(x.0.max(y.0), x.1.min(y.1));
            *y = *x
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Bin::*;
    fn contains(r: Range, x: i64) -> bool {
        r.0 <= x && x <= r.1
    }

    #[test]
    fn interval_operations_cover_concrete_results() {
        // Exhaust all intervals on this small domain and sample both i64 boundaries.
        let samples = [MIN, MIN + 1, -3, -2, -1, 0, 1, 2, 3, MAX - 1, MAX];
        let mut ranges = vec![];
        for (i, &lo) in samples.iter().enumerate() {
            for &hi in &samples[i..] {
                ranges.push(Range(lo, hi));
            }
        }
        for &a in &ranges {
            for &b in &ranges {
                for op in [Add, Sub, Mul, Div, Rem, Lt, Le, Gt, Ge, Eq, Ne] {
                    let result = a.binary(op, b, false);
                    for &x in samples.iter().filter(|&&x| contains(a, x)) {
                        for &y in samples.iter().filter(|&&y| contains(b, y)) {
                            let Ok(z) = vm::integer(op, x, y) else {
                                continue;
                            };
                            assert!(
                                result.is_ok_and(|r| contains(r, z)),
                                "{a} {op:?} {b}: {x}, {y} -> {z}, got {result:?}"
                            );
                            if matches!(op, Lt | Le | Gt | Ge | Eq | Ne) {
                                let (mut l, mut r) = (a, b);
                                refine(op, z != 0, &mut l, &mut r);
                                assert!(
                                    contains(l, x) && contains(r, y),
                                    "{a} {op:?} {b}: {x}, {y}"
                                );
                            }
                        }
                    }
                }
                for widen in [true, false] {
                    let join = a.join(b, widen);
                    assert!([a.0, a.1, b.0, b.1].into_iter().all(|x| contains(join, x)));
                }
            }
        }
    }
}
