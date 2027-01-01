//! Eight-byte register instructions, out-of-line constants and source map.
use crate::{Error, Policy, Result, ir::*};
#[derive(Clone, Copy)]
enum Code {
    Const,
    Copy,
    Binary(Bin),
    Real(Bin),
    Zero,
    Load,
    Store,
    Branch,
    Jump,
    EmptyRange,
    Call,
    Sin,
    Denied,
    Return,
}
#[derive(Clone, Copy)]
struct Word(Code, Reg, Reg, Reg);
const _: () = assert!(size_of::<Word>() == 8);
struct Chunk {
    code: Vec<Word>,
    pool: Vec<u64>,
    lines: Vec<usize>,
    arrays: Vec<(u64, u32)>,
    words: u64,
    initialized: u64,
    params: usize,
    ret: Type,
}
// One small set of empty vectors, detached from a retired main function.
// No native pointers, program metadata or policy decisions are cached here.
#[derive(Default)]
pub(crate) struct Lowering {
    code: Vec<Word>,
    pool: Vec<u64>,
    lines: Vec<usize>,
    arrays: Vec<(u64, u32)>,
}

fn layout(f: &Function, arrays: &mut Vec<(u64, u32)>) -> (u64, u64) {
    let mut words = f.types.len() as u64;
    // No array instruction is structurally valid without an array register.
    if !f.types.iter().any(|t| matches!(t, Type::Array(_))) {
        return (words, words);
    }
    arrays.extend(f.types.iter().map(|t| {
        let base = words;
        let n = if let Type::Array(n) = t { *n } else { 0 };
        words += u64::from(n);
        (base, n)
    }));
    // Arrays cannot escape via calls, copies or returns. If the whole
    // function lacks an array access, keep the reservation and both charges
    // but never expose or touch the unused tail of the allocation.
    let initialized = if f
        .code
        .iter()
        .any(|i| matches!(i.op, Op::Load(..) | Op::Store(..)))
    {
        words
    } else {
        f.types.len() as u64
    };
    (words, initialized)
}
impl Chunk {
    fn build(f: &Function, storage: Lowering) -> Self {
        let Lowering {
            mut code,
            mut lines,
            mut pool,
            mut arrays,
        } = storage;
        pool.reserve(f.types.len().min(64));
        let (words, initialized) = layout(f, &mut arrays);
        lines.extend(f.code.iter().map(|i| i.line));
        code.extend(f.code.iter().enumerate().map(|(pc, i)| match i.op {
            Op::Const(d, x) => {
                pool.push(x);
                Word(Code::Const, d, (pool.len() - 1) as Reg, 0)
            }
            Op::Copy(d, x) => Word(Code::Copy, d, x, 0),
            Op::Binary(d, b, x, y) => Word(
                if f.types[x as usize] == Type::Float {
                    Code::Real(b)
                } else {
                    Code::Binary(b)
                },
                d,
                x,
                y,
            ),
            Op::Array(d) => Word(Code::Zero, d, 0, 0),
            Op::Load(d, a, x) => Word(Code::Load, d, a, x),
            Op::Store(a, x, v) => Word(Code::Store, a, x, v),
            Op::Branch(c, t) => Word(Code::Branch, c, t as Reg, 0),
            Op::Jump(t) if pc == t + 3 && f.counted.contains(&pc) => match f.code[t].op {
                Op::Binary(_, Bin::Lt, i, n) => Word(Code::EmptyRange, t as Reg, i, n),
                _ => Word(Code::Jump, t as Reg, 0, 0),
            },
            Op::Jump(t) => Word(Code::Jump, t as Reg, 0, 0),
            Op::Call(d, id, a) => Word(Code::Call, d, id, a),
            Op::Cap(d, ref n, x) => Word(
                if n == "math.sin" {
                    Code::Sin
                } else {
                    Code::Denied
                },
                d,
                x,
                0,
            ),
            Op::Return(x) => Word(Code::Return, x, 0, 0),
        }));
        Self {
            code,
            lines,
            pool,
            arrays,
            words,
            initialized,
            params: f.params,
            ret: f.ret,
        }
    }
}
#[derive(Debug, Default)]
pub struct Stats {
    pub fuel_used: u64,
    pub peak_mem_bytes: usize,
    pub steps: Vec<(usize, usize)>,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Value {
    Int(i64),
    Float(f64),
    Bool(bool),
}
pub struct Executable {
    chunks: Vec<Chunk>,
    scratch: Vec<u64>,
    #[cfg(feature = "jit")]
    native: Option<crate::jit::Native>,
}
impl Executable {
    pub(crate) fn take_scratch(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.scratch)
    }
    pub(crate) fn set_scratch(&mut self, mut words: Vec<u64>) {
        words.clear();
        self.scratch = words;
    }
    pub(crate) fn lower(p: &Program) -> Self {
        Self::lower_with(p, &mut Lowering::default())
    }
    pub(crate) fn lower_with(p: &Program, storage: &mut Lowering) -> Self {
        Self {
            chunks: p
                .functions
                .iter()
                .map(|f| Chunk::build(f, std::mem::take(storage)))
                .collect(),
            scratch: vec![],
            #[cfg(feature = "jit")]
            native: None,
        }
    }
    #[cfg(feature = "jit")]
    pub(crate) fn native_layout(&self, id: usize) -> (&[(u64, u32)], u64) {
        let f = &self.chunks[id];
        (&f.arrays, f.initialized)
    }
    pub(crate) fn retire(
        self,
        storage: &mut Lowering,
        #[cfg(feature = "jit")] spare: &mut crate::jit::Spare,
    ) {
        #[cfg(feature = "jit")]
        if let Some(native) = self.native {
            spare.retire(native);
        }
        if let Some(mut main) = self.chunks.into_iter().next()
            && main.code.capacity() <= 256
            && main.lines.capacity() <= 256
            && main.pool.capacity() <= 256
            && main.arrays.capacity() <= 256
        {
            main.code.clear();
            main.lines.clear();
            main.pool.clear();
            main.arrays.clear();
            *storage = Lowering {
                code: main.code,
                lines: main.lines,
                pool: main.pool,
                arrays: main.arrays,
            };
        }
    }
    #[cfg(feature = "jit")]
    pub(crate) fn compile(
        &mut self,
        ir: &Program,
        trace: bool,
        optimize: bool,
        spare: &mut crate::jit::Spare,
    ) -> Result<()> {
        self.native = Some(crate::jit::Native::compile(
            ir, self, trace, optimize, spare,
        )?);
        Ok(())
    }
    pub(crate) fn run(&mut self, p: &Policy, s: &mut Stats, trace: bool) -> Result<Value> {
        self.run_checked(p, s, trace, || Ok(()))
    }
    pub(crate) fn run_checked(
        &mut self,
        p: &Policy,
        s: &mut Stats,
        trace: bool,
        check: impl FnMut() -> Result<()>,
    ) -> Result<Value> {
        let mut stack = Vec::new();
        let mut frame = Frame::new(self, 0, 0, p, 0, 1, s)?;
        let result = self.dispatch(p, s, trace, check, &mut frame, &mut stack);
        // A trap inside a callee leaves main at the bottom of the stack.
        // Keep only its allocation. Frame::new rechecks quotas and zeroes on reuse.
        let main = stack.first_mut().unwrap_or(&mut frame);
        main.words.clear();
        self.scratch = std::mem::take(&mut main.words);
        result
    }
    fn dispatch(
        &mut self,
        p: &Policy,
        s: &mut Stats,
        trace: bool,
        mut check: impl FnMut() -> Result<()>,
        frame: &mut Frame,
        stack: &mut Vec<Frame>,
    ) -> Result<Value> {
        let mut used = 0;
        let mut cycle: Option<(usize, u64, Vec<u64>)> = None;
        loop {
            check()?;
            let f = &self.chunks[frame.id];
            let bytes = frame.bytes(self);
            s.peak_mem_bytes = s.peak_mem_bytes.max(used + bytes);
            #[cfg(feature = "jit")]
            if let Some(native) = &self.native {
                let mut remaining = p.max_fuel - s.fuel_used;
                let (stop, error) =
                    native.dispatch(frame.id, frame.pc, &mut frame.words, &mut remaining, s)?;
                s.fuel_used = p.max_fuel - remaining;
                frame.pc = stop;
                let where_ = f
                    .lines
                    .get(stop)
                    .ok_or_else(|| Error::new(0, "JitError", "invalid native PC"))?;
                if let Some(reason) = error {
                    return Err(Error::new(
                        *where_,
                        reason,
                        format!("function {} pc {stop}", frame.id),
                    ));
                }
            }
            let pc = frame.pc;
            let line = f.lines[pc];
            let Word(op, d, x, y) = f.code[pc];
            let (d, x, y) = (d as usize, x as usize, y as usize);
            let fail = |reason| Error::new(line, reason, format!("function {} pc {pc}", frame.id));
            let cost = if matches!(op, Code::Zero) {
                1 + u64::from(f.arrays[d].1)
            } else {
                1
            };
            if cost > p.max_fuel.saturating_sub(s.fuel_used) {
                return Err(fail("FuelExhausted"));
            }
            s.fuel_used += cost;
            if trace && s.steps.len() < 1024 {
                s.steps.push((frame.id, pc))
            }
            frame.pc += 1;
            let r = &mut frame.words;
            let address = |a: usize, i: u64| -> Result<usize> {
                let (base, n) = f.arrays[a];
                if i >= u64::from(n) {
                    Err(fail("OutOfBounds"))
                } else {
                    Ok(base as usize + i as usize)
                }
            };
            match op {
                Code::Const => r[d] = f.pool[x],
                Code::Copy => r[d] = r[x],
                Code::Binary(b) => {
                    r[d] = integer(b, r[x] as i64, r[y] as i64).map_err(fail)? as u64
                }
                Code::Real(b) => {
                    r[d] = real(b, f64::from_bits(r[x]), f64::from_bits(r[y])).map_err(fail)?
                }
                Code::Zero if f.initialized != f.words => {}
                Code::Zero => {
                    let (base, n) = f.arrays[d];
                    r[base as usize..base as usize + n as usize].fill(0)
                }
                Code::Load => r[d] = r[address(x, r[y])?],
                Code::Store => {
                    let index = address(d, r[x])?;
                    r[index] = r[y]
                }
                Code::Branch => {
                    if r[d] == 0 {
                        frame.pc = x
                    }
                }
                Code::EmptyRange => {
                    // An empty, frozen half-open range has exactly four unit
                    // instructions per taken iteration. Leave the tail to dispatch.
                    if !trace {
                        let count = (r[y] as i64 as i128 - r[x] as i64 as i128).max(0) as u64;
                        let skip = count.min((p.max_fuel - s.fuel_used) / 4);
                        r[x] = r[x].wrapping_add(skip);
                        s.fuel_used += skip * 4;
                    }
                    frame.pc = d;
                }
                Code::Jump => {
                    frame.pc = d;
                    // Identical full frame at the same back edge implies an
                    // identical deterministic cycle. Calls invalidate the snapshot.
                    if d <= pc && !trace && r.len() <= 32 {
                        if let Some((at, old, saved)) = &cycle
                            && *at == pc
                            && saved == r
                        {
                            let cost = s.fuel_used - old;
                            let repeats = (p.max_fuel - s.fuel_used) / cost;
                            s.fuel_used += cost * repeats;
                            cycle = None;
                        } else if let Some((at, old, saved)) = &mut cycle {
                            *at = pc;
                            *old = s.fuel_used;
                            saved.clone_from(r);
                        } else {
                            cycle = Some((pc, s.fuel_used, r.clone()));
                        }
                    }
                }
                Code::Call => {
                    cycle = None;
                    if stack.len() + 1 >= p.max_depth {
                        return Err(fail("DepthExceeded"));
                    }
                    used += bytes;
                    let mut next = Frame::new(self, x, d, p, used, line, s)?;
                    let n = self.chunks[x].params;
                    next.words[..n].copy_from_slice(&r[y..y + n]);
                    stack
                        .try_reserve(1)
                        .map_err(|_| fail("MemoryQuotaExceeded"))?;
                    stack.push(std::mem::replace(frame, next));
                }
                Code::Sin if p.allow_sin => {
                    let value = f64::from_bits(r[x]).sin();
                    if !value.is_finite() {
                        return Err(fail("Overflow"));
                    }
                    r[d] = value.to_bits()
                }
                Code::Sin | Code::Denied => return Err(fail("UnauthorizedCapability")),
                Code::Return => {
                    cycle = None;
                    let v = r[d];
                    if let Some(mut prev) = stack.pop() {
                        used -= prev.bytes(self);
                        prev.words[frame.dest] = v;
                        *frame = prev;
                    } else {
                        return Ok(match f.ret {
                            Type::Float => Value::Float(f64::from_bits(v)),
                            Type::Bool => Value::Bool(v != 0),
                            _ => Value::Int(v as i64),
                        });
                    }
                }
            }
        }
    }
}
struct Frame {
    id: usize,
    pc: usize,
    dest: usize,
    words: Vec<u64>,
}
impl Frame {
    fn bytes(&self, e: &Executable) -> usize {
        size_of::<Self>() + e.chunks[self.id].words as usize * 8
    }
    fn new(
        e: &mut Executable,
        id: usize,
        dest: usize,
        p: &Policy,
        used: usize,
        line: usize,
        stats: &mut Stats,
    ) -> Result<Self> {
        let fail = || {
            Error::new(
                line,
                "MemoryQuotaExceeded",
                "frame exceeds guest memory budget",
            )
        };
        let n = usize::try_from(e.chunks[id].words).map_err(|_| fail())?;
        if n > p
            .max_bytes
            .min(64 * 1024 * 1024)
            .saturating_sub(used + size_of::<Self>())
            / 8
        {
            return Err(fail());
        }
        if p.max_depth == 0 {
            return Err(Error::new(line, "DepthExceeded", "empty call stack budget"));
        }
        // Charge for zeroing large frames even when a declaration is skipped.
        let extra = (n / 64) as u64;
        if extra > p.max_fuel.saturating_sub(stats.fuel_used) {
            return Err(Error::new(line, "FuelExhausted", "frame initialization"));
        }
        stats.fuel_used += extra;
        let mut words = if id == 0 {
            std::mem::take(&mut e.scratch)
        } else {
            Vec::new()
        };
        words.clear();
        words.try_reserve_exact(n).map_err(|_| fail())?;
        words.resize(e.chunks[id].initialized as usize, 0);
        Ok(Self {
            id,
            pc: 0,
            dest,
            words,
        })
    }
}
pub(crate) fn integer(op: Bin, x: i64, y: i64) -> std::result::Result<i64, &'static str> {
    use Bin::*;
    match op {
        Add => x.checked_add(y),
        Sub => x.checked_sub(y),
        Mul => x.checked_mul(y),
        Div | Rem if y == 0 => return Err("DivisionByZero"),
        Div => x.checked_div(y),
        Rem => x.checked_rem(y),
        Lt => Some((x < y).into()),
        Gt => Some((x > y).into()),
        Le => Some((x <= y).into()),
        Ge => Some((x >= y).into()),
        Eq => Some((x == y).into()),
        Ne => Some((x != y).into()),
        And => Some(x & y),
        Or => Some(x | y),
    }
    .ok_or("Overflow")
}
pub(crate) fn real(op: Bin, x: f64, y: f64) -> std::result::Result<u64, &'static str> {
    use Bin::*;
    let v = match op {
        Add => x + y,
        Sub => x - y,
        Mul => x * y,
        Div | Rem if y == 0.0 => return Err("DivisionByZero"),
        Div => x / y,
        Rem => x % y,
        Lt => return Ok((x < y).into()),
        Gt => return Ok((x > y).into()),
        Le => return Ok((x <= y).into()),
        Ge => return Ok((x >= y).into()),
        Eq => return Ok((x == y).into()),
        Ne => return Ok((x != y).into()),
        _ => return Err("TypeMismatch"),
    };
    if v.is_finite() {
        Ok(v.to_bits())
    } else {
        Err("Overflow")
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn eval(src: &str, p: Policy) -> Result<Value> {
        Executable::lower(&crate::frontend::parse(src)?).run(&p, &mut Stats::default(), false)
    }
    #[test]
    fn compute() {
        assert_eq!(
            eval(
                "fn sq(x:i64)->i64{return x*x;} let a=array(4); for i in 0..4{a[i]=sq(i);} return a[3];",
                Policy::default()
            ),
            Ok(Value::Int(9))
        );
        assert_eq!(
            eval(
                "if false {return 2;} else {let a=1;} return 4;",
                Policy::default()
            ),
            Ok(Value::Int(4))
        );
        assert_eq!(
            eval("return 2.5*2.0;", Policy::default()),
            Ok(Value::Float(5.0))
        );
    }
    #[test]
    fn retired_storage_is_empty_and_bounded() -> Result<()> {
        let mut storage = Lowering::default();
        let ir = crate::frontend::parse("let a=array(3);a[1]=7;return a[1];")?;
        let old = Executable::lower(&ir);
        let ptr = old.chunks[0].code.as_ptr();
        old.retire(
            &mut storage,
            #[cfg(feature = "jit")]
            &mut crate::jit::Spare::default(),
        );
        assert!(storage.code.is_empty() && storage.lines.is_empty());
        assert!(storage.arrays.is_empty() && storage.pool.is_empty());
        let ir = crate::frontend::parse("return 9;")?;
        let mut new = Executable::lower_with(&ir, &mut storage);
        assert_eq!(ptr, new.chunks[0].code.as_ptr());
        assert!(new.chunks[0].arrays.is_empty());
        assert_eq!(new.chunks[0].pool, [9]);
        assert_eq!(
            new.run(&Policy::default(), &mut Stats::default(), false)?,
            Value::Int(9)
        );
        new.chunks[0].lines.reserve(257);
        new.retire(
            &mut storage,
            #[cfg(feature = "jit")]
            &mut crate::jit::Spare::default(),
        );
        assert_eq!(storage.code.capacity(), 0);
        Ok(())
    }
    #[test]
    fn guards() {
        for (src, reason) in [
            ("while true {} return 1;", "FuelExhausted"),
            ("return 5/0;", "DivisionByZero"),
            ("let a=array(2);return a[-1];", "OutOfBounds"),
            ("let a=array(4294967295);return 0;", "MemoryQuotaExceeded"),
            ("fn f()->i64{return f();}return f();", "DepthExceeded"),
            (
                "return cap_call(\"net.connect\",1);",
                "UnauthorizedCapability",
            ),
            ("return -9223372036854775808/-1;", "Overflow"),
        ] {
            assert_eq!(
                eval(src, Policy::default()).err().map(|e| e.reason),
                Some(reason)
            );
        }
    }
}

#[cfg(test)]
mod interrupt_tests {
    use super::*;
    #[test]
    fn cancellation_stops_an_active_loop() -> Result<()> {
        let ir = crate::frontend::parse("let i=0;while true{i=i+1;}return i;")?;
        let policy = Policy::default();
        crate::verifier::verify(&ir, &policy, &mut None)?;
        let mut count = 0;
        let mut stats = Stats::default();
        let result = Executable::lower(&ir).run_checked(&policy, &mut stats, false, || {
            count += 1;
            if count == 51 {
                Err(Error::new(0, "Cancelled", "host"))
            } else {
                Ok(())
            }
        });
        assert_eq!(result.err().map(|e| e.reason), Some("Cancelled"));
        assert_eq!(stats.fuel_used, 50);
        Ok(())
    }
}
