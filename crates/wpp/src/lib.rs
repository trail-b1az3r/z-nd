//! **wpp** — Wetstone plus plus, Zsharpend's optional native compiler.
//!
//! Whetstone checks a project and runs it on the Zsharpend engine. wpp
//! takes the same project — its `.wtf` (Whetstone Translation File) — and
//! a `.cps` (compiler plus script) that says what machine to build for,
//! and writes a `.zzz`: a standalone executable of x86-64 machine code that
//! needs neither Whetstone nor a runtime library.
//!
//! The project is first checked by Whetstone exactly as `whetstone check`
//! does; wpp then compiles the part of the language it knows natively
//! (see [`gen`]) and refuses, naming the line, anything it doesn't.
//!
//! ```toml
//! # release.cps — compiler plus script
//! [target]
//! arch = "x86_64"          # the only one so far
//! os = "linux"
//!
//! [output]
//! file = "build/orbit.zzz" # relative to this file; default <build.out>/<name>.zzz
//!
//! [checks]
//! overflow = true          # stop with "number too large", as Whetstone does
//! ```

pub mod asm;
pub mod elf;
pub mod gen;

use std::path::{Path, PathBuf};

use serde::Deserialize;
use zsharpend::ast::{Item, Kind};
use zsharpend::program::resolve;

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Cps {
    #[serde(default)]
    pub target: Target,
    #[serde(default)]
    pub output: Output,
    #[serde(default)]
    pub checks: Checks,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    #[serde(default = "x86_64")]
    pub arch: String,
    #[serde(default = "linux")]
    pub os: String,
}

impl Default for Target {
    fn default() -> Self {
        Target { arch: x86_64(), os: linux() }
    }
}

