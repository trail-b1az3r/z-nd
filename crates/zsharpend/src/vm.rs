//! The bytecode VM: an optional second engine beside the tree walker.
//!
//! A function body is compiled once, the first time it's called. Most
//! functions compile in *slot mode*: flat instructions over numbered local
//! slots. A function using something slot mode can't express (closures,
//! which capture their scope; `match`, comprehensions, `switch`, typed or
//! constant declarations, keyword arguments…) compiles in *scoped mode*
//! instead: its locals live in real scopes that the bytecode pushes and
//! pops exactly where the tree walker would, control flow and expressions
//! are still bytecode, and those constructs are evaluated by the shared
//! evaluator against the frame's live scope. So every function with a
//! body runs on the VM and behaves exactly as in the tree walker. Both
//! engines share the interpreter's values, operators, built-ins and
//! sandbox limits.
//!
//! The VM is the default engine. `Interp::vm = false` (`whetstone run
//! --tree`, `zap run --tree`, or `ZSHARPEND_VM=0`) runs the tree walker
//! instead, which stays a first-class mode.

use std::collections::BTreeMap;
use std::rc::Rc;

use crate::ast::*;
use crate::interp::{Ctrl, Interp};
use crate::value::*;

type Flow<T> = Result<T, Ctrl>;

fn throw<T>(msg: impl Into<String>) -> Flow<T> {
    Err(Ctrl::Throw(Value::str(&msg.into())))
}

