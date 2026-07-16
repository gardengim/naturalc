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
  -O0|-O1|-O2|-O3        optimization level (default -O0)
  --provider <name>      claude|openai|gemini (default: auto-detect from API key env vars)
  --api-key <key>        override the provider's usual env var (prefer the env var when possible)
  --no-cache             bypass HIR caching for this invocation (always call the live frontend)
  -v, --verbose          show pipeline stages, token usage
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
- **Only successful frontend calls are cached.** A frontend failure (network
  error, malformed response) is never written — the existing in-process
  retry policy already handles that; caching only applies once a
  `FrontendOutput` exists.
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

**Boundaries specific to this feature:**
- **Always:** cache only successful `FrontendOutput`s; invalidate
  automatically on `SYSTEM_PROMPT`/cache-format changes (never require the
  user to manually clear `.naturalc/cache/` after a normal prompt edit);
  re-validate every cache read through the same `serde` + semantic-check
  path as a live response (never trust a cached entry blindly).
- **Never:** cache a frontend failure; let caching change compile *output*
  for unchanged input (a hit must produce byte-identical HIR to what the
  original live call produced).
- **Known limitation (accepted for this feature's MVP):** the hash uses
  Rust's `std::hash::DefaultHasher` (SipHash), whose output is not
  guaranteed stable across Rust compiler versions. A toolchain upgrade may
  cause cache misses — correctness is unaffected, it just re-calls the LLM —
  an accepted tradeoff to avoid a new hashing dependency (see Boundaries:
  "ask first: adding dependencies").

## Post-MVP Language Features

Four post-MVP features, confirmed 2026-07-16, speced together in **build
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

None of the four touch `src/frontend/cache.rs` (caching is keyed on raw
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
  a separate, larger feature, not this one.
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

1. **Control-flow primitive:** if-based vs switch-based HIR — decide when
   designing `hir.rs`.
2. **LLVM path:** `inkwell` (typed, in-process) vs emit `.ll` text + invoke
   `clang` (simpler toolchain, easier to debug by reading the IR). Leaning
   `.ll` + `clang` for MVP simplicity; revisit if it constrains optimization.
3. **HIR-in-context strategy:** how much of the HIR schema/spec goes into the
   LLM prompt (full schema each call vs. condensed grammar) — tune for token
   cost once the schema exists.
