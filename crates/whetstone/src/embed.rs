//! Bundles carried inside an executable.
//!
//! `wpp` with `mode = "embed"` writes a `.zzz` that is a copy of a runtime
//! (wpp or Whetstone itself, machine code with the engine and every script
//! extender) followed by the program's bundle and a 16-byte trailer:
//! the bundle's length as a little-endian u64, then [`MAGIC`]. On start
//! the runtime calls [`run_if_embedded`]: with a trailer present it runs
//! that bundle, passing every command-line argument to the program.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::ExitCode;

use crate::{Bundle, RunOptions};

/// The last eight bytes of an executable that carries a bundle.
pub const MAGIC: &[u8; 8] = b"ZZZWSB01";

/// The bundle appended to the executable at `exe`, if it has one.
pub fn read_embedded(exe: &Path) -> Option<Bundle> {
    let mut f = std::fs::File::open(exe).ok()?;
    let size = f.metadata().ok()?.len();
    if size < 16 {
        return None;
    }
    f.seek(SeekFrom::Start(size - 16)).ok()?;
    let mut tail = [0u8; 16];
    f.read_exact(&mut tail).ok()?;
    if &tail[8..] != MAGIC {
        return None;
    }
    let len = u64::from_le_bytes(tail[..8].try_into().ok()?);
    if len + 16 > size {
        return None;
    }
    f.seek(SeekFrom::Start(size - 16 - len)).ok()?;
    let mut buf = vec![0u8; len as usize];
    f.read_exact(&mut buf).ok()?;
    Bundle::from_json(std::str::from_utf8(&buf).ok()?).ok()
}

/// The size of `exe` without an appended bundle (the runtime's own bytes).
pub fn runtime_len(exe: &[u8]) -> usize {
    let n = exe.len();
    if n >= 16 && &exe[n - 8..] == MAGIC {
        let len = u64::from_le_bytes(exe[n - 16..n - 8].try_into().unwrap()) as usize;
        if len + 16 <= n {
            return n - 16 - len;
        }
    }
    n
}

/// `runtime` (an executable's bytes) with `bundle` appended.
pub fn attach(runtime: &[u8], bundle: &Bundle) -> Vec<u8> {
    let json = bundle.to_json();
    let mut out = runtime[..runtime_len(runtime)].to_vec();
    out.extend_from_slice(json.as_bytes());
    out.extend_from_slice(&(json.len() as u64).to_le_bytes());
    out.extend_from_slice(MAGIC);
    out
}

/// Runs the bundle this executable carries; `None` when it carries none.
pub fn run_if_embedded() -> Option<ExitCode> {
    let exe = std::env::current_exe().ok()?;
    let bundle = read_embedded(&exe)?;
    let mut argv = std::env::args_os().map(|a| a.to_string_lossy().into_owned());
    zsharpend_os::set_program_argv0(argv.next().unwrap_or_default());
    zsharpend_os::set_program_args(argv.collect());
    // the same deep stack `whetstone run` gives programs
    let worker = std::thread::Builder::new().stack_size(1 << 30).spawn(move || {
        let opts = RunOptions { page_url: None, page_title: None, seed: None, vm: false, tree: false, live: true };
        match bundle.run(&opts) {
            Ok(p) => {
                print!("{}", p.output());
                let _ = std::io::stdout().flush();
                ExitCode::SUCCESS
            }
            Err(b) => {
                let (p, e) = *b;
                if let Some(p) = p {
                    print!("{}", p.output());
                    let _ = std::io::stdout().flush();
                }
                eprintln!("error: {e}");
                ExitCode::from(1)
            }
        }
    });
    Some(match worker.map(|h| h.join()) {
        Ok(Ok(code)) => code,
        _ => ExitCode::from(101),
    })
}
