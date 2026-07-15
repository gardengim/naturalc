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
- **LLM:** Anthropic Claude API, model `claude-opus-4-8`, called over raw HTTP
  (`reqwest` + `tokio` or blocking client) against `POST /v1/messages` with
  headers `x-api-key: $ANTHROPIC_API_KEY`, `anthropic-version: 2023-06-01`.
  No official Rust SDK exists; do not use OpenAI-compatible shims.
- **Serialization:** `serde` / `serde_json` for the HIR
- **Back end:** LLVM — either programmatic IR construction (`inkwell`) or
  emitting `.ll` text and invoking `clang`/`llc` (open decision, see below).
  Linking uses the system `clang` toolchain; stdlib is libc.

## Pipeline

```
input file ──▶ LLM front end ──▶ JSON HIR ──▶ serde validation ──▶ lowering ──▶ LLVM ──▶ native binary
 (txt/md/…)    (Claude API)       (always      (typed structs +     (deterministic)
               diagnostics too    fully typed)  semantic checks)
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
naturalc <INPUT>... [-o <OUTPUT>]   # compile and link to executable
  -o <path>        output path (default: a.out)
  -c               compile to object file, do not link
  --emit=hir|llvm  dump intermediate representation instead of linking
  -O0|-O1|-O2|-O3  optimization level (default -O0)
  -v, --verbose    show pipeline stages, token usage
```

Multiple input files = multiple modules, linked together (symbol
export/import resolved across them).

## Project Structure

```
src/main.rs        → CLI entry point (clap), pipeline orchestration
src/cli.rs         → argument definitions
src/frontend.rs    → LLM client (trait `Frontend` + Claude impl), prompts, retry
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
  fully typed; validate LLM output before lowering; read `ANTHROPIC_API_KEY`
  from the environment only.
- **Ask first:** adding dependencies; changing the HIR schema in a
  non-backward-compatible way; changing the CLI surface; switching the LLM
  model or provider.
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

Dynamic typing/runtime; structs, generics, closures, full type system;
LLM-drives-LLVM-via-tool-calls; stdlib beyond libc; incremental compilation /
HIR caching (nice-to-have later, enabled by the module design).

## Open Questions

1. **Control-flow primitive:** if-based vs switch-based HIR — decide when
   designing `hir.rs`.
2. **LLVM path:** `inkwell` (typed, in-process) vs emit `.ll` text + invoke
   `clang` (simpler toolchain, easier to debug by reading the IR). Leaning
   `.ll` + `clang` for MVP simplicity; revisit if it constrains optimization.
3. **HIR-in-context strategy:** how much of the HIR schema/spec goes into the
   LLM prompt (full schema each call vs. condensed grammar) — tune for token
   cost once the schema exists.
