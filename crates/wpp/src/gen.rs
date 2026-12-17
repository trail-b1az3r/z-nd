//! Zsharpend syntax trees to x86-64 machine code.
//!
//! Values are 64-bit: whole numbers, booleans (0/1) and text (the address
//! of a length-prefixed string). Every value's type is known at compile
//! time; anything wpp can't type or doesn't compile yet is an error that
//! names it, so a program either compiles exactly or not at all.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use zsharpend::ast::*;

use crate::asm::{cc, Abs, Asm, Label};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ty {
    Int,
    Bool,
    Str,
    Void,
}

impl Ty {
    fn name(self) -> &'static str {
        match self {
            Ty::Int => "int",
            Ty::Bool => "bool",
            Ty::Str => "str",
            Ty::Void => "nothing",
        }
    }
}

fn ty_from(t: &Type) -> Result<Ty, String> {
    if t.array {
        return Err(format!("the type `[{}]`", t.name));
    }
    Ok(match t.name.as_str() {
        "int" | "integer" | "i64" | "I64" | "isize" | "u64" | "U64" | "usize" | "i32" | "I32" | "u32" | "U32" | "i16" | "I16" | "u16" | "U16" | "i8" | "I8"
        | "u8" | "U8" | "byte" => Ty::Int,
        "bool" | "boolean" | "Bool" => Ty::Bool,
        "text" | "string" | "str" | "String" => Ty::Str,
        "void" | "U0" => Ty::Void,
        other => return Err(format!("the type `{other}`")),
    })
}

/// What the `.cps` asks of the code.
#[derive(Clone, Copy)]
pub struct Options {
    /// Stop with "number too large" on overflow, as Whetstone does.
    pub overflow: bool,
}

// Fixed places in the zeroed memory.
const W: usize = 0;
const H: usize = 8;
const CELLS: usize = 16;
const CANV_W: i64 = 500;
const CANV_H: i64 = 200;
const OUT: usize = CELLS + (CANV_W * CANV_H * 8) as usize;
const GLOBALS: usize = OUT + (CANV_W * CANV_H * 4 + CANV_H + 56) as usize;

#[derive(Clone, Copy)]
enum Loc {
    Stack(i32),
    Bss(usize),
}

#[derive(Clone, Copy)]
struct Var {
    loc: Loc,
    ty: Ty,
    constant: bool,
}

struct Sig {
    label: Label,
    params: Vec<(String, Ty)>,
    ret: Option<Ty>,
    def: Rc<FuncDef>,
    file: String,
    queued: bool,
}

/// A `void:F:[cond]` site: its "armed" flag and its condition.
struct VoidSite {
    armed: usize,
    cond: Expr,
    file: String,
    line: usize,
}

struct Frame {
    scopes: Vec<HashMap<String, Var>>,
    slots: i32,
    max: i32,
    /// (break target, continue target) of the enclosing loops and switches.
    loops: Vec<(Label, Option<Label>)>,
    ret: Ty,
    ret_label: Label,
    init: bool,
}

impl Frame {
    fn new(ret: Ty, ret_label: Label, init: bool) -> Frame {
        Frame { scopes: vec![HashMap::new()], slots: 0, max: 0, loops: vec![], ret, ret_label, init }
    }
    fn slot(&mut self) -> i32 {
        self.slots += 1;
        self.max = self.max.max(self.slots);
        -8 * self.slots
    }
    fn find(&self, n: &str) -> Option<Var> {
        self.scopes.iter().rev().find_map(|s| s.get(n).copied())
    }
}

struct Rt {
    die: Label,
    ovf: Label,
    divmod: Label,
    pow: Label,
    write_all: Label,
    write_str: Label,
    print_num: Label,
    streq: Label,
    canv_clear: Label,
    canv_size: Label,
    canv_put: Label,
    canv_show: Label,
    canv_sleep: Label,
}

pub struct Gen {
    a: Asm,
    data: Vec<u8>,
    interned: HashMap<String, usize>,
    sigs: HashMap<String, Sig>,
    globals: HashMap<String, Var>,
    nglobals: usize,
    queue: Vec<String>,
    voids: HashMap<String, Vec<VoidSite>>,
    ran: HashMap<String, usize>,
    inferring: HashSet<String>,
    rt: Rt,
    opts: Options,
    file: String,
}

type R<T> = Result<T, String>;

const PRINTS: &[&str] = &["print", "Print", "println", "Printl"];

fn no(what: &str) -> String {
    format!("wpp can't compile {what} to machine code yet (run it with whetstone)")
}

impl Gen {
    fn err(&self, line: usize, msg: impl std::fmt::Display) -> String {
        format!("{}:{line}: {msg}", self.file)
    }

    fn global_slot(&mut self) -> usize {
        self.nglobals += 1;
        GLOBALS + 8 * (self.nglobals - 1)
    }

    fn intern(&mut self, s: &str) -> Abs {
        if let Some(&o) = self.interned.get(s) {
            return Abs::Data(o);
        }
        while self.data.len() % 8 != 0 {
            self.data.push(0);
        }
        let o = self.data.len();
        self.data.extend_from_slice(&(s.len() as u64).to_le_bytes());
        self.data.extend_from_slice(s.as_bytes());
        self.interned.insert(s.to_string(), o);
        Abs::Data(o)
    }

    fn load(&mut self, v: Var) {
        match v.loc {
            Loc::Stack(d) => self.a.load_rbp(d),
            Loc::Bss(o) => self.a.load_abs(Abs::Bss(o)),
        }
    }
    fn store(&mut self, v: Var) {
        match v.loc {
            Loc::Stack(d) => self.a.store_rbp(d),
            Loc::Bss(o) => self.a.store_abs(Abs::Bss(o)),
        }
    }
    fn jo(&mut self) {
        if self.opts.overflow {
            let l = self.rt.ovf;
            self.a.jcc(cc::O, l);
        }
    }
    fn die_with(&mut self, msg: &str) {
        let m = self.intern(&format!("error: {msg}\n"));
        self.a.rsi_addr(m);
        let d = self.rt.die;
        self.a.jmp(d);
    }

    // ── Types without generating code (for return types) ──

    fn ret_ty(&mut self, name: &str) -> R<Ty> {
        let s = &self.sigs[name];
        if let Some(t) = s.ret {
            return Ok(t);
        }
        let t = match &s.def.ret {
            Some(t) => ty_from(t).map_err(|w| format!("{}:{}: {}", s.file, s.def.line, no(&w)))?,
            None => {
                if !self.inferring.insert(name.to_string()) {
                    return Ok(Ty::Int);
                }
                let mut env: HashMap<String, Ty> = s.params.iter().cloned().collect();
                let body = s.def.body.clone().unwrap_or_default();
                let t = self.first_return(&body, &mut env)?.unwrap_or(Ty::Void);
                self.inferring.remove(name);
                t
            }
        };
        self.sigs.get_mut(name).unwrap().ret = Some(t);
        Ok(t)
    }

