# Spec: naturalc

Source of intent: `docs/intent/naturalc.md` (confirmed 2026-07-14).

## Objective

`naturalc` is a natural-language-to-native-binary compiler. An LLM front end
translates any program-shaped input file (txt, md, pseudocode, or actual code)
into a JSON-based high-level IR (HIR); a deterministic Rust back end lowers the
HIR via LLVM into a native executable.

- **User:** the developer (author). Personal exploration of the question "can
  an LLM be a reliable compiler front end if the IR contract is strict enough?"
- **Success (MVP):** `naturalc examples/main.txt -o main`, where `main.txt`
  describes a small but real program, produces a correct native executable —
  the full pipeline (LLM → typed JSON HIR → LLVM → binary) working end to end.

## Tech Stack

- **Language:** Rust, edition 2024
- **CLI:** `clap` 4 (derive)
- **LLM: multi-provider.** One `Frontend` trait (unchanged), three concrete
  implementations, all raw HTTP via `reqwest` (blocking client) — no vendor
  SDKs:
  - **Claude** (`ClaudeFrontend`): `claude-opus-4-8` against
    `POST https://api.anthropic.com/v1/messages`, headers
    `x-api-key: $ANTHROPIC_API_KEY`, `anthropic-version: 2023-06-01`.
  - **OpenAI, and any OpenAI-compatible proxy** (`OpenAIFrontend`): against
    `POST {OPENAI_BASE_URL:-https://api.openai.com/v1}/chat/completions`
    with `Authorization: Bearer $OPENAI_API_KEY`, JSON mode
    (`response_format: {"type": "json_object"}`) so the model's output is
    directly the HIR JSON. `OPENAI_BASE_URL` is what makes this the same
    client for compatible proxies (local servers, gateways, etc.) — no
    separate provider needed for that case.
  - **Google Gemini** (`GeminiFrontend`): against
    `POST https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key=$GEMINI_API_KEY`.
  - Model name per provider is a constant with an env var override
    (`OPENAI_MODEL`, `GEMINI_MODEL`) rather than hard-coded only, since
    provider model lineups move faster than this file does.
  - **Selection:** `--provider <claude|openai|gemini>` CLI flag; if omitted,
    auto-detect from whichever of `ANTHROPIC_API_KEY` / `OPENAI_API_KEY` /
    `GEMINI_API_KEY` is set. Zero or more-than-one set without an explicit
    `--provider` is a usage error naming the ambiguity.
- **Serialization:** `serde` / `serde_json` for the HIR
- **Back end:** LLVM — either programmatic IR construction (`inkwell`) or
  emitting `.ll` text and invoking `clang`/`llc` (open decision, see below).
  Linking uses the system `clang` toolchain; stdlib is libc.

## Pipeline

```
input file ──▶ LLM front end ──▶ JSON HIR ──▶ serde validation ──▶ lowering ──▶ LLVM ──▶ native binary
 (txt/md/…)   (Claude/OpenAI/     (always      (typed structs +     (deterministic)
               Gemini, selected   fully typed)  semantic checks)
               by --provider;
               diagnostics too)
```

- **HIR contract:** always fully typed. When input omits types, the LLM infers
  them using Rust-like default rules. Untyped-ness exists only in the input,
  never in the HIR. HIR v1 covers functions, variables, calls, and basic
  control flow only; it grows gradually.
- **HIR validation:** deserialize with `serde` into typed Rust structs (the IR
  is recursive, so schema enforcement is client-side, not API-side). On
  malformed JSON or failed semantic checks, retry the LLM call a bounded number
  of times (default 2), then fail with a compile error.
- **Compiler features:** modularization (one HIR module per input file),
  symbol linkage (exports/imports declared in the HIR; resolved
  deterministically, never re-inferred by the LLM), optimization passes.
- **Diagnostics:** the LLM emits them alongside the HIR — warnings for
  slightly ambiguous input, hard errors for logic errors or incomprehensible
  text. Vague-but-comprehensible input is accepted (costs extra tokens).

## Commands

```
Build:      cargo build
Test:       cargo test
Lint:       cargo clippy -- -D warnings
Format:     cargo fmt
Run (dev):  cargo run -- examples/main.txt -o main
Smoke test: cargo run -- examples/main.txt -o main && ./main
```

### CLI surface (cc/rustc-style)

```
naturalc <INPUT>... [-o <OUTPUT>]        # compile and link to executable
  -o <path>              output path (default: a.out)
  -c                     compile to object file, do not link
  --emit=hir|llvm        dump intermediate representation instead of linking
  -O0|-O1|-O2|-O3        optimization level (default -O2; -O0 until 2026-12-30)
  --provider <name>      claude|openai|gemini (default: auto-detect from API key env vars)
  --api-key <key>        override the provider's usual env var (prefer the env var when possible)
  --model <name>         override the provider's default model (see "Model Selection", post-MVP)
  --list-models          print known model(s) per provider and exit; no key or <INPUT> needed
  --effort <level>       low|medium|high reasoning effort, threaded to the provider's request
  --no-cache             bypass HIR caching for this invocation (always call the live frontend)
  -v, --verbose          show pipeline stages, token usage, each raw model
                         reply (and thinking trace, where the provider
                         returns one -- see "Model Selection" §4)
```

Multiple input files = multiple modules, linked together (symbol
export/import resolved across them).

`--no-cache` bypasses HIR caching (see "HIR Caching" below) for that
invocation.

## HIR Caching (Post-MVP)

**Objective:** skip the live LLM call entirely when a file's source text
hasn't changed since the last successful compile, reducing naturalc's
largest cost — token spend and per-compile latency — for the common case of
recompiling unchanged input (`-c`/`-O`/`--emit` experimentation, CI re-runs,
editing one file in a multi-module project).

- **Cache key:** `hash(source text + SYSTEM_PROMPT content + cache format
  version)` — deliberately *not* including provider/model. A cache entry
  produced by any provider is reused by any other, since the HIR contract is
  provider-agnostic and independently re-validated regardless of which model
  produced it. Editing `SYSTEM_PROMPT` (the normal Task-9-style prompt
  iteration loop) automatically invalidates every existing entry — no manual
  cache-clearing needed after a prompt change.
- **Storage:** `.naturalc/cache/<hex-hash>.json` relative to the current
  working directory — project-local, not shared across checkouts, gitignored.
  Each entry stores the validated `hir` and `diagnostics` from the
  `FrontendOutput` that produced it, not `usage` — a cache hit spends no
  tokens, so `-v` reports usage the same way it already reports the CLI's
  JSON dev-path: `token usage: n/a (no live LLM call)`.
- **Only a response that compiles all the way through is cached.** A
  frontend failure (network error, malformed response) is never written —
  the existing in-process retry policy already handles that. But a
  frontend *success* isn't enough either (fixed 2026-07-16, after a live
  run hit exactly this): `compile_to_hir` only *stages* a miss's output in
  memory; the write to disk happens in `Frontend::commit`, called by the
  pipeline only once that file's HIR has been lowered *and* successfully
  linked/assembled by clang. A response that fails at the LLVM-verifier
  step (a real lowering bug, not an LLM mistake) is simply dropped, never
  touching disk — so it can't get replayed from cache on the next run
  instead of giving the frontend (and any prompt/lowering fix in between)
  another chance.
- **Default:** on. `--no-cache` bypasses both lookup and write for that
  invocation (useful when iterating on a prompt and wanting a
  guaranteed-fresh call without waiting for the hash to change).
- **Implementation shape:** a `CachingFrontend<F: Frontend>` decorator that
  wraps any concrete provider frontend and implements `Frontend` itself, so
  `pipeline.rs` doesn't need to know caching exists — `main.rs` wraps
  `built_frontend` in `CachingFrontend::new(..)` unless `--no-cache` was
  passed.
- **`-v` reporting:** logs `cache hit (<file>)` or `cache miss (<file>)` per
  input file, alongside the existing stage timings.

**Acceptance criteria:**
- [ ] Compiling the same input file twice makes exactly one live frontend
      call (verified with a call-counting test `Frontend` wrapped in
      `CachingFrontend`, no live API needed)
- [ ] Changing `SYSTEM_PROMPT` invalidates all existing cache entries (a
      second call happens after the wrapped constant changes)
- [ ] `--no-cache` always calls the frontend, even with a matching cache entry
- [ ] Switching `--provider` between two runs of the same unchanged source
      reuses the cache (no live call on the second run)
- [ ] `cargo test` passes offline — each test uses its own temp cache
      directory, never a directory shared between tests
- [x] A response that's never `commit`ted (simulating a downstream
      lowering/clang failure) is never written to disk, and the next
      compile of the same input calls the frontend again rather than
      replaying it (added 2026-07-16, after a live run surfaced this)

**Boundaries specific to this feature:**
- **Always:** cache only successful `FrontendOutput`s; invalidate
  automatically on `SYSTEM_PROMPT`/cache-format changes (never require the
  user to manually clear `.naturalc/cache/` after a normal prompt edit);
  re-validate every cache read through the same `serde` + semantic-check
  path as a live response (never trust a cached entry blindly).
- **Never:** cache a frontend failure, or a response that never made it
  through lowering and clang (see `Frontend::commit`); let caching change
  compile *output* for unchanged input (a hit must produce byte-identical
  HIR to what the original live call produced).
