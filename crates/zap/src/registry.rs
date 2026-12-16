//! Package registries and version requirements.
//!
//! A registry is a folder, so it needs no server: a shared or synced
//! folder, a mounted drive, or a git checkout of one all work.
//!
//! ```text
//! <registry>/index/<name>.json                   every published version
//! <registry>/packages/<name>/<name>-<ver>.zpk    one archive per version
//! ```
//!
//! A published version never changes: publishing it again is refused, and
//! `zap yank` only hides it from new resolutions (projects that locked it
//! keep working). Each release records the SHA-256 of the package's files
//! (the same hash `zap.lock` uses); an archive is unpacked into a cache and
//! re-hashed before it's used, so a tampered or damaged archive is an
//! error, never a silently different program.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::{collect_files, hash_dir, safe_relative, valid_name, Dependency, Manifest, Source};

// ── Versions and requirements ──────────────────────────────────────────

/// `MAJOR.MINOR.PATCH`, with an optional `-prerelease`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: String,
}

impl Version {
    pub fn parse(s: &str) -> Result<Version, String> {
        let s = s.trim();
        let core_end = s.find('+').unwrap_or(s.len());
        let (core, pre) = match s[..core_end].split_once('-') {
            Some((c, p)) => (c, p.to_string()),
            None => (&s[..core_end], String::new()),
        };
        let parts: Vec<&str> = core.split('.').collect();
        let num = |p: &str| p.parse::<u64>().ok().filter(|_| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
        match parts.as_slice() {
            [a, b, c] => match (num(a), num(b), num(c)) {
                (Some(major), Some(minor), Some(patch)) => Ok(Version { major, minor, patch, pre }),
                _ => Err(format!("\"{s}\" isn't a version (MAJOR.MINOR.PATCH)")),
            },
            _ => Err(format!("\"{s}\" isn't a version (MAJOR.MINOR.PATCH)")),
        }
    }
}

impl Ord for Version {
    fn cmp(&self, o: &Self) -> Ordering {
        (self.major, self.minor, self.patch).cmp(&(o.major, o.minor, o.patch)).then_with(|| match (self.pre.is_empty(), o.pre.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater, // 1.0.0 > 1.0.0-beta
            (false, true) => Ordering::Less,
            (false, false) => self.pre.cmp(&o.pre),
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Cmp {
    Exact,
    Gt,
    Ge,
    Lt,
    Le,
    Caret,
    Tilde,
    Any,
}

#[derive(Debug, Clone, PartialEq)]
struct Comparator {
    op: Cmp,
    v: Version,
    /// how many of MAJOR.MINOR.PATCH were written (`^1.2` → 2)
    given: usize,
}

/// A version requirement: comparators joined by `,`, all of which must
/// hold. `1.2.3` and `^1.2.3` mean "compatible with 1.2.3" (`>=1.2.3,
/// <2.0.0`; below 1.0 the minor version counts as the major), `~1.2.3`
/// means `>=1.2.3, <1.3.0`, `=1.2.3` exactly, `*` anything; `>`, `>=`,
/// `<`, `<=` compare. A pre-release only matches a comparator that names
/// that same MAJOR.MINOR.PATCH.
#[derive(Debug, Clone, PartialEq)]
pub struct Req {
    parts: Vec<Comparator>,
    text: String,
}

impl Req {
    pub fn parse(s: &str) -> Result<Req, String> {
        let text = s.trim().to_string();
        if text.is_empty() {
            return Err("an empty version requirement".into());
        }
        let mut parts = vec![];
        for p in text.split(',') {
            let p = p.trim();
            if p == "*" {
                parts.push(Comparator { op: Cmp::Any, v: Version { major: 0, minor: 0, patch: 0, pre: String::new() }, given: 0 });
                continue;
            }
            let (op, rest) = [(">=", Cmp::Ge), ("<=", Cmp::Le), (">", Cmp::Gt), ("<", Cmp::Lt), ("=", Cmp::Exact), ("^", Cmp::Caret), ("~", Cmp::Tilde)]
                .iter()
                .find_map(|(t, op)| p.strip_prefix(t).map(|r| (*op, r.trim())))
                .unwrap_or((Cmp::Caret, p));
            let (core, pre) = match rest.split_once('-') {
                Some((c, pr)) => (c, pr.to_string()),
                None => (rest, String::new()),
            };
            let nums: Vec<&str> = core.split('.').collect();
            if nums.is_empty() || nums.len() > 3 || nums.iter().any(|n| n.is_empty() || !n.chars().all(|c| c.is_ascii_digit())) {
                return Err(format!("\"{p}\" isn't a version requirement (like ^1.2, ~1.2.3, >=1.0, <2.0, =1.2.3 or *)"));
            }
            let n = |i: usize| nums.get(i).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
            let v = Version { major: n(0), minor: n(1), patch: n(2), pre };
            parts.push(Comparator { op, v, given: nums.len() });
        }
        Ok(Req { parts, text })
    }

    pub fn matches(&self, v: &Version) -> bool {
        if !v.pre.is_empty() && !self.parts.iter().any(|c| c.op != Cmp::Any && (c.v.major, c.v.minor, c.v.patch) == (v.major, v.minor, v.patch) && !c.v.pre.is_empty()) {
            return false;
        }
        self.parts.iter().all(|c| c.matches(v))
    }
}

impl std::fmt::Display for Req {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.text)
    }
}

impl Comparator {
    fn matches(&self, v: &Version) -> bool {
        let lo = &self.v;
        let ver = |major, minor, patch| Version { major, minor, patch, pre: String::new() };
        match self.op {
            Cmp::Any => true,
            Cmp::Exact => match self.given {
                1 => v.major == lo.major,
                2 => (v.major, v.minor) == (lo.major, lo.minor),
                _ => v == lo,
            },
            Cmp::Gt => match self.given {
                1 => v.major > lo.major,
                2 => (v.major, v.minor) > (lo.major, lo.minor),
                _ => v > lo,
            },
            Cmp::Ge => v >= lo,
            Cmp::Lt => v < lo,
            Cmp::Le => match self.given {
                1 => v.major <= lo.major,
                2 => (v.major, v.minor) <= (lo.major, lo.minor),
                _ => v <= lo,
            },
            Cmp::Tilde => {
                let hi = if self.given == 1 { ver(lo.major + 1, 0, 0) } else { ver(lo.major, lo.minor + 1, 0) };
                v >= lo && *v < hi
            }
            Cmp::Caret => {
                let hi = if lo.major > 0 || self.given == 1 {
                    ver(lo.major + 1, 0, 0)
                } else if lo.minor > 0 || self.given == 2 {
                    ver(0, lo.minor + 1, 0)
                } else {
                    ver(0, 0, lo.patch + 1)
                };
                v >= lo && *v < hi
            }
        }
    }
}

/// A dependency string that's a version requirement rather than a folder.
pub fn is_version_req(s: &str) -> bool {
    !s.contains('/') && !s.contains('\\') && Req::parse(s).is_ok()
}

// ── The registry ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Release {
    pub version: String,
    /// `sha256:` of the package's files, as in `zap.lock`.
    pub hash: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// name → version requirement, in the same registry.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dependencies: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub yanked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct IndexEntry {
    pub name: String,
    pub versions: Vec<Release>,
}

pub struct Registry {
    pub root: PathBuf,
}

/// `~/.zsharpend` (or `$ZSHARPEND_HOME`).
fn zap_home() -> PathBuf {
    whetstone::home()
}

/// Where unpacked registry packages are kept (`$ZAP_CACHE`, or
/// `~/.zsharpend/cache`).
pub fn cache_dir() -> PathBuf {
    match std::env::var_os("ZAP_CACHE") {
        Some(c) => PathBuf::from(c),
        None => zap_home().join("cache"),
    }
}

const ARCHIVE_MAGIC: &[u8] = b"ZPK1\n";

impl Registry {
    /// The registry named by `explicit` (a folder, or a `file://` URL,
    /// relative to `base`), else `$ZAP_REGISTRY`, else `~/.zsharpend/registry`.
    pub fn locate(explicit: Option<&str>, base: &Path) -> Result<Registry, String> {
        let raw = match explicit {
            Some(r) => r.to_string(),
            None => match std::env::var("ZAP_REGISTRY") {
                Ok(r) if !r.is_empty() => r,
                _ => return Ok(Registry { root: zap_home().join("registry") }),
            },
        };
        if raw.starts_with("http://") || raw.starts_with("https://") {
            return Err(format!("{raw}: registries are folders for now (clone or mount it, then give its path)"));
        }
        let p = PathBuf::from(raw.strip_prefix("file://").unwrap_or(&raw));
        Ok(Registry { root: if p.is_absolute() { p } else { base.join(p) } })
    }

