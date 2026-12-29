# naturalc — Language & Compiler Feature Support

✅ supported · 🟡 partial/restricted support · ❌ not supported

For the full contract and rationale behind each row, see `SPEC.md`.

## Language

### Types

| Type | Support |
|---|---|
| `i64` | ✅ |
| `f64` | ✅ |
| `bool` | ✅ |
| `byte` (`i8`) | ✅ for raw memory; literals and `cast` to/from `i64`/`f64` |
| `str` | 🟡 a real value (store, pass, return, compare, concatenate) — no indexing, slicing, or length |
| `unit` | ✅ |
| Fixed-size arrays `[T; N]` | ✅ compile-time length only, no growable collection |
| Algebraic data types (sum-of-products) | ✅ |
| Product types ("structs") | ✅ (a single-variant ADT — not a separate mechanism) |
| Recursive data structures | ✅ via heap-boxed indirection (`box`, or move-checked `owned`) |
| Generics / type parameters | ❌ |
| Closures / first-class functions | ❌ |
| Raw pointers (`ptr`) | 🟡 `alloc`/`load`/`store`/`dealloc` at byte offsets, unchecked — no address-of |
| Growable collections (`Vec`, maps, sets) | ❌ |

### Operators

| Operator | Support |
|---|---|
| Arithmetic: `+ - * / %` | ✅ `i64`/`f64`, no implicit coercion between them; integer `/` and `%` by zero (and `MIN / -1`) abort |
| Comparison: `== != < <= > >=` | ✅ `i64`/`f64`/`str` (`str` is content/lexicographic) |
| Boolean: `&& \|\|` | ✅ short-circuiting |
| Unary negation (`-x`) | ✅ `i64`/`f64` |
| Unary not (`!x`) | ✅ `bool` |
| String concatenation | ✅ anywhere a `str` is allowed |
| Numeric conversion (`cast`) | ✅ explicit, between `i64`/`f64`/`byte`; `f64` to integer saturates, NaN becomes 0 |
| Bitwise (`& \| ^ << >>`, bitwise-not) | ❌ |

### Control flow

| Construct | Support |
|---|---|
| `label`/`jump`/`cond_jump` (goto-style) | ✅ the sole control-flow primitive |
| Structured `if`/`else`, `while`, `for`, `loop` | ❌ (superseded by `label`/`jump`/`cond_jump`) |
| `return` | ✅ with or without a value |
| Process exit from any point (`exit(code)`) | ✅ callable from any function, not just `main` |
| Recursion | ✅ |

### Functions & modules

| Feature | Support |
|---|---|
| Function definitions, typed params/return | ✅ |
| Local variables, reassignment | ✅ exact type match, no implicit coercion |
| Multi-module compilation & linkage | ✅ (`exports`/`imports`) |
| Declaring a void (`unit`-returning) function | ✅ |
| Calling a void function as a statement | ✅ (any `unit`-returning call, local or imported) |
| Discarding a non-`unit` return value | ❌ must be captured |
| Cleanup on return (`defer`) | ✅ function-scoped, last-in-first-out |
| Calling C functions (`extern`) | ✅ including variadic ones; scalar and pointer types only |
| `main` reading CLI arguments | ✅ `i64`/`f64`/`str` params, with argc/parse validation |
| I/O | 🟡 `print` and raw-terminal key reads, from `lib/std/io.nir` — no file or line-based stdin I/O |

### Diagnostics

| Feature | Support |
|---|---|
| Source-attributed diagnostics (file/line) | ✅ |
| Warning vs. error severity, only errors abort | ✅ |
| Ambiguous-input-vs-contradictory-input judgment | ✅ |

## Compiler

### Pipeline

| Stage | Support |
|---|---|
| Natural-language/pseudocode input → JSON HIR | ✅ |
| Direct JSON HIR input (bypassing the LLM) | ✅ |
| Full HIR semantic validation | ✅ fully typed by construction |
| HIR → LLVM IR lowering | ✅ deterministic; heap used only by `box`/`owned`, `alloc`, and string concatenation |
| Native binary via `clang` | ✅ |
| Multi-file linking | ✅ |

### LLM providers

| Provider | Support |
|---|---|
| Claude | ✅ |
| OpenAI (+ compatible proxies) | ✅ |
| Gemini | ✅ |
| xAI, Mistral | ✅ via the OpenAI-compatible client |
| Adding a new same-shaped provider | ✅ config-only, no new client code |
| Arbitrary/custom provider (subprocess, plugin) | ❌ |
| Model selection (`--model`) | ✅ |
| Reasoning/thinking effort (`--effort`) | ✅ per-provider wire mapping |

### CLI

| Flag | Support |
|---|---|
| Multiple input files (multi-module) | ✅ |
| `-o/--output` | ✅ |
| `-c` (compile only) | ✅ |
| `--emit=hir\|llvm` | ✅ |
| `-O0`–`-O3` | ✅ |
| `--provider` / `--api-key` / `--model` | ✅ |
| `--effort` | ✅ |
| `--list-models` | ✅ |
| `--no-cache` | ✅ |
| `-v/--verbose` | ✅ |
| `-l` / `-L` (native libraries), `-I` (input search path) | ✅ |

### Caching & configuration

| Feature | Support |
|---|---|
| On-disk HIR response cache (skip re-calling the LLM) | ✅ |
| `.env` file for provider credentials | ✅ real environment always takes precedence |
| General compiler config file | ❌ (explicit non-goal) |
