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

[checks]
overflow = true          # stop with "number too large", as Whetstone does
```

An unknown key, or a target wpp can't build, is an error.

## What it compiles

wpp checks the project as `whetstone check` does, so the same errors stop the build. Then it compiles:

- whole numbers, `bool`s and text, with each value's type fixed at compile time;
- `let`, `const`, typed declarations, assignment and `+=` and the like, top-level variables;
- `+ - * / % **` (Euclidean `/` and `%` as in Whetstone), comparisons, `&&`, `||`, `!`, `? :`, and `==` on text;
- `if`, `while`, `for` over `a..b`, `a..=b` and `range(…)`, `break`, `continue`, HolyC `switch`;
- functions and recursion: a parameter is a whole number unless it's annotated (`name: str`, `flag: bool`), and a return type is inferred from the first `return`;
- `Print`/`Printl`, printing statements with `%d %i %u %x %c %s %%`, `${…}` in printed text;
- [`canv`](library-builtins.md) and [`void`](reference-statements.md);
- `#include`.

Anything else (floats, lists, maps, structs, enums, `match`, lambdas, modules, script extenders, extensions, other hosts) is refused with the line it's on. Run that program with Whetstone instead. Overflow and division by zero stop the program with the same message as Whetstone.