    fn first_return(&mut self, b: &[Stmt], env: &mut HashMap<String, Ty>) -> R<Option<Ty>> {
        for s in b {
            let found = match s {
                Stmt::Let { name, ty, value, .. } => {
                    let t = match (ty, value) {
                        (Some(t), _) => ty_from(t).unwrap_or(Ty::Int),
                        (None, Some(v)) => self.static_ty(v, env)?,
                        _ => Ty::Int,
                    };
                    env.insert(name.clone(), t);
                    None
                }
                Stmt::Return(Some(e), _) => Some(self.static_ty(e, env)?),
                Stmt::Return(None, _) => Some(Ty::Void),
                Stmt::If { then, els, .. } => match self.first_return(then, env)? {
                    Some(t) => Some(t),
                    None => match els {
                        Some(e) => self.first_return(e, env)?,
                        None => None,
                    },
                },
                Stmt::For { var, body, .. } => {
                    env.insert(var.clone(), Ty::Int);
                    self.first_return(body, env)?
                }
                Stmt::While { body, .. } | Stmt::Block(body) => self.first_return(body, env)?,
                Stmt::Switch { cases, default, .. } => {
                    let mut f = None;
                    for c in cases {
                        if f.is_none() {
                            f = self.first_return(&c.body, env)?;
                        }
                    }
                    if f.is_none() {
                        if let Some(d) = default {
                            f = self.first_return(d, env)?;
                        }
                    }
                    f
                }
                _ => None,
            };
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }

    fn static_ty(&mut self, e: &Expr, env: &HashMap<String, Ty>) -> R<Ty> {
        Ok(match e {
            Expr::Bool(_) => Ty::Bool,
            Expr::Str(_) => Ty::Str,
            Expr::Var(n, _) => env.get(n).copied().or_else(|| self.globals.get(n).map(|v| v.ty)).unwrap_or(Ty::Int),
            Expr::Unary("!", _) => Ty::Bool,
            Expr::Binary(op, l, _) => match *op {
                "==" | "!=" | "<" | ">" | "<=" | ">=" => Ty::Bool,
                "&&" | "||" => self.static_ty(l, env)?,
                _ => Ty::Int,
            },
            Expr::Ternary(_, a, _) => self.static_ty(a, env)?,
            Expr::Call(f, args, _) => match &**f {
                Expr::Var(n, _) if self.sigs.contains_key(n) => self.ret_ty(n)?,
                Expr::Var(n, _) if n == "canv" => match args.first() {
                    Some(Expr::Str(s)) if matches!(s.as_slice(), [StrSeg::Lit(x)] if x == "width" || x == "height") => Ty::Int,
                    _ => Ty::Void,
                },
                _ => Ty::Void,
            },
            _ => Ty::Int,
        })
    }

    // ── Statements ──

    fn block(&mut self, f: &mut Frame, b: &[Stmt]) -> R<()> {
        f.scopes.push(HashMap::new());
        let saved = f.slots;
        for s in b {
            self.stmt(f, s)?;
        }
        f.slots = saved;
        f.scopes.pop();
        Ok(())
    }

    fn stmt(&mut self, f: &mut Frame, s: &Stmt) -> R<()> {
        match s {
            Stmt::Let { name, ty, value, global, constant, line, .. } => {
                let declared = match ty {
                    Some(t) => Some(ty_from(t).map_err(|w| self.err(*line, no(&w)))?),
                    None => None,
                };
                let t = match value {
                    Some(v) => {
                        let t = self.expr(f, v, *line)?;
                        if declared.is_some_and(|d| d != t) {
                            return Err(self.err(*line, format!("`{name}` is {} but its value is {}", declared.unwrap().name(), t.name())));
                        }
                        t
                    }
                    None => {
                        let d = declared.ok_or_else(|| self.err(*line, format!("`{name}` needs a type or a value")))?;
                        match d {
                            Ty::Str => {
                                let e = self.intern("");
                                self.a.abs64(&[0x48, 0xB8], e);
                            }
                            _ => self.a.mov_rax(0),
                        }
                        d
                    }
                };
                if t == Ty::Void {
                    return Err(self.err(*line, format!("`{name}` is given a call that returns nothing")));
                }
                let loc = if (f.init && f.scopes.len() == 1) || *global {
                    let o = self.global_slot();
                    Loc::Bss(o)
                } else {
                    Loc::Stack(f.slot())
                };
                let v = Var { loc, ty: t, constant: *constant };
                self.store(v);
                if let Loc::Bss(_) = loc {
                    self.globals.insert(name.clone(), v);
                } else {
                    f.scopes.last_mut().unwrap().insert(name.clone(), v);
                }
            }
            Stmt::Assign { target, op, value, line } => {
                let Expr::Var(name, _) = target else { return Err(self.err(*line, no("assignment to an element or field"))) };
                let v = self.var(f, name, *line)?;
                if v.constant {
                    return Err(self.err(*line, format!("`{name}` is a constant")));
                }
                let t = if *op == "=" {
                    self.expr(f, value, *line)?
                } else {
                    let bin: &'static str = match *op {
                        "+=" => "+",
                        "-=" => "-",
                        "*=" => "*",
                        "/=" => "/",
                        "%=" => "%",
                        "**=" => "**",
                        other => return Err(self.err(*line, no(&format!("`{other}`")))),
                    };
                    self.expr(f, &Expr::Binary(bin, Box::new(target.clone()), Box::new(value.clone())), *line)?
                };
                if t != v.ty {
                    return Err(self.err(*line, format!("`{name}` is {} but is given {}", v.ty.name(), t.name())));
                }
                self.store(v);
            }
            Stmt::Expr(e, line) => {
                self.expr(f, e, *line)?;
            }
            Stmt::Bare(e, line) => match e {
                Expr::Var(n, _) if self.sigs.get(n).is_some_and(|s| s.params.is_empty()) => {
                    self.call(f, n, &[], *line)?;
                }
                _ => {
                    self.expr(f, e, *line)?;
                }
            },
            Stmt::Print { fmt, args, line } => {
                if args.is_empty() {
                    self.print_value(f, fmt, *line)?;
                } else {
                    self.printf(f, fmt, args, *line)?;
                }
            }
            Stmt::If { cond, then, els, line } => {
                let (else_l, end) = (self.a.label(), self.a.label());
                self.cond(f, cond, *line)?;
                self.a.jcc(cc::E, else_l);
                self.block(f, then)?;
                self.a.jmp(end);
                self.a.bind(else_l);
                if let Some(e) = els {
                    self.block(f, e)?;
                }
                self.a.bind(end);
            }
            Stmt::While { cond, body, line } => {
                let (top, end) = (self.a.label(), self.a.label());
                self.a.bind(top);
                self.cond(f, cond, *line)?;
                self.a.jcc(cc::E, end);
                f.loops.push((end, Some(top)));
                self.block(f, body)?;
                f.loops.pop();
                self.a.jmp(top);
                self.a.bind(end);
            }
            Stmt::For { var, index, iter, body, line } => {
                if index.is_some() {
                    return Err(self.err(*line, no("`for i, x in …`")));
                }
                let (from, to, incl) = match iter {
                    Expr::Range(a, b, incl) => ((**a).clone(), (**b).clone(), *incl),
                    Expr::Call(c, args, _) if matches!(&**c, Expr::Var(n, _) if n == "range") && (1..=2).contains(&args.len()) => {
                        if args.len() == 1 {
                            (Expr::Int(0), args[0].clone(), false)
                        } else {
                            (args[0].clone(), args[1].clone(), false)
                        }
                    }
                    _ => return Err(self.err(*line, no("a `for` over anything but a range"))),
                };
                f.scopes.push(HashMap::new());
                let saved = f.slots;
                let iv = Var { loc: Loc::Stack(f.slot()), ty: Ty::Int, constant: false };
                let ev = Var { loc: Loc::Stack(f.slot()), ty: Ty::Int, constant: true };
                self.int_expr(f, &from, *line)?;
                self.store(iv);
                self.int_expr(f, &to, *line)?;
                self.store(ev);
                f.scopes.last_mut().unwrap().insert(var.clone(), iv);
                let (top, next, end) = (self.a.label(), self.a.label(), self.a.label());
                self.a.bind(top);
                self.load(ev);
                self.a.rcx_rax();
                self.load(iv);
                self.a.b(&[0x48, 0x39, 0xC8]); // cmp rax, rcx
                self.a.jcc(if incl { cc::G } else { cc::GE }, end);
                f.loops.push((end, Some(next)));
                self.block(f, body)?;
                f.loops.pop();
                self.a.bind(next);
                self.load(iv);
                if incl {
                    // stop before stepping past the end (it may be the largest int)
                    self.a.rcx_rax();
                    self.load(ev);
                    self.a.b(&[0x48, 0x39, 0xC8]);
                    self.a.jcc(cc::E, end);
                    self.load(iv);
                }
                self.a.b(&[0x48, 0xFF, 0xC0]); // inc rax
                self.store(iv);
                self.a.jmp(top);
                self.a.bind(end);
                f.slots = saved;
                f.scopes.pop();
            }
            Stmt::Return(v, line) => {
                if f.init {
                    return Err(self.err(*line, "`return` outside a function"));
                }
                let t = match v {
                    Some(e) => self.expr(f, e, *line)?,
                    None => Ty::Void,
                };
                if t != f.ret {
                    return Err(self.err(*line, format!("this function returns {}, not {}", f.ret.name(), t.name())));
                }
                self.a.jmp(f.ret_label);
            }
            Stmt::Break(line) => {
                let (b, _) = *f.loops.last().ok_or_else(|| self.err(*line, "`break` outside a loop"))?;
                self.a.jmp(b);
            }
            Stmt::Continue(line) => {
                let c = f.loops.iter().rev().find_map(|l| l.1).ok_or_else(|| self.err(*line, "`continue` outside a loop"))?;
                self.a.jmp(c);
            }
            Stmt::Block(b) => self.block(f, b)?,
            Stmt::Switch { value, cases, default, line } => {
                f.scopes.push(HashMap::new());
                let saved = f.slots;
                let v = Var { loc: Loc::Stack(f.slot()), ty: Ty::Int, constant: true };
                self.int_expr(f, value, *line)?;
                self.store(v);
                let end = self.a.label();
                f.loops.push((end, None));
                for c in cases {
                    let (body, next_case) = (self.a.label(), self.a.label());
                    for (lo, hi) in &c.pats {
                        let next_pat = self.a.label();
                        self.int_expr(f, lo, *line)?;
                        self.a.rcx_rax();
                        self.load(v);
                        self.a.b(&[0x48, 0x39, 0xC8]);
                        match hi {
                            None => self.a.jcc(cc::E, body),
                            Some(hi) => {
                                self.a.jcc(cc::L, next_pat);
                                self.int_expr(f, hi, *line)?;
                                self.a.rcx_rax();
                                self.load(v);
                                self.a.b(&[0x48, 0x39, 0xC8]);
                                self.a.jcc(cc::LE, body);
                            }
                        }
                        self.a.bind(next_pat);
                    }
                    self.a.jmp(next_case);
                    self.a.bind(body);
                    self.block(f, &c.body)?;
                    self.a.jmp(end);
                    self.a.bind(next_case);
                }
                if let Some(d) = default {
                    self.block(f, d)?;
                }
                f.loops.pop();
                self.a.bind(end);
                f.slots = saved;
                f.scopes.pop();
            }
            Stmt::Void { func, line, .. } => {
                let Some(armed) = self.voids.get(func).and_then(|v| v.iter().find(|s| s.line == *line && s.file == self.file)).map(|s| s.armed) else {
                    return Err(self.err(*line, format!("void: `{func}` isn't a function")));
                };
                // stop if the function has run already
                let ran = self.ran[func];
                let ok = self.a.label();
                self.a.load_abs(Abs::Bss(ran));
                self.a.test_rax();
                self.a.jcc(cc::E, ok);
                self.die_with(&format!("{}:{line}: void: `{func}` has already run (void it before its first call)", self.file));
                self.a.bind(ok);
                self.a.mov_rax(1);
                self.a.store_abs(Abs::Bss(armed));
            }
            Stmt::Destructure { line, .. } => return Err(self.err(*line, no("destructuring"))),
            Stmt::Throw(_, line) => return Err(self.err(*line, no("`throw`"))),
            Stmt::Try { line, .. } => return Err(self.err(*line, no("`try`/`catch`"))),
        }
        Ok(())
    }

