//! Zsharpend syntax trees to x86-64 machine code.
//!
//! Values are 64-bit: whole numbers, booleans (0/1), floats (IEEE bits),
//! text (the address of a length-prefixed string) and lists (the address
//! of a `[len, cap, data]` header). Every value's type is known at compile
//! time; anything wpp can't type or doesn't compile yet is an error that
//! names it, so a program either compiles exactly or not at all.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use zsharpend::ast::*;

use crate::asm::{cc, Abs, Asm, Label};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Ty {
    Int,
    Bool,
    Str,
    Float,
    Void,
    /// A list; the number indexes the element-type table.
    List(u32),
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
const HP: usize = 16; // heap: next free byte
const HE: usize = 24; // heap: end of the current chunk
const SAVE_P: usize = 32;
const SAVE_E: usize = 40;
const OUTLEN: usize = 48;
const OUTFD: usize = 56;
const OUTBUF: usize = 64;
const OUTCAP: i32 = 1 << 16;
const CELLS: usize = OUTBUF + OUTCAP as usize;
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
    /// A parameter without a type annotation takes the type of the first call's argument.
    params: Vec<(String, Option<Ty>)>,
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
    fpow: Label,
    fmod: Label,
    f2i: Label,
    write_all: Label,
    write_str: Label,
    flush: Label,
    exit: Label,
    print_num: Label,
    streq: Label,
    strlen: Label,
    alloc: Label,
    heap_mark: Label,
    heap_reset: Label,
    list_new: Label,
    list_get: Label,
    list_push: Label,
    list_pop: Label,
    list_concat: Label,
    list_copy: Label,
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
    /// Element types of the list types (`Ty::List(i)` holds `elems[i]`).
    elems: Vec<Ty>,
    /// A printing routine per list type, made on first use.
    list_printers: HashMap<Ty, Label>,
    printers_todo: Vec<Ty>,
    /// The type an empty `[]` about to be compiled should have.
    expect: Option<Ty>,
    rt: Rt,
    opts: Options,
    file: String,
}

type R<T> = Result<T, String>;

const PRINTS: &[&str] = &["print", "Print", "println", "Printl"];

fn no(what: &str) -> String {
    format!("wpp can't compile {what} to machine code yet (run it with whetstone)")
}

fn num(t: Ty) -> bool {
    matches!(t, Ty::Int | Ty::Float)
}

/// `xs.push(v)` → `push(xs, v)`: a method call on a built-in.
fn as_builtin_call(e: &Expr) -> Option<(String, Vec<Expr>, usize)> {
    match e {
        Expr::Call(c, args, l) => match &**c {
            Expr::Var(n, _) => Some((n.clone(), args.clone(), *l)),
            Expr::Field(obj, m, false) => Some((m.clone(), std::iter::once((**obj).clone()).chain(args.iter().cloned()).collect(), *l)),
            _ => None,
        },
        _ => None,
    }
}

/// `xs[i]` (as either syntax tree).
fn as_index(e: &Expr) -> Option<(&Expr, &Expr)> {
    match e {
        Expr::Index(o, i) => Some((o, i)),
        Expr::Subscript(o, subs) => match subs.as_slice() {
            [Sub::At(i)] => Some((o, i)),
            _ => None,
        },
        _ => None,
    }
}

impl Gen {
    fn err(&self, line: usize, msg: impl std::fmt::Display) -> String {
        format!("{}:{line}: {msg}", self.file)
    }

    // ── Types ──

    fn list_of(&mut self, e: Ty) -> Ty {
        match self.elems.iter().position(|x| *x == e) {
            Some(i) => Ty::List(i as u32),
            None => {
                self.elems.push(e);
                Ty::List(self.elems.len() as u32 - 1)
            }
        }
    }

    fn elem(&self, t: Ty) -> Ty {
        match t {
            Ty::List(i) => self.elems[i as usize],
            _ => Ty::Void,
        }
    }

    fn tname(&self, t: Ty) -> String {
        match t {
            Ty::Int => "int".into(),
            Ty::Bool => "bool".into(),
            Ty::Str => "str".into(),
            Ty::Float => "float".into(),
            Ty::Void => "nothing".into(),
            Ty::List(_) => format!("list<{}>", self.tname(self.elem(t))),
        }
    }

    fn ty_name(&mut self, name: &str) -> R<Ty> {
        if let Some(inner) = name.strip_prefix("list<").and_then(|r| r.strip_suffix('>')) {
            let e = self.ty_name(inner.trim())?;
            return Ok(self.list_of(e));
        }
        Ok(match name {
            "int" | "integer" | "i64" | "I64" | "isize" | "u64" | "U64" | "usize" | "i32" | "I32" | "u32" | "U32" | "i16" | "I16" | "u16" | "U16" | "i8" | "I8"
            | "u8" | "U8" | "byte" => Ty::Int,
            "float" | "f64" | "F64" | "f32" | "F32" => Ty::Float,
            "bool" | "boolean" | "Bool" => Ty::Bool,
            "text" | "string" | "str" | "String" => Ty::Str,
            "void" | "U0" => Ty::Void,
            "list" | "array" => return Err("a list type without its element type (write `list<int>`)".into()),
            other => return Err(format!("the type `{other}`")),
        })
    }

