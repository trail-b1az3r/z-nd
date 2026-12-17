//! Stage 7 of the native-language roadmap, second milestone: the parser
//! written in Zsharpend. selfhost/parser.zxx must give every program the
//! project has (the test programs, the examples, ZAP's templates and the
//! self-hosted lexer and parser themselves) exactly the syntax tree the
//! Rust parser gives it, and fail with the same message on broken input.
//! Both trees are compared as S-expressions in the format below, which
//! selfhost/parser.zxx's `sexpr` prints too.

use std::path::{Path, PathBuf};

use zsharpend::ast::*;
use zsharpend::parser::parse;
use zsharpend::value::Value;
use zsharpend::Program;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

// ── The Rust tree as an S-expression ──

fn q(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n"))
}
fn b(x: bool) -> &'static str {
    if x {
        "t"
    } else {
        "f"
    }
}
fn sx(name: &str, parts: Vec<String>) -> String {
    let mut all = vec![name.to_string()];
    all.extend(parts);
    format!("({})", all.join(" "))
}
fn opt<T>(x: &Option<T>, f: impl Fn(&T) -> String) -> String {
    x.as_ref().map(f).unwrap_or_else(|| "-".into())
}
fn optq(x: &Option<String>) -> String {
    opt(x, |s| q(s))
}

fn sx_ty(t: &Type) -> String {
    sx("ty", vec![q(&t.name), b(t.array).into()])
}
fn sx_param(p: &Param) -> String {
    sx("param", vec![q(&p.name), opt(&p.ty, sx_ty), opt(&p.default, sx_expr), q(&p.kind)])
}
fn sx_block(stmts: &[Stmt]) -> String {
    sx("block", stmts.iter().map(sx_stmt).collect())
}
fn sx_fdef(f: &FuncDef) -> String {
    [q(&f.name), sx("params", f.params.iter().map(sx_param).collect()), opt(&f.ret, sx_ty), opt(&f.body, |b| sx_block(b)), f.line.to_string()].join(" ")
}
fn sx_func(f: &FuncDef) -> String {
    format!("(func {})", sx_fdef(f))
}

fn sx_item(it: &Item) -> String {
    match it {
        Item::Func(f) => sx_func(f),
        Item::Struct { name, fields, line } => sx("struct", vec![q(name), sx("fields", fields.iter().map(|(f, t)| sx("field", vec![q(f), opt(t, sx_ty)])).collect()), line.to_string()]),
        Item::Impl { name, methods, line, of_trait } => sx("impl", vec![q(name), optq(of_trait), sx("methods", methods.iter().map(|m| sx_func(m)).collect()), line.to_string()]),
        Item::Enum { name, variants, line } => sx(
            "enum",
            vec![
                q(name),
                sx("variants", variants.iter().map(|(v, fs)| sx("variant", std::iter::once(q(v)).chain(fs.iter().map(|f| q(f))).collect())).collect()),
                line.to_string(),
            ],
        ),
        Item::Trait { name, methods, line } => sx("trait", vec![q(name), sx("methods", methods.iter().map(|m| sx_func(m)).collect()), line.to_string()]),
        Item::ImportModule { name, alias, names, line } => {
            let names = opt(names, |ns| sx("names", ns.iter().map(|(n, a)| sx("n", vec![q(n), optq(a)])).collect()));
            sx("importmod", vec![q(name), optq(alias), names, line.to_string()])
        }
        Item::On { event, filter, params, body, line } => sx("on", vec![q(event), opt(filter, sx_expr), sx("ps", params.iter().map(|p| q(p)).collect()), sx_block(body), line.to_string()]),
        Item::Import { path, line } => sx("import", vec![q(path), line.to_string()]),
        Item::Kernel(f) => format!("(kernel {})", sx_fdef(f)),
        Item::Fragment(f) => format!("(fragment {})", sx_fdef(f)),
        Item::Stmt(s) => sx("item", vec![sx_stmt(s)]),
    }
}