fn x86_64() -> String {
    "x86_64".into()
}
fn linux() -> String {
    "linux".into()
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Output {
    pub file: Option<String>,
    /// "native" (the default): machine code from the program itself.
    /// "embed": the program's bundle inside a copy of the engine, so every
    /// part of the language and every script extender works.
    /// "auto": native when wpp can compile the program, embed when not.
    pub mode: Option<String>,
    /// The engine an embedded .zzz copies: an executable built from this
    /// workspace (wpp or whetstone). Default: this wpp.
    pub runtime: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checks {
    #[serde(default = "yes")]
    pub overflow: bool,
}

impl Default for Checks {
    fn default() -> Self {
        Checks { overflow: true }
    }
}

fn yes() -> bool {
    true
}

pub fn parse_cps(text: &str, file: &str) -> Result<Cps, String> {
    let c: Cps = toml::from_str(text).map_err(|e| format!("{file}: {e}"))?;
    if c.target.arch != "x86_64" {
        return Err(format!("{file}: target.arch \"{}\" isn't supported (wpp builds \"x86_64\")", c.target.arch));
    }
    if c.target.os != "linux" {
        return Err(format!("{file}: target.os \"{}\" isn't supported (wpp builds \"linux\")", c.target.os));
    }
    if let Some(m) = c.output.mode.as_deref().filter(|m| !["native", "embed", "auto"].contains(m)) {
        return Err(format!("{file}: output.mode \"{m}\" isn't one of native, embed, auto"));
    }
    if c.output.file.as_deref().is_some_and(|f| !f.ends_with(".zzz")) {
        return Err(format!("{file}: output.file is a .zzz file"));
    }
    Ok(c)
}

/// What a build produced.
pub struct Built {
    pub file: PathBuf,
    pub bytes: usize,
    /// The program runs on the engine carried inside the .zzz.
    pub embedded: bool,
    /// Whetstone's warnings (errors stop the build).
    pub warnings: Vec<String>,
}

/// Compile the project at `wtf` (a `.wtf` or its folder) with the `.cps`
/// at `cps`; `out` overrides where the `.zzz` goes.
pub fn build(wtf: &Path, cps: &Path, out: Option<&Path>) -> Result<Built, String> {
    build_with(wtf, cps, out, None)
}

/// [`build`], with `mode` overriding the .cps's `output.mode`.
pub fn build_with(wtf: &Path, cps: &Path, out: Option<&Path>, mode: Option<&str>) -> Result<Built, String> {
    if cps.extension().is_none_or(|x| x != "cps") {
        return Err(format!("{}: the compiler plus script is a .cps file", cps.display()));
    }
    let cps_text = std::fs::read_to_string(cps).map_err(|e| format!("{}: {e}", cps.display()))?;
    let script = parse_cps(&cps_text, &cps.display().to_string())?;
    let mode = mode.or(script.output.mode.as_deref()).unwrap_or("native").to_string();
    let project = whetstone::Project::open(wtf)?;
    let p = &project.wtf;
    if p.project.host != "standalone" {
        return Err(format!("host \"{}\": wpp builds standalone programs only", p.project.host));
    }
    let b = project.compile()?;
    let mut warnings = vec![];
    let mut errors = vec![];
    for d in &b.diagnostics {
        match d.severity {
            whetstone::Severity::Error => errors.push(d.to_string()),
            whetstone::Severity::Warning => warnings.push(d.to_string()),
        }
    }
    if !errors.is_empty() || (p.build.strict && !warnings.is_empty()) {
        errors.extend(warnings);
        return Err(errors.join("\n"));
    }
    let file = match (out, &script.output.file) {
        (Some(o), _) => o.to_path_buf(),
        (None, Some(f)) => cps.parent().unwrap_or(Path::new(".")).join(f),
        (None, None) => project.out_dir().join(format!("{}.zzz", p.project.name)),
    };
    let native = if mode == "embed" { Err(String::new()) } else { native_image(&project, &b, &script) };
    let (exe, embedded) = match native {
        Ok(exe) => (exe, false),
        Err(e) if mode == "native" => return Err(e),
        Err(_) => {
            let runtime_path = match &script.output.runtime {
                Some(r) => cps.parent().unwrap_or(Path::new(".")).join(r),
                None => std::env::current_exe().map_err(|e| format!("can't find this wpp to copy: {e}"))?,
            };
            let runtime = std::fs::read(&runtime_path).map_err(|e| format!("{}: {e}", runtime_path.display()))?;
            (whetstone::embed::attach(&runtime, &b.bundle), true)
        }
    };
    if let Some(dir) = file.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    // write beside, then rename, so a running copy of the .zzz isn't changed under it
    let tmp = file.with_extension("zzz.tmp");
    std::fs::write(&tmp, &exe).map_err(|e| format!("{}: {e}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp, &file).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(Built { file, bytes: exe.len(), embedded, warnings })
}

/// The program compiled to machine code, or why it can't be.
fn native_image(project: &whetstone::Project, b: &whetstone::Build, script: &Cps) -> Result<Vec<u8>, String> {
    let p = &project.wtf;
    if !p.extenders.names.is_empty() {
        return Err(format!("wpp can't compile script extenders ({}) to machine code yet (try output.mode = \"embed\")", p.extenders.names.join(", ")));
    }
    if !p.extensions.names.is_empty() {
        return Err("wpp can't compile extensions to machine code yet (try output.mode = \"embed\")".into());
    }
    let mut units = vec![];
    let mut seen = std::collections::HashSet::new();
    flatten(&b.bundle.sources, &p.project.entry, &mut units, &mut seen)?;
    let code_addr = elf::BASE + elf::HEADERS;
    let img = gen::compile(&units, gen::Options { overflow: script.checks.overflow }, code_addr)?;
    Ok(elf::write(&img.bytes, img.bss, img.entry))
}

/// The program's files in run order, with each `#include` put in place.
fn flatten(sources: &whetstone::Sources, path: &str, units: &mut Vec<gen::Unit>, seen: &mut std::collections::HashSet<String>) -> Result<(), String> {
    if !seen.insert(path.to_string()) {
        return Ok(());
    }
    let kind = Kind::from_path(path).ok_or(format!("{path}: not a Zsharpend source"))?;
    if kind == Kind::Gpu {
        return Err(format!("{path}: wpp can't compile GPU code (.zsg) to machine code"));
    }
    let src = sources.get(path).ok_or(format!("{path}: not found"))?;
    let items = zsharpend::parser::parse(src, kind).map_err(|e| format!("{path}: {e}"))?;
    let mut chunk = vec![];
    for it in items {
        if let Item::Import { path: p, line } = &it {
            let full = resolve(path, p).map_err(|e| format!("{path}:{line}: {e}"))?;
            units.push(gen::Unit { file: path.to_string(), items: std::mem::take(&mut chunk) });
            flatten(sources, &full, units, seen)?;
        } else {
            chunk.push(it);
        }
    }
    units.push(gen::Unit { file: path.to_string(), items: chunk });
    Ok(())
}
