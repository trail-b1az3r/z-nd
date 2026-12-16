//! ZAP — the Zsharpend package and project tool.
//!
//! A ZAP project is a folder with a `zap.json`:
//!
//! ```json
//! {
//!   "name": "orbit",
//!   "version": "0.1.0",
//!   "entry": "src/main.zxx",
//!   "description": "",
//!   "host": "standalone",
//!   "extenders": ["nd"],
//!   "dependencies": { "geometry": "../geometry" }
//! }
//! ```
//!
//! Dependencies are local folders for now (each one a ZAP package, or a
//! Whetstone module with a `module.wtf`), resolved with their own
//! dependencies, checked for cycles and name clashes, and recorded with a
//! SHA-256 of their files in `zap.lock`. Programs `import geometry` as
//! they would an installed module. ZAP runs programs itself, through the
//! Whetstone library, so nothing else has to be installed.

pub mod sha256;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub const MANIFEST: &str = "zap.json";
pub const LOCK: &str = "zap.lock";
pub const LOCK_FORMAT: u32 = 1;

// ── Manifest ───────────────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default = "default_entry")]
    pub entry: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default = "default_host", skip_serializing_if = "is_standalone")]
    pub host: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extenders: Vec<String>,
    /// `"module"` for a library others import, `"app"` for a program.
    #[serde(default = "default_kind", skip_serializing_if = "is_app")]
    pub kind: String,
    #[serde(default)]
    pub dependencies: BTreeMap<String, Dependency>,
}

/// A dependency: a folder path (relative to the package that names it),
/// written as a string or as `{ "path": "..." }`.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(untagged)]
pub enum Dependency {
    Path(String),
    Table { path: String },
}

impl Dependency {
    pub fn path(&self) -> &str {
        match self {
            Dependency::Path(p) | Dependency::Table { path: p } => p,
        }
    }
}

fn default_version() -> String {
    "0.1.0".into()
}
fn default_entry() -> String {
    "src/main.zxx".into()
}
fn default_host() -> String {
    "standalone".into()
}
fn default_kind() -> String {
    "app".into()
}
fn is_standalone(h: &String) -> bool {
    h == "standalone"
}
fn is_app(k: &String) -> bool {
    k == "app"
}

/// Letters, digits, `-` and `_`, starting with a letter: a name a program
/// can `import`.
pub fn valid_name(s: &str) -> bool {
    let mut cs = s.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_alphabetic()) && s.len() <= 64 && cs.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn valid_version(v: &str) -> bool {
    let core = v.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

fn safe_relative(p: &str) -> bool {
    !p.is_empty() && !p.starts_with('/') && !p.split(['/', '\\']).any(|x| x == "..")
}

impl Manifest {
    pub fn parse(text: &str, origin: &str) -> Result<Manifest, String> {
        let m: Manifest = serde_json::from_str(text).map_err(|e| format!("{origin}: {e}"))?;
        m.validate().map_err(|e| format!("{origin}: {e}"))?;
        Ok(m)
    }

    pub fn read(dir: &Path) -> Result<Manifest, String> {
        let path = dir.join(MANIFEST);
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Manifest::parse(&text, &path.display().to_string())
    }

    pub fn validate(&self) -> Result<(), String> {
        if !valid_name(&self.name) {
            return Err(format!("\"{}\" isn't a package name (a letter, then letters, digits, - and _)", self.name));
        }
        if !valid_version(&self.version) {
            return Err(format!("version \"{}\" isn't MAJOR.MINOR.PATCH", self.version));
        }
        if !safe_relative(&self.entry) || !self.entry.ends_with(".zxx") {
            return Err(format!("entry \"{}\" must be a .zxx file inside the package", self.entry));
        }
        if self.host != "standalone" && self.host != "stonedgem" {
            return Err(format!("host \"{}\" isn't standalone or stonedgem", self.host));
        }
        if self.kind != "app" && self.kind != "module" {
            return Err(format!("kind \"{}\" isn't app or module", self.kind));
        }
        for (n, d) in &self.dependencies {
            if !valid_name(n) {
                return Err(format!("dependency \"{n}\" isn't a package name"));
            }
            if n == &self.name {
                return Err(format!("{n} can't depend on itself"));
            }
            if d.path().trim().is_empty() {
                return Err(format!("dependency {n} has no path"));
            }
        }
        Ok(())
    }

    pub fn write(&self, dir: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())? + "\n";
        std::fs::write(dir.join(MANIFEST), text).map_err(|e| e.to_string())
    }
}

// ── Packages and resolution ────────────────────────────────────────────

