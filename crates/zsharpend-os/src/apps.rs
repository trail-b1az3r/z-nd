//! **apps** — the desktop's applications, for Zsharpend programs: list and
//! find what's installed (freedesktop `.desktop` entries), launch an app,
//! open a file or link with its default app, send a notification, and the
//! XDG folders an app keeps its config, data and cache in.
//!
//! ```text
//! import apps
//! for a in apps.find("firefox") { Printl(a.name, " ", a.id) }
//! apps.launch("firefox", "https://example.com")
//! apps.notify("Done", "the build finished")
//! Printl(apps.config_dir("spire"))     // ~/.config/spire
//! ```
//!
//! Like `os`, it leaves the sandbox, so a program has to list it:
//! `[extenders] use = ["apps"]`.

use std::process::{Command, Stdio};

use zsharpend::extend::{namespace, Extender};
use zsharpend::{Interp, Value};

use super::{list_of, map_of, need_str, which};

type R = Result<Value, String>;

/// The `apps` script extender.
pub struct Apps;

fn home() -> String {
    std::env::var("HOME").unwrap_or_else(|_| ".".into())
}

fn xdg(var: &str, fallback: &str) -> String {
    match std::env::var(var) {
        Ok(v) if v.starts_with('/') => v,
        _ => format!("{}/{fallback}", home()),
    }
}

/// Folders that hold `.desktop` files, most important first.
fn app_dirs() -> Vec<String> {
    let mut dirs = vec![format!("{}/applications", xdg("XDG_DATA_HOME", ".local/share"))];
    let data = std::env::var("XDG_DATA_DIRS").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    for d in data.split(':').filter(|d| !d.is_empty()) {
        dirs.push(format!("{}/applications", d.trim_end_matches('/')));
    }
    dirs.push(format!("{}/.local/share/flatpak/exports/share/applications", home()));
    dirs.push("/var/lib/flatpak/exports/share/applications".into());
    dirs
}

#[derive(Clone, Default)]
struct App {
    id: String,
    path: String,
    name: String,
    generic: String,
    comment: String,
    exec: String,
    icon: String,
    terminal: bool,
    categories: Vec<String>,
    keywords: Vec<String>,
    hidden: bool,
}

/// The `[Desktop Entry]` group of a `.desktop` file.
fn parse_desktop(id: String, path: String, text: &str) -> App {
    let mut a = App { id, path, ..App::default() };
    let mut in_entry = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim().to_string());
        let list = |v: &str| v.split(';').filter(|s| !s.is_empty()).map(str::to_string).collect::<Vec<_>>();
        match k {
            "Name" => a.name = v,
            "GenericName" => a.generic = v,
            "Comment" => a.comment = v,
            "Exec" => a.exec = v,
            "Icon" => a.icon = v,
            "Terminal" => a.terminal = v == "true",
            "Categories" => a.categories = list(&v),
            "Keywords" => a.keywords = list(&v),
            "NoDisplay" | "Hidden" if v == "true" => a.hidden = true,
            "Type" if v != "Application" => a.hidden = true,
            _ => {}
        }
    }
    a
}

fn walk(dir: &str, prefix: &str, out: &mut Vec<(String, String)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut names: Vec<_> = rd.flatten().collect();
    names.sort_by_key(|e| e.file_name());
    for e in names {
        let name = e.file_name().to_string_lossy().to_string();
        let path = format!("{dir}/{name}");
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            walk(&path, &format!("{prefix}{name}-"), out);
        } else if let Some(stem) = name.strip_suffix(".desktop") {
            out.push((format!("{prefix}{stem}"), path));
        }
    }
}

