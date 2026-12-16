//! Stage 7 of the native-language roadmap: the first piece of Zsharpend
//! written in Zsharpend. selfhost/lexer.zxx must turn every program the
//! project has (the test programs, the examples, ZAP's templates and the
//! self-hosted lexer itself) into exactly the tokens the Rust lexer makes,
//! and fail the same way on broken input.

use std::path::{Path, PathBuf};

use zsharpend::lexer::{lex, StrPart, Tok};
use zsharpend::value::Value;
use zsharpend::Program;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\n', "\\n")
}

/// The Rust lexer's tokens, one per line.
fn rust_tokens(src: &str) -> String {
    match lex(src) {
        Err(e) => format!("ERROR {e}\n"),
        Ok(toks) => {
            let mut out = String::new();
            for t in toks {
                let body = match &t.tok {
                    Tok::Int(i) => format!("int {i}"),
                    Tok::Float(x) => format!("float {}", Value::Float(*x)),
                    Tok::Color(c) => format!("color {c}"),
                    Tok::Ident(s) => format!("ident {s}"),
                    Tok::Op(o) => format!("op {o}"),
                    Tok::Newline => "newline".into(),
                    Tok::Eof => "eof".into(),
                    Tok::Str(parts) => {
                        let ps: Vec<String> = parts
                            .iter()
                            .map(|p| match p {
                                StrPart::Lit(l) => format!("L[{}]", esc(l)),
                                StrPart::Expr(e, line) => format!("E{line}[{}]", esc(e)),
                            })
                            .collect();
                        format!("str {}", ps.join(" "))
                    }
                };
                out.push_str(&format!("{}:{} {body}\n", t.line, t.col));
            }
            out
        }
    }
}

const DRIVER: &str = r#"
import "lexer.zxx"

fn esc(s) { return s.replace("\\", "\\\\").replace("\n", "\\n") }

fn Main() {
    let r = lex(SOURCE)
    if is_err(r) {
        Printl("ERROR " + r.error)
        return
    }
    for t in unwrap(r) {
        var body = t.kind
        if t.kind == "str" {
            var ps = []
            for p in t.value {
                if has(p, "lit") { ps.push("L[" + esc(p.lit) + "]") } else { ps.push("E${p.line}[" + esc(p.expr) + "]") }
            }
            body = "str " + join(ps, " ")
        } elif t.kind != "newline" and t.kind != "eof" {
            body = t.kind + " " + str(t.value)
        }
        Printl("${t.line}:${t.col} " + body)
    }
}
"#;

/// The self-hosted lexer's tokens, in the same format.
fn zxx_tokens(src: &str) -> String {
    let lexer = std::fs::read_to_string(root().join("selfhost/lexer.zxx")).unwrap();
    let read = move |p: &str| match p {
        "main.zxx" => Some(DRIVER.to_string()),
        "lexer.zxx" => Some(lexer.clone()),
        _ => None,
    };
    let src = src.to_string();
    let mut prog = Program::load("main.zxx", &read, move |it| {
        it.limits.steps = u64::MAX;
        it.limits.time = std::time::Duration::from_secs(600);
        it.set_global("SOURCE", Value::str(&src));
    })
    .expect("the self-hosted lexer loads");
    if let Err(e) = prog.run_main() {
        panic!("the self-hosted lexer crashed: {e}\n{}", prog.output());
    }
    prog.output()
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

#[test]
fn self_hosted_lexer_matches_the_rust_lexer() {
    let files = sources();
    assert!(files.len() > 10, "found only {} programs", files.len());
    let mut diffs = vec![];
    for f in &files {
        let src = std::fs::read_to_string(f).unwrap();
        let (want, got) = (rust_tokens(&src), zxx_tokens(&src));
        if want != got {
            let line = want.lines().zip(got.lines()).position(|(a, b)| a != b).unwrap_or(0);
            diffs.push(format!(
                "{}: first difference at token {line}\n  rust: {:?}\n  zxx:  {:?}",
                f.display(),
                want.lines().nth(line),
                got.lines().nth(line)
            ));
        }
    }
    assert!(diffs.is_empty(), "{}", diffs.join("\n"));
}

#[test]
fn self_hosted_lexer_handles_every_token_kind() {
    let cases = [
        "int x = 0x1F + 2.5 // c\nlet s = \"a${x}b\" #f80",
        "x := 1_000 + 3e5 + 2f + 0XfF; y ..= z ... |> => -> ?? ?. :: **",
        "/* multi\nline */ #include \"a\" #11223344 #abcdef",
        "'q\\'s' \"\\x41\\u{42}\\e\\0\\$\\n\" \"${ {a: 1}.a } and ${b}\"",
        "héllo wörld _x1",
        "\"open",
        "\"line\nbreak\"",
        "/* never closed",
        "#12345",
        "a ` b",
        "\"\\u{zz}\"",
        "\"${ never\"",
    ];
    for src in cases {
        assert_eq!(rust_tokens(src), zxx_tokens(src), "source: {src:?}");
    }
}
