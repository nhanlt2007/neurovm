//! Single-pass and optimizing native lowering. Generated functions return the next host operation or
//! a structured trap. Guest calls never recurse on the native stack.
#[cfg(target_arch = "x86_64")]
#[path = "x64.rs"]
mod baseline;
#[cfg(target_arch = "aarch64")]
#[path = "arm64.rs"]
mod baseline;
use crate::{
    Error, Result,
    ir::{Bin, Function, Op, Program, Reg, Type},
    vm::Stats,
};
use cranelift_codegen::ir::{
    AbiParam, InstBuilder, MemFlagsData, Value,
    condcodes::{FloatCC as F, IntCC as C},
    types::{F64, I64},
};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Switch, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Module, default_libcall_names};
const MEM: MemFlagsData = MemFlagsData::new();
const FUEL: i64 = 1;
const OOB: i64 = 2;
const DIV: i64 = 3;
const OVER: i64 = 4;
const INVALID: i64 = 5;

fn fail(e: impl std::fmt::Display) -> Error {
    Error::new(0, "JitError", e.to_string())
}
fn load(b: &mut FunctionBuilder, base: Value, r: Reg) -> Value {
    b.ins().load(I64, MEM, base, i32::from(r) * 8)
}
fn store(b: &mut FunctionBuilder, base: Value, r: Reg, x: Value) {
    b.ins().store(MEM, x, base, i32::from(r) * 8);
}
// Fuel is an SSA variable across native blocks. Commit it to the host on
// every exit, including the exact instruction that reports a trap.
#[derive(Clone, Copy)]
struct Meter {
    address: Value,
    balance: Variable,
}
fn exit(b: &mut FunctionBuilder, meter: Meter, pc: usize, reason: i64) {
    let remaining = b.use_var(meter.balance);
    store(b, meter.address, 0, remaining);
    let result = b.ins().iconst(I64, (reason << 32) | pc as i64);
    b.ins().return_(&[result]);
}
fn guard(b: &mut FunctionBuilder, meter: Meter, cond: Value, pc: usize, reason: i64) {
    let stop = b.create_block();
    let ok = b.create_block();
    b.set_cold_block(stop);
    b.ins().brif(cond, stop, &[], ok, &[]);
    b.switch_to_block(stop);
    exit(b, meter, pc, reason);
    b.switch_to_block(ok);
}
fn integer(b: &mut FunctionBuilder, meter: Meter, pc: usize, op: Bin, x: Value, y: Value) -> Value {
    use Bin::*;
    match op {
        Add | Sub | Mul => {
            let (v, overflow) = match op {
                Add => b.ins().sadd_overflow(x, y),
                Sub => b.ins().ssub_overflow(x, y),
                _ => b.ins().smul_overflow(x, y),
            };
            guard(b, meter, overflow, pc, OVER);
            v
        }
        Div | Rem => {
            let zero = b.ins().icmp_imm_s(C::Equal, y, 0);
            guard(b, meter, zero, pc, DIV);
            let min = b.ins().icmp_imm_s(C::Equal, x, i64::MIN);
            let neg = b.ins().icmp_imm_s(C::Equal, y, -1);
            let overflow = b.ins().band(min, neg);
            guard(b, meter, overflow, pc, OVER);
            if op == Div {
                b.ins().sdiv(x, y)
            } else {
                b.ins().srem(x, y)
            }
        }
        And => b.ins().band(x, y),
        Or => b.ins().bor(x, y),
        _ => {
            let cmp = match op {
                Lt => C::SignedLessThan,
                Gt => C::SignedGreaterThan,
                Le => C::SignedLessThanOrEqual,
                Ge => C::SignedGreaterThanOrEqual,
                Eq => C::Equal,
                _ => C::NotEqual,
            };
            let v = b.ins().icmp(cmp, x, y);
            b.ins().uextend(I64, v)
        }
    }
}
fn real(b: &mut FunctionBuilder, meter: Meter, pc: usize, op: Bin, x: Value, y: Value) -> Value {
    use Bin::*;
    let x = b.ins().bitcast(F64, MEM, x);
    let y = b.ins().bitcast(F64, MEM, y);
    let f = match op {
        Add => b.ins().fadd(x, y),
        Sub => b.ins().fsub(x, y),
        Mul => b.ins().fmul(x, y),
        Div => {
            let zero = b.ins().f64const(0.0);
            let bad = b.ins().fcmp(F::Equal, y, zero);
            guard(b, meter, bad, pc, DIV);
            b.ins().fdiv(x, y)
        }
        _ => {
            let cmp = match op {
                Lt => F::LessThan,
                Gt => F::GreaterThan,
                Le => F::LessThanOrEqual,
                Ge => F::GreaterThanOrEqual,
                Eq => F::Equal,
                _ => F::NotEqual,
            };
            let v = b.ins().fcmp(cmp, x, y);
            return b.ins().uextend(I64, v);
        }
    };
    let bits = b.ins().bitcast(I64, MEM, f);
    let exp = b.ins().band_imm_s(bits, 0x7ff0000000000000_i64);
    let bad = b.ins().icmp_imm_s(C::Equal, exp, 0x7ff0000000000000_i64);
    guard(b, meter, bad, pc, OVER);
    bits
}
fn host(f: &Function, op: &Op) -> bool {
    match *op {
        Op::Call(..) | Op::Return(_) | Op::Cap(..) | Op::Array(_) => true,
        Op::Binary(_, Bin::Rem, x, _) => f.types[x as usize] == Type::Float,
        _ => false,
    }
}
fn emit(b: &mut FunctionBuilder, f: &Function, layout: &[(u64, u32)], trace: bool) {
    let entry = b.create_block();
    b.append_block_params_for_function_params(entry);
    b.switch_to_block(entry);
    let args = b.block_params(entry);
    let (base, fuel, resume, log) = (args[0], args[1], args[2], args[3]);
    let meter = Meter {
        address: fuel,
        balance: b.declare_var(I64),
    };
    let initial = load(b, fuel, 0);
    b.def_var(meter.balance, initial);
    let blocks: Vec<_> = f.code.iter().map(|_| b.create_block()).collect();
    let mut switch = Switch::new();
    switch.set_entry(0, blocks[0]);
    for (pc, i) in f.code.iter().enumerate() {
        if host(f, &i.op) && !matches!(i.op, Op::Return(_)) {
            switch.set_entry((pc + 1) as u128, blocks[pc + 1]);
        }
    }
    let invalid = b.create_block();
    switch.emit(b, resume, invalid);
    b.switch_to_block(invalid);
    exit(b, meter, 0, INVALID);
    for (pc, i) in f.code.iter().enumerate() {
        b.switch_to_block(blocks[pc]);
        if host(f, &i.op) {
            exit(b, meter, pc, 0);
            continue;
        }
        let remaining = b.use_var(meter.balance);
        let empty = b.ins().icmp_imm_s(C::Equal, remaining, 0);
        guard(b, meter, empty, pc, FUEL);
        let next = b.ins().iadd_imm_s(remaining, -1);
        b.def_var(meter.balance, next);
        if trace {
            let count = load(b, log, 0);
            let full = b
                .ins()
                .icmp_imm_s(C::UnsignedGreaterThanOrEqual, count, 1024);
            let record = b.create_block();
            let done = b.create_block();
            b.ins().brif(full, done, &[], record, &[]);
            b.switch_to_block(record);
            let pos = b.ins().iadd_imm_s(count, 1);
            store(b, log, 0, pos);
            let offset = b.ins().ishl_imm_s(pos, 3);
            let addr = b.ins().iadd(log, offset);
            let step = b.ins().iconst(I64, pc as i64);
            store(b, addr, 0, step);
            b.ins().jump(done, &[]);
            b.switch_to_block(done);
        }
        match i.op {
            Op::Const(d, v) => {
                let x = b.ins().iconst(I64, v as i64);
                store(b, base, d, x)
            }
            Op::Copy(d, r) => {
                let x = load(b, base, r);
                store(b, base, d, x)
            }
            Op::Binary(d, op, l, r) => {
                let x = load(b, base, l);
                let y = load(b, base, r);
                let v = if f.types[l as usize] == Type::Float {
                    real(b, meter, pc, op, x, y)
                } else {
                    integer(b, meter, pc, op, x, y)
                };
                store(b, base, d, v)
            }
            Op::Branch(c, t) => {
                let cond = load(b, base, c);
                b.ins().brif(cond, blocks[pc + 1], &[], blocks[t], &[]);
                continue;
            }
            Op::Jump(t) => {
                b.ins().jump(blocks[t], &[]);
                continue;
            }
            Op::Load(v, a, index) | Op::Store(a, index, v) => {
                let (start, n) = layout[a as usize];
                let x = load(b, base, index);
                let invalid = b
                    .ins()
                    .icmp_imm_s(C::UnsignedGreaterThanOrEqual, x, i64::from(n));
                guard(b, meter, invalid, pc, OOB);
                let position = b.ins().iadd_imm_s(x, start as i64);
                let offset = b.ins().ishl_imm_s(position, 3);
                let addr = b.ins().iadd(base, offset);
                if matches!(i.op, Op::Load(..)) {
                    let item = load(b, addr, 0);
                    store(b, base, v, item)
                } else {
                    let item = load(b, base, v);
                    store(b, addr, 0, item)
                }
            }
            _ => {
                exit(b, meter, pc, INVALID);
                continue;
            }
        }
        b.ins().jump(blocks[pc + 1], &[]);
    }
    b.seal_all_blocks();
}