    fn var(&self, f: &Frame, name: &str, line: usize) -> R<Var> {
        f.find(name).or_else(|| self.globals.get(name).copied()).ok_or_else(|| self.err(line, format!("`{name}` isn't defined (or isn't a value wpp can compile)")))
    }

    /// Evaluate a condition; ZF is set when it's false.
    fn cond(&mut self, f: &mut Frame, e: &Expr, line: usize) -> R<()> {
        let t = self.expr(f, e, line)?;
        self.truthy(t, line)
    }

    /// Flags from the value in rax: ZF set when it's falsy (keeps rax).
    fn truthy(&mut self, t: Ty, line: usize) -> R<()> {
        match t {
            Ty::Int | Ty::Bool => self.a.test_rax(),
            Ty::Str => self.a.b(&[0x48, 0x8B, 0x10, 0x48, 0x85, 0xD2]), // mov rdx,[rax]; test rdx,rdx
            Ty::Void => return Err(self.err(line, "a call that returns nothing has no truth value")),
        }
        Ok(())
    }

    fn int_expr(&mut self, f: &mut Frame, e: &Expr, line: usize) -> R<()> {
        let t = self.expr(f, e, line)?;
        if t != Ty::Int {
            return Err(self.err(line, format!("expected a whole number, got {}", t.name())));
        }
        Ok(())
    }

    // ── Expressions: the value ends up in rax ──