    fn ty_from(&mut self, t: &Type) -> R<Ty> {
        if t.array && !t.name.starts_with("list<") {
            let e = self.ty_name(&t.name)?;
            return Ok(self.list_of(e));
        }
        self.ty_name(&t.name)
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

    // ── Types without generating code (return types, empty lists) ──

    fn env_of(&self, f: &Frame) -> HashMap<String, Ty> {
        let mut env = HashMap::new();
        for s in &f.scopes {
            for (k, v) in s {
                env.insert(k.clone(), v.ty);
            }
        }
        env
    }

    fn ret_ty(&mut self, name: &str) -> R<Ty> {
        let s = &self.sigs[name];
        if let Some(t) = s.ret {
            return Ok(t);
        }
        let (file, line) = (s.file.clone(), s.def.line);
        let t = match s.def.ret.clone() {
            Some(t) => self.ty_from(&t).map_err(|w| format!("{file}:{line}: {}", no(&w)))?,
            None => {
                if !self.inferring.insert(name.to_string()) {
                    return Ok(Ty::Int);
                }
                let s = &self.sigs[name];
                let mut env: HashMap<String, Ty> = s.params.iter().map(|(n, t)| (n.clone(), t.unwrap_or(Ty::Int))).collect();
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
        for (i, s) in b.iter().enumerate() {
            let found = match s {
                Stmt::Let { name, ty, value, .. } => {
                    let t = match (ty, value) {
                        (Some(t), _) => self.ty_from(t).unwrap_or(Ty::Int),
                        (None, Some(Expr::List(xs))) if xs.is_empty() => {
                            let e = self.push_hint(name, &b[i + 1..], env)?.unwrap_or(Ty::Int);
                            self.list_of(e)
                        }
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
                Stmt::For { var, index, iter, body, .. } => {
                    let it = self.static_ty(iter, env)?;
                    match (index, it) {
                        (None, Ty::List(_)) => {
                            env.insert(var.clone(), self.elem(it));
                        }
                        (Some(ix), Ty::List(_)) => {
                            env.insert(var.clone(), Ty::Int);
                            env.insert(ix.clone(), self.elem(it));
                        }
                        (ix, _) => {
                            env.insert(var.clone(), Ty::Int);
                            if let Some(ix) = ix {
                                env.insert(ix.clone(), Ty::Int);
                            }
                        }
                    }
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

    /// The element type of `let name = []`, from a later `push(name, v)`.
    fn push_hint(&mut self, name: &str, rest: &[Stmt], env: &HashMap<String, Ty>) -> R<Option<Ty>> {
        fn find<'a>(name: &str, b: &'a [Stmt], out: &mut Option<&'a Expr>) {
            for s in b {
                if out.is_some() {
                    return;
                }
                match s {
                    Stmt::Expr(e, _) | Stmt::Bare(e, _) => scan(name, e, out),
                    Stmt::Let { value: Some(e), .. } | Stmt::Assign { value: e, .. } | Stmt::Return(Some(e), _) => scan(name, e, out),
                    Stmt::If { then, els, .. } => {
                        find(name, then, out);
                        if let Some(e) = els {
                            find(name, e, out);
                        }
                    }
                    Stmt::While { body, .. } | Stmt::For { body, .. } | Stmt::Block(body) => find(name, body, out),
                    Stmt::Switch { cases, default, .. } => {
                        for c in cases {
                            find(name, &c.body, out);
                        }
                        if let Some(d) = default {
                            find(name, d, out);
                        }
                    }
                    _ => {}
                }
            }
        }
        fn scan<'a>(name: &str, e: &'a Expr, out: &mut Option<&'a Expr>) {
            if let Expr::Call(c, args, _) = e {
                let hit = match (&**c, args.as_slice()) {
                    (Expr::Var(f, _), [Expr::Var(n, _), v]) if f == "push" && n == name => Some(v),
                    (Expr::Field(o, f, false), [v]) if f == "push" && matches!(&**o, Expr::Var(n, _) if n == name) => Some(v),
                    _ => None,
                };
                if let Some(v) = hit {
                    *out = Some(v);
                }
            }
        }
        let mut hit = None;
        find(name, rest, &mut hit);
        match hit {
            Some(v) => {
                let v = v.clone();
                Ok(Some(self.static_ty(&v, env)?))
            }
            None => Ok(None),
        }
    }

    fn static_ty(&mut self, e: &Expr, env: &HashMap<String, Ty>) -> R<Ty> {
        Ok(match e {
            Expr::Bool(_) => Ty::Bool,
            Expr::Float(_) => Ty::Float,
            Expr::Str(_) => Ty::Str,
            Expr::Var(n, _) => env.get(n).copied().or_else(|| self.globals.get(n).map(|v| v.ty)).unwrap_or(Ty::Int),
            Expr::List(xs) => match xs.first() {
                Some(x) => {
                    let t = self.static_ty(x, env)?;
                    self.list_of(t)
                }
                None => self.list_of(Ty::Int),
            },
            Expr::Unary("!", _) => Ty::Bool,
            Expr::Unary(_, x) => self.static_ty(x, env)?,
            Expr::Binary(op, l, r) => match *op {
                "==" | "!=" | "<" | ">" | "<=" | ">=" => Ty::Bool,
                "&&" | "||" => self.static_ty(l, env)?,
                _ => {
                    let (a, b) = (self.static_ty(l, env)?, self.static_ty(r, env)?);
                    if matches!(a, Ty::List(_)) {
                        a
                    } else if a == Ty::Float || b == Ty::Float || (*op == "**" && matches!(&**r, Expr::Unary("-", _))) {
                        Ty::Float
                    } else {
                        Ty::Int
                    }
                }
            },
            Expr::Ternary(_, a, _) => self.static_ty(a, env)?,
            Expr::Call(..) | Expr::Index(..) | Expr::Subscript(..) => {
                if let Some((o, _)) = as_index(e) {
                    let t = self.static_ty(o, env)?;
                    return Ok(self.elem(t));
                }
                let Some((name, args, _)) = as_builtin_call(e) else { return Ok(Ty::Void) };
                match name.as_str() {
                    "len" | "int" | "to_int" | "floor" | "ceil" | "round" => Ty::Int,
                    "float" | "to_float" | "sqrt" => Ty::Float,
                    "abs" | "min" | "max" | "push" => match args.first() {
                        Some(a) => self.static_ty(a, env)?,
                        None => Ty::Int,
                    },
                    "pop" => match args.first() {
                        Some(a) => {
                            let t = self.static_ty(a, env)?;
                            self.elem(t)
                        }
                        None => Ty::Void,
                    },
                    "canv" => match args.first() {
                        Some(Expr::Str(s)) if matches!(s.as_slice(), [StrSeg::Lit(x)] if x == "width" || x == "height") => Ty::Int,
                        _ => Ty::Void,
                    },
                    n if self.sigs.contains_key(n) => {
                        // an untyped parameter takes its first argument's type
                        let unknown: Vec<usize> = self.sigs[n].params.iter().enumerate().filter(|(_, p)| p.1.is_none()).map(|(i, _)| i).collect();
                        for i in unknown {
                            if let Some(a) = args.get(i) {
                                let t = self.static_ty(a, env)?;
                                self.sigs.get_mut(n).unwrap().params[i].1 = Some(t);
                            }
                        }
                        self.ret_ty(n)?
                    }
                    _ => Ty::Void,
                }
            }
            _ => Ty::Int,
        })
    }

    // ── Statements ──

    fn block(&mut self, f: &mut Frame, b: &[Stmt]) -> R<()> {
        f.scopes.push(HashMap::new());
        let saved = f.slots;
        self.stmts(f, b)?;
        f.slots = saved;
        f.scopes.pop();
        Ok(())
    }

    /// Statements in order; `let x = []` looks ahead for its element type.
    fn stmts(&mut self, f: &mut Frame, b: &[Stmt]) -> R<()> {
        for (i, s) in b.iter().enumerate() {
            if let Stmt::Let { name, ty: None, value: Some(Expr::List(xs)), line, .. } = s {
                if xs.is_empty() {
                    let env = self.env_of(f);
                    let e = self.push_hint(name, &b[i + 1..], &env)?.ok_or_else(|| self.err(*line, format!("can't tell what `{name}` will hold: write `let {name}: list<int> = []`")))?;
                    let t = self.list_of(e);
                    self.expect = Some(t);
                }
            }
            self.stmt(f, s)?;
            self.expect = None;
        }
        Ok(())
    }

    fn stmt(&mut self, f: &mut Frame, s: &Stmt) -> R<()> {
        match s {
            Stmt::Let { name, ty, value, global, constant, line, .. } => {
                let declared = match ty {
                    Some(t) => Some(self.ty_from(t).map_err(|w| self.err(*line, no(&w)))?),
                    None => None,
                };
                let t = match value {
                    Some(v) => {
                        if declared.is_some() {
                            self.expect = declared;
                        }
                        let mut t = self.expr(f, v, *line)?;
                        if declared == Some(Ty::Float) && t == Ty::Int {
                            self.int_to_float();
                            t = Ty::Float;
                        }
                        if let Some(d) = declared.filter(|d| *d != t) {
                            return Err(self.err(*line, format!("`{name}` is {} but its value is {}", self.tname(d), self.tname(t))));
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
                            Ty::List(_) => {
                                self.a.b(&[0x31, 0xC9]); // xor ecx,ecx
                                let l = self.rt.list_new;
                                self.a.call(l);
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
                let value = if *op == "=" {
                    value.clone()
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
                    Expr::Binary(bin, Box::new(target.clone()), Box::new(value.clone()))
                };
                if let Some((obj, idx)) = as_index(target) {
                    // value, list, index → the element's address
                    let lt = self.expr(f, obj, *line)?;
                    let Ty::List(_) = lt else { return Err(self.err(*line, format!("can't index {}", self.tname(lt)))) };
                    let et = self.elem(lt);
                    self.expect = Some(et);
                    let t = self.expr(f, &value, *line)?;
                    if t != et {
                        return Err(self.err(*line, format!("this list holds {}, not {}", self.tname(et), self.tname(t))));
                    }
                    self.a.push_rax();
                    self.expr(f, obj, *line)?;
                    self.a.push_rax();
                    self.int_expr(f, idx, *line)?;
                    self.a.rcx_rax();
                    self.a.pop_rax();
                    let pre = self.intern(&format!("error: line {line}: index "));
                    self.a.rsi_addr(pre);
                    self.a.b(&[0x41, 0xB8, 1, 0, 0, 0]); // mov r8d,1: want the address
                    let g = self.rt.list_get;
                    self.a.call(g);
                    self.a.pop_rcx();
                    self.a.b(&[0x48, 0x89, 0x08]); // mov [rax],rcx
                    return Ok(());
                }
                let Expr::Var(name, _) = target else { return Err(self.err(*line, no("assignment to a field"))) };
                let v = self.var(f, name, *line)?;
                if v.constant {
                    return Err(self.err(*line, format!("`{name}` is a constant")));
                }
                self.expect = Some(v.ty);
                let t = self.expr(f, &value, *line)?;
                if t != v.ty {
                    return Err(self.err(*line, format!("`{name}` is {} but is given {}", self.tname(v.ty), self.tname(t))));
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
            Stmt::For { var, index, iter, body, line } => self.for_loop(f, var, index.as_deref(), iter, body, *line)?,
            Stmt::Return(v, line) => {
                if f.init {
                    return Err(self.err(*line, "`return` outside a function"));
                }
                let mut t = match v {
                    Some(e) => {
                        self.expect = Some(f.ret);
                        self.expr(f, e, *line)?
                    }
                    None => Ty::Void,
                };
                if f.ret == Ty::Float && t == Ty::Int {
                    self.int_to_float();
                    t = Ty::Float;
                }
                if t != f.ret {
                    return Err(self.err(*line, format!("this function returns {}, not {}", self.tname(f.ret), self.tname(t))));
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

    fn for_loop(&mut self, f: &mut Frame, var: &str, index: Option<&str>, iter: &Expr, body: &[Stmt], line: usize) -> R<()> {
        f.scopes.push(HashMap::new());
        let saved = f.slots;
        let (top, next, end) = (self.a.label(), self.a.label(), self.a.label());
        // a range: a..b, a..=b, range(n), range(a, b), or a whole number n
        let range = match iter {
            Expr::Range(a, b, incl) => Some(((**a).clone(), (**b).clone(), *incl)),
            Expr::Call(c, args, _) if matches!(&**c, Expr::Var(n, _) if n == "range") && (1..=2).contains(&args.len()) => {
                if args.len() == 1 {
                    Some((Expr::Int(0), args[0].clone(), false))
                } else {
                    Some((args[0].clone(), args[1].clone(), false))
                }
            }
            _ => None,
        };
        let (from, to, incl, list) = match range {
            Some((a, b, incl)) => (Some(a), Some(b), incl, None),
            None => {
                let t = self.expr(f, iter, line)?;
                match t {
                    Ty::Int => {
                        let n = Var { loc: Loc::Stack(f.slot()), ty: Ty::Int, constant: true };
                        self.store(n);
                        (None, None, false, Some((n, Ty::Int)))
                    }
                    Ty::List(_) => {
                        // a copy, as Whetstone loops over a snapshot
                        let l = self.rt.list_copy;
                        self.a.call(l);
                        let v = Var { loc: Loc::Stack(f.slot()), ty: t, constant: true };
                        self.store(v);
                        (None, None, false, Some((v, t)))
                    }
                    other => return Err(self.err(line, no(&format!("a `for` over {}", self.tname(other))))),
                }
            }
        };
        let iv = Var { loc: Loc::Stack(f.slot()), ty: Ty::Int, constant: false };
        let ev = Var { loc: Loc::Stack(f.slot()), ty: Ty::Int, constant: true };
        let start = Var { loc: Loc::Stack(f.slot()), ty: Ty::Int, constant: true };
        match &list {
            None => {
                self.int_expr(f, from.as_ref().unwrap(), line)?;
                self.store(iv);
                self.store(start);
                self.int_expr(f, to.as_ref().unwrap(), line)?;
                self.store(ev);
            }
            Some((n, Ty::Int)) => {
                self.a.mov_rax(0);
                self.store(iv);
                self.store(start);
                self.load(*n);
                self.store(ev);
            }
            Some((l, _)) => {
                self.a.mov_rax(0);
                self.store(iv);
                self.store(start);
                self.load(*l);
                self.a.b(&[0x48, 0x8B, 0x00]); // mov rax,[rax]: its length
                self.store(ev);
            }
        }
        // the loop's names
        let (counter, value) = match index {
            Some(ix) => (Some(var.to_string()), ix.to_string()),
            None => (None, var.to_string()),
        };
        let elem_t = match &list {
            Some((_, t @ Ty::List(_))) => self.elem(*t),
            _ => Ty::Int,
        };
        let vv = Var { loc: Loc::Stack(f.slot()), ty: elem_t, constant: false };
        let cv = Var { loc: Loc::Stack(f.slot()), ty: Ty::Int, constant: false };
        f.scopes.last_mut().unwrap().insert(value, vv);
        if let Some(c) = counter {
            f.scopes.last_mut().unwrap().insert(c, cv);
        }
        self.a.bind(top);
        self.load(ev);
        self.a.rcx_rax();
        self.load(iv);
        self.a.b(&[0x48, 0x39, 0xC8]); // cmp rax, rcx
        self.a.jcc(if incl { cc::G } else { cc::GE }, end);
        // value and counter for this pass
        match &list {
            Some((l, Ty::List(_))) => {
                self.load(*l);
                self.a.b(&[0x48, 0x8B, 0x40, 0x10]); // mov rax,[rax+16]
                self.a.rcx_rax();
                self.load(iv);
                self.a.b(&[0x48, 0x8B, 0x04, 0xC1]); // mov rax,[rcx+rax*8]
                self.store(vv);
            }
            _ => {
                self.load(iv);
                self.store(vv);
            }
        }
        self.load(start);
        self.a.rcx_rax();
        self.load(iv);
        self.a.b(&[0x48, 0x29, 0xC8]); // sub rax,rcx
        self.store(cv);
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
            Ty::Str | Ty::List(_) => self.a.b(&[0x48, 0x8B, 0x10, 0x48, 0x85, 0xD2]), // mov rdx,[rax]; test rdx,rdx
            Ty::Float => self.a.b(&[0x48, 0x89, 0xC2, 0x48, 0xD1, 0xE2]),          // mov rdx,rax; shl rdx,1 (±0 is false)
            Ty::Void => return Err(self.err(line, "a call that returns nothing has no truth value")),
        }
        Ok(())
    }

    fn int_expr(&mut self, f: &mut Frame, e: &Expr, line: usize) -> R<()> {
        let t = self.expr(f, e, line)?;
        if t != Ty::Int {
            return Err(self.err(line, format!("expected a whole number, got {}", self.tname(t))));
        }
        Ok(())
    }

    /// A number in rax as a float.
    fn num_expr(&mut self, f: &mut Frame, e: &Expr, line: usize) -> R<()> {
        match self.expr(f, e, line)? {
            Ty::Float => Ok(()),
            Ty::Int => {
                self.int_to_float();
                Ok(())
            }
            t => Err(self.err(line, format!("expected a number, got {}", self.tname(t)))),
        }
    }

    fn int_to_float(&mut self) {
        self.a.b(&[0xF2, 0x48, 0x0F, 0x2A, 0xC0, 0x66, 0x48, 0x0F, 0x7E, 0xC0]); // cvtsi2sd xmm0,rax; movq rax,xmm0
    }

    // ── Expressions: the value ends up in rax ──

    fn expr(&mut self, f: &mut Frame, e: &Expr, line: usize) -> R<Ty> {
        let expect = self.expect.take();
        Ok(match e {
            Expr::Int(i) => {
                self.a.mov_rax(*i);
                Ty::Int
            }
            Expr::Float(x) => {
                self.a.b(&[0x48, 0xB8]);
                self.a.b(&x.to_bits().to_le_bytes());
                Ty::Float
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
            Expr::List(xs) => {
                let lt = match (xs.first(), expect) {
                    (_, Some(t @ Ty::List(_))) => t,
                    (Some(x), _) => {
                        let env = self.env_of(f);
                        let t = self.static_ty(x, &env)?;
                        self.list_of(t)
                    }
                    (None, _) => return Err(self.err(line, "can't tell what this empty list holds: give it a type, e.g. `let xs: list<int> = []`")),
                };
                let et = self.elem(lt);
                self.a.mov_rax(xs.len() as i64);
                self.a.rcx_rax();
                let l = self.rt.list_new;
                self.a.call(l);
                self.a.push_rax();
                for (i, x) in xs.iter().enumerate() {
                    self.expect = Some(et);
                    let t = self.expr(f, x, line)?;
                    if t != et {
                        return Err(self.err(line, format!("a list of {} can't hold {} (wpp's lists hold one type{})", self.tname(et), self.tname(t), if et == Ty::Float { "; write 2.0 for a whole float" } else { "" })));
                    }
                    self.a.b(&[0x48, 0x8B, 0x0C, 0x24, 0x48, 0x8B, 0x49, 0x10, 0x48, 0x89, 0x81]); // mov rcx,[rsp]; mov rcx,[rcx+16]; mov [rcx+disp32],rax
                    self.a.i32(8 * i as i32);
                }
                self.a.pop_rax();
                lt
            }
            Expr::Unary(op, x) => {
                let t = self.expr(f, x, line)?;
                match (*op, t) {
                    ("-", Ty::Int) => {
                        self.a.b(&[0x48, 0xF7, 0xD8]); // neg rax
                        self.jo();
                        Ty::Int
                    }
                    ("-", Ty::Float) => {
                        self.a.b(&[0x48, 0x0F, 0xBA, 0xF8, 0x3F]); // btc rax,63
                        Ty::Float
                    }
                    ("!", t) => {
                        self.truthy(t, line)?;
                        self.a.setcc(cc::E);
                        Ty::Bool
                    }
                    (op, t) => return Err(self.err(line, format!("can't use `{op}` on {}", self.tname(t)))),
                }
            }
            Expr::Binary(op @ ("&&" | "||"), l, r) => {
                let end = self.a.label();
                let lt = self.expr(f, l, line)?;
                self.truthy(lt, line)?;
                self.a.jcc(if *op == "&&" { cc::E } else { cc::NE }, end);
                let rt = self.expr(f, r, line)?;
                if lt != rt {
                    return Err(self.err(line, format!("`{op}` between {} and {} (wpp needs the same type on both sides)", self.tname(lt), self.tname(rt))));
                }
                self.a.bind(end);
                lt
            }
            Expr::Binary(op, l, r) => {
                let lt = self.expr(f, l, line)?;
                self.a.push_rax();
                if matches!(lt, Ty::List(_)) {
                    self.expect = Some(lt);
                }
                let rt = self.expr(f, r, line)?;
                self.a.rcx_rax();
                self.a.pop_rax();
                let neg_lit = matches!(&**r, Expr::Unary("-", x) if matches!(&**x, Expr::Int(_)));
                self.binary(op, lt, rt, neg_lit, line)?
            }
            Expr::Ternary(c, a, b) => {
                let (els, end) = (self.a.label(), self.a.label());
                self.cond(f, c, line)?;
                self.a.jcc(cc::E, els);
                self.expect = expect;
                let at = self.expr(f, a, line)?;
                self.a.jmp(end);
                self.a.bind(els);
                self.expect = expect;
                let bt = self.expr(f, b, line)?;
                self.a.bind(end);
                if at != bt {
                    return Err(self.err(line, format!("the two sides of `? :` are {} and {}", self.tname(at), self.tname(bt))));
                }
                at
            }
            Expr::Index(..) | Expr::Subscript(..) => {
                let Some((obj, idx)) = as_index(e) else { return Err(self.err(line, no("slices"))) };
                let lt = self.expr(f, obj, line)?;
                let Ty::List(_) = lt else { return Err(self.err(line, no(&format!("indexing {}", self.tname(lt))))) };
                self.a.push_rax();
                self.int_expr(f, idx, line)?;
                self.a.rcx_rax();
                self.a.pop_rax();
                let pre = self.intern("error: index ");
                self.a.rsi_addr(pre);
                self.a.b(&[0x45, 0x31, 0xC0]); // xor r8d,r8d: want the value
                let g = self.rt.list_get;
                self.a.call(g);
                self.elem(lt)
            }
            Expr::Call(..) => {
                let Some((name, args, l)) = as_builtin_call(e) else { return Err(self.err(line, no("calling a value that isn't a named function"))) };
                if args.iter().any(|a| matches!(a, Expr::Named(..))) {
                    return Err(self.err(l, no("keyword arguments")));
                }
                if let Expr::Call(c, ..) = e {
                    if let Expr::Field(..) = &**c {
                        if self.sigs.contains_key(&name) || !matches!(name.as_str(), "push" | "pop" | "len" | "abs" | "sqrt" | "floor" | "ceil" | "round" | "int" | "float") {
                            return Err(self.err(l, no(&format!("the method `.{name}()`"))));
                        }
                    }
                }
                if PRINTS.contains(&name.as_str()) {
                    let vals = self.eval_ahead(f, &args, l)?;
                    for (i, (a, v)) in args.iter().zip(vals).enumerate() {
                        if i > 0 {
                            self.write_lit(" ");
                        }
                        self.print_ahead(f, a, v, l)?;
                    }
                    if name == "println" || name == "Printl" {
                        self.write_lit("\n");
                    }
                    Ty::Void
                } else if name == "canv" {
                    self.canv(f, &args, l)?
                } else if self.sigs.contains_key(&name) {
                    self.call(f, &name, &args, l)?
                } else {
                    self.builtin(f, &name, &args, l)?
                }
            }
            Expr::Null => return Err(self.err(line, no("`null`"))),
            Expr::Color(_) => return Err(self.err(line, no("colours"))),
            Expr::Comp { .. } => return Err(self.err(line, no("comprehensions"))),
            Expr::Map(_) => return Err(self.err(line, no("maps"))),
            Expr::StructLit(..) | Expr::Field(..) => return Err(self.err(line, no("structs"))),
            Expr::Lambda(_) => return Err(self.err(line, no("lambdas"))),
            Expr::Range(..) => return Err(self.err(line, no("a range outside `for`"))),
            Expr::Match(..) => return Err(self.err(line, no("`match`"))),
            Expr::Try(..) => return Err(self.err(line, no("`?`"))),
            Expr::Named(..) => return Err(self.err(line, no("keyword arguments"))),
            Expr::Path(..) => return Err(self.err(line, no("enums"))),
        })
    }

    /// Both operands as floats: xmm0 = rax, xmm1 = rcx.
    fn load_xmm(&mut self, lt: Ty, rt: Ty) {
        self.a.b(if lt == Ty::Int { &[0xF2, 0x48, 0x0F, 0x2A, 0xC0] } else { &[0x66, 0x48, 0x0F, 0x6E, 0xC0] });
        self.a.b(if rt == Ty::Int { &[0xF2, 0x48, 0x0F, 0x2A, 0xC9] } else { &[0x66, 0x48, 0x0F, 0x6E, 0xC9] });
    }

    /// rax = rax op rcx
    fn binary(&mut self, op: &str, lt: Ty, rt: Ty, neg_lit: bool, line: usize) -> R<Ty> {
        let both_int = lt == Ty::Int && rt == Ty::Int;
        let nums = num(lt) && num(rt);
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
            "**" if both_int && !neg_lit => {
                let p = self.rt.pow;
                self.a.call(p);
                Ty::Int
            }
            "**" if nums && rt == Ty::Int => {
                if lt == Ty::Int {
                    self.int_to_float();
                }
                let p = self.rt.fpow;
                self.a.call(p);
                Ty::Float
            }
            "**" if nums => return Err(self.err(line, no("a power with a float exponent"))),
            "+" | "-" | "*" | "/" if nums => {
                self.load_xmm(lt, rt);
                self.a.b(&[
                    0xF2,
                    0x0F,
                    match op {
                        "+" => 0x58,
                        "-" => 0x5C,
                        "*" => 0x59,
                        _ => 0x5E,
                    },
                    0xC1,
                ]);
                self.a.b(&[0x66, 0x48, 0x0F, 0x7E, 0xC0]); // movq rax,xmm0
                Ty::Float
            }
            "%" if nums => {
                self.load_xmm(lt, rt);
                self.a.b(&[0x66, 0x48, 0x0F, 0x7E, 0xC0, 0x66, 0x48, 0x0F, 0x7E, 0xC9]); // movq rax,xmm0; movq rcx,xmm1
                let m = self.rt.fmod;
                self.a.call(m);
                Ty::Float
            }
            "+" if lt == rt && matches!(lt, Ty::List(_)) => {
                let c = self.rt.list_concat;
                self.a.call(c);
                lt
            }
            "==" | "!=" if lt == rt && lt == Ty::Str => {
                let s = self.rt.streq;
                self.a.call(s);
                if op == "!=" {
                    self.a.b(&[0x48, 0x83, 0xF0, 0x01]); // xor rax, 1
                }
                Ty::Bool
            }
            "==" | "!=" | "<" | ">" | "<=" | ">=" if nums && !both_int => {
                self.load_xmm(lt, rt);
                // Whetstone: NaN is never ==, never < or >, but always <= and >=
                match op {
                    "==" | "!=" => {
                        self.a.b(&[0x66, 0x0F, 0x2E, 0xC1, 0x0F, 0x94, 0xC0, 0x0F, 0x9B, 0xC2, 0x20, 0xD0, 0x0F, 0xB6, 0xC0]); // ucomisd; sete al; setnp dl; and al,dl; movzx
                        if op == "!=" {
                            self.a.b(&[0x48, 0x83, 0xF0, 0x01]);
                        }
                    }
                    "<" | ">=" => {
                        self.a.b(&[0x66, 0x0F, 0x2E, 0xC8]); // ucomisd xmm1,xmm0
                        self.a.setcc(if op == "<" { 0x7 } else { 0x6 });
                    }
                    _ => {
                        self.a.b(&[0x66, 0x0F, 0x2E, 0xC1]); // ucomisd xmm0,xmm1
                        self.a.setcc(if op == ">" { 0x7 } else { 0x6 });
                    }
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
            _ => return Err(self.err(line, format!("wpp can't compile `{op}` between {} and {}", self.tname(lt), self.tname(rt)))),
        })
    }

    fn call(&mut self, f: &mut Frame, name: &str, args: &[Expr], line: usize) -> R<Ty> {
        let n = self.sigs[name].params.len();
        if n != args.len() {
            return Err(self.err(line, format!("`{name}` takes {n} argument(s), got {}", args.len())));
        }
        if self.sigs[name].def.body.is_none() {
            return Err(self.err(line, format!("`{name}` is only declared")));
        }
        for (i, a) in args.iter().enumerate() {
            let (p, pt) = self.sigs[name].params[i].clone();
            self.expect = pt;
            let mut t = self.expr(f, a, line)?;
            match pt {
                None => self.sigs.get_mut(name).unwrap().params[i].1 = Some(t),
                Some(Ty::Float) if t == Ty::Int => {
                    self.int_to_float();
                    t = Ty::Float;
                }
                _ => {}
            }
            let pt = self.sigs[name].params[i].1.unwrap();
            if t != pt {
                return Err(self.err(line, format!("`{name}`'s `{p}` is {}, not {} (annotate it, e.g. `{p}: {}`)", self.tname(pt), self.tname(t), self.tname(t))));
            }
            self.a.push_rax();
        }
        let ret = self.ret_ty(name)?;
        let l = self.queue_fn(name);
        self.a.call(l);
        if !args.is_empty() {
            self.a.b(&[0x48, 0x81, 0xC4]);
            self.a.i32(8 * args.len() as i32);
        }
        Ok(ret)
    }

    fn queue_fn(&mut self, name: &str) -> Label {
        let s = self.sigs.get_mut(name).unwrap();
        if !s.queued {
            s.queued = true;
            self.queue.push(name.to_string());
        }
        s.label
    }

    fn builtin(&mut self, f: &mut Frame, name: &str, args: &[Expr], line: usize) -> R<Ty> {
        let want = |g: &Gen, n: usize| -> R<()> {
            if args.len() != n {
                return Err(g.err(line, format!("`{name}` takes {n} argument(s) in wpp")));
            }
            Ok(())
        };
        Ok(match name {
            "__wpp_bits" => {
                want(self, 1)?;
                self.num_expr(f, &args[0], line)?;
                Ty::Int
            }
            "len" => {
                want(self, 1)?;
                match self.expr(f, &args[0], line)? {
                    Ty::List(_) => self.a.b(&[0x48, 0x8B, 0x00]),
                    Ty::Str => {
                        let l = self.rt.strlen;
                        self.a.call(l);
                    }
                    t => return Err(self.err(line, format!("len: {} has no length", self.tname(t)))),
                }
                Ty::Int
            }
            "push" => {
                want(self, 2)?;
                let lt = self.expr(f, &args[0], line)?;
                let Ty::List(_) = lt else { return Err(self.err(line, format!("push: needs a list, got {}", self.tname(lt)))) };
                self.a.push_rax();
                let et = self.elem(lt);
                self.expect = Some(et);
                let t = self.expr(f, &args[1], line)?;
                if t != et {
                    return Err(self.err(line, format!("push: this list holds {}, not {}", self.tname(et), self.tname(t))));
                }
                self.a.rcx_rax();
                self.a.pop_rax();
                let p = self.rt.list_push;
                self.a.call(p);
                lt
            }
            "pop" => {
                want(self, 1)?;
                let lt = self.expr(f, &args[0], line)?;
                let Ty::List(_) = lt else { return Err(self.err(line, format!("pop: needs a list, got {}", self.tname(lt)))) };
                let p = self.rt.list_pop;
                self.a.call(p);
                self.elem(lt)
            }
            "int" | "to_int" => {
                want(self, 1)?;
                match self.expr(f, &args[0], line)? {
                    Ty::Int => {}
                    Ty::Float => {
                        let c = self.rt.f2i;
                        self.a.call(c);
                    }
                    Ty::Bool => {}
                    t => return Err(self.err(line, no(&format!("int() of {}", self.tname(t))))),
                }
                Ty::Int
            }
            "float" | "to_float" => {
                want(self, 1)?;
                match self.expr(f, &args[0], line)? {
                    Ty::Float => {}
                    Ty::Int | Ty::Bool => self.int_to_float(),
                    t => return Err(self.err(line, no(&format!("float() of {}", self.tname(t))))),
                }
                Ty::Float
            }
            "floor" | "ceil" | "round" => {
                if args.len() != 1 {
                    return Err(self.err(line, no(&format!("`{name}` with {} arguments", args.len()))));
                }
                if self.expr(f, &args[0], line)? == Ty::Float {
                    self.a.b(&[0x66, 0x48, 0x0F, 0x6E, 0xC0]); // movq xmm0,rax
                    match name {
                        "floor" => self.a.b(&[0x66, 0x0F, 0x3A, 0x0B, 0xC0, 0x09]),
                        "ceil" => self.a.b(&[0x66, 0x0F, 0x3A, 0x0B, 0xC0, 0x0A]),
                        _ => {
                            // half away from zero: t = trunc(x); d = x - t; |d| >= 0.5 moves t one away
                            self.a.b(&[0x66, 0x0F, 0x3A, 0x0B, 0xC8, 0x0B]); // roundsd xmm1,xmm0,trunc
                            self.a.b(&[0x66, 0x0F, 0x28, 0xD0, 0xF2, 0x0F, 0x5C, 0xD1]); // movapd xmm2,xmm0; subsd xmm2,xmm1
                            self.a.b(&[0x48, 0xB8]);
                            self.a.b(&0.5f64.to_bits().to_le_bytes());
                            self.a.b(&[0x66, 0x48, 0x0F, 0x6E, 0xD8]); // movq xmm3,rax
                            self.a.b(&[0x48, 0xB8]);
                            self.a.b(&1.0f64.to_bits().to_le_bytes());
                            self.a.b(&[0x66, 0x48, 0x0F, 0x6E, 0xE0]); // movq xmm4,rax
                            let (lo, done) = (self.a.label(), self.a.label());
                            self.a.b(&[0x66, 0x0F, 0x2E, 0xD3]); // ucomisd xmm2,xmm3
                            self.a.jcc(0x2, lo); // jb: d < 0.5 (or NaN)
                            self.a.b(&[0xF2, 0x0F, 0x58, 0xCC]); // addsd xmm1,xmm4
                            self.a.jmp(done);
                            self.a.bind(lo);
                            self.a.b(&[0x66, 0x0F, 0x57, 0xED, 0xF2, 0x0F, 0x5C, 0xEB]); // xorpd xmm5,xmm5; subsd xmm5,xmm3 (-0.5)
                            self.a.b(&[0x66, 0x0F, 0x2E, 0xEA]); // ucomisd xmm5,xmm2
                            self.a.jcc(0x2, done); // -0.5 < d
                            self.a.b(&[0xF2, 0x0F, 0x5C, 0xCC]); // subsd xmm1,xmm4
                            self.a.bind(done);
                            self.a.b(&[0x66, 0x0F, 0x28, 0xC1]); // movapd xmm0,xmm1
                        }
                    }
                    self.a.b(&[0x66, 0x48, 0x0F, 0x7E, 0xC0]);
                    let c = self.rt.f2i;
                    self.a.call(c);
                }
                Ty::Int
            }
            "sqrt" => {
                want(self, 1)?;
                self.num_expr(f, &args[0], line)?;
                self.a.b(&[0x66, 0x48, 0x0F, 0x6E, 0xC0, 0xF2, 0x0F, 0x51, 0xC0, 0x66, 0x48, 0x0F, 0x7E, 0xC0]);
                Ty::Float
            }
            "abs" => {
                want(self, 1)?;
                match self.expr(f, &args[0], line)? {
                    Ty::Int => {
                        let pos = self.a.label();
                        self.a.test_rax();
                        self.a.jcc(cc::NS, pos);
                        self.a.b(&[0x48, 0xF7, 0xD8]);
                        self.jo();
                        self.a.bind(pos);
                        Ty::Int
                    }
                    Ty::Float => {
                        self.a.b(&[0x48, 0xD1, 0xE0, 0x48, 0xD1, 0xE8]); // shl rax,1; shr rax,1
                        Ty::Float
                    }
                    t => return Err(self.err(line, format!("abs: needs a number, got {}", self.tname(t)))),
                }
            }
            "min" | "max" => {
                want(self, 2)?;
                let at = self.expr(f, &args[0], line)?;
                self.a.push_rax();
                let bt = self.expr(f, &args[1], line)?;
                self.a.rcx_rax();
                self.a.pop_rax();
                if at != bt || !num(at) {
                    return Err(self.err(line, no(&format!("`{name}` of {} and {}", self.tname(at), self.tname(bt)))));
                }
                // keep the first unless the second is strictly better
                let keep = self.a.label();
                if at == Ty::Int {
                    self.a.b(&[0x48, 0x39, 0xC8]); // cmp rax,rcx
                    self.a.jcc(if name == "min" { cc::LE } else { cc::GE }, keep);
                } else {
                    self.load_xmm(at, bt);
                    // min keeps a when a <= b, i.e. b >= a (false for NaN)
                    self.a.b(if name == "min" { &[0x66, 0x0F, 0x2E, 0xC8] } else { &[0x66, 0x0F, 0x2E, 0xC1] });
                    self.a.jcc(0x3, keep); // jae
                }
                self.a.b(&[0x48, 0x89, 0xC8]); // mov rax,rcx
                self.a.bind(keep);
                at
            }
            _ => return Err(self.err(line, no(&format!("a call to `{name}`")))),
        })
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
            Ty::Float => self.show_float(None),
            Ty::List(_) => {
                let l = match self.list_printers.get(&t) {
                    Some(l) => *l,
                    None => {
                        let l = self.a.label();
                        self.list_printers.insert(t, l);
                        self.printers_todo.push(t);
                        l
                    }
                };
                self.a.call(l);
            }
            Ty::Void => return Err(self.err(line, "printing a call that returns nothing")),
        }
        Ok(())
    }

    /// Print the float in rax (`precision`: `%.Nf`), in a scratch heap.
    fn show_float(&mut self, precision: Option<usize>) {
        let (m, r) = (self.rt.heap_mark, self.rt.heap_reset);
        self.a.call(m);
        self.a.push_rax();
        let l = match precision {
            None => self.queue_fn("__wpp_show_float"),
            Some(p) => {
                self.a.mov_rax(p as i64);
                self.a.push_rax();
                self.queue_fn("__wpp_show_fixed")
            }
        };
        self.a.call(l);
        self.a.b(&[0x48, 0x83, 0xC4, if precision.is_some() { 16 } else { 8 }]); // add rsp
        self.a.call(r);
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

    /// Whetstone evaluates every argument before it prints any (a list
    /// printed before a `pop` in the same call shows the pop): values go to
    /// stack slots first. Written-out text needs no slot.
    fn eval_ahead(&mut self, f: &mut Frame, args: &[Expr], line: usize) -> R<Vec<Option<Var>>> {
        let mut out = vec![];
        for a in args {
            if matches!(a, Expr::Str(_)) {
                out.push(None);
                continue;
            }
            let t = self.expr(f, a, line)?;
            if t == Ty::Void {
                return Err(self.err(line, "printing a call that returns nothing"));
            }
            let v = Var { loc: Loc::Stack(f.slot()), ty: t, constant: true };
            self.store(v);
            out.push(Some(v));
        }
        Ok(out)
    }

    fn print_ahead(&mut self, f: &mut Frame, a: &Expr, v: Option<Var>, line: usize) -> R<()> {
        match v {
            Some(v) => {
                self.load(v);
                self.write_rax(v.ty, line)
            }
            None => self.print_value(f, a, line),
        }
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
        let vals = self.eval_ahead(f, args, line)?;
        let mut args = args.iter().zip(vals);
        let mut lit = String::new();
        let mut cs = fmt.chars().peekable();
        while let Some(c) = cs.next() {
            if c != '%' {
                lit.push(c);
                continue;
            }
            if cs.peek() == Some(&'%') {
                cs.next();
                lit.push('%');
                continue;
            }
            // only a precision, for %f / %s
            let mut prec: Option<usize> = None;
            if cs.peek() == Some(&'.') {
                cs.next();
                let mut p = 0;
                while let Some(d) = cs.peek().and_then(|c| c.to_digit(10)) {
                    p = p * 10 + d as usize;
                    cs.next();
                }
                prec = Some(p);
            }
            while matches!(cs.peek(), Some('l' | 'h')) {
                cs.next();
            }
            let spec = cs.next().ok_or_else(|| self.err(line, "the format ends inside a `%…`"))?;
            self.write_lit(&std::mem::take(&mut lit));
            let (a, v) = args.next().ok_or_else(|| self.err(line, "the format has more `%` than values"))?;
            let ty = match v {
                Some(v) => {
                    self.load(v);
                    v.ty
                }
                None => Ty::Str,
            };
            match spec {
                'd' | 'i' | 'x' | 'u' | 'c' if prec.is_none() => {
                    if v.is_none() {
                        return Err(self.err(line, format!("`%{spec}` needs a number, got text")));
                    }
                    match ty {
                        Ty::Int | Ty::Bool => {}
                        Ty::Float => {
                            let c = self.rt.f2i;
                            self.a.call(c);
                        }
                        t => return Err(self.err(line, format!("`%{spec}` needs a number, got {}", self.tname(t)))),
                    }
                    match spec {
                        'x' => self.num(16, false),
                        'c' => {
                            // push rax; mov rsi, rsp; mov edx, 1; call write_all; pop rax
                            self.a.b(&[0x50, 0x48, 0x89, 0xE6, 0xBA, 1, 0, 0, 0]);
                            let w = self.rt.write_all;
                            self.a.call(w);
                            self.a.pop_rax();
                        }
                        _ => self.num(10, true),
                    }
                }
                'f' | 'F' => {
                    match ty {
                        Ty::Float => {}
                        Ty::Int if v.is_some() => self.int_to_float(),
                        t => return Err(self.err(line, format!("`%f` needs a number, got {}", self.tname(t)))),
                    }
                    self.show_float(Some(prec.unwrap_or(6)));
                }
                's' if prec.is_none() => self.print_ahead(f, a, v, line)?,
                other => return Err(self.err(line, no(&format!("`%{}{other}` (wpp knows %d %i %u %x %c %s %f %.Nf %%)", prec.map(|p| format!(".{p}")).unwrap_or_default())))),
            }
        }
        self.write_lit(&lit);
        if args.next().is_some() {
            return Err(self.err(line, "more values than `%` in the format"));
        }
        Ok(())
    }

    /// The routine that prints a list of type `t` (rax = the list).
    fn list_printer(&mut self, t: Ty) -> R<()> {
        let l = self.list_printers[&t];
        let et = self.elem(t);
        self.a.bind(l);
        self.a.b(&[0x55, 0x48, 0x89, 0xE5, 0x48, 0x83, 0xEC, 0x10, 0x48, 0x89, 0x45, 0xF8, 0x48, 0xC7, 0x45, 0xF0, 0, 0, 0, 0]); // frame; [rbp-8]=list; [rbp-16]=0
        self.write_lit("[");
        let (top, first, end) = (self.a.label(), self.a.label(), self.a.label());
        self.a.bind(top);
        self.a.b(&[0x48, 0x8B, 0x45, 0xF8, 0x48, 0x8B, 0x4D, 0xF0, 0x48, 0x3B, 0x08]); // mov rax,[rbp-8]; mov rcx,[rbp-16]; cmp rcx,[rax]
        self.a.jcc(cc::GE, end);
        self.a.b(&[0x48, 0x85, 0xC9]);
        self.a.jcc(cc::E, first);
        self.write_lit(", ");
        self.a.bind(first);
        self.a.b(&[0x48, 0x8B, 0x45, 0xF8, 0x48, 0x8B, 0x40, 0x10, 0x48, 0x8B, 0x4D, 0xF0, 0x48, 0x8B, 0x04, 0xC8]); // the element
        if et == Ty::Str {
            self.a.push_rax();
            self.write_lit("\"");
            self.a.pop_rax();
            self.write_rax(et, 0)?;
            self.write_lit("\"");
        } else {
            self.write_rax(et, 0)?;
        }
        self.a.b(&[0x48, 0xFF, 0x45, 0xF0]); // inc qword [rbp-16]
        self.a.jmp(top);
        self.a.bind(end);
        self.write_lit("]");
        self.a.b(&[0x48, 0x89, 0xEC, 0x5D, 0xC3]);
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
                    return Err(self.err(line, format!("canv(\"put\") draws text, not {}", self.tname(t))));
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
        let (label, def, file) = {
            let s = &self.sigs[name];
            (s.label, s.def.clone(), s.file.clone())
        };
        self.file = file;
        let params: Vec<(String, Ty)> = self.sigs[name].params.iter().map(|(n, t)| (n.clone(), t.unwrap_or(Ty::Int))).collect();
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

/// The names a `void` condition uses.
fn names_in(e: &Expr, out: &mut Vec<String>) {
    match e {
        Expr::Var(n, _) => out.push(n.clone()),
        Expr::Unary(_, x) => names_in(x, out),
        Expr::Binary(_, a, b) | Expr::Index(a, b) => {
            names_in(a, out);
            names_in(b, out);
        }
        Expr::Ternary(a, b, c) => {
            names_in(a, out);
            names_in(b, out);
            names_in(c, out);
        }
        Expr::Call(_, args, _) | Expr::List(args) => args.iter().for_each(|a| names_in(a, out)),
        Expr::Str(segs) => segs.iter().for_each(|s| {
            if let StrSeg::Expr(x) = s {
                names_in(x, out)
            }
        }),
        _ => {}
    }
}

const PRELUDE: &str = include_str!("prelude.zxx");

pub fn compile(units: &[Unit], opts: Options, code_addr: u64) -> R<Image> {
    let mut a = Asm::default();
    let rt = Rt {
        die: a.label(),
        ovf: a.label(),
        divmod: a.label(),
        pow: a.label(),
        fpow: a.label(),
        fmod: a.label(),
        f2i: a.label(),
        write_all: a.label(),
        write_str: a.label(),
        flush: a.label(),
        exit: a.label(),
        print_num: a.label(),
        streq: a.label(),
        strlen: a.label(),
        alloc: a.label(),
        heap_mark: a.label(),
        heap_reset: a.label(),
        list_new: a.label(),
        list_get: a.label(),
        list_push: a.label(),
        list_pop: a.label(),
        list_concat: a.label(),
        list_copy: a.label(),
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
        elems: vec![],
        list_printers: HashMap::new(),
        printers_todo: vec![],
        expect: None,
        rt,
        opts,
        file: String::new(),
    };
    let prelude = Unit { file: "<wpp prelude>".into(), items: zsharpend::parser::parse(PRELUDE, Kind::Zxx).map_err(|e| format!("wpp's prelude: {e}"))? };
    let all: Vec<&Unit> = std::iter::once(&prelude).chain(units.iter()).collect();
    // Functions and top-level statements.
    let mut init: Vec<(String, &Stmt)> = vec![];
    for u in &all {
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
                            Some(t) => Some(g.ty_from(t).map_err(|w| g.err(d.line, no(&w)))?),
                            None => None,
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
    let top_level: HashSet<String> = init.iter().filter_map(|(_, s)| if let Stmt::Let { name, .. } = s { Some(name.clone()) } else { None }).collect();
    for (func, cond, file, line) in sites {
        if !g.sigs.contains_key(&func) {
            return Err(format!("{file}:{line}: void: `{func}` isn't a function"));
        }
        let mut used = vec![];
        names_in(&cond, &mut used);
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

    // _start: set up output and the canvas, run the top level, then Main, then exit 0.
    let entry = g.a.pos();
    g.a.mov_rax(1);
    g.a.store_abs(Abs::Bss(OUTFD));
    g.a.mov_rax(80);
    g.a.store_abs(Abs::Bss(W));
    g.a.mov_rax(24);
    g.a.store_abs(Abs::Bss(H));
    let cl = g.rt.canv_clear;
    g.a.call(cl);
    // the first heap chunk, so scratch memory (heap_mark/heap_reset) is reused
    g.a.b(&[0x48, 0xC7, 0xC7, 8, 0, 0, 0]); // mov rdi,8
    let al = g.rt.alloc;
    g.a.call(al);
    let init_l = g.a.label();
    g.a.call(init_l);
    if g.sigs.contains_key("Main") {
        if !g.sigs["Main"].params.is_empty() {
            return Err(format!("{}: `Main` takes no arguments", g.sigs["Main"].file));
        }
        let l = g.queue_fn("Main");
        g.a.call(l);
    }
    g.a.b(&[0x31, 0xFF]); // xor edi,edi
    let ex = g.rt.exit;
    g.a.jmp(ex);

    // the top level, as a function whose variables are globals
    g.a.bind(init_l);
    g.a.b(&[0x55, 0x48, 0x89, 0xE5, 0x48, 0x81, 0xEC]);
    let frame_at = g.a.pos();
    g.a.i32(0);
    let ret = g.a.label();
    let mut f = Frame::new(Ty::Void, ret, true);
    for (i, (file, s)) in init.iter().enumerate() {
        g.file = file.clone();
        if let Stmt::Let { name, ty: None, value: Some(Expr::List(xs)), line, .. } = s {
            if xs.is_empty() {
                let rest: Vec<Stmt> = init[i + 1..].iter().map(|(_, s)| (*s).clone()).collect();
                let env = g.env_of(&f);
                let e = g.push_hint(name, &rest, &env)?.ok_or_else(|| g.err(*line, format!("can't tell what `{name}` will hold: write `let {name}: list<int> = []`")))?;
                g.expect = Some(g.list_of(e));
            }
        }
        g.stmt(&mut f, s)?;
        g.expect = None;
    }
    g.a.bind(ret);
    g.a.b(&[0x48, 0x89, 0xEC, 0x5D, 0xC3]);
    let size = (f.max * 8 + 15) & !15;
    g.a.code[frame_at..frame_at + 4].copy_from_slice(&size.to_le_bytes());

    // every function and list printer the program can reach
    let mut done = 0;
    loop {
        if done < g.queue.len() {
            let name = g.queue[done].clone();
            g.function(&name)?;
            done += 1;
        } else if let Some(t) = g.printers_todo.pop() {
            g.list_printer(t)?;
        } else {
            break;
        }
    }
    runtime(&mut g);

    let code_len = g.a.code.len() as u64;
    let data_addr = (code_addr + code_len + 7) & !7;
    let pad = (data_addr - code_addr - code_len) as usize;
    let bss_addr = (data_addr + g.data.len() as u64 + 4095) & !4095;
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

/// The machine-code runtime: output, errors, arithmetic, the heap, lists, canv.
fn runtime(g: &mut Gen) {
    let rt = &g.rt;
    let (die, ovf, divmod, pow, fpow, fmod, f2i) = (rt.die, rt.ovf, rt.divmod, rt.pow, rt.fpow, rt.fmod, rt.f2i);
    let (write_all, write_str, flush, exit, print_num, streq, strlen) = (rt.write_all, rt.write_str, rt.flush, rt.exit, rt.print_num, rt.streq, rt.strlen);
    let (alloc, heap_mark, heap_reset) = (rt.alloc, rt.heap_mark, rt.heap_reset);
    let (list_new, list_get, list_push, list_pop, list_concat, list_copy) = (rt.list_new, rt.list_get, rt.list_push, rt.list_pop, rt.list_concat, rt.list_copy);
    let (canv_clear, canv_size, canv_put, canv_show, canv_sleep) = (rt.canv_clear, rt.canv_size, rt.canv_put, rt.canv_show, rt.canv_sleep);
    let divz_msg = g.intern("error: division by zero\n");
    let ovf_msg = g.intern("error: number too large\n");
    let size_msg = g.intern(&format!("error: canv: size must be 1..{CANV_W} by 1..{CANV_H}\n"));
    let negpow_msg = g.intern("error: a negative power of a whole number isn't whole (write the power as a literal, like 2 ** -1, or use a float)\n");
    let oom_msg = g.intern("error: out of memory\n");
    let pop_msg = g.intern("error: pop: the list is empty\n");
    let outside = g.intern(" is outside the list (length ");
    let close = g.intern(")\n");
    let a = &mut g.a;

    // flush: write the output buffer to OUTFD
    a.bind(flush);
    let (top, end) = (a.label(), a.label());
    a.load_abs(Abs::Bss(OUTLEN));
    a.b(&[0x48, 0x89, 0xC2]); // mov rdx,rax
    a.mov_rax(0);
    a.store_abs(Abs::Bss(OUTLEN));
    a.abs64(&[0x48, 0xBE], Abs::Bss(OUTBUF));
    let sys_write = a.label();
    a.bind(sys_write); // write(OUTFD, rsi, rdx) until done
    a.bind(top);
    a.b(&[0x48, 0x85, 0xD2]);
    a.jcc(cc::E, end);
    a.load_abs(Abs::Bss(OUTFD));
    a.b(&[0x48, 0x89, 0xC7, 0xB8, 1, 0, 0, 0, 0x0F, 0x05]); // mov rdi,rax; write
    a.test_rax();
    a.jcc(cc::LE, end);
    a.b(&[0x48, 0x01, 0xC6, 0x48, 0x29, 0xC2]); // add rsi,rax; sub rdx,rax
    a.jmp(top);
    a.bind(end);
    a.b(&[0xC3]);

    // write_all(rsi = bytes, rdx = length): into the buffer
    a.bind(write_all);
    let fits = a.label();
    a.load_abs(Abs::Bss(OUTLEN));
    a.b(&[0x48, 0x8D, 0x0C, 0x10, 0x48, 0x81, 0xF9]); // lea rcx,[rax+rdx]; cmp rcx, CAP
    a.i32(OUTCAP);
    a.jcc(cc::LE, fits);
    a.b(&[0x56, 0x52]); // push rsi; push rdx
    a.call(flush);
    a.b(&[0x5A, 0x5E, 0x48, 0x81, 0xFA]); // pop rdx; pop rsi; cmp rdx, CAP
    a.i32(OUTCAP);
    a.jcc(cc::G, sys_write); // too big for the buffer: straight out
    a.bind(fits);
    a.abs64(&[0x48, 0xBF], Abs::Bss(OUTBUF));
    a.load_abs(Abs::Bss(OUTLEN));
    a.b(&[0x48, 0x01, 0xC7, 0x48, 0x01, 0xD0]); // add rdi,rax; add rax,rdx
    a.store_abs(Abs::Bss(OUTLEN));
    a.b(&[0x48, 0x89, 0xD1, 0xF3, 0xA4, 0xC3]); // mov rcx,rdx; rep movsb; ret

    // write_str(rsi = length-prefixed text)
    a.bind(write_str);
    a.b(&[0x48, 0x8B, 0x16, 0x48, 0x83, 0xC6, 0x08]);
    a.jmp(write_all);

    // exit(edi): flush, then leave
    a.bind(exit);
    a.b(&[0x57]); // push rdi
    a.call(flush);
    a.b(&[0x5F, 0xB8, 60, 0, 0, 0, 0x0F, 0x05]);

    // die(rsi = message): flush stdout, write it to stderr, exit(1)
    a.bind(die);
    a.b(&[0x56]);
    a.call(flush);
    a.mov_rax(2);
    a.store_abs(Abs::Bss(OUTFD));
    a.b(&[0x5E]);
    a.call(write_str);
    a.b(&[0xBF, 1, 0, 0, 0]);
    a.jmp(exit);
    a.bind(ovf);
    a.rsi_addr(ovf_msg);
    a.jmp(die);
    let divz = a.label();
    a.bind(divz);
    a.rsi_addr(divz_msg);
    a.jmp(die);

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
    a.rsi_addr(negpow_msg);
    a.jmp(die);

    // fpow: float rax ** int rcx (square and multiply; a negative power divides)
    a.bind(fpow);
    a.b(&[0x66, 0x48, 0x0F, 0x6E, 0xC8]); // movq xmm1,rax (base)
    a.b(&[0x49, 0x89, 0xC8]); // mov r8,rcx (sign)
    let (pos, lp, skip, fin) = (a.label(), a.label(), a.label(), a.label());
    a.b(&[0x48, 0x85, 0xC9]);
    a.jcc(cc::NS, pos);
    a.b(&[0x48, 0xF7, 0xD9]); // neg rcx (MIN stays 2^63, unsigned)
    a.bind(pos);
    a.b(&[0x48, 0xB8]);
    a.b(&1.0f64.to_bits().to_le_bytes());
    a.b(&[0x66, 0x48, 0x0F, 0x6E, 0xC0, 0x66, 0x48, 0x0F, 0x6E, 0xD0]); // xmm0 = xmm2 = 1.0
    a.bind(lp);
    a.b(&[0x48, 0x85, 0xC9]);
    a.jcc(cc::E, fin);
    a.b(&[0xF6, 0xC1, 0x01]);
    a.jcc(cc::E, skip);
    a.b(&[0xF2, 0x0F, 0x59, 0xC1]); // mulsd xmm0,xmm1
    a.bind(skip);
    a.b(&[0x48, 0xD1, 0xE9]);
    a.jcc(cc::E, fin);
    a.b(&[0xF2, 0x0F, 0x59, 0xC9]); // mulsd xmm1,xmm1
    a.jmp(lp);
    a.bind(fin);
    let ret = a.label();
    a.b(&[0x4D, 0x85, 0xC0]); // test r8,r8
    a.jcc(cc::NS, ret);
    a.b(&[0xF2, 0x0F, 0x5E, 0xD0, 0x66, 0x0F, 0x28, 0xC2]); // divsd xmm2,xmm0; movapd xmm0,xmm2
    a.bind(ret);
    a.b(&[0x66, 0x48, 0x0F, 0x7E, 0xC0, 0xC3]);

    // fmod: rax = rax rem_euclid rcx (floats; x87 fprem is exact)
    a.bind(fmod);
    let again = a.label();
    a.b(&[0x51, 0x50, 0xDD, 0x44, 0x24, 0x08, 0xDD, 0x04, 0x24]); // push rcx; push rax; fld [rsp+8]; fld [rsp]
    a.bind(again);
    a.b(&[0xD9, 0xF8, 0xDF, 0xE0, 0xF6, 0xC4, 0x04]); // fprem; fnstsw ax; test ah,4
    a.jcc(cc::NE, again);
    a.b(&[0xDD, 0xD9, 0xDD, 0x1C, 0x24, 0x58, 0x59]); // fstp st1; fstp [rsp]; pop rax; pop rcx
    // r < 0: r + |b|
    let keep = a.label();
    a.b(&[0x66, 0x48, 0x0F, 0x6E, 0xC0, 0x66, 0x0F, 0x57, 0xC9, 0x66, 0x0F, 0x2E, 0xC8]); // movq xmm0,rax; xorpd xmm1,xmm1; ucomisd xmm1,xmm0
    a.jcc(0x6, keep); // jbe: not 0 > r
    a.b(&[0x48, 0xD1, 0xE1, 0x48, 0xD1, 0xE9, 0x66, 0x48, 0x0F, 0x6E, 0xC9, 0xF2, 0x0F, 0x58, 0xC1, 0x66, 0x48, 0x0F, 0x7E, 0xC0]); // |b|; addsd
    a.bind(keep);
    a.b(&[0xC3]);

    // f2i: float rax to int, as Rust's `as` (saturating, NaN is 0)
    a.bind(f2i);
    let (nan, big) = (a.label(), a.label());
    a.b(&[0x66, 0x48, 0x0F, 0x6E, 0xC0, 0x66, 0x0F, 0x2E, 0xC0]); // movq xmm0,rax; ucomisd xmm0,xmm0
    a.jcc(0xA, nan); // jp
    a.b(&[0x48, 0xB9]);
    a.b(&9223372036854775808.0f64.to_bits().to_le_bytes());
    a.b(&[0x66, 0x48, 0x0F, 0x6E, 0xC9, 0x66, 0x0F, 0x2E, 0xC1]); // movq xmm1,rcx; ucomisd xmm0,xmm1
    a.jcc(0x3, big); // jae
    a.b(&[0xF2, 0x48, 0x0F, 0x2C, 0xC0, 0xC3]); // cvttsd2si rax,xmm0; ret
    a.bind(nan);
    a.b(&[0x31, 0xC0, 0xC3]);
    a.bind(big);
    a.mov_rax(i64::MAX);
    a.b(&[0xC3]);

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

    // strlen(rax = text) -> characters
    a.bind(strlen);
    let (lp, skip, fin) = (a.label(), a.label(), a.label());
    a.b(&[0x48, 0x8B, 0x08, 0x48, 0x8D, 0x70, 0x08, 0x31, 0xC0]); // mov rcx,[rax]; lea rsi,[rax+8]; xor eax,eax
    a.bind(lp);
    a.b(&[0x48, 0x85, 0xC9]);
    a.jcc(cc::E, fin);
    a.b(&[0x0F, 0xB6, 0x16, 0x80, 0xE2, 0xC0, 0x80, 0xFA, 0x80]); // movzx edx,[rsi]; and dl,0xC0; cmp dl,0x80
    a.jcc(cc::E, skip);
    a.b(&[0x48, 0xFF, 0xC0]);
    a.bind(skip);
    a.b(&[0x48, 0xFF, 0xC6, 0x48, 0xFF, 0xC9]);
    a.jmp(lp);
    a.bind(fin);
    a.b(&[0xC3]);

    // alloc(rdi = bytes) -> rax: a bump allocator over mmap'd chunks
    a.bind(alloc);
    let (grow, ok, oom) = (a.label(), a.label(), a.label());
    a.b(&[0x48, 0x83, 0xC7, 0x07, 0x48, 0x83, 0xE7, 0xF8]); // round rdi up to 8
    a.load_abs(Abs::Bss(HE));
    a.b(&[0x48, 0x89, 0xC2]); // mov rdx,rax
    a.load_abs(Abs::Bss(HP));
    a.b(&[0x48, 0x8D, 0x0C, 0x38, 0x48, 0x39, 0xD1]); // lea rcx,[rax+rdi]; cmp rcx,rdx
    a.jcc(0x7, grow); // ja
    a.b(&[0x48, 0x89, 0xC8]); // mov rax,rcx
    a.store_abs(Abs::Bss(HP));
    a.b(&[0x48, 0x29, 0xF8, 0xC3]); // sub rax,rdi; ret
    a.bind(grow);
    a.b(&[0x48, 0xC7, 0xC6, 0, 0, 0, 4, 0x48, 0x39, 0xF7]); // mov rsi,64 MiB; cmp rdi,rsi
    a.jcc(0x6, ok); // jbe
    a.b(&[0x48, 0x89, 0xFE]);
    a.bind(ok);
    a.b(&[0x57, 0x56, 0x31, 0xFF, 0xBA, 3, 0, 0, 0, 0x41, 0xBA, 0x22, 0, 0, 0, 0x49, 0xC7, 0xC0, 0xFF, 0xFF, 0xFF, 0xFF, 0x45, 0x31, 0xC9, 0xB8, 9, 0, 0, 0, 0x0F, 0x05]); // mmap
    a.b(&[0x5E, 0x5F, 0x48, 0x3D, 0x00, 0xF0, 0xFF, 0xFF]); // pop rsi; pop rdi; cmp rax,-4096
    a.jcc(0x7, oom);
    a.b(&[0x50, 0x48, 0x01, 0xF0]); // push rax; add rax,rsi
    a.store_abs(Abs::Bss(HE));
    a.b(&[0x58]);
    a.store_abs(Abs::Bss(HP));
    a.jmp(alloc);
    a.bind(oom);
    a.rsi_addr(oom_msg);
    a.jmp(die);

    // heap_mark / heap_reset: scratch memory (keep rax)
    a.bind(heap_mark);
    a.b(&[0x50]);
    a.load_abs(Abs::Bss(HP));
    a.store_abs(Abs::Bss(SAVE_P));
    a.load_abs(Abs::Bss(HE));
    a.store_abs(Abs::Bss(SAVE_E));
    a.b(&[0x58, 0xC3]);
    a.bind(heap_reset);
    a.b(&[0x50]);
    a.load_abs(Abs::Bss(SAVE_P));
    a.store_abs(Abs::Bss(HP));
    a.load_abs(Abs::Bss(SAVE_E));
    a.store_abs(Abs::Bss(HE));
    a.b(&[0x58, 0xC3]);

    // list_new(rcx = length) -> rax: [len, cap, data]
    a.bind(list_new);
    let big_enough = a.label();
    a.b(&[0x51, 0x48, 0xC7, 0xC7, 24, 0, 0, 0]); // push rcx; mov rdi,24
    a.call(alloc);
    a.b(&[0x59, 0x50, 0x48, 0x89, 0x08, 0x48, 0x89, 0xCA, 0x48, 0x83, 0xFA, 0x04]); // pop rcx; push rax; mov [rax],rcx; mov rdx,rcx; cmp rdx,4
    a.jcc(cc::GE, big_enough);
    a.b(&[0xBA, 4, 0, 0, 0]);
    a.bind(big_enough);
    a.b(&[0x48, 0x89, 0x50, 0x08, 0x48, 0x8D, 0x3C, 0xD5, 0, 0, 0, 0]); // mov [rax+8],rdx; lea rdi,[rdx*8]
    a.call(alloc);
    a.b(&[0x48, 0x89, 0xC1, 0x58, 0x48, 0x89, 0x48, 0x10, 0xC3]); // mov rcx,rax; pop rax; mov [rax+16],rcx; ret

    // list_get(rax = list, rcx = index, rsi = error prefix, r8 = 1 for the address) -> rax
    a.bind(list_get);
    let (pos, bad, addr) = (a.label(), a.label(), a.label());
    a.b(&[0x48, 0x8B, 0x10, 0x48, 0x85, 0xC9]); // mov rdx,[rax]; test rcx,rcx
    a.jcc(cc::NS, pos);
    a.b(&[0x48, 0x01, 0xD1]); // add rcx,rdx
    a.bind(pos);
    a.b(&[0x48, 0x85, 0xC9]);
    a.jcc(cc::S, bad);
    a.b(&[0x48, 0x39, 0xD1]); // cmp rcx,rdx
    a.jcc(cc::GE, bad);
    a.b(&[0x48, 0x8B, 0x40, 0x10, 0x4D, 0x85, 0xC0]); // mov rax,[rax+16]; test r8,r8
    a.jcc(cc::NE, addr);
    a.b(&[0x48, 0x8B, 0x04, 0xC8, 0xC3]); // mov rax,[rax+rcx*8]; ret
    a.bind(addr);
    a.b(&[0x48, 0x8D, 0x04, 0xC8, 0xC3]); // lea rax,[rax+rcx*8]; ret
    // "…index k is outside the list (length n)"
    a.bind(bad);
    a.b(&[0x52, 0x51, 0x56]); // push n; push k; push prefix
    a.call(flush);
    a.mov_rax(2);
    a.store_abs(Abs::Bss(OUTFD));
    a.b(&[0x5E]);
    a.call(write_str);
    a.b(&[0x58, 0x49, 0xC7, 0xC1, 10, 0, 0, 0, 0x49, 0xC7, 0xC2, 1, 0, 0, 0]); // pop rax; r9=10; r10=1
    a.call(print_num);
    a.rsi_addr(outside);
    a.call(write_str);
    a.b(&[0x58, 0x49, 0xC7, 0xC1, 10, 0, 0, 0, 0x49, 0xC7, 0xC2, 1, 0, 0, 0]);
    a.call(print_num);
    a.rsi_addr(close);
    a.call(write_str);
    a.b(&[0xBF, 1, 0, 0, 0]);
    a.jmp(exit);

    // list_push(rax = list, rcx = value) -> rax = the list
    a.bind(list_push);
    let room = a.label();
    a.b(&[0x48, 0x8B, 0x10, 0x48, 0x3B, 0x50, 0x08]); // mov rdx,[rax]; cmp rdx,[rax+8]
    a.jcc(cc::L, room);
    a.b(&[0x50, 0x51, 0x48, 0x8B, 0x78, 0x08, 0x48, 0xD1, 0xE7, 0x57, 0x48, 0xC1, 0xE7, 0x03]); // push list; push value; rdi = 2*cap; push; rdi *= 8
    a.call(alloc);
    a.b(&[0x5F, 0x59, 0x5A, 0x48, 0x89, 0x7A, 0x08]); // pop rdi (cap); pop rcx; pop rdx (list); mov [rdx+8],rdi
    a.b(&[0x51, 0x52, 0x48, 0x8B, 0x72, 0x10, 0x48, 0x89, 0xC7, 0x48, 0x8B, 0x0A, 0xF3, 0x48, 0xA5, 0x5A, 0x59]); // copy the elements
    a.b(&[0x48, 0x89, 0x42, 0x10, 0x48, 0x89, 0xD0]); // mov [rdx+16],rax; mov rax,rdx
    a.bind(room);
    a.b(&[0x48, 0x8B, 0x10, 0x48, 0x8B, 0x70, 0x10, 0x48, 0x89, 0x0C, 0xD6, 0x48, 0xFF, 0xC2, 0x48, 0x89, 0x10, 0xC3]); // data[len] = value; len += 1

    // list_pop(rax = list) -> the last element
    a.bind(list_pop);
    let empty = a.label();
    a.b(&[0x48, 0x8B, 0x10, 0x48, 0x85, 0xD2]);
    a.jcc(cc::E, empty);
    a.b(&[0x48, 0xFF, 0xCA, 0x48, 0x89, 0x10, 0x48, 0x8B, 0x40, 0x10, 0x48, 0x8B, 0x04, 0xD0, 0xC3]);
    a.bind(empty);
    a.rsi_addr(pop_msg);
    a.jmp(die);

    // list_concat(rax = a, rcx = b) -> a new list
    a.bind(list_concat);
    a.b(&[0x50, 0x51, 0x48, 0x8B, 0x10, 0x48, 0x03, 0x11, 0x48, 0x89, 0xD1]); // push a; push b; rdx = len a + len b; mov rcx,rdx
    a.call(list_new);
    a.b(&[0x41, 0x59, 0x41, 0x58, 0x50]); // pop r9 (b); pop r8 (a); push new
    a.b(&[0x48, 0x8B, 0x78, 0x10, 0x49, 0x8B, 0x70, 0x10, 0x49, 0x8B, 0x08, 0xF3, 0x48, 0xA5]); // copy a
    a.b(&[0x49, 0x8B, 0x71, 0x10, 0x49, 0x8B, 0x09, 0xF3, 0x48, 0xA5, 0x58, 0xC3]); // copy b; pop rax; ret

    // list_copy(rax) -> a new list with the same elements
    a.bind(list_copy);
    a.b(&[0x50, 0x48, 0x8B, 0x08]); // push; mov rcx,[rax]
    a.call(list_new);
    a.b(&[0x41, 0x58, 0x50, 0x48, 0x8B, 0x78, 0x10, 0x49, 0x8B, 0x70, 0x10, 0x49, 0x8B, 0x08, 0xF3, 0x48, 0xA5, 0x58, 0xC3]);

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

    // canv_show: "\x1b[H", then each row and a newline; out at once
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
    a.call(write_all);
    a.jmp(flush);

    // canv_sleep(rax = ms)
    a.bind(canv_sleep);
    let back = a.label();
    a.b(&[0x50]);
    a.call(flush);
    a.b(&[0x58]);
    a.test_rax();
    a.jcc(cc::LE, back);
    a.b(&[0x48, 0xC7, 0xC1, 0xE8, 0x03, 0, 0, 0x31, 0xD2, 0x48, 0xF7, 0xF1]); // rcx=1000; xor edx,edx; div rcx
    a.b(&[0x48, 0x69, 0xD2, 0x40, 0x42, 0x0F, 0x00, 0x52, 0x50]); // rdx *= 1000000; push rdx; push rax
    a.b(&[0x48, 0x89, 0xE7, 0x31, 0xF6, 0xB8, 35, 0, 0, 0, 0x0F, 0x05, 0x48, 0x83, 0xC4, 0x10]); // nanosleep(rsp, 0); add rsp,16
    a.bind(back);
    a.b(&[0xC3]);
}
