//! Stage 6 of the native-language roadmap: the standard library's names
//! are a stable API. Every name in docs/stdlib-api.txt must keep existing;
//! a new name has to be added to that file on purpose, so the API only
//! grows when someone means it to.
//!
//! After adding a name: `ZSHARPEND_API_WRITE=1 cargo test -p whetstone --test stdlib_api`.

use std::collections::BTreeSet;
use std::path::Path;

use zsharpend::value::Value;
use zsharpend::Interp;

fn names_in(prefix: &str, v: &Value, out: &mut BTreeSet<String>) {
    out.insert(prefix.to_string());
    if let Value::Map(m) = v {
        for (k, v) in m.borrow().iter() {
            if prefix.matches('.').count() < 1 {
                names_in(&format!("{prefix}.{k}"), v, out);
            } else {
                out.insert(format!("{prefix}.{k}"));
            }
        }
    }
}

fn section(title: &str, it: &Interp, extra: Vec<(String, Value)>, skip: &BTreeSet<String>) -> Vec<String> {
    let mut names = BTreeSet::new();
    for (k, v) in it.globals.borrow().vars.iter() {
        names_in(k, v, &mut names);
    }
    for (k, v) in &extra {
        names_in(k, v, &mut names);
    }
    let mut lines = vec![format!("[{title}]")];
    lines.extend(names.into_iter().filter(|n| !skip.contains(n)));
    lines
}

fn current() -> Vec<String> {
    let base = Interp::new();
    let mut base_names = BTreeSet::new();
    for (k, v) in base.globals.borrow().vars.iter() {
        names_in(k, v, &mut base_names);
    }
    let mut lines = section("core", &base, vec![], &BTreeSet::new());
    for ext in whetstone::extenders() {
        let mut it = Interp::new();
        ext.install(&mut it);
        let modules = ext.modules(&mut it);
        lines.push(String::new());
        lines.extend(section(&format!("extender {}", ext.name()), &it, modules, &base_names));
    }
    lines
}

#[test]
fn the_standard_library_keeps_its_names() {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/stdlib-api.txt");
    let now = current();
    let header = "# Zsharpend standard library: every name a program can rely on.\n# Checked by crates/whetstone/tests/stdlib_api.rs. Names are never removed\n# from this list; new ones are added on purpose.\n";
    if std::env::var_os("ZSHARPEND_API_WRITE").is_some() {
        std::fs::write(&file, format!("{header}\n{}\n", now.join("\n"))).unwrap();
        return;
    }
    let text = std::fs::read_to_string(&file).expect("docs/stdlib-api.txt");
    let listed: Vec<&str> = text.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()).collect();
    let mut section = "";
    let (mut gone, mut new) = (vec![], vec![]);
    let key = |s: &str, n: &str| format!("{s} {n}");
    let have: BTreeSet<String> = {
        let mut s = "";
        now.iter().filter(|l| !l.is_empty()).filter_map(|l| if l.starts_with('[') { s = l; None } else { Some(key(s, l)) }).collect()
    };
    let mut seen = BTreeSet::new();
    for l in &listed {
        if l.starts_with('[') {
            section = l;
            continue;
        }
        let k = key(section, l);
        if !have.contains(&k) {
            gone.push(k.clone());
        }
        seen.insert(k);
    }
    for k in &have {
        if !seen.contains(k) {
            new.push(k.clone());
        }
    }
    assert!(gone.is_empty(), "these standard library names disappeared (they're part of the stable API):\n{}", gone.join("\n"));
    assert!(new.is_empty(), "new standard library names; add them to docs/stdlib-api.txt on purpose (ZSHARPEND_API_WRITE=1):\n{}", new.join("\n"));
}