#[derive(Debug, Clone)]
enum Op {
    Const(usize),
    LoadLocal(usize),
    StoreLocal(usize),
    /// A name outside the function (a global, or a captured scope).
    LoadName(usize, usize),
    StoreName(usize, usize),
    Pop,
    Unary(&'static str),
    Binary(&'static str, usize),
    /// `&&` / `||` / `??`: look at the top; jump keeping it, or pop it.
    JumpIfFalsy(usize),
    JumpIfTruthy(usize),
    JumpIfNotNull(usize),
    Jump(usize),
    /// Pop; jump when falsy.
    Branch(usize),
    List(usize),
    Map(usize),
    Str(usize),
    Range(bool),
    Index,
    /// Parts: each `At` takes one value, each `Slice` three (null = absent).
    Subscript(Rc<Vec<bool>>),
    Field(usize, bool),
    Call(usize, usize),
    Method(usize, usize, usize),
    SetIndex(usize),
    SetField(usize, usize),
    Try,
    Unpack(usize, usize),
    Bare(usize),
    Return,
    Throw,
    /// Pop the iterable; start a loop over it.
    ForInit(usize),
    /// Next item into the slots (or, scoped, a new scope), or jump to the exit.
    ForNext { var: Bind, index: Option<Bind>, exit: usize },
    ForEnd,
    /// Catch throws from here: jump to the handler, the error in a slot
    /// (or, with `push`, on the stack).
    TryStart { handler: usize, slot: Option<usize>, push: bool },
    TryEnd,
    /// The value on top is going into an element of the named variable:
    /// check it against the type that variable kept.
    CheckElem(usize, usize),
    // ── scoped mode ──
    /// Enter / leave a block's scope.
    PushScope,
    PopScope,
    /// Pop a value into a new variable of the current scope.
    Declare(usize),
    /// Evaluate `exprs[i]` in the current scope (shared evaluator).
    EvalExpr(usize),
    /// Run `stmts[i]` in the current scope; a `break` / `continue` it
    /// raises jumps to `brk` / `cont` (which leave the enclosing loop's
    /// scopes), a `return` returns.
    ExecStmt { stmt: usize, brk: Option<usize>, cont: Option<usize> },
}

/// Where a loop variable goes: a slot, or (scoped) a name in a new scope.
#[derive(Debug, Clone, Copy)]
enum Bind {
    Slot(usize),
    Name(usize),
}

pub struct Code {
    ops: Vec<Op>,
    consts: Vec<Value>,
    names: Vec<String>,
    exprs: Vec<Expr>,
    stmts: Vec<Stmt>,
    slots: usize,
    params: usize,
    /// Compiled in scoped mode (see the module docs).
    pub scoped: bool,
}

/// Why the compiler passed a function to the tree walker.
pub struct Declined(pub &'static str);

struct Loop {
    breaks: Vec<usize>,
    continues: Vec<usize>,
    /// Scopes open outside the loop (scoped mode): a break/continue
    /// leaves the ones opened since.
    depth: usize,
}

struct Compiler {
    ops: Vec<Op>,
    consts: Vec<Value>,
    names: Vec<String>,
    scopes: Vec<Vec<(String, usize)>>,
    slots: usize,
    loops: Vec<Loop>,
    /// try blocks open inside the innermost loop (slot mode can't leave them
    /// with break/continue; scoped mode closes them first)
    tries: usize,
    scoped: bool,
    /// Scopes pushed at the current point (scoped mode).
    depth: usize,
    exprs: Vec<Expr>,
    stmts: Vec<Stmt>,
}

/// Compile a function: in slot mode when it can, else in scoped mode.
/// Only a declaration without a body is declined.
pub fn compile(def: &FuncDef) -> Result<Code, Declined> {
    let body = def.body.as_ref().ok_or(Declined("declaration only"))?;
    match compile_mode(def, body, false) {
        Ok(c) => Ok(c),
        Err(_) => compile_mode(def, body, true),
    }
}

fn compile_mode(def: &FuncDef, body: &[Stmt], scoped: bool) -> Result<Code, Declined> {
    let mut c = Compiler { ops: vec![], consts: vec![], names: vec![], scopes: vec![vec![]], slots: 0, loops: vec![], tries: 0, scoped, depth: 0, exprs: vec![], stmts: vec![] };
    if !scoped {
        for p in &def.params {
            c.declare(&p.name);
        }
    }
    // scoped: the parameters are already in the function's scope
    let params = c.slots;
    c.block(body)?;
    let k = c.konst(Value::Null);
    c.ops.push(Op::Const(k));
    c.ops.push(Op::Return);
    Ok(Code { ops: c.ops, consts: c.consts, names: c.names, exprs: c.exprs, stmts: c.stmts, slots: c.slots, params, scoped })
}

impl Compiler {
    fn declare(&mut self, name: &str) -> usize {
        let s = self.slots;
        self.slots += 1;
        self.scopes.last_mut().unwrap().push((name.to_string(), s));
        s
    }

    fn local(&self, name: &str) -> Option<usize> {
        if self.scoped {
            return None; // every name lives in a real scope
        }
        self.scopes.iter().rev().find_map(|sc| sc.iter().rev().find(|(n, _)| n == name).map(|(_, s)| *s))
    }

    fn konst(&mut self, v: Value) -> usize {
        self.consts.push(v);
        self.consts.len() - 1
    }

    fn name(&mut self, n: &str) -> usize {
        if let Some(i) = self.names.iter().position(|x| x == n) {
            return i;
        }
        self.names.push(n.to_string());
        self.names.len() - 1
    }

    fn here(&self) -> usize {
        self.ops.len()
    }

    /// Assigning into an element of a variable that isn't a slot local
    /// (only those can have kept a type): check the element.
    fn check_elem(&mut self, target: &Expr, line: usize) {
        if let Expr::Var(n, _) = target {
            if self.local(n).is_none() {
                let i = self.name(n);
                self.ops.push(Op::CheckElem(i, line));
            }
        }
    }

    /// A new variable holding the value on the stack.
    fn bind(&mut self, name: &str) {
        if self.scoped {
            let i = self.name(name);
            self.ops.push(Op::Declare(i));
        } else {
            let s = self.declare(name);
            self.ops.push(Op::StoreLocal(s));
        }
    }

    /// Slot mode: give up on this function. Scoped mode: evaluate the
    /// expression with the shared evaluator.
    fn delegate_expr(&mut self, e: &Expr, why: &'static str) -> Result<(), Declined> {
        if !self.scoped {
            return Err(Declined(why));
        }
        self.exprs.push(e.clone());
        self.ops.push(Op::EvalExpr(self.exprs.len() - 1));
        Ok(())
    }

    /// Slot mode: give up. Scoped mode: run the statement with the shared
    /// evaluator, routing a break/continue it raises to the enclosing loop.
    fn delegate_stmt(&mut self, s: &Stmt, why: &'static str) -> Result<(), Declined> {
        if !self.scoped {
            return Err(Declined(why));
        }
        self.stmts.push(s.clone());
        let at = self.here();
        self.ops.push(Op::ExecStmt { stmt: self.stmts.len() - 1, brk: None, cont: None });
        if !self.loops.is_empty() {
            let j = self.here();
            self.ops.push(Op::Jump(0));
            let b = self.here();
            self.leave_loop(true);
            let c = self.here();
            self.leave_loop(false);
            let end = self.here();
            self.patch(j, end);
            if let Op::ExecStmt { brk, cont, .. } = &mut self.ops[at] {
                *brk = Some(b);
                *cont = Some(c);
            }
        }
        Ok(())
    }

    /// `break` / `continue`: close what was opened inside the loop, then jump.
    fn leave_loop(&mut self, is_break: bool) {
        let depth = self.loops.last().map(|l| l.depth).unwrap_or(0);
        for _ in 0..self.tries {
            self.ops.push(Op::TryEnd);
        }
        for _ in depth..self.depth {
            self.ops.push(Op::PopScope);
        }
        let at = self.here();
        let l = self.loops.last_mut().unwrap();
        if is_break {
            l.breaks.push(at);
        } else {
            l.continues.push(at);
        }
        self.ops.push(Op::Jump(0));
    }

    fn patch(&mut self, at: usize, to: usize) {
        match &mut self.ops[at] {
            Op::Jump(t) | Op::Branch(t) | Op::JumpIfFalsy(t) | Op::JumpIfTruthy(t) | Op::JumpIfNotNull(t) => *t = to,
            Op::ForNext { exit, .. } => *exit = to,
            Op::TryStart { handler, .. } => *handler = to,
            _ => unreachable!("patching a non-jump"),
        }
    }

    fn scoped(&mut self, b: &[Stmt]) -> Result<(), Declined> {
        if self.scoped {
            self.ops.push(Op::PushScope);
            self.depth += 1;
            self.block(b)?;
            self.depth -= 1;
            self.ops.push(Op::PopScope);
            return Ok(());
        }
        self.scopes.push(vec![]);
        let r = self.block(b);
        self.scopes.pop();
        r
    }

    fn block(&mut self, b: &[Stmt]) -> Result<(), Declined> {
        for s in b {
            self.stmt(s)?;
        }
        Ok(())
    }

    fn stmt(&mut self, s: &Stmt) -> Result<(), Declined> {
        match s {
            Stmt::Let { name, ty: None, value, global: false, constant: false, native: false, .. } => {
                match value {
                    Some(e) => self.expr(e)?,
                    None => {
                        let k = self.konst(Value::Null);
                        self.ops.push(Op::Const(k));
                    }
                }
                self.bind(name);
            }
            Stmt::Let { .. } => return self.delegate_stmt(s, "typed, constant or global declaration"),
            Stmt::Assign { target, op, value, line } => {
                let bin = if *op == "=" { None } else { Some(&op[..1]) };
                // Binary ops take a &'static str: map the operator back to one.
                let bin: Option<&'static str> = match bin {
                    None => None,
                    Some(o) => match static_op(o) {
                        Some(o) => Some(o),
                        None => return self.delegate_stmt(s, "unusual compound assignment"),
                    },
                };
                match target {
                    Expr::Var(n, _) => {
                        if let Some(b) = bin {
                            self.expr(target)?;
                            self.expr(value)?;
                            self.ops.push(Op::Binary(b, *line));
                        } else {
                            self.expr(value)?;
                        }
                        match self.local(n) {
                            Some(slot) => self.ops.push(Op::StoreLocal(slot)),
                            // outside the function; an unknown name is declared
                            // in the function's scope, as Z# does
                            None => {
                                let i = self.name(n);
                                self.ops.push(Op::StoreName(i, *line));
                            }
                        }
                    }
                    Expr::Index(o, i) => {
                        self.expr(o)?;
                        self.expr(i)?;
                        if let Some(b) = bin {
                            self.expr(o)?;
                            self.expr(i)?;
                            self.ops.push(Op::Index);
                            self.expr(value)?;
                            self.ops.push(Op::Binary(b, *line));
                        } else {
                            self.expr(value)?;
                        }
                        self.check_elem(o, *line);
                        self.ops.push(Op::SetIndex(*line));
                    }
                    Expr::Field(o, f, false) => {
                        self.expr(o)?;
                        if let Some(b) = bin {
                            self.expr(o)?;
                            let n = self.name(f);
                            self.ops.push(Op::Field(n, false));
                            self.expr(value)?;
                            self.ops.push(Op::Binary(b, *line));
                        } else {
                            self.expr(value)?;
                        }
                        self.check_elem(o, *line);
                        let n = self.name(f);
                        self.ops.push(Op::SetField(n, *line));
                    }
                    _ => return self.delegate_stmt(s, "assignment to a slice or pattern"),
                }
            }
            Stmt::Expr(e, _) => {
                self.expr(e)?;
                self.ops.push(Op::Pop);
            }
            Stmt::Bare(e, line) => {
                self.expr(e)?;
                self.ops.push(Op::Bare(*line));
            }
            Stmt::If { cond, then, els, .. } => {
                self.expr(cond)?;
                let br = self.here();
                self.ops.push(Op::Branch(0));
                self.scoped(then)?;
                match els {
                    Some(e) => {
                        let j = self.here();
                        self.ops.push(Op::Jump(0));
                        let at = self.here();
                        self.patch(br, at);
                        self.scoped(e)?;
                        let end = self.here();
                        self.patch(j, end);
                    }
                    None => {
                        let at = self.here();
                        self.patch(br, at);
                    }
                }
            }
            Stmt::While { cond, body, .. } => {
                let top = self.here();
                self.expr(cond)?;
                let br = self.here();
                self.ops.push(Op::Branch(0));
                self.loops.push(Loop { breaks: vec![], continues: vec![], depth: self.depth });
                let tries = std::mem::replace(&mut self.tries, 0);
                self.scoped(body)?;
                self.tries = tries;
                self.ops.push(Op::Jump(top));
                let end = self.here();
                self.patch(br, end);
                let l = self.loops.pop().unwrap();
                for b in l.breaks {
                    self.patch(b, end);
                }
                for c in l.continues {
                    self.patch(c, top);
                }
            }
            Stmt::For { var, index, iter, body, line } => {
                self.expr(iter)?;
                self.ops.push(Op::ForInit(*line));
                self.scopes.push(vec![]);
                let (v, ix) = if self.scoped {
                    (Bind::Name(self.name(var)), index.as_ref().map(|n| Bind::Name(self.name(n))))
                } else {
                    (Bind::Slot(self.declare(var)), index.as_ref().map(|n| Bind::Slot(self.declare(n))))
                };
                let top = self.here();
                self.ops.push(Op::ForNext { var: v, index: ix, exit: 0 });
                self.loops.push(Loop { breaks: vec![], continues: vec![], depth: self.depth });
                let tries = std::mem::replace(&mut self.tries, 0);
                if self.scoped {
                    // ForNext opened the iteration's scope; the body runs in it
                    self.depth += 1;
                    self.block(body)?;
                    self.depth -= 1;
                    self.ops.push(Op::PopScope);
                } else {
                    self.scoped(body)?;
                }
                self.tries = tries;
                self.ops.push(Op::Jump(top));
                let exit = self.here();
                self.patch(top, exit);
                self.ops.push(Op::ForEnd);
                let l = self.loops.pop().unwrap();
                // a break leaves through ForEnd, which drops the iterator
                for b in l.breaks {
                    self.patch(b, exit);
                }
                for c in l.continues {
                    self.patch(c, top);
                }
                self.scopes.pop();
            }
            Stmt::Return(v, _) => {
                match v {
                    Some(e) => self.expr(e)?,
                    None => {
                        let k = self.konst(Value::Null);
                        self.ops.push(Op::Const(k));
                    }
                }
                self.ops.push(Op::Return);
            }
            Stmt::Break(_) | Stmt::Continue(_) => {
                if self.loops.is_empty() {
                    return self.delegate_stmt(s, "break or continue outside a loop");
                }
                if self.tries > 0 && !self.scoped {
                    return Err(Declined("break or continue inside try"));
                }
                self.leave_loop(matches!(s, Stmt::Break(_)));
            }
            Stmt::Throw(e, _) => {
                self.expr(e)?;
                self.ops.push(Op::Throw);
            }
            Stmt::Try { body, var, catch, .. } => {
                let start = self.here();
                self.ops.push(Op::TryStart { handler: 0, slot: None, push: self.scoped });
                self.tries += 1;
                self.scoped(body)?;
                self.tries -= 1;
                self.ops.push(Op::TryEnd);
                let j = self.here();
                self.ops.push(Op::Jump(0));
                let h = self.here();
                self.patch(start, h);
                if self.scoped {
                    // the handler put the error on the stack
                    self.ops.push(Op::PushScope);
                    self.depth += 1;
                    match var {
                        Some(n) => {
                            let i = self.name(n);
                            self.ops.push(Op::Declare(i));
                        }
                        None => self.ops.push(Op::Pop),
                    }
                    self.block(catch)?;
                    self.depth -= 1;
                    self.ops.push(Op::PopScope);
                    let end = self.here();
                    self.patch(j, end);
                    return Ok(());
                }
                self.scopes.push(vec![]);
                if let Some(n) = var {
                    let slot = self.declare(n);
                    if let Op::TryStart { slot: s, .. } = &mut self.ops[start] {
                        *s = Some(slot);
                    }
                }
                self.block(catch)?;
                self.scopes.pop();
                let end = self.here();
                self.patch(j, end);
            }
            Stmt::Block(b) => self.scoped(b)?,
            Stmt::Destructure { names, value, declare: true, line } => {
                self.expr(value)?;
                self.ops.push(Op::Unpack(names.len(), *line));
                // Unpack pushes the items last-first, so the first name pops first
                for n in names {
                    self.bind(n);
                }
            }
            Stmt::Destructure { .. } => return self.delegate_stmt(s, "unpacking into existing names"),
            Stmt::Print { .. } => return self.delegate_stmt(s, "HolyC print statement"),
            Stmt::Switch { .. } => return self.delegate_stmt(s, "switch"),
            Stmt::Void { .. } => return self.delegate_stmt(s, "void"),
        }
        Ok(())
    }

    fn expr(&mut self, e: &Expr) -> Result<(), Declined> {
        match e {
            Expr::Null => {
                let k = self.konst(Value::Null);
                self.ops.push(Op::Const(k));
            }
            Expr::Bool(b) => {
                let k = self.konst(Value::Bool(*b));
                self.ops.push(Op::Const(k));
            }
            Expr::Int(i) => {
                let k = self.konst(Value::Int(*i));
                self.ops.push(Op::Const(k));
            }
            Expr::Float(f) => {
                let k = self.konst(Value::Float(*f));
                self.ops.push(Op::Const(k));
            }
            Expr::Color(c) => {
                let k = self.konst(Value::Color(*c));
                self.ops.push(Op::Const(k));
            }
            Expr::Str(segs) => {
                for s in segs {
                    match s {
                        StrSeg::Lit(l) => {
                            let k = self.konst(Value::str(l));
                            self.ops.push(Op::Const(k));
                        }
                        StrSeg::Expr(x) => self.expr(x)?,
                    }
                }
                self.ops.push(Op::Str(segs.len()));
            }
            Expr::Var(n, line) => match self.local(n) {
                Some(s) => self.ops.push(Op::LoadLocal(s)),
                None => {
                    let i = self.name(n);
                    self.ops.push(Op::LoadName(i, *line));
                }
            },
            Expr::List(items) => {
                for i in items {
                    self.expr(i)?;
                }
                self.ops.push(Op::List(items.len()));
            }
            Expr::Map(kv) => {
                for (k, v) in kv {
                    self.expr(k)?;
                    self.expr(v)?;
                }
                self.ops.push(Op::Map(kv.len()));
            }
            Expr::Unary(op, x) => {
                self.expr(x)?;
                self.ops.push(Op::Unary(op));
            }
            Expr::Binary(op, a, b) => {
                self.expr(a)?;
                let jump = match *op {
                    "&&" => Some(Op::JumpIfFalsy(0)),
                    "||" => Some(Op::JumpIfTruthy(0)),
                    "??" => Some(Op::JumpIfNotNull(0)),
                    _ => None,
                };
                match jump {
                    Some(j) => {
                        let at = self.here();
                        self.ops.push(j);
                        self.expr(b)?;
                        let end = self.here();
                        self.patch(at, end);
                    }
                    None => {
                        self.expr(b)?;
                        self.ops.push(Op::Binary(op, 0));
                    }
                }
            }
            Expr::Ternary(c, a, b) => {
                self.expr(c)?;
                let br = self.here();
                self.ops.push(Op::Branch(0));
                self.expr(a)?;
                let j = self.here();
                self.ops.push(Op::Jump(0));
                let at = self.here();
                self.patch(br, at);
                self.expr(b)?;
                let end = self.here();
                self.patch(j, end);
            }
            Expr::Range(a, b, incl) => {
                self.expr(a)?;
                self.expr(b)?;
                self.ops.push(Op::Range(*incl));
            }
            Expr::Index(o, i) => {
                self.expr(o)?;
                self.expr(i)?;
                self.ops.push(Op::Index);
            }
            Expr::Subscript(o, subs) => {
                self.expr(o)?;
                let mut shape = vec![];
                for s in subs {
                    match s {
                        Sub::At(x) => {
                            self.expr(x)?;
                            shape.push(true);
                        }
                        Sub::Slice(a, b, c) => {
                            for part in [a, b, c] {
                                match part {
                                    Some(x) => self.expr(x)?,
                                    None => {
                                        let k = self.konst(Value::Null);
                                        self.ops.push(Op::Const(k));
                                    }
                                }
                            }
                            shape.push(false);
                        }
                    }
                }
                self.ops.push(Op::Subscript(Rc::new(shape)));
            }
            Expr::Field(o, name, opt) => {
                self.expr(o)?;
                let n = self.name(name);
                self.ops.push(Op::Field(n, *opt));
            }
            Expr::Try(x, _) => {
                self.expr(x)?;
                self.ops.push(Op::Try);
            }
            Expr::Call(callee, args, line) => {
                if args.iter().any(|a| matches!(a, Expr::Named(..))) {
                    return self.delegate_expr(e, "keyword arguments");
                }
                if let Expr::Field(obj, name, opt) = &**callee {
                    if *opt {
                        return self.delegate_expr(e, "?. method call");
                    }
                    self.expr(obj)?;
                    for a in args {
                        self.expr(a)?;
                    }
                    let n = self.name(name);
                    self.ops.push(Op::Method(n, args.len(), *line));
                    return Ok(());
                }
                self.expr(callee)?;
                for a in args {
                    self.expr(a)?;
                }
                self.ops.push(Op::Call(args.len(), *line));
            }
            Expr::Lambda(_) => return self.delegate_expr(e, "closure"),
            Expr::Match(..) => return self.delegate_expr(e, "match"),
            Expr::Comp { .. } => return self.delegate_expr(e, "comprehension"),
            Expr::StructLit(..) => return self.delegate_expr(e, "struct literal"),
            Expr::Named(..) => return self.delegate_expr(e, "keyword argument"),
            Expr::Path(..) => return self.delegate_expr(e, "enum path"),
        }
        Ok(())
    }
}

fn static_op(o: &str) -> Option<&'static str> {
    Some(match o {
        "+" => "+",
        "-" => "-",
        "*" => "*",
        "/" => "/",
        "%" => "%",
        "&" => "&",
        "|" => "|",
        "^" => "^",
        _ => return None,
    })
}

enum Iter {
    Range { at: i64, start: i64, end: i64 },
    Items { items: Vec<Value>, at: usize },
}

struct Handler {
    target: usize,
    slot: Option<usize>,
    push: bool,
    stack: usize,
    iters: usize,
    envs: usize,
}

/// Run compiled code. `args` fill the parameter slots; `outer` is the
/// function's scope (its parameters, then what it closes over), where
/// names that aren't locals are looked up.
pub fn run(it: &mut Interp, code: &Code, args: Vec<Value>, outer: &Env) -> Flow<Value> {
    let mut slots = vec![Value::Null; code.slots];
    for (i, a) in args.into_iter().enumerate().take(code.params) {
        slots[i] = a;
    }
    let mut stack: Vec<Value> = Vec::with_capacity(16);
    let mut iters: Vec<Iter> = vec![];
    let mut handlers: Vec<Handler> = vec![];
    // the scopes open in this frame, innermost last (only the function's
    // own scope in slot mode)
    let mut envs: Vec<Env> = vec![outer.clone()];
    let mut pc = 0;
    loop {
        let r = step(it, code, &mut pc, &mut slots, &mut stack, &mut iters, &mut handlers, &mut envs);
        match r {
            Ok(Some(v)) => return Ok(v),
            Ok(None) => {}
            Err(Ctrl::Throw(v)) if !handlers.is_empty() => {
                let h = handlers.pop().unwrap();
                stack.truncate(h.stack);
                iters.truncate(h.iters);
                envs.truncate(h.envs);
                if let Some(s) = h.slot {
                    slots[s] = v;
                } else if h.push {
                    stack.push(v);
                }
                pc = h.target;
            }
            Err(e) => return Err(e),
        }
    }
}

fn pop(stack: &mut Vec<Value>) -> Value {
    stack.pop().unwrap_or(Value::Null)
}

fn popn(stack: &mut Vec<Value>, n: usize) -> Vec<Value> {
    let at = stack.len().saturating_sub(n);
    stack.split_off(at)
}

#[allow(clippy::too_many_arguments)]
fn step(it: &mut Interp, code: &Code, pc: &mut usize, slots: &mut [Value], stack: &mut Vec<Value>, iters: &mut Vec<Iter>, handlers: &mut Vec<Handler>, envs: &mut Vec<Env>) -> Flow<Option<Value>> {
    it.tick()?;
    let outer = envs.last().expect("a frame always has its function scope").clone();
    let outer = &outer;
    let op = &code.ops[*pc];
    *pc += 1;
    match op {
        Op::Const(k) => stack.push(code.consts[*k].clone()),
        Op::LoadLocal(s) => stack.push(slots[*s].clone()),
        Op::StoreLocal(s) => slots[*s] = pop(stack),
        Op::LoadName(i, line) => {
            let v = it.load_var(&code.names[*i], outer, *line)?;
            stack.push(v);
        }
        Op::StoreName(i, line) => {
            let v = pop(stack);
            it.assign_var(&code.names[*i], v, outer, *line)?;
        }
        Op::Pop => {
            stack.pop();
        }
        Op::Unary(op) => {
            let v = pop(stack);
            let r = it.unary(op, v)?;
            stack.push(r);
        }
        Op::Binary(op, line) => {
            let r = pop(stack);
            let l = pop(stack);
            let v = it.binary(op, l, r, *line)?;
            stack.push(v);
        }
        Op::JumpIfFalsy(t) => {
            if !stack.last().is_some_and(Value::truthy) {
                *pc = *t;
            } else {
                stack.pop();
            }
        }
        Op::JumpIfTruthy(t) => {
            if stack.last().is_some_and(Value::truthy) {
                *pc = *t;
            } else {
                stack.pop();
            }
        }
        Op::JumpIfNotNull(t) => {
            if !matches!(stack.last(), Some(Value::Null) | None) {
                *pc = *t;
            } else {
                stack.pop();
            }
        }
        Op::Jump(t) => *pc = *t,
        Op::Branch(t) => {
            if !pop(stack).truthy() {
                *pc = *t;
            }
        }
        Op::List(n) => {
            let v = popn(stack, *n);
            stack.push(Value::list(v));
        }
        Op::Map(n) => {
            let kv = popn(stack, n * 2);
            let mut m = BTreeMap::new();
            let mut it2 = kv.into_iter();
            while let (Some(k), Some(v)) = (it2.next(), it2.next()) {
                m.insert(k.to_string(), v);
            }
            stack.push(Value::map(m));
        }
        Op::Str(n) => {
            let parts = popn(stack, *n);
            let mut s = String::new();
            for p in parts {
                s.push_str(&p.to_string());
            }
            it.check_len(s.len()).map_err(|m| Ctrl::Throw(Value::str(&m)))?;
            stack.push(Value::str(&s));
        }
        Op::Range(incl) => {
            let b = pop(stack).as_i64().ok_or(Ctrl::Throw(Value::str("a range needs whole numbers")))?;
            let a = pop(stack).as_i64().ok_or(Ctrl::Throw(Value::str("a range needs whole numbers")))?;
            stack.push(Value::Range(a, if *incl { b + 1 } else { b }));
        }
        Op::Index => {
            let i = pop(stack);
            let o = pop(stack);
            let v = it.index(o, i)?;
            stack.push(v);
        }
        Op::Subscript(shape) => {
            let n: usize = shape.iter().map(|at| if *at { 1 } else { 3 }).sum();
            let vals = popn(stack, n);
            let o = pop(stack);
            let mut parts = vec![];
            let mut vs = vals.into_iter();
            let num = |v: Value| -> Flow<Option<i64>> {
                match v {
                    Value::Null => Ok(None),
                    v => v.as_i64().map(Some).ok_or(Ctrl::Throw(Value::str("a slice needs whole numbers"))),
                }
            };
            for at in shape.iter() {
                if *at {
                    parts.push(Index::At(vs.next().unwrap_or(Value::Null)));
                } else {
                    let a = num(vs.next().unwrap_or(Value::Null))?;
                    let b = num(vs.next().unwrap_or(Value::Null))?;
                    let c = num(vs.next().unwrap_or(Value::Null))?;
                    parts.push(Index::Slice(a, b, c));
                }
            }
            let v = it.subscript(o, &parts)?;
            stack.push(v);
        }
        Op::Field(n, opt) => {
            let o = pop(stack);
            if *opt && matches!(o, Value::Null) {
                stack.push(Value::Null);
            } else {
                let v = it.field(&o, &code.names[*n])?;
                stack.push(v);
            }
        }
        Op::Call(argc, line) => {
            let args = popn(stack, *argc);
            let f = pop(stack);
            let v = it.call_value(&f, args, *line)?;
            stack.push(v);
        }
        Op::Method(n, argc, line) => {
            let args = popn(stack, *argc);
            let o = pop(stack);
            let v = it.call_method(o, &code.names[*n], args, *line)?;
            stack.push(v);
        }
        Op::SetIndex(line) => {
            let v = pop(stack);
            let i = pop(stack);
            let o = pop(stack);
            it.set_index(o, i, v, *line)?;
        }
        Op::SetField(n, line) => {
            let v = pop(stack);
            let o = pop(stack);
            it.set_field(o, &code.names[*n], v, *line)?;
        }
        Op::Try => {
            let v = pop(stack);
            match &v {
                Value::Null => return Ok(Some(Value::Null)),
                Value::Struct(st) if st.borrow().name == "Err" => return Ok(Some(v.clone())),
                Value::Struct(st) if st.borrow().name == "Ok" => {
                    let inner = st.borrow().fields.first().map(|f| f.1.clone()).unwrap_or(Value::Null);
                    stack.push(inner);
                }
                _ => stack.push(v),
            }
        }
        Op::Unpack(n, line) => {
            let v = pop(stack);
            let items = match &v {
                Value::List(l) => l.borrow().clone(),
                Value::Struct(st) => st.borrow().fields.iter().map(|(_, v)| v.clone()).collect(),
                other => return throw(format!("line {line}: can't unpack {} into {n} names", other.type_name())),
            };
            if items.len() != *n {
                return throw(format!("line {line}: {} values to unpack into {n} names", items.len()));
            }
            stack.extend(items.into_iter().rev());
        }
        Op::Bare(line) => {
            let v = pop(stack);
            if matches!(v, Value::Func(_) | Value::Native(_)) {
                it.call_value(&v, vec![], *line)?;
            }
        }
        Op::Return => return Ok(Some(pop(stack))),
        Op::Throw => return Err(Ctrl::Throw(pop(stack))),
        Op::ForInit(line) => {
            let v = pop(stack);
            iters.push(match v {
                Value::Range(a, b) => Iter::Range { at: a, start: a, end: b },
                Value::Int(n) => Iter::Items { items: (0..n).map(Value::Int).collect(), at: 0 },
                Value::List(l) => Iter::Items { items: l.borrow().clone(), at: 0 },
                Value::Map(m) => Iter::Items { items: m.borrow().keys().map(|k| Value::str(k)).collect(), at: 0 },
                Value::Str(s) => Iter::Items { items: s.chars().map(|c| Value::str(&c.to_string())).collect(), at: 0 },
                other => return throw(format!("line {line}: can't loop over {}", other.type_name())),
            });
        }
        Op::ForNext { var, index, exit } => {
            let Some(top) = iters.last_mut() else { return Err(Ctrl::Fatal("vm: loop without an iterator".into())) };
            let next = match top {
                Iter::Range { at, start, end } => {
                    if *at < *end {
                        let r = (*at - *start, Value::Int(*at));
                        *at += 1;
                        Some((Value::Int(r.0), r.1))
                    } else {
                        None
                    }
                }
                Iter::Items { items, at } => {
                    if *at < items.len() {
                        let r = (Value::Int(*at as i64), std::mem::replace(&mut items[*at], Value::Null));
                        *at += 1;
                        Some(r)
                    } else {
                        None
                    }
                }
            };
            match next {
                None => *pc = *exit,
                Some((i, v)) => {
                    let vals = match index {
                        Some(ix) => vec![(*var, i), (*ix, v)],
                        None => vec![(*var, v)],
                    };
                    if matches!(var, Bind::Name(_)) {
                        envs.push(new_scope(Some(outer.clone())));
                    }
                    for (b, v) in vals {
                        match b {
                            Bind::Slot(s) => slots[s] = v,
                            Bind::Name(n) => it.declare_var(envs.last().unwrap(), &code.names[n], v),
                        }
                    }
                }
            }
        }
        Op::ForEnd => {
            iters.pop();
        }
        Op::TryStart { handler, slot, push } => handlers.push(Handler { target: *handler, slot: *slot, push: *push, stack: stack.len(), iters: iters.len(), envs: envs.len() }),
        Op::TryEnd => {
            handlers.pop();
        }
        Op::CheckElem(n, line) => {
            let v = pop(stack);
            let v = it.check_element(&code.names[*n], outer, v, false, *line)?;
            stack.push(v);
        }
        Op::PushScope => envs.push(new_scope(Some(outer.clone()))),
        Op::PopScope => {
            if envs.len() > 1 {
                envs.pop();
            }
        }
        Op::Declare(n) => {
            let v = pop(stack);
            it.declare_var(outer, &code.names[*n], v);
        }
        Op::EvalExpr(i) => {
            let v = it.eval(&code.exprs[*i], outer)?;
            stack.push(v);
        }
        Op::ExecStmt { stmt, brk, cont } => match it.exec(&code.stmts[*stmt], outer) {
            Ok(()) => {}
            Err(Ctrl::Return(v)) => return Ok(Some(v)),
            Err(Ctrl::Break) if brk.is_some() => *pc = brk.unwrap(),
            Err(Ctrl::Continue) if cont.is_some() => *pc = cont.unwrap(),
            Err(e) => return Err(e),
        },
    }
    Ok(None)
}
