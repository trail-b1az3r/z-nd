# wpp: native code

**wpp** (Wetstone plus plus) is Zsharpend's second, optional compiler. Whetstone checks a project and runs it on the Zsharpend engine. wpp builds the same project into machine code: a `.zzz` file, a standalone x86-64 Linux executable that needs neither Whetstone nor any library.

```sh
cargo install --path crates/wpp
wpp orbit.wtf release.cps          # writes build/orbit.zzz
./build/orbit.zzz
wpp orbit.wtf release.cps --run    # build, then run
```

wpp needs two files: the project's [.wtf](wtf.md) (Whetstone Translation File), which says what the program is, and a `.cps` (compiler plus script), which says how to build it. `-o file.zzz` overrides the output file.

## The .cps file

A `.cps` is TOML. Every section and key is optional:

```toml
[target]
arch = "x86_64"          # the only architecture so far
os = "linux"             # the only system so far

[output]
file = "build/orbit.zzz" # relative to the .cps; default <build.out>/<name>.zzz
mode = "native"          # native (default), embed or auto: see below
runtime = "wpp"          # embed only: the engine to copy (default: this wpp)

[checks]
overflow = true          # stop with "number too large", as Whetstone does
```

An unknown key, or a target wpp can't build, is an error.

## What it compiles

wpp checks the project as `whetstone check` does, so the same errors stop the build. Then it compiles:

- whole numbers, floats, `bool`s, text and lists, with each value's type fixed at compile time;
- `let`, `const`, typed declarations, assignment and `+=` and the like, top-level variables;
- `+ - * / % **` (Euclidean `/` and `%` as in Whetstone), comparisons, `&&`, `||`, `!`, `? :`, and `==` on text. Whole numbers mix with floats as they do in Whetstone;
- `int`, `float`, `abs`, `floor`, `ceil`, `round`, `sqrt`, `min` and `max` of two numbers, `len`;
- lists: `[a, b]`, `xs[i]` and `xs[-1]`, `xs[i] = v`, `push`/`xs.push`, `pop`, `+`, `for x in xs`, `for i, x in xs`, nested lists such as `list<list<int>>`;
- `if`, `while`, `for` over ranges, whole numbers and lists, `break`, `continue`, HolyC `switch`;
- functions and recursion. A parameter without a type takes the type of the first call's argument, and a return type comes from the first `return`;
- `Print`/`Printl`, printing statements with `%d %i %u %x %c %s %f %.Nf %%`, and `${…}` in printed text;
- [`canv`](library-builtins.md) and [`void`](reference-statements.md);
- `#include`.

Floats print exactly as Whetstone prints them: the shortest digits that read back as the same number, and `%.Nf` correctly rounded. Errors such as overflow, division by zero and an index outside a list stop the program with the same message as Whetstone.

### Differences from Whetstone

- **A list holds one type.** `[1.5, 2]` and pushing `2` into a list of floats are refused: write `2.0`. A `let xs = []` takes its element type from the first `push` that follows it; otherwise write `let xs: list<int> = []`.
- **A variable keeps its type.** Assigning a whole number to a float variable is refused (`total = 0.0`, not `total = 0`). A typed declaration, parameter or return type (`x: float`) converts a whole number.
- **Powers.** `x ** n` with a float result is computed by repeated multiplication, so it can differ from Whetstone's in the last digit. The exponent has to be a whole number.
- **`pop` of an empty list** stops the program instead of giving `null`.
- **Memory.** Lists are never freed: there's no garbage collector yet, so a program that builds lists in a long loop keeps using more memory.

Anything else (maps, structs, enums, `match`, lambdas, slices, comprehensions, modules, script extenders, extensions, other hosts) is refused with the line it's on. Run that program with Whetstone instead.

## Embedded programs

A program that uses something the native compiler doesn't cover yet (maps, structs, lambdas, modules, [plugins](plugins.md) such as `os`) can still be built into one `.zzz`. With `mode = "embed"` in the `.cps` (or `wpp … --embed`), wpp checks and compiles the project as usual, then writes a copy of its own executable with the program's compiled bundle attached. When the `.zzz` runs, it finds the bundle and runs it on the built-in engine, with every built-in plugin and every argument passed through:

```toml
[output]
file = "build/spire.zzz"
mode = "embed"
```

```sh
wpp . spire.cps            # wpp: wrote build/spire.zzz (6899328 bytes, embedded)
./build/spire.zzz -c 'echo hi'
```

An embedded `.zzz` is a native executable that needs neither Whetstone nor the source files, and it starts without recompiling. Its code runs on Zsharpend's bytecode engine rather than as machine code, so it runs at Whetstone's speed, not the native compiler's. `mode = "auto"` compiles to machine code when it can and embeds when it can't. The `.zzz` is written beside the old one and then renamed over it, so a copy that's running isn't changed under it.
