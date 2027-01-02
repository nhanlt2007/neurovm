//! Recursive descent with precedence climbing and lexical scopes.
mod lexer;
pub const SOURCE_LIMIT: usize = 65_536;
use crate::{Error, Result, ir::*};
use Type::*;
use lexer::Token;
use std::collections::BTreeMap;
// Most lexical scopes have only a few locals. Keep them inline and
// promote to a tree at a fixed threshold, bounding lookup work on large inputs.
type Binding<'a> = (&'a str, (Reg, bool));
enum Scope<'a> {
    Small([Binding<'a>; 4]),
    Tree(BTreeMap<&'a str, (Reg, bool)>),
}
impl<'a> Scope<'a> {
    fn new() -> Self {
        Self::Small([("", (0, false)); 4])
    }
    fn insert(&mut self, name: &'a str, binding: (Reg, bool)) -> Option<(Reg, bool)> {
        match self {
            Self::Tree(tree) => tree.insert(name, binding),
            Self::Small(locals) => {
                for slot in locals.iter_mut() {
                    if slot.0 == name {
                        return Some(slot.1);
                    }
                    // The parser never accepts an empty identifier.
                    if slot.0.is_empty() {
                        *slot = (name, binding);
                        return None;
                    }
                }
                let mut tree = BTreeMap::from(*locals);
                let old = tree.insert(name, binding);
                *self = Self::Tree(tree);
                old
            }
        }
    }
    fn get(&self, name: &str) -> Option<&(Reg, bool)> {
        match self {
            Self::Tree(tree) => tree.get(name),
            Self::Small(locals) => locals
                .iter()
                .find(|entry| entry.0 == name)
                .map(|entry| &entry.1),
        }
    }
}
// A script, a counted loop and its body fit in three lexical scopes.
// Never store borrowed source names across requests.
struct Scopes<'a> {
    inline: [Scope<'a>; 3],
    depth: usize,
    extra: Vec<Scope<'a>>,
}
impl<'a> Scopes<'a> {
    fn new() -> Self {
        Self {
            inline: std::array::from_fn(|_| Scope::new()),
            depth: 1,
            extra: Vec::new(),
        }
    }
    fn push(&mut self) {
        if self.depth == self.inline.len() {
            self.extra.push(Scope::new());
        } else {
            self.depth += 1;
        }
    }
    fn pop(&mut self) {
        if self.extra.pop().is_none() && self.depth > 1 {
            self.depth -= 1;
            self.inline[self.depth] = Scope::new();
        }
    }
    fn last_mut(&mut self) -> Option<&mut Scope<'a>> {
        self.extra
            .last_mut()
            .or_else(|| self.inline[..self.depth].last_mut())
    }
    fn iter(&self) -> impl DoubleEndedIterator<Item = &Scope<'a>> {
        self.inline[..self.depth].iter().chain(&self.extra)
    }
}

