//! Check the compiler/VM contract before indexing data-flow tables or packing PCs.
use crate::{Error, Result, ir::*};
use Type::{Bool, Float, Int};

pub(super) fn validate(p: &Program) -> Result<()> {
    if p.functions.is_empty() || p.functions.len() > 128 {
        return Err(Error::new(1, "InvalidIR", "invalid function count"));
    }
    for (id, f) in p.functions.iter().enumerate() {
        if f.code.is_empty()
            || f.code.len() > u16::MAX as usize
            || f.types.is_empty()
            || f.types.len() > 1024
            || f.params > f.types.len()
            || (id == 0 && f.params != 0)
            || matches!(f.ret, Type::Array(_))
            || f.types[..f.params]
                .iter()
                .any(|t| matches!(t, Type::Array(_)))
        {
            return Err(Error::new(1, "InvalidIR", "invalid frame or signature"));
        }
        for (pc, i) in f.code.iter().enumerate() {
            if i.op
                .successors(pc)
                .into_iter()
                .flatten()
                .any(|t| t >= f.code.len())
                || !typed(p, id, f, &i.op)
            {
                return Err(Error::new(
                    i.line,
                    "InvalidIR",
                    format!("function {id} pc {pc}"),
                ));
            }
        }
    }
    Ok(())
}
fn typed(p: &Program, id: usize, f: &Function, op: &Op) -> bool {
    let ty = |r: Reg| f.types.get(usize::from(r)).copied();
    let scalar = |r| matches!(ty(r), Some(Int | Float | Bool));
    let array = |r| matches!(ty(r), Some(Type::Array(_)));
    match *op {
        Op::Const(r, v) => match ty(r) {
            Some(Bool) => v <= 1,
            Some(Float) => f64::from_bits(v).is_finite(),
            Some(Int) => true,
            _ => false,
        },
        Op::Copy(d, x) => scalar(x) && ty(d) == ty(x),
        Op::Binary(d, b, x, y) => {
            if !scalar(x) || ty(x) != ty(y) {
                return false;
            }
            match b {
                Bin::Eq | Bin::Ne => ty(d) == Some(Bool),
                Bin::And | Bin::Or => ty(x) == Some(Bool) && ty(d) == Some(Bool),
                Bin::Gt | Bin::Lt | Bin::Ge | Bin::Le => ty(x) != Some(Bool) && ty(d) == Some(Bool),
                _ => ty(x) != Some(Bool) && ty(d) == ty(x),
            }
        }
        Op::Array(a) => array(a),
        Op::Load(v, a, x) | Op::Store(a, x, v) => {
            array(a) && ty(x) == Some(Int) && ty(v) == Some(Int)
        }
        Op::Branch(c, _) => ty(c) == Some(Bool),
        Op::Jump(_) => true,
        Op::Call(d, target, start) => {
            let n = usize::from(target);
            if n == 0 || (id != 0 && n > id) {
                return false;
            }
            let Some(callee) = p.functions.get(n) else {
                return false;
            };
            let base = usize::from(start);
            let Some(params) = callee.types.get(..callee.params) else {
                return false;
            };
            ty(d) == Some(callee.ret) && f.types.get(base..base + params.len()) == Some(params)
        }
        Op::Cap(d, ref name, x) => {
            ty(d) == Some(Float) && scalar(x) && (name != "math.sin" || ty(x) == Some(Float))
        }
        Op::Return(v) => ty(v) == Some(f.ret),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_inconsistent_compiler_output() -> Result<()> {
        for op in [
            Op::Jump(2),
            Op::Branch(0, 0),
            Op::Copy(0, 1),
            Op::Return(3),
            Op::Call(0, 2, 0),
            Op::Load(0, 0, 0),
        ] {
            let mut ir = crate::frontend::parse("return 1;")?;
            ir.functions[0].code[0].op = op;
            assert!(validate(&ir).is_err());
        }
        Ok(())
    }
}
