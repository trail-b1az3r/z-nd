use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use whetstone::{Bundle, RunOptions};
use zap::*;

const HELP: &str = "zap — the Zsharpend package and project tool

USAGE
  zap new <folder> [--template app|lib|script]   make a package in a new folder
  zap init [name] [--template app|lib|script]    make a package here
  zap run [-- args]          build and run the package's entry
  zap run <file.zxx>         run one file on its own (no package needed)
      --tree                 run on the tree-walking interpreter instead of
                             the bytecode VM (the default)
  zap build                  write build/<name>.wsb (runs with `zap run build/<name>.wsb`)
  zap check                  check the package and its dependencies
  zap test                   run tests/*.zxx (compares with tests/<name>.expected when present)
  zap add <name> <folder>    depend on a local package
  zap add <name>[@<req>]     depend on a registry package (default: ^ the newest)
  zap remove <name>          drop a dependency
  zap install                resolve dependencies and check them against zap.lock
  zap install <folder>       install a package for every project (~/.zsharpend/modules)
  zap uninstall <name>       remove an installed package
  zap update                 re-resolve dependencies and rewrite zap.lock
  zap list [--installed]     the package's dependencies, or the installed packages
  zap info [name]            about this package, a dependency or an installed package
  zap search <words>         look through the registry and the installed packages
  zap publish                check the package and publish this version to the registry
  zap yank <name>@<version> [--undo]
                             hide a published version from new resolutions
  zap clean                  delete build/
  zap templates              the package templates
  zap version

Registry commands take --registry <folder>; otherwise $ZAP_REGISTRY, else
~/.zsharpend/registry. A registry is a folder (shared, synced or a git checkout).

Programs import dependencies by name: `import geometry`.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // the interpreter recurses; give programs room, as whetstone does
    let worker = std::thread::Builder::new().stack_size(1 << 30).spawn(move || match execute(&args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("zap: {e}");
            ExitCode::FAILURE
        }
    });
    match worker.map(|h| h.join()) {
        Ok(Ok(code)) => code,
        _ => ExitCode::from(101),
    }
}

fn here() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

/// Arguments before `--` that aren't flags or flag values.
fn positionals(args: &[String]) -> Vec<String> {
    let mut out = vec![];
    let mut skip = false;
    for a in args {
        if a == "--" {
            break;
        }
        if skip {
            skip = false;
            continue;
        }
        if a.starts_with("--") {
            skip = matches!(a.as_str(), "--template" | "--seed");
            continue;
        }
        out.push(a.clone());
    }
    out
}

/// The package folder: this one or the nearest parent with a zap.json.
fn package_dir() -> Result<PathBuf, String> {
    let mut d = here();
    loop {
        if d.join(MANIFEST).is_file() {
            return Ok(d);
        }
        if !d.pop() {
            return Err("there's no zap.json here or in any parent folder (zap init makes one)".into());
        }
    }
}

struct Loaded {
    dir: PathBuf,
    manifest: Manifest,
    deps: BTreeMap<String, Resolved>,
}

/// Read the package and its dependencies. Writes zap.lock when it's
/// missing or the set of dependencies changed; warns when a locked
/// dependency's files changed.
fn load() -> Result<Loaded, String> {
    let dir = package_dir()?;
    let manifest = Manifest::read(&dir)?;
    let deps = resolve(&dir, &manifest)?;
    let fresh = lock_for(&dir, &deps)?;
    match Lockfile::read(&dir)? {
        None => fresh.write(&dir)?,
        Some(old) => {
            let (moved, changed) = lock_drift(&old, &fresh);
            if !moved.is_empty() {
                fresh.write(&dir)?;
            } else if !changed.is_empty() {
                eprintln!("zap: warning: {} changed since zap.lock was written (zap update records it)", changed.join(", "));
            }
        }
    }
    Ok(Loaded { dir, manifest, deps })
}

fn compile(l: &Loaded, entry: Option<&str>) -> Result<whetstone::Build, String> {
    let mut p = whetstone_project(&l.dir, &l.manifest, &l.deps)?;
    if let Some(e) = entry {
        p.wtf.project.entry = e.to_string();
    }
    let b = p.compile()?;
    for d in &b.diagnostics {
        eprintln!("{d}");
    }
    Ok(b)
}

fn counts(b: &whetstone::Build) -> String {
    let (e, w) = (b.errors(), b.warnings());
    let plural = |n: usize, s: &str| format!("{n} {s}{}", if n == 1 { "" } else { "s" });
    format!("{}, {}", plural(e, "error"), plural(w, "warning"))
}

/// Run a bundle: (ran without error, its output, the error).
static TREE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn run_bundle(b: &Bundle, seed: Option<u64>, show: bool) -> (bool, String, Option<String>) {
    let opts = RunOptions { seed, tree: TREE.load(std::sync::atomic::Ordering::Relaxed), ..Default::default() };
    let (ok, out, err) = match b.run(&opts) {
        Ok(p) => (true, p.output(), None),
        Err(e) => {
            let (p, msg) = *e;
            (false, p.map(|p| p.output()).unwrap_or_default(), Some(msg))
        }
    };
    if show {
        print!("{out}");
    }
    (ok, out, err)
}

fn execute(args: &[String]) -> Result<ExitCode, String> {
    let Some(cmd) = args.first() else {
        println!("{HELP}");
        return Ok(ExitCode::SUCCESS);
    };
    let rest = &args[1..];
    let pos = positionals(rest);
    let seed = flag(rest, "--seed").and_then(|s| s.parse().ok());
    if rest.iter().take_while(|a| *a != "--").any(|a| a == "--tree") {
        TREE.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    match cmd.as_str() {
        "help" | "--help" | "-h" => println!("{HELP}"),
        "version" | "--version" | "-V" => println!("zap {}", env!("CARGO_PKG_VERSION")),
        "templates" => {
            for (n, d) in TEMPLATES {
                println!("{n:8} {d}");
            }
        }
        "new" | "init" => {
            let template = flag(rest, "--template").unwrap_or_else(|| "app".into());
            let (dir, name) = if cmd == "new" {
                let folder = PathBuf::from(pos.first().ok_or("usage: zap new <folder> [--template app|lib|script]")?);
                if folder.exists() && std::fs::read_dir(&folder).map(|mut d| d.next().is_some()).unwrap_or(false) {
                    return Err(format!("{} isn't empty", folder.display()));
                }
                let name = folder.file_name().map(|n| n.to_string_lossy().to_string()).ok_or("give the folder a name")?;
                (folder, name)
            } else {
                let dir = here();
                let name = pos.first().cloned().unwrap_or_else(|| dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
                (dir, name)
            };
            let m = create(&dir, &name, &template)?;
            println!("Made the {template} package {} in {}.", m.name, dir.display());
            if cmd == "new" {
                println!("Try: cd {} && zap run", dir.display());
            } else {
                println!("Try: zap run");
            }
        }
        "run" => {
            // `zap run file.wsb` runs a bundle that was built earlier
            if let Some(f) = pos.first().filter(|f| f.ends_with(".wsb")) {
                let text = std::fs::read_to_string(f).map_err(|e| format!("{f}: {e}"))?;
                let b = Bundle::from_json(&text)?;
                let (ok, _, err) = run_bundle(&b, seed, true);
                if let Some(e) = err {
                    eprintln!("error: {e}");
                }
                return Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE });
            }
            // `zap run file.zxx` outside a package runs that one file
            if let Some(f) = pos.first().filter(|f| (f.ends_with(".zxx") || f.ends_with(".zsp")) && package_dir().is_err()) {
                return run_file(Path::new(f), seed);
            }
            let l = load()?;
            let b = compile(&l, pos.first().map(String::as_str))?;
            if !b.ok() {
                eprintln!("not running: {}", counts(&b));
                return Ok(ExitCode::FAILURE);
            }
            let (ok, _, err) = run_bundle(&b.bundle, seed, true);
            if let Some(e) = err {
                eprintln!("error: {e}");
            }
            return Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE });
        }
        "check" => {
            let l = load()?;
            let b = compile(&l, None)?;
            println!("{} {}: {} ({} dependencies)", l.manifest.name, l.manifest.version, counts(&b), l.deps.len());
            if !b.ok() {
                return Ok(ExitCode::FAILURE);
            }
        }
        "build" => {
            let l = load()?;
            let b = compile(&l, None)?;
            if !b.ok() {
                println!("{}: {} — nothing written", l.manifest.name, counts(&b));
                return Ok(ExitCode::FAILURE);
            }
            let out = l.dir.join("build");
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
            let file = out.join(format!("{}.wsb", l.manifest.name));
            std::fs::write(&file, b.bundle.to_json()).map_err(|e| e.to_string())?;
            println!("{}: {} — wrote {} ({} source files)", l.manifest.name, counts(&b), file.display(), b.bundle.sources.len());
        }
        "test" => return test(seed),
        "add" => {
            let Some(spec) = pos.first() else { return Err("usage: zap add <name> <folder>, or zap add <name>[@<version requirement>]".into()) };
            let dir = package_dir()?;
            let mut m = Manifest::read(&dir)?;
            let Some(folder) = pos.get(1) else {
                // from a registry
                let (name, req) = match spec.split_once('@') {
                    Some((n, r)) => (n.to_string(), Some(r.to_string())),
                    None => (spec.clone(), None),
                };
                if m.dependencies.contains_key(name.as_str()) {
                    return Err(format!("{name} is already a dependency (zap remove {name} first to change it)"));
                }
                let given = flag(rest, "--registry");
                let reg = registry::Registry::locate(given.as_deref(), &dir)?;
                let req = match req {
                    Some(r) => r,
                    None => {
                        let newest = reg.select(&name, &registry::Req::parse("*")?, None)?;
                        format!("^{}", newest.version)
                    }
                };
                registry::Req::parse(&req)?;
                let dep = match given {
                    Some(r) => Dependency::Registry { version: req.clone(), registry: Some(r) },
                    None => Dependency::Path(req.clone()),
                };
                m.dependencies.insert(name.clone(), dep);
                m.validate()?;
                let deps = resolve(&dir, &m)?;
                m.write(&dir)?;
                lock_for(&dir, &deps)?.write(&dir)?;
                println!("Added {name} {req} (using {}; {} packages in zap.lock).", deps[name.as_str()].version, deps.len());
                return Ok(ExitCode::SUCCESS);
            };
            let name = spec;
            if m.dependencies.contains_key(name.as_str()) {
                return Err(format!("{name} is already a dependency (zap remove {name} first to change it)"));
            }
            // store the path relative to the package, so the project moves as one
            let abs = std::fs::canonicalize(here().join(folder)).map_err(|_| format!("there's no folder {folder}"))?;
            let rel = relative_to(&abs, &std::fs::canonicalize(&dir).map_err(|e| e.to_string())?);
            m.dependencies.insert(name.clone(), Dependency::Path(rel));
            m.validate()?;
            let deps = resolve(&dir, &m)?;
            m.write(&dir)?;
            lock_for(&dir, &deps)?.write(&dir)?;
            println!("Added {name} {} ({} packages in zap.lock).", deps[name.as_str()].version, deps.len());
        }
        "remove" | "rm" => {
            let name = pos.first().ok_or("usage: zap remove <name>")?;
            let dir = package_dir()?;
            let mut m = Manifest::read(&dir)?;
            if m.dependencies.remove(name.as_str()).is_none() {
                return Err(format!("{name} isn't a dependency"));
            }
            let deps = resolve(&dir, &m)?;
            m.write(&dir)?;
            lock_for(&dir, &deps)?.write(&dir)?;
            println!("Removed {name}.");
        }
        "install" | "i" => {
            if let Some(folder) = pos.first() {
                return install_global(Path::new(folder));
            }
            let dir = package_dir()?;
            let m = Manifest::read(&dir)?;
            let deps = resolve(&dir, &m)?;
            let fresh = lock_for(&dir, &deps)?;
            match Lockfile::read(&dir)? {
                None => {
                    fresh.write(&dir)?;
                    println!("Resolved {} packages and wrote zap.lock.", deps.len());
                }
                Some(old) => {
                    let (moved, changed) = lock_drift(&old, &fresh);
                    if !moved.is_empty() || !changed.is_empty() {
                        let mut why = vec![];
                        if !moved.is_empty() {
                            why.push(format!("added, removed or moved: {}", moved.join(", ")));
                        }
                        if !changed.is_empty() {
                            why.push(format!("files changed: {}", changed.join(", ")));
                        }
                        return Err(format!("the dependencies don't match zap.lock ({}); zap update accepts them", why.join("; ")));
                    }
                    println!("All {} packages match zap.lock.", deps.len());
                }
            }
        }
        "update" => {
            let dir = package_dir()?;
            let m = Manifest::read(&dir)?;
            // newest matching registry versions, not the locked ones
            let deps = resolve_with(&dir, &m, None)?;
            let fresh = lock_for(&dir, &deps)?;
            let old = Lockfile::read(&dir)?;
            fresh.write(&dir)?;
            match old {
                Some(o) if o == fresh => println!("zap.lock was already up to date."),
                _ => println!("Wrote zap.lock ({} packages).", deps.len()),
            }
        }
        "uninstall" => {
            let name = pos.first().ok_or("usage: zap uninstall <name>")?;
            whetstone::uninstall(name)?;
            println!("Removed {name}.");
        }
        "list" | "ls" => {
            if rest.iter().any(|a| a == "--installed") {
                let all = whetstone::installed();
                if all.is_empty() {
                    println!("Nothing is installed.");
                }
                for m in all {
                    println!("{} {} ({})", m.name, m.version, m.kind);
                }
                return Ok(ExitCode::SUCCESS);
            }
            let l = load()?;
            println!("{} {}", l.manifest.name, l.manifest.version);
            if l.deps.is_empty() {
                println!("No dependencies.");
            }
            let root = std::fs::canonicalize(&l.dir).map_err(|e| e.to_string())?;
            for r in l.deps.values() {
                let direct = if l.manifest.dependencies.contains_key(&r.name) { "" } else { " (through another package)" };
                let from = if r.source == "registry" { "registry".to_string() } else { relative_to(&r.dir, &root) };
                println!("  {} {}  {from}{direct}", r.name, r.version);
            }
        }
        "info" => return info(pos.first()),
        "search" => {
            let words: Vec<String> = pos.iter().map(|w| w.to_lowercase()).collect();
            if words.is_empty() {
                return Err("usage: zap search <words>".into());
            }
            let matches = |name: &str, desc: &str| {
                let hay = format!("{name} {desc}").to_lowercase();
                words.iter().all(|w| hay.contains(w))
            };
            let reg = registry::Registry::locate(flag(rest, "--registry").as_deref(), &here())?;
            let mut any = false;
            for e in reg.all()? {
                let Some(latest) = e.versions.iter().rev().find(|r| !r.yanked) else { continue };
                if matches(&e.name, &latest.description) {
                    any = true;
                    println!("{} {}  {}", e.name, latest.version, latest.description);
                }
            }
            for m in whetstone::installed().into_iter().filter(|m| matches(&m.name, &m.description)) {
                any = true;
                println!("{} {} (installed)  {}", m.name, m.version, m.description);
            }
            if !any {
                println!("Nothing in {} or the installed packages matches.", reg.root.display());
            }
        }
        "clean" => {
            let dir = package_dir()?;
            let b = dir.join("build");
            if b.exists() {
                std::fs::remove_dir_all(&b).map_err(|e| e.to_string())?;
                println!("Deleted build/.");
            } else {
                println!("Nothing to clean.");
            }
        }
        "publish" => {
            let l = load()?;
            let b = compile(&l, None)?;
            if !b.ok() {
                return Err(format!("not publishing {} {}: {}", l.manifest.name, l.manifest.version, counts(&b)));
            }
            let reg = registry::Registry::locate(flag(rest, "--registry").as_deref(), &here())?;
            let r = reg.publish(&l.dir)?;
            println!("Published {} {} to {} ({}).", l.manifest.name, r.version, reg.root.display(), r.hash);
        }
        "yank" => {
            let spec = pos.first().ok_or("usage: zap yank <name>@<version> [--undo]")?;
            let (name, version) = spec.split_once('@').ok_or("usage: zap yank <name>@<version> [--undo]")?;
            let undo = rest.iter().any(|a| a == "--undo");
            let reg = registry::Registry::locate(flag(rest, "--registry").as_deref(), &here())?;
            reg.yank(name, version, !undo)?;
            println!("{} {name} {version}.", if undo { "Restored" } else { "Yanked" });
        }
        other => return Err(format!("there's no command {other} (zap help lists them)")),
    }
    Ok(ExitCode::SUCCESS)
}

fn relative_to(dir: &Path, base: &Path) -> String {
    let a: Vec<_> = dir.components().collect();
    let b: Vec<_> = base.components().collect();
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    if common <= 1 {
        return dir.display().to_string();
    }
    let mut parts: Vec<String> = std::iter::repeat_n("..".to_string(), b.len() - common).collect();
    parts.extend(a[common..].iter().map(|c| c.as_os_str().to_string_lossy().to_string()));
    if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    }
}

/// Run a single source file that isn't part of a package.
fn run_file(file: &Path, seed: Option<u64>) -> Result<ExitCode, String> {
    let file = std::fs::canonicalize(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let dir = file.parent().ok_or("that file has no folder")?.to_path_buf();
    let entry = file.file_name().ok_or("that isn't a file")?.to_string_lossy().into_owned();
    let stem: String = file.file_stem().unwrap_or_default().to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let name = if stem.starts_with(|c: char| c.is_ascii_alphabetic()) { stem } else { format!("script_{stem}") };
    let wtf = whetstone::wtf::ProjectFile {
        project: whetstone::wtf::Project { name, version: "0.1.0".into(), entry, host: "standalone".into(), description: String::new() },
        build: Default::default(),
        extenders: Default::default(),
        extensions: Default::default(),
        modules: BTreeMap::new(),
    };
    let p = whetstone::Project { wtf_path: dir.join(MANIFEST), dir, wtf };
    let b = p.compile()?;
    for d in &b.diagnostics {
        eprintln!("{d}");
    }
    if !b.ok() {
        eprintln!("not running: {}", counts(&b));
        return Ok(ExitCode::FAILURE);
    }
    let (ok, _, err) = run_bundle(&b.bundle, seed, true);
    if let Some(e) = err {
        eprintln!("error: {e}");
    }
    Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn test(seed: Option<u64>) -> Result<ExitCode, String> {
    let l = load()?;
    let tdir = l.dir.join("tests");
    let mut files: Vec<String> = std::fs::read_dir(&tdir)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.ends_with(".zxx")).collect())
        .unwrap_or_default();
    files.sort();
    if files.is_empty() {
        println!("No tests (add tests/<name>.zxx; a tests/<name>.expected file holds the output it should print).");
        return Ok(ExitCode::SUCCESS);
    }
    let (mut passed, mut failed) = (0, 0);
    for f in &files {
        let entry = format!("tests/{f}");
        let stem = f.trim_end_matches(".zxx");
        let expected = std::fs::read_to_string(tdir.join(format!("{stem}.expected"))).ok();
        let verdict = match compile(&l, Some(&entry)) {
            Err(e) => Err(e),
            Ok(b) if !b.ok() => Err(counts(&b)),
            Ok(b) => {
                let (ok, out, err) = run_bundle(&b.bundle, seed.or(Some(1)), false);
                if !ok {
                    Err(err.unwrap_or_default())
                } else if let Some(want) = &expected {
                    if want.trim_end() == out.trim_end() {
                        Ok(())
                    } else {
                        Err(format!("printed\n{}\nbut tests/{stem}.expected says\n{}", indent(&out), indent(want)))
                    }
                } else {
                    Ok(())
                }
            }
        };
        match verdict {
            Ok(()) => {
                passed += 1;
                println!("ok    {entry}");
            }
            Err(e) => {
                failed += 1;
                println!("FAIL  {entry}: {e}");
            }
        }
    }
    println!("{passed} passed, {failed} failed");
    Ok(if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn indent(s: &str) -> String {
    s.trim_end().lines().map(|l| format!("    {l}")).collect::<Vec<_>>().join("\n")
}

fn install_global(src: &Path) -> Result<ExitCode, String> {
    if src.join("module.wtf").is_file() {
        let m = whetstone::install(src)?;
        println!("Installed {} {} into {}.", m.name, m.version, whetstone::modules_dir().join(&m.name).display());
        return Ok(ExitCode::SUCCESS);
    }
    let m = Manifest::read(src)?;
    if !m.dependencies.is_empty() {
        return Err(format!("{} has dependencies of its own; add it to a project with zap add instead", m.name));
    }
    // a ZAP package installs as a Whetstone module: give the copy a module.wtf
    let staging = std::env::temp_dir().join(format!("zap-install-{}-{}", m.name, std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    copy_tree(src, &staging)?;
    let mut wtf = format!("[module]\nname = \"{}\"\nversion = \"{}\"\nkind = \"module\"\nentry = \"{}\"\n", m.name, m.version, m.entry);
    if !m.description.is_empty() {
        wtf.push_str(&format!("description = {}\n", serde_json::to_string(&m.description).unwrap_or_default()));
    }
    std::fs::write(staging.join("module.wtf"), wtf).map_err(|e| e.to_string())?;
    let r = whetstone::install(&staging);
    let _ = std::fs::remove_dir_all(&staging);
    let info = r?;
    println!("Installed {} {}; any project can `import {}` now.", info.name, info.version, info.name);
    Ok(ExitCode::SUCCESS)
}

fn copy_tree(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for e in std::fs::read_dir(src).map_err(|e| e.to_string())? {
        let e = e.map_err(|e| e.to_string())?;
        let name = e.file_name();
        let ft = e.file_type().map_err(|e| e.to_string())?;
        if ft.is_symlink() || name == ".git" || name == "build" || name == "target" {
            continue;
        }
        if ft.is_dir() {
            copy_tree(&e.path(), &dst.join(&name))?;
        } else {
            std::fs::copy(e.path(), dst.join(&name)).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn info(name: Option<&String>) -> Result<ExitCode, String> {
    match name {
        None => {
            let l = load()?;
            let m = &l.manifest;
            println!("{} {} ({})", m.name, m.version, m.kind);
            if !m.description.is_empty() {
                println!("{}", m.description);
            }
            println!("entry:        {}", m.entry);
            println!("host:         {}", m.host);
            if !m.extenders.is_empty() {
                println!("extenders:    {}", m.extenders.join(", "));
            }
            println!("dependencies: {}", if l.deps.is_empty() { "none".to_string() } else { l.deps.keys().cloned().collect::<Vec<_>>().join(", ") });
        }
        Some(n) => {
            if let Ok(l) = load() {
                if let Some(r) = l.deps.get(n.as_str()) {
                    println!("{} {}{}", r.name, r.version, if r.source == "registry" { " (registry)" } else { "" });
                    println!("folder:       {}", r.dir.display());
                    println!("hash:         {}", r.hash);
                    println!("dependencies: {}", if r.dependencies.is_empty() { "none".into() } else { r.dependencies.join(", ") });
                    return Ok(ExitCode::SUCCESS);
                }
            }
            let Some(m) = whetstone::installed().into_iter().find(|m| &m.name == n) else {
                let reg = registry::Registry::locate(None, &here())?;
                let e = reg.entry(n)?.ok_or(format!("{n} isn't a dependency here, an installed package or in {}", reg.root.display()))?;
                println!("{} (registry {})", e.name, reg.root.display());
                for r in e.versions.iter().rev() {
                    let deps = if r.dependencies.is_empty() { String::new() } else { format!("  needs {}", r.dependencies.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", ")) };
                    println!("  {}{}  {}{deps}", r.version, if r.yanked { " (yanked)" } else { "" }, r.description);
                }
                return Ok(ExitCode::SUCCESS);
            };
            println!("{} {} ({}, installed)", m.name, m.version, m.kind);
            if !m.description.is_empty() {
                println!("{}", m.description);
            }
            println!("folder:       {}", whetstone::modules_dir().join(&m.name).display());
        }
    }
    Ok(ExitCode::SUCCESS)
}