/// What a dependency folder says about itself.
#[derive(Debug, Clone)]
pub struct PackageInfo {
    pub name: String,
    pub version: String,
    pub entry: String,
    pub dependencies: BTreeMap<String, Dependency>,
}

/// Read a dependency folder: a ZAP package, or a Whetstone module.
pub fn package_info(dir: &Path) -> Result<PackageInfo, String> {
    if dir.join(MANIFEST).is_file() {
        let m = Manifest::read(dir)?;
        return Ok(PackageInfo { name: m.name, version: m.version, entry: m.entry, dependencies: m.dependencies });
    }
    let wtf = dir.join("module.wtf");
    if wtf.is_file() {
        let text = std::fs::read_to_string(&wtf).map_err(|e| e.to_string())?;
        let m = whetstone::wtf::parse_module(&text, &wtf.display().to_string())?;
        return Ok(PackageInfo { name: m.module.name, version: m.module.version, entry: m.module.entry, dependencies: BTreeMap::new() });
    }
    Err(format!("{}: not a package (no zap.json or module.wtf)", dir.display()))
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct Locked {
    pub name: String,
    pub version: String,
    /// The folder, relative to the project when it can be.
    pub path: String,
    /// `sha256:` of the package's files (names and contents).
    pub hash: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct Lockfile {
    pub lockfile: u32,
    pub packages: Vec<Locked>,
}

impl Lockfile {
    pub fn read(dir: &Path) -> Result<Option<Lockfile>, String> {
        let path = dir.join(LOCK);
        let Ok(text) = std::fs::read_to_string(&path) else { return Ok(None) };
        // the first ZAP wrote a bare list; treat it as no lock
        if text.trim_start().starts_with('[') {
            return Ok(None);
        }
        let l: Lockfile = serde_json::from_str(&text).map_err(|e| format!("{}: {e} (delete it and run zap update)", path.display()))?;
        if l.lockfile != LOCK_FORMAT {
            return Err(format!("{}: lockfile format {} is newer than this ZAP understands", path.display(), l.lockfile));
        }
        Ok(Some(l))
    }

    pub fn to_text(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default() + "\n"
    }

    pub fn write(&self, dir: &Path) -> Result<(), String> {
        std::fs::write(dir.join(LOCK), self.to_text()).map_err(|e| e.to_string())
    }
}

/// Files that never count toward a package's content.
fn skipped(name: &str) -> bool {
    matches!(name, ".git" | "build" | "target" | LOCK) || name.starts_with(".zap")
}

/// SHA-256 over a folder's files: each relative path and its bytes, in
/// sorted order, so the same files always give the same hash.
pub fn hash_dir(dir: &Path) -> Result<String, String> {
    let mut files = vec![];
    collect_files(dir, dir, &mut files)?;
    files.sort();
    let mut h = sha256::Sha256::default();
    for rel in files {
        let bytes = std::fs::read(dir.join(&rel)).map_err(|e| format!("{rel}: {e}"))?;
        h.update(rel.as_bytes());
        h.update(&[0]);
        h.update(&(bytes.len() as u64).to_be_bytes());
        h.update(&bytes);
    }
    Ok(format!("sha256:{}", h.hex()))
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<(), String> {
    for e in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let e = e.map_err(|e| e.to_string())?;
        let name = e.file_name().to_string_lossy().to_string();
        if skipped(&name) {
            continue;
        }
        let ft = e.file_type().map_err(|e| e.to_string())?;
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            collect_files(root, &e.path(), out)?;
        } else {
            let rel = e.path().strip_prefix(root).map_err(|e| e.to_string())?.to_string_lossy().replace('\\', "/");
            out.push(rel);
        }
    }
    Ok(())
}

/// A dependency, found.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub name: String,
    pub version: String,
    pub dir: PathBuf,
    pub hash: String,
    pub dependencies: Vec<String>,
}

/// Every package the project needs, its own dependencies included, by name.
pub fn resolve(project_dir: &Path, m: &Manifest) -> Result<BTreeMap<String, Resolved>, String> {
    let mut found = BTreeMap::new();
    let mut chain = vec![m.name.clone()];
    let root = canonical(project_dir)?;
    for (n, d) in &m.dependencies {
        visit(&root, n, d, &root, &mut chain, &mut found)?;
    }
    Ok(found)
}

fn canonical(p: &Path) -> Result<PathBuf, String> {
    std::fs::canonicalize(p).map_err(|e| format!("{}: {e}", p.display()))
}

