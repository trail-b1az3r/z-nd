//! The bytecode VM must behave exactly like the tree walker: every
//! compatibility fixture, and the programs below, run on both engines and
//! must print the same output (or fail with the same error).

use std::path::{Path, PathBuf};

use zsharpend::Program;

fn compat() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/compat")
}

/// Output or error, and (functions compiled, functions declined).
fn run_with(read: &dyn Fn(&str) -> Option<String>, entry: &str, vm: bool) -> (Result<String, String>, (usize, usize)) {
    let mut prog = match Program::load(entry, read, |it| it.vm = vm) {
        Ok(p) => p,
        Err(e) => return (Err(e), (0, 0)),
    };
    let r = prog.run_main().map(|_| prog.output());
    let r = match r {
        Ok(o) => Ok(o),
        Err(e) => Err(format!("{}{e}", prog.output())),
    };
    (r, prog.interp.vm_stats)
}

fn source(code: &'static str) -> impl Fn(&str) -> Option<String> {
    move |p: &str| (p == "main.zxx").then(|| code.to_string())
}

#[test]
fn compatibility_fixtures_match_on_both_engines() {
    let root = compat();
    let read = move |p: &str| std::fs::read_to_string(root.join(p)).ok();
    let mut names: Vec<String> = std::fs::read_dir(compat())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| (n.ends_with(".zsp") || n.ends_with(".zxx")) && !n.starts_with('_'))
        .collect();
    names.sort();
    let mut compiled = 0;
    let mut diffs = vec![];
    for n in &names {
        let (tree, _) = run_with(&read, n, false);
        let (vm, stats) = run_with(&read, n, true);
        compiled += stats.0;
        if tree != vm {
            diffs.push(format!("{n}:\n  tree walker: {tree:?}\n  vm:          {vm:?}"));
        }
    }
    assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    assert!(compiled > 10, "the VM compiled only {compiled} functions across the fixtures");
}

const PROGRAMS: &[&str] = &[
    // loops, break/continue, compound assignment, ranges
    r#"
fn sum_odd(n) {
    var total = 0
    for i in 0..n {
        if i % 2 == 0 { continue }
        if i > 15 { break }
        total += i
    }
    return total
}
fn Main() {
    Printl(sum_odd(100))
    var k = 0
    while true {
        k += 3
        if k > 20 { break }
    }
    Printl(k)
    for i, x in ["a", "b"] { Printl(i, x) }
    for c in "hey" { Printl(c) }
    for i in 3 { Printl(i) }
}
"#,
    // recursion, defaults, strings, lists, maps, slices
    r#"
fn fib(n) {
    return n < 2 ? n : fib(n - 1) + fib(n - 2)
}
fn greet(who, punct = "!") {
    return "hi ${who}${punct}"
}
fn Main() {
    Printl(fib(15))
    Printl(greet("a"), greet("b", "?"))
    var xs = [5, 3, 9]
    xs[1] = 7
    xs[0] += 1
    xs.push(2)
    Printl(xs, len(xs), xs[1:3], xs[-1])
    var m = {a: 1}
    m.b = 2
    m["c"] = 3
    Printl(m, m.a + m["b"])
    let s = null
    Printl(s ?? "none", s?.x, true && 0, false || "x")
}
"#,
    // throw/try, destructuring, the ? operator, globals, nested calls
    r#"
var COUNT = 0
fn bump() {
    COUNT += 1
    fresh = COUNT * 10
    return fresh
}
fn risky(x) {
    if x > 2 { throw "too big: ${x}" }
    return x
}
fn safe(x) {
    try {
        return risky(x)
    } catch e {
        return "caught ${e}"
    }
}
fn first(r) {
    let v = r?
    return v + 1
}
fn Main() {
    Printl(bump(), bump(), COUNT)
    Printl(safe(1), safe(5))
    let (a, b) = [1, 2]
    Printl(a, b)
    Printl(first(Ok(4)), first(Err("no")), first(null))
    for i in 0..3 {
        try {
            if i == 1 { throw "skip" }
            Printl("ok", i)
        } catch e {
            Printl("err", e)
        }
    }
}
"#,
    // errors surface the same way
    r#"
fn bad() {
    return missing + 1
}
fn Main() {
    Printl("before")
    bad()
}
"#,
];

#[test]
fn programs_match_on_both_engines() {
    for (i, code) in PROGRAMS.iter().enumerate() {
        let read = source(code);
        let (tree, _) = run_with(&read, "main.zxx", false);
        let (vm, stats) = run_with(&read, "main.zxx", true);
        assert_eq!(tree, vm, "program {i}");
        assert!(stats.0 >= 1, "program {i}: the VM compiled nothing");
    }
}

