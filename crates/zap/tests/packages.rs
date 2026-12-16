//! Dependency resolution, the lockfile, and running a project with
//! dependencies through Whetstone.

use std::path::{Path, PathBuf};
use zap::*;

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("zap-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn package(root: &Path, name: &str, deps: &[(&str, &str)], body: &str) -> PathBuf {
    let d = root.join(name);
    create(&d, name, "lib").unwrap();
    let mut m = Manifest::read(&d).unwrap();
    for (n, p) in deps {
        m.dependencies.insert(n.to_string(), Dependency::Path(p.to_string()));
    }
    m.write(&d).unwrap();
    std::fs::write(d.join("src/lib.zxx"), body).unwrap();
    d
}

#[test]
fn resolves_transitive_dependencies_into_a_stable_lock() {
    let root = scratch("chain");
    package(&root, "vecs", &[], "fn twice(x) {\n    return x * 2\n}\n");
    package(&root, "geo", &[("vecs", "../vecs")], "import vecs\nfn area(w, h) {\n    return vecs.twice(w) * h\n}\n");
    let app = root.join("app");
    create(&app, "app", "app").unwrap();
    let mut m = Manifest::read(&app).unwrap();
    m.dependencies.insert("geo".into(), Dependency::Path("../geo".into()));
    m.write(&app).unwrap();
    std::fs::write(app.join("src/main.zxx"), "import geo\nfn Main() {\n    Printl(geo.area(3, 4))\n}\n").unwrap();

    let deps = resolve(&app, &m).unwrap();
    assert_eq!(deps.keys().cloned().collect::<Vec<_>>(), ["geo", "vecs"]);
    let a = lock_for(&app, &deps).unwrap().to_text();
    let b = lock_for(&app, &resolve(&app, &m).unwrap()).unwrap().to_text();
    assert_eq!(a, b, "the same packages give the same lock");
    assert!(a.contains("\"path\": \"../vecs\""), "{a}");

    // a changed file changes the hash
    std::fs::write(root.join("vecs/src/extra.zxx"), "fn one() {\n    return 1\n}\n").unwrap();
    let fresh = lock_for(&app, &resolve(&app, &m).unwrap()).unwrap();
    let old: Lockfile = serde_json::from_str(&a).unwrap();
    assert_eq!(lock_drift(&old, &fresh), (vec![], vec!["vecs".to_string()]));

    // and it runs, dependencies imported by name
    let p = whetstone_project(&app, &m, &deps).unwrap();
    let build = p.compile().unwrap();
    assert!(build.ok(), "{:?}", build.diagnostics.iter().map(|d| d.to_string()).collect::<Vec<_>>());
    let prog = build.bundle.run(&Default::default()).map_err(|e| e.1).unwrap();
    assert_eq!(prog.output().trim(), "24");
}

#[test]
fn cycles_and_clashes_are_errors() {
    let root = scratch("cycle");
    package(&root, "a", &[("b", "../b")], "fn f() {\n    return 1\n}\n");
    package(&root, "b", &[("a", "../a")], "fn g() {\n    return 2\n}\n");
    let m = Manifest::read(&root.join("a")).unwrap();
    let e = resolve(&root.join("a"), &m).unwrap_err();
    assert!(e.contains("points back") || e.contains("cycle"), "{e}");

    let app = root.join("app");
    create(&app, "app", "app").unwrap();
    let mut m = Manifest::read(&app).unwrap();
    m.dependencies.insert("a".into(), Dependency::Path("../a".into()));
    let e = resolve(&app, &m).unwrap_err();
    assert!(e.contains("dependency cycle: app → a → b → a"), "{e}");

    // the folder's own name must match the dependency name
    package(&root, "c", &[], "fn h() {\n    return 3\n}\n");
    let mut m = Manifest::read(&app).unwrap();
    m.dependencies.insert("d".into(), Dependency::Path("../c".into()));
    let e = resolve(&app, &m).unwrap_err();
    assert!(e.contains("holds the package c"), "{e}");

    // a missing folder
    let mut m = Manifest::read(&app).unwrap();
    m.dependencies.insert("gone".into(), Dependency::Path("../gone".into()));
    let e = resolve(&app, &m).unwrap_err();
    assert!(e.contains("no folder ../gone"), "{e}");
}

#[test]
fn templates_make_packages_that_pass_their_tests() {
    let root = scratch("templates");
    for (t, _) in TEMPLATES {
        let d = root.join(format!("p{t}"));
        let m = create(&d, &format!("p{t}"), t).unwrap();
        let deps = resolve(&d, &m).unwrap();
        let mut p = whetstone_project(&d, &m, &deps).unwrap();
        assert!(p.compile().unwrap().ok(), "{t} template doesn't compile");
        if d.join("tests/main_test.zxx").exists() {
            p.wtf.project.entry = "tests/main_test.zxx".into();
            let out = p.compile().unwrap().bundle.run(&Default::default()).map_err(|e| e.1).unwrap().output();
            assert_eq!(out.trim(), "ok", "{t} template's test");
        }
    }
    assert!(create(&root.join("pzz"), "pzz", "nope").is_err());
    assert!(create(&root.join("papp"), "papp", "app").is_err(), "won't overwrite a package");
}