fn visit(project: &Path, name: &str, dep: &Dependency, from_dir: &Path, chain: &mut Vec<String>, found: &mut BTreeMap<String, Resolved>) -> Result<(), String> {
    let dir = canonical(&from_dir.join(dep.path())).map_err(|_| format!("{}: dependency {name}: there's no folder {}", chain.join(" → "), dep.path()))?;
    if chain.iter().any(|c| c == name) {
        chain.push(name.to_string());
        return Err(format!("dependency cycle: {}", chain.join(" → ")));
    }
    if dir == project {
        return Err(format!("{}: dependency {name} points back at the project itself", chain.join(" → ")));
    }
    if let Some(r) = found.get(name) {
        if r.dir != dir {
            return Err(format!("two different packages are called {name}: {} and {}", r.dir.display(), dir.display()));
        }
        return Ok(());
    }
    let info = package_info(&dir)?;
    if info.name != name {
        return Err(format!("{}: the folder for {name} holds the package {} (use that name, or rename it)", dir.display(), info.name));
    }
    if !dir.join(&info.entry).is_file() {
        return Err(format!("{}: its entry {} is missing", dir.display(), info.entry));
    }
    let hash = hash_dir(&dir)?;
    found.insert(
        name.to_string(),
        Resolved { name: name.into(), version: info.version.clone(), dir: dir.clone(), hash, dependencies: info.dependencies.keys().cloned().collect() },
    );
    chain.push(name.to_string());
    for (n, d) in &info.dependencies {
        visit(project, n, d, &dir, chain, found)?;
    }
    chain.pop();
    Ok(())
}

fn display_path(project: &Path, dir: &Path) -> String {
    match pathdiff(dir, project) {
        Some(p) => p,
        None => dir.display().to_string(),
    }
}

/// `dir` relative to `base`, when both are absolute.
fn pathdiff(dir: &Path, base: &Path) -> Option<String> {
    let a: Vec<_> = dir.components().collect();
    let b: Vec<_> = base.components().collect();
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    if common == 0 {
        return None;
    }
    let mut parts: Vec<String> = std::iter::repeat_n("..".to_string(), b.len() - common).collect();
    parts.extend(a[common..].iter().map(|c| c.as_os_str().to_string_lossy().to_string()));
    Some(if parts.is_empty() { ".".into() } else { parts.join("/") })
}

pub fn lock_for(project_dir: &Path, deps: &BTreeMap<String, Resolved>) -> Result<Lockfile, String> {
    let root = canonical(project_dir)?;
    Ok(Lockfile {
        lockfile: LOCK_FORMAT,
        packages: deps
            .values()
            .map(|r| Locked { name: r.name.clone(), version: r.version.clone(), path: display_path(&root, &r.dir), hash: r.hash.clone(), dependencies: r.dependencies.clone() })
            .collect(),
    })
}

/// How the lock and the packages on disk differ: (names added or removed,
/// packages whose files changed).
pub fn lock_drift(lock: &Lockfile, fresh: &Lockfile) -> (Vec<String>, Vec<String>) {
    let a: BTreeMap<&str, &Locked> = lock.packages.iter().map(|p| (p.name.as_str(), p)).collect();
    let b: BTreeMap<&str, &Locked> = fresh.packages.iter().map(|p| (p.name.as_str(), p)).collect();
    let names: BTreeSet<&str> = a.keys().chain(b.keys()).copied().collect();
    let mut moved = vec![];
    let mut changed = vec![];
    for n in names {
        match (a.get(n), b.get(n)) {
            (Some(x), Some(y)) if x.path == y.path && x.version == y.version => {
                if x.hash != y.hash {
                    changed.push(n.to_string());
                }
            }
            _ => moved.push(n.to_string()),
        }
    }
    (moved, changed)
}

// ── Building and running through Whetstone ─────────────────────────────

/// The Whetstone project for a ZAP project: its `.wtf` when it has one,
/// otherwise one made from `zap.json`, with every dependency as a module.
pub fn whetstone_project(dir: &Path, m: &Manifest, deps: &BTreeMap<String, Resolved>) -> Result<whetstone::Project, String> {
    let has_wtf = std::fs::read_dir(dir).map_err(|e| e.to_string())?.filter_map(|e| e.ok()).any(|e| e.path().extension().is_some_and(|x| x == "wtf"));
    let mut p = if has_wtf {
        whetstone::Project::open(dir)?
    } else {
        let wtf = whetstone::wtf::ProjectFile {
            project: whetstone::wtf::Project { name: m.name.clone(), version: m.version.clone(), entry: m.entry.clone(), host: m.host.clone(), description: m.description.clone() },
            build: Default::default(),
            extenders: whetstone::wtf::Uses { names: m.extenders.clone() },
            extensions: Default::default(),
            modules: BTreeMap::new(),
        };
        whetstone::Project { dir: dir.to_path_buf(), wtf_path: dir.join(MANIFEST), wtf }
    };
    for r in deps.values() {
        p.wtf.modules.entry(r.name.clone()).or_insert_with(|| r.dir.display().to_string());
    }
    Ok(p)
}