#[test]
fn the_vm_declines_nothing() {
    // Functions slot mode can't express compile in scoped mode instead.
    let code = "fn adder(n) {\n    return fn(x) { return x + n }\n}\nfn Main() {\n    let f = adder(2)\n    Printl(f(3))\n}\n";
    let read = source(code);
    let (tree, _) = run_with(&read, "main.zxx", false);
    let (vm, stats) = run_with(&read, "main.zxx", true);
    assert_eq!(tree, vm);
    assert_eq!(stats.1, 0, "nothing should be left to the tree walker: {stats:?}");
    // …across every fixture and program too
    let root = compat();
    let read = move |p: &str| std::fs::read_to_string(root.join(p)).ok();
    for n in std::fs::read_dir(compat()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()) {
        if (n.ends_with(".zsp") || n.ends_with(".zxx")) && !n.starts_with('_') {
            let (_, stats) = run_with(&read, &n, true);
            assert_eq!(stats.1, 0, "{n}: {stats:?}");
        }
    }
    for (i, code) in PROGRAMS.iter().chain(SCOPED.iter()).enumerate() {
        let (_, stats) = run_with(&source(code), "main.zxx", true);
        assert_eq!(stats.1, 0, "program {i}: {stats:?}");
    }
}

/// Programs that need scoped mode: closures over loop variables and
/// blocks, shadowing, break/continue leaving try, switch and match, typed
/// and native declarations, keyword arguments, comprehensions.
const SCOPED: &[&str] = &[
    r#"
fn makers() {
    let fs = []
    for i in 0..3 {
        let j = i * 10
        fs.push(|| i + j)
    }
    var n = 0
    let counter = fn() { n += 1; return n }
    counter()
    counter()
    return [fs.map(|f| f()), n]
}
fn Main() {
    Printl(makers())
    let x = 1
    if true {
        let x = 2
        Printl(x)
    }
    Printl(x)
}
"#,
    r#"
fn scan(xs) {
    let out = []
    for x in xs {
        try {
            if x == 2 { continue }
            if x == 5 { break }
            if x == 3 { throw "three" }
            out.push(x)
        } catch e {
            out.push(e)
        }
    }
    var i = 0
    while i < 10 {
        i += 1
        switch i {
            case 2: continue;
            case 4: break;
            default: out.push(i);
        }
    }
    return out
}
fn Main() { Printl(scan([1, 2, 3, 4, 5, 6])) }
"#,
    r#"
enum Shape { Circle(r), Rect(w, h), Empty }
struct P { x: int }
fn area(s) {
    return match s {
        Circle(r) => r * r * 3,
        Rect(w, h) => w * h,
        _ => 0,
    }
}
fn box(w, h = 1, label = "box") { return "${label}:${w}x${h}" }
fn Main() {
    total := 0
    for s in [Shape::Circle(1), Rect(2, 3), Empty] {
        total += area(s)
        if total > 100 { break }
    }
    name: text = "n"
    let typed: list<int> = [1, 2]
    const K = 7
    Printl(total, name, typed, K, box(3, label="wide"), [x * x for x in typed if x > 1], P { x: 1 }.x)
    let a = 1
    let b = 2
    a, b = b, a
    Printl(a, b)
    "%d-%s\n", 4, "z";
    try { total = "x" } catch e { Printl(e) }
    try { K = 1 } catch e { Printl(e) }
}
"#,
    r#"
struct Item { name: text, price: float }
xs_global: list<int> = [1]
fn touch_global() { xs_global[0] = "g" }
fn Main() {
    xs: list<int> = [1, 2, 3]
    m: map<text, int> = { a: 1 }
    xs[1] += 1
    m.b = 2
    it := Item { name: "tea", price: 1 }
    Printl(xs, m, it)
    for t in [fn() { xs[0] = "x" }, fn() { m.d = "y" }, fn() { xs[0:1] = ["z"] }, fn() { it.name = 5 }, fn() { Item(5, 1) }, fn() { touch_global() }] {
        try { t() } catch e { Printl(e) }
    }
}
"#,
    r#"
fn find(xs, want) {
    for i, x in xs {
        let r = match x == want {
            true => i,
            _ => null,
        }
        if r != null { return r }
    }
    return -1
}
fn nested() {
    let out = []
    for i in 0..3 {
        for j in 0..3 {
            if j == 1 { continue }
            if i == 2 { break }
            out.push(fn() { return "${i}${j}" })
        }
    }
    return out.map(|f| f())
}
fn Main() { Printl(find([5, 6, 7], 7), find([1], 9), nested()) }
"#,
];

#[test]
fn scoped_programs_match_on_both_engines() {
    for (i, code) in SCOPED.iter().enumerate() {
        let read = source(code);
        let (tree, _) = run_with(&read, "main.zxx", false);
        let (vm, _) = run_with(&read, "main.zxx", true);
        assert!(tree.is_ok(), "program {i} failed in the tree walker: {tree:?}");
        assert_eq!(tree, vm, "program {i}");
    }
}
