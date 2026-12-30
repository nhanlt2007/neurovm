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
#[cfg(all(target_arch = "aarch64", target_os = "linux"))]
use cranelift_jit::{BranchProtection, JITMemoryKind, JITMemoryProvider, SystemMemoryProvider};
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
// Small while loops can reach a fixed point. Return the back edge to the
// same exact-state and fuel accounting used by the interpreter. Counted
// loops stay native unless the body is empty. The host dispatches the jump
// itself, so the only permitted continuation for it is the verified target.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
fn baseline_exit(f: &Function, pc: usize) -> Option<usize> {
    let op = &f.code[pc].op;
    match *op {
        Op::Jump(t) if t <= pc && pc - t <= 12 => {
            let counted = f.counted.contains(&pc);
            ((counted && pc == t + 3) || (!counted && f.types.len() <= 32 && f.array_words == 0))
                .then_some(t)
        }
        Op::Return(_) => None,
        _ if host(f, op) => Some(pc + 1),
        _ => None,
    }
}

enum Pages {
    Optimized(Option<Box<JITModule>>),
    #[cfg(all(target_arch = "aarch64", target_os = "linux"))]
    Baseline(Box<SystemMemoryProvider>, *const u8),
    #[cfg(not(all(target_arch = "aarch64", target_os = "linux")))]
    Private(region::Allocation),
}
impl Drop for Pages {
    fn drop(&mut self) {
        // SAFETY: function pointers never escape Native and all dispatches
        // borrow it. This also releases partial allocations on compilation errors.
        unsafe {
            match self {
                Self::Optimized(m) => {
                    if let Some(module) = m.take() {
                        module.free_memory()
                    }
                }
                #[cfg(all(target_arch = "aarch64", target_os = "linux"))]
                Self::Baseline(m, _) => m.free_memory(),
                #[cfg(not(all(target_arch = "aarch64", target_os = "linux")))]
                Self::Private(_) => {} // Allocation owns and unmaps its pages.
            }
        }
    }
}
/// Reuse only the empty label and relocation containers for small leaves.
/// A failed emission or relocation drops the in-progress assembler.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
#[derive(Default)]
struct Assembly {
    empty: Option<(baseline::Asm, Vec<dynasmrt::DynamicLabel>)>,
}
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
impl Assembly {
    const LIMIT: usize = 128;
    fn begin(&mut self, n: usize) -> (baseline::Asm, Vec<dynasmrt::DynamicLabel>) {
        if n <= Self::LIMIT
            && let Some((mut a, labels)) = self.empty.take()
        {
            a.reserve_ops(128 + 48 * n);
            return (a, labels);
        }
        (
            baseline::Asm::new_with_capacity(0, 128 + 48 * n, 0, 0, n + 8, 0, 16 + 2 * n),
            Vec::with_capacity(n),
        )
    }
    fn finish(
        &mut self,
        n: usize,
        mut a: baseline::Asm,
        mut labels: Vec<dynasmrt::DynamicLabel>,
    ) -> Result<Vec<u8>> {
        if n > Self::LIMIT {
            return a.finalize().map_err(fail);
        }
        // take resolves all branches, drains relocations, resets the registry,
        // and transfers ownership of all instruction bytes to this build.
        let bytes = a.take().map_err(fail)?;
        labels.clear();
        self.empty = Some((a, labels));
        Ok(bytes)
    }
}

/// One detached, non-executable page per resident. No function pointer or
/// compiled image survives retirement. Linux ARM64 keeps the BTI provider.
#[derive(Default)]
pub(crate) struct Spare {
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    assembly: Assembly,
    #[cfg(not(all(target_arch = "aarch64", target_os = "linux")))]
    writable: Option<Pages>,
}

impl Spare {
    pub(crate) fn retire(&mut self, native: Native) {
        #[cfg(all(target_arch = "aarch64", target_os = "linux"))]
        drop(native);
        #[cfg(not(all(target_arch = "aarch64", target_os = "linux")))]
        {
            use region::Protection;
            let Native {
                _pages: mut pages,
                functions,
                ..
            } = native;
            drop(functions);
            let Pages::Private(block) = &mut pages else {
                return;
            };
            if self.writable.is_some() || block.len() != region::page::size() {
                return;
            }
            let ptr = block.as_mut_ptr::<u8>();
            // SAFETY: ownership has been transferred out of the evicted slot.
            // No dispatch can borrow it and its only entry table was dropped.
            // On OS refusal, drop the mapping without writing or retaining it.
            unsafe {
                if region::protect(ptr, block.len(), Protection::READ_WRITE).is_err() {
                    return;
                }
                ptr.write_bytes(0, block.len());
            }
            self.writable = Some(pages);
        }
    }
}