    fn expr(&mut self, f: &mut Frame, e: &Expr, line: usize) -> R<Ty> {
        Ok(match e {
            Expr::Int(i) => {
                self.a.mov_rax(*i);
                Ty::Int
            }
            Expr::Bool(b) => {
                self.a.mov_rax(*b as i64);
                Ty::Bool
            }
            Expr::Str(segs) => {
                let mut s = String::new();
                for seg in segs {
                    match seg {
                        StrSeg::Lit(l) => s.push_str(l),
                        StrSeg::Expr(_) => return Err(self.err(line, no("`${…}` in text that isn't printed directly"))),
                    }
                }
                let a = self.intern(&s);
                self.a.abs64(&[0x48, 0xB8], a);
                Ty::Str
            }
            Expr::Var(n, l) => {
                let v = self.var(f, n, *l)?;
                self.load(v);
                v.ty
            }
            Expr::Unary(op, x) => {
                let t = self.expr(f, x, line)?;
                match (*op, t) {
                    ("-", Ty::Int) => {
                        self.a.b(&[0x48, 0xF7, 0xD8]); // neg rax
                        self.jo();
                        Ty::Int
                    }
                    ("!", t) => {
                        self.truthy(t, line)?;
                        self.a.setcc(cc::E);
                        Ty::Bool
                    }
                    (op, t) => return Err(self.err(line, format!("can't use `{op}` on {}", t.name()))),
                }
            }
            Expr::Binary(op @ ("&&" | "||"), l, r) => {
                let end = self.a.label();
                let lt = self.expr(f, l, line)?;
                self.truthy(lt, line)?;
                self.a.jcc(if *op == "&&" { cc::E } else { cc::NE }, end);
                let rt = self.expr(f, r, line)?;
                if lt != rt {
                    return Err(self.err(line, format!("`{op}` between {} and {} (wpp needs the same type on both sides)", lt.name(), rt.name())));
                }
                self.a.bind(end);
                lt
            }
            Expr::Binary(op, l, r) => {
                let lt = self.expr(f, l, line)?;
                self.a.push_rax();
                let rt = self.expr(f, r, line)?;
                self.a.rcx_rax();
                self.a.pop_rax();
                self.binary(op, lt, rt, line)?
            }
            Expr::Ternary(c, a, b) => {
                let (els, end) = (self.a.label(), self.a.label());
                self.cond(f, c, line)?;
                self.a.jcc(cc::E, els);
                let at = self.expr(f, a, line)?;
                self.a.jmp(end);
                self.a.bind(els);
                let bt = self.expr(f, b, line)?;
                self.a.bind(end);
                if at != bt {
                    return Err(self.err(line, format!("the two sides of `? :` are {} and {}", at.name(), bt.name())));
                }
                at
            }
            Expr::Call(c, args, l) => {
                let Expr::Var(name, _) = &**c else { return Err(self.err(*l, no("calling a value that isn't a named function"))) };
                if args.iter().any(|a| matches!(a, Expr::Named(..))) {
                    return Err(self.err(*l, no("keyword arguments")));
                }
                if PRINTS.contains(&name.as_str()) {
                    for (i, a) in args.iter().enumerate() {
                        if i > 0 {
                            self.write_lit(" ");
                        }
                        self.print_value(f, a, *l)?;
                    }
                    if name == "println" || name == "Printl" {
                        self.write_lit("\n");
                    }
                    Ty::Void
                } else if name == "canv" {
                    self.canv(f, args, *l)?
                } else if self.sigs.contains_key(name) {
                    self.call(f, name, args, *l)?
                } else {
                    return Err(self.err(*l, no(&format!("a call to `{name}`"))));
                }
            }
            Expr::Null => return Err(self.err(line, no("`null`"))),
            Expr::Float(_) => return Err(self.err(line, no("floating-point numbers"))),
            Expr::Color(_) => return Err(self.err(line, no("colours"))),
            Expr::List(_) | Expr::Comp { .. } => return Err(self.err(line, no("lists"))),
            Expr::Map(_) => return Err(self.err(line, no("maps"))),
            Expr::StructLit(..) | Expr::Field(..) => return Err(self.err(line, no("structs"))),
            Expr::Index(..) | Expr::Subscript(..) => return Err(self.err(line, no("indexing"))),
            Expr::Lambda(_) => return Err(self.err(line, no("lambdas"))),
            Expr::Range(..) => return Err(self.err(line, no("a range outside `for`"))),
            Expr::Match(..) => return Err(self.err(line, no("`match`"))),
            Expr::Try(..) => return Err(self.err(line, no("`?`"))),
            Expr::Named(..) => return Err(self.err(line, no("keyword arguments"))),
            Expr::Path(..) => return Err(self.err(line, no("enums"))),
        })
    }

    /// rax = rax op rcx
    fn binary(&mut self, op: &str, lt: Ty, rt: Ty, line: usize) -> R<Ty> {
        let both_int = lt == Ty::Int && rt == Ty::Int;
        Ok(match op {
            "+" | "-" | "*" if both_int => {
                self.a.b(match op {
                    "+" => &[0x48, 0x01, 0xC8],
                    "-" => &[0x48, 0x29, 0xC8],
                    _ => &[0x48, 0x0F, 0xAF, 0xC1],
                });
                self.jo();
                Ty::Int
            }
            "/" | "%" if both_int => {
                let d = self.rt.divmod;
                self.a.call(d);
                if op == "%" {
                    self.a.b(&[0x48, 0x89, 0xD0]); // mov rax, rdx
                }
                Ty::Int
            }
            "**" if both_int => {
                let p = self.rt.pow;
                self.a.call(p);
                Ty::Int
            }
            "==" | "!=" if lt == rt && lt == Ty::Str => {
                let s = self.rt.streq;
                self.a.call(s);
                if op == "!=" {
                    self.a.b(&[0x48, 0x83, 0xF0, 0x01]); // xor rax, 1
                }
                Ty::Bool
            }
            "==" | "!=" | "<" | ">" | "<=" | ">=" if lt == rt && matches!(lt, Ty::Int | Ty::Bool) => {
                self.a.b(&[0x48, 0x39, 0xC8]);
                self.a.setcc(match op {
                    "==" => cc::E,
                    "!=" => cc::NE,
                    "<" => cc::L,
                    ">" => cc::G,
                    "<=" => cc::LE,
                    _ => cc::GE,
                });
                Ty::Bool
            }
            _ => return Err(self.err(line, format!("wpp can't compile `{op}` between {} and {}", lt.name(), rt.name()))),
        })
    }

    fn call(&mut self, f: &mut Frame, name: &str, args: &[Expr], line: usize) -> R<Ty> {
        let params = self.sigs[name].params.clone();
        if params.len() != args.len() {
            return Err(self.err(line, format!("`{name}` takes {} argument(s), got {}", params.len(), args.len())));
        }
        if self.sigs[name].def.body.is_none() {
            return Err(self.err(line, format!("`{name}` is only declared")));
        }
        for (a, (p, pt)) in args.iter().zip(&params) {
            let t = self.expr(f, a, line)?;
            if t != *pt {
                return Err(self.err(line, format!("`{name}`'s `{p}` is {}, not {} (annotate it, e.g. `{p}: {}`)", pt.name(), t.name(), t.name())));
            }
            self.a.push_rax();
        }
        let ret = self.ret_ty(name)?;
        let s = self.sigs.get_mut(name).unwrap();
        if !s.queued {
            s.queued = true;
            self.queue.push(name.to_string());
        }
        let l = s.label;
        self.a.call(l);
        if !args.is_empty() {
            self.a.b(&[0x48, 0x81, 0xC4]);
            self.a.i32(8 * args.len() as i32);
        }
        Ok(ret)
    }

    // ── Output ──

    fn write_lit(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        let a = self.intern(s);
        self.a.rsi_addr(a);
        let w = self.rt.write_str;
        self.a.call(w);
    }

    fn write_rax(&mut self, t: Ty, line: usize) -> R<()> {
        match t {
            Ty::Int => self.num(10, true),
            Ty::Bool => {
                let (tr, fa) = (self.intern("true"), self.intern("false"));
                self.a.rsi_addr(tr);
                self.a.abs64(&[0x48, 0xBA], fa); // mov rdx, "false"
                self.a.test_rax();
                self.a.b(&[0x48, 0x0F, 0x44, 0xF2]); // cmove rsi, rdx
                let w = self.rt.write_str;
                self.a.call(w);
            }
            Ty::Str => {
                self.a.b(&[0x48, 0x89, 0xC6]); // mov rsi, rax
                let w = self.rt.write_str;
                self.a.call(w);
            }
            Ty::Void => return Err(self.err(line, "printing a call that returns nothing")),
        }
        Ok(())
    }

    fn num(&mut self, base: i32, signed: bool) {
        self.a.b(&[0x49, 0xC7, 0xC1]); // mov r9, base
        self.a.i32(base);
        self.a.b(&[0x49, 0xC7, 0xC2]); // mov r10, signed
        self.a.i32(signed as i32);
        let p = self.rt.print_num;
        self.a.call(p);
    }

    fn print_value(&mut self, f: &mut Frame, e: &Expr, line: usize) -> R<()> {
        if let Expr::Str(segs) = e {
            for seg in segs {
                match seg {
                    StrSeg::Lit(l) => self.write_lit(l),
                    StrSeg::Expr(x) => self.print_value(f, x, line)?,
                }
            }
            return Ok(());
        }
        let t = self.expr(f, e, line)?;
        self.write_rax(t, line)
    }

