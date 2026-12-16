# ZAP, the Zsharpend package tool

ZAP makes, builds, tests and runs Zsharpend packages, and keeps their dependencies reproducible. It runs programs in-process through Whetstone, so it is the only command you need.

```sh
cargo install --path crates/zap
zap new hello && cd hello && zap run
zap run script.zxx        # one file, no package needed
```

## Commands

| Command | What it does |
|---|---|
| `zap new <folder> [--template app\|lib\|script]` | make a package in a new folder |
| `zap init [name] [--template …]` | make a package in this folder |
| `zap run [file] [-- args]` | build and run the entry (or `file`, or a built `.wsb`) |
| `zap run --tree` | run on the tree-walking interpreter instead of the bytecode VM (the default) |
| `zap build` | write `build/<name>.wsb` |
| `zap check` | check the package and its dependencies |
| `zap test` | run `tests/*.zxx`, comparing with `tests/<name>.expected` when present |
| `zap add <name> <folder>` / `zap remove <name>` | depend on a local package, or stop |
| `zap install` | resolve dependencies and check them against `zap.lock` |
| `zap install <folder>` | install a package for every project (`~/.zsharpend/modules`) |
| `zap uninstall <name>` | remove an installed package |
| `zap update` | re-resolve dependencies and rewrite `zap.lock` |
| `zap list [--installed]`, `zap info [name]`, `zap search <words>` | look around |
| `zap clean` | delete `build/` |

Templates: `app` (a `Main()` program with a module and a test), `lib` (a module other packages import) and `script` (top-level code).

## zap.json

```json
{
  "name": "app1",
  "version": "0.1.0",
  "entry": "src/main.zxx",
  "kind": "app",
  "dependencies": { "geo": "../geo" }
}
```

Fields: `name` (a letter, then letters, digits, `-` and `_`), `version` (`MAJOR.MINOR.PATCH`), `entry` (a `.zxx` inside the package), optional `description`, `host`, `extenders`, `kind` (`app` or `module`) and `dependencies` (folder paths, as `"path"` or `{ "path": "…" }`). Unknown fields are errors, so typos don't pass silently.

Programs import a dependency by name: `import geo`, then `geo.area(…)`. Dependencies of dependencies are resolved too.

## zap.lock

`zap.lock` records every resolved package with its version, folder and a SHA-256 hash of its files. ZAP writes it when it's missing or the set of dependencies changes, and warns when a locked package's files changed (`zap update` records the change). Cycles, two packages with one name, a dependency pointing back at the project, and a folder whose package has another name are errors.

## Not yet

There's no registry: `zap publish` says so. Dependencies are local folders and are trusted, not sandboxed.