- **Known limitation (accepted for this feature's MVP):** the hash uses
  Rust's `std::hash::DefaultHasher` (SipHash), whose output is not
  guaranteed stable across Rust compiler versions. A toolchain upgrade may
  cause cache misses — correctness is unaffected, it just re-calls the LLM —
  an accepted tradeoff to avoid a new hashing dependency (see Boundaries:
  "ask first: adding dependencies").

## Post-MVP Language Features

Six post-MVP features, confirmed 2026-07-16, speced together in **build
order** because each is a real prerequisite or interacts with the ones after
it:

1. **Diagnostics with source spans** — foundational, zero interaction with
   the other three (touches only the diagnostics/prompt layer, not the type
   system). Smallest scope; do first.
2. **String operations** — closes a gap already felt twice (writing
   `examples/main.txt`, and the print-newline prompt fix). Independent of
   the type-system work below.
3. **Arrays** — a standalone fixed-size collection type. Independent of
   String operations; independent of Structs *except* that Structs (next)
   can optionally use array-typed fields once this lands.
4. **Structs** — the largest scope. **Depends on Arrays for one thing
   only:** if Arrays hasn't landed, struct fields are restricted to
   non-array types (scalar or other struct); once Arrays exists, `Ty::Array`
   becomes a valid field type with no further changes needed in this
   section. Otherwise independent of the first three.
5. **CLI arguments to `main`** — surfaced 2026-07-16 by `examples/calculator.md`,
   which declares `main` with params and expects them sourced from the
   process's command-line arguments; `main` currently must take zero params
   (`lower.rs` rejects any other shape at lowering time, unconditionally,
   regardless of param types). Depends on String operations only insofar as
   a `str`-typed CLI argument needs `str` to already be a usable value
   outside `print` (done — `Eq`/`Ne`/`Lt`/`Le`/`Gt`/`Ge` on `str` landed
   2026-07-16). Its error-handling half depends on #6 below (`exit`).
   Otherwise independent of the first four.
6. **`exit(code)` intrinsic** — also surfaced 2026-07-16, by
   `examples/calculator.md`'s divide-by-zero branch, which needs to
   terminate the process from a non-`main` function; nothing today can.
   Standalone; #5's error-handling half is the only thing that depends on
   it.

None of the six touch `src/frontend/cache.rs` (caching is keyed on raw
source + prompt text, not on which HIR node kinds exist) or the CLI surface
— each is purely a `hir.rs` / `lower.rs` / `frontend/prompt.rs` change,
unlike HIR Caching above, which needed new files.

### 1. Diagnostics with source spans

**Objective:** diagnostics currently carry only `{severity, file, message}`
— no position, so a warning about "line 12" reads as prose inside `message`
rather than structured data. Add an optional line number so tooling (and
the user) can jump to the spot.

- **Scope decision:** *line only, no column, and best-effort.* naturalc's
  front end has no lexer/parser with exact source positions — the LLM is
  estimating a line number in the input text it was given, not computing
  one deterministically. Claiming column-level precision would overstate
  what's actually available. Treat `line` as a hint.
- **Deterministic diagnostics never get a line.** Diagnostics from
  `hir::validate_linkage` (missing `main`, unresolved import, etc.) check
  properties of the *validated HIR*, which has no mapping back to the
  original source text without a much larger schema change (per-node
  source line tracking) — out of scope here. These diagnostics keep
  rendering exactly as today, with no line.
- **Envelope schema:** `EnvelopeDiagnostic` gains an optional `"line"`
  integer field (1-indexed), `#[serde(default)]` so entries without it
  (including every existing test fixture) keep parsing unchanged.
- **Rendering:** `Display for Diagnostic` renders `file:line: severity:
  message` when a line is present, `file: severity: message` (today's
  format) when it isn't.

**Acceptance criteria:**
- [ ] `Diagnostic` gains `line: Option<u32>`; existing call sites
      (`Diagnostic::warning`/`::error`) keep working via a line-less
      constructor, plus a new `_with_line` variant
- [ ] Envelope parsing accepts a reply with or without `"line"`; a reply
      without one still parses exactly as before (regression-tested against
      the existing envelope fixtures)
- [ ] `Display` output matches the two formats above exactly
- [ ] Deterministic (`link`-file) diagnostics never carry a line, by
      construction — not asserted defensively, just never constructed that way
- [ ] `SYSTEM_PROMPT` updated: instructs the model to include `"line"` when
      it can identify roughly where in the input an ambiguity/error is, and
      explicitly says to omit it rather than guess when it can't

**Boundaries specific to this feature:**
- **Always:** treat `line` as a hint — never reject a diagnostic or fail a
  build because a line number looks out of range for the input.
- **Never:** attempt to derive a line for deterministic backend
  diagnostics; never add column tracking in this feature (a separate,
  larger change if ever wanted).

**Dependencies:** none. **Files likely touched:** `src/diag.rs`,
`src/frontend/prompt.rs`, `src/frontend/{claude,openai,gemini}.rs` (envelope
field only, no per-provider logic change).

### 2. String operations

**Objective:** let a program build a string from pieces instead of only
printing pre-formed literals — closes the exact gap that forced the
print-then-separate-newline workaround (`SYSTEM_PROMPT`'s "print never
appends a newline" section) and blocked output like `"Sum: 15"`.

- **Two new pieces, both intentionally print-only (see restriction below):**
  - `BinOp::Concat`: `(str, str) -> str`.
  - Built-in `to_str` intrinsic (alongside the existing `print` intrinsic,
    same "callable without an import" rule): `i64 | f64 | bool -> str`.
- **Restriction — print-argument position only.** `Concat` and `to_str`
  results may only appear as (part of) the direct argument expression to a
  `print` call — never in a `let`, `assign`, function argument, or
  `return`. This is the deliberate MVP scope cut: it lets lowering handle
  string-building as a sequence of `printf` calls (one per leaf value, e.g.
  `print("Sum: " concat to_str(sum) concat "\n")` becomes three `printf`
  calls in order) with **zero heap allocation and no runtime string
  value** — consistent with the rest of the backend's libc-only, no-malloc
  design. Genuine runtime string values (storable, passable, growable) are
  a separate, larger feature, not this one — this restriction is scoped to
  `Concat`/`to_str` *results* specifically, not `str` in general: a plain
  `str` literal or `str`-typed variable/param (not built from `Concat`/
  `to_str`) is a separate, unrestricted value; see "CLI arguments to
  `main`" §5 below, where making those lower correctly outside `print` (a
  pre-existing gap, not a deliberate restriction) was a prerequisite.
- **Validation:** a `Concat`/`to_str` node appearing anywhere other than
  inside a `print` call's argument expression is a semantic error at HIR
  validation time, naming the restriction — never a lowering-time panic.

**Acceptance criteria:**
- [ ] `BinOp::Concat` type-checks `(str, str) -> str`; rejected for any
      other operand types with the existing "operand type mismatch" error shape
- [ ] `to_str` resolves without an `imports` entry, takes exactly one
      `i64`/`f64`/`bool` argument, returns `str` — mirrors `print`'s
      existing intrinsic-recognition code path
- [ ] `print(<expression using Concat/to_str>)` lowers to a sequence of
      `printf` calls, one per leaf literal/value, no allocation
- [ ] `Concat`/`to_str` used in a `let`, `assign`, non-`print` call
      argument, or `return` is a semantic error at validation, not a
      lowering panic or silent miscompile
- [ ] `SYSTEM_PROMPT` updated with the new operator/intrinsic, the
      print-only restriction stated explicitly, and a few-shot example
      (`print("Sum: " concat to_str(sum) concat "\n")`)

**Boundaries specific to this feature:**
- **Always:** reject out-of-position `Concat`/`to_str` at validation time,
  with a message naming the restriction.
- **Ask first:** allowing `Concat`/`to_str` results to be stored in
  variables or passed as normal arguments — that's genuine runtime string
  values, a separate feature with real heap-allocation tradeoffs to decide.
- **Never:** introduce `malloc`/heap allocation to implement this
  feature's scope — the print-only restriction is specifically what avoids
  needing it.

**Dependencies:** none. **Files likely touched:** `src/hir.rs` (new
`BinOp::Concat`, `to_str` intrinsic recognition alongside `PRINT_INTRINSIC`),
`src/lower.rs` (print-call lowering), `src/frontend/prompt.rs`.

### 3. Arrays

**Objective:** a first collection type — fixed-size, compile-time-length
arrays (`[T; N]`-shaped, like Rust's array type, not a growable `Vec`).

- **`Ty::Array { elem: Box<Ty>, len: u32 }`** — length is part of the
  type, known at compile time. This is the scope decision that keeps
  lowering simple: a fixed-size array lowers directly to an LLVM array type
  and a stack `alloca`, no allocator needed.
- **New `Expr` variants:** `ArrayLit { elements: Vec<Expr>, ty: Ty }`
  (element count must exactly equal the type's declared `len`, each
  element's type must match `elem`); `Index { array: Box<Expr>, index:
  Box<Expr>, ty: Ty }` (`index` must be `i64`; `ty` is the array's element type).
- **Read-only after construction, same MVP stance as Structs below.** No
  indexed-assignment syntax (`a[i] = x`) in this feature's HIR —
  `Stmt::Assign` continues to only target a plain variable name. Whole-array
  reassignment (`a = <new array literal>`) still works, since that's
  ordinary variable reassignment.
- **Bounds checking:** a compile-time-constant out-of-range index (the
  index expression is an `int_lit` outside `[0, len)`) is a semantic error
  at validation time. A runtime-computed out-of-range index traps (calls
  libc `abort()`) rather than reading out-of-bounds stack memory — a
  compare-and-branch-to-a-trap-block at lowering, not a silent bug.
- **No special array-printing sugar.** Printing an array's contents is an
  ordinary `while` loop over `Index` calls, using the language's existing
  control flow — no new intrinsic.

**Acceptance criteria:**
- [ ] `Ty::Array { elem, len }` type-checks; `ArrayLit` requires exactly
      `len` elements, each matching `elem`
- [ ] `Index` requires an `i64` index against an array-typed base; result
      type is `elem`
- [ ] A literal out-of-range index is a semantic error at validation
- [ ] A runtime-computed out-of-range index traps at execution, verified by
      an integration test (nonzero exit, no OOB read)
- [ ] No indexed-assignment syntax exists in the HIR schema (validation has
      nothing to reject here — it's absent by construction, same as
      Structs' field-assignment restriction)
- [ ] Lowering uses a stack `alloca` of a fixed-size LLVM array type — no
      `malloc`
- [ ] `SYSTEM_PROMPT` updated with the array literal/index schema and a
      few-shot example (small fixed list, loop-and-print via `Index`)

**Boundaries specific to this feature:**
- **Always:** bounds-check every runtime index; trap, never read OOB memory.
- **Ask first:** dynamic-length/growable arrays, indexed assignment,
  heap-allocated collections — each is a separate, larger feature.
- **Never:** silently truncate, wrap, or clamp an out-of-range index.

**Dependencies:** none (but see the note at the top of this section —
Structs can optionally depend on this one). **Files likely touched:**
`src/hir.rs`, `src/lower.rs`, `src/frontend/prompt.rs`.

### 4. Structs

> **Superseded 2026-07-17** by "Turing-Complete Core: Primitive Control
> Flow + Algebraic Data Types" below — `Ty::Struct`/`StructDef` are removed
> and replaced by `Ty::Adt`/`AdtDef` (a struct is now a single-variant
> ADT). Kept below only as a historical design record; do not implement it
> as written.

**Objective:** user-defined named product types — the biggest step toward
a fuller type system, previously called out explicitly in "Out of Scope
(MVP)" below (which this section now supersedes for structs specifically;
generics and closures remain out of scope).

- **New top-level schema:** `Module.structs: Vec<StructDef>` (new field,
  `#[serde(default)]` so every existing fixture/module without it keeps
  parsing unchanged), where `StructDef { name: String, fields: Vec<Param> }`
  reuses the existing `Param { name, ty }` shape.
- **New `Ty::Struct(String)`** — names a `StructDef` that must exist in the
  *same* module. Cross-module struct export/import is explicitly out of
  scope for this feature (matches the existing "ask first: HIR schema
  change" conservatism); a struct type is only usable within the module
  that defines it.
- **New `Expr` variants:** `StructLit { name: String, fields: Vec<(String,
  Expr)>, ty: Ty }` (every declared field must appear exactly once, with a
  matching type — extra, missing, or mistyped fields are semantic errors
  naming which); `FieldAccess { base: Box<Expr>, field: String, ty: Ty }`
  (`base` must be struct-typed; `field` must exist on that struct).
- **Read-only fields after construction, same MVP stance as Arrays.** No
  `s.field = x` syntax. Whole-value reassignment (`s = <new struct
  literal>`) still works via ordinary `Stmt::Assign`.
- **No self-reference.** A `StructDef` whose field type is, directly or
  transitively, its own struct name is a semantic error at validation —
  the HIR has no pointer/indirection mechanism, so a self-referential
  struct would be an infinite-size type.
- **No struct comparison.** Arithmetic/comparison `BinOp`s remain
  numeric-only (existing HIR semantics, unchanged); struct values support
  only construction, passing around (locals, params, return values), and
  field reads.
- **Composes with Arrays (see the section-4 dependency note above):** once
  Arrays exists, a struct field's type may be `Ty::Array`; if Arrays hasn't
  landed, struct field types are restricted to scalars and other struct
  types.

**Acceptance criteria:**
- [ ] `Module.structs` parses (and defaults to `[]` for fixtures without it)
- [ ] `Ty::Struct(name)` resolves to exactly one same-module `StructDef`;
      an unresolved name is a semantic error
- [ ] `StructLit` field-set validation (missing/extra/mistyped) produces a
      clear semantic error naming the offending field(s)
- [ ] `FieldAccess` validates base type and field existence; an unknown
      field names itself in the error
- [ ] Structs work as function params/return types/`let` values; whole-value
      `Stmt::Assign` works; no field-assignment syntax exists in the schema
- [ ] Self-referential `StructDef` (direct or transitive) is a semantic
      error at validation, not infinite recursion in the validator
- [ ] Lowering emits one LLVM struct type per `StructDef`; `FieldAccess`
      uses `getelementptr` + `load`; no heap allocation
- [ ] `SYSTEM_PROMPT` updated with the struct definition/literal/field-access
      schema and a few-shot example

**Boundaries specific to this feature:**
- **Always:** validate every struct literal and field access against the
  module's own `StructDef`s at HIR-validation time — never LLM-trusted.
- **Ask first:** cross-module struct export/import, field mutation,
  generics/type parameters.
- **Never:** allow a struct field type to create a self-referential
  (infinite-size) type without an indirection mechanism that doesn't exist
  yet.

**Dependencies:** none required; optionally benefits from Arrays existing
first (array-typed fields). **Files likely touched:** `src/hir.rs`,
`src/lower.rs`, `src/frontend/prompt.rs`.

### 5. CLI arguments to `main`

**Objective:** let a program's `main` declare params (as
`examples/calculator.md` already does: `operation: string, operand1:
integer, operand2: integer`) that are populated from the *compiled binary's*
own `argv` when it's run — not `naturalc`'s own CLI args, which are a
separate, already-shipped surface (`src/cli.rs`). Today `lower.rs`
unconditionally rejects any `main` with parameters at lowering time,
regardless of param types, so any program written this way fails to
compile with `` `main` may not take parameters ``, surfaced 2026-07-16.

- **No new HIR schema.** `main`'s `params: Vec<Param>` already exists and
  validates today (`hir::validate` never singles out `main`); this is
  purely a `src/lower.rs` change to the `@main` LLVM function it
  generates — the HIR/JSON shape for a program's `main` does not change
  at all.
- **Positional mapping.** The compiled binary's real `int main(int argc,
  char **argv)` reads `argv[1..]` positionally into `main`'s declared
  params, in declaration order — `argv[1]` → the first param, etc.
  `string` params take the `argv` entry as-is (already a null-terminated
  `ptr`, no conversion). `integer`/`float` params are parsed from the
  `argv` string (e.g. via `strtoll`/`strtod`).
- **Resolved (Open Question 5, 2026-07-16): stderr message + `exit(1)`,
  not `abort()`.** A wrong `argc` or a failed `integer`/`float` parse is
  ordinary, expected input-validation failure — not an internal invariant
  violation like an out-of-bounds array index — so it gets a message and
  a clean `exit(1)` (via the `exit(code)` intrinsic, §6 below), matching
  `calculator.md`'s own divide-by-zero idiom, rather than a signal-based
  `abort()` crash. Split into two tasks (see `tasks/plan.md` Tasks 25-26):
  the happy path (well-formed `argv`) first, then the error-handling path
  on top of it, since the former has no dependency on the latter.
- **Depends on `str` being a general value, not print-only** (done,
  2026-07-16): a `string`-typed CLI argument has to be storable in a local
  and comparable (`operation == "add"`-style routing, per
  `examples/calculator.md`) — this requires `str` values (plain literals
  and variables) to lower correctly as ordinary operands outside a `print`
  call's argument position, and `Eq`/`Ne`/`Lt`/`Le`/`Gt`/`Ge` to accept
  `str` operands (content/lexicographic comparison via `strcmp`, matching
  Rust's `str` semantics — not pointer identity). Both landed already,
  ahead of this feature, to unblock `calculator.md`'s string-routing logic
  specifically; `Concat`/`to_str` remain print-argument-only as originally
  speced in "String operations" above — only plain `str` values (not
  `Concat`/`to_str` results) are affected.

**Acceptance criteria:**
- [ ] `main` with one or more declared params of any existing scalar type
      (`i64`/`f64`/`bool`/`str`) lowers successfully instead of erroring
- [ ] The linked binary's real `main(argc, argv)` populates the HIR
      `main`'s params from `argv[1..]` in declaration order before running
      its body
- [ ] `string` params receive the raw `argv` entry; `integer`/`float`
      params are parsed from it
- [ ] A `bool` (or array/struct)-typed `main` param is a clear semantic
      error at validation — no established CLI convention for it yet
- [ ] Wrong `argc` or a failed numeric parse prints a message to stderr
      (via `dprintf(2, ...)`, portable across glibc/Darwin libc without a
      directly-linked `stderr` symbol) and calls `exit(1)`
- [ ] `SYSTEM_PROMPT` updated so the model knows `main` may declare params
      sourced from the command line, with a few-shot example
- [ ] `examples/calculator.md` compiles and runs correctly end-to-end

**Boundaries specific to this feature:**
- **Always:** keep `naturalc`'s own CLI surface (`src/cli.rs` — the
  compiler's `--provider`/`--model`/etc.) completely separate from the
  *compiled program's* `argv`; these are two unrelated argument lists.
  Check the arg count *before* reading any `argv` entry, so a short count
  never reads out of bounds.
- **Ask first:** any CLI-argument convention for `bool`/array/struct
  params, if ever wanted — not established yet, deliberately left
  unsupported rather than guessed at.
- **Never:** silently truncate/ignore extra `argv` entries or silently
  default a missing one — every mismatch is an observable stderr message
  + `exit(1)`, never a silent guess.

**Dependencies:** none blocking (string-comparison prerequisite already
shipped; `exit(code)`, §6 below, needed only for the error-handling half,
Task 26). **Files likely touched:** `src/lower.rs` only (the linked
binary's `@main` is generated entirely there; `naturalc`'s own
`src/main.rs` is a separate, unaffected program — the compiler driver, not
the compiled output), `src/frontend/prompt.rs`.

### 6. `exit(code)` intrinsic

**Objective:** let a program terminate the process from any function, not
just via `main`'s own `return` value — surfaced 2026-07-16 by
`examples/calculator.md`'s `divide`, which reads "if op2 is 0, print
message and exit program with code 1" from inside a non-`main` function, a
pattern the language cannot express today.

- **New intrinsic**, alongside `print`/`to_str` (same "callable without an
  `imports` entry" rule): `exit(code: i64) -> unit`. No restriction on
  where it may appear (unlike `Concat`/`to_str`'s print-argument-only
  restriction) — it's meaningful as an ordinary statement in any function.
- **Terminates its basic block.** A call to `exit` behaves like `return`
  for lowering's "did this block already terminate" tracking: it lowers
  to `call void @exit(i32 <code>)` followed by `unreachable` (the same
  pair already used for the array-bounds trap's `abort()` call), and
  statements after it in the same block are never lowered — matching the
  existing (unchecked) handling of dead code after `return`.

**Acceptance criteria:**
- [ ] `exit(<i64 expr>)` validates: exactly 1 arg, must be `i64`, call
      type `unit`
- [ ] Lowering emits `call void @exit(i32 <truncated code>)` +
      `unreachable`
- [ ] `if <cond> { exit(1) }` inside a function whose remaining statements
      come after the `if` still lowers those statements normally — the
      early exit only terminates its own branch
- [ ] `SYSTEM_PROMPT` updated with the new intrinsic and a few-shot
      example (the divide-by-zero pattern)

**Boundaries specific to this feature:**
- **Always:** treat a call to `exit` as a block terminator during
  lowering, the same way `return` already is.
- **Never:** allow lowering to emit any instruction in the same block
  after `call void @exit(...)` other than `unreachable`.

**Dependencies:** none. **Files likely touched:** `src/hir.rs`,
`src/lower.rs`, `src/frontend/prompt.rs`.

## Model Selection & Reasoning Effort (Post-MVP)

**Objective:** three gaps surfaced by a live overload error from Gemini's
default model: (1) Claude has no way to override its model at all, unlike
Gemini/OpenAI's `GEMINI_MODEL`/`OPENAI_MODEL` env vars; (2) there is no way to
see, without reading source, what model a provider will actually call; (3)
none of the three providers' requests carry a reasoning-effort/thinking
parameter the user can control — Claude's is hardcoded to `"adaptive"`,
OpenAI and Gemini send nothing. Confirmed 2026-07-16: scope is a `--model`
override (with Claude gaining parity), a `--list-models` flag whose
implementation is intentionally static for now but shaped so a later live
API-backed version is a body-only swap, and a `--effort` flag threaded into
all three providers' requests.

### 1. `--model` override + Claude parity

- **CLI:** new `--model <NAME>` flag on `Args` (`cli.rs`), analogous to
  `--api-key`. Precedence, matching `--api-key`'s existing precedence over
  its env var: `--model` flag > provider's env var (`CLAUDE_MODEL` /
  `GEMINI_MODEL` / `OPENAI_MODEL`) > provider's hardcoded default.
- **Claude parity:** add `CLAUDE_MODEL` env var support and rename the
  hardcoded `MODEL` const in `claude.rs` to `DEFAULT_MODEL`, matching the
  shape `gemini.rs`/`openai.rs` already have. `ClaudeFrontend::from_api_key`
  becomes `from_config(api_key, model)`, mirroring the other two.
- **Plumbing:** `build_frontend` (`frontend/mod.rs`) gains a `model:
  Option<String>` parameter threaded to all three `from_env` constructors;
  `main.rs` passes `args.model` through.
- **Out of scope:** validating that a given model name is real/callable —
  an invalid name surfaces as whatever error the provider's API returns for
  it (same posture as today's behavior for a bad API key).
- **`"<provider>/<model>"` shorthand (confirmed 2026-07-19):** `--model`
  also accepts a provider-prefixed model name -- the same shape LiteLLM/
  OpenRouter use, e.g. `gemini/gemini-3-flash-preview`,
  `anthropic/claude-opus-4-8`. `main.rs::split_provider_prefixed_model`
  recognizes each provider's own `Provider::as_str` spelling plus one
  common alternate (`anthropic` for Claude, `google` for Gemini);
  anything else (no `/`, or a `/`-containing name that doesn't match a
  known provider -- e.g. a locally-hosted or namespaced model id) passes
  through unchanged as a bare model name, exactly as before this existed.
  When the prefix is present, it sets the effective provider the same as
  an explicit `--provider` would; an explicit `--provider` that
  *disagrees* with the prefix is a usage error (exit 2) naming both,
  never silently resolved one way over the other. Applies to both the
  normal compile path and `--list-models` (so `--list-models
  --model=gemini/gemini-3-flash-preview` with no `--provider` also
  works).

### 2. `--list-models` (live when a key is available; confirmed 2026-07-19)

- **CLI:** new `--list-models` flag. When passed, prints known models and
  exits 0 — **does not compile anything and does not require `<INPUT>`**.
  `Args::inputs` becomes `required_unless_present = "list_models"` in
  `cli.rs` (currently unconditionally `required = true`); `main.rs` checks
  `args.list_models` before touching `args.inputs`.
- **Live when a key is available, zero-config fallback otherwise.**
  `ModelInfo { name: String, description: String }`; each provider's
  `known_models(api_key: Option<&str>)` makes a real call to that
  provider's own models-list endpoint when `api_key` is `Some`
  (Anthropic's `GET /v1/models`, OpenAI's `GET /v1/models`, Gemini's
  `GET /v1beta/models`) and falls back to a single hardcoded default
  entry (that provider's `DEFAULT_MODEL`) when `api_key` is `None` --
  `--list-models` still works with zero configuration, it just shows
  less than the live listing would. Superseded the original "static
  now, scaffolded for a live version later" design once actually
  building it turned out not to need new machinery: every provider
  already has a public models-list endpoint, and the existing
  `Result`-returning, `Frontend`-free signature was already shaped for
  exactly this swap.
- **Key resolution:** with an explicit `--provider`, `--api-key` (if
  given) or that provider's own env var supplies the key. With no
  `--provider` (listing all three), an explicit `--api-key` is ignored
  (ambiguous which provider it's for) -- each provider's own env var is
  used instead.
- **OpenAI's response needs filtering** -- `/v1/models` lists every
  model family (embeddings, audio, image, moderation), not just chat-
  capable ones, and the endpoint has no field marking that. Filtered by
  a substring exclude-list on `id` (`whisper`, `tts`, `dall-e`,
  `embedding`, `moderation`, `davinci-002`, `babbage-002`) -- a known
  heuristic, not a guarantee; a future non-chat family this list
  doesn't name could still slip through. Claude's and Gemini's
  responses need no such filtering (Gemini's does filter to
  `supportedGenerationMethods` containing `generateContent`, which
  *is* a real capability field, not a heuristic).
- **Scope with `--provider`:** if `--provider` is also given, list only that
  provider's model(s); otherwise list all three.
- **Output:** one line per model, `<provider>: <name> — <description>`,
  sorted by provider in the same fixed order used elsewhere
  (`PROVIDER_ENV_VARS`'s order: claude, openai, gemini).

### 3. `--effort` (reasoning/thinking effort level)

- **CLI:** new `--effort <LEVEL>` flag, `value_enum` with levels `low`,
  `medium`, `high`. No CLI-level default value — when the flag is omitted,
  no effort-related field is added to any provider's request at all,
  preserving today's observed behavior exactly (see Open Question 4's
  resolution below for why this differs from each provider's own
  server-side default).
- **Per-provider wire mapping resolved 2026-07-17 (Open Question 4,
  Task 22.5):** Claude gets a new top-level `output_config: {"effort":
  "<level>"}` field (independent of the existing `thinking` config);
  OpenAI gets a `reasoning: {"effort": "<level>"}` object (re-verify this
  exact shape against the live `/v1/chat/completions` parameter docs at
  Task 23 time — the research pass confirmed the general shape but not
  that specific endpoint's parameter table); Gemini gets
  `generationConfig.thinkingConfig.thinkingBudget` (numeric — `1024` /
  `8192` / `24576` for low/medium/high, since the default model
  `gemini-2.5-pro` is 2.5-generation) rather than the newer
  `thinkingLevel` string field, which only 3-generation Gemini models
  accept. See SPEC.md's Open Questions §4 for the full detail and the
  known limitation (a `--model`-overridden Gemini 3 model silently gets no
  effort control from this flag, per the "unsupported case" rule below).
- **Unsupported case:** if a provider has no effort-equivalent knob at
  request time, `--effort` is accepted but silently has no effect for that
  provider — never a hard error, since the flag is providers-generic and
  the user may not know which provider they're about to hit when they
  pass it (e.g. auto-detected provider).

### 4. `-v` prints each raw model reply, thinking trace, and per-call token usage (confirmed 2026-07-19)

- **What:** with `-v`, every completed frontend call (skeleton, body, and
  each semantic-repair retry) prints, to stderr, as it happens: the
  model's thinking trace if one came back, then its raw reply text
  (`naturalc: <file>: model reply:\n<text>`), then that one call's own
  token usage (`naturalc: <file>: token usage: <in> input, <out>
  output`). This is *in addition to*, not instead of,
  `report_token_usage`'s existing end-of-run aggregate total across
  every call the whole compile made -- the per-call line answers "what
  did *this* request cost," the aggregate answers "what did the whole
  compile cost." Real-time (printed the moment each call's response is
  parsed, from inside the provider's own request/response code,
  mirroring `CachingFrontend`'s existing `verbose: bool`-gated stderr
  precedent) rather than batched at the end -- useful specifically
  because a single call can take a minute or more.
- **Per-provider thinking support, best-effort:**
  - **Claude:** real thinking blocks (`{"type": "thinking", "thinking":
    "..."}`) already come back in `content` whenever `thinking` is
    requested (which it always is -- see §3) -- previously parsed and
    discarded (only the `"type": "text"` block was ever read); now also
    captured and surfaced.
  - **Gemini:** needed a new request field, `thinkingConfig.
    includeThoughts: true` (set whenever `thinkingConfig` itself is
    constructed at all, i.e. whenever `--effort` is given -- see §3) --
    without it, Gemini spends the thinking budget but returns no visible
    trace. Response `parts` marked `"thought": true` are the reasoning
    trace; the final-answer part is the first part *not* so marked
    (previously just `.next()`'d the first part unconditionally, which
    would have silently picked up a thought part as "the text" once
    `includeThoughts` was enabled -- fixed as part of this change).
  - **OpenAI:** no thinking output. `/v1/chat/completions` doesn't
    expose a raw reasoning trace for reasoning models via this API --
    documented as a known gap, not attempted.
- **Threading:** `verbose: bool` added to `GenericFrontend` (shared by
  Claude/OpenAI) and `GeminiFrontend`, set at construction from
  `build_frontend`'s new `verbose` parameter (`main.rs` passes
  `args.verbose`, same flag `-v` already gates every other verbose
  output on).

**Acceptance criteria:**
- [x] `--model` overrides the default for all three providers; `CLAUDE_MODEL`
      env var works the same way `GEMINI_MODEL`/`OPENAI_MODEL` already do
- [x] `--model` flag takes precedence over the env var, matching `--api-key`
- [x] `--model=<provider>/<name>` sets the effective provider from the
      prefix; a conflicting explicit `--provider` is a clear usage error
      (exit 2) naming both, not silently resolved
- [x] `--list-models` runs with no API key set and no `<INPUT>` given, exits 0
- [x] `--list-models --provider gemini` prints only Gemini's model(s)
- [x] `--list-models` with no `--provider` prints all three, in
      claude/openai/gemini order
- [x] Every provider's `known_models`-style function returns
      `Result<Vec<ModelInfo>, FrontendError>`
- [x] With an API key available, `--list-models` returns that provider's
      real live model list (a pure `parse_models_list` function per
      provider, unit-tested with canned JSON, no live network call
      needed to test); with no key, falls back to the static default
      entry -- both paths offline-verifiable
- [x] Live check (user-run): confirmed 2026-07-19 against a real
      `GEMINI_API_KEY` -- `--list-models --provider=gemini` returned
      Gemini's real, current model lineup (including `gemini-3.5-flash`,
      `gemini-3-flash-preview`, etc.), not just the hardcoded default
- [x] `--effort` is parsed and threaded into all three providers' request
      construction (exact per-provider wire mapping resolved 2026-07-17 —
      see Open Questions §4)
- [x] `-v` prints Claude's real thinking-block text and Gemini's
      `includeThoughts`-marked reasoning trace, both offline-testable
      with canned response JSON; OpenAI prints only the raw reply (no
      thinking output -- documented gap, not a bug)
- [x] A Gemini response with a thought-marked part never lets that
      part's text leak into the parsed HIR (the final-answer part is
      the first part *not* marked `thought: true`)
- [x] `cargo test` passes offline; none of the four sub-features requires a
      live API key to test

**Boundaries specific to this feature:**
- **Always:** keep `--list-models` zero-config (no key, no network, no
  `<INPUT>`); keep `CLAUDE_MODEL`/`GEMINI_MODEL`/`OPENAI_MODEL` precedence
  identical in shape across all three providers.
- **Ask first:** the exact per-provider effort-level wire mapping (Open
  Question below) before implementing the request-struct changes; whether
  a live `--list-models` (network call) is worth building later.
- **Never:** make `--list-models` require an API key; make an unrecognized
  `--effort` value on a provider that doesn't support it a hard error.

**Dependencies:** none. **Files likely touched:** `src/cli.rs`,
`src/main.rs`, `src/frontend/mod.rs`, `src/frontend/{claude,openai,gemini}.rs`.

## Provider Registry: generic adapters + per-model capability resolution (Post-MVP, confirmed 2026-07-17)

**Objective:** two related gaps in how naturalc talks to LLM providers,
confirmed together because the same interface change fixes both:

1. **Adding a provider is currently a whole new `.rs` file.** `ClaudeFrontend`
   and `OpenAIFrontend` are ~90% identical boilerplate (client, api key,
   base URL, model, effort field, request/response structs, `handle_response`)
   differing only in wire shape -- Anthropic's Messages API vs. OpenAI's Chat
   Completions API. Most LLM providers in the wild (Groq, DeepSeek, OpenRouter,
   Ollama, vLLM, Azure OpenAI, Together, etc. -- the same list tools like
   opencode ship) speak one of exactly these two shapes with a different base
   URL/auth/model. Today, adding any of them means hand-writing a fourth
   struct-plus-impl block; it should mean adding one data entry.
2. **`--effort`'s wire mapping (Task 23) is frozen per provider, but the real
   variance is per (provider, model).** Surfaced by two separate cases that
   turn out to be the same underlying gap: Gemini 3-generation models take
   `thinkingConfig.thinkingLevel` (a named string) where the 2.5-generation
   default model (`gemini-2.5-pro`) takes `thinkingConfig.thinkingBudget` (a
   numeric token count) -- and Claude has the identical shape split: modern
   models (Sonnet 5, Opus 4.6+) take a separate `output_config.effort` field,
   but Claude Opus 4.5 needs `thinking: {type: "enabled", budget_tokens: N}`
   instead. Task 23 shipped the modern-model mapping only, with the
   older/other-generation case an accepted, undocumented-as-fixed limitation.
   This section actually closes it.

Scope, resolved during specification: this stays **entirely in-process,
Rust-only** -- no subprocess/external-process protocol (an ACP-style external
adapter was considered and explicitly rejected for this pass; see "Out of
Scope" below). New provider entries are added via a **compile-time Rust
table**, not a runtime-loaded config file (naturalc's existing
"never add a bespoke config file" stance, from ".env support" above, extends
here: a provider registry is still source code, reviewed and tested like any
other change, not user-editable at runtime). `--provider`'s CLI surface
(`Provider` enum, exactly `claude`/`openai`/`gemini`) is **unchanged** by this
pass -- this section builds the mechanism and migrates the two existing
providers it fits; actually adding a new named provider (Groq, DeepSeek,
Ollama, ...) is explicit future work, not part of this spec's acceptance
criteria.

### 1. `ApiStyle` + `ProviderSpec`: a data-driven registry for the two common shapes

- **New `ApiStyle` enum:** `OpenAiCompatible` (Chat Completions shape) and
  `AnthropicCompatible` (Messages API shape). Gemini's `generateContent`
  shape is distinct enough that it is **not** part of this registry --
  `GeminiFrontend` stays its own hand-written implementation, as today.
- **New `ProviderSpec` struct** (one `const` per registry entry):
  `{ name: &'static str, api_style: ApiStyle, base_url_env: Option<&'static
  str>, default_base_url: &'static str, api_key_env: &'static str, model_env:
  &'static str, default_model: &'static str, effort_rules: &'static
  [(&'static str, EffortWireShape)], default_effort_shape: EffortWireShape }`.
  `effort_rules` is an ordered list of `(model_name_prefix, shape)` pairs,
  checked in order against the resolved model name; `default_effort_shape`
  applies when nothing matches.
- **New `EffortWireShape` enum** (for the two registry-covered styles only --
  Gemini's equivalent lives locally in `gemini.rs`, see §2 below):
  `OutputConfigEffort` (Claude modern: top-level `output_config.effort`),
  `ThinkingBudgetTokens` (Claude legacy, e.g. `claude-opus-4-5`: `thinking:
  {type: "enabled", budget_tokens: N}`, no `output_config` at all),
  `ReasoningEffortObject` (OpenAI: `reasoning.effort`).
- **`PROVIDER_REGISTRY: &[ProviderSpec]`** contains exactly two entries for
  this pass: a `CLAUDE_SPEC` (`api_style: AnthropicCompatible`, `effort_rules:
  &[("claude-opus-4-5", ThinkingBudgetTokens)]`, `default_effort_shape:
  OutputConfigEffort`) and an `OPENAI_SPEC` (`api_style: OpenAiCompatible`,
  `effort_rules: &[]`, `default_effort_shape: ReasoningEffortObject`) --
  matching today's `ClaudeFrontend`/`OpenAIFrontend` configuration
  byte-for-byte (same env var names, same default models, same base URLs).
- **New `GenericFrontend` struct**, parameterized by a `&'static
  ProviderSpec`, replacing the bodies of `ClaudeFrontend`/`OpenAIFrontend`:
  same fields as today (client, api key, base URL, model, effort), and
  `compile_to_hir`/`handle_response` branch on `spec.api_style` to build/parse
  the Anthropic-shaped or OpenAI-shaped request -- the exact same logic
  `claude.rs`/`openai.rs` have today, moved into one shared implementation
  instead of two near-duplicates. `Provider::Claude`/`Provider::OpenAI` in
  `build_frontend` construct `GenericFrontend::from_env(&CLAUDE_SPEC, ...)` /
  `GenericFrontend::from_env(&OPENAI_SPEC, ...)`; `Provider::Gemini` is
  unchanged (`GeminiFrontend::from_env(...)`, bespoke, outside the registry).
- **A hypothetical new provider fitting one of the two styles** should need
  exactly: one new `ProviderSpec` const, one new `Provider` enum variant, one
  new match arm each in `build_frontend` and `PROVIDER_ENV_VARS` -- no new
  struct, no new `impl Frontend`, no new request/response types. (Adding a
  real one -- Groq, DeepSeek, Ollama, etc. -- is explicit future work, not
  landed by this spec; see "Out of Scope" below.)

### 2. Per-(provider, model) effort capability resolution

- **`fn effort_wire_shape(spec: &ProviderSpec, model: &str) -> EffortWireShape`**
  walks `spec.effort_rules` for the first prefix match against `model`,
  falling back to `spec.default_effort_shape`. Pure, offline-testable, no
  network. `GenericFrontend::compile_to_hir` calls this with `&self.model`
  (the already-resolved model, after `--model`/env-var/default precedence)
  every request, rather than assuming one fixed shape for the whole
  provider's lifetime.
- **Claude's `ThinkingBudgetTokens` shape**, when resolved: the request omits
  `output_config` entirely and instead sends `thinking: {type: "enabled",
  budget_tokens: N}`, where `--effort low|medium|high` maps to a sensible
  ascending token budget (exact numbers are an implementation-time judgment
  call, not fixed by this spec -- mirror the ordering already used for
  Gemini's `thinkingBudget` mapping in Task 23).
- **Gemini gains the equivalent resolution**, implemented locally in
  `gemini.rs` (not through the shared registry, since Gemini stays outside
  it): a model name starting with `"gemini-3"` uses
  `generationConfig.thinkingConfig.thinkingLevel` (`--effort low|medium|high`
  mapped 1:1 to Gemini 3's `"low"|"medium"|"high"` -- its `"minimal"` level
  has no naturalc equivalent and is not used); any other model name
  (including the unchanged default, `gemini-2.5-pro`) keeps today's
  `thinkingConfig.thinkingBudget`, unchanged from Task 23.
- **Detection is a plain string-prefix match on the resolved model name** --
  no live capability-discovery call to the provider (that would violate "no
  live LLM API call from a tool call" for tests and add a network dependency
  to construction). An unrecognized/future model name falls back to each
  provider's current default shape, matching today's behavior exactly (never
  a regression for a model this can't yet classify).

**Acceptance criteria:**
- [x] `ApiStyle`, `ProviderSpec`, `EffortWireShape` exist in
      `src/frontend/generic.rs`. Implementation deviation from this
      section's original wording: rather than one aggregated
      `PROVIDER_REGISTRY: &[ProviderSpec]` slice, each provider module
      holds its own private `CLAUDE_SPEC`/`OPENAI_SPEC` const (nothing
      iterates over "all specs" at once -- `build_frontend`/`select_provider`
      already dispatch via the closed `Provider` enum, so a runtime-iterable
      collection wasn't needed to satisfy this section's actual goal: one
      const per provider, no new struct/impl)
- [x] `GenericFrontend` implements `Frontend` for both `ApiStyle` variants;
      every existing `claude.rs`/`openai.rs` test (model override, api-key
      precedence, effort field presence/shape, response parsing, error
      handling) passes -- migrated into `generic.rs` where the shared logic
      now lives, or adapted for the wrapper's field path; this is a
      refactor, not a behavior change
- [x] `build_frontend` for `Provider::Claude`/`Provider::OpenAI` constructs a
      `GenericFrontend` from the matching spec; `Provider::Gemini`
      is untouched
- [x] A test-only third `ProviderSpec` (fitting one of the two `ApiStyle`s)
      constructs a working `GenericFrontend` and serializes a correct request
      -- demonstrating that a real new provider needs no new struct/impl
      (Task 36; two were added, one per `ApiStyle`)
- [x] `effort_wire_shape` resolves `OutputConfigEffort` for Claude's default
      model, `ThinkingBudgetTokens` for `claude-opus-4-5`, and
      `ReasoningEffortObject` for any OpenAI model
- [x] A Claude request for a `ThinkingBudgetTokens`-resolved model omits
      `output_config` and includes `thinking.budget_tokens` instead
- [x] A Gemini request for a `gemini-3`-prefixed model uses
      `thinkingConfig.thinkingLevel`; any other model (including the
      unchanged default) still uses `thinkingConfig.thinkingBudget`
- [x] `cargo test` offline-green (165 lib + 2 + 7 + 27 + 59); clippy clean;
      no live API key needed for any of the above

**Boundaries specific to this feature:**
- **Always:** keep capability resolution (`effort_wire_shape` and Gemini's
  equivalent) a pure function of static strings -- no network call, no
  live capability discovery; fall back to each provider's current default
  shape for any unrecognized model name, never a hard error or a regression
  for models this can't classify.
- **Ask first:** actually adding a new named provider to `--provider`/the
  registry (Groq, DeepSeek, Ollama, etc.) -- this spec only builds the
  mechanism and migrates the two providers that already exist; any change to
  `Provider`'s CLI enum values or `--provider`'s set of accepted strings;
  any move toward a runtime-loaded/user-editable provider config file
  (rejected for this pass, consistent with the ".env support" section's
  "never add a bespoke config file" stance) or an external-process/subprocess
  adapter protocol (ACP-style -- considered and explicitly out of scope, see
  below).
- **Never:** change any existing provider's default model, default request
  shape, or observed behavior for a model already covered by today's tests --
  this section is an internal refactor plus a genuine bug fix (the
  per-model effort gap), not a behavior change for anyone not hitting a
  legacy/Gemini-3 model.

**Out of Scope (this section):** an external-process adapter protocol
(spawning a subprocess and talking over stdio/JSON-RPC, à la Zed's Agent
Client Protocol) was explicitly considered and rejected for this pass --
naturalc's provider variance turns out to be "two request shapes plus
per-model quirks," not "arbitrary external logic," so a compile-time Rust
registry solves it with far less surface area (no subprocess lifecycle, no
new security boundary, no protocol versioning). Revisit only if a real
provider shows up that fits neither `ApiStyle`, or if the actual motivating
need becomes "let someone plug in an adapter without any naturalc rebuild at
all." Adding real new provider entries (Groq, DeepSeek, Ollama, etc.) to the
registry is likewise out of scope -- this section only builds and proves the
mechanism via the two providers it already has.

**Dependencies:** Task 23 (`--effort`) must already exist -- this section
extends and partially fixes it, rather than introducing `--effort` fresh.
**Files likely touched:** new `src/frontend/generic.rs` (`GenericFrontend`,
`ApiStyle`, `ProviderSpec`, `EffortWireShape`, `PROVIDER_REGISTRY`,
`effort_wire_shape`), `src/frontend/claude.rs` and `src/frontend/openai.rs`
(become thin `CLAUDE_SPEC`/`OPENAI_SPEC` consts plus their existing test
suites, re-pointed at `GenericFrontend`), `src/frontend/gemini.rs`
(model-prefix capability resolution added, no other change),
`src/frontend/mod.rs` (`build_frontend` wiring).

### 3. xAI and Mistral: the first new registry entries (confirmed 2026-07-19)

**Objective:** §1 above explicitly deferred "actually adding a new named
provider" as future work, gated behind asking first. Asked and approved --
xAI (Grok) and Mistral (La Plateforme) both speak the plain OpenAI-
compatible `/v1/chat/completions` + `/v1/models` shape, so each needed
exactly what §1 promised: one new `ProviderSpec` const, one new `Provider`
enum variant, one new `PROVIDER_ENV_VARS` entry, one new match arm each in
`build_frontend`/`list_models` -- no new struct, no new `impl Frontend`, no
new request/response types.

- **`src/frontend/xai.rs` / `src/frontend/mistral.rs`** -- thin wrappers
  around `GenericFrontend`, byte-for-byte the same shape as `openai.rs`
  (`XAI_SPEC`/`MISTRAL_SPEC`, `api_style: OpenAiCompatible`). `XAI_API_KEY`/
  `XAI_MODEL`/`XAI_BASE_URL`, default model `grok-4`, key from
  `https://console.x.ai/`. `MISTRAL_API_KEY`/`MISTRAL_MODEL`/
  `MISTRAL_BASE_URL`, default model `mistral-large-latest`, key from
  `https://console.mistral.ai/api-keys`. Both `effort_rules: &[]`,
  `default_effort_shape: ReasoningEffortObject` -- whether either actually
  honors a `reasoning.effort` field is unverified (same "re-verify against
  live docs" caveat OpenAI's own shape already carries in §1); `--effort`
  is opt-in, so an unrecognized field is the worst case, not a hard
  failure.
- **`--model` accepts `xai`/`grok` and `mistral` as provider-prefix aliases
  too** (`main.rs::split_provider_prefixed_model`), e.g. `--model=grok/
  grok-4`.
- **Model listing refactored, not duplicated a third time:**
  `openai.rs`'s `known_models`/`parse_models_list` (live `GET /models` +
  non-chat-family filtering) generalized into `generic.rs` as
  `known_models_openai_compatible`/`parse_openai_compatible_models_list`,
  parameterized by `&ProviderSpec` and a provider label for messages --
  `openai.rs`, `xai.rs`, and `mistral.rs` all call the same shared function
  instead of tripling ~80 lines of identical parsing. The non-chat
  substring filter (`whisper`, `tts`, `dall-e`, `embed`, `moderation`,
  `davinci-002`, `babbage-002`) was already broad enough to also exclude
  Mistral's `mistral-embed`/`codestral-embed` with no changes needed.

**Acceptance criteria:**
- [x] `Provider::XAI`/`Provider::Mistral` parse from `--provider=xai`/
      `--provider=mistral`; `PROVIDER_ENV_VARS` includes both
- [x] `build_frontend`/`list_models` construct/list both via the shared
      `GenericFrontend`/`known_models_openai_compatible` machinery, no new
      per-provider request/response types
- [x] `--model=xai/<name>` and `--model=mistral/<name>` (and `grok/<name>`)
      resolve both the provider and the bare model name, same conflict-
      detection rule as the existing three providers
- [x] `known_models_openai_compatible`/`parse_openai_compatible_models_list`
      are unit-tested once in `generic.rs` (canned JSON, no live call);
      `openai.rs`/`xai.rs`/`mistral.rs` each keep only a thin wiring test
      proving their own `ProviderSpec` reaches the shared path
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** §1's `GenericFrontend`/`ProviderSpec`/`ApiStyle`
machinery. **Files likely touched:** new `src/frontend/xai.rs`,
`src/frontend/mistral.rs`; `src/frontend/generic.rs` (shared model-listing
functions), `src/frontend/openai.rs` (delegates to the shared functions),
`src/frontend/mod.rs` (`Provider` variants, `PROVIDER_ENV_VARS`,
`build_frontend`, `list_models`), `src/main.rs` (provider-prefix aliases),
`src/cli.rs` (test coverage for the new `--provider` values).

## Prompt Caching: cut compile time and token usage (Post-MVP, confirmed 2026-07-19)

**Objective:** `SYSTEM_PROMPT` (several KB -- every HIR node kind's schema
plus dozens of few-shot examples) is sent, byte-identical, on *every*
frontend call this compiler ever makes -- Pass 1 skeleton, Pass 2 body,
and every semantic-repair retry. Each provider handles a repeated,
identical prompt prefix differently; using each one's own mechanism cuts
both latency and input-token cost on every call after the first, with no
change to what gets generated.

- **Claude (Anthropic): explicit, opt-in.** Anthropic's prompt caching is
  not automatic -- it requires marking the cacheable prefix with
  `cache_control: {"type": "ephemeral"}`. `MessagesRequest.system` changed
  from a plain string to a one-element content-block array
  (`[{"type": "text", "text": SYSTEM_PROMPT, "cache_control":
  {"type": "ephemeral"}}]`) -- the shape Anthropic's Messages API accepts
  either way, so this is not a breaking wire change, just a more specific
  one. No `anthropic-beta` header -- prompt caching is GA on the Messages
  API this project targets, not gated behind a beta flag (unverified
  against a live call, same "re-verify against live docs" caveat every
  other wire-shape choice in this codebase already carries).
- **OpenAI, xAI, Mistral (all `ApiStyle::OpenAiCompatible`): automatic,
  no request change.** OpenAI's platform (and xAI's/Mistral's, both
  documented as OpenAI-compatible including this behavior) caches an
  identical prompt prefix ≥1024 tokens automatically, server-side, keyed
  on exact prefix match from the start of the request. `SYSTEM_PROMPT` is
  already the first message (`role: "system"`) and already byte-identical
  every call, so this already qualifies -- nothing to change here.
- **Gemini: implicit caching, no request change** for the same reason
  (Gemini 2.5+ caches a shared, unchanged prefix automatically within a
  short TTL). Explicit context caching (a separate `CachedContent`
  resource, created via its own API call, referenced by name, with its
  own storage/TTL management) is real but meaningfully more complex for
  a marginal gain over implicit caching for this compiler's call
  pattern -- not pursued this pass.
- **Net effect:** only Claude needed an actual code change. The other
  four providers' caching is already active by construction (an
  unavoidable side effect of `SYSTEM_PROMPT` already being sent
  identically, first, every time) -- confirmed by reading each
  provider's own caching docs, not verified via a live call showing
  reduced billed input tokens (see Boundaries).

**Acceptance criteria:**
- [x] Claude's request sends `system` as a content-block array with
      `cache_control: {"type": "ephemeral"}` on the `SYSTEM_PROMPT` block
- [x] Every existing Anthropic-compatible request-shape test still passes
      (skeleton, body, repair, effort variants) -- this is a wire-shape
      change, not a behavior change
- [x] `cargo test` offline-green; clippy clean

**Boundaries:**
- **Always:** keep `SYSTEM_PROMPT` itself byte-identical across every
  call within a run -- any per-call variation in the cached prefix
  (e.g. interpolating `file` or other per-call data into it) would
  defeat every provider's caching, explicit or automatic, by breaking
  the exact-match requirement.
- **Ask first:** Gemini explicit `CachedContent` (extra API surface,
  its own lifecycle to manage) -- out of scope this pass, revisit only
  if implicit caching proves insufficient in practice.
- **Never:** claim this section's savings are *measured* -- they follow
  from each provider's own documented caching behavior, not from a live
  call comparing billed tokens before/after (per this project's
  boundary: live LLM calls are never made from a tool call; a user-run
  live check with `-v`'s per-call token usage, comparing a cached vs.
  uncached run, is the way to actually confirm this on a given account).

**Dependencies:** none. **Files likely touched:** `src/frontend/generic.rs`
(`MessagesRequest.system`, new `SystemBlock`/`CacheControl` structs).

## Turing-Complete Core: Primitive Control Flow + Algebraic Data Types (Post-MVP, confirmed 2026-07-17)

**Objective:** two coupled changes, decided together because they share one
motivation — make the HIR schema *specific and detailed* rather than
abstractive, on the theory that an LLM front end emits a flat, explicit,
assembly-like schema more reliably than a nested, structured one. This is a
**breaking replacement**, not an addition: `Stmt::If`/`Stmt::While` and
`Ty::Struct`/`StructDef` are removed from the schema entirely, not kept
alongside the new nodes. It also closes the practical gap in
Turing-completeness that recursion + conditionals alone don't close: without
some form of unbounded, self-referential storage, the language cannot express
a list or tree of arbitrary size — see "Algebraic Data Types" below.

This section **supersedes "Post-MVP Language Features" §4 (Structs)**
above, which is kept only for its historical design record — do not
implement it as written; `Ty::Struct`/`StructDef` are replaced by
`Ty::Adt`/`AdtDef` here (a plain struct is now expressed as a single-variant
ADT). It also **resolves Open Question 1** below (if-based vs switch-based
control flow — neither; the answer is flat label/jump).

### 1. Primitive control flow: labels and jumps

- **Removed:** `Stmt::If { cond, then, else }`, `Stmt::While { cond, body }`.
- **New `Stmt` variants**, replacing them:
  - `Label { name: String }` — marks a jump target. Names are unique within
    a function.
  - `Jump { target: String }` — unconditional jump to a `Label` in the same
    function (forward or backward).
  - `CondJump { cond: Expr, if_true: String, if_false: String }` — `cond`
    must be `Ty::Bool`; both targets are `Label`s in the same function.
- **A function body is a flat `Vec<Stmt>`** (unchanged type — `Stmt` just has
  different variants now). There is no other nesting; `Let`/`Assign`/
  `Return`/`Expr` statements are unchanged and appear directly in this flat
  sequence, interleaved with `Label`/`Jump`/`CondJump`.
- **Termination discipline, enforced at HIR validation (not left to
  `clang`):** a `Return`, `Jump`, or `CondJump` statement must be
  immediately followed by either a `Label` or the end of the function body —
  no statement may fall between a terminator and the next label. A function
  body that does not end in a terminating statement is a semantic error (no
  implicit fallthrough return). This makes "dead code after a terminator" —
  today silently ignored for code after `return` — an explicit compile
  error instead.
- **Variable scoping is intentionally *not* fully solved here.** `Let`
  introduces a name into scope for every subsequent statement in program
  order (by position in the flat list) through the end of the function — no
  block scoping, since there are no nested blocks anymore. `validate` does
  **not** perform reachability/dominance analysis: a backward `Jump` to a
  point before a `Let` that a later statement depends on is not caught by
  the compiler. This is a deliberate, documented gap (same class of pitfall
  as C's `goto`-into-scope), not an oversight — see Open Questions below.
- **Lowering simplifies, it doesn't just change.** Each `Label` maps 1:1 to
  an LLVM basic block; `Jump` → `br label %<target>`; `CondJump` → `br i1
  <cond>, label %<if_true>, label %<if_false>`. `lower.rs` no longer
  synthesizes block structure from nested `if`/`while` ASTs — the HIR
  already names its own basic blocks.

**Acceptance criteria:**
- [ ] `Stmt::If`/`Stmt::While` no longer exist anywhere in `src/hir.rs`
- [ ] `Label`/`Jump`/`CondJump` parse and validate; unresolved jump target,
      duplicate label name in one function, and non-bool `CondJump`
      condition each produce a distinct semantic error
- [ ] A function body not ending in `Return`/`Jump`/`CondJump` is a
      semantic error; a statement immediately following a terminator
      without an intervening `Label` is a semantic error
- [ ] A goto-style rewrite of the existing FizzBuzz/while-loop fixture
      (label/condjump/jump equivalent) compiles, links, and runs, producing
      output byte-identical to the old `while`-based version
- [ ] Every new `Stmt` variant has ≥1 lowering test (Checkpoint B invariant
      carried forward)

**Boundaries specific to this feature:**
- **Always:** validate every jump target and the terminator-discipline rule
  at HIR-validation time — never let malformed control flow reach `clang`'s
  IR verifier as the first line of defense.
- **Ask first:** any move toward real dominance/liveness analysis for
  variable scoping — the current stance (documented gap, not solved) is a
  deliberate scope decision, not a placeholder to silently improve later.
- **Never:** silently drop a statement after a terminator instead of
  flagging it as a compile error (the old if/while behavior); leave a
  function without a terminating statement to fail only at `clang`.

### 2. Algebraic Data Types (sum types, with heap indirection for recursion)

- **New top-level schema**, replacing `Module.structs`/`StructDef`:
  `Module.adts: Vec<AdtDef>`, where `AdtDef { name: String, variants:
  Vec<VariantDef> }` and `VariantDef { name: String, fields: Vec<Param> }`
  (reusing the existing `Param { name, ty }` shape, same as `StructDef`
  fields did). Variant names are unique within an `AdtDef`; field names are
  unique within a variant. A plain product type (what used to be a
  `StructDef`) is simply an `AdtDef` with exactly one variant.
- **New `Ty::Adt(String)`**, replacing `Ty::Struct(String)` — names an
  `AdtDef` in the *same* module (same same-module-only stance structs took;
  cross-module ADT export/import remains out of scope).
- **New `Ty::Box(Box<Ty>)`** — a heap pointer to a value of the inner type.
  This is the *only* mechanism for indirection in the language; it exists
  specifically to let an ADT variant reference its own (or another) ADT
  type without creating an infinite-size type — the same role `Box<T>`
  plays in Rust's recursive enums.
- **Self-reference rule, generalized from structs':** walking a variant's
  field types (recursing into `Ty::Array`'s `elem` and `Ty::Adt`'s target,
  exactly as `StructDef`'s self-reference check already does) — a field
  typed `Ty::Adt(X)` where `X` is reachable back to the ADT being checked is
  still a semantic error (infinite size). A field typed `Ty::Box(Ty::Adt(X))`
  is **not** walked further — a `Box` field is always pointer-sized
  regardless of what it points to, so it legally closes a cycle. This is
  what makes `List = Nil | Cons(i64, Box<List>)` valid where a hypothetical
  unboxed `Cons(i64, List)` is (still, correctly) rejected.
- **New `Expr` variants**, replacing `StructLit`/`FieldAccess`:
  - `AdtLit { adt: String, variant: String, fields: Vec<FieldInit>, ty: Ty }`
    — constructs one variant's value. `variant` must be declared on `adt`;
    `fields` must supply every field of that variant exactly once, with
    matching types (missing/extra/mistyped — same distinct-error shape as
    today's `StructLit` check); `ty` must equal `Ty::Adt(adt)`.
  - `AdtTag { value: Box<Expr>, ty: Ty }` — extracts the runtime variant
    discriminant as `Ty::I64` (0-based, declaration order). This is how a
    program implements "pattern matching": compare the tag with an
    `IntLit`, then `CondJump` on the comparison.
  - `AdtField { value: Box<Expr>, variant: String, field: String, ty: Ty }`
    — reads a field assuming `value`'s runtime tag equals `variant`. `variant`
    must be declared on `value`'s `Ty::Adt`; `field` must exist on that
    variant; `ty` must equal the field's declared type. **Statically
    unchecked, runtime-trapping**, same posture as array indexing: `validate`
    checks everything checkable at compile time (names, types) but not
    "does this specific value actually hold that variant" — a real mismatch
    at runtime traps via `abort()`, the same mechanism as the array
    out-of-bounds trap, not undefined behavior.
  - `Box { value: Box<Expr>, ty: Ty }` — heap-allocates space for `value`'s
    type, stores it, produces a `Ty::Box(value.ty())` pointer. `ty` must
    equal that.
  - `Unbox { value: Box<Expr>, ty: Ty }` — dereferences a `Ty::Box(inner)`
    pointer, loading the pointee. `ty` must equal `inner`.
- **Removed:** `StructLit`, `FieldAccess`, `Ty::Struct`, `StructDef`,
  `Module.structs`.
- **Lowering:** one LLVM struct type per `AdtDef` — `%adt.<Name> = type {
  i32, [<max_variant_size> x i8] }` (discriminant tag + a byte buffer sized
  to the largest variant; `AdtLit` stores the tag then writes that variant's
  fields into the buffer via a bitcast pointer, `AdtField` bitcasts and
  reads, `AdtTag` just loads the `i32`). `Ty::Box(_)` lowers to `ptr` (the
  same representation `Ty::Str` already uses); `Expr::Box` lowers to `call
  ptr @malloc(i64 <sizeof inner>)` + store; `Expr::Unbox` to a `load`.
  `declare ptr @malloc(i64)` joins the existing libc declarations
  (`printf`, `abort`, `exit`, `dprintf`, `strtoll`, `strtod`). The exact
  byte-buffer/GEP scheme is an implementation detail to work out at Task
  time (like the array bounds-check codegen was) — this spec fixes the JSON
  schema and the observable behavior, not the precise `.ll` shape.
- **No `free`/GC in this pass.** Heap allocations are never freed — the
  process's heap grows monotonically for its whole lifetime. Same
  "revisit only if it proves insufficient" stance the project already takes
  on `-O` flags and pass-by-value structs; flagged explicitly as an open
  question below, not silently decided.

**Acceptance criteria:**
- [ ] `Module.adts` parses; `AdtDef`/`VariantDef` round-trip through serde
- [ ] Duplicate variant name within an `AdtDef`, or duplicate field name
      within a variant, is a semantic error
- [ ] `Ty::Adt` resolves to a same-module `AdtDef`; unresolved name is a
      semantic error
- [ ] `Ty::Box(inner)` resolves whenever `inner` resolves
- [ ] A directly self-referential (unboxed) ADT variant is a semantic error
      at validation, not infinite recursion in the validator; the same
      cycle through a `Box` field is legal
- [ ] `AdtLit`/`AdtTag`/`AdtField`/`Box`/`Unbox` each validate per the rules
      above, each with a malformed-fixture test naming the distinct error
- [ ] A non-recursive ADT fixture (tagged union, e.g. `Shape = Circle{r:
      f64} | Rectangle{w: f64, h: f64}`) constructs, tag-dispatches via
      `AdtTag` + `CondJump`, reads fields via `AdtField`, and prints correct
      derived output (offline e2e)
- [ ] A recursive ADT fixture (`List = Nil | Cons{head: i64, tail:
      Box<List>}`) builds a several-element list, walks it via a label/jump
      loop, and prints the correct sum of its elements (offline e2e) — the
      concrete proof of the Turing-completeness objective
- [ ] Emitted `.ll` contains exactly one `malloc` call per `Box` expression
      evaluated, no `free`
- [ ] No `StructDef`/`Ty::Struct` remain anywhere in `src/hir.rs` after
      migration
- [ ] Every existing fixture/example using `if`/`while`/`struct`
      (`examples/structs.md`, `examples/rectangle.md`,
      `examples/calculator.md`, `examples/fibonacci.txt`, `examples/main.txt`,
      and all `tests/fixtures/*.json` using those nodes) is rewritten to the
      new primitives — not deleted, not left broken
- [ ] `SYSTEM_PROMPT` fully rewritten for the new schema, with few-shot
      examples covering: a loop via `label`/`cond_jump`/`jump`, a
      non-recursive ADT, and a recursive ADT built with `box`/`unbox`;
      prompt/schema sync tests updated for every new node kind (no-wildcard
      matches over `Ty`/`Stmt`/`Expr` variants force this, per the existing
      `prompt.rs` pattern)
- [ ] `cargo test` offline-green; `cargo clippy -- -D warnings` clean

**Boundaries specific to this feature:**
- **Always:** validate every `AdtLit`/`AdtField`/`AdtTag` against the
  module's own `AdtDef`s at HIR-validation time — never LLM-trusted, same
  stance structs took. Keep the array-style "static checks at validate
  time, runtime trap for the rest" posture for `AdtField`'s unchecked
  variant read.
- **Ask first:** heap reclamation strategy (GC, arena-with-scope-exit-free,
  a manual `free`-style intrinsic) — deliberately deferred, not decided by
  this pass; cross-module ADT export/import (same conservative stance
  structs took); any relaxation of the "no dominance analysis" variable-
  scoping limitation into something more rigorous.
- **Never:** allow a directly-recursive (unboxed) ADT variant to pass
  validation; let a `Box`/`Unbox` type mismatch reach lowering instead of
  being caught at validation.

**Dependencies:** none outstanding, but this is a breaking replacement — it
touches `src/hir.rs` (major rewrite: remove `Stmt::If`/`While`,
`Ty::Struct`/`StructDef`; add `Stmt::Label`/`Jump`/`CondJump`,
`Ty::Adt`/`Ty::Box`, `AdtDef`/`VariantDef`, `Expr::AdtLit`/`AdtTag`/
`AdtField`/`Box`/`Unbox`), `src/lower.rs` (major rewrite, net simpler for
control flow, new for ADTs/heap), `src/frontend/prompt.rs` (full
`SYSTEM_PROMPT` rewrite), every `tests/fixtures/*.json` and
`examples/*` using `if`/`while`/`struct` today, `tests/hir_validate.rs`,
`tests/e2e_backend.rs`.

## Compilation Configuration: `.env` support (Post-MVP, confirmed 2026-07-17)

**Objective:** naturalc's only real "configuration" today is provider
credentials and model overrides, all read from real process environment
variables (`ANTHROPIC_API_KEY`, `CLAUDE_MODEL`, `OPENAI_API_KEY`,
`OPENAI_BASE_URL`, `OPENAI_MODEL`, `GEMINI_API_KEY`, `GEMINI_MODEL`) —
see "Model Selection & Reasoning Effort" above. This is deliberately
**not** a general compiler-configuration feature (no `-O`/`-o`/`--emit`
env-var overrides, no naturalc-specific config file/schema) — those are
already CLI-flag-only with sane defaults and don't need it. The one real
gap: a developer has no convenient, per-project way to set these without
either exporting them in their shell profile (leaks across projects) or
retyping `--api-key` on every invocation (the project's own
`tasks/plan.md` Task 9 note explicitly avoids ever typing a raw key into
an agent tool call, for the same reason it shouldn't need to go in shell
history either).

Comparison against other compilers (informs the "no bespoke config file"
decision below): gcc/clang/rustc are CLI-flag-only — `CFLAGS`/`RUSTFLAGS`
are build-tool (make/cargo) conventions, not read by the compiler binary
itself, and none of them has a compiler-level *project* config file
(`Cargo.toml`/`.cargo/config.toml` belong to cargo, not `rustc`). `go
build` reads env vars directly plus `go env -w`, which persists to a
*user-level* file, not a project one. None of these deal with secrets.
naturalc's actual need — credentials + model selection — is closer to how
credential-bearing CLIs (`gh`, `aws`, `stripe`) layer flag → env var → a
config/credentials file, which is the shape this section adopts, scoped
to exactly the env vars already documented above.

- **New dependency:** [`dotenvy`](https://crates.io/crates/dotenvy) (the
  maintained fork of the unmaintained `dotenv` crate) — the de facto
  standard `.env` loader in the Rust ecosystem.
- **Load point:** `src/main.rs`, once, before any other startup logic
  (argument parsing, provider selection). Not in library code (`src/
  frontend/mod.rs` etc.) — `cargo test`'s unit/integration tests call
  library functions directly or spawn the compiled binary from a
  temp-dir cwd (see `tests/cli_flags.rs`/`tests/e2e_backend.rs`), never
  through `main()`'s own startup path, so this cannot affect test
  hermeticity by construction, not just by convention.
- **Scope: current working directory only, no parent-directory search.**
  Explicitly load `./.env` (e.g. `dotenvy::from_path(".env")`), never
  `dotenvy::dotenv()`'s default behavior of walking up parent
  directories — that default risks silently picking up an unrelated
  `.env` from a parent directory (a different project's secrets) when
  naturalc is invoked from a nested working directory. A missing `./.env`
  is not an error (silently proceed, same as today with no file); a
  `./.env` that exists but fails to parse (malformed syntax) **is** a
  clear usage error to stderr, exit code 2 — consistent with the
  project's "never silently drop a diagnosable problem" stance elsewhere
  (e.g. LLM diagnostics), not silently ignored like a missing file would
  be, since a malformed file the user clearly intended to use is a real
  mistake worth surfacing.
- **Precedence, extending (not replacing) the existing chain:** `--api-key`/
  `--model` flag > real OS environment variable (set before naturalc ran)
  > `.env`-loaded variable > provider's built-in `DEFAULT_MODEL` constant.
  This is standard `.env`-loader semantics (a real env var already set
  always wins over the file) layered under the precedence "Model
  Selection & Reasoning Effort" already established — no existing
  precedence rule changes, `.env` only ever fills in a variable that
  would otherwise be unset.
- **Never logged.** `.env`-sourced values flow through the exact same
  `std::env::var(...)` calls every provider frontend already makes
  (`claude.rs`/`openai.rs`/`gemini.rs`) — no new code path that could
  accidentally print a key. `-v` output and `Debug for Args` continue
  redacting `--api-key` exactly as today; nothing about `.env` changes
  what gets logged, only what populates the environment before those
  existing reads happen.
- **`.env` added to `.gitignore`** — same treatment as `/.naturalc` (the
  HIR cache directory): a per-developer local file, never committed.

**Acceptance criteria:**
- [ ] With no `.env` file present, behavior is byte-for-byte identical to
      today (no regression)
- [ ] A `.env` file in the cwd setting e.g. `ANTHROPIC_API_KEY=...` is
      picked up when the real environment variable is unset, verified by
      a live run (same "agent never types a key" protocol as every other
      live check in this project)
- [ ] A real OS environment variable already set takes precedence over
      the same key present in `.env` (offline-testable: set an env var
      in the test process, write a conflicting `.env`, assert the env
      var's value wins)
- [ ] A malformed `.env` (e.g. a line with no `=`) produces a clear
      usage error and exit code 2, not a panic or a silently-ignored file
- [ ] `.env` is listed in `.gitignore`
- [ ] `cargo test` behavior is unaffected whether or not a `.env` file
      exists at the repo root (verifies the "main.rs-only load point"
      design decision actually holds, not just that it's intended to)

**Boundaries specific to this feature:**
- **Always:** load `.env` from the cwd only, before any other startup
  logic; let a real environment variable win over the same key in
  `.env`; keep `.env` out of version control.
- **Ask first:** any parent-directory search behavior, a `--env-file`
  flag to point at a different path, or extending `.env` coverage beyond
  the provider env vars already documented in "Model Selection &
  Reasoning Effort" (e.g. never make `-O`/`-o`/`--emit`/cache-directory
  configurable this way without a separate, explicit decision) — this
  section's scope is deliberately narrow.
- **Never:** add a naturalc-specific configuration file or schema (e.g.
  `naturalc.toml`, `.naturalcrc`) — explicitly rejected in favor of the
  plain `.env` convention already familiar from every other ecosystem;
  log or echo a value sourced from `.env` anywhere `-v`/`Debug` output
  doesn't already redact the equivalent CLI flag.

**Dependencies:** none. **Files likely touched:** `Cargo.toml` (+
`dotenvy`), `src/main.rs`, `.gitignore`, `tests/cli_flags.rs`.

## Unary Operators: negation and boolean `not` (Post-MVP, confirmed 2026-07-17)

**Objective:** `-5` and "not this flag" are missing entirely today — the
only way to negate a number is `0 - 5`, and there is no way to invert a
`bool` at all. This is a genuine gap, not a deliberate MVP cut (unlike
generics/closures/GC): every other mainstream language treats unary
negation and boolean negation as basic, unremarkable operators, and their
absence is the kind of thing that trips up plain-English input in ordinary
ways ("if the number is NOT negative", "the opposite of this condition").

- **New `Expr::Unary { op: UnaryOp, value: Box<Expr>, ty: Ty }`** — a
  dedicated variant, not folded into `BinOp`. `BinOp` structurally implies
  two operands (`lhs`/`rhs`); forcing a unary operator through it (e.g. via
  a dummy second operand) would violate the HIR's existing "every node kind
  is explicit, no coercion tricks" stance that the no-wildcard-match
  pattern in `prompt.rs` exists to enforce.
- **`UnaryOp` is one of two lowercase strings:** `"neg"` (arithmetic
  negation: `i64 -> i64` or `f64 -> f64`, `ty` must match `value`'s type
  exactly) and `"not"` (boolean negation: `bool -> bool`). No bitwise-not:
  there are currently zero bitwise operators (`&`/`|`/`^`/`<<`/`>>`)
  anywhere in the language, so an isolated bitwise-not would be
  inconsistent scope creep for what is otherwise a small, well-bounded
  feature — bitwise operators, if ever wanted, are a separate, larger
  decision to make as a group.
- **No placement restriction.** Unlike `Concat`/`to_str` (print-argument-
  only, to avoid needing a runtime string value or heap allocation), a
  `Unary` expression may appear anywhere an ordinary expression can: `let`,
  `assign`, `return`, a function argument, or nested inside another
  expression (including another `Unary` or a `Binary`). There is no
  architectural reason to restrict it — `neg`/`not` need no allocation and
  produce an ordinary scalar value exactly like their operand's type.
- **Validation:** `"neg"` on a non-numeric operand (`bool`, `str`, array,
  ADT) is a semantic error naming the mismatch; `"not"` on a non-`bool`
  operand is likewise a semantic error — same distinct-error shape as the
  existing `BinOp` operand-type-mismatch check.
- **Lowering:** `"neg"` on `i64` emits `sub i64 0, %x` (LLVM has no
  dedicated integer negate instruction); `"neg"` on `f64` emits `fneg
  double %x` (LLVM's dedicated float-negate instruction); `"not"` emits
  `xor i1 %x, true`. No new libc declarations, no new traps, no change to
  any existing lowering path.

**Acceptance criteria:**
- [x] `Expr::Unary` parses; `"neg"` type-checks `i64 -> i64` and `f64 ->
      f64`; `"not"` type-checks `bool -> bool`; `ty` must exactly match
      (`"neg"`) or be `bool` (`"not"`), same as every other typed `Expr`
      node
- [x] `"neg"` on a `bool`/`str`/array/ADT operand is a semantic error
      naming the mismatch; `"not"` on a non-`bool` operand is likewise a
      distinct semantic error
- [x] A `Unary` expression is legal anywhere an ordinary `Expr` is --
      proven via `let`, a function argument, nested inside `Binary`, and a
      `cond_jump` condition (`assign`/`return` are structurally identical
      to `let` for validation purposes, not separately fixture-tested)
- [x] Lowering emits `sub i64 0, ...` for integer `"neg"`, `fneg double
      ...` for float `"neg"`, and `xor i1 ..., true` for `"not"`; each has
      at least one lowering test (Checkpoint B's invariant, carried
      forward)
- [x] An e2e fixture using both operators (a negative-number computation
      and an inverted boolean flag controlling a `cond_jump`) compiles,
      links, and runs, printing the correct result
- [x] `SYSTEM_PROMPT` updated with the new `Expr::Unary` shape and a
      few-shot example; prompt/schema sync tests updated (no-wildcard
      matches over `Expr`/new `UnaryOp` force this, per the existing
      `prompt.rs` pattern)
- [x] `cargo test` offline-green (167 lib + 2 + 7 + 28 + 62); clippy clean

**Boundaries specific to this feature:**
- **Always:** validate operand type before lowering (never let a
  type-mismatched `Unary` reach LLVM IR generation); keep `"neg"`/`"not"`
  exactly type-preserving (no implicit coercion, matching every other
  `Expr` node's existing "no implicit coercions anywhere" rule).
- **Ask first:** adding bitwise operators (bitwise-not or otherwise) --
  explicitly out of scope for this pass, a separate decision if ever
  wanted.
- **Never:** restrict where `Unary` may appear the way `Concat`/`to_str`
  are restricted -- there is no allocation/runtime-value reason to, and
  doing so anyway would be an inconsistent, unmotivated restriction.

**Dependencies:** none. **Files likely touched:** `src/hir.rs` (new
`Expr::Unary`, `UnaryOp`), `src/lower.rs` (three new lowering cases),
`src/frontend/prompt.rs` (new `Expr` shape + few-shot example),
`tests/fixtures/*`, `tests/hir_validate.rs`, `tests/e2e_backend.rs`.

## Void Function Calls as Statements (Post-MVP, confirmed 2026-07-17)

**Objective:** `print(...)` and `exit(...)` are today the *only* two
expressions `hir::validate` accepts in bare-statement position
(`Stmt::Expr`) -- every other call, including a call to a user-defined or
imported function whose `ret_ty` is `unit`, is rejected there with
"expression statement must be a call to `print` or `exit`". `Stmt::Let`
separately rejects binding a `unit`-typed value. Between the two, the HIR
schema happily lets a module declare a function or `imports` entry with
`ret_ty: unit` (nothing stops it), but there is no way to actually *call*
it -- not as a statement, not via `let`. `lower::lower_expr`'s general
`Expr::Call` arm confirms this isn't just a validation gap: it already has
an explicit `LowerError::Unsupported("calling `{callee}`, which returns
unit, as a sub-expression is not yet supported")` branch, so even if HIR
validation let it through, lowering has no path for it either. This is a
real, unconditional dead end in the language today (confirmed by code
inspection, not a hypothetical edge case) -- a void-returning helper
(logging, a side-effecting setup routine) is exactly the kind of function
plain-English input naturally describes, and today it can be declared but
never invoked.

- **Generalize the `Stmt::Expr` rule** from "callee is literally `print`
  or `exit`" to "the call's declared `ty` is `unit`". `print`/`exit` both
  already type as `unit` (validated by their existing arity/type checks),
  so this change *subsumes* the two special cases rather than adding a
  third one alongside them -- the `callee == PRINT_INTRINSIC ||
  callee == EXIT_INTRINSIC` match in `hir::validate_function_body`'s
  `Stmt::Expr` arm becomes a single `Expr::Call { ty, .. } if *ty ==
  Ty::Unit` check. Any non-`Call` expression, or a `Call` whose `ty` is
  not `unit`, remains rejected in statement position exactly as today --
  this feature does not touch the (separate, more permissive) question of
  discarding a non-`unit` return value.
- **No restriction on which function may be called this way** -- local or
  imported, any name other than the `print`/`to_str`/`exit` intrinsics
  (already reserved identifiers). This already type-checks today for
  *declaring* a `unit`-returning function; only the *calling* side is
  gapped.
- **Lowering:** `lower_stmt_expr` (`src/lower.rs`) gains a third arm
  alongside its existing `print`/`exit` cases: for any other `Expr::Call`
  whose callee resolves to a `unit`-returning function, lower each
  argument the same way the general `Expr::Call` sub-expression path
  already does, then emit `call void @{callee}({args})` with no
  destination register (LLVM void calls produce no SSA value, so there is
  nothing to bind). No new libc declarations, no new traps, no change to
  `print`/`exit`'s own dedicated lowering.
- **A `unit`-typed call remains illegal everywhere else** -- `let`,
  `assign`, `return`, a function argument, or nested inside another
  expression -- exactly as it is today (`check_value_ty`'s existing `unit`
  ban, and `lower_expr`'s existing "not yet supported" error for a
  sub-expression call). This feature closes the "declared but uncallable"
  gap without opening up `unit` as a general first-class value.

**Acceptance criteria:**
- [x] A call to a local or imported `unit`-returning function is legal as
      a bare statement (`Stmt::Expr`); `print`/`exit` continue to work via
      the same generalized check, not a parallel special case
- [x] A non-`Call` expression statement (e.g. a bare `Binary`/`Unary`
      expression with no call) is still a semantic error, same message
      shape as today
- [x] A `Call` statement whose `ty` is not `unit` (calling an `i64`-
      returning function and discarding the result) is still a semantic
      error -- this feature does not relax that
- [x] A `unit`-typed call used in `let`, as a function argument, or nested
      inside another expression is still a semantic error (`let`'s
      existing `unit`-ban test continues to pass unchanged)
- [x] Lowering emits `call void @{callee}({args})` for a non-intrinsic
      `unit`-returning call in statement position, with at least one
      lowering unit test
- [x] A two-module e2e fixture (an imported `unit`-returning helper,
      called as a bare statement from `main`) compiles, links, and runs
      correctly
- [x] `SYSTEM_PROMPT` updated to state the generalized rule (any
      `unit`-typed call, not just `print`/`exit`, may appear as a bare
      statement); prompt/schema sync tests unaffected (no new `Expr`/`Ty`
      variant, just a widened validation rule)
- [x] `cargo test` offline-green; clippy clean

**Boundaries specific to this feature:**
- **Always:** keep the generalized `Stmt::Expr` check exact -- `ty ==
  Ty::Unit`, not "callee is not `print`/`exit`" or any other proxy that
  could accidentally admit a non-`unit` call.
- **Ask first:** allowing a *non*-`unit`-returning call to appear as a
  bare statement (discarding its result) -- that's a materially different,
  broader relaxation (silently dropping a computed value is exactly the
  kind of thing worth a deliberate decision, not a side effect of this
  bug-fix-shaped feature) and is explicitly out of scope here.
- **Never:** introduce a placeholder/sentinel "unit value" or any other
  mechanism to make `unit` usable as an ordinary first-class sub-
  expression -- there is no allocation-free way to give `unit` a
  meaningful runtime representation, and doing so isn't needed to close
  this gap; the fix is entirely about where a `unit`-typed call is
  syntactically legal, not about giving `unit` a value.

**Dependencies:** none. **Files likely touched:** `src/hir.rs`
(`Stmt::Expr` validation in `validate_function_body`), `src/lower.rs`
(`lower_stmt_expr`'s new arm), `src/frontend/prompt.rs` (generalized-rule
wording), `tests/fixtures/*` (new fixture with an imported `unit`-returning
helper), `tests/hir_validate.rs`, `tests/e2e_backend.rs`.

## Memory Control: explicit `free`, ownership tracking, and RAII-style cleanup via `defer` (Post-MVP, confirmed 2026-07-17)

**Objective:** `Ty::Box`/`Expr::Box`/`Expr::Unbox` exist today solely to let
an ADT variant reference its own type (recursive data structures); heap
allocations are `malloc`-backed and **never freed** -- SPEC.md's Open
Question 6 explicitly deferred choosing a reclamation strategy. That gap is
also what's blocking every higher-level feature this project doesn't yet
support (closures, growable collections, general references) -- all of
them need a real memory model to build on, and none of them are in scope
here (though, notably, they don't strictly need a *new* feature either --
see the growable-vector acceptance criterion below: local mutable
variables plus `Box`/`free`/`assign` can already express a growing buffer
once this feature ships, without a dedicated `Vec` type). This feature
resolves Open Question 6 and gives the language its memory model, covering
both **allocation control** (this section's original scope: explicit
`free`, an opt-in ownership/move check) and **automatic cleanup**
(`defer`, added in this revision) -- both stack- and heap-relevant, since
`defer` is not limited to freeing heap values.

The whole feature follows this project's own established risk posture: the
documented top risk is LLM front-end reliability, not compiler mechanics,
so the model is **Zig-flavored by default** (explicit, manually-triggered
allocation/deallocation and `defer`-scheduled cleanup; safety enforced by
runtime checks, not a static proof system) with an **opt-in, deliberately
small** Rust-flavored addition (one extra compile-time check: using a
moved-from value is an error) -- not a full borrow checker, no borrows
(`&`/`&mut`), no lifetime parameters, no aliasing analysis, no
user-defined destructors/`Drop` trait. Ownership is not the default; raw,
manually-managed pointers are. The compiler stays small: every mechanism
below is either a runtime check (a header word, a hidden flag) or a single
flat validation pass -- nothing here requires control-flow-graph
reachability, dominance, or liveness analysis, which this project has
twice already declined to build (see the existing "no dominance analysis"
boundaries on variable scoping and on this section's own move-check).

- **New built-in intrinsic `free`** (`FREE_INTRINSIC` alongside
  `PRINT_INTRINSIC`/`TO_STR_INTRINSIC`/`EXIT_INTRINSIC` in `src/hir.rs`,
  and added to `check_identifier`'s reserved-name list and `lower.rs`'s
  libc `declare` set, same as every other intrinsic). No `imports` entry
  needed. Takes exactly one argument whose type is `Ty::Box(_)` or
  `Ty::Owned(_)`; its call expression has `ty: "unit"`. Because Task 41/42
  already generalized bare-statement legality to "any call whose `ty` is
  `unit`," `free(x)` is legal as a statement with **zero new validation
  code** for that part -- it falls straight out of the existing rule.
  Freeing anything other than a `Box`/`Owned`-typed value is a semantic
  error at validation (same "reject at validate, never let it reach
  lowering" posture as every other intrinsic).
- **New `Ty::Owned(Box<Ty>)`**, serializing as `{ "owned": Ty }` (same
  shape convention as `{ "box": Ty }`) -- an opt-in variant of a heap
  pointer, identical to `Ty::Box` in every way (representation, allocation,
  `free`-ability, and the existing self-reference-through-a-pointer-closes-
  the-cycle rule in ADT validation, which now also stops recursing at
  `Ty::Owned`, not just `Ty::Box`) **except** it gets one additional
  compile-time check (below). `Expr::Box { value, ty }`'s existing
  "`ty` must equal the appropriate pointer-of-`value`'s-type" check widens
  to accept either `Ty::Box(value.ty())` or `Ty::Owned(value.ty())` -- the
  caller picks which by what `ty` it declares, not a new `Expr` variant.
  Same widening for `Expr::Unbox`: `value.ty()` may be `Ty::Box(inner)` or
  `Ty::Owned(inner)`, `ty` must equal `inner` either way.
- **Move-check (opt-in, only applies to `Ty::Owned`):** reading a
  `Ty::Owned`-typed `Var` anywhere **except** as the direct `value` of an
  `Expr::Unbox` node consumes it -- using that same variable again
  afterward (in program order) is a semantic error naming the variable and
  the fact that it was already moved. This is a single rule covering every
  read position uniformly (`let`, `assign`, a call argument -- including
  `free`'s own argument, which is exactly what makes "free it, then use it
  again" a compile-time error for `Owned` values instead of only a runtime
  one -- `return`, an `AdtLit` field, an `ArrayLit` element): no special-
  casing per statement/expression kind. Dereferencing via `Unbox` is
  deliberately exempt -- reading through a pointer multiple times (e.g.
  repeatedly inspecting a linked-list node while walking it) is normal and
  must stay legal. This check does **not** attempt to prove a `Ty::Owned`
  value is ever freed on every path -- same "documented gap, not silently
  solved" honesty the project already applies to variable scoping (no
  dominance/liveness analysis there either); it is a bounded, single flat
  pass, the same complexity class as the existing scoping check, not a
  Rust-style must-consume-on-every-path proof. Whether it was ever freed at
  all is entirely on the programmer (or the LLM), exactly as for raw `Box`.
- **Runtime safety net (always-on, applies to *both* `Ty::Box` and
  `Ty::Owned` allocations uniformly)** -- no debug/release axis exists
  anywhere else in this compiler (`-O` only affects codegen), so none is
  introduced here either, matching the existing precedent that array
  bounds checks and ADT-tag mismatches already trap unconditionally.
  `Expr::Box`'s lowering allocates a small header immediately before the
  payload (a single `i64` "live" sentinel word) in addition to the
  payload's own bytes, and returns a pointer offset past the header (the
  same pointer representation, `ptr`, flows through everything else
  unchanged -- ADT fields, function params, arrays of boxes all keep
  treating it as an opaque pointer, exactly as `Ty::Str` already is).
  `Unbox` and `free` both load the header word first: a value other than
  the "live" sentinel means this pointer was already freed (or never a
  valid allocation), and that traps via `abort()` -- the same "runtime
  trap, not undefined behavior" posture as array out-of-bounds indexing and
  ADT-field variant mismatches. `free` additionally overwrites the header
  with a "freed" sentinel before calling the real libc `free` on the
  block's true base address, so a second `free` or a subsequent `Unbox` on
  the same pointer is caught, not silently corrupting memory. The precise
  sentinel values and byte layout are an implementation detail for Task
  time (same stance the ADT byte-buffer scheme and array bounds-check
  codegen already took) -- this spec fixes the observable behavior
  (double-free traps, use-after-free traps, a live allocation frees and
  unboxes cleanly), not the exact `.ll` shape.
- **New `Stmt::Defer { expr: Expr }`** -- Zig-style RAII, adapted to this
  language's flat, block-less control flow (`label`/`jump`/`cond_jump`,
  no nested scopes for a block-scoped `defer` to attach to the way Zig's
  does). `expr` must be a call whose `ty` is `unit` -- the exact same rule
  Task 41/42 already established for bare-statement calls, reused
  verbatim, not reimplemented. `defer` is deliberately **general**, not
  `free`-specific: any unit-returning call (local, imported, or an
  intrinsic like `free`) may be deferred, matching Zig's actual semantics
  and leaving room for non-memory cleanup later without a schema change.
  **Scope is function-level, not block-level** -- there is no block to be
  narrower than. A `defer` statement registers a cleanup that runs exactly
  once, automatically, immediately before *every* `Stmt::Return` in the
  same function (multiple defers run in LIFO order -- reverse of their
  textual registration order, matching both Zig's and Rust's `Drop`
  order). It does **not** run when the function is exited via `exit()`
  (matches real process semantics -- `exit()` terminates the process
  immediately, it does not unwind, so nothing registered to run "on
  return" fires, the same way libc's `atexit` handlers don't run through a
  hard `_exit`).
- **Lowering avoids any reachability/dominance analysis** by pushing
  correctness to a small piece of runtime state instead of a static proof
  -- the same trade this feature already makes for the safety net above.
  Each `Stmt::Defer` lowers to a hidden `i1` flag, `alloca`'d and
  initialized `false` at function entry, set to `true` at the point the
  `defer` statement itself executes. Every `Stmt::Return` in the function
  emits, for each `defer` in the function, including ones written after it
  (a jump can reach a `return` textually above a `defer` that already ran),
  in reverse order, a conditional check-and-call: branch on the flag, call the
  deferred expression only if it's `true`. This is correct regardless of
  how convoluted the jump graph is, because "was this defer actually
  reached" is answered by an actual runtime write, not a static
  approximation -- there is no scenario where a `defer` on an untaken
  branch spuriously fires, and no case this can miss.
- **Interaction with the move-check:** `defer free(x);` reads `x` at the
  point the `defer` statement is written, exactly like any other call
  argument -- so for a `Ty::Owned` value, the existing move-check already
  treats it as consumed there. A subsequent explicit `free(x)` (or another
  `defer free(x);`) after that point is *already* a compile-time
  use-after-move error, with **no new validation logic** -- this falls out
  of the existing rule for free, the same way `free`'s bare-statement
  legality fell out of Task 41/42's rule. For raw `Ty::Box`, there is no
  such static check (as with everything else about raw `Box`), so the
  same mistake is only caught by the runtime double-free trap -- entirely
  consistent with `Owned` vs `Box`'s existing division of guarantees.

**Acceptance criteria:**
- [x] `free` is recognized as a built-in intrinsic identical in shape to
      `print`/`exit`/`to_str`'s existing recognition; needs no `imports`
      entry; is legal as a bare statement via the existing generalized
      `Stmt::Expr` rule with no new statement-legality code
- [x] Freeing a non-`Box`/non-`Owned` argument, or calling `free` with the
      wrong arity, is a semantic error at validation
- [x] `Ty::Owned(Box<Ty>)` parses/round-trips (`{ "owned": Ty }`);
      `Expr::Box`/`Expr::Unbox` accept it everywhere `Ty::Box` is accepted
      today, with the same type-matching rules
- [x] The ADT self-reference check stops recursing at a `Ty::Owned` field,
      not just a `Ty::Box` field (a `Box<List>`-shaped recursive variant
      using `owned` instead of `box` is equally legal)
- [x] Reading an already-moved `Ty::Owned` variable is a semantic error
      naming the variable, for each of: a second `let`/`assign` read, a
      second call-argument read (including a second `free(x)`), a second
      `return`, a second use inside an `ArrayLit`
- [x] Unboxing the same `Ty::Owned` variable more than once (without an
      intervening move) is legal -- `Unbox` does not consume
- [x] A `Ty::Box` (raw, non-`Owned`) value has **no** compile-time move
      restriction -- the exact same variable may be freed, unboxed, or
      passed multiple times; only `Ty::Owned` gets the static check
- [x] Freeing a live allocation, then unboxing it, traps via `abort()`
      (use-after-free), for both `Ty::Box` and `Ty::Owned`
- [x] Freeing the same pointer twice traps via `abort()` (double-free),
      for both `Ty::Box` and `Ty::Owned`
- [x] A fixture allocating, using, and correctly freeing a `Ty::Owned`
      recursive ADT (a linked list, freed node-by-node while walking it)
      compiles, links, and runs correctly with no trap (offline e2e)
- [x] A malformed fixture demonstrating each new semantic error (free of a
      non-pointer type, use-after-move) has its own distinct error-message
      test
- [x] `Stmt::Defer` parses; its `expr` must be a `unit`-typed call, same
      rule and same error message as an ordinary `Stmt::Expr` -- reusing
      the check, not duplicating it (plus a dedicated rejection for
      `defer exit(...)`, a real correctness issue found during
      implementation -- `exit`'s lowering ends in `unreachable`, which
      can't be followed by more instructions in the same block)
- [x] A function with one `defer` runs the deferred call before its
      `return`, proven via an observable side effect in an offline e2e
      fixture
- [x] A function with multiple `return` statements (via `cond_jump`
      branches) runs the deferred call before *each* reachable `return`,
      not just the last one
- [x] Multiple `defer`s in one function run in LIFO order, proven by an
      e2e fixture asserting the observable order of their side effects
- [x] A `defer` registered on a branch that is *not* taken at runtime does
      **not** run -- proven by an e2e fixture with a `cond_jump` where one
      branch's `defer` must not fire
- [x] `exit()` does not run any pending `defer` -- an e2e fixture calling
      `exit(code)` after registering a `defer` asserts the deferred call's
      side effect never happens
- [x] `defer free(x);` followed by a manual `free(x)` on the same
      `Ty::Owned` variable is a compile-time use-after-move error,
      identical in shape to any other double-free-via-move-check case
      above -- no new error message needed, same one
- [x] A fixture demonstrates a plain-English "build a list that grows as
      you add to it" input compiling into a local mutable buffer
      (`Owned`-allocated array, manual free-and-reallocate-bigger on
      growth) that correctly grows past its initial capacity and prints
      the right elements -- concrete proof that growable-collection-shaped
      behavior is already expressible in IR/HIR terms once this feature
      ships, without a dedicated `Vec` type or stdlib entry (uses a fresh
      `let` per buffer generation rather than `assign`, since a fixed
      array's length is part of its type -- see Task 46's implementation
      note in `tasks/plan.md`)
- [x] `SYSTEM_PROMPT` documents `free`, `Ty::Owned`, the move-check rule,
      and `defer` (including its function-scoped-not-block-scoped
      semantics and that it doesn't run on `exit()`), with few-shot
      examples for both `free` and `defer`; prompt/schema sync tests
      updated for the new `Ty`/intrinsic/`Stmt` kind (no-wildcard matches
      force this)
- [x] `cargo test` offline-green (177 lib + 2 + 7 + 41 + 77); `cargo
      clippy -- -D warnings` clean

**Boundaries specific to this feature:**
- **Always:** apply the runtime live/freed check to *every* `Unbox`/`free`
  regardless of `Box` vs `Owned` -- the safety net is not something
  `Owned` opts into, it's the language's baseline. Keep the move-check as
  a single uniform rule (every read except `Unbox`'s direct operand
  consumes) rather than special-casing it per statement/expression kind.
- **Ask first:** any move toward proving a `Ty::Owned` value is freed on
  every code path (real liveness/dominance analysis) -- explicitly out of
  scope, same "documented gap" stance the project already takes on
  variable scoping; borrows (`&`/`&mut`), lifetime parameters, or any
  aliasing analysis -- explicitly not this feature, and likely never,
  given the project's LLM-reliability risk posture; a garbage collector or
  arena-based alternative reclamation strategy -- this feature's answer to
  Open Question 6 is the manual-`free`-intrinsic option specifically, not
  a revisit of the other candidates; block-scoped `defer` (would need real
  scope/block structure this language deliberately doesn't have) or
  `errdefer`-style error-path-only cleanup (there is no `Result`/error-
  signaling type system yet for "on error" to mean anything distinct from
  "on any return") -- both are natural Zig features this pass deliberately
  doesn't attempt; user-defined destructors/a `Drop` trait -- explicitly
  never planned, `defer` is the entire cleanup story, on purpose, to avoid
  the vtable/trait-object machinery a real `Drop` mechanism would need.
- **Never:** let a `Box`/`Owned` type mismatch, a non-pointer `free`
  argument, a use-after-move, or a non-`unit`-typed `defer` expression
  reach lowering instead of being caught at validation; silently allow a
  double-free or use-after-free to corrupt memory instead of trapping --
  the runtime check is not optional; run a `defer` whose statement was
  never actually reached at runtime, or skip one that was -- the flag-
  based mechanism exists specifically to make this impossible without
  needing static reachability analysis.

**Dependencies:** builds on the existing `Ty::Box`/`Expr::Box`/`Expr::Unbox`
mechanism from "Turing-Complete Core" §2, resolves Open Question 6 above,
and reuses Task 41/42's generalized unit-typed-call-statement rule for both
`free`'s and `defer`'s legality checks. **Files likely touched:**
`src/hir.rs` (`FREE_INTRINSIC`, `Ty::Owned`, `Expr::Box`/`Expr::Unbox`
widening, the move-check pass, `Stmt::Defer`, reserved-identifier list),
`src/lower.rs` (header-word allocation/check codegen, `free`'s lowering,
`declare void @free(ptr)`, the per-`defer` flag + per-`return`
conditional-call codegen), `src/frontend/prompt.rs` (new intrinsic + `Ty`
variant + `Stmt` kind + few-shot examples), `tests/fixtures/*`,
`tests/hir_validate.rs`, `tests/e2e_backend.rs`.

## Agentic Frontend: skeleton-then-body two-stage generation (Post-MVP, confirmed 2026-07-18)

**Objective:** every frontend call today is one shot -- the full
`SYSTEM_PROMPT` plus the input source goes in, a complete `Module` (every
function's full body, every ADT) comes back in a single response. For a
module with several functions and cross-references, this asks the model
to hold the whole structure in its head at once and get every signature
mutually consistent on the first try, the same "assembly-level IR, high
burden per call" risk already identified as this project's biggest
open-ended concern. It also means multi-module compiles resolve
`imports`/`exports` blind: each file's frontend call guesses at what
other files export, and `hir::validate_linkage` only catches a mismatch
*after* every module has already been fully generated (Task 10 hit
exactly this class of bug -- a pure-helper file got a spurious `main`
synthesized because its own generation had no visibility into what the
rest of the compile actually needed from it).

This feature splits generation into two LLM calls per module instead of
one, run as two full passes across every input file, so a later module's
generation can see an earlier module's *confirmed* signatures instead of
guessing:

- **Pass 1 (skeleton):** every input file's `compile_to_skeleton` runs
  (each with its own independent retry budget, same shape as today's
  retry loop), collecting a `ModuleSkeleton` per file -- name, `exports`,
  `imports`, `adts` (unchanged from today, since ADTs have no bodies to
  omit), and every function's *signature* only (`name`, `params`,
  `ret_ty`) -- **no `body` field exists on this type at all.** This is not
  a `Module` with an empty body list; a skeleton is never a partially-
  valid `Module` and is never passed to `hir::validate`, which assumes
  every function has a real, terminator-ending body.
- **Skeleton-level linkage check, before any body is generated:** a new
  `hir::validate_skeleton_linkage(&[ModuleSkeleton])`, structurally
  mirroring `validate_linkage`'s existing exports/imports matching logic
  (same duplicate-export and signature-mismatch checks) but operating on
  signatures alone. A mismatch here fails the compile immediately,
  *before* Pass 2 spends any tokens generating bodies that would need to
  be thrown away anyway.
- **Pass 2 (body):** every input file's `compile_to_hir` runs again (own
  independent retry budget), now taking every *other* file's confirmed
  `ModuleSkeleton` as additional context alongside the original source --
  "these are the exact signatures the rest of this compile already
  committed to; generate a full module consistent with them." Produces
  the same `FrontendOutput`/`Module` shape as today; from here on
  (`hir::validate`, `validate_linkage`, lowering, linking) nothing
  downstream changes.
- **Always two calls, no complexity heuristic.** Every compile pays Pass
  1 + Pass 2 for every module, including trivial ones -- a fixed,
  predictable cost instead of a heuristic ("is this input complex enough
  to warrant it?") that would itself be a new source of unreliability to
  tune.
- **Revision proposed 2026-12-30 (needs the owner's approval, see "Ask
  first" below):** Pass 1 is skipped when only one input needs the model,
  because Pass 2 never receives that file's own skeleton, so the call feeds
  nothing. Pass 2 calls for different files also run concurrently; Pass 1
  stays sequential.
- **`Frontend` trait gains `compile_to_skeleton`, and `compile_to_hir`
  gains a context parameter:**
  `fn compile_to_hir(&self, source: &str, file: &str, other_skeletons: &[ModuleSkeleton]) -> Result<FrontendOutput, FrontendError>`.
  Breaking signature change, implemented identically across all four
  `Frontend` impls (`ClaudeFrontend`/`GenericFrontend`-backed OpenAI and
  Claude/`GeminiFrontend`, plus `MockFrontend`, which gains a
  configurable skeleton response the same way it already configures HIR
  responses).
- **`SYSTEM_PROMPT` effectively doubles**, not literally duplicates: a
  skeleton-only instruction section (what a `ModuleSkeleton` is, that no
  body content belongs in this response) and the existing body-generation
  section, now with an added instruction for how to read/trust the
  `other_skeletons` context when it's non-empty. Two response shapes to
  keep in sync instead of one -- the existing no-wildcard prompt/schema
  sync-test pattern extends to cover `ModuleSkeleton`'s fields the same
  way it already covers `Module`'s.
- **Caching gets a second key dimension.** `CachingFrontend` caches Pass 1
  by `hash(source)` alone (a file's own skeleton doesn't depend on
  anything else in the compile). Pass 2 is cached by
  `hash(source, other_skeletons)` -- the same file's body generation
  legitimately depends on what else is in the compile, so a cache hit
  must additionally require the *other* files' skeletons to be
  byte-identical to a previous run, not just this file's own source. This
  is a **non-backward-compatible cache-key change**: existing on-disk
  cache entries (keyed the old, one-dimensional way) become permanently
  unreadable under the new scheme, not just stale -- `CACHE_FORMAT_VERSION`
  bumps, same mechanism already used to invalidate cache entries across
  incompatible schema changes.
- **Real, unavoidable cost:** every compile now makes at least 2 live LLM
  calls per module (worst case, with retries, up to `2 * (MAX_FRONTEND_
  RETRIES + 1)`) instead of 1. This is the deliberate trade for the
  reliability gain, not an oversight -- stated plainly, not hidden.

**Acceptance criteria:**
- [x] `ModuleSkeleton` (new type, `src/hir.rs`) parses/serializes; has no
      `body` field on its function entries; is never accepted by
      `hir::validate` (a compile-time type distinction, not a runtime
      check, since it is not a `Module`)
- [x] `hir::validate_skeleton_linkage` catches a duplicate export and a
      mismatched import signature at the skeleton stage, with the same
      distinct error shapes `validate_linkage` already produces for the
      equivalent full-`Module` cases
- [x] `Frontend::compile_to_skeleton` and the widened `compile_to_hir`
      exist identically across `ClaudeFrontend`, the `GenericFrontend`-
      backed OpenAI path, `GeminiFrontend`, and `MockFrontend`
- [x] `pipeline::compile_modules_to_hir` runs Pass 1 (every file's
      skeleton, own retry budget) fully before Pass 2 (every file's body,
      own retry budget, given every *other* file's confirmed skeleton)
- [x] A skeleton-linkage mismatch fails the compile after Pass 1, before
      any Pass 2 call is made (proven by a `MockFrontend`-based pipeline
      test asserting Pass 2 was never invoked)
- [x] A multi-module fixture where module B's body-generation input
      includes module A's confirmed skeleton (`MockFrontend` asserts on
      what context it actually received) proves the cross-module
      visibility this feature exists to add
- [x] `CachingFrontend` caches Pass 1 by source alone and Pass 2 by
      `(source, other_skeletons)`; changing *another* file's content
      invalidates only Pass 2's cache entries for files that depend on
      it, not Pass 1's; `CACHE_FORMAT_VERSION` bumped
- [x] `SYSTEM_PROMPT` documents both response shapes; prompt/schema sync
      tests extended to cover `ModuleSkeleton`
- [x] `cargo test` offline-green; `cargo clippy -- -D warnings` clean

**Boundaries specific to this feature:**
- **Always:** run Pass 1 to completion for every file before starting
  Pass 2 for any file -- Pass 2's whole value is seeing *confirmed*
  skeletons, not partial/in-flight ones; keep `ModuleSkeleton` a distinct
  type from `Module`, never a `Module` with a fabricated empty body.
- **Ask first:** any move toward a complexity heuristic that skips Pass 1
  for "simple" inputs -- explicitly rejected in favor of the fixed, always-
  two-calls cost; extending this same two-stage pattern to sub-function
  granularity (e.g. per-function calls) -- out of scope, this pass is
  module-granularity only.
- **Never:** let a skeleton be passed to `hir::validate` or anywhere else
  that assumes a real function body exists; let a Pass 2 cache entry be
  served without its recorded `other_skeletons` matching the current
  compile's actual other skeletons byte-for-byte.

**Dependencies:** builds on the existing `Frontend`/`CachingFrontend`/
`pipeline::compile_modules_to_hir` machinery; the cache-key change is
non-backward-compatible (see above), consistent with the project's
existing "ask first" stance on cache-schema changes -- flagged here, not
silently decided. **Files likely touched:** `src/hir.rs` (new
`ModuleSkeleton`, `validate_skeleton_linkage`), `src/frontend/mod.rs`
(`Frontend` trait signature), `src/frontend/generic.rs`/`claude.rs`/
`gemini.rs` (new skeleton request/response handling per provider),
`src/frontend/cache.rs` (second cache-key dimension,
`CACHE_FORMAT_VERSION` bump), `src/frontend/prompt.rs` (skeleton
instructions + sync tests), `src/pipeline.rs` (two-pass restructuring),
`tests/*`.

## Native Primitives, Part 1: `extern` calls + library delivery (Post-MVP, confirmed 2026-07-18)

**Objective:** naturalc has no way to express anything beyond `+ - * /`
today -- no square root, no absolute value, no rounding, nothing from
libm or libc beyond the handful of symbols the compiler already
hardcodes (`printf`, `malloc`, `strcmp`, etc. inside `print`/`to_str`/
`free`'s own lowering). This is the first of several planned phases
toward closing the "stdlib beyond libc" gap named in "Out of Scope
(MVP)" -- and a deliberate architectural pivot away from an earlier draft
of this spec, which proposed seven hardcoded intrinsics
(`sqrt`/`abs`/`pow`/`min`/`max`/`floor`/`ceil`), one Rust match-arm each.
That approach doesn't scale: every future native function would need its
own compiler change. This phase instead adds *one* generic, low-level
primitive the compiler needs to understand exactly once, and treats
everything built from it -- including math -- as a **library**, not a
compiler feature.

**Naming direction (applies to this phase and the ones after it):** move
away from Rust-flavored vocabulary (`Owned`, `Box`, "move-check") toward
plain, semantically obvious names an LLM can reliably map free-form
English onto. `extern` fits this already -- it's the ordinary systems
term, not a naturalc invention.

- **New `Expr::Extern { symbol: String, args: Vec<Expr>, param_tys:
  Vec<Ty>, ty: Ty }`** -- calls a named native (C ABI) function with a
  declared signature. `lower.rs` handles it with exactly one generic code
  path: declare `symbol` on first use (same on-demand `declare` pattern
  already used for `printf`/`malloc`/`strcmp`), then emit a `call`. No
  per-function Rust code is ever needed again for a new native function --
  this is what makes it "dynamic" rather than needing the compiler to
  understand what any given symbol *means*.
- **Restricted to types with an unambiguous C ABI mapping:** `param_tys`
  and `ty` may only be `I64`, `F64`, `Bool`, `Str`, or `Unit` (return
  only). `Array`/`Adt`/`Owned`/`Box` are rejected with a semantic error --
  those have naturalc-specific layout (fixed-size stack arrays, tagged-
  union heap ADTs, the ownership header word) that a foreign function
  can't be assumed to understand. Passing structured/owned data through
  the extern boundary is explicitly out of scope for this phase.
- **A library is just a `Module`.** No new file format, no new schema:
  the exact same `deny_unknown_fields` HIR JSON shape every user file
  already produces. A library can be hand-authored directly as JSON
  (never touches an LLM at all), or written in natural language and
  compiled once through the existing `Frontend` machinery, then frozen
  to JSON and shipped as a file -- indistinguishable to the pipeline
  either way once it's on disk.
- **`main.rs` gains per-file frontend dispatch.** Today's check
  (`args.inputs.iter().all(is_hir_json)`, `src/main.rs:30`) picks one
  frontend for the *entire* compile -- either every input is JSON or none
  are. This phase replaces it with a dispatcher that decides per file:
  `.json` -> parse directly (`HirJsonFrontend`'s existing logic, just
  scoped to one file instead of gating the whole run); anything else ->
  the real `Frontend`. This is what makes `naturalc lib/std/math.json
  main.md -o out` -- a hand-authored library alongside an LLM-compiled
  user file -- actually compile.
- **Resolution stays explicit.** A library is a file named on the
  command line, reusing the exact multi-module machinery Agentic
  Frontend already built (skeleton linkage, cross-module imports/
  exports all already work regardless of how a given file's HIR was
  produced). No implicit `use math`/auto-discovery/bundling yet -- a
  natural follow-up, not required to prove the mechanism works.
- **First library: `lib/std/math.json`.** Hand-authored, exports
  `sqrt`/`abs`/`pow`/`fmin`/`fmax`/`floor`/`ceil` as thin `Expr::Extern`
  wrappers around libm (all seven exist as real C functions with simple
  `double`-in-`double`-out signatures, except `abs`/`fmin`/`fmax` also
  need an integer path -- `labs`/manual `select`-based min/max for
  `i64`, since libm's `fmin`/`fmax` are float-only). Proves the mechanism
  end to end; not itself a new compiler feature.

**Acceptance criteria:**
- [x] `Expr::Extern` parses; `hir::validate` enforces the type
      restriction above (rejecting `Array`/`Adt`/`Owned`/`Box` in
      `param_tys` or `ty` with a semantic error naming the offending
      type) and checks argument count/types against `param_tys` the same
      way every other `Expr::Call`-shaped node already does
- [x] `lower.rs` declares each distinct `symbol` exactly once per module
      (no duplicate `declare`s for repeated calls to the same extern
      function) and emits a correct `call` for every representable
      `(param_tys, ty)` combination; at least one lowering test per
      representable type
- [x] `main.rs`'s frontend selection is per-file, not per-run; a fixture
      test proves a `.json` input and a `MockFrontend`-routed non-JSON
      input compile together in one run
- [x] `lib/std/math.json` exists, validates, and an e2e fixture using at
      least `sqrt`, `abs`, and one of `fmin`/`fmax` from it (alongside a
      separate user module that imports them) compiles, links, and runs,
      printing the correct numeric result
- [x] `SYSTEM_PROMPT` updated with `Expr::Extern`'s shape, the type
      restriction, and a few-shot example; prompt/schema sync tests
      extended (no-wildcard-match pattern, same as every prior node kind)
- [x] `cargo test` offline-green; clippy clean

**Boundaries specific to this feature:**
- **Always:** validate `Expr::Extern`'s argument types/arity and the
  `param_tys`/`ty` representability restriction before lowering -- never
  let an unrepresentable type or arity mismatch reach LLVM IR generation.
- **Ask first:** widening the representable-type restriction (letting
  `Array`/`Adt`/`Owned` cross the extern boundary), and every later phase
  named below -- each is its own spec/checkpoint, not silently bundled
  into this one.
- **Never:** silently treat `Expr::Extern` as validated against the
  *real* signature of whatever `symbol` happens to name at link time --
  naturalc has no way to check that a hand-authored library's declared
  `param_tys`/`ty` actually match the native function's real signature;
  a mismatch is a `clang`/runtime failure, not a naturalc compile error.
  This is the accepted trust boundary for this mechanism (whoever
  authors a library is trusted to get the signature right), not a
  silently swept-under-the-rug gap -- documented here so it stays
  visible.

**Library-to-libc linkage (the standing contract, not itself a phase):**
`Expr::Extern` names a symbol and declares its signature; `link.rs`'s
`clang` invocation resolves it via whatever libc/libm clang links by
default on the host platform. naturalc performs no symbol-signature
verification -- see the trust boundary immediately above, which this
generalizes to every library, not just `math.json`. There is no "declare
a native library dependency" field: everything reachable today is
libc/libm, reached implicitly, matching the decision above not to add
resolution machinery ahead of need. This stopped being sufficient the
day a library needs to link a library clang doesn't pull in for free --
see "Native Primitives, Part 5" below, which resolves it via `-l`/`-L`.

## Native Primitives, Part 1b: `Ty::Ptr` extern-representability + variadic `extern` calls (Proposed 2026-07-20, unblocks Part 4b)

**Objective:** two small widenings to `Expr::Extern`, both surfaced
while designing Part 4b's `to_str` relocation (below) -- `float_to_str`
needs to call `snprintf`, which takes a raw buffer pointer and is a
genuinely variadic C function, and neither is possible with
`Expr::Extern` as Part 1 shipped it.

1. **`is_extern_representable` widens to include `Ty::Ptr`.** `Ty::Ptr`
   (Part 2) postdates `Expr::Extern` (Part 1) and was simply never
   added to the representable-type list -- it has exactly the same C
   ABI clarity as `Ty::Str` (both are LLVM `ptr`), so this is not a new
   design question, just closing a gap left by phase ordering.
2. **New field `variadic_args: Vec<Expr>` on `Expr::Extern`**,
   `#[serde(default)]` (empty by default -- every existing `extern` call
   site needs zero changes, byte-identical codegen). Calling a truly
   variadic C function (like `snprintf`) through `Expr::Extern`'s
   existing fixed-arity, non-variadic `declare`/`call` lowering is not
   merely unsupported -- it is **silently wrong**. Confirmed empirically
   with three hand-written `.ll` files calling `snprintf(buf, size, fmt,
   3.14159)`:
   - Non-variadic `declare i32 @snprintf(ptr, i64, ptr, double)` +
     matching `call`: **corrupts the float argument** -- printed
     `0.000000` instead of `3.14159`.
   - Fully-variadic `declare i32 @snprintf(...)` + `call i32 (...)
     @snprintf(...)` (zero fixed prototype params): **segfaults**.
   - Fixed-prototype-prefix + trailing `...`
     (`declare i32 @snprintf(ptr, i64, ptr, ...)` + `call i32 (ptr, i64,
     ptr, ...) @snprintf(...)`): **correct** -- printed `3.141590`.

   This matches the well-known x86-64/AArch64 C ABI rule that a
   variadic call site's calling convention (which registers floating
   args land in, how the callee knows how many) depends on the call
   being typed as variadic with the correct fixed-prototype prefix --
   there is no way to infer this from a flat argument list, the split
   must be explicit in the HIR.

   `declare_extern` (`src/lower.rs`) tracks a per-symbol "has a variadic
   tail" bool alongside today's `(param_tys, ty)`, enforced by the same
   "one declared signature per symbol, else a `LowerError`" consistency
   check it already does. Each `variadic_args` entry validates like any
   other expression and must satisfy `is_extern_representable` (so a
   `Ty::Ptr` variadic argument is legal too, per widening 1 above).
   Lowering emits `declare {ret} @symbol(fixed_types, ...)` /
   `call {ret} (fixed_types, ...) @symbol(fixed_args, variadic_args)`
   only when `variadic_args` is non-empty; empty `variadic_args`
   produces exactly today's plain `declare`/`call`.

**Acceptance criteria:**
- [ ] `Ty::Ptr` accepted as an `Expr::Extern` param/return type
- [ ] `variadic_args` defaults to empty; every pre-existing `extern`
      fixture/lib file lowers identically (no `.ll` diff)
- [ ] A non-empty `variadic_args` entry validates against
      `is_extern_representable`
- [ ] `lower.rs` emits the correct fixed-prefix + `...` `declare`/`call`
      shape for a variadic call -- a lowering test asserting the exact
      instruction text
- [ ] Calling the same symbol once with and once without
      `variadic_args` is a distinct `LowerError`
- [ ] An e2e fixture calls `snprintf` with a real `f64` variadic
      argument through naturalc's own pipeline and asserts correct
      (non-corrupted) output -- proves the empirical `.ll` finding above
      generalizes through real codegen, not just hand-written IR
- [ ] `cargo test` offline-green; clippy clean

**Boundaries:** does not add a general variadic-function-*definition*
capability to naturalc itself (a naturalc function still has a fixed
arity) -- only `Expr::Extern` (calling an *external*, C-ABI variadic
function) gains this. Does not widen the representable-type set beyond
adding `Ty::Ptr` -- `Array`/`Adt`/`Owned`/`Box` remain excluded, same
rationale as Part 1.

**Dependencies:** Part 1 (`Expr::Extern`), Part 2 (`Ty::Ptr`). Unblocks
Part 4b. **Files likely touched:** `src/hir.rs`
(`is_extern_representable`, `Expr::Extern`'s new field + validation),
`src/lower.rs` (`declare_extern`, call-site lowering), `src/frontend/
prompt.rs`, `tests/hir_validate.rs`, `tests/fixtures/*`,
`tests/e2e_backend.rs`.

**HIR file extension: `.nir`.** naturalc HIR files (hand-authored or
frozen-from-a-live-compile) use the `.nir` extension ("natural IR"),
not bare `.json` -- content format is unchanged (still JSON-serialized
`Module`/`ModuleSkeleton`, `deny_unknown_fields` and all), this only
changes what `main.rs`'s per-file dispatch recognizes, the same way
`.ll` already names LLVM IR text distinctly from an arbitrary text file.
`lib/std/math.json` becomes `lib/std/math.nir`; `--emit=hir` emits
`.nir`. Whether a future skeleton-only artifact (see Part 5) gets its
own distinct extension is open, not decided here.

**Dependencies:** none (builds on existing intrinsic-call and multi-
module machinery). **Files likely touched:** `src/hir.rs` (`Expr::Extern`
+ validation), `src/lower.rs` (generic extern-call lowering + on-demand
declare-tracking), `src/main.rs` (per-file frontend dispatch),
`src/frontend/prompt.rs` (new node shape + few-shot example), `lib/std/
math.json` (new), `tests/fixtures/*`, `tests/hir_validate.rs`,
`tests/e2e_backend.rs`.

**Roadmap (not part of this phase's acceptance criteria -- each gets its
own future spec once this phase lands):**
- **Part 2:** decompose today's `Expr::Box`/`Unbox` (heap allocate-and-
  store) into smaller, plainly-named primitives -- raw `alloc(size) ->
  ptr` / raw load/store -- so allocation stops being one Rust-hardcoded
  operation and becomes something built from the same kind of primitive
  `extern`/memory ops a library could also use. **Memory management stays
  a compiler intrinsic through this and every later part** -- `alloc`/
  `dealloc`/the ownership checks are core language semantics, never a
  library concern (see "`core` vs `std`" below). See "Native Primitives,
  Part 2" below.
- **Part 3:** two compiler-enforced, safety-checked reference kinds
  built on top of Part 2's raw primitives -- **unique** (renamed from
  today's `Ty::Owned`; same ownership-transfer-checked, single-owner
  semantics) and **shared** (new; refcounted -- reuses/extends the
  existing runtime header-word mechanism from the memory-safety net,
  incrementing/decrementing on copy, freed at zero). Refcounted was
  chosen over a compile-time-checked/zero-runtime-cost borrow scheme as
  the smaller engineering lift; revisit only if refcount overhead proves
  to matter in practice.
- **Part 4a/4b:** `print`/`exit`/`to_str` move to a real naturalc `std`
  library, `free` explicitly excluded -- see "Native Primitives, Part 4a"
  and "Part 4b" below (supersedes the earlier "Part 4 (maybe)" note).
- **Part 5:** `-l`/`-L`/`-I` and precompiled `.ll` inputs -- see "Native
  Primitives, Part 5" below.
- **Vocabulary rename** (spans Parts 2-3): `Ty::Owned` -> `Ty::Unique`,
  `Ty::Box(inner)` -> a plain "pointer" name (not decided --
  `Ty::Ptr(inner)` is the leading candidate), `Expr::Box` -> `Expr::Alloc`,
  "move-check" -> a name describing what it checks rather than Rust's
  internal name for the mechanism, and `FREE_INTRINSIC`/`free` ->
  `dealloc` (pairs with `alloc`; `free` stays exactly as compiler-owned
  as it is today, only the name changes). Exact names to be finalized
  when Part 2's spec is written, using the same "plain, LLM-mappable"
  test applied to `extern` in this phase.

## `core` vs `std` (naming/architecture principle, applies to Parts 2-5)

Rust-flavored split, with one hard boundary: **memory management is
language-intrinsic, full stop.** Allocation, deallocation (`dealloc`,
above), the unique/move-check, and Part 3's future shared/refcount-check
all stay compiler-owned (validated in `hir.rs`, lowered in `lower.rs`)
permanently -- this is core language semantics, the same tier as control
flow or typing, not a library feature, and does not migrate to a library
at any point on this roadmap.

- **`core`** -- the language itself: everything that exists today, plus
  Part 1's `extern`, Part 2's raw `alloc`/load/store, and Part 3's checked
  `unique`/`shared` reference kinds. All compiler intrinsics, always.
  Unlike Rust's `core` (which has no allocator), naturalc's `core` has
  one -- this project already chose runtime-checked manual memory
  management as a core language feature (see "Memory Control" above), not
  something to abstract away into a swappable library.
- **`std`** (`lib/std/*.nir`, naturalc source, not compiler code) -- built
  *on top of* `core`, free to **call** `core`'s intrinsics (`extern`,
  eventually `alloc`/`dealloc`) the same way any user file can, but never
  redefines them. Scope: I/O and string formatting/composition -- logic
  built from primitives, not memory-safety mechanisms. This is where
  `print`/`to_str`/`exit`'s replacements live (Parts 4a/4b below), as
  ordinary exported functions a user file `imports`, exactly like
  `lib/std/math.nir`'s wrappers today. `free`/`dealloc` has no `std`
  replacement -- it stays the built-in intrinsic it is today, permanently.

## Native Primitives, Part 2: raw `alloc`/`load`/`store` (confirmed 2026-07-19)

**Objective:** decompose today's `Expr::Box`/`Expr::Unbox` (a single
Rust-hardcoded "allocate space for a typed value, GEP-and-store it,
GEP-and-load it back" operation) into three smaller, plainly-named
primitives a *library* can also call directly: `alloc(size) -> ptr`, and
typed `load`/`store` through a raw pointer. This is the first half of
the roadmap Part 1 named ("decompose `Box`/`Unbox`... so allocation
stops being one Rust-hardcoded operation"); Part 3 then rebuilds
`unique`/`shared` reference kinds on top of these primitives instead of
their own hardcoded lowering. **Memory management stays a compiler
intrinsic through this phase and every later one** -- `alloc`/`dealloc`
are core language semantics, never a library concern (see "`core` vs
`std`" above); what moves to a plainly-callable primitive is the
*mechanism*, not the "this is compiler-owned" boundary.

**Scope note -- this phase does not unblock Part 4b.** Part 4b's
`to_str` needs byte-level (sub-`i64`) writes to build a decimal string
one ASCII digit at a time; naturalc has no byte-sized scalar type today
(smallest int is `I64`). This phase deliberately does **not** add one --
Part 4b stays blocked until a separate follow-up (a `Ty::Byte`/i8-access
extension, or equivalent) lands on top of this one. Not part of this
phase's acceptance criteria.

- **New `Ty::Ptr`** -- a raw, untyped heap address. Serializes as the
  bare string `"ptr"` (same convention as `"i64"`/`"bool"`/etc, not
  `{ "ptr": Ty }` -- unlike `Ty::Box`/`Ty::Owned`, a raw pointer carries
  no payload type at the HIR level; that's the whole point of it being
  "raw"). No header word, no live/freed sentinel, no move-check --
  `Ty::Ptr` gets none of `Ty::Box`/`Ty::Owned`'s safety net, and is
  exactly as unchecked as a C `void*`. `Ty::Box`/`Ty::Owned` are
  unaffected by this phase -- still their own types, still checked,
  still lowered exactly as today; Part 3 is where they get rebuilt in
  terms of these new primitives, not this one.
- **New `Expr::Alloc { size: Box<Expr> }`** (naming note: the obvious
  name collides with the Part 1 roadmap's still-open vocabulary rename,
  `Expr::Box` -> `Expr::Alloc` -- if that rename lands first, this raw
  primitive needs a different name, e.g. `Expr::RawAlloc`; exact naming
  resolved at Task time, same as Part 1 left its own rename unresolved).
  `size` must type-check as `I64` (bytes); result type is `Ty::Ptr`.
  Lowers to a single `call ptr @malloc(i64 %size)` -- no header word
  written (that's `Box`/`Owned`'s job, not raw `alloc`'s).
- **New `Expr::Load { ptr: Box<Expr>, offset: Box<Expr>, ty: Ty }`** --
  reads a `ty`-typed value from `ptr + offset` bytes. `ptr` must
  type-check as `Ty::Ptr`; `offset` must type-check as `I64`; the
  expression's own type is `ty`. `ty` may be anything **except `Unit`,
  `Ty::Box`, or `Ty::Owned`** (loading either of the latter two raw,
  bypassing their header-word check, would silently defeat the safety
  net those types exist to provide -- if you need a checked pointer, go
  through `Unbox`, not raw `Load`). `I64`/`F64`/`Bool`/`Str`/`Ptr`/
  `Array`/`Adt` are all representable -- unlike `Expr::Extern`'s
  narrower restriction, `Load`/`Store` never cross the C ABI boundary,
  so there's no reason to exclude structured types.
- **New `Stmt::Store { ptr: Expr, offset: Expr, value: Expr }`** --
  writes `value` to `ptr + offset` bytes. `ptr : Ty::Ptr`,
  `offset : I64`; `value`'s type determines the write width/shape (same
  restriction as `Load`'s `ty` -- no `Unit`/`Box`/`Owned`). A statement,
  not an expression -- nothing to bind, matches `Stmt::Assign`'s shape,
  not `Stmt::Expr`'s.
- **`dealloc` widens to accept `Ty::Ptr`.** Same intrinsic, same
  call-site dispatch (`hir::validate` already branches on the argument's
  static type) -- freeing a `Ty::Ptr` calls libc `free()` directly with
  **no header-word check** (there is no header to check; raw `alloc`
  never wrote one). Freeing an already-freed *raw* pointer is **not**
  caught by naturalc's existing double-free trap (that trap is
  specifically the `Box`/`Owned` header-sentinel mechanism) -- it is
  undefined behavior at the libc level, same as C's own free-twice. This
  is a real, documented reduction in safety relative to `Box`/`Owned`,
  not an oversight -- raw `Ty::Ptr` is deliberately the unchecked escape
  hatch this phase adds, matching `Expr::Extern`'s "trusted, not
  verified" trust boundary rather than the checked-by-default posture
  the rest of the language has.
- **Byte-size-of-`Ty` is computed once, in `lower.rs`, reused by
  `Load`/`Store`'s codegen** -- not a new HIR-level `sizeof` primitive. A
  library computing its own allocation size for a structured `Ty` still
  has no way to ask the compiler "how many bytes is one `Point`" from
  *inside* naturalc source; that gap is real and left open (see Open
  Questions). For this phase, whoever writes `alloc(N)` for a structured
  payload picks `N` by hand -- the same trust-the-author posture
  `Expr::Extern`'s declared signature already requires.

**Acceptance criteria:**
- [x] `Ty::Ptr` parses/round-trips as the bare string `"ptr"`;
      representable everywhere `I64`/`Bool`/etc. already are (function
      params/return, `let`, array/ADT fields)
- [x] `Expr::Alloc`: `size` must type-check as `I64`; result type is
      `Ty::Ptr`; a wrong-type `size` is a semantic error
- [x] `Expr::Load`/`Stmt::Store`: `ptr` must type-check as `Ty::Ptr`,
      `offset` as `I64`; `ty`/`value`'s type may be any representable
      type except `Unit`/`Box`/`Owned` (each rejected with a semantic
      error naming the offending type, same pattern as `Expr::Extern`'s
      restriction)
- [x] `lower.rs` emits correct IR for `Alloc` (`malloc`, no header word)
      and for `Load`/`Store` across every representable type (`I64`/
      `F64`/`Bool`/`Str`/`Ptr`/`Array`/`Adt`) -- at least one lowering
      test per type
- [x] `dealloc` accepts a `Ty::Ptr` argument and calls `free()` directly,
      with no header-word check emitted for that call site (contrast
      with a `Box`/`Owned` argument, which still gets the existing
      checked path)
- [x] An e2e fixture allocates raw memory, stores a value, loads it
      back, and gets the same value -- for at least one scalar type and
      one structured type (e.g. an `Adt`)
- [x] A malformed fixture per new semantic error (non-`I64` `Alloc`
      size, non-`Ptr` `Load`/`Store` target, non-`I64` offset,
      `Unit`/`Box`/`Owned` as `Load`/`Store`'s value type) has its own
      distinct error-message test
- [x] `SYSTEM_PROMPT` documents `Ty::Ptr`, `Expr::Alloc`, `Expr::Load`,
      `Stmt::Store`, and `dealloc`'s widened acceptance, with few-shot
      examples; prompt/schema sync tests extended (no-wildcard-match
      pattern)
- [x] `cargo test` offline-green; clippy clean

**Boundaries specific to this feature:**
- **Always:** validate `Alloc`/`Load`/`Store`'s argument types before
  lowering, same "never let a type mismatch reach LLVM IR generation"
  posture as every other node kind; keep `Ty::Box`/`Ty::Owned`'s
  existing header-word safety net completely untouched by this phase --
  `Ty::Ptr` is a new, separate, deliberately-unchecked type, not a
  relaxation of the checked ones.
- **Ask first:** adding a byte-sized scalar type (blocks Part 4b, out of
  scope here -- see Scope note above); an HIR-level `sizeof(Ty)`
  primitive (Open Question, not required for this phase's acceptance
  criteria); Part 3's `unique`/`shared` reference-kind rebuild itself
  (separate phase, not silently bundled here).
- **Never:** let `Load`/`Store` read or write through a `Ty::Box`/
  `Ty::Owned`-typed pointer directly (bypassing `Unbox`'s header check)
  -- those types are excluded from `Load`/`Store`'s representable-type
  list specifically to keep this impossible; silently treat a raw
  `Ty::Ptr`'s freed-or-not state as tracked -- it isn't, and this phase
  does not pretend otherwise.

**Dependencies:** none new (builds on existing `dealloc`/`Expr::Extern`-
style validation patterns). Blocks Part 3 (`unique`/`shared` reference
kinds) and, via Part 2b (`Ty::Byte` + casts, below), Part 4b. **Files
likely touched:** `src/hir.rs` (`Ty::Ptr`, `Expr::Alloc`,
`Expr::Load`, `Stmt::Store`, `dealloc`'s widened validation),
`src/lower.rs` (byte-size-of-`Ty` helper, `Alloc`/`Load`/`Store`
codegen, `dealloc`'s raw-pointer path), `src/frontend/prompt.rs` (new
`Ty`/`Expr`/`Stmt` shapes + few-shot examples), `tests/fixtures/*`,
`tests/hir_validate.rs`, `tests/e2e_backend.rs`.

## Native Primitives, Part 4a: `exit`/`print` as `std` functions (Proposed)

**Objective:** move `exit` and `print` off `hir.rs`'s hardcoded
`EXIT_INTRINSIC`/`PRINT_INTRINSIC` and onto ordinary `std`-provided
functions a user file `imports`, same mechanism as `lib/std/math.nir`
today. Smallest of the print/exit/to_str migration -- both are already
`extern`-representable with zero schema changes:
- `exit(code: i64) -> unit` wraps `extern "exit", [i64] -> unit` directly
  -- already legal under Part 1's existing type restriction, no change
  needed there.
- `print(s: str) -> unit` wraps a non-variadic native call (`puts`, or
  `printf` with a fixed `"%s"` format) -- needs `Ty::Str`'s runtime
  representation formalized first: a null-terminated `ptr` (C-string
  convention), matching what `argv` parsing and `print`'s own string path
  already assume today. **Already true in `lower.rs` for everything
  except `to_str`'s own output**: `StrLit`/`let`/`extern` already lower
  `str` to a real, general-purpose `ptr` (`lower_expr`'s `StrLit` arm
  interns a global constant; nothing print-specific about it). The one
  gap is `to_str`'s current lowering (`lower_to_str_piece`), which never
  materializes a real `str` value -- it only inlines digit-conversion
  directly into an active `printf`-composition, and has nothing to
  produce if `to_str`'s result is assigned to a `let` or `return`ed
  instead. **This phase includes giving `to_str` a real materialized
  result** (malloc a small buffer, hand-written digit-conversion LLVM IR,
  same category of compiler-owned codegen `Expr::Box`'s `malloc` already
  is -- no dependency on Part 2, since this is the compiler's own Rust
  lowering code, not a naturalc-source primitive) -- without moving
  `to_str` out of the compiler; it stays `TO_STR_INTRINSIC`, still
  hand-lowered in `lower.rs`, just no longer print-argument-only. Once
  real, the "`concat`/`to_str` may only appear as `print`'s direct
  argument" restriction lifts: `str` becomes normal storable/returnable,
  `print` becomes an ordinary one-`str`-argument function with no special
  call-site restriction, and "print a number" becomes `to_str` then
  `print` -- two ordinary calls, not one intrinsic branching on argument
  type.
- New library files: `lib/std/io.nir` (`print`), `lib/std/process.nir`
  (`exit`) -- or one combined file; naming to be settled when this phase's
  own spec is written.

**Boundaries:** does *not* relocate `to_str`/`concat` out of the compiler
(Part 4b, blocked on Part 2b) -- `to_str` stays a hand-lowered intrinsic
this phase, only its result-materialization and call-site restriction
change. Does *not* touch `free`/`Box`/`Owned` (never migrates -- see
"`core` vs `std`" above). Does not touch `Expr::Extern`'s type-restriction
list.

**Dependencies:** none -- `Ty::Str`-as-`ptr` is already true for every
lowering path except `to_str`'s own, fixed within this phase. No
dependency on Part 2/3. **Files likely touched:** `src/hir.rs` (remove
`EXIT_INTRINSIC`/`PRINT_INTRINSIC` special-casing, lift `to_str`/`concat`'s
print-only restriction), `src/lower.rs` (remove `exit`/`print`'s hardcoded
codegen, route through the generic extern/call path; rewrite
`to_str`'s lowering to materialize a real `ptr` result instead of
inlining into an active `printf` composition), `src/frontend/prompt.rs`
(remove the `exit`/`print` "Built-in intrinsic" paragraphs, update the
`to_str` paragraph to drop the print-only restriction, update every
few-shot example needing `print`/`exit` to add an `imports` entry
instead), `lib/std/io.nir`, `lib/std/process.nir` (new), every
`tests/fixtures/*.nir` currently calling `print`/`exit` directly (largest
mechanical surface -- roughly half the fixture corpus at time of
writing).

## Native Primitives, Part 2b: `Ty::Byte` + general numeric casts (Proposed, unblocked -- Part 2 shipped as of Checkpoint AE)

**Objective:** resolve Open Question 8 — Part 2 shipped `alloc`/`load`/
`store` without a byte-sized scalar type, leaving Part 4b's `to_str`
(building a decimal string one ASCII digit at a time) unimplementable in
naturalc source. This phase adds the smallest scalar-type + conversion
surface that unblocks it: an `i8`-width `Ty::Byte`, and a general
`Expr::Cast` covering all `I64`/`F64`/`Byte` pairs (not just the
`I64<->Byte` pair `to_str` strictly needs — since a cast primitive is
being added at all, the natural numeric-type lattice is `I64`/`F64`/
`Byte`, all three, not one arbitrarily privileged pair; see Boundaries
for what stays out anyway).

- **New `Ty::Byte`** — an `i8`-width signed integer, same tier as
  `I64`/`F64`/`Bool` (serializes as bare `"byte"`). Representable
  anywhere those are: function params/return, `let`, array/ADT fields,
  and — the actual unblock — `Expr::Load`/`Stmt::Store`'s value type and
  `Expr::IntLit`'s declared type.
- **`Expr::IntLit` widens** to accept `ty: Ty::Byte` (today it hard-
  requires `Ty::I64`, see `validate_expr`'s `*ty != Ty::I64` check). A
  `Byte`-typed literal's `value` must fit `i8`'s range (`-128..=127`) —
  checked at validate time, same "malformed input fails loudly" posture
  as every other HIR check, not deferred to a wrapping/UB runtime
  truncation.
- **`BinOp` widens to accept `Byte` operands** for `Add`/`Sub`/`Mul`/
  `Div`/`Rem` and the comparison operators (`Eq`..`Ge`) — same rule
  already in force for `I64`/`F64` (`validate_expr`'s
  `matches!(lhs_ty, Ty::I64 | Ty::F64)` check widens to also match
  `Ty::Byte`; operands must still be the *same* type, no implicit
  promotion — adding an `I64` and a `Byte` is a type error, cast one
  side explicitly first).
- **New `Expr::Cast { value: Box<Expr>, to: Ty, ty: Ty }`** — converts
  `value` to type `to`; the expression's own type (`ty`) must equal
  `to`. Restricted this phase to the 6 directed pairs among `{I64, F64,
  Byte}` (`I64->F64`, `F64->I64`, `I64->Byte`, `Byte->I64`, `F64->Byte`,
  `Byte->F64`) plus the identity pairs are rejected as a semantic error
  (casting a type to itself is pointless — write the value directly).
  Any other `value`/`to` pair (e.g. `Bool`, `Str`, `Ptr`, `Adt`) is a
  semantic error naming both types, same pattern as `Expr::Extern`'s
  restricted-type errors. Lowering:
  - `I64<->F64`: LLVM `sitofp`/`fptosi` (matches existing signed-integer
    convention, no unsigned path introduced).
  - `I64->Byte`/`F64->Byte`: `trunc`/`fptosi` directly to `i8` — this is
    a **narrowing, truncating** cast (values outside `i8`'s range wrap,
    same as Rust's `as i8` and C's implicit narrowing conversion; not
    checked at runtime, matching this project's existing "unchecked
    where the target language itself is unchecked" posture for native-
    primitive-tier operations, contrast with `hir::validate`'s
    compile-time checks on literals).
  - `Byte->I64`/`Byte->F64`: LLVM `sext`/`sitofp` (sign-extending, since
    `Byte` is signed).

**Acceptance criteria:**
- `Ty::Byte` parses/round-trips as `"byte"`; representable everywhere
  `I64`/`F64`/`Bool` already are.
- `Expr::IntLit` with `ty: Ty::Byte` validates when `value` fits
  `-128..=127`; an out-of-range value is a distinct semantic error.
- `BinOp`'s arithmetic and comparison operators accept `Byte` operands
  under the same same-type rule as `I64`/`F64`; a lowering test per
  operator for `Byte`.
- `Expr::Cast` validates all 6 supported directed pairs, rejects same-
  type casts and any pair involving `Bool`/`Str`/`Ptr`/`Array`/`Adt`/
  `Unit`/`Box`/`Owned`, each with its own error-message test.
- `lower.rs` emits correct IR for all 6 supported casts — a round-trip
  fixture (`I64` -> `Byte` -> `I64`, and `I64` -> `F64` -> `I64`) proves
  the non-narrowing directions preserve value; a narrowing-cast fixture
  (e.g. `300i64 -> Byte`) proves the documented wraparound, not a crash.
- `Expr::Load`/`Stmt::Store` accept `Ty::Byte` as a value type (already
  generic over "any representable type except `Unit`/`Box`/`Owned`" —
  this is mostly a byte-size-of-`Ty` table entry in `lower.rs`, not new
  codegen shape).
- `SYSTEM_PROMPT` documents `Ty::Byte`, `Expr::Cast`, and the widened
  `IntLit`/`BinOp` acceptance, with few-shot examples; prompt/schema
  sync tests extended (no-wildcard-match pattern).
- An e2e fixture builds a decimal string for a multi-digit `I64` one
  ASCII byte at a time via `alloc`/`Cast`/`store`, proving Part 4b's
  actual blocking need is satisfiable — this fixture is the acceptance
  proof for this phase, not Part 4b's own (Part 4b still separately
  relocates `to_str`'s *implementation* to use it).
- `cargo test` offline-green; clippy clean.

**Boundaries specific to this feature:**
- **Always:** validate `Cast`/`IntLit`'s type and range before
  lowering, same "never let a type mismatch reach LLVM IR generation"
  posture as every other node kind.
- **Ask first:** widening `Expr::Cast` to any pair involving `Bool`
  (e.g. `Bool<->I64`, a common convenience in other languages) or a
  numeric `Ptr` conversion (pointer-integer casts, e.g. `Ptr<->I64`
  arithmetic) — real, separate design questions, not silently bundled
  here since they touch different safety considerations (`Bool`'s
  two-state invariant; `Ptr`'s already-unchecked-but-opaque status).
  `Byte` arithmetic overflow behavior (wrap vs. trap) if it ever needs
  to diverge from `I64`/`F64`'s current (unspecified-at-HIR-level,
  LLVM-default) behavior.
  - **Resolved 2026-07-20 (Part 1b/Part 4b):** `Ptr<->Str` specifically
    is now a supported `Cast` pair — see the addendum immediately
    below. This is *not* the general "Ptr numeric cast" question above,
    which stays open; `Ptr<->Str` is narrower (both are the identical
    LLVM `ptr` representation, no numeric reinterpretation involved) and
    was needed to let `lib/std/string.nir` return a written raw buffer
    as a real `str` value.
- **Never:** let `Cast` become a silent reinterpret/bitcast escape hatch
  between *unrelated* types — every supported pair is either a genuine
  numeric conversion with defined semantics, or (as of the `Ptr<->Str`
  addendum below) two types that are already representation-identical
  at the LLVM level. `Cast` never bridges two types with genuinely
  different runtime representations (e.g. `Bool<->Str`, `Array<->Ptr`).

**Addendum, 2026-07-20 (Part 4b): `Expr::Cast` widens to accept
`Ptr<->Str`.** `Ty::Ptr` and `Ty::Str` both map to the identical LLVM
type (`ptr`) -- lowering emits no instruction at all for this pair,
just passes the operand through unchanged (contrast with every numeric
pair above, which always emits a real conversion instruction). This
exists so `lib/std/string.nir` (Part 4b, below) can `alloc`/`store` a
string buffer by hand and return it as a real `Ty::Str` value -- there
was previously no HIR-level way to do this at all (today's `to_str`
intrinsic gets away with it only because it's compiler-special-cased
codegen that bypasses HIR's type system entirely).
- [ ] `Ptr -> Str` and `Str -> Ptr` casts validate
- [ ] `lower.rs` emits no conversion instruction for this pair --
      a lowering test asserting the destination register is the source
      operand itself, not a fresh instruction
- [ ] `cargo test` offline-green; clippy clean

**Dependencies:** Part 2 (`Ty::Ptr`/`alloc`/`load`/`store`, for the
e2e fixture's `Load`/`Store` use and for the byte-size-of-`Ty` table
this phase's `Byte` entry extends). Unblocks Part 4b. **Files likely
touched:** `src/hir.rs` (`Ty::Byte`, `Expr::Cast`, `IntLit`/`BinOp`
widening), `src/lower.rs` (byte-size table entry, cast codegen),
`src/frontend/prompt.rs`, `tests/fixtures/*`, `tests/hir_validate.rs`,
`tests/e2e_backend.rs`.

## Native Primitives, Part 4b: relocate `to_str`/string ops into `std` (Proposed, unblocked -- Part 2b shipped 2026-07-20)

**Objective:** move `to_str`'s *implementation* (real as of Part 4a, but
still hand-lowered Rust codegen inside `lower.rs`, same tier as `Box`'s
`malloc`) out of the compiler entirely and into naturalc source,
`lib/std/string.nir` -- naturalc's own string handling written in
naturalc, not compiler-hardcoded, per the project's direction that
string handling is a native language capability rather than a libc
pass-through. `TO_STR_INTRINSIC` is removed from `hir.rs`/`lower.rs`
entirely once the `std` replacement is proven equivalent -- this phase
relocates all three of `to_str`'s cases (`i64`, `f64`, `bool`), not a
subset.

Depended on **Part 2b** (`Ty::Byte`/`Expr::Cast`) for the byte-level
writes `int_to_str` needs, and on **Part 1b** (above -- `Ty::Ptr`
extern-representability, variadic `extern` calls, and `Expr::Cast`'s
`Ptr<->Str` widening) for `float_to_str` and for returning any of these
functions' written buffer as a real `str` value. Both landed 2026-07-20;
this phase is now unblocked.

- **`int_to_str(n: i64) -> str`** -- genuine digit-building in naturalc
  source, no `snprintf`/libc formatting involved. Two passes: count
  digits via repeated truncating division (`n / 10` until `0` --
  terminates correctly even for `i64::MIN`, since only individual
  extracted digits are ever negated, never `n` itself, avoiding the
  negation overflow `i64::MIN` would otherwise hit), `alloc` exactly the
  right size, then a second pass writing each ASCII digit byte
  (computed via `I64` arithmetic, `Cast` down to `Byte` right before
  `store`) at a decreasing offset. `n == 0` is a direct special case.
- **`float_to_str(x: f64) -> str`** -- relocates the existing `%f`-via-
  `snprintf` logic verbatim (same output as today's intrinsic, proven
  equivalent, not a behavior change), now called via `Expr::Extern`
  with a real `variadic_args: [x]` (Part 1b) into a `lib/std/string.nir`
  `alloc`'d buffer, returned via the new `Ptr -> Str` cast.
- **`bool_to_str(b: bool) -> str`** -- trivial, a two-label
  `cond_jump` each returning a `str_lit`; no byte-level primitives
  needed at all, this case never depended on Part 2b/1b.

Every existing call site (`{"kind": "call", "callee": "to_str", ...}`)
migrates to an `imports` entry + ordinary call for whichever of the
three functions matches the argument's static type -- the same
mechanical per-fixture migration Part 4a's relocation of `print`/`exit`
already did.

**Boundaries:** `free`/`dealloc` itself never migrates, regardless of
what `std` builds on top of it (see "`core` vs `std`" above). This phase
does not reopen Part 2/3's own design, and does not add string
operations beyond what `to_str` already covers (no new formatting
verbs, no string-building helpers beyond what these three functions
need internally).

**Acceptance criteria:**
- [ ] `lib/std/string.nir` exports `int_to_str`/`float_to_str`/
      `bool_to_str`, each fixture-tested (validate + e2e) including
      `int_to_str`'s `0`, a positive value, a negative value, and
      `i64::MIN` specifically
- [ ] `TO_STR_INTRINSIC` and its dedicated validation/codegen are
      removed from `hir.rs`/`lower.rs` entirely
- [ ] Every fixture/test previously calling the `to_str` intrinsic now
      imports and calls the matching `lib/std/string.nir` function, with
      no change in any test's asserted output
- [ ] `SYSTEM_PROMPT` has no remaining reference to `to_str` as a
      built-in intrinsic; documents the three `std` functions instead,
      matching `print`/`exit`'s existing relocated-function doc shape
- [ ] `cargo test` offline-green; clippy clean
- [ ] Live check (user-run, recommended): this phase changes what the
      model must emit for every string-conversion use case, unlike a
      pure-backend-only phase

**Dependencies:** Part 2b, Part 1b (both shipped). **Files likely
touched:** `src/hir.rs` (remove `TO_STR_INTRINSIC`), `src/lower.rs`
(remove its hardcoded codegen), `src/frontend/prompt.rs`, `lib/std/
string.nir` (new), every fixture using `to_str`.

## Native Primitives, Part 5: `-l`/`-L`/`-I` and precompiled `.nir`/`.ll` inputs (Proposed)

**Objective:** let a library reach a native library beyond whatever
clang links by default (resolves the "Library-to-libc linkage" gap
above), and let a precompiled artifact be referenced without recompiling
it from source every time -- without the compiler itself imposing any
naming, pairing, or discovery convention. naturalc is not a build system
and won't act like one; a future build system is free to impose its own
project structure on top of this, but that's a separate tool.

- **`-l<name>` / `-L<dir>`** -- pure passthrough to `link.rs`'s `clang`
  invocation, exactly like any C/C++ compiler. Zero naturalc-side
  verification -- same trust boundary `Expr::Extern` already documents.
- **`-I<dir>`** -- adds `dir` to the search path used when resolving a
  compile-input filename that isn't found as given, same semantics as a
  C compiler's header search path (generic path search, not
  discovery-by-import-name, no assumed file pairing, no bundling format).
- **New accepted input kind: raw `.ll`.** `main.rs`'s per-file dispatch
  gains a third case alongside `.nir` -> `HirJsonFrontend` and
  everything-else -> the real `Frontend`: a `.ll` input is already-lowered
  IR, fed straight into `link.rs`, skipping frontend *and*
  `lower::lower_module` entirely for that file.
- **Cross-module import validation against a `.ll` input requires an
  explicitly co-passed `ModuleSkeleton` `.nir`** (reuses the existing type
  verbatim, no new schema) -- you pass both files yourself, however you
  name/organize them; the compiler does not pair them by convention, it
  just needs both named as compile inputs to validate imports against the
  `.ll`'s module the same way it validates against any hand-authored
  library today. A `.ll` with no paired skeleton is a usage error, not
  silently unchecked -- keeps Part 1's "never skip a check silently"
  posture, at the cost of one extra explicit file instead of an implicit
  convention. Whether a skeleton-only artifact gets its own distinct
  extension (vs. plain `.nir`) is open -- see Open Questions.

**Boundaries:** no naming/pairing/discovery convention lives in the
compiler at any point in this phase -- if a later build-system tool wants
one, it imposes it itself, on top of this, not inside `naturalc`.

**Dependencies:** none -- independently schedulable, no dependency on
Part 2/3/4a/4b. **Files likely touched:** `src/cli.rs` (`-l`/`-L`/`-I`
flags), `src/link.rs` (passthrough args), `src/main.rs` (three-way
per-file dispatch, `-I` search-path resolution), `tests/*`.

## Native Primitives, Part 6: dynamic `SYSTEM_PROMPT` stdlib composition (Confirmed 2026-07-20)

**Objective:** the model was hardcoded to know exactly five stdlib
functions (`print`/`exit`/`int_to_str`/`float_to_str`/`bool_to_str`); any
library function added after that (e.g. `lib/std/io.nir`'s
`read_key`/`enable_raw_mode`/`disable_raw_mode`/`sleep_ms`) was invisible
to the model, which then hallucinated a plausible-sounding name
(`poll_character`, `poll_char`, ...) and the link step failed. Fix: the
"naturalc's standard library" section of the prompt is generated at
runtime from whatever `.nir` library modules are actually part of this
compile, not hand-maintained prose in `prompt.rs`.

- **`hir::Module`/`hir::Function` gain an optional `doc: String` field**
  (`#[serde(default)]`, empty for ordinary non-library HIR -- the model
  never emits it, so this is not a widening of what the model must
  produce). One-line human-readable description, prompt-generation
  metadata only -- never read by `validate`/`lower`.
- **`prompt::build_system_prompt(lib_modules: &[Module]) -> String`**
  replaces the `SYSTEM_PROMPT` constant. Every provider frontend now
  builds its own prompt once at construction (`system_prompt: String`
  field) instead of embedding a `&'static str`; `CachingFrontend`'s cache
  key uses that same string, so a different library selection this run
  correctly produces different cache keys.
- **Revised 2026-12-30: `lib/std` is built into the binary** (`src/stdlib.rs`).
  The prompt lists every built-in library the inputs don't replace, and one is
  linked only when an import would otherwise go unresolved. User libraries are
  still ordinary inputs, as below; there is still no discovery by name on disk.
- **A library is source code, not something "included."** Deliberately
  *not* built on `-I` (Part 5's flag stays exactly what it already was: a
  filename-resolution search path, never a directory scan) -- a `.nir`
  library only contributes its `doc`s to the prompt when it's named as an
  ordinary positional compile input, same input the linker will need
  anyway. `main.rs`'s `lib_modules_for_prompt` parses whatever positional
  inputs resolve to `.nir` before building the prompt; a parse failure
  there is silently skipped (the authoritative parse/error still happens
  later in `classify_inputs`) since this pass only ever improves prompt
  quality, never gates compilation.
- Every exported function still gets listed even with an empty `doc`
  (signature-only, e.g. `math.nir`'s self-descriptive `sqrt_f64` etc.) --
  `doc` is optional polish, not a requirement to be visible to the model.

**Extension: the same `doc` mechanism also covers cross-module calls
between the user's own `.md`-compiled files, not just hand-authored
`.nir` libraries.** Root cause of an observed failure (`main.md`'s Pass 2
imported `player_create`, but `player.md` actually exported
`create_player`): a sibling file's Pass 2 call only ever sees the other
file's `ModuleSkeleton` (via `body_request_message`'s "Other modules
already confirmed in this compile" block), and `FunctionSignature`
carried no description -- so the model had nothing but the bare name to
go on and guessed one that matched the *original English input's*
phrasing instead of the real declared name.

- **`FunctionSignature`/`ModuleSkeleton` gain the same optional
  `doc: String` field** as `Function`/`Module` (default empty, backward
  compatible with old cache entries -- `CACHE_FORMAT_VERSION` unchanged,
  since deserializing an old skeleton entry with no `"doc"` key still
  works). `Module::to_skeleton`/`ModuleSkeleton::to_synthetic_module` now
  carry `doc` through in both directions instead of dropping it.
- **Pass 1's prompt now asks the model to fill `doc`** for every exported
  function (one line: what it does, what its params mean) -- this is
  filled by the model itself here, unlike `lib/std/*.nir`'s hand-authored
  `doc`, since a skeleton is the model's own Pass 1 output.
  `body_request_message`/`repair_request_message` already serialize the
  full `ModuleSkeleton` (including whatever `doc` Pass 1 wrote) into the
  "Other modules already confirmed" block Pass 2 sees -- no new
  serialization code needed, the existing `serde_json::to_string(&[..])`
  call picks the field up automatically.
- Pass 2's prompt instructs the model to read `doc` before calling into
  another file, and to copy a confirmed function's name verbatim into
  `imports` rather than paraphrasing/guessing it from the original input
  text.

**Second root cause found alongside the one above, same incident:**
`Frontend::compile_to_skeleton`/`repair_skeleton` took no
`other_skeletons` at all -- Pass 1 ran sequentially (one file at a time,
`pipeline.rs`'s own `for` loop) but every file's skeleton call was blind
to every earlier file's already-confirmed skeleton in the same compile.
Two independently-generated files picked the same export name
(`get_symbol`) for unrelated concepts; `validate_skeleton_linkage`
correctly rejected the collision as a hard link error (that check was
never the bug), but nothing helped the model avoid the collision in the
first place.

- **`Frontend::compile_to_skeleton`/`repair_skeleton` widened to take
  `other_skeletons: &[ModuleSkeleton]`**, exactly mirroring
  `compile_to_hir`/`repair_hir`'s existing shape. Touches the trait, all
  five provider frontends, `CachingFrontend`, `MockFrontend`,
  `HirJsonFrontend`, `MixedFrontend`.
- **`pipeline.rs`'s Pass 1 loop now builds `other_skeletons` per file**
  from every skeleton confirmed so far in this run (plus `extra_skeletons`,
  known upfront) -- same growing-list pattern Pass 2 already used, just
  one pass earlier.
- **`skeleton_request_message`/`repair_request_message` reuse the same
  `append_other_skeletons_context` helper** `body_request_message` uses,
  with wording covering both directions: "be consistent... do not
  redeclare or contradict" (Pass 2's concern) and "if you export a
  function of your own, do not reuse a name already exported by one of
  these" (Pass 1's concern).
- **`CachingFrontend`'s Pass 1 cache key now folds in `other_skeletons`**
  too (`skeleton_entry_path`, mirroring `entry_path`) -- a different set
  of already-confirmed skeletons can legitimately change what this file's
  Pass 1 produces, so it has to be part of the key, same reasoning as
  Pass 2's `other_skeletons` dimension already had.

## Project Structure

```
src/main.rs        → CLI entry point (clap), pipeline orchestration
src/cli.rs         → argument definitions
src/pipeline.rs    → frontend retry policy, diagnostic gating, lower+link orchestration
src/frontend/      → `Frontend` trait, `MockFrontend`, provider selection
src/frontend/claude.rs → Claude Messages API client
src/frontend/openai.rs → OpenAI (+ compatible proxy) Chat Completions client
src/frontend/gemini.rs → Google Gemini generateContent client
src/frontend/prompt.rs → shared SYSTEM_PROMPT + response envelope parsing
src/frontend/cache.rs  → `CachingFrontend` decorator (see "HIR Caching")
src/hir.rs         → JSON HIR type definitions (serde structs) + semantic checks
src/lower.rs       → HIR → LLVM lowering
src/link.rs        → object emission, linking via clang, libc
src/diag.rs        → diagnostics (warnings/errors), source-file attribution
examples/          → sample input programs (main.txt, multi-module examples)
tests/             → integration tests (fixture HIR → binary; no live API)
docs/intent/       → confirmed intent documents
```

(Names indicative; keep modules this-shaped even if files split further.
Existing `src/ir.rs` is superseded by `src/hir.rs`.)

## Code Style

Standard Rust idiom — `rustfmt` defaults, clippy-clean. Errors via a
crate-level `Result` with `thiserror`-style enums; no `unwrap()` outside
tests. Example of the expected shape:

```rust
#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Expr {
    IntLit { value: i64, ty: Ty },
    Var { name: String, ty: Ty },
    Call { callee: String, args: Vec<Expr>, ty: Ty },
    Binary { op: BinOp, lhs: Box<Expr>, rhs: Box<Expr>, ty: Ty },
}
```

Every HIR node carries its type explicitly — no `Option<Ty>` in the HIR.

## Testing Strategy

- **Framework:** built-in `cargo test` (unit + `tests/` integration).
- **No live API calls in tests.** The front end is behind a `Frontend` trait;
  tests use fixture JSON HIR files and a mock frontend.
- **Layers:**
  - Unit: HIR deserialization/validation (good + malformed fixtures),
    semantic checks (type mismatches, unresolved symbols).
  - Integration: fixture HIR → lowering → binary → execute and assert on
    stdout/exit code (skipped when `clang` is unavailable).
  - Smoke (manual/gated): one end-to-end run with the live API behind an
    env-gated test or `cargo run`, not part of `cargo test`.
- **Coverage expectation:** every HIR node kind has at least one lowering test.

## Boundaries

- **Always:** run `cargo test` and `cargo clippy` before commits; keep the HIR
  fully typed; validate LLM output before lowering; read every provider's API
  key from its environment variable only (`ANTHROPIC_API_KEY`,
  `OPENAI_API_KEY`, `GEMINI_API_KEY`); every provider `Frontend` impl exposes
  a `handle_response`-style pure function so its error paths are unit-testable
  without a live key.
- **Ask first:** adding dependencies; changing the HIR schema in a
  non-backward-compatible way; changing the CLI surface; adding a provider
  beyond claude/openai/gemini, or changing provider selection/precedence.
- **Never:** commit API keys or fixture files containing secrets; let tests
  depend on the live API; let the LLM resolve symbol linkage (that is the
  deterministic back end's job); silently truncate or drop LLM diagnostics.

## Success Criteria

- [ ] `naturalc examples/main.txt -o main && ./main` produces correct output
      for a program with functions, variables, arithmetic, and control flow
- [ ] A two-file example compiles with correct cross-module symbol linkage
- [ ] `--emit=hir` dumps valid, fully typed JSON; `--emit=llvm` dumps LLVM IR
- [ ] Ambiguous input produces a warning; incomprehensible input produces a
      compile error with a nonzero exit code (no binary emitted)
- [ ] `cargo test` passes offline (no network, no API key)

## Out of Scope (MVP)

Dynamic typing/runtime; generics, closures, a full type system;
LLM-drives-LLVM-via-tool-calls; stdlib beyond libc. HIR caching, diagnostic
source spans, string operations, arrays, and structs are now speced
separately (see "HIR Caching" and "Post-MVP Language Features" above) but
all remain post-MVP — none are part of the MVP Success Criteria below.

## Open Questions

1. ~~**Control-flow primitive:** if-based vs switch-based HIR — decide when
   designing `hir.rs`.~~ — **resolved 2026-07-17:** neither; flat
   label/jump/cond_jump, see "Turing-Complete Core" above.
2. **LLVM path:** `inkwell` (typed, in-process) vs emit `.ll` text + invoke
   `clang` (simpler toolchain, easier to debug by reading the IR). Leaning
   `.ll` + `clang` for MVP simplicity; revisit if it constrains optimization.
3. **HIR-in-context strategy:** how much of the HIR schema/spec goes into the
   LLM prompt (full schema each call vs. condensed grammar) — tune for token
   cost once the schema exists.
4. ~~**`--effort` per-provider wire mapping**~~ — **resolved 2026-07-17**
   (Task 22.5), via each provider's current official API reference (not
   assumption):
   - **Claude:** *not* a field on `thinking` — a separate, independent
     top-level request field `"output_config": {"effort": "<level>"}`
     ([docs](https://platform.claude.com/docs/en/build-with-claude/effort)).
     Valid values: `"low"`, `"medium"`, `"high"` (API default; equivalent to
     omitting the field entirely), `"xhigh"`, `"max"`. Available on all of
     naturalc's supported Claude models with no beta header. The existing
     hardcoded `thinking: {"type": "adaptive"}` (`src/frontend/claude.rs`)
     is untouched — `output_config.effort` is added alongside it, not
     nested inside it.
   - **OpenAI:** a `"reasoning": {"effort": "<level>"}` object (not a flat
     `reasoning_effort` field) per OpenAI's reasoning guide, with values
     among `"none"`, `"minimal"`, `"low"`, `"medium"`, `"high"`, `"xhigh"`
     depending on the model. The docs fetched at research time described
     this shape generally but didn't confirm it field-for-field against
     the specific `/v1/chat/completions` request-parameter reference (only
     the general reasoning guide, not the Chat Completions parameter
     table, was available) — **Task 23 must re-verify this exact shape
     against the live `/v1/chat/completions` parameter docs before wiring
     the request struct**, since a legacy flat `reasoning_effort` field is
     also plausible for that specific endpoint.
   - **Gemini:** `generationConfig.thinkingConfig`, and the field name
     depends on model generation — `thinkingBudget: <integer tokens>`
     (`-1` = dynamic) for Gemini 2.5-generation models,
     `thinkingLevel: "minimal"|"low"|"medium"|"high"` for Gemini
     3-generation models. naturalc's `DEFAULT_MODEL`
     (`src/frontend/gemini.rs`) is `gemini-2.5-pro` (2.5-generation), so
     Task 23 targets `thinkingBudget` for the default-model case: map
     `--effort low|medium|high` to `thinkingBudget` `1024`/`8192`/`24576`
     respectively (arbitrary but ordered token budgets — effort is a
     behavioral signal, not a precise contract). **Resolved 2026-07-19,
     no longer a limitation:** see "Provider Registry" below —
     `is_gemini_3_generation` dispatches a `--model`/`GEMINI_MODEL`
     override to `thinkingConfig.thinkingLevel` instead, so `--effort`
     works correctly for Gemini 3-generation models too, not just the
     2.5-generation default.
   - **Default:** `--effort`'s CLI default leaves the field unset for all
     three providers unless the user passes `--effort` explicitly — this
     preserves Claude's current observed behavior exactly (omitting
     `output_config.effort` equals `"high"`, the same default Claude already
     applies) and avoids silently opting OpenAI/Gemini requests into an
     explicit effort level they weren't sending before.
5. ~~**CLI arguments to `main` — runtime error-handling shape**~~ —
   **resolved 2026-07-16:** stderr message (via `dprintf(2, ...)`) +
   `exit(1)`, not `abort()` — see "Post-MVP Language Features" §5 and §6
   below.
6. ~~**Heap reclamation strategy for `Box`-allocated ADTs:**~~ —
   **resolved 2026-07-17:** a manual `free` intrinsic (the option this
   question always named as a candidate), plus an always-on runtime
   live/freed check so use-after-free and double-free trap instead of
   corrupting memory, plus an opt-in `Ty::Owned` wrapper adding one
   compile-time check (use-after-move) on top — GC, arena-at-exit, and a
   scope-exit-free discipline were the roads not taken. See "Memory
   Control" above.
7. **Skeleton-only artifact extension:** does a "Native Primitives, Part
   5" precompiled `.ll`'s paired `ModuleSkeleton` file get its own
   distinct extension, or share plain `.nir` with a full `Module`? Left
   open until Part 5's own spec is written.
8. ~~**Byte-level memory access:**~~ -- **resolved 2026-07-20:** see
   "Native Primitives, Part 2b" above -- `Ty::Byte` (i8) plus a general
   `Expr::Cast` over `{I64, F64, Byte}`. Unblocks Part 4b once Part 2b
   lands.
9. **`sizeof(Ty)` as an HIR-level primitive:** Part 2's raw `alloc(size)`
   takes an explicit byte count picked by the caller -- there is no way
   for naturalc source to ask the compiler "how many bytes is one
   `Point`" for a structured `Ty`. Not required for Part 2's acceptance
   criteria; revisit if a `std`/library author actually needs it (e.g. a
   generic growable-collection library allocating room for N elements of
   an arbitrary ADT).