fn sx_stmt(s: &Stmt) -> String {
    match s {
        Stmt::Let { name, ty, value, global, constant, native, line } => {
            sx("let", vec![q(name), opt(ty, sx_ty), opt(value, sx_expr), b(*global).into(), b(*constant).into(), b(*native).into(), line.to_string()])
        }
        Stmt::Assign { target, op, value, line } => sx("assign", vec![op.to_string(), sx_expr(target), sx_expr(value), line.to_string()]),
        Stmt::Expr(e, line) => sx("expr", vec![sx_expr(e), line.to_string()]),
        Stmt::If { cond, then, els, line } => sx("if", vec![sx_expr(cond), sx_block(then), opt(els, |b| sx_block(b)), line.to_string()]),
        Stmt::While { cond, body, line } => sx("while", vec![sx_expr(cond), sx_block(body), line.to_string()]),
        Stmt::For { var, index, iter, body, line } => sx("for", vec![q(var), optq(index), sx_expr(iter), sx_block(body), line.to_string()]),
        Stmt::Return(v, line) => sx("return", vec![opt(v, sx_expr), line.to_string()]),
        Stmt::Break(line) => sx("break", vec![line.to_string()]),
        Stmt::Continue(line) => sx("continue", vec![line.to_string()]),
        Stmt::Throw(e, line) => sx("throw", vec![sx_expr(e), line.to_string()]),
        Stmt::Try { body, var, catch, line } => sx("try", vec![sx_block(body), optq(var), sx_block(catch), line.to_string()]),
        Stmt::Block(b) => sx("blockstmt", vec![sx_block(b)]),
        Stmt::Destructure { names, value, declare, line } => sx("destructure", vec![sx("names", names.iter().map(|n| q(n)).collect()), sx_expr(value), b(*declare).into(), line.to_string()]),
        Stmt::Print { fmt, args, line } => sx("print", vec![sx_expr(fmt), sx("args", args.iter().map(sx_expr).collect()), line.to_string()]),
        Stmt::Bare(e, line) => sx("bare", vec![sx_expr(e), line.to_string()]),
        Stmt::Void { func, cond, line } => sx("void", vec![q(func), sx_expr(cond), line.to_string()]),
        Stmt::Switch { value, cases, default, line } => {
            let cases = sx(
                "cases",
                cases.iter().map(|c| sx("case", vec![sx("pats", c.pats.iter().map(|(a, z)| sx("pat", vec![sx_expr(a), opt(z, sx_expr)])).collect()), sx_block(&c.body)])).collect(),
            );
            sx("switch", vec![sx_expr(value), cases, opt(default, |b| sx_block(b)), line.to_string()])
        }
    }
}

fn sx_expr(e: &Expr) -> String {
    match e {
        Expr::Null => "null".into(),
        Expr::Bool(v) => v.to_string(),
        Expr::Int(i) => sx("int", vec![i.to_string()]),
        Expr::Float(f) => sx("float", vec![Value::Float(*f).to_string()]),
        Expr::Color(c) => sx("color", vec![c.to_string()]),
        Expr::Str(segs) => sx(
            "str",
            segs.iter()
                .map(|g| match g {
                    StrSeg::Lit(l) => q(l),
                    StrSeg::Expr(x) => sx_expr(x),
                })
                .collect(),
        ),
        Expr::Var(n, line) => sx("var", vec![q(n), line.to_string()]),
        Expr::List(xs) => sx("list", xs.iter().map(sx_expr).collect()),
        Expr::Map(kv) => sx("map", kv.iter().map(|(k, v)| sx("kv", vec![sx_expr(k), sx_expr(v)])).collect()),
        Expr::StructLit(name, fields) => sx("structlit", std::iter::once(q(name)).chain(fields.iter().map(|(f, x)| sx("fv", vec![q(f), sx_expr(x)]))).collect()),
        Expr::Unary(op, x) => sx("unary", vec![op.to_string(), sx_expr(x)]),
        Expr::Binary(op, a, z) => sx("binary", vec![op.to_string(), sx_expr(a), sx_expr(z)]),
        Expr::Ternary(c, a, z) => sx("ternary", vec![sx_expr(c), sx_expr(a), sx_expr(z)]),
        Expr::Call(f, args, line) => sx("call", vec![sx_expr(f), sx("args", args.iter().map(sx_expr).collect()), line.to_string()]),
        Expr::Index(o, i) => sx("index", vec![sx_expr(o), sx_expr(i)]),
        Expr::Field(o, name, o2) => sx("field", vec![sx_expr(o), q(name), b(*o2).into()]),
        Expr::Lambda(f) => format!("(lambda {})", sx_fdef(f)),
        Expr::Range(a, z, incl) => sx("range", vec![sx_expr(a), sx_expr(z), b(*incl).into()]),
        Expr::Match(v, arms) => sx(
            "match",
            std::iter::once(sx_expr(v)).chain(arms.iter().map(|a| sx("arm", vec![sx("pats", a.pats.iter().map(sx_expr).collect()), opt(&a.guard, sx_expr), sx_block(&a.body)]))).collect(),
        ),
        Expr::Comp { elem, value, vars, iter, cond } => {
            sx("comp", vec![sx_expr(elem), opt(value, |x| sx_expr(x)), sx("vars", vars.iter().map(|v| q(v)).collect()), sx_expr(iter), opt(cond, |x| sx_expr(x))])
        }
        Expr::Subscript(o, subs) => sx(
            "subscript",
            std::iter::once(sx_expr(o))
                .chain(subs.iter().map(|u| match u {
                    Sub::At(x) => sx("at", vec![sx_expr(x)]),
                    Sub::Slice(a, z, c) => sx("slice", vec![opt(a, sx_expr), opt(z, sx_expr), opt(c, sx_expr)]),
                }))
                .collect(),
        ),
        Expr::Try(x, line) => sx("tryop", vec![sx_expr(x), line.to_string()]),
        Expr::Named(n, v) => sx("named", vec![q(n), sx_expr(v)]),
        Expr::Path(e, v, line) => sx("path", vec![q(e), q(v), line.to_string()]),
    }
}