impl Pages {
    // Linux ARM64 needs Cranelift's PROT_BTI finalization. Elsewhere a
    // single private allocation avoids the Windows file mapping and its
    // shared view. Only this function can write baseline machine code.
    fn seal(image: &[u8], _spare: &mut Spare) -> Result<Self> {
        if image.is_empty() {
            return Err(fail("empty native image"));
        }
        #[cfg(all(target_arch = "aarch64", target_os = "linux"))]
        {
            let mut memory = Box::new(SystemMemoryProvider::new());
            let dst = memory
                .allocate(image.len(), 16, JITMemoryKind::Executable)
                .map_err(fail)?;
            if dst.is_null() {
                return Err(fail("missing code allocation"));
            }
            // SAFETY: image is disjoint from this new writable allocation.
            unsafe { std::ptr::copy_nonoverlapping(image.as_ptr(), dst, image.len()) };
            let result = memory.finalize(BranchProtection::BTI);
            let pages = Self::Baseline(memory, dst);
            result.map_err(fail)?;
            Ok(pages)
        }
        #[cfg(not(all(target_arch = "aarch64", target_os = "linux")))]
        {
            use region::Protection;
            let mut pages = match (image.len() <= region::page::size())
                .then(|| _spare.writable.take())
                .flatten()
            {
                Some(pages) => pages,
                None => {
                    Self::Private(region::alloc(image.len(), Protection::READ_WRITE).map_err(fail)?)
                }
            };
            let Self::Private(block) = &mut pages else {
                return Err(fail("invalid code owner"));
            };
            let dst = block.as_mut_ptr::<u8>();
            if dst.is_null() || block.len() < image.len() {
                return Err(fail("invalid code allocation"));
            }
            // SAFETY: the mapping is private, disjoint and writable for the
            // entire image. Publish no pointer until the RX transition and
            // instruction-cache synchronization have both succeeded.
            unsafe {
                std::ptr::copy_nonoverlapping(image.as_ptr(), dst, image.len());
                icache::clear_cache(dst.cast(), block.len()).map_err(fail)?;
                region::protect(dst, block.len(), Protection::READ_EXECUTE).map_err(fail)?;
            }
            icache::pipeline_flush_mt().map_err(fail)?;
            Ok(pages)
        }
    }
}
pub(crate) struct Native {
    _pages: Pages,
    functions: Vec<NativeFn>,
    trace: bool,
}
impl Native {
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    fn baseline(p: &Program, code: &crate::vm::Executable, spare: &mut Spare) -> Result<Self> {
        // Position-independent functions share one page-aligned image.
        // The first assembler buffer becomes the image without another copy.
        let mut image = Vec::<u8>::new();
        let mut pending = Vec::with_capacity(p.functions().len());
        for (id, f) in p.functions().iter().enumerate() {
            let (arrays, words) = code.native_layout(id);
            let bytes = baseline::assemble(f, arrays, &mut spare.assembly)?;
            if bytes.is_empty() {
                return Err(fail("empty native function"));
            }
            let offset = image.len().next_multiple_of(16);
            pending.push((offset, words));
            if image.is_empty() {
                image = bytes;
            } else {
                image.resize(offset, 0);
                image.extend_from_slice(&bytes);
            }
        }
        let pages = Pages::seal(&image, spare)?;
        let base = match &pages {
            #[cfg(all(target_arch = "aarch64", target_os = "linux"))]
            Pages::Baseline(_, ptr) => *ptr,
            #[cfg(not(all(target_arch = "aarch64", target_os = "linux")))]
            Pages::Private(block) => block.as_ptr::<u8>(),
            Pages::Optimized(_) => return Err(fail("invalid code owner")),
        };
        let functions = pending
            .into_iter()
            .map(|(offset, words)| {
                // SAFETY: each offset was recorded at the start of a nonempty,
                // aligned Entry leaf. Native owns the sealed image until drop.
                let entry = unsafe { std::mem::transmute::<*const u8, Entry>(base.add(offset)) };
                NativeFn { entry, words }
            })
            .collect();
        Ok(Self {
            _pages: pages,
            functions,
            trace: false,
        })
    }