    fn index_path(&self, name: &str) -> PathBuf {
        self.root.join("index").join(format!("{name}.json"))
    }

    fn archive_path(&self, name: &str, version: &str) -> PathBuf {
        self.root.join("packages").join(name).join(format!("{name}-{version}.zpk"))
    }

    /// Every published version of `name` (`None` when it was never published).
    pub fn entry(&self, name: &str) -> Result<Option<IndexEntry>, String> {
        if !valid_name(name) {
            return Err(format!("\"{name}\" isn't a package name"));
        }
        let p = self.index_path(name);
        let Ok(text) = std::fs::read_to_string(&p) else { return Ok(None) };
        let e: IndexEntry = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?;
        if e.name != name {
            return Err(format!("{}: the index entry is for {}", p.display(), e.name));
        }
        Ok(Some(e))
    }

    /// Every package in the registry, by name.
    pub fn all(&self) -> Result<Vec<IndexEntry>, String> {
        let Ok(rd) = std::fs::read_dir(self.root.join("index")) else { return Ok(vec![]) };
        let mut names: Vec<String> = rd.flatten().filter_map(|e| e.file_name().to_string_lossy().strip_suffix(".json").map(String::from)).filter(|n| valid_name(n)).collect();
        names.sort();
        let mut out = vec![];
        for n in names {
            if let Some(e) = self.entry(&n)? {
                out.push(e);
            }
        }
        Ok(out)
    }