struct Parser<'a> {
    token: Token<'a>,
    lexer: lexer::Lexer<'a>,
    depth: usize,
    main_type: Option<Type>,
    functions: Vec<Function>,
    id: usize,
    scopes: Scopes<'a>,
}
fn function(name: &str) -> Function {
    Function {
        name: name.into(),
        params: 0,
        ret: Int,
        code: Vec::with_capacity(16),
        types: Vec::with_capacity(16),
        array_words: 0,
        counted: vec![],
    }
}
/// Retain only the cleared vectors of a small main function. Named functions,
/// parser scopes, lexer state and the previous signature never carry over.
#[derive(Default)]
pub(crate) struct Buffers(Vec<Function>);
impl Buffers {
    pub(crate) fn recycle(&mut self, mut program: Program) {
        let functions = &mut program.functions;
        if functions.capacity() > 8 {
            return;
        }
        functions.truncate(1);
        let Some(main) = functions.first_mut() else {
            return;
        };
        if main.code.capacity() > 256 || main.types.capacity() > 256 || main.counted.capacity() > 64
        {
            return;
        }
        main.code.clear();
        main.types.clear();
        main.counted.clear();
        main.array_words = 0;
        main.params = 0;
        main.ret = Int;
        self.0 = program.functions;
    }
}
pub fn parse(source: &str) -> Result<Program> {
    parse_with(source, &mut Buffers::default())
}
pub(crate) fn parse_with(source: &str, buffers: &mut Buffers) -> Result<Program> {
    let mut lexer = lexer::Lexer::new(source)?;
    let mut p = Parser {
        token: lexer.next(),
        lexer,
        depth: 0,
        main_type: None,
        functions: if buffers.0.is_empty() {
            vec![function("main")]
        } else {
            std::mem::take(&mut buffers.0)
        },
        id: 0,
        scopes: Scopes::new(),
    };
    while p.eat("fn") {
        p.definition()?
    }
    p.block(true)?;
    if p.lexer.unterminated || p.s() != "" {
        return Err(p.err("unexpected trailing input"));
    }
    Ok(Program {
        functions: p.functions,
    })
}
impl<'a> Parser<'a> {
    fn f(&self) -> &Function {
        &self.functions[self.id]
    }
    fn fm(&mut self) -> &mut Function {
        &mut self.functions[self.id]
    }
    fn s(&self) -> &'a str {
        self.token.s
    }
    fn line(&self) -> usize {
        self.token.line
    }
    fn err(&self, msg: &str) -> Error {
        Error::new(
            self.line(),
            "Syntax",
            if self.lexer.unterminated {
                "unterminated string"
            } else {
                msg
            },
        )
    }
    fn eat(&mut self, t: &str) -> bool {
        if self.s() == t {
            self.token = self.lexer.next();
            true
        } else {
            false
        }
    }
    fn need(&mut self, t: &str) -> Result<()> {
        if self.eat(t) {
            Ok(())
        } else {
            Err(self.err(&format!("expected '{t}'")))
        }
    }
    fn ident(&mut self) -> Result<&'a str> {
        let s = self.s();
        if !s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            || matches!(
                s,
                "true"
                    | "false"
                    | "let"
                    | "fn"
                    | "if"
                    | "else"
                    | "while"
                    | "for"
                    | "in"
                    | "return"
                    | "cap_call"
                    | "array"
            )
        {
            return Err(self.err("expected identifier"));
        }
        self.token = self.lexer.next();
        Ok(s)
    }
    fn scalar(&mut self) -> Result<Type> {
        if self.eat("i64") {
            Ok(Int)
        } else if self.eat("f64") {
            Ok(Float)
        } else if self.eat("bool") {
            Ok(Bool)
        } else {
            Err(self.err("expected scalar type"))
        }
    }
    fn ty(&self, r: Reg) -> Type {
        self.f().types[r as usize]
    }
    fn check(&self, r: Reg, t: Type) -> Result<()> {
        if self.ty(r) != t {
            return Err(Error::new(
                self.line(),
                "TypeMismatch",
                format!("expected {t:?}, got {:?}", self.ty(r)),
            ));
        }
        Ok(())
    }
    fn reg(&mut self, t: Type) -> Result<Reg> {
        let r = self.f().types.len();
        if r >= 1024 {
            return Err(self.err("register limit"));
        }
        self.fm().types.push(t);
        Ok(r as Reg)
    }
    fn pc(&self) -> usize {
        self.f().code.len()
    }
    fn emit(&mut self, line: usize, op: Op) -> usize {
        let pc = self.pc();
        self.fm().code.push(Inst { op, line });
        pc
    }
    fn patch(&mut self, pc: usize) {
        let target = self.pc();
        match &mut self.fm().code[pc].op {
            Op::Branch(_, t) | Op::Jump(t) => *t = target,
            _ => {}
        }
    }
    fn bind(&mut self, n: &'a str, r: Reg, writable: bool) -> Result<()> {
        if self
            .scopes
            .last_mut()
            .is_none_or(|scope| scope.insert(n, (r, writable)).is_some())
        {
            return Err(self.err("duplicate binding"));
        }
        Ok(())
    }
    fn lookup(&self, n: &str) -> Result<(Reg, bool)> {
        self.scopes
            .iter()
            .rev()
            .find_map(|s| s.get(n).copied())
            .ok_or_else(|| self.err("unknown variable"))
    }
    fn definition(&mut self) -> Result<()> {
        let n = self.ident()?;
        if self.functions.len() >= 128 || self.functions.iter().any(|f| f.name == n) {
            return Err(self.err("duplicate or excessive functions"));
        }
        self.id = self.functions.len();
        self.functions.push(function(n));
        self.scopes.push();
        self.need("(")?;
        if !self.eat(")") {
            loop {
                let arg = self.ident()?;
                self.need(":")?;
                let t = self.scalar()?;
                let r = self.reg(t)?;
                self.bind(arg, r, true)?;
                self.fm().params += 1;
                if self.eat(")") {
                    break;
                }
                self.need(",")?;
            }
        }
        self.need("->")?;
        self.fm().ret = self.scalar()?;
        self.need("{")?;
        self.block(true)?;
        self.need("}")?;
        self.scopes.pop();
        self.id = 0;
        Ok(())
    }
    fn enter(&mut self) -> Result<()> {
        self.depth += 1;
        if self.depth > 40 {
            return Err(self.err("nesting limit"));
        }
        Ok(())
    }
    fn body(&mut self) -> Result<()> {
        self.need("{")?;
        self.scopes.push();
        self.block(false)?;
        self.scopes.pop();
        self.need("}")
    }
    fn block(&mut self, outer: bool) -> Result<()> {
        self.enter()?;
        let mut returned = false;
        while !matches!(self.s(), "" | "}") {
            if returned {
                return Err(self.err("unreachable statement"));
            }
            let l = self.line();
            if self.eat("return") {
                let v = self.expr(0)?;
                if self.id == 0 && self.main_type.is_none() {
                    self.main_type = Some(self.ty(v));
                    self.fm().ret = self.ty(v)
                }
                self.check(v, self.f().ret)?;
                if matches!(self.ty(v), Array(_)) {
                    return Err(self.err("cannot return array"));
                }
                self.need(";")?;
                self.emit(l, Op::Return(v));
                returned = true;
            } else if self.eat("let") {
                let n = self.ident()?;
                let annotation = if self.eat(":") {
                    Some(self.scalar()?)
                } else {
                    None
                };
                self.need("=")?;
                let r = if self.eat("array") {
                    self.need("(")?;
                    let len = self
                        .s()
                        .parse::<u32>()
                        .map_err(|_| self.err("expected array length"))?;
                    self.token = self.lexer.next();
                    self.need(")")?;
                    self.fm().array_words += u64::from(len);
                    let r = self.reg(Array(len))?;
                    self.emit(l, Op::Array(r));
                    r
                } else {
                    let x = self.expr(0)?;
                    let r = self.reg(self.ty(x))?;
                    self.emit(l, Op::Copy(r, x));
                    r
                };
                if let Some(t) = annotation {
                    self.check(r, t)?
                }
                self.bind(n, r, true)?;
                self.need(";")?;
            } else if self.eat("if") {
                let c = self.expr(0)?;
                self.check(c, Bool)?;
                let b = self.emit(l, Op::Branch(c, 0));
                self.body()?;
                if self.eat("else") {
                    let j = self.emit(l, Op::Jump(0));
                    self.patch(b);
                    self.body()?;
                    self.patch(j)
                } else {
                    self.patch(b)
                }
            } else if self.eat("while") {
                let head = self.pc();
                let c = self.expr(0)?;
                self.check(c, Bool)?;
                let b = self.emit(l, Op::Branch(c, 0));
                self.body()?;
                self.emit(l, Op::Jump(head));
                self.patch(b)
            } else if self.eat("for") {
                let n = self.ident()?;
                self.need("in")?;
                let first = self.expr(0)?;
                self.check(first, Int)?;
                self.need("..")?;
                let end = self.expr(0)?;
                self.check(end, Int)?;
                let i = self.reg(Int)?;
                let stop = self.reg(Int)?;
                self.emit(l, Op::Copy(i, first));
                self.emit(l, Op::Copy(stop, end));
                let one = self.constant(l, Int, 1)?;
                let c = self.reg(Bool)?;
                let head = self.emit(l, Op::Binary(c, Bin::Lt, i, stop));
                let b = self.emit(l, Op::Branch(c, 0));
                self.scopes.push();
                self.bind(n, i, false)?;
                self.body()?;
                self.scopes.pop();
                self.emit(l, Op::Binary(i, Bin::Add, i, one));
                let j = self.emit(l, Op::Jump(head));
                self.fm().counted.push(j);
                self.patch(b)
            } else {
                let n = self.ident()?;
                let (r, w) = self.lookup(n)?;
                if !w {
                    return Err(self.err("immutable loop index"));
                }
                if self.eat("[") {
                    let i = self.index(r)?;
                    self.need("=")?;
                    let v = self.expr(0)?;
                    self.check(v, Int)?;
                    self.emit(l, Op::Store(r, i, v));
                } else {
                    self.need("=")?;
                    let v = self.expr(0)?;
                    self.check(v, self.ty(r))?;
                    self.emit(l, Op::Copy(r, v));
                }
                self.need(";")?;
            }
        }
        if outer && !returned {
            return Err(self.err("expected final return"));
        }
        self.depth -= 1;
        Ok(())
    }
    fn index(&mut self, r: Reg) -> Result<Reg> {
        if !matches!(self.ty(r), Array(_)) {
            return Err(self.err("expected array"));
        }
        let i = self.expr(0)?;
        self.check(i, Int)?;
        self.need("]")?;
        Ok(i)
    }
    fn constant(&mut self, l: usize, t: Type, v: u64) -> Result<Reg> {
        let r = self.reg(t)?;
        self.emit(l, Op::Const(r, v));
        Ok(r)
    }
    fn expr(&mut self, min: u8) -> Result<Reg> {
        use Bin::*;
        self.enter()?;
        let mut a = self.atom()?;
        loop {
            let (prec, op) = match self.s() {
                "||" => (1, Or),
                "&&" => (2, And),
                "==" => (3, Eq),
                "!=" => (3, Ne),
                "<" => (4, Lt),
                "<=" => (4, Le),
                ">" => (4, Gt),
                ">=" => (4, Ge),
                "+" => (5, Add),
                "-" => (5, Sub),
                "*" => (6, Mul),
                "/" => (6, Div),
                "%" => (6, Rem),
                _ => break,
            };
            if prec < min {
                break;
            }
            let l = self.line();
            self.token = self.lexer.next();
            let b = self.expr(prec + 1)?;
            let t = self.ty(a);
            self.check(b, t)?;
            let dest = match op {
                Eq | Ne => Bool,
                And | Or if t == Bool => Bool,
                _ if t == Bool || matches!(op, And | Or) => {
                    return Err(self.err("invalid boolean operation"));
                }
                Lt | Le | Gt | Ge => Bool,
                _ => t,
            };
            let r = self.reg(dest)?;
            self.emit(l, Op::Binary(r, op, a, b));
            a = r;
        }
        self.depth -= 1;
        Ok(a)
    }
    fn atom(&mut self) -> Result<Reg> {
        let l = self.line();
        if self.eat("(") {
            let x = self.expr(0)?;
            self.need(")")?;
            return Ok(x);
        }
        if self.eat("true") {
            return self.constant(l, Bool, 1);
        }
        if self.eat("false") {
            return self.constant(l, Bool, 0);
        }
        let neg = self.eat("-");
        let s = self.s();
        if s.starts_with(|c: char| c.is_ascii_digit()) {
            self.token = self.lexer.next();
            let signed;
            let num = if neg {
                signed = format!("-{s}");
                signed.as_str()
            } else {
                s
            };
            if s.contains('.') {
                let f = num
                    .parse::<f64>()
                    .ok()
                    .filter(|x| x.is_finite())
                    .ok_or_else(|| self.err("invalid float"))?;
                return self.constant(l, Float, f.to_bits());
            }
            let v = num
                .parse::<i64>()
                .map_err(|_| Error::new(l, "Overflow", "invalid i64 literal"))?;
            return self.constant(l, Int, v as u64);
        }
        if neg || self.eat("!") {
            let x = self.expr(7)?;
            let t = self.ty(x);
            if neg == (t == Bool) {
                return Err(self.err("invalid unary operator"));
            }
            // IEEE unary negation also flips the sign of positive zero.
            let z = self.constant(l, t, if t == Float { (-0.0_f64).to_bits() } else { 0 })?;
            let r = self.reg(t)?;
            self.emit(l, Op::Binary(r, if neg { Bin::Sub } else { Bin::Eq }, z, x));
            return Ok(r);
        }
        if self.eat("cap_call") {
            self.need("(")?;
            let raw = self.s();
            let name = raw
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .ok_or_else(|| self.err("expected capability name"))?;
            self.token = self.lexer.next();
            self.need(",")?;
            let x = self.expr(0)?;
            self.need(")")?;
            if name == "math.sin" {
                self.check(x, Float)?
            }
            let r = self.reg(Float)?;
            self.emit(l, Op::Cap(r, name.into(), x));
            return Ok(r);
        }
        let n = self.ident()?;
        if self.eat("(") {
            let id = self
                .functions
                .iter()
                .position(|f| f.name == n)
                .filter(|i| *i != 0)
                .ok_or_else(|| self.err("unknown function"))?;
            let count = self.functions[id].params;
            let mut args = Vec::with_capacity(count);
            for k in 0..count {
                if k != 0 {
                    self.need(",")?
                }
                let a = self.expr(0)?;
                self.check(a, self.functions[id].types[k])?;
                args.push(a);
            }
            self.need(")")?;
            let start = self.f().types.len() as Reg;
            for a in args {
                let r = self.reg(self.ty(a))?;
                self.emit(l, Op::Copy(r, a));
            }
            let r = self.reg(self.functions[id].ret)?;
            self.emit(l, Op::Call(r, id as u16, start));
            return Ok(r);
        }
        let (a, _) = self.lookup(n)?;
        if self.eat("[") {
            let i = self.index(a)?;
            let r = self.reg(Int)?;
            self.emit(l, Op::Load(r, a, i));
            return Ok(r);
        }
        if matches!(self.ty(a), Array(_)) {
            return Err(self.err("arrays require indexing"));
        }
        Ok(a)
    }
}
