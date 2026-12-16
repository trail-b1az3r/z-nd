//! The package registry: publishing, version resolution, the lockfile,
//! yanking and integrity checks.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use zap::registry::Registry;
use zap::*;

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("zap-reg-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A library package `name` at `version` with `deps` (name → requirement
/// in `reg`) whose `src/lib.zxx` is `body`.
fn lib(root: &Path, name: &str, version: &str, deps: &[(&str, &str)], reg: &Path, body: &str) -> PathBuf {
    let d = root.join(format!("{name}-{version}"));
    create(&d, name, "lib").unwrap();
    let mut m = Manifest::read(&d).unwrap();
    m.version = version.into();
    m.dependencies = deps.iter().map(|(n, r)| (n.to_string(), Dependency::Path(r.to_string()))).collect();
    m.write(&d).unwrap();
    std::fs::write(d.join("src/lib.zxx"), body).unwrap();
    let _ = reg;
    d
}

fn app(root: &Path, folder: &str, deps: &[(&str, &str)], reg: &Path) -> (PathBuf, Manifest) {
    let d = root.join(folder);
    let _ = std::fs::remove_dir_all(&d);
    create(&d, "app", "app").unwrap();
    let mut m = Manifest::read(&d).unwrap();
    m.dependencies = deps.iter().map(|(n, r)| (n.to_string(), Dependency::Registry { version: r.to_string(), registry: Some(reg.display().to_string()) })).collect();
    m.write(&d).unwrap();
    (d, m)
}

fn versions(deps: &BTreeMap<String, Resolved>) -> Vec<String> {
    deps.values().map(|r| format!("{}@{}", r.name, r.version)).collect()
}

#[test]
fn registry_end_to_end() {
    let root = scratch("e2e");
    // the cache is the only global; keep it inside this test's folder
    std::env::set_var("ZAP_CACHE", root.join("cache"));
    let regdir = root.join("registry");
    let reg = Registry { root: regdir.clone() };

    // publishing, and published versions never changing
    for (v, body) in [("1.0.0", "fn twice(x) {\n    return x * 2\n}\n"), ("1.1.0", "fn twice(x) {\n    return x + x\n}\n"), ("2.0.0", "fn twice(x) {\n    return [x, x]\n}\n")] {
        reg.publish(&lib(&root, "vecs", v, &[], &regdir, body)).unwrap();
    }
    let again = reg.publish(&root.join("vecs-1.1.0")).unwrap_err();
    assert!(again.contains("already published"), "{again}");
    reg.publish(&lib(&root, "geo", "0.3.0", &[("vecs", "^1.0")], &regdir, "import vecs\nfn area(w, h) {\n    return vecs.twice(w) * h\n}\n")).unwrap();

    // a folder dependency can't be published
    let local = lib(&root, "local", "0.1.0", &[], &regdir, "fn f() {\n    return 1\n}\n");
    let mut bad = Manifest::read(&local).unwrap();
    bad.dependencies.insert("geo".into(), Dependency::Path("../geo-0.3.0".into()));
    bad.write(&local).unwrap();
    assert!(reg.publish(&local).unwrap_err().contains("is the folder"));

    // resolution: transitive, newest matching
    let (dir, m) = app(&root, "app", &[("geo", "^0.3")], &regdir);
    let deps = resolve_with(&dir, &m, None).unwrap();
    assert_eq!(versions(&deps), ["geo@0.3.0", "vecs@1.1.0"]);
    lock_for(&dir, &deps).unwrap().write(&dir).unwrap();
    let lock = Lockfile::read(&dir).unwrap().unwrap();
    assert!(lock.packages.iter().all(|p| p.source == "registry" && p.path.is_empty() && p.hash.starts_with("sha256:")));

    // a newer match is published: the lock keeps 1.1.0, an update moves on
    reg.publish(&lib(&root, "vecs", "1.2.0", &[], &regdir, "fn twice(x) {\n    return 2 * x\n}\n")).unwrap();
    assert_eq!(versions(&resolve(&dir, &m).unwrap()), ["geo@0.3.0", "vecs@1.1.0"]);
    assert_eq!(versions(&resolve_with(&dir, &m, None).unwrap()), ["geo@0.3.0", "vecs@1.2.0"]);

    // yanking hides a version from new resolutions, not from a lock
    reg.yank("vecs", "1.2.0", true).unwrap();
    assert_eq!(versions(&resolve_with(&dir, &m, None).unwrap()), ["geo@0.3.0", "vecs@1.1.0"]);
    let locked12 = Lockfile {
        lockfile: 1,
        packages: lock.packages.iter().cloned().map(|mut p| {
            if p.name == "vecs" {
                p.version = "1.2.0".into();
            }
            p
        }).collect(),
    };
    assert_eq!(versions(&resolve_with(&dir, &m, Some(&locked12)).unwrap()), ["geo@0.3.0", "vecs@1.2.0"]);
    reg.yank("vecs", "1.2.0", false).unwrap();

    // the program runs with what was resolved
    std::fs::write(dir.join("src/main.zxx"), "import geo\nfn Main() {\n    Printl(geo.area(3, 4))\n}\n").unwrap();
    let deps = resolve(&dir, &m).unwrap();
    let b = whetstone_project(&dir, &m, &deps).unwrap().compile().unwrap();
    let out = b.bundle.run(&whetstone::RunOptions::default()).map_err(|e| e.1).unwrap().output();
    assert_eq!(out, "24\n");

    // conflicting requirements are an error that names both sides
    let (dir2, m2) = app(&root, "app2", &[("geo", "^0.3"), ("vecs", "^2.0")], &regdir);
    let e = resolve_with(&dir2, &m2, None).unwrap_err();
    assert!(e.contains("conflicting versions of vecs") || e.contains("no version of vecs"), "{e}");
    let (dir3, m3) = app(&root, "app3", &[("vecs", "^3")], &regdir);
    assert!(resolve_with(&dir3, &m3, None).unwrap_err().contains("no version of vecs matches ^3"));

    // a tampered archive is refused, even with a warm cache gone
    let _ = std::fs::remove_dir_all(root.join("cache"));
    let zpk = regdir.join("packages/vecs/vecs-1.1.0.zpk");
    let bytes = std::fs::read(&zpk).unwrap();
    let text = String::from_utf8_lossy(&bytes).replace("x + x", "x - x");
    std::fs::write(&zpk, text.as_bytes()).unwrap();
    let e = resolve(&dir, &m).unwrap_err();
    assert!(e.contains("don't match the published hash"), "{e}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn version_strings_in_zap_json_are_registry_dependencies() {
    let m = Manifest::parse(r#"{ "name": "a", "dependencies": { "geo": "^1.2", "vecs": "../vecs", "x": { "version": "~0.4", "registry": "../reg" }, "y": { "path": "y" } } }"#, "test").unwrap();
    let kinds: Vec<String> = m
        .dependencies
        .iter()
        .map(|(n, d)| match d.source() {
            Source::Path(p) => format!("{n}: folder {p}"),
            Source::Registry { req, registry } => format!("{n}: {req} from {}", registry.unwrap_or("default")),
        })
        .collect();
    assert_eq!(kinds, ["geo: ^1.2 from default", "vecs: folder ../vecs", "x: ~0.4 from ../reg", "y: folder y"]);
    assert!(Manifest::parse(r#"{ "name": "a", "dependencies": { "geo": { "version": "^x" } } }"#, "t").unwrap_err().contains("version requirement"));
}
