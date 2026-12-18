//! `wpp` — Wetstone plus plus: build a Zsharpend project to machine code.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

const HELP: &str = "wpp — Wetstone plus plus, the native Zsharpend compiler

USAGE
  wpp <project.wtf | folder> <script.cps> [-o out.zzz] [--embed] [--run]

  <project.wtf>  the project's Whetstone Translation File (or its folder)
  <script.cps>   the compiler plus script: target, output file, checks
  -o <file>      where to write the .zzz (overrides the .cps)
  --embed        build an embedded .zzz (as with output.mode = \"embed\")
  --run          run the .zzz after building it

The .zzz is a standalone x86-64 Linux executable. wpp checks the project
as `whetstone check` does, then compiles it; anything it can't compile
natively yet is an error naming the line, unless the .cps sets
output.mode = \"embed\" (the program's bundle inside a copy of the engine,
with every script extender) or \"auto\" (native when it can, else embed).";

fn main() -> ExitCode {
    // an embedded .zzz is a copy of wpp carrying a program: run it
    if let Some(code) = whetstone::embed::run_if_embedded() {
        return code;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("wpp: {e}");
            ExitCode::from(1)
        }
    }
}

fn run(args: &[String]) -> Result<ExitCode, String> {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{HELP}");
        return Ok(ExitCode::SUCCESS);
    }
    let mut pos = vec![];
    let mut out = None;
    let mut go = false;
    let mut embed = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-o" => {
                out = Some(PathBuf::from(args.get(i + 1).ok_or("-o needs a file")?));
                i += 1;
            }
            "--run" => go = true,
            "--embed" => embed = true,
            a if a.starts_with('-') => return Err(format!("unknown option {a} (see wpp --help)")),
            a => pos.push(a.to_string()),
        }
        i += 1;
    }
    let [wtf, cps] = pos.as_slice() else {
        return Err("wpp needs a .wtf (or project folder) and a .cps (see wpp --help)".into());
    };
    let b = wpp::build_with(Path::new(wtf), Path::new(cps), out.as_deref(), embed.then_some("embed"))?;
    for w in &b.warnings {
        eprintln!("{w}");
    }
    let how = if b.embedded { ", embedded" } else { ", native" };
    eprintln!("wpp: wrote {} ({} bytes{how})", b.file.display(), b.bytes);
    if go {
        let status = std::process::Command::new(std::fs::canonicalize(&b.file).map_err(|e| e.to_string())?).status().map_err(|e| e.to_string())?;
        return Ok(ExitCode::from(status.code().unwrap_or(1) as u8));
    }
    Ok(ExitCode::SUCCESS)
}