// ── Templates ──────────────────────────────────────────────────────────

pub const TEMPLATES: &[(&str, &str)] = &[
    ("app", "a program with Main() and a test (the default)"),
    ("lib", "a module other packages import"),
    ("script", "top-level code, no Main()"),
];

/// Make a new package in `dir` (which must be empty or missing).
pub fn create(dir: &Path, name: &str, template: &str) -> Result<Manifest, String> {
    if !valid_name(name) {
        return Err(format!("\"{name}\" isn't a package name (a letter, then letters, digits, - and _)"));
    }
    if dir.join(MANIFEST).exists() {
        return Err(format!("{} already has a zap.json", dir.display()));
    }
    let (entry, kind, main, test) = match template {
        "app" => {
            std::fs::create_dir_all(dir.join("src")).map_err(|e| e.to_string())?;
            std::fs::write(dir.join("src/greet.zxx"), "fn greeting(who) {\n    return \"Hello, ${who}!\"\n}\n").map_err(|e| e.to_string())?;
            (
                "src/main.zxx",
                "app",
                format!("// {name}\nimport \"greet.zxx\"\n\nfn Main() {{\n    Printl(greeting(\"{name}\"))\n}}\n"),
                Some("import \"../src/greet.zxx\"\n\nassert(greeting(\"you\") == \"Hello, you!\", \"greeting\")\nPrintl(\"ok\")\n".to_string()),
            )
        }
        "lib" => (
            "src/lib.zxx",
            "module",
            format!("// {name}: import it with `import {name}`\n\nfn add(a, b) {{\n    return a + b\n}}\n"),
            Some("import \"../src/lib.zxx\"\n\nassert(add(2, 3) == 5, \"add\")\nPrintl(\"ok\")\n".to_string()),
        ),
        "script" => ("src/main.zxx", "app", format!("Printl(\"Hello from {name}!\")\n"), None),
        other => return Err(format!("there's no template {other} (zap templates lists them)")),
    };
    std::fs::create_dir_all(dir.join("src")).map_err(|e| e.to_string())?;
    std::fs::write(dir.join(entry), main).map_err(|e| e.to_string())?;
    if let Some(t) = test {
        std::fs::create_dir_all(dir.join("tests")).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("tests/main_test.zxx"), t).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("tests/main_test.expected"), "ok\n").map_err(|e| e.to_string())?;
    }
    if !dir.join(".gitignore").exists() {
        std::fs::write(dir.join(".gitignore"), "build/\n").map_err(|e| e.to_string())?;
    }
    let m = Manifest {
        name: name.into(),
        version: "0.1.0".into(),
        entry: entry.into(),
        description: String::new(),
        host: "standalone".into(),
        extenders: vec![],
        kind: kind.into(),
        dependencies: BTreeMap::new(),
    };
    m.write(dir)?;
    Lockfile { lockfile: LOCK_FORMAT, packages: vec![] }.write(dir)?;
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_versions() {
        assert!(valid_name("geo-math_2"));
        assert!(!valid_name("2geo"));
        assert!(!valid_name("../x"));
        assert!(valid_version("1.2.3"));
        assert!(valid_version("1.2.3-beta.1"));
        assert!(!valid_version("1.2"));
    }

    #[test]
    fn malformed_manifests_are_explained() {
        assert!(Manifest::parse("{", "zap.json").is_err());
        let e = Manifest::parse(r#"{"name":"a","version":"one"}"#, "zap.json").unwrap_err();
        assert!(e.contains("MAJOR.MINOR.PATCH"), "{e}");
        let e = Manifest::parse(r#"{"name":"a","entry":"../x.zxx"}"#, "zap.json").unwrap_err();
        assert!(e.contains("inside the package"), "{e}");
        let e = Manifest::parse(r#"{"name":"a","colour":"red"}"#, "zap.json").unwrap_err();
        assert!(e.contains("colour"), "{e}");
        let e = Manifest::parse(r#"{"name":"a","dependencies":{"a":"."}}"#, "zap.json").unwrap_err();
        assert!(e.contains("itself"), "{e}");
    }

    #[test]
    fn dependency_forms() {
        let m = Manifest::parse(r#"{"name":"a","dependencies":{"b":"../b","c":{"path":"../c"}}}"#, "zap.json").unwrap();
        assert_eq!(m.dependencies["b"].path(), "../b");
        assert_eq!(m.dependencies["c"].path(), "../c");
    }
}