    /// The release to use for `req`: `locked` when it still matches (even
    /// if it was yanked since), else the newest matching release that
    /// isn't yanked.
    pub fn select(&self, name: &str, req: &Req, locked: Option<&str>) -> Result<Release, String> {
        let entry = self.entry(name)?.ok_or_else(|| format!("{name} isn't in the registry at {}", self.root.display()))?;
        if let Some(l) = locked {
            if let Some(r) = entry.versions.iter().find(|r| r.version == l) {
                if Version::parse(l).is_ok_and(|v| req.matches(&v)) {
                    return Ok(r.clone());
                }
            }
        }
        entry
            .versions
            .iter()
            .filter(|r| !r.yanked)
            .filter_map(|r| Version::parse(&r.version).ok().map(|v| (v, r)))
            .filter(|(v, _)| req.matches(v))
            .max_by(|a, b| a.0.cmp(&b.0))
            .map(|(_, r)| r.clone())
            .ok_or_else(|| {
                let have: Vec<String> = entry.versions.iter().map(|r| format!("{}{}", r.version, if r.yanked { " (yanked)" } else { "" })).collect();
                format!("no version of {name} matches {req} (published: {})", have.join(", "))
            })
    }

    /// Publish the package in `dir`. Its dependencies must come from this
    /// registry (a folder path only means something on your machine).
    pub fn publish(&self, dir: &Path) -> Result<Release, String> {
        let m = Manifest::read(dir)?;
        let mut deps = BTreeMap::new();
        for (n, d) in &m.dependencies {
            match d.source() {
                Source::Registry { req, registry: None } => {
                    Req::parse(req)?;
                    deps.insert(n.clone(), req.to_string());
                }
                Source::Registry { registry: Some(_), .. } => return Err(format!("{n}: a published package's dependencies come from the registry it's published to")),
                Source::Path(p) => return Err(format!("{n} is the folder {p}: publish it first and depend on a version (\"{n}\": \"^…\")")),
            }
        }
        Version::parse(&m.version)?;
        let hash = hash_dir(dir)?;
        let release = Release { version: m.version.clone(), hash, description: m.description.clone(), dependencies: deps, yanked: false };
        let _guard = self.lock(&m.name)?;
        let mut entry = self.entry(&m.name)?.unwrap_or(IndexEntry { name: m.name.clone(), versions: vec![] });
        if entry.versions.iter().any(|r| r.version == m.version) {
            return Err(format!("{} {} is already published; published versions never change (bump the version)", m.name, m.version));
        }
        let archive = self.archive_path(&m.name, &m.version);
        write_atomic(&archive, &pack(dir)?)?;
        entry.versions.push(release.clone());
        entry.versions.sort_by(|a, b| Version::parse(&a.version).ok().cmp(&Version::parse(&b.version).ok()));
        write_atomic(&self.index_path(&m.name), (serde_json::to_string_pretty(&entry).map_err(|e| e.to_string())? + "\n").as_bytes())?;
        Ok(release)
    }