    fn printf(&mut self, f: &mut Frame, fmt: &Expr, args: &[Expr], line: usize) -> R<()> {
        let fmt = match fmt {
            Expr::Str(segs) => match segs.as_slice() {
                [StrSeg::Lit(s)] => s.clone(),
                [] => String::new(),
                _ => return Err(self.err(line, no("a printf format with `${…}`"))),
            },
            _ => return Err(self.err(line, no("a printf format that isn't written out"))),
        };
        let mut args = args.iter();
        let mut lit = String::new();
        let mut cs = fmt.chars();
        while let Some(c) = cs.next() {
            if c != '%' {
                lit.push(c);
                continue;
            }
            let spec = cs.next().ok_or_else(|| self.err(line, "the format ends with `%`"))?;
            if spec == '%' {
                lit.push('%');
                continue;
            }
            self.write_lit(&std::mem::take(&mut lit));
            let a = args.next().ok_or_else(|| self.err(line, "the format has more `%` than values"))?;
            match spec {
                'd' | 'i' | 'x' | 'u' | 'c' => {
                    self.int_expr(f, a, line)?;
                    match spec {
                        'x' => self.num(16, false),
                        'c' => {
                            // push rax; mov rsi, rsp; mov edx, 1; call write_all; pop rax
                            self.a.b(&[0x50, 0x48, 0x89, 0xE6, 0xBA, 1, 0, 0, 0]);
                            let w = self.rt.write_all;
                            self.a.call(w);
                            self.a.pop_rax();
                        }
                        _ => self.num(10, spec != 'u'),
                    }
                }
                's' => self.print_value(f, a, line)?,
                other => return Err(self.err(line, no(&format!("`%{other}` (wpp knows %d %i %u %x %c %s %%)")))),
            }
        }
        self.write_lit(&lit);
        if args.next().is_some() {
            return Err(self.err(line, "more values than `%` in the format"));
        }
        Ok(())
    }

    // ── canv ──

    fn canv(&mut self, f: &mut Frame, args: &[Expr], line: usize) -> R<Ty> {
        let op = match args.first() {
            Some(Expr::Str(s)) => match s.as_slice() {
                [StrSeg::Lit(x)] => x.clone(),
                _ => String::new(),
            },
            _ => String::new(),
        };
        let want = |g: &Gen, n: usize| -> R<()> {
            if args.len() != n + 1 {
                return Err(g.err(line, format!("canv(\"{op}\") takes {n} more argument(s)")));
            }
            Ok(())
        };
        match op.as_str() {
            "size" => {
                want(self, 2)?;
                self.int_expr(f, &args[1], line)?;
                self.a.push_rax();
                self.int_expr(f, &args[2], line)?;
                self.a.pop_rcx();
                let l = self.rt.canv_size;
                self.a.call(l);
            }
            "clear" | "show" => {
                want(self, 0)?;
                let l = if op == "clear" { self.rt.canv_clear } else { self.rt.canv_show };
                self.a.call(l);
            }
            "put" => {
                want(self, 3)?;
                self.int_expr(f, &args[1], line)?;
                self.a.push_rax();
                self.int_expr(f, &args[2], line)?;
                self.a.push_rax();
                let t = self.expr(f, &args[3], line)?;
                if t != Ty::Str {
                    return Err(self.err(line, format!("canv(\"put\") draws text, not {}", t.name())));
                }
                self.a.b(&[0x48, 0x89, 0xC6, 0x41, 0x59, 0x41, 0x58]); // mov rsi,rax; pop r9; pop r8
                let l = self.rt.canv_put;
                self.a.call(l);
            }
            "sleep" => {
                want(self, 1)?;
                self.int_expr(f, &args[1], line)?;
                let l = self.rt.canv_sleep;
                self.a.call(l);
            }
            "width" | "height" => {
                want(self, 0)?;
                self.a.load_abs(Abs::Bss(if op == "width" { W } else { H }));
                return Ok(Ty::Int);
            }
            "begin" => {
                want(self, 0)?;
                self.write_lit("\x1b[?25l\x1b[2J");
            }
            "end" => {
                want(self, 0)?;
                self.write_lit("\x1b[0m\x1b[?25h");
            }
            _ => return Err(self.err(line, "canv's first argument is one of \"size\", \"clear\", \"put\", \"show\", \"sleep\", \"width\", \"height\", \"begin\", \"end\" (written out)")),
        }
        Ok(Ty::Void)
    }

    // ── Functions ──

    fn function(&mut self, name: &str) -> R<()> {
        let (label, params, def, file) = {
            let s = &self.sigs[name];
            (s.label, s.params.clone(), s.def.clone(), s.file.clone())
        };
        self.file = file;
        let ret = self.ret_ty(name)?;
        self.a.bind(label);
        self.a.b(&[0x55, 0x48, 0x89, 0xE5, 0x48, 0x81, 0xEC]); // push rbp; mov rbp,rsp; sub rsp, imm32
        let frame_at = self.a.pos();
        self.a.i32(0);
        let ret_label = self.a.label();
        // void:F:[cond] guards, then mark F as run
        if let Some(sites) = self.voids.get(name).map(|v| v.iter().map(|s| (s.armed, s.cond.clone(), s.file.clone())).collect::<Vec<_>>()) {
            for (armed, cond, file) in sites {
                let skip = self.a.label();
                self.a.load_abs(Abs::Bss(armed));
                self.a.test_rax();
                self.a.jcc(cc::E, skip);
                let mut g = Frame::new(Ty::Void, ret_label, false);
                let here = std::mem::replace(&mut self.file, file);
                self.cond(&mut g, &cond, def.line)?;
                self.file = here;
                self.a.jcc(cc::E, skip);
                self.a.mov_rax(0);
                self.a.jmp(ret_label);
                self.a.bind(skip);
            }
            self.a.mov_rax(1);
            let ran = self.ran[name];
            self.a.store_abs(Abs::Bss(ran));
        }
        let mut f = Frame::new(ret, ret_label, false);
        let n = params.len() as i32;
        for (i, (p, t)) in params.iter().enumerate() {
            f.scopes[0].insert(p.clone(), Var { loc: Loc::Stack(16 + 8 * (n - 1 - i as i32)), ty: *t, constant: false });
        }
        self.block(&mut f, def.body.as_deref().unwrap_or_default())?;
        if ret != Ty::Void {
            self.die_with(&format!("{}:{}: `{name}` ended without returning a value", self.file, def.line));
        }
        self.a.bind(ret_label);
        self.a.b(&[0x48, 0x89, 0xEC, 0x5D, 0xC3]); // mov rsp,rbp; pop rbp; ret
        let size = (f.max * 8 + 15) & !15;
        self.a.code[frame_at..frame_at + 4].copy_from_slice(&size.to_le_bytes());
        Ok(())
    }
}

/// One source file's items, in the order the program runs them
/// (`#include`s already put in place).
pub struct Unit {
    pub file: String,
    pub items: Vec<Item>,
}

/// The compiled program: code and data (loaded at `base`), the zeroed
/// memory it needs after them, and where it starts.
pub struct Image {
    pub bytes: Vec<u8>,
    pub bss: u64,
    pub entry: u64,
}

fn collect_voids(b: &[Stmt], file: &str, out: &mut Vec<(String, Expr, String, usize)>) {
    for s in b {
        match s {
            Stmt::Void { func, cond, line } => out.push((func.clone(), cond.clone(), file.to_string(), *line)),
            Stmt::If { then, els, .. } => {
                collect_voids(then, file, out);
                if let Some(e) = els {
                    collect_voids(e, file, out);
                }
            }
            Stmt::While { body, .. } | Stmt::For { body, .. } | Stmt::Block(body) => collect_voids(body, file, out),
            Stmt::Switch { cases, default, .. } => {
                for c in cases {
                    collect_voids(&c.body, file, out);
                }
                if let Some(d) = default {
                    collect_voids(d, file, out);
                }
            }
            _ => {}
        }
    }
}

