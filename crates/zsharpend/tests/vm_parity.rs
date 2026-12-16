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
fn the_vm_declines_what_it_does_not_cover() {
    let code = "fn adder(n) {\n    return fn(x) { return x + n }\n}\nfn Main() {\n    let f = adder(2)\n    Printl(f(3))\n}\n";
    let read = source(code);
    let (tree, _) = run_with(&read, "main.zxx", false);
    let (vm, stats) = run_with(&read, "main.zxx", true);
    assert_eq!(tree, vm);
    assert!(stats.1 >= 1, "a closure should be left to the tree walker: {stats:?}");
}