    /// Hide a version from new resolutions (or, `yanked: false`, undo it).
    pub fn yank(&self, name: &str, version: &str, yanked: bool) -> Result<(), String> {
        let _guard = self.lock(name)?;
        let mut entry = self.entry(name)?.ok_or_else(|| format!("{name} isn't in the registry"))?;
        let r = entry.versions.iter_mut().find(|r| r.version == version).ok_or_else(|| format!("{name} {version} was never published"))?;
        r.yanked = yanked;
        write_atomic(&self.index_path(name), (serde_json::to_string_pretty(&entry).map_err(|e| e.to_string())? + "\n").as_bytes())
    }

    /// The unpacked folder of `name` at `version`, checked against `hash`.
    pub fn fetch(&self, name: &str, version: &str, hash: &str) -> Result<PathBuf, String> {
        let short: String = hash.trim_start_matches("sha256:").chars().take(16).collect();
        let dir = cache_dir().join(format!("{name}-{version}-{short}"));
        if dir.is_dir() && hash_dir(&dir).ok().as_deref() == Some(hash) {
            return Ok(dir);
        }
        let archive = self.archive_path(name, version);
        let bytes = std::fs::read(&archive).map_err(|e| format!("{}: {e}", archive.display()))?;
        let tmp = cache_dir().join(format!(".unpack-{name}-{version}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        unpack(&bytes, &tmp)?;
        let got = hash_dir(&tmp)?;
        if got != hash {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(format!("{name} {version}: the archive's files don't match the published hash ({got} ≠ {hash}); refusing to use it"));
        }
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::rename(&tmp, &dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(dir)
    }

    /// One publisher at a time per package.
    fn lock(&self, name: &str) -> Result<LockGuard, String> {
        let p = self.root.join("index").join(format!(".{name}.lock"));
        std::fs::create_dir_all(self.root.join("index")).map_err(|e| e.to_string())?;
        std::fs::OpenOptions::new().write(true).create_new(true).open(&p).map_err(|_| format!("{name} is being published by someone else (or {} was left behind)", p.display()))?;
        Ok(LockGuard(p))
    }
}

struct LockGuard(PathBuf);

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or("no folder")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp = dir.join(format!(".{}.tmp{}", path.file_name().unwrap_or_default().to_string_lossy(), std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

// ── Archives ───────────────────────────────────────────────────────────

/// A package's files (the ones its hash covers) as one archive:
/// `ZPK1\n`, then for each file in sorted order its path, a newline, its
/// length in bytes, a newline, the bytes and a newline.
pub fn pack(dir: &Path) -> Result<Vec<u8>, String> {
    let mut files = vec![];
    collect_files(dir, dir, &mut files)?;
    files.sort();
    let mut out = ARCHIVE_MAGIC.to_vec();
    for rel in files {
        let bytes = std::fs::read(dir.join(&rel)).map_err(|e| format!("{rel}: {e}"))?;
        out.extend_from_slice(rel.as_bytes());
        out.push(b'\n');
        out.extend_from_slice(bytes.len().to_string().as_bytes());
        out.push(b'\n');
        out.extend_from_slice(&bytes);
        out.push(b'\n');
    }
    Ok(out)
}

/// Unpack an archive into `dir`, refusing paths that would leave it.
pub fn unpack(bytes: &[u8], dir: &Path) -> Result<(), String> {
    let bad = || "a damaged package archive".to_string();
    let mut rest = bytes.strip_prefix(ARCHIVE_MAGIC).ok_or_else(bad)?;
    let line = |rest: &mut &[u8]| -> Result<String, String> {
        let at = rest.iter().position(|b| *b == b'\n').ok_or_else(bad)?;
        let s = String::from_utf8(rest[..at].to_vec()).map_err(|_| bad())?;
        *rest = &rest[at + 1..];
        Ok(s)
    };
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    while !rest.is_empty() {
        let rel = line(&mut rest)?;
        if !safe_relative(&rel) || rel.contains('\0') || rel.split('/').any(|p| p.is_empty() || p == ".") {
            return Err(format!("a package archive with an unsafe path: {rel}"));
        }
        let len: usize = line(&mut rest)?.parse().map_err(|_| bad())?;
        if rest.len() < len + 1 || rest[len] != b'\n' {
            return Err(bad());
        }
        let target = dir.join(&rel);
        if let Some(p) = target.parent() {
            std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        std::fs::write(&target, &rest[..len]).map_err(|e| format!("{rel}: {e}"))?;
        rest = &rest[len + 1..];
    }
    Ok(())
}

/// What a dependency spec in `zap.json` asks for, checked.
pub fn check_dependency(name: &str, d: &Dependency) -> Result<(), String> {
    match d.source() {
        Source::Path(p) if p.trim().is_empty() => Err(format!("dependency {name} has no path")),
        Source::Path(_) => Ok(()),
        Source::Registry { req, .. } => Req::parse(req).map(|_| ()).map_err(|e| format!("dependency {name}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn requirements() {
        let m = |r: &str, ver: &str| Req::parse(r).unwrap().matches(&v(ver));
        assert!(m("^1.2", "1.9.0") && !m("^1.2", "2.0.0") && !m("^1.2", "1.1.9"));
        assert!(m("1.2.3", "1.2.3") && m("1.2.3", "1.4.0") && !m("1.2.3", "1.2.2"));
        assert!(m("^0.2.3", "0.2.9") && !m("^0.2.3", "0.3.0"));
        assert!(m("^0.0.3", "0.0.3") && !m("^0.0.3", "0.0.4"));
        assert!(m("~1.2.3", "1.2.9") && !m("~1.2.3", "1.3.0") && m("~1", "1.9.9"));
        assert!(m(">=1.0, <2.0", "1.5.0") && !m(">=1.0, <2.0", "2.0.0"));
        assert!(m("=1.2.3", "1.2.3") && !m("=1.2.3", "1.2.4") && m("*", "9.9.9"));
        assert!(!m("^1.0", "1.1.0-beta") && m("=1.1.0-beta", "1.1.0-beta") && m(">=1.1.0-beta", "1.1.0-beta"));
        assert!(v("1.0.0") > v("1.0.0-rc") && v("1.10.0") > v("1.9.0"));
        for bad in ["", "abc", "1.2.3.4", "^", ">=x", "1..2"] {
            assert!(Req::parse(bad).is_err(), "{bad}");
        }
        assert!(is_version_req("^1.2") && is_version_req("1.0") && !is_version_req("../geo") && !is_version_req("geo"));
    }

    #[test]
    fn archives_round_trip_and_refuse_escapes() {
        let src = std::env::temp_dir().join(format!("zpk-src-{}", std::process::id()));
        let dst = std::env::temp_dir().join(format!("zpk-dst-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&dst);
        std::fs::create_dir_all(src.join("src")).unwrap();
        std::fs::write(src.join("zap.json"), "{}\n").unwrap();
        std::fs::write(src.join("src/a.zxx"), "fn a() {}\n\n").unwrap();
        std::fs::write(src.join("bin.dat"), [0u8, 10, 255, 10]).unwrap();
        unpack(&pack(&src).unwrap(), &dst).unwrap();
        assert_eq!(hash_dir(&src).unwrap(), hash_dir(&dst).unwrap());
        let evil = [ARCHIVE_MAGIC, b"../x\n1\nA\n"].concat();
        assert!(unpack(&evil, &dst).unwrap_err().contains("unsafe path"));
        assert!(unpack(b"ZPK1\nshort\n99\nab\n", &dst).is_err());
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&dst);
    }
}