    pub(crate) fn compile(
        p: &Program,
        code: &crate::vm::Executable,
        trace: bool,
        optimize: bool,
        spare: &mut Spare,
    ) -> Result<Self> {
        // ARM64 resume PCs must fit imm12. The structural verifier bounds
        // register indices to 0..1024. Tracing uses the optimizing backend.
        #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
        if !optimize && !trace && p.functions().iter().all(|f| f.code.len() <= 4096) {
            return Self::baseline(p, code, spare);
        }
        Self::optimizing(p, code, trace)
    }
    // Avoid touching the optimizing compiler's stack frame in baseline mode.
    #[inline(never)]
    fn optimizing(p: &Program, code: &crate::vm::Executable, trace: bool) -> Result<Self> {
        let builder = JITBuilder::with_flags(
            &[("opt_level", "speed"), ("enable_verifier", "true")],
            default_libcall_names(),
        )
        .map_err(fail)?;
        let mut pages = Pages::Optimized(Some(Box::new(JITModule::new(builder))));
        let Pages::Optimized(Some(module)) = &mut pages else {
            return Err(fail("missing native module"));
        };
        let mut functions = Vec::with_capacity(p.functions().len());
        if module.target_config().pointer_type() != I64 {
            return Err(fail("requires a 64-bit host"));
        }
        let mut ids = vec![];
        let mut fc = FunctionBuilderContext::new();
        for (index, f) in p.functions().iter().enumerate() {
            let mut ctx = module.make_context();
            ctx.func.signature.params.extend([AbiParam::new(I64); 4]);
            ctx.func.signature.returns.push(AbiParam::new(I64));
            let id = module
                .declare_anonymous_function(&ctx.func.signature)
                .map_err(fail)?;
            let (layout, words) = code.native_layout(index);
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fc);
            emit(&mut b, f, layout, trace);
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
            functions.push(NativeFn { entry, words });
        }
        Ok(Self {
            _pages: pages,
            functions,
            trace,
        })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    fn empty_assembler_matches_fresh_emission() -> Result<()> {
        let mut scratch = Assembly::default();
        for i in [1, 2, 6, 45, 8, 3, 60, 4, 1] {
            let src = format!(
                "let x=0;{}if x>1{{return 77/x;}}return 1;",
                "x=x+1;".repeat(i)
            );
            let ir = crate::frontend::parse(&src)?;
            crate::verifier::verify(&ir, &crate::Policy::default(), &mut None)?;
            let f = &ir.functions()[0];
            let expected = baseline::assemble(f, &[], &mut Assembly::default())?;
            let actual = baseline::assemble(f, &[], &mut scratch)?;
            assert_eq!(actual, expected);
        }
        Ok(())
    }

    #[test]
    #[cfg(not(all(target_arch = "aarch64", target_os = "linux")))]
    fn retired_page_is_wiped_and_resealed() -> Result<()> {
        let mut pool = Spare::default();
        let mut previous = None;
        for src in ["return 41+1;", "return 9;", "return 3*7;"] {
            let ir = crate::frontend::parse(src)?;
            crate::verifier::verify(&ir, &crate::Policy::default(), &mut None)?;
            let code = crate::vm::Executable::lower(&ir);
            let native = Native::compile(&ir, &code, false, false, &mut pool)?;
            let addr = native.functions[0].entry as *const u8;
            assert!(pool.writable.is_none());
            if let Some(old) = previous {
                assert_eq!(addr, old);
            }
            assert_eq!(
                region::query(addr).map_err(fail)?.protection(),
                region::Protection::READ_EXECUTE
            );
            previous = Some(addr);
            pool.retire(native);
            let Some(Pages::Private(page)) = &pool.writable else {
                return Err(fail("missing writable page"));
            };
            assert_eq!(
                region::query(page.as_ptr::<u8>())
                    .map_err(fail)?
                    .protection(),
                region::Protection::READ_WRITE
            );
            // SAFETY: this test owns the spare and just established that it is readable.
            let bytes = unsafe { std::slice::from_raw_parts(page.as_ptr::<u8>(), page.len()) };
            assert!(bytes.iter().all(|b| *b == 0));
        }
        Ok(())
    }
    #[test]
    fn published_code_is_read_execute() -> Result<()> {
        let ir = crate::frontend::parse("fn inc(x:i64)->i64{return x+1;}return inc(41);")?;
        crate::verifier::verify(&ir, &crate::Policy::default(), &mut None)?;
        let code = crate::vm::Executable::lower(&ir);
        for optimize in [false, true] {
            let native = Native::compile(&ir, &code, false, optimize, &mut Spare::default())?;
            assert_eq!(native.functions.len(), 2);
            for f in &native.functions {
                let page = region::query(f.entry as *const u8).map_err(fail)?;
                assert_eq!(page.protection(), region::Protection::READ_EXECUTE);
            }
        }
        Ok(())
    }
}