/// Every installed app (the first file found for an id wins, as on the desktop).
fn all_apps(include_hidden: bool) -> Vec<App> {
    let mut seen = std::collections::HashSet::new();
    let mut apps = vec![];
    for d in app_dirs() {
        let mut files = vec![];
        walk(&d, "", &mut files);
        for (id, path) in files {
            if !seen.insert(id.clone()) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            let a = parse_desktop(id, path, &text);
            if include_hidden || !a.hidden {
                apps.push(a);
            }
        }
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

fn to_value(a: &App) -> Value {
    map_of(vec![
        ("id", Value::str(&a.id)),
        ("name", Value::str(&a.name)),
        ("generic", Value::str(&a.generic)),
        ("comment", Value::str(&a.comment)),
        ("exec", Value::str(&a.exec)),
        ("icon", Value::str(&a.icon)),
        ("terminal", Value::Bool(a.terminal)),
        ("categories", list_of(a.categories.clone())),
        ("keywords", list_of(a.keywords.clone())),
        ("path", Value::str(&a.path)),
    ])
}

/// How well `a` matches `q` (0: not at all).
fn score(a: &App, q: &str) -> u32 {
    let q = q.to_lowercase();
    let (id, name) = (a.id.to_lowercase(), a.name.to_lowercase());
    if id == q || name == q || id.rsplit('.').next() == Some(&q) {
        return 4;
    }
    if name.starts_with(&q) || id.contains(&q) {
        return 3;
    }
    if name.contains(&q) {
        return 2;
    }
    let more = [&a.generic, &a.comment].into_iter().chain(&a.keywords).chain(&a.categories);
    if more.into_iter().any(|s| s.to_lowercase().contains(&q)) {
        return 1;
    }
    0
}

fn find(q: &str) -> Vec<App> {
    let mut hits: Vec<(u32, App)> = all_apps(false).into_iter().map(|a| (score(&a, q), a)).filter(|(s, _)| *s > 0).collect();
    hits.sort_by(|x, y| y.0.cmp(&x.0).then(x.1.name.to_lowercase().cmp(&y.1.name.to_lowercase())));
    hits.into_iter().map(|(_, a)| a).collect()
}

/// The best app for an id or a name.
fn resolve(q: &str) -> Option<App> {
    let q = q.strip_suffix(".desktop").unwrap_or(q);
    all_apps(true).into_iter().find(|a| a.id == q).or_else(|| find(q).into_iter().next())
}

/// `Exec=` as an argv, with its field codes filled from `files`.
fn exec_argv(a: &App, files: &[String]) -> Vec<String> {
    let mut words = vec![];
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    let mut chars = a.exec.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            '\\' if quoted => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            c if c.is_whitespace() && !quoted => {
                if any || !cur.is_empty() {
                    words.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        words.push(cur);
    }
    let mut out = vec![];
    let mut used = false;
    for w in words {
        match w.as_str() {
            "%f" | "%u" => {
                used = true;
                out.extend(files.first().cloned());
            }
            "%F" | "%U" => {
                used = true;
                out.extend(files.iter().cloned());
            }
            "%i" if !a.icon.is_empty() => out.extend(["--icon".into(), a.icon.clone()]),
            "%c" => out.push(a.name.clone()),
            "%k" => out.push(a.path.clone()),
            "%i" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => {}
            _ => out.push(w.replace("%%", "\u{0}").replace("%c", &a.name).replace("%k", &a.path).replace('\u{0}', "%")),
        }
    }
    if !used {
        out.extend(files.iter().cloned());
    }
    out
}

/// Start a program in the background, detached from this one; its pid.
fn spawn(argv: &[String]) -> Result<i64, String> {
    let (prog, rest) = argv.split_first().ok_or("nothing to run")?;
    let mut cmd = Command::new(prog);
    cmd.args(rest).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let child = cmd.spawn().map_err(|e| format!("{prog}: {e}"))?;
    Ok(child.id() as i64)
}

fn launch(q: &str, files: Vec<String>) -> R {
    let a = resolve(q).ok_or_else(|| format!("apps.launch: there's no app called \"{q}\""))?;
    let mut argv = exec_argv(&a, &files);
    if argv.is_empty() {
        return Err(format!("apps.launch: {} has no command to run", a.id));
    }
    if a.terminal {
        let term = std::env::var("TERMINAL").ok().filter(|t| which(t).is_some()).or_else(|| {
            ["kitty", "foot", "alacritty", "wezterm", "konsole", "gnome-terminal", "xterm"].iter().find(|t| which(t).is_some()).map(|t| t.to_string())
        });
        let term = term.ok_or("apps.launch: this app runs in a terminal, and no terminal was found (set $TERMINAL)")?;
        let mut t = vec![term.clone()];
        if term.ends_with("gnome-terminal") {
            t.push("--".into());
        } else if !term.ends_with("kitty") && !term.ends_with("foot") {
            t.push("-e".into());
        }
        t.append(&mut argv);
        argv = t;
    }
    Ok(Value::Int(spawn(&argv)?))
}

fn first_of(tools: &[&str]) -> Option<String> {
    tools.iter().find(|t| which(t).is_some()).map(|t| t.to_string())
}

/// Is a program with this name running (matched on /proc/<pid>/comm)?
fn running(name: &str) -> Vec<i64> {
    let mut pids = vec![];
    let Ok(rd) = std::fs::read_dir("/proc") else { return pids };
    for e in rd.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<i64>() else { continue };
        if let Ok(comm) = std::fs::read_to_string(format!("/proc/{pid}/comm")) {
            if comm.trim() == name {
                pids.push(pid);
            }
        }
    }
    pids.sort();
    pids
}

fn dir_for(var: &str, fallback: &str, a: &[Value]) -> Value {
    let base = xdg(var, fallback);
    match a.first() {
        Some(Value::Str(s)) if !s.is_empty() => Value::str(&format!("{base}/{s}")),
        _ => Value::str(&base),
    }
}

fn module() -> Value {
    let f = |name: &str, body: fn(&mut Interp, Vec<Value>) -> R| (name.to_string(), Value::native(&format!("apps.{name}"), body));
    let items: Vec<(String, Value)> = vec![
        f("list", |_, a| Ok(Value::list(all_apps(a.first().is_some_and(|v| v.truthy())).iter().map(to_value).collect()))),
        f("find", |_, a| Ok(Value::list(find(&need_str(&a, 0, "apps.find")?).iter().map(to_value).collect()))),
        f("get", |_, a| Ok(resolve(&need_str(&a, 0, "apps.get")?).map(|x| to_value(&x)).unwrap_or(Value::Null))),
        f("command", |_, a| {
            let app = resolve(&need_str(&a, 0, "apps.command")?).ok_or("apps.command: no such app")?;
            let files: Vec<String> = a.iter().skip(1).map(|v| v.to_string()).collect();
            Ok(list_of(exec_argv(&app, &files)))
        }),
        f("launch", |_, a| {
            let q = need_str(&a, 0, "apps.launch")?;
            launch(&q, a.iter().skip(1).map(|v| v.to_string()).collect())
        }),
        f("open", |_, a| {
            let target = need_str(&a, 0, "apps.open")?;
            let tool = first_of(&["xdg-open", "gio", "open"]).ok_or("apps.open: no opener found (install xdg-utils)")?;
            let argv = if tool == "gio" { vec![tool, "open".into(), target] } else { vec![tool, target] };
            Ok(Value::Int(spawn(&argv)?))
        }),
        f("notify", |_, a| {
            let title = need_str(&a, 0, "apps.notify")?;
            let tool = first_of(&["notify-send"]).ok_or("apps.notify: notify-send isn't installed (libnotify)")?;
            let mut argv = vec![tool, "-a".into(), "Zsharpend".into(), title];
            if let Some(b) = a.get(1).filter(|v| !matches!(v, Value::Null)) {
                argv.push(b.to_string());
            }
            let ok = Command::new(&argv[0]).args(&argv[1..]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
            Ok(Value::Bool(ok))
        }),
        f("running", |_, a| Ok(Value::list(running(&need_str(&a, 0, "apps.running")?).into_iter().map(Value::Int).collect()))),
        f("config_dir", |_, a| Ok(dir_for("XDG_CONFIG_HOME", ".config", &a))),
        f("data_dir", |_, a| Ok(dir_for("XDG_DATA_HOME", ".local/share", &a))),
        f("cache_dir", |_, a| Ok(dir_for("XDG_CACHE_HOME", ".cache", &a))),
        f("state_dir", |_, a| Ok(dir_for("XDG_STATE_HOME", ".local/state", &a))),
        f("dirs", |_, _| Ok(list_of(app_dirs()))),
    ];
    namespace(items.iter().map(|(k, v)| (k.as_str(), v.clone())).collect())
}

impl Extender for Apps {
    fn name(&self) -> &str {
        "apps"
    }
    fn about(&self) -> &str {
        "desktop apps: list, find, launch and open; notifications; XDG folders"
    }
    fn modules(&self, _it: &mut Interp) -> Vec<(String, Value)> {
        vec![("apps".into(), module())]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exec_field_codes() {
        let a = parse_desktop("x".into(), "/a/x.desktop".into(), "[Desktop Entry]\nType=Application\nName=X App\nExec=\"/opt/x app/x\" --new %U\n");
        assert_eq!(exec_argv(&a, &["f1".into(), "f2".into()]), vec!["/opt/x app/x", "--new", "f1", "f2"]);
        let b = parse_desktop("y".into(), "/a/y.desktop".into(), "[Desktop Entry]\nExec=y\nNoDisplay=true\n");
        assert!(b.hidden);
        assert_eq!(exec_argv(&b, &["f".into()]), vec!["y", "f"]);
    }
}