fn kind_of(path: &str) -> (Kind, &'static str) {
    match path.rsplit('.').next() {
        Some("zxx") => (Kind::Zxx, "zxx"),
        Some("zsx") => (Kind::Header, "header"),
        _ => (Kind::Program, "program"),
    }
}

fn rust_tree(src: &str, kind: Kind) -> String {
    match parse(src, kind) {
        Err(e) => format!("ERROR {e}\n"),
        Ok(items) => items.iter().map(sx_item).collect::<Vec<_>>().join("\n") + "\n",
    }
}

const DRIVER: &str = r#"
import "parser.zxx"

fn Main() {
    let r = parse(SOURCE, KIND)
    if is_err(r) {
        Printl("ERROR " + r.error)
        return
    }
    Printl(sexpr(unwrap(r)))
}
"#;

/// The self-hosted parser's tree, in the same format. Runs on a thread
/// with a large stack: the parser recurses once per precedence level.
fn zxx_tree(src: &str, kind: &'static str) -> String {
    let src = src.to_string();
    std::thread::Builder::new()
        .stack_size(1 << 30)
        .spawn(move || {
            let dir = root().join("selfhost");
            let read = move |p: &str| match p {
                "main.zxx" => Some(DRIVER.to_string()),
                other => std::fs::read_to_string(dir.join(other)).ok(),
            };
            let mut prog = Program::load("main.zxx", &read, move |it| {
                it.limits.steps = u64::MAX;
                it.limits.depth = 100_000;
                it.limits.time = std::time::Duration::from_secs(600);
                it.set_global("SOURCE", Value::str(&src));
                it.set_global("KIND", Value::str(kind));
            })
            .expect("the self-hosted parser loads");
            if let Err(e) = prog.run_main() {
                panic!("the self-hosted parser crashed: {e}\n{}", prog.output());
            }
            prog.output()
        })
        .unwrap()
        .join()
        .unwrap()
}

