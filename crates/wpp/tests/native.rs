//! wpp's machine code must print exactly what Whetstone prints.
#![cfg(all(target_arch = "x86_64", target_os = "linux"))]

use std::path::{Path, PathBuf};
use std::process::Command;

fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wpp-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join(format!("{name}.wtf")), format!("[project]\nname = \"{name}\"\n")).unwrap();
    std::fs::write(dir.join("release.cps"), "[target]\narch = \"x86_64\"\nos = \"linux\"\n").unwrap();
    for (f, src) in files {
        std::fs::write(dir.join(f), src).unwrap();
    }
    dir
}

fn whetstone(dir: &Path) -> (String, bool) {
    let p = whetstone::Project::open(dir).unwrap();
    let b = p.compile().unwrap();
    match b.bundle.run(&whetstone::RunOptions::default()) {
        Ok(p) => (p.output(), true),
        Err(e) => (e.0.map(|p| p.output()).unwrap_or_default(), false),
    }
}

fn native(dir: &Path) -> (String, String, bool) {
    let built = wpp::build(dir, &dir.join("release.cps"), None).unwrap();
    assert!(built.file.ends_with("build/".to_string() + &built.file.file_name().unwrap().to_string_lossy()));
    let out = Command::new(&built.file).output().unwrap();
    (String::from_utf8(out.stdout).unwrap(), String::from_utf8(out.stderr).unwrap(), out.status.success())
}

const MAIN: &str = r#"#include "util.zxx"
let calls = 0
const LIMIT = 2
fn Hit() {
    calls += 1
    Printl("hit", calls)
}
void:Hit:[calls >= LIMIT]

fn Fib(n) {
    if n < 2 { return n }
    return Fib(n - 1) + Fib(n - 2)
}

fn Name(b: bool) -> str {
    return b ? "yes" : "no"
}

fn Main() {
    for i in 0..5 { Hit() }
    Printl("done", calls)
    Printl(Fib(20), Twice(-7), -7 / 2, -7 % 2, 2 ** 10, Name(1 < 2), "a" == "a", 3 > 4 || 1 == 1)
    "%d items, %x hex, %s, %c%%\n", 3, 255, "ok", 65;
    let x = 10
    while x > 0 {
        x -= 3
        if x == 4 { continue }
        print(x, "")
    }
    println()
    for n in 0..=13 {
        switch n {
            case 0: "zero ";
            case 1...5: "small ";
            case 6, 7: "lucky ";
            default: "big ";
        }
    }
    "\nint ${x} done\n";
    canv("size", 6, 2)
    canv("put", 1, 0, "ab★\ncd")
    canv("put", 4, 1, "xyz")
    canv("put", -1, 0, "Q!")
    canv("show")
    canv("clear")
    canv("put", 0, 1, "§")
    canv("show")
    Printl(canv("width") * canv("height"))
}
"#;

#[test]
fn same_output_as_whetstone() {
    let dir = project("parity", &[("src/main.zxx", MAIN), ("src/util.zxx", "fn Twice(n) { return n * 2 }\n")]);
    let (want, ok) = whetstone(&dir);
    assert!(ok);
    let (got, err, ok) = native(&dir);
    assert!(ok, "{err}");
    assert_eq!(got, want);
}

#[test]
fn runtime_errors_stop_the_program() {
    for (src, msg) in [
        ("fn Main() {\n let x = 9223372036854775807\n Printl(x + 1)\n}\n", "number too large"),
        ("fn Main() {\n let z = 0\n Printl(5 / z)\n}\n", "division by zero"),
        ("fn F() { Printl(\"f\") }\nfn Main() {\n F()\n void:F:[true]\n}\n", "has already run"),
    ] {
        let dir = project("errors", &[("src/main.zxx", src)]);
        let (_, ok) = whetstone(&dir);
        assert!(!ok);
        let (_, err, ok) = native(&dir);
        assert!(!ok && err.contains(msg), "{err}");
    }
}

#[test]
fn unsupported_code_is_refused_by_line() {
    let dir = project("refuse", &[("src/main.zxx", "fn Main() {\n let xs = [1, 2]\n Printl(xs)\n}\n")]);
    let e = wpp::build(&dir, &dir.join("release.cps"), None).err().unwrap();
    assert!(e.contains("src/main.zxx:2") && e.contains("lists"), "{e}");
}

#[test]
fn cps_is_checked() {
    assert!(wpp::parse_cps("[target]\narch = \"arm64\"\n", "x.cps").unwrap_err().contains("arch"));
    assert!(wpp::parse_cps("[output]\nfile = \"a.exe\"\n", "x.cps").unwrap_err().contains(".zzz"));
    assert!(wpp::parse_cps("colour = 1\n", "x.cps").is_err());
    assert!(wpp::parse_cps("", "x.cps").unwrap().checks.overflow);
}
