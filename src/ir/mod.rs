//! Instruction-level control flow graph. Branch destinations are local PCs.
pub type Reg = u16;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    Int,
    Float,
    Bool,
    Array(u32),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bin {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    And,
    Or,
}
#[derive(Clone, Debug)]
pub enum Op {
    Const(Reg, u64),
    Copy(Reg, Reg),
    Binary(Reg, Bin, Reg, Reg),
    Array(Reg),
    Load(Reg, Reg, Reg),
    Store(Reg, Reg, Reg),
    Branch(Reg, usize),
    Jump(usize),
    Call(Reg, u16, Reg),
    Cap(Reg, String, Reg),
    Return(Reg),
}
impl Op {
    pub fn successors(&self, pc: usize) -> [Option<usize>; 2] {
        match self {
            Self::Return(_) => [None, None],
            Self::Jump(t) => [Some(*t), None],
            Self::Branch(_, t) => [Some(pc + 1), Some(*t)],
            _ => [Some(pc + 1), None],
        }
    }
}
#[derive(Debug)]
pub struct Inst {
    pub op: Op,
    pub line: usize,
}
#[derive(Debug)]
pub struct Function {
    pub name: String,
    pub params: usize,
    pub ret: Type,
    pub types: Vec<Type>,
    pub code: Vec<Inst>,
    pub array_words: u64,
    pub counted: Vec<usize>,
}
#[derive(Debug)]
pub struct Program {
    pub(crate) functions: Vec<Function>,
}
impl Program {
    pub fn functions(&self) -> &[Function] {
        &self.functions
    }
}
