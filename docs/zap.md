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
| `zap add <name>[@<requirement>]` | depend on a registry package (default: `^` its newest version) |
| `zap publish` | check the package and publish its version to the registry |
| `zap yank <name>@<version> [--undo]` | hide a published version from new resolutions |
| `zap install` | resolve dependencies and check them against `zap.lock` |
| `zap install <folder>` | install a package for every project (`~/.zsharpend/modules`) |
| `zap uninstall <name>` | remove an installed package |
| `zap update` | re-resolve dependencies and rewrite `zap.lock` |
| `zap list [--installed]`, `zap info [name]`, `zap search <words>` | look around (the registry too) |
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

Fields: `name` (a letter, then letters, digits, `-` and `_`), `version` (`MAJOR.MINOR.PATCH`), `entry` (a `.zxx` inside the package), optional `description`, `host`, `extenders`, `kind` (`app` or `module`) and `dependencies`. Unknown fields are errors, so typos don't pass silently.

A dependency is a folder (`"../geo"` or `{ "path": "…" }`) or a version requirement from a registry (`"^1.2"` or `{ "version": "^1.2", "registry": "…" }`). Requirements: `1.2.3` and `^1.2.3` mean compatible (`>=1.2.3, <2.0.0`; below 1.0 the minor version counts as the major), `~1.2.3` means `>=1.2.3, <1.3.0`, `=1.2.3` exactly, `*` anything, and `>`, `>=`, `<`, `<=` compare; join several with `,`. Pre-releases (`1.3.0-beta`) are only chosen when a requirement names them.

Programs import a dependency by name: `import geo`, then `geo.area(…)`. Dependencies of dependencies are resolved too.

## zap.lock

`zap.lock` records every resolved package with its version, folder and a SHA-256 hash of its files. ZAP writes it when it's missing or the set of dependencies changes, and warns when a locked package's files changed (`zap update` records the change). Cycles, two packages with one name, a dependency pointing back at the project, and a folder whose package has another name are errors.

## Registries

A registry is a folder, so it needs no server: a shared or synced folder, a mounted drive, or a git checkout of one.

```text
<registry>/index/<name>.json                 every published version, its hash and dependencies
<registry>/packages/<name>/<name>-<ver>.zpk  one archive per version
```

ZAP uses `--registry <folder>` (or a dependency's own `"registry"`), else `$ZAP_REGISTRY`, else `~/.zsharpend/registry`.

* `zap publish` checks the package first. A published package's dependencies must be registry versions (a folder only exists on your machine), and a version, once published, never changes: publishing it again is refused.
* Resolution takes, for each package, the version in `zap.lock` when it still matches, else the newest matching version that isn't yanked. One version of each package is used; when two packages need versions no single one satisfies, ZAP names both and stops.
* `zap yank` hides a version from new resolutions; projects whose `zap.lock` has it keep working.
* Archives are unpacked into a cache (`$ZAP_CACHE`, or `~/.zsharpend/cache`) and their files re-hashed against the registry's hash and `zap.lock` before use: a tampered or damaged archive is refused.

## Not yet

Registries are folders: there's no HTTP transport yet (clone or mount a shared registry instead). Resolution doesn't backtrack: it picks the newest match first and reports a conflict instead of searching older versions. Dependencies are trusted, not sandboxed.
