//! Leaf functions using only volatile registers common to Win64 and SysV.
//! rcx: frame, r11: fuel address, r10: balance, r8: resume/current PC.
//! All jumps target assembler labels. Guest values are data only.
use super::{
    Bin, DIV, FUEL, Function, INVALID, OOB, OVER, Op, Reg, Result, Type, baseline_exit, fail,
};
use dynasmrt::{DynasmApi, DynasmLabelApi, VecAssembler, dynasm, x64::X64Relocation};
pub(super) type Asm = VecAssembler<X64Relocation>;
fn off(r: Reg) -> i32 {
    i32::from(r) * 8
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
    let error = a.new_dynamic_label();
    labels.extend(f.code.iter().map(|_| a.new_dynamic_label()));
    // ENDBR64 (also a no-op on CPUs without CET).
    dynasm!(a; .arch x64; .bytes [0xf3,0x0f,0x1e,0xfa]);
    #[cfg(windows)]
    dynasm!(a; .arch x64; mov r11,rdx);
    #[cfg(not(windows))]
    dynasm!(a; .arch x64; mov rcx,rdi; mov r11,rsi; mov r8,rdx);
    dynasm!(a; .arch x64; mov r10,[r11]; test r8,r8; jz =>labels[0]);
    for pc in 0..n {
        if let Some(resume) = baseline_exit(f, pc) {
            dynasm!(a; .arch x64; cmp r8,resume as i32; je =>labels[resume]);
        }
    }
    dynasm!(a; .arch x64; mov r8,QWORD INVALID<<32; jmp =>finish);
    for (pc, inst) in f.code.iter().enumerate() {
        dynasm!(a; .arch x64; =>labels[pc]; mov r8d,pc as i32);
        if matches!(inst.op, Op::Return(_)) || baseline_exit(f, pc).is_some() {
            dynasm!(a; .arch x64; jmp =>finish);
            continue;
        }
        dynasm!(a; .arch x64; test r10,r10; jz =>empty; dec r10);
        match inst.op {
            // An immediate memory store sign-extends its i32 operand.
            Op::Const(d, v) if i32::try_from(v as i64).is_ok() => {
                dynasm!(a; .arch x64; mov QWORD [rcx+off(d)],v as i32)
            }
            Op::Const(d, v) => dynasm!(a; .arch x64; mov rax,QWORD v as i64; mov [rcx+off(d)],rax),
            Op::Copy(d, x) => dynasm!(a; .arch x64; mov rax,[rcx+off(x)]; mov [rcx+off(d)],rax),
            Op::Binary(d, op, x, y) => {
                if f.types[x as usize] == Type::Float {
                    dynasm!(a; .arch x64; movsd xmm0,[rcx+off(x)]; movsd xmm1,[rcx+off(y)]);
                    match op {
                        Add => dynasm!(a; .arch x64; addsd xmm0,xmm1),
                        Sub => dynasm!(a; .arch x64; subsd xmm0,xmm1),
                        Mul => dynasm!(a; .arch x64; mulsd xmm0,xmm1),
                        Div => {
                            dynasm!(a; .arch x64; xorpd xmm2,xmm2; ucomisd xmm1,xmm2; je =>divzero; divsd xmm0,xmm1)
                        }
                        _ => {
                            dynasm!(a; .arch x64; ucomisd xmm0,xmm1);
                            compare(&mut a, op, true)?;
                            dynasm!(a; .arch x64; mov [rcx+off(d)],rax);
                            continue;
                        }
                    }
                    dynasm!(a; .arch x64; movq rax,xmm0; mov rdx,rax; shr rdx,52; and edx,2047; cmp edx,2047; je =>overflow);
                } else {
                    dynasm!(a; .arch x64; mov rax,[rcx+off(x)]; mov r9,[rcx+off(y)]);
                    match op {
                        Add => dynasm!(a; .arch x64; add rax,r9; jo =>overflow),
                        Sub => dynasm!(a; .arch x64; sub rax,r9; jo =>overflow),
                        Mul => dynasm!(a; .arch x64; imul rax,r9; jo =>overflow),
                        Div | Rem => {
                            let safe = a.new_dynamic_label();
                            dynasm!(a; .arch x64
                                ; test r9,r9
                                ; jz =>divzero
                                ; cmp r9,-1
                                ; jne =>safe
                                ; mov rdx,QWORD i64::MIN
                                ; cmp rax,rdx
                                ; je =>overflow
                                ; =>safe
                                ; cqo
                                ; idiv r9
                            );
                            if op == Rem {
                                dynasm!(a; .arch x64; mov rax,rdx)
                            }
                        }
                        And => dynasm!(a; .arch x64; and rax,r9),
                        Or => dynasm!(a; .arch x64; or rax,r9),
                        _ => {
                            dynasm!(a; .arch x64; cmp rax,r9);
                            compare(&mut a, op, false)?
                        }
                    }
                }
                dynasm!(a; .arch x64; mov [rcx+off(d)],rax);
            }
            Op::Load(v, arr, i) | Op::Store(arr, i, v) => {
                let (base, n) = layout[arr as usize];
                dynasm!(a; .arch x64
                    ; mov rax,[rcx+off(i)]
                    ; mov edx,n as i32
                    ; cmp rax,rdx
                    ; jae =>bounds
                    ; mov rdx,QWORD base as i64
                    ; add rax,rdx
                );
                if matches!(inst.op, Op::Load(..)) {
                    dynasm!(a; .arch x64; mov r9,[rcx+rax*8]; mov [rcx+off(v)],r9)
                } else {
                    dynasm!(a; .arch x64; mov r9,[rcx+off(v)]; mov [rcx+rax*8],r9)
                }
            }
            Op::Branch(c, t) => dynasm!(a; .arch x64; cmp QWORD [rcx+off(c)],0; je =>labels[t]),
            Op::Jump(t) => dynasm!(a; .arch x64; jmp =>labels[t]),
            _ => return Err(fail("unsupported baseline operation")),
        }
    }
    dynasm!(a; .arch x64
        ; =>empty; mov rax,QWORD FUEL<<32; jmp =>error
        ; =>bounds; mov rax,QWORD OOB<<32; jmp =>error
        ; =>divzero; mov rax,QWORD DIV<<32; jmp =>error
        ; =>overflow; mov rax,QWORD OVER<<32
        ; =>error; or r8,rax
        ; =>finish; mov [r11],r10; mov rax,r8; ret
    );
    scratch.finish(n, a, labels)
}
fn compare(a: &mut Asm, op: Bin, float: bool) -> Result<()> {
    match op {
        Bin::Eq => dynasm!(a; .arch x64; sete al),
        Bin::Ne => dynasm!(a; .arch x64; setne al),
        Bin::Lt if float => dynasm!(a; .arch x64; setb al),
        Bin::Le if float => dynasm!(a; .arch x64; setbe al),
        Bin::Gt if float => dynasm!(a; .arch x64; seta al),
        Bin::Ge if float => dynasm!(a; .arch x64; setae al),
        Bin::Lt => dynasm!(a; .arch x64; setl al),
        Bin::Le => dynasm!(a; .arch x64; setle al),
        Bin::Gt => dynasm!(a; .arch x64; setg al),
        Bin::Ge => dynasm!(a; .arch x64; setge al),
        _ => return Err(fail("invalid comparison")),
    }
    dynasm!(a; .arch x64; movzx eax,al);
    Ok(())
}