fn sources() -> Vec<PathBuf> {
    let mut out = vec![];
    let mut stack = vec![root().join("crates/zsharpend/tests/compat"), root().join("examples"), root().join("selfhost"), root().join("crates/zap")];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| ["zxx", "zsp", "zsx", "zs"].contains(&x.to_str().unwrap_or(""))) {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

fn first_difference(want: &str, got: &str) -> String {
    let at = want.bytes().zip(got.bytes()).position(|(a, b)| a != b).unwrap_or(want.len().min(got.len()));
    let from = at.saturating_sub(60);
    let window = |s: &str| s.get(from..(at + 60).min(s.len())).unwrap_or("").to_string();
    format!("at byte {at}\n  rust: …{}…\n  zxx:  …{}…", window(want), window(got))
}

#[test]
fn self_hosted_parser_matches_the_rust_parser() {
    let files = sources();
    assert!(files.iter().any(|f| f.ends_with("selfhost/parser.zxx")), "the parser should parse itself");
    let mut diffs = vec![];
    for f in &files {
        let src = std::fs::read_to_string(f).unwrap();
        let (kind, name) = kind_of(&f.to_string_lossy());
        let (want, got) = (rust_tree(&src, kind), zxx_tree(&src, name));
        if want != got {
            diffs.push(format!("{}: {}", f.display(), first_difference(&want, &got)));
        }
    }
    assert!(diffs.is_empty(), "{}", diffs.join("\n"));
}

#[test]
fn self_hosted_parser_handles_every_construct_and_error() {
    let cases: &[(&str, &str)] = &[
        ("zxx", "@twice\n@log(1)\nfn f(I64 x, y: list<int> = [], z = 2) -> int? { return x }\nI64 Sq(I64 x) { return x * x }\nU0 Hi() { \"hi\\n\"; }\n"),
        ("zxx", "enum S { A, B(float, y), C(x: int) }\ntrait T { fn a(self) -> int\n fn b(self) { return 1 } }\nimpl T for S { fn a(self) { return 2 } }\nfrom m import a, b as c\nimport nd as np\nimport \"x.zxx\"\n"),
        ("zxx", "fn Main() {\n    n := 1\n    t: map<text, list<int>>= {}\n    let (a, b) = 1, 2\n    a, b = b, a\n    let mut c: int = 3\n    for (k, v) in items(m) { continue }\n    for i, x in xs { break }\n    loop { break }\n    switch n { case 1, 2...4: \"x\"; default: \"y\", 1; }\n    Hello\n    xs[1:2:3] = xs[::2]\n    y = xs[a, b:][-1]?.z?\n}\n"),
        ("zxx", "fn Main() {\n    let f = |a, b: int| a + b\n    let g = || { return 1 }\n    let h = fn(x) -> int { return x }\n    Printl([x * x for x in xs if x > 1], {k: v for (k, v) in m}, {a: 1, \"b\": 2}, (1, 2), (), x not in y, -2 ** 3 @ m)\n    let r = match v { 0 => \"z\", 1 | 2 => { \"s\" }, Some(x) if x > 3 => x, _ => null }\n    let s = Shape::Circle(1) ?? P { x: 1, y: 2 }\n    let t = c ? a : b |> f(1) |> g\n    let u = x.is(list<int>) and y.is(int?) or not z.is((int, text))\n    f(a, axis=0, b=[1])\n    \"${a + 1} and ${ {k: 1}.k }\"\n    xs\n        .map(f)\n        |> sum()\n}\n"),
        ("program", "func Main()\n{\n    int i = 0\n    string s = \"r\"\n    global int x = 12\n    on_thing(1)\n}\non load \"f\" (a, b) { Print(a) }\nstruct P { x: float, y }\nimpl P { func len(self) -> float { return 0 } }\nextern func host(a)\nconst K = #ff8800\n"),
        ("header", "func area(s: Size) -> int\nstruct Size { w: int, h: int }\nconst K = 1\nimport \"other.zsx\"\n"),
        ("zxx", "fn Main() {\n    let x = (1 + 2\n}\n"),
        ("zxx", "fn Main() {\n    let = 1\n}\n"),
        ("zxx", "fn Main() {\n    1 = 2\n}\n"),
        ("zxx", "@d\nlet x = 1\n"),
        ("zxx", "fn f()\n"),
        ("zxx", "fn Main() {\n    try { x } \n    y\n}\n"),
        ("zxx", "fn Main() {\n    switch x { \"a\"; }\n}\n"),
        ("zxx", "fn Main() {\n    \"${ 1 + }\"\n}\n"),
        ("zxx", "fn Main() {\n    \"${ 1 2 }\"\n}\n"),
        ("zxx", "fn Main() {\n    x.\n}\n"),
        ("zxx", "fn Main() {\n    3::A\n}\n"),
        ("zxx", "fn Main() {\n    xs[]\n}\n"),
        ("zxx", "import \"a${b}\"\n"),
        ("zxx", "const K\n"),
        ("zxx", "global x\n"),
        ("zxx", "fn Main() {\n    x = #11223344 y\n}\n"),
        ("zxx", "fn Main() {\n    x = 2.0 y\n}\n"),
        ("header", "func f() { return 1 }\n"),
        ("header", "Print(1)\n"),
        ("program", "extern func f() { }\n"),
        ("program", "kernel k() { }\n"),
        ("program", "fn x() {}\n"),
        ("zxx", "fn Main() {\n    \"open\n}\n"),
    ];
    for (kind, src) in cases {
        let k = match *kind {
            "zxx" => Kind::Zxx,
            "header" => Kind::Header,
            _ => Kind::Program,
        };
        assert_eq!(rust_tree(src, k), zxx_tree(src, kind), "{kind} source: {src:?}");
    }
}