type Entry = unsafe extern "C" fn(*mut u64, *mut u64, u64, *mut u64) -> u64;
struct NativeFn {
    entry: Entry,
    words: u64,
}
pub(crate) struct Native {
    module: Option<JITModule>,
    functions: Vec<NativeFn>,
    trace: bool,
}
impl Native {
    pub(crate) fn compile(p: &Program, trace: bool, optimize: bool) -> Result<Self> {
        let builder = JITBuilder::with_flags(
            &[("opt_level", "speed"), ("enable_verifier", "true")],
            default_libcall_names(),
        )
        .map_err(fail)?;
        let mut native = Self {
            module: Some(JITModule::new(builder)),
            functions: vec![],
            trace,
        };
        let module = native
            .module
            .as_mut()
            .ok_or_else(|| fail("missing native module"))?;
        if module.target_config().pointer_type() != I64 {
            return Err(fail("requires a 64-bit host"));
        }
        let mut ids = vec![];
        let mut fc = FunctionBuilderContext::new();
        for f in p.functions() {
            let mut ctx = module.make_context();
            ctx.func.signature.params.extend([AbiParam::new(I64); 4]);
            ctx.func.signature.returns.push(AbiParam::new(I64));
            let id = module
                .declare_anonymous_function(&ctx.func.signature)
                .map_err(fail)?;
            let (layout, _, words) = crate::vm::layout(f);
            // Compact, position-independent leaf functions. The
            // Cranelift IR path remains selectable for optimization and tracing.
            // At most 4096 instructions keeps ARM64 resume PCs within imm12.
            // Structural verification limits register indices to 0..1024.
            #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
            if !optimize && !trace && f.code.len() <= 4096 {
                let bytes = baseline::assemble(f, &layout)?;
                module
                    .define_function_bytes(id, 16, &bytes, &[])
                    .map_err(fail)?;
                ids.push((id, words));
                continue;
            }
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fc);
            emit(&mut b, f, &layout, trace);
            b.finalize(module.target_config());
            module.define_function(id, &mut ctx).map_err(fail)?;
            ids.push((id, words));
        }
        module.finalize_definitions().map_err(fail)?;
        for (id, words) in ids {
            let ptr = module.get_finalized_function(id);
            // SAFETY: all definitions have four native 64-bit C ABI parameters and
            // one u64 return. The owning module outlives all uses of its private entries.
            let entry = unsafe { std::mem::transmute::<*const u8, Entry>(ptr) };
            native.functions.push(NativeFn { entry, words });
        }
        Ok(native)
    }
    pub(crate) fn dispatch(
        &self,
        id: usize,
        pc: usize,
        words: &mut [u64],
        remaining: &mut u64,
        stats: &mut Stats,
    ) -> Result<(usize, Option<&'static str>)> {
        let fun = self
            .functions
            .get(id)
            .ok_or_else(|| fail("unknown function"))?;
        if words.len() as u64 != fun.words {
            return Err(fail("frame layout mismatch"));
        }
        let mut trace = self.trace.then(|| Box::new([0u64; 1025]));
        let log = trace
            .as_mut()
            .map_or(std::ptr::null_mut(), |v| v.as_mut_ptr());
        // SAFETY: validation bounds all constant word offsets. Every dynamic
        // access has an unsigned guard before address generation. Buffers are
        // distinct and live through this call. Only traced code touches log.
        let status = unsafe { (fun.entry)(words.as_mut_ptr(), remaining, pc as u64, log) };
        if let Some(log) = trace {
            for step in log
                .iter()
                .skip(1)
                .take(log[0] as usize)
                .take(1024 - stats.steps.len())
            {
                stats.steps.push((id, *step as usize));
            }
        }
        let reason = match (status >> 32) as i64 {
            0 => None,
            FUEL => Some("FuelExhausted"),
            OOB => Some("OutOfBounds"),
            DIV => Some("DivisionByZero"),
            OVER => Some("Overflow"),
            _ => return Err(fail("invalid native continuation")),
        };
        Ok((status as u32 as usize, reason))
    }
}
impl Drop for Native {
    fn drop(&mut self) {
        if let Some(m) = self.module.take() {
            // SAFETY: no entry points are exported and dispatch borrows this owner.
            unsafe { m.free_memory() }
        }
    }
}
