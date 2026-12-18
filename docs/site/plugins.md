# Plugins

"Plugin" is the everyday word for anything that adds to Zsharpend without changing the language. There are four kinds. Pick by what you need:

| Kind | Written in | You get it with | Good for |
|---|---|---|---|
| Built-in plugins | Rust, shipped in Whetstone | `[extenders] use = [...]` | `nd`, `gfx3d`, `os`, `apps` |
| [Modules](extending.md#modules) | `.zxx` | `import name` | sharing functions, types and constants |
| [Extensions](extending.md#extensions) | `.zxx` | `[extensions] use = [...]` | code and `on` handlers in every program that lists them |
| [Script extenders](extending.md#script-extenders) | Rust | `[extenders] use = [...]` | new modules and globals, passes over the syntax tree |

## Built-in plugins

These come with Whetstone. `whetstone extenders` lists them:

| Plugin | What it adds |
|---|---|
| [nd](library-nd.md) | n-dimensional arrays |
| [gfx3d](library-gfx3d.md) | 3D meshes, cameras and rendering |
| [os](library-os.md) | the terminal, processes, files and environment |
| [apps](library-apps.md) | desktop apps: list, find, launch, open; notifications; XDG folders |

A project turns one on in its [.wtf](wtf.md), then imports its module:

```toml
[extenders]
use = ["os", "apps"]
```

```text
import apps
fn Main() { apps.notify("hello from Zsharpend") }
```

`os` and `apps` leave the sandbox: a program that lists either is a real program, with no time or step budget.

## Writing a module plugin

A module plugin is a folder with a `module.wtf` and `.zxx` code. This is the easiest kind to write and share.

```text
greet/
  module.wtf
  greet.zxx
```

```toml
# module.wtf
[module]
name = "greet"
version = "0.1.0"
entry = "greet.zxx"
```

```text
// greet.zxx
fn hello(who) { return "hello, " + who }
```

Use it from a project's `modules/greet/` folder, or install it for every project:

```sh
whetstone install greet       # → ~/.zsharpend/modules/greet
whetstone list                # what's installed
whetstone uninstall greet
```

Then `import greet` and call `greet.hello("you")`.

## Writing an extension plugin

An extension is the same folder with `kind = "extension"` in its `module.wtf`. Its code is merged into every program that lists it, and its `on start` and `on exit` handlers run around `Main()`. See [Extensions](extending.md#extensions).

## Writing a native plugin

When `.zxx` can't do it (a new data type, fast numeric code, a system call), write a [script extender](extending.md#script-extenders) in Rust: implement `zsharpend::extend::Extender`, return your module from `modules()`, and add it to Whetstone's `extenders()` list. `crates/zsharpend-os/src/apps.rs` is a short, complete example. Rust can't load native code safely at run time, so a native plugin is compiled into Whetstone (and into anything [wpp](wpp.md) embeds), not dropped in as a file.

## Plugins and wpp

wpp's native compiler doesn't compile plugins yet. Build a program that uses them with `output.mode = "embed"` (or `"auto"`) in its `.cps`, and the `.zzz` carries the engine and every built-in plugin. See [wpp](wpp.md#embedded-programs).