/// Names a `void` condition uses that aren't globals or functions (locals: not allowed natively).
fn names_in(e: &Expr, out: &mut Vec<String>) {
    match e {
        Expr::Var(n, _) => out.push(n.clone()),
        Expr::Unary(_, x) => names_in(x, out),
        Expr::Binary(_, a, b) => {
            names_in(a, out);
            names_in(b, out);
        }
        Expr::Ternary(a, b, c) => {
            names_in(a, out);
            names_in(b, out);
            names_in(c, out);
        }
        Expr::Call(_, args, _) => args.iter().for_each(|a| names_in(a, out)),
        Expr::Str(segs) => segs.iter().for_each(|s| {
            if let StrSeg::Expr(x) = s {
                names_in(x, out)
            }
        }),
        _ => {}
    }
}

pub fn compile(units: &[Unit], opts: Options, code_addr: u64) -> R<Image> {
    let mut a = Asm::default();
    let rt = Rt {
        die: a.label(),
        ovf: a.label(),
        divmod: a.label(),
        pow: a.label(),
        write_all: a.label(),
        write_str: a.label(),
        print_num: a.label(),
        streq: a.label(),
        canv_clear: a.label(),
        canv_size: a.label(),
        canv_put: a.label(),
        canv_show: a.label(),
        canv_sleep: a.label(),
    };
    let mut g = Gen {
        a,
        data: vec![],
        interned: HashMap::new(),
        sigs: HashMap::new(),
        globals: HashMap::new(),
        nglobals: 0,
        queue: vec![],
        voids: HashMap::new(),
        ran: HashMap::new(),
        inferring: HashSet::new(),
        rt,
        opts,
        file: String::new(),
    };
    // Functions and top-level statements.
    let mut init: Vec<(String, &Stmt)> = vec![];
    for u in units {
        g.file = u.file.clone();
        for it in &u.items {
            match it {
                Item::Func(d) => {
                    let mut params = vec![];
                    for p in &d.params {
                        if p.default.is_some() {
                            return Err(g.err(d.line, no("default parameter values")));
                        }
                        let t = match &p.ty {
                            Some(t) => ty_from(t).map_err(|w| g.err(d.line, no(&w)))?,
                            None => Ty::Int,
                        };
                        params.push((p.name.clone(), t));
                    }
                    let label = g.a.label();
                    g.sigs.insert(d.name.clone(), Sig { label, params, ret: None, def: d.clone(), file: u.file.clone(), queued: false });
                }
                Item::Stmt(s) => init.push((u.file.clone(), s)),
                Item::Struct { line, .. } | Item::Impl { line, .. } => return Err(g.err(*line, no("structs and `impl`"))),
                Item::Enum { line, .. } => return Err(g.err(*line, no("enums"))),
                Item::Trait { line, .. } => return Err(g.err(*line, no("traits"))),
                Item::ImportModule { line, .. } => return Err(g.err(*line, no("`import` of a module"))),
                Item::On { line, .. } => return Err(g.err(*line, no("`on` event handlers"))),
                Item::Import { line, .. } => return Err(g.err(*line, "an #include wasn't resolved")),
                Item::Kernel(d) | Item::Fragment(d) => return Err(g.err(d.line, no("GPU code"))),
            }
        }
    }
    // void sites: each gets an "armed" flag, each voided function a "ran" flag.
    let mut sites = vec![];
    for u in units {
        for it in &u.items {
            match it {
                Item::Func(d) => collect_voids(d.body.as_deref().unwrap_or_default(), &u.file, &mut sites),
                Item::Stmt(s) => collect_voids(std::slice::from_ref(s), &u.file, &mut sites),
                _ => {}
            }
        }
    }
    for (func, cond, file, line) in sites {
        if !g.sigs.contains_key(&func) {
            return Err(format!("{file}:{line}: void: `{func}` isn't a function"));
        }
        let mut used = vec![];
        names_in(&cond, &mut used);
        let top_level: HashSet<String> = init.iter().filter_map(|(_, s)| if let Stmt::Let { name, .. } = s { Some(name.clone()) } else { None }).collect();
        if let Some(n) = used.iter().find(|n| !top_level.contains(*n) && !g.sigs.contains_key(*n)) {
            return Err(format!("{file}:{line}: {}", no(&format!("a `void` condition that uses `{n}` (natively it may only use top-level variables)"))));
        }
        if !g.ran.contains_key(&func) {
            let r = g.global_slot();
            g.ran.insert(func.clone(), r);
        }
        let armed = g.global_slot();
        g.voids.entry(func).or_default().push(VoidSite { armed, cond, file, line });
    }

    // _start: set up the canvas, run the top level, then Main, then exit 0.
    let entry = g.a.pos();
    g.a.mov_rax(80);
    g.a.store_abs(Abs::Bss(W));
    g.a.mov_rax(24);
    g.a.store_abs(Abs::Bss(H));
    let cl = g.rt.canv_clear;
    g.a.call(cl);
    let init_l = g.a.label();
    g.a.call(init_l);
    if g.sigs.contains_key("Main") {
        let (params, l) = (g.sigs["Main"].params.len(), g.sigs["Main"].label);
        if params != 0 {
            return Err(format!("{}: `Main` takes no arguments", g.sigs["Main"].file));
        }
        g.sigs.get_mut("Main").unwrap().queued = true;
        g.queue.push("Main".into());
        g.a.call(l);
    }
    g.a.b(&[0xB8, 60, 0, 0, 0, 0x31, 0xFF, 0x0F, 0x05]); // exit(0)

    // the top level, as a function whose variables are globals
    g.a.bind(init_l);
    g.a.b(&[0x55, 0x48, 0x89, 0xE5, 0x48, 0x81, 0xEC]);
    let frame_at = g.a.pos();
    g.a.i32(0);
    let ret = g.a.label();
    let mut f = Frame::new(Ty::Void, ret, true);
    for (file, s) in &init {
        g.file = file.clone();
        g.stmt(&mut f, s)?;
    }
    g.a.bind(ret);
    g.a.b(&[0x48, 0x89, 0xEC, 0x5D, 0xC3]);
    let size = (f.max * 8 + 15) & !15;
    g.a.code[frame_at..frame_at + 4].copy_from_slice(&size.to_le_bytes());

    // every function the program can reach
    let mut done = 0;
    while done < g.queue.len() {
        let name = g.queue[done].clone();
        g.function(&name)?;
        done += 1;
    }
    runtime(&mut g);

    let code_len = g.a.code.len() as u64;
    let data_addr = (code_addr + code_len + 7) & !7;
    let pad = (data_addr - code_addr - code_len) as usize;
    let bss_addr = (data_addr + g.data.len() as u64 + 7) & !7;
    let Gen { a, data, nglobals, .. } = g;
    let mut bytes = a.link(|x| match x {
        Abs::Data(o) => data_addr + o as u64,
        Abs::Bss(o) => bss_addr + o as u64,
    });
    bytes.extend(std::iter::repeat_n(0, pad));
    bytes.extend_from_slice(&data);
    let tail = (bss_addr - data_addr - data.len() as u64) as usize;
    bytes.extend(std::iter::repeat_n(0, tail));
    Ok(Image { bytes, bss: (GLOBALS + 8 * nglobals) as u64, entry: code_addr + entry as u64 })
}

