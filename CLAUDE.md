# naturalc

Natural-language-to-native-binary compiler. LLM front end (`ClaudeFrontend` /
`OpenAIFrontend` / `GeminiFrontend`) turns a plain-English/pseudocode input
file into fully-typed JSON HIR; a deterministic Rust back end lowers HIR →
LLVM IR text → native binary via `clang`.

**Read before planning any change:** `SPEC.md` (contract + open questions),
`tasks/plan.md` (task-by-task design decisions + acceptance criteria),
`tasks/todo.md` (checklist status). Don't duplicate their content here —
this file is commands/conventions/boundaries only.

`SPEC.md` and `tasks/plan.md` are large (~3k/~4.7k lines). Grep for the
task/feature name or check `tasks/todo.md` for the current task number first,
then read only that section — don't load either file whole.

## Tech Stack
- Rust, edition 2024. `clap` (derive) CLI, `serde`/`serde_json` for HIR,
  `thiserror` for errors, `reqwest` (blocking) for raw HTTP to LLM providers
  — no vendor SDKs. LLVM path is `.ll` text + `clang` (no `inkwell`).

## Commands
- Build: `cargo build`
- Test (fully offline, no API key/network needed): `cargo test`
- Lint: `cargo clippy -- -D warnings`
- Run dev path (HIR JSON directly, no LLM): `cargo run -- <input>.nir -o out`
- Run live (needs a provider key): `cargo run -- <input>.md -o out`
  (`lib/std` is built in; `src/stdlib.rs`)
- Emit HIR only: `cargo run -- <input> --emit=hir`
- List models: `cargo run -- --list-models`
- Score a live model on the examples (user-run, needs a key): `python3 scripts/eval.py`

## Module Map
- `src/hir.rs` — HIR types + `validate` (semantic checks, fully-typed by
  construction, `deny_unknown_fields`)
- `src/lower.rs` — HIR → LLVM `.ll` text
- `src/link.rs` — invokes `clang`
- `src/frontend/{claude,openai,gemini,cache,prompt}.rs` — `Frontend` trait
  impls + `SYSTEM_PROMPT` + `CachingFrontend` decorator
- `src/diag.rs` — `Diagnostic`/`Severity` (only `Error` aborts compilation)
- `src/pipeline.rs`, `src/cli.rs`, `src/main.rs` — orchestration + CLI surface

## Conventions
- **Back end before front end.** New language features land as a fixture-
  driven vertical slice (HIR schema → `validate` → `lower` → e2e test) against
  hand-written JSON fixtures in `tests/fixtures/` *before* touching
  `SYSTEM_PROMPT`. Every HIR node kind must have ≥1 lowering test.
- **HIR is always fully typed** — no `Option<Ty>`. `deny_unknown_fields` on
  every HIR struct so malformed LLM output fails loudly at deserialization.
- **`SYSTEM_PROMPT`/schema stay in sync by construction**, not by discipline:
  `prompt.rs` has no-wildcard matches over `Ty`/`BinOp`/etc. so adding a
  variant fails compilation until the prompt text is updated too. Preserve
  this pattern for new node kinds.
- **No heap allocation in emitted IR.** Arrays/structs lower to `alloca`,
  never `malloc`. Tests assert on the `.ll` text for this where relevant.
- **Diagnostics:** `Severity::Warning` never aborts; only `Error` does. Be
  deliberate about which one new validation failures use — see the top risk
  note below.
- **Provider frontends mirror each other's shape exactly**: thin
  `compile_to_hir` + a pure `handle_response(status, body_json, file)` so
  every error path is unit-testable with canned JSON, no live key needed.

## Boundaries
- **Never make a live LLM API call from a tool call**, even with a key
  available — typing a key into any tool invocation puts it in the
  transcript, same exposure as pasting it in chat. Live end-to-end checks
  (Checkpoint C/E/F/H/I/J-style) are always run by the user themselves,
  outside agent tool calls; report back what to check.
- `cargo test` must stay hermetic — no network/API key required for any test.
- Non-backward-compatible HIR/cache schema changes: ask first.
- Ask before widening the HIR past what a Checkpoint's human review has
  approved (see `tasks/plan.md` phase boundaries).

## Top Risk
Prompt engineering / LLM usage optimization for the HIR-generating front
end — not compiler mechanics. The deterministic back end has fixture tests
as a safety net; getting the model to reliably emit correct HIR (and to
judge ambiguous-vs-contradictory input right — warn vs. error) does not.
Treat prompt/schema iteration as load-bearing work. Full detail in
project memory (`naturalc_top_risk`) and `tasks/plan.md`'s Risks section.
