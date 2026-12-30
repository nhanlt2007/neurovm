//! AAPCS64 leaf. x0 is the frame base, x1 points to fuel, x2 holds the
//! continuation then the current PC, x3 is remaining fuel. No guest calls.
use super::{
    Bin, DIV, FUEL, Function, INVALID, OOB, OVER, Op, Reg, Result, Type, baseline_exit, fail,
};
use dynasmrt::{DynasmApi, DynasmLabelApi, VecAssembler, aarch64::Aarch64Relocation, dynasm};
pub(super) type Asm = VecAssembler<Aarch64Relocation>;
fn off(r: Reg) -> u32 {
    u32::from(r) * 8
}
fn literal(a: &mut Asm, value: u64) {
    // MOVZ initializes all four lanes. Only patch nonzero upper lanes.
    dynasm!(a; .arch aarch64; movz x6, #(value & 65535) as u32);
    if value >> 16 == 0 {
        return;
    }
    if value & 0xffff_0000 != 0 {
        dynasm!(a; .arch aarch64; movk x6, #((value >> 16) & 65535) as u32, LSL #16);
    }
    if value & 0xffff_0000_0000 != 0 {
        dynasm!(a; .arch aarch64; movk x6, #((value >> 32) & 65535) as u32, LSL #32);
    }
    if value >> 48 != 0 {
        dynasm!(a; .arch aarch64; movk x6, #(value >> 48) as u32, LSL #48);
    }
}
pub(super) fn assemble(
    f: &Function,
    layout: &[(u64, u32)],
    scratch: &mut super::Assembly,
) -> Result<Vec<u8>> {
    use Bin::*;
    let n = f.code.len();
    let (mut a, mut labels) = scratch.begin(n);
    let finish = a.new_dynamic_label();
    let empty = a.new_dynamic_label();
    let bounds = a.new_dynamic_label();
    let divzero = a.new_dynamic_label();
    let overflow = a.new_dynamic_label();
    let invalid = a.new_dynamic_label();
    labels.extend(f.code.iter().map(|_| a.new_dynamic_label()));
    // BTI c is a hint on machines without branch target identification.
    dynasm!(a; .arch aarch64; hint #34; ldr x3,[x1]; cbz x2,=>labels[0]);
    for pc in 0..n {
        if let Some(resume) = baseline_exit(f, pc) {
            dynasm!(a; .arch aarch64; cmp x2,#resume as u32; b.eq =>labels[resume]);
        }
    }
    dynasm!(a; .arch aarch64; b =>invalid);
    for (pc, inst) in f.code.iter().enumerate() {
        dynasm!(a; .arch aarch64; =>labels[pc]; movz x2,#pc as u32);
        if matches!(inst.op, Op::Return(_)) || baseline_exit(f, pc).is_some() {
            dynasm!(a; .arch aarch64; b =>finish);
            continue;
        }
        dynasm!(a; .arch aarch64; cbz x3,=>empty; sub x3,x3,#1);
        match inst.op {
            Op::Const(d, v) => {
                literal(&mut a, v);
                dynasm!(a; .arch aarch64; str x6,[x0,#off(d)]);
            }
            Op::Copy(d, v) => dynasm!(a; .arch aarch64; ldr x4,[x0,#off(v)]; str x4,[x0,#off(d)]),
            Op::Binary(d, op, x, y) => {
                dynasm!(a; .arch aarch64; ldr x4,[x0,#off(x)]; ldr x5,[x0,#off(y)]);
                if f.types[x as usize] == Type::Float {
                    dynasm!(a; .arch aarch64; fmov d0,x4; fmov d1,x5);
                    match op {
                        Add => dynasm!(a; .arch aarch64; fadd d0,d0,d1),
                        Sub => dynasm!(a; .arch aarch64; fsub d0,d0,d1),
                        Mul => dynasm!(a; .arch aarch64; fmul d0,d0,d1),
                        Div => {
                            dynasm!(a; .arch aarch64; fcmp d1,#0.0; b.eq =>divzero; fdiv d0,d0,d1)
                        }
                        _ => {
                            dynasm!(a; .arch aarch64; fcmp d0,d1);
                            compare(&mut a, op)?;
                            dynasm!(a; .arch aarch64; str x4,[x0,#off(d)]);
                            continue;
                        }
                    }
                    dynasm!(a; .arch aarch64; fmov x4,d0; ubfx x6,x4,#52,#11; cmp x6,#2047; b.eq =>overflow);
                } else {
                    match op {
                        Add => dynasm!(a; .arch aarch64; adds x4,x4,x5; b.vs =>overflow),
                        Sub => dynasm!(a; .arch aarch64; subs x4,x4,x5; b.vs =>overflow),
                        Mul => {
                            dynasm!(a; .arch aarch64; smulh x6,x4,x5; mul x4,x4,x5; cmp x6,x4,ASR #63; b.ne =>overflow)
                        }
                        Div | Rem => {
                            let safe = a.new_dynamic_label();
                            dynasm!(a; .arch aarch64
                                ; cbz x5,=>divzero
                                ; cmn x5,#1
                                ; b.ne =>safe
                                ; movz x6,#32768,LSL #48
                                ; cmp x4,x6
                                ; b.eq =>overflow
                                ; =>safe
                                ; sdiv x6,x4,x5
                            );
                            if op == Div {
                                dynasm!(a; .arch aarch64; mov x4,x6)
                            } else {
                                dynasm!(a; .arch aarch64; msub x4,x6,x5,x4)
                            }
                        }
                        And => dynasm!(a; .arch aarch64; and x4,x4,x5),
                        Or => dynasm!(a; .arch aarch64; orr x4,x4,x5),
                        _ => {
                            dynasm!(a; .arch aarch64; cmp x4,x5);
                            compare(&mut a, op)?
                        }
                    }
                }
                dynasm!(a; .arch aarch64; str x4,[x0,#off(d)]);
            }
            Op::Load(v, arr, i) | Op::Store(arr, i, v) => {
                let (base, n) = layout[arr as usize];
                literal(&mut a, u64::from(n));
                dynasm!(a; .arch aarch64; ldr x4,[x0,#off(i)]; cmp x4,x6; b.hs =>bounds);
                literal(&mut a, base);
                dynasm!(a; .arch aarch64; add x4,x4,x6);
                if matches!(inst.op, Op::Load(..)) {
                    dynasm!(a; .arch aarch64; ldr x5,[x0,x4,LSL #3]; str x5,[x0,#off(v)]);
                } else {
                    dynasm!(a; .arch aarch64; ldr x5,[x0,#off(v)]; str x5,[x0,x4,LSL #3]);
                }
            }
            Op::Branch(c, t) => dynasm!(a; .arch aarch64; ldr x4,[x0,#off(c)]; cbz x4,=>labels[t]),
            Op::Jump(t) => dynasm!(a; .arch aarch64; b =>labels[t]),
            _ => return Err(fail("unsupported baseline operation")),
        }
    }
    dynasm!(a; .arch aarch64
        ; =>invalid; movz x2,#INVALID as u32,LSL #32; b =>finish
        ; =>empty; movk x2,#FUEL as u32,LSL #32; b =>finish
        ; =>bounds; movk x2,#OOB as u32,LSL #32; b =>finish
        ; =>divzero; movk x2,#DIV as u32,LSL #32; b =>finish
        ; =>overflow; movk x2,#OVER as u32,LSL #32
        ; =>finish; str x3,[x1]; mov x0,x2; ret
    );
    scratch.finish(n, a, labels)
}
fn compare(a: &mut Asm, op: Bin) -> Result<()> {
    match op {
        Bin::Lt => dynasm!(a; .arch aarch64; cset x4,lt),
        Bin::Le => dynasm!(a; .arch aarch64; cset x4,le),
        Bin::Gt => dynasm!(a; .arch aarch64; cset x4,gt),
        Bin::Ge => dynasm!(a; .arch aarch64; cset x4,ge),
        Bin::Eq => dynasm!(a; .arch aarch64; cset x4,eq),
        Bin::Ne => dynasm!(a; .arch aarch64; cset x4,ne),
        _ => return Err(fail("invalid comparison")),
    }
    Ok(())
}