/// The machine-code runtime: output, errors, arithmetic helpers, canv.
fn runtime(g: &mut Gen) {
    let rt = &g.rt;
    let (die, ovf, divmod, pow, write_all, write_str, print_num, streq) = (rt.die, rt.ovf, rt.divmod, rt.pow, rt.write_all, rt.write_str, rt.print_num, rt.streq);
    let (canv_clear, canv_size, canv_put, canv_show, canv_sleep) = (rt.canv_clear, rt.canv_size, rt.canv_put, rt.canv_show, rt.canv_sleep);
    let divz_msg = g.intern("error: division by zero\n");
    let ovf_msg = g.intern("error: number too large\n");
    let size_msg = g.intern(&format!("error: canv: size must be 1..{CANV_W} by 1..{CANV_H}\n"));
    let a = &mut g.a;

    // die(rsi = message): write it to stderr, exit(1)
    a.bind(die);
    a.b(&[0x48, 0x8B, 0x16, 0x48, 0x83, 0xC6, 0x08]); // mov rdx,[rsi]; add rsi,8
    a.b(&[0xB8, 1, 0, 0, 0, 0xBF, 2, 0, 0, 0, 0x0F, 0x05]); // write(2, …)
    a.b(&[0xB8, 60, 0, 0, 0, 0xBF, 1, 0, 0, 0, 0x0F, 0x05]); // exit(1)
    a.bind(ovf);
    a.rsi_addr(ovf_msg);
    a.jmp(die);
    let divz = a.label();
    a.bind(divz);
    a.rsi_addr(divz_msg);
    a.jmp(die);

    // write_all(rsi = bytes, rdx = length) to stdout
    a.bind(write_all);
    let (top, end) = (a.label(), a.label());
    a.bind(top);
    a.b(&[0x48, 0x85, 0xD2]); // test rdx,rdx
    a.jcc(cc::E, end);
    a.b(&[0xB8, 1, 0, 0, 0, 0xBF, 1, 0, 0, 0, 0x0F, 0x05]); // write(1, rsi, rdx)
    a.test_rax();
    a.jcc(cc::LE, end);
    a.b(&[0x48, 0x01, 0xC6, 0x48, 0x29, 0xC2]); // add rsi,rax; sub rdx,rax
    a.jmp(top);
    a.bind(end);
    a.b(&[0xC3]);

    // write_str(rsi = length-prefixed text)
    a.bind(write_str);
    a.b(&[0x48, 0x8B, 0x16, 0x48, 0x83, 0xC6, 0x08]);
    a.jmp(write_all);

    // print_num(rax = value, r9 = base, r10 = signed)
    a.bind(print_num);
    a.b(&[0x55, 0x48, 0x89, 0xE5, 0x48, 0x83, 0xEC, 0x50]); // push rbp; mov rbp,rsp; sub rsp,80
    a.b(&[0x48, 0x89, 0xEF, 0x45, 0x31, 0xC0]); // mov rdi,rbp; xor r8d,r8d
    let digits = a.label();
    a.b(&[0x4D, 0x85, 0xD2]); // test r10,r10
    a.jcc(cc::E, digits);
    a.test_rax();
    a.jcc(cc::NS, digits);
    a.b(&[0x48, 0xF7, 0xD8, 0x41, 0xB8, 1, 0, 0, 0]); // neg rax; mov r8d,1
    a.bind(digits);
    let below = a.label();
    a.b(&[0x31, 0xD2, 0x49, 0xF7, 0xF1]); // xor edx,edx; div r9
    a.b(&[0x80, 0xFA, 0x0A]); // cmp dl,10
    a.jcc(cc::B, below);
    a.b(&[0x80, 0xC2, 0x27]); // add dl,39
    a.bind(below);
    a.b(&[0x80, 0xC2, 0x30, 0x48, 0xFF, 0xCF, 0x88, 0x17]); // add dl,'0'; dec rdi; mov [rdi],dl
    a.test_rax();
    a.jcc(cc::NE, digits);
    let out = a.label();
    a.b(&[0x4D, 0x85, 0xC0]); // test r8,r8
    a.jcc(cc::E, out);
    a.b(&[0x48, 0xFF, 0xCF, 0xC6, 0x07, b'-']); // dec rdi; mov byte [rdi],'-'
    a.bind(out);
    a.b(&[0x48, 0x89, 0xFE, 0x48, 0x89, 0xEA, 0x48, 0x29, 0xFA]); // mov rsi,rdi; mov rdx,rbp; sub rdx,rdi
    a.call(write_all);
    a.b(&[0x48, 0x89, 0xEC, 0x5D, 0xC3]);

    // divmod: rax = rax div_euclid rcx, rdx = rax rem_euclid rcx
    a.bind(divmod);
    let (normal, done, negdiv) = (a.label(), a.label(), a.label());
    a.b(&[0x48, 0x85, 0xC9]); // test rcx,rcx
    a.jcc(cc::E, divz);
    a.b(&[0x48, 0x83, 0xF9, 0xFF]); // cmp rcx,-1
    a.jcc(cc::NE, normal);
    a.b(&[0x48, 0xF7, 0xD8]); // neg rax
    a.jcc(cc::O, ovf);
    a.b(&[0x31, 0xD2, 0xC3]); // xor edx,edx; ret
    a.bind(normal);
    a.b(&[0x48, 0x99, 0x48, 0xF7, 0xF9]); // cqo; idiv rcx
    a.b(&[0x48, 0x85, 0xD2]); // test rdx,rdx
    a.jcc(cc::NS, done);
    a.b(&[0x48, 0x85, 0xC9]);
    a.jcc(cc::S, negdiv);
    a.b(&[0x48, 0xFF, 0xC8, 0x48, 0x01, 0xCA, 0xC3]); // dec rax; add rdx,rcx; ret
    a.bind(negdiv);
    a.b(&[0x48, 0xFF, 0xC0, 0x48, 0x29, 0xCA]); // inc rax; sub rdx,rcx
    a.bind(done);
    a.b(&[0xC3]);

    // pow: rax = rax ** rcx (square and multiply)
    a.bind(pow);
    let neg_exp = a.label();
    a.b(&[0x48, 0x85, 0xC9]);
    a.jcc(cc::S, neg_exp);
    a.b(&[0x48, 0x89, 0xC2, 0xB8, 1, 0, 0, 0]); // mov rdx,rax; mov eax,1
    let (lp, skip, fin) = (a.label(), a.label(), a.label());
    a.bind(lp);
    a.b(&[0x48, 0x85, 0xC9]);
    a.jcc(cc::E, fin);
    a.b(&[0xF6, 0xC1, 0x01]); // test cl,1
    a.jcc(cc::E, skip);
    a.b(&[0x48, 0x0F, 0xAF, 0xC2]); // imul rax,rdx
    a.jcc(cc::O, ovf);
    a.bind(skip);
    a.b(&[0x48, 0xD1, 0xE9]); // shr rcx,1
    a.jcc(cc::E, fin);
    a.b(&[0x48, 0x0F, 0xAF, 0xD2]); // imul rdx,rdx
    a.jcc(cc::O, ovf);
    a.jmp(lp);
    a.bind(fin);
    a.b(&[0xC3]);
    a.bind(neg_exp);
    let m = g.intern("error: a negative power of a whole number isn't whole (wpp has no floats)\n");
    let a = &mut g.a;
    a.rsi_addr(m);
    a.jmp(die);

    // streq(rax, rcx) -> rax 1/0
    a.bind(streq);
    let no_l = a.label();
    a.b(&[0x48, 0x8B, 0x10, 0x48, 0x3B, 0x11]); // mov rdx,[rax]; cmp rdx,[rcx]
    a.jcc(cc::NE, no_l);
    a.b(&[0x48, 0x8D, 0x70, 0x08, 0x48, 0x8D, 0x79, 0x08, 0x48, 0x89, 0xD1, 0xF3, 0xA6]); // lea rsi,[rax+8]; lea rdi,[rcx+8]; mov rcx,rdx; repe cmpsb
    a.jcc(cc::NE, no_l);
    a.b(&[0xB8, 1, 0, 0, 0, 0xC3]);
    a.bind(no_l);
    a.b(&[0x31, 0xC0, 0xC3]);

    // canv_clear: every cell a space (length 1, ' ')
    a.bind(canv_clear);
    a.load_abs(Abs::Bss(W));
    a.rcx_rax();
    a.load_abs(Abs::Bss(H));
    a.b(&[0x48, 0x0F, 0xAF, 0xC8]); // imul rcx,rax
    a.abs64(&[0x48, 0xBF], Abs::Bss(CELLS)); // mov rdi, cells
    a.b(&[0x48, 0xC7, 0xC0, 0x01, 0x20, 0, 0, 0xF3, 0x48, 0xAB, 0xC3]); // mov rax,0x2001; rep stosq; ret

    // canv_size(rcx = w, rax = h)
    a.bind(canv_size);
    let bad = a.label();
    a.b(&[0x48, 0x83, 0xF9, 0x01]); // cmp rcx,1
    a.jcc(cc::L, bad);
    a.b(&[0x48, 0x81, 0xF9]); // cmp rcx, CANV_W
    a.i32(CANV_W as i32);
    a.jcc(cc::G, bad);
    a.b(&[0x48, 0x83, 0xF8, 0x01]); // cmp rax,1
    a.jcc(cc::L, bad);
    a.b(&[0x48, 0x3D]); // cmp rax, CANV_H
    a.i32(CANV_H as i32);
    a.jcc(cc::G, bad);
    a.store_abs(Abs::Bss(H));
    a.b(&[0x48, 0x89, 0xC8]); // mov rax,rcx
    a.store_abs(Abs::Bss(W));
    a.jmp(canv_clear);
    a.bind(bad);
    a.rsi_addr(size_msg);
    a.jmp(die);

    // canv_put(r8 = x, r9 = y, rsi = text)
    a.bind(canv_put);
    let (lp, done, not_nl, got, fits, skip) = (a.label(), a.label(), a.label(), a.label(), a.label(), a.label());
    a.b(&[0x48, 0x8B, 0x0E, 0x48, 0x83, 0xC6, 0x08, 0x4D, 0x89, 0xC2]); // mov rcx,[rsi]; add rsi,8; mov r10,r8
    a.bind(lp);
    a.b(&[0x48, 0x85, 0xC9]);
    a.jcc(cc::E, done);
    a.b(&[0x0F, 0xB6, 0x06, 0x3C, 0x0A]); // movzx eax,byte [rsi]; cmp al,10
    a.jcc(cc::NE, not_nl);
    a.b(&[0x49, 0xFF, 0xC1, 0x4D, 0x89, 0xC2, 0x48, 0xFF, 0xC6, 0x48, 0xFF, 0xC9]); // inc r9; mov r10,r8; inc rsi; dec rcx
    a.jmp(lp);
    a.bind(not_nl);
    // rdx = bytes in this character (from its first byte)
    for (limit, n) in [(0xC0u8, 1u8), (0xE0, 2), (0xF0, 3)] {
        a.b(&[0xBA, n, 0, 0, 0, 0x3C, limit]); // mov edx,n; cmp al,limit
        a.jcc(cc::B, got);
    }
    a.b(&[0xBA, 4, 0, 0, 0]);
    a.bind(got);
    a.b(&[0x48, 0x39, 0xCA]); // cmp rdx,rcx
    a.jcc(0x6, fits); // jbe
    a.b(&[0x48, 0x89, 0xCA]); // mov rdx,rcx
    a.bind(fits);
    a.b(&[0x4D, 0x85, 0xD2]); // test r10,r10
    a.jcc(cc::S, skip);
    a.load_abs(Abs::Bss(W));
    a.b(&[0x49, 0x39, 0xC2]); // cmp r10,rax
    a.jcc(cc::GE, skip);
    a.b(&[0x4D, 0x85, 0xC9]); // test r9,r9
    a.jcc(cc::S, skip);
    a.load_abs(Abs::Bss(H));
    a.b(&[0x49, 0x39, 0xC1]); // cmp r9,rax
    a.jcc(cc::GE, skip);
    a.load_abs(Abs::Bss(W));
    a.b(&[0x49, 0x0F, 0xAF, 0xC1, 0x4C, 0x01, 0xD0]); // imul rax,r9; add rax,r10
    a.abs64(&[0x48, 0xBF], Abs::Bss(CELLS));
    a.b(&[0x48, 0x8D, 0x3C, 0xC7]); // lea rdi,[rdi+rax*8]
    a.b(&[0x48, 0xC7, 0x07, 0, 0, 0, 0, 0x88, 0x17]); // mov qword [rdi],0; mov [rdi],dl
    a.b(&[0x49, 0x89, 0xCB, 0x48, 0x8D, 0x7F, 0x01, 0x48, 0x89, 0xD1, 0x56, 0xF3, 0xA4, 0x5E, 0x4C, 0x89, 0xD9]); // save rcx; copy rdx bytes; restore
    a.bind(skip);
    a.b(&[0x48, 0x01, 0xD6, 0x48, 0x29, 0xD1, 0x49, 0xFF, 0xC2]); // add rsi,rdx; sub rcx,rdx; inc r10
    a.jmp(lp);
    a.bind(done);
    a.b(&[0xC3]);

    // canv_show: "\x1b[H", then each row and a newline, in one write
    a.bind(canv_show);
    let (row, cell, eol, fin) = (a.label(), a.label(), a.label(), a.label());
    a.abs64(&[0x48, 0xBF], Abs::Bss(OUT));
    a.b(&[0xC7, 0x07, 0x1B, 0x5B, 0x48, 0x00, 0x48, 0x83, 0xC7, 0x03]); // "\x1b[H"; rdi += 3
    a.abs64(&[0x48, 0xBE], Abs::Bss(CELLS));
    a.load_abs(Abs::Bss(H));
    a.b(&[0x49, 0x89, 0xC1]); // mov r9,rax
    a.bind(row);
    a.b(&[0x4D, 0x85, 0xC9]);
    a.jcc(cc::E, fin);
    a.load_abs(Abs::Bss(W));
    a.b(&[0x49, 0x89, 0xC0]); // mov r8,rax
    a.bind(cell);
    a.b(&[0x4D, 0x85, 0xC0]);
    a.jcc(cc::E, eol);
    a.b(&[0x0F, 0xB6, 0x0E, 0x56, 0x48, 0xFF, 0xC6, 0xF3, 0xA4, 0x5E, 0x48, 0x83, 0xC6, 0x08, 0x49, 0xFF, 0xC8]); // copy the cell; next
    a.jmp(cell);
    a.bind(eol);
    a.b(&[0xC6, 0x07, 0x0A, 0x48, 0xFF, 0xC7, 0x49, 0xFF, 0xC9]); // '\n'; next row
    a.jmp(row);
    a.bind(fin);
    a.b(&[0x48, 0x89, 0xFA]); // mov rdx,rdi
    a.abs64(&[0x48, 0xBE], Abs::Bss(OUT));
    a.b(&[0x48, 0x29, 0xF2]); // sub rdx,rsi
    a.jmp(write_all);

    // canv_sleep(rax = ms)
    a.bind(canv_sleep);
    let back = a.label();
    a.test_rax();
    a.jcc(cc::LE, back);
    a.b(&[0x48, 0xC7, 0xC1, 0xE8, 0x03, 0, 0, 0x31, 0xD2, 0x48, 0xF7, 0xF1]); // rcx=1000; xor edx,edx; div rcx
    a.b(&[0x48, 0x69, 0xD2, 0x40, 0x42, 0x0F, 0x00, 0x52, 0x50]); // rdx *= 1000000; push rdx; push rax
    a.b(&[0x48, 0x89, 0xE7, 0x31, 0xF6, 0xB8, 35, 0, 0, 0, 0x0F, 0x05, 0x48, 0x83, 0xC4, 0x10]); // nanosleep(rsp, 0); add rsp,16
    a.bind(back);
    a.b(&[0xC3]);
}
