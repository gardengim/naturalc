# Implementation Plan: naturalc MVP

Source: `SPEC.md` (root), intent in `docs/intent/naturalc.md`.

## Overview

Build the MVP pipeline: input file → LLM front end (Claude API) → fully typed
JSON HIR → serde validation → deterministic lowering → LLVM (`.ll` text +
`clang`) → native executable, behind a cc/rustc-style CLI. Strategy: build the
deterministic back end first against fixture HIR (testable offline, fails
fast on the risky lowering work), then attach the LLM front end last.

## Architecture Decisions

- **LLVM path (resolves SPEC open question 2): emit `.ll` text, invoke
  `clang`.** No native dependency on LLVM headers (`inkwell` pins to a
  specific LLVM version and complicates builds); the generated IR is a plain
  text artifact that is diffable and snapshot-testable; `clang` handles
  assembly + linking against libc in one step. Revisit only if optimization
  control via `-O` flags proves insufficient.
- **Control flow (resolves SPEC open question 1): if-based HIR** (`if`/`else`
  + `while`). Structured if/while lowers directly to LLVM basic blocks and is
  what LLMs most reliably emit; a `switch` node can be added to the HIR later
  without breaking existing programs.
- **Frontend behind a trait.** `trait Frontend { fn compile_to_hir(&self, source) -> Result<FrontendOutput> }`
  with a `MockFrontend` (fixtures) and `ClaudeFrontend` (live). All tests use
  the mock; the live impl is exercised only via `cargo run` / env-gated smoke.
- **Back end first, front end last.** Every language feature lands as a
  vertical slice against fixture HIR (HIR node → lowering → binary → run
  assertion), so the HIR schema is proven before the LLM is asked to emit it.
- **HIR is always fully typed** — every node carries `ty`; no `Option<Ty>`.
  Serde `deny_unknown_fields` on HIR structs so malformed LLM output fails
  loudly at deserialization, not mysteriously at lowering.

## Task List

### Phase 1: Walking skeleton (deterministic back end, minimal HIR)

- [ ] Task 1: Project scaffold + CLI argument surface
- [ ] Task 2: HIR v0 + fixture deserialization
- [ ] Task 3: Lower "hello world" HIR to `.ll` and link a running binary

### Checkpoint A: Skeleton
- [ ] `cargo test` green offline, `cargo clippy -- -D warnings` clean
- [ ] Fixture HIR compiles to a binary that prints and exits 0
- [ ] Human review before widening the HIR

### Phase 2: Language features (vertical slices over fixture HIR)

- [ ] Task 4: Expressions, variables, and typed lets
- [ ] Task 5: Control flow (if/else, while)
- [ ] Task 6: Function definitions and calls within one module

### Checkpoint B: Single-module language complete
- [ ] A fixture HIR using every v1 node kind compiles and runs correctly
- [ ] Every HIR node kind has at least one lowering test (SPEC coverage bar)

### Phase 3: Front end

- [ ] Task 7: Frontend trait, diagnostics model, validation + retry loop
- [ ] Task 8: Claude API client (`ClaudeFrontend`)
- [ ] Task 8.5: Multi-provider frontend support (OpenAI, Gemini, provider selection)
- [ ] Task 9: Prompt design + `--emit=hir` + first live end-to-end run

### Checkpoint C: End-to-end
- [ ] `cargo run -- examples/main.txt -o main && ./main` works (live API, whichever provider is configured) -- **pending user-run live check, see Task 9's note**
- [ ] Ambiguous input → warning; gibberish input → compile error, exit ≠ 0, no binary -- mechanism implemented + offline-tested; live judgment call pending same live check
- [x] `cargo test` still passes with no network/API key

### Phase 4: Compiler features + polish

- [x] Task 10: Multi-module compilation and symbol linkage
- [x] Task 11: CLI completeness: `-c`, `--emit=llvm`, `-O` levels, `-v`
- [ ] Task 12: Examples, README, smoke script

### Checkpoint D: MVP complete
- [ ] All SPEC.md success criteria checked off
- [ ] Ready for review

### Phase 5: HIR caching (post-MVP; SPEC "HIR Caching" section, confirmed 2026-07-15)

- [x] Task 13: `CachingFrontend` decorator + on-disk cache entries
- [x] Task 14: CLI wiring — `--no-cache`, `main.rs` integration, `-v` hit/miss reporting

### Checkpoint E: Caching complete
- [x] All acceptance criteria in SPEC's "HIR Caching" section checked off
      (offline-verifiable ones; see implementation note under Task 14 for the
      `--no-cache` criterion's testing approach)
- [x] `cargo test` still offline-green; clippy clean
- [ ] Live sanity check (user-run, same protocol as Task 9's note): compile the
      same input twice with `-v` — second run reports `cache hit` and makes no
      API call

### Phase 6: Post-MVP language features (SPEC "Post-MVP Language Features", confirmed 2026-07-16)

Build order follows the SPEC section's dependency ordering: spans (zero
type-system contact) → string ops → arrays (two slices: schema, then
lowering) → structs (two slices; array-typed fields become legal because
arrays land first).

- [x] Task 15: Diagnostics with source spans — `line: Option<u32>`
- [x] Task 16: String operations — `BinOp::Concat` + `to_str`, print-only

### Checkpoint F: Spans + string ops
- [ ] `cargo test` offline-green, clippy clean; every existing envelope/cache
      fixture still parses (no-`line` compatibility)
- [ ] Live check (user-run): a program printing `Sum: 15`-style composed
      output compiles and runs correctly; an ambiguous input's warning shows
      a `file:line:` prefix when the model supplies one

- [x] Task 17: Arrays — HIR schema + validation (`Ty::Array`, `ArrayLit`, `Index`)
- [x] Task 18: Arrays — lowering + runtime bounds trap

### Checkpoint G: Arrays
- [x] Array fixture compiles, links, runs, prints correct elements (offline e2e)
- [x] Runtime out-of-range index traps with nonzero exit (integration test)

- [x] ~~Task 19: Structs — HIR schema + validation (`StructDef`, `StructLit`, `FieldAccess`)~~ — superseded 2026-07-17 by Task 29 (ADTs)
- [x] ~~Task 20: Structs — lowering + e2e~~ — superseded 2026-07-17 by Task 30 (ADTs)
- [x] Task 33: Sharpen ambiguous-vs-contradictory diagnostic severity guidance in SYSTEM_PROMPT

### Checkpoint H: Language features complete
- [x] All acceptance criteria in SPEC's "Post-MVP Language Features" §§1-3
      (spans, string ops, arrays) checked off (offline-verifiable ones);
      §4 (Structs) superseded by Checkpoint L (ADTs), no longer gates this
      checkpoint
- [x] `cargo test` + clippy green; every HIR node kind (old and new) still has
      a lowering test (Checkpoint B's invariant, re-verified)
- [ ] Live check (user-run): one plain-English input exercising strings +
      arrays together compiles and runs correctly

### Phase 7: Model selection & reasoning effort (post-MVP; SPEC "Model Selection & Reasoning Effort" section, confirmed 2026-07-16)

Independent of Phase 6 — touches only `cli.rs`/`main.rs`/`frontend/`, no HIR
schema contact. Build order: Claude parity + `--model` first (smallest,
unblocks the others reusing the same `from_config` shape), then
`--list-models` (needs `DEFAULT_MODEL` consts to already be named
consistently across all three), then `--effort` last (needs the per-provider
wire-format open question resolved first — see SPEC Open Question 4).

- [x] Task 21: `--model` override + Claude parity (`CLAUDE_MODEL`, `DEFAULT_MODEL` rename)
- [x] Task 22: `--list-models` (static, live-shaped signature)
- [x] Task 22.5: Resolve `--effort` per-provider wire mapping (research only)
- [x] Task 23: `--effort` reasoning-effort flag, threaded per-provider

### Checkpoint I: Model selection complete
- [x] All acceptance criteria in SPEC's "Model Selection & Reasoning Effort"
      section checked off (offline-verifiable ones)
- [x] `cargo test` offline-green; clippy clean; none of the three requires a
      live API key to test
- [ ] Live check (user-run): `--model` override actually changes which model
      a live call hits (visible in the request or in provider-side logs);
      `--effort` visibly changes response behavior/latency

### Phase 8: CLI arguments to `main` (post-MVP; SPEC "Post-MVP Language Features" §5, confirmed 2026-07-16)

- [x] Task 24: `exit(code)` intrinsic
- [x] Task 25: CLI arguments to `main` -- happy path
- [x] Task 26: `main` CLI arguments -- validation errors

### Checkpoint J: `calculator.md` works end-to-end
- [x] `cargo test` offline-green; clippy clean (Tasks 24-26 combined)
- [ ] Live check (user-run): `examples/calculator.md` runs correctly
      against a real provider

### Phase 9: Turing-Complete Core -- primitive control flow (SPEC "Turing-Complete Core" §1, confirmed 2026-07-17)

- [x] Task 27: `Stmt::Label`/`Jump`/`CondJump` -- schema, validation, lowering (new mechanism only)
- [x] Task 28: Migrate every fixture/example to label/jump/cond_jump; finish the control-flow prompt section

### Checkpoint K: Control-flow migration complete
- [x] No `Stmt::If`/`Stmt::While` anywhere in the repo; `cargo test` offline-green; clippy clean
- [ ] Live check (user-run): one example compiles and runs correctly against a real provider

### Phase 10: Turing-Complete Core -- Algebraic Data Types (SPEC "Turing-Complete Core" §2, confirmed 2026-07-17)

- [x] Task 29: `Ty::Adt`/`AdtDef`/`VariantDef`/`Ty::Box` -- schema, validation, prompt docs, struct migration
- [x] Task 30: ADT lowering -- tagged unions (non-recursive)
- [x] Task 31: `Box`/`Unbox` lowering (heap) + recursive ADT e2e -- the Turing-completeness proof

### Checkpoint L: Turing-Complete Core complete
- [x] No `StructDef`/`Ty::Struct` anywhere in the repo; all SPEC.md automatable acceptance criteria met
- [ ] Live check (user-run): plain-English recursive-data-structure input compiles and runs correctly

### Phase 11: Compilation configuration (post-MVP; SPEC "Compilation Configuration: `.env` support", confirmed 2026-07-17)

- [x] Task 32: `.env` support via `dotenvy` (cwd-only, non-overriding)

### Checkpoint M: `.env` support complete
- [x] Acceptance criteria met; `cargo test` offline-green; clippy clean
- [ ] Live check (user-run): `.env`-supplied credential works end-to-end; real shell env var overrides a conflicting `.env` value

### Phase 12: Provider Registry -- generic adapters + per-model capability resolution (post-MVP; SPEC "Provider Registry", confirmed 2026-07-17)

- [x] Task 34: `GenericFrontend` (OpenAI-compatible) + migrate `OpenAIFrontend`
- [x] Task 35: Add `AnthropicCompatible` branch + migrate `ClaudeFrontend`
- [x] Task 36: Extensibility proof -- test-only third `ProviderSpec`
- [x] Task 37: `effort_wire_shape` resolution + Claude's `ThinkingBudgetTokens` shape
- [x] Task 38: Gemini per-model effort capability resolution

### Checkpoint O: Provider Registry spec complete
- [x] Acceptance criteria met (one noted implementation deviation, see SPEC.md); `cargo test` offline-green; clippy clean
- [ ] Live check (user-run): legacy-Claude/Gemini-3 `--model`+`--effort` run hits the newly-resolved wire shape

### Phase 13: Unary operators -- negation and boolean `not` (post-MVP; SPEC "Unary Operators", confirmed 2026-07-17)

- [x] Task 39: `Expr::Unary` -- HIR schema, validation, lowering, fixture + e2e
- [x] Checkpoint P: backend complete
- [x] Task 40: `SYSTEM_PROMPT` update for `Expr::Unary`
- [~] Checkpoint Q: feature complete (offline criteria met; live check pending)

### Phase 14: Void function calls as statements (post-MVP; SPEC "Void Function Calls as Statements", confirmed 2026-07-17)

- [x] Task 41: Generalize `Stmt::Expr` validation + lowering for any `unit`-returning call
- [x] Checkpoint R: backend complete
- [x] Task 42: `SYSTEM_PROMPT` update for the generalized statement rule
- [x] Checkpoint S: feature complete

### Phase 15: Memory Control -- explicit `free`, ownership tracking, and RAII-style cleanup via `defer` (post-MVP; SPEC "Memory Control", confirmed 2026-07-17)

- [x] Task 43: Runtime safety net (header word) + `free` intrinsic (raw `Box` only)
- [x] Task 44: `Ty::Owned(Box<Ty>)` + move-check
- [x] Task 45: `Stmt::Defer`
- [x] Task 46: Growable-buffer composability proof
- [x] Checkpoint T: backend complete
- [x] Task 47: `SYSTEM_PROMPT` update for `free`/`Ty::Owned`/`defer`
- [~] Checkpoint U: feature complete (offline criteria met; live check pending)

### Phase 17: Agentic Frontend -- skeleton-then-body two-stage generation (post-MVP; SPEC "Agentic Frontend", confirmed 2026-07-18)

- [x] Task 50: `ModuleSkeleton` + `validate_skeleton_linkage`
- [x] Task 51: `Frontend` trait -- `compile_to_skeleton` + widened `compile_to_hir`
- [x] Task 52: `pipeline.rs` two-pass restructuring
- [x] Task 53: Real per-provider `compile_to_skeleton`
- [x] Task 54: `CachingFrontend` two-dimensional cache key
- [x] Checkpoint W: backend complete
- [x] Task 55: `SYSTEM_PROMPT` update for skeleton-then-body generation
- [~] Checkpoint X: feature complete (offline criteria met; live check pending)

## Task Details

---

## Task 1: Project scaffold + CLI argument surface

**Description:** Restructure the crate into the SPEC module layout and
implement the full clap argument surface (parsing only — stages behind it can
be `todo!` stubs wired to a `Pipeline` skeleton). Delete `src/ir.rs`. Add
deps: `serde`, `serde_json`, `thiserror`. Error enum + `Result` alias in place.

**Acceptance criteria:**
- [ ] `naturalc --help` shows `<INPUT>...`, `-o`, `-c`, `--emit=hir|llvm`, `-O0..-O3`, `-v` per SPEC
- [ ] Missing input file → clean diagnostic and nonzero exit (no panic)
- [ ] Crate compiles with the SPEC module skeleton (`cli`, `frontend`, `hir`, `lower`, `link`, `diag`)

**Verification:**
- [ ] `cargo build` succeeds; `cargo clippy -- -D warnings` clean
- [ ] Unit tests for arg parsing pass (`cargo test cli`)

**Dependencies:** None
**Files likely touched:** `Cargo.toml`, `src/main.rs`, `src/cli.rs`, module stubs
**Estimated scope:** M (3-5 files, mostly skeleton)

---

## Task 2: HIR v0 + fixture deserialization

**Description:** Define the minimal HIR in `src/hir.rs`: `Module` (name,
exports, imports, functions), `Function`, `Stmt`, `Expr`, `Ty` (i64, f64,
bool, str-literal-for-print, unit), and a `print` intrinsic call form. Serde
with `tag = "kind"`, `deny_unknown_fields`. Semantic check pass: every node
typed, names resolve, call arity matches. Fixture JSON files under
`tests/fixtures/`.

**Acceptance criteria:**
- [ ] Well-formed fixture (hello-world module) round-trips through serde
- [ ] Malformed fixtures (unknown field, missing `ty`, bad arity, unresolved name) each produce a distinct, readable error
- [ ] HIR structs contain no `Option<Ty>`

**Verification:**
- [ ] `cargo test hir` passes (good + ≥4 malformed fixtures)

**Dependencies:** Task 1
**Files likely touched:** `src/hir.rs`, `tests/fixtures/*.json`, `tests/hir_validate.rs`
**Estimated scope:** M

---

## Task 3: Lower "hello world" HIR to `.ll` and link a running binary

**Description:** The vertical proof of the whole back end. `src/lower.rs`
emits LLVM IR text for a module containing `main` with a `print` call
(lowered to libc `printf`/`puts`) and an integer return. `src/link.rs` writes
the `.ll` to a temp dir and invokes `clang <file>.ll -o <out>`; surfaces
clang's stderr on failure; detects missing clang with an actionable error.
Wire into the pipeline behind a hidden/dev path that accepts a HIR JSON file
directly (e.g. `--emit-from-hir <file>` or reading `.json` inputs) so the
back end is drivable without any LLM.

**Acceptance criteria:**
- [ ] Hello-world fixture HIR → executable that prints expected text, exit code 0
- [ ] Generated `.ll` is deterministic (byte-identical across runs) — snapshot test
- [ ] Missing `clang` produces a clear error, not a panic

**Verification:**
- [ ] `cargo test lower link` passes; integration test executes the binary and asserts stdout (skips gracefully if `clang` absent)

**Dependencies:** Task 2
**Files likely touched:** `src/lower.rs`, `src/link.rs`, `src/main.rs`, `tests/e2e_backend.rs`
**Estimated scope:** M

---

## Task 4: Expressions, variables, and typed lets

**Description:** HIR + lowering for integer/float/bool literals, `let`
bindings, assignment, arithmetic (`+ - * / %`), comparison, logical ops, and
printing integer/float values (printf format selection by type).

**Acceptance criteria:**
- [ ] Fixture computing and printing arithmetic results runs correctly
- [ ] Type-mismatched HIR (e.g. i64 + f64 without cast) rejected at semantic check, not at clang
- [ ] Division and modulo lower correctly for signed i64

**Verification:**
- [ ] `cargo test` passes; new lowering tests per op kind; run-and-assert-stdout integration test

**Dependencies:** Task 3
**Files likely touched:** `src/hir.rs`, `src/lower.rs`, fixtures, tests
**Estimated scope:** M

---

## Task 5: Control flow (if/else, while)

**Description:** If-based control flow per the architecture decision:
`If { cond, then, else }` and `While { cond, body }` statements; basic-block
generation with unique labels; early `return` inside blocks handled
(terminator correctness — no instructions after a block terminator).

**Acceptance criteria:**
- [ ] FizzBuzz-style fixture (loop + branches + prints) runs with correct output
- [ ] `return` inside an `if` inside a `while` produces valid LLVM IR (clang accepts, no unreachable-code errors)
- [ ] Non-bool condition type rejected at semantic check

**Verification:**
- [ ] `cargo test` passes; fizzbuzz integration test asserts full stdout

**Dependencies:** Task 4
**Files likely touched:** `src/hir.rs`, `src/lower.rs`, fixtures, tests
**Estimated scope:** M

---

## Task 6: Function definitions and calls within one module

**Description:** Multiple functions per module: typed params, return values,
recursion. Semantic checks: signature/arity/type agreement at call sites;
`main` required for executables.

**Acceptance criteria:**
- [ ] Fixture with a recursive function (e.g. fibonacci) prints correct results
- [ ] Call with wrong arg type/arity → semantic error naming the function
- [ ] Missing `main` → compile error at link stage (not clang gibberish)

**Verification:**
- [ ] `cargo test` passes; every HIR node kind now has ≥1 lowering test (Checkpoint B bar)

**Dependencies:** Task 5
**Files likely touched:** `src/hir.rs`, `src/lower.rs`, fixtures, tests
**Estimated scope:** M

---

## Task 7: Frontend trait, diagnostics model, validation + retry loop

**Description:** `src/frontend.rs`: `Frontend` trait returning
`FrontendOutput { hir: Module, diagnostics: Vec<Diagnostic> }`;
`MockFrontend` mapping input paths to fixture HIR. `src/diag.rs`:
`Diagnostic { severity: Warning|Error, message, file }`, rendered
cc-style (`file: warning: ...`). Pipeline policy: deserialization/semantic
failure → retry frontend up to 2 times → compile error; any Error diagnostic
→ no binary, exit ≠ 0; warnings print to stderr but compilation proceeds.

**Acceptance criteria:**
- [ ] Pipeline runs end-to-end with `MockFrontend` (input file → binary) in tests
- [ ] Frontend returning invalid HIR twice then valid HIR succeeds (retry works); three failures → compile error
- [ ] Error diagnostic → exit ≠ 0 and no output file; warning → binary still produced, warning on stderr

**Verification:**
- [ ] `cargo test frontend diag` passes offline

**Dependencies:** Task 6 (uses full HIR), Task 1 (pipeline)
**Files likely touched:** `src/frontend.rs`, `src/diag.rs`, `src/main.rs`, tests
**Estimated scope:** M

---

## Task 8: Claude API client (`ClaudeFrontend`)

**Description:** Raw-HTTP client per SPEC: `reqwest` (blocking) against
`POST https://api.anthropic.com/v1/messages`, headers `x-api-key` (from
`ANTHROPIC_API_KEY`), `anthropic-version: 2023-06-01`; model
`claude-opus-4-8`. Request asks for a single JSON object (HIR + diagnostics
envelope); response text extracted from the first `text` content block.
Handle: missing key (actionable error), 4xx/5xx (surface API error message),
`stop_reason == "max_tokens"` (treat as failure → retry path). Token usage
logged under `-v`. No API call paths reachable from `cargo test`.

**Acceptance criteria:**
- [ ] With `ANTHROPIC_API_KEY` unset, running the pipeline explains how to set it (no panic, no hang)
- [ ] Request/response types unit-tested against captured JSON fixtures (serialization shape, envelope extraction)
- [ ] HTTP layer mockable (base URL injectable) — error paths tested against a stub server or canned responses

**Verification:**
- [ ] `cargo test claude` passes offline; `cargo clippy` clean

**Dependencies:** Task 7
**Files likely touched:** `src/frontend.rs` (or `src/frontend/claude.rs`), `Cargo.toml` (+reqwest), tests
**Estimated scope:** M

---

## Task 8.5: Multi-provider frontend support

**Description:** Generalize the front end beyond Claude: `OpenAIFrontend`
(Chat Completions, JSON mode, `OPENAI_BASE_URL` override so the same client
covers OpenAI-compatible proxies) and `GeminiFrontend` (`generateContent`),
each following `ClaudeFrontend`'s shape exactly — a thin `compile_to_hir`
that sends the request, and a pure `handle_response(status, body_json, file)`
carrying all the actual logic (status handling, extracting the model's text,
parsing it as HIR), so every error path is unit-tested with canned JSON, no
live key needed. Add `--provider <claude|openai|gemini>` to the CLI
(`clap` `ValueEnum`); when omitted, auto-detect from whichever of
`ANTHROPIC_API_KEY` / `OPENAI_API_KEY` / `GEMINI_API_KEY` is set — zero or
more than one without an explicit `--provider` is a usage error naming the
ambiguity, not a silent pick. This exists because Task 9's live run needs
*a* working key in whatever environment it runs in, not specifically an
Anthropic one — inserted before Task 9 for that reason, not after.

**Acceptance criteria:**
- [ ] `OpenAIFrontend` and `GeminiFrontend` each pass an equivalent test suite to `ClaudeFrontend`'s (success, HTTP error, truncation/finish-reason failure, missing content, malformed HIR in the content, malformed body)
- [ ] `OPENAI_BASE_URL` is honored (a proxy fixture test, not just the default `api.openai.com`)
- [ ] Provider selection: explicit `--provider` always wins; auto-detect picks correctly when exactly one key is set; zero keys and 2+ keys (no `--provider`) both produce a clear usage error, not a silent default or a panic
- [ ] No live network call anywhere in `cargo test`

**Verification:**
- [ ] `cargo test` passes offline; `cargo clippy` clean

**Dependencies:** Task 8
**Files likely touched:** `src/frontend/openai.rs`, `src/frontend/gemini.rs`, `src/frontend/mod.rs` (provider selection), `src/cli.rs` (`--provider`), `src/main.rs`, tests
**Estimated scope:** M

---

## Task 9: Prompt design + `--emit=hir` + first live end-to-end run

**Description:** System prompt embedding the HIR contract: schema description
(generated or hand-written, kept adjacent to `hir.rs` with a test that they
stay in sync), typing rules ("always fully typed; infer with Rust-like
defaults"), diagnostics policy (warn on ambiguity, error on
logic-errors/incomprehensible input), few-shot example. Same prompt content
is shared across all three provider frontends (Task 8.5) — each just embeds
it as that provider's `system` field. Implement `--emit=hir` (pretty JSON to
stdout/`-o`). Write `examples/main.txt` (a small real program in plain
English). Run the live pipeline manually — using whichever provider the
environment is configured for via `--provider`/auto-detect — and iterate on
the prompt until it passes.

**Acceptance criteria:**
- [ ] `cargo run -- examples/main.txt -o main && ./main` produces correct output (live API, manual, any configured provider) -- **implementation done; requires a user-run live check (see note below), never run by the agent itself since it needs a real API key**
- [x] `cargo run -- examples/main.txt --emit=hir` prints valid, fully-typed HIR JSON -- implemented and offline-tested via the JSON dev-path (`emit_hir_prints_valid_pretty_printed_hir_json_to_stdout`); live-provider run still pending, same as above
- [ ] Gibberish input file → compile error diagnostic, exit ≠ 0; vague-but-comprehensible input → warning + working binary -- mechanism implemented (model replies with a `{diagnostics, hir}` envelope; error diagnostics gate the compile, warnings don't) and offline-tested with synthetic envelopes; the actual judgment call is the live model's, so this needs the same live check
- [x] Prompt/schema sync test passes offline (`prompt_mentions_every_hir_node_kind` in `src/frontend/prompt.rs`)

**Note on the live check:** the agent implementing this (an AI assistant with API access of its own) intentionally did not run the live end-to-end check itself, even once a key was available, because typing a raw API key into any tool call makes it part of the conversation transcript -- the same exposure problem as pasting it in chat. The user runs this themselves, outside the assistant's tool calls: `naturalc examples/main.txt -o main --api-key <key>` (or with the key in `ANTHROPIC_API_KEY`/`OPENAI_API_KEY`/`GEMINI_API_KEY`) and `./main`, then `naturalc examples/main.txt --emit=hir`, then a quick gibberish-input and vague-input check by hand. Report back whether the prompt needs iteration.

**Verification:**
- [ ] Manual live run recorded in PR/commit message; `cargo test` still offline-green

**Dependencies:** Task 8.5
**Files likely touched:** `src/frontend/prompt.rs` (or embedded const), `src/main.rs`, `examples/main.txt`, tests
**Estimated scope:** M

---

## Task 10: Multi-module compilation and symbol linkage

**Description:** Multiple input files = one module each. HIR `exports` /
`imports` declared per module; deterministic resolver checks every import has
exactly one exporter (duplicate/missing → compile error). Lowering emits
`declare` for imports, external linkage for exports. Each module → own `.ll`;
single `clang` invocation links all. Front end told each file's role via
prompt context (module name); linkage is never LLM-resolved (SPEC boundary).

*Implementation note:* removed the unused `Function.exported: bool` field
(dead since Task 2 -- nothing ever read it) in favor of `Module.exports:
Vec<String>` as the single source of truth for a function's external
visibility. A function not named in `exports` (and not `main`, which is
always externally linked regardless) now lowers with `internal` linkage, so
a same-named private helper in two different modules can never collide at
link time.

**Acceptance criteria:**
- [x] Two-fixture-module program (main calls helper from other module) compiles and runs correctly
- [x] Missing import → compile error naming symbol + module; duplicate export → compile error
- [x] Live two-file example (`examples/multi/`) works end-to-end (manual) -- `examples/multi/add_one/{main,helper}.md` and `examples/multi/geometry/{main,shapes}.md` (2026-07-17) exist to run this against.
  - **Live-run finding (user, 2026-07-17), acted on:** the first live run of `examples/multi/geometry/{main,shapes}.md` against Gemini failed with `` `main` is defined in more than one module (main, main); an executable needs exactly one `` -- `shapes.md` (a pure helper file, two exported functions, no described entry-point behavior) got a *spurious* `main` function synthesized into its HIR anyway. Root cause: `SYSTEM_PROMPT`'s old wording -- `` Every program needs a "main" function with "ret_ty": "i64"... `` -- was unconditional, with no carve-out for a file that's compiled independently (no visibility into peer files, confirmed via `pipeline.rs`/`gemini.rs`: `file` is used only for diagnostic attribution, never injected into the prompt) and describes only reusable functions, not top-level program behavior. This is exactly the class of gap called out as the project's top risk (prompt engineering, not compiler mechanics) -- fixed by rewording that sentence to require a `main` only when *this specific input* describes what the program does when run, and adding `Module`'s `"name"` guidance to stop the model defaulting every file's module name to `"main"` too (cosmetic, not the failure's cause, but confusing in diagnostics). Also hardened the two `examples/multi/*/shapes.md`/`helper.md` files themselves with an explicit "this file is a helper module... no `main` function" line, since prompt-following isn't guaranteed and the fix is free.
  - **Confirmed (user, 2026-07-17):** second live run against Gemini (`gemini-2.5-flash`) succeeded end-to-end -- `naturalc examples/multi/geometry/{main,shapes}.md -o geometry && ./geometry` printed `28.274310` (circle area, r=3) and `20.000000` (rectangle area, 4x5), both correct.

**Verification:**
- [x] Deterministic linkage: `cargo test` passes offline (fixture-driven: `hir::validate_linkage`, `pipeline::compile_modules`, and a real two-module clang link+run)
- [x] Live two-file example -- confirmed 2026-07-17 (see note above)

**Dependencies:** Task 6 (functions) -- NOT actually blocked on Task 9 except for the one live-example bullet above; see note
**Files likely touched:** `src/hir.rs`, `src/link.rs`, `src/lower.rs`, `src/main.rs`, `src/pipeline.rs`, fixtures
**Estimated scope:** M

---

## Task 11: CLI completeness: `-c`, `--emit=llvm`, `-O` levels, `-v`

**Description:** Finish the cc/rustc surface: `-c` → `clang -c` per module
(object files, no link); `--emit=llvm` → dump `.ll`; `-O0..-O3` →
pass-through to clang; `-v` → stage timings + token usage; default output
`a.out`. Exit codes: 0 success, 1 compile error, 2 usage error.

**Acceptance criteria:**
- [x] `-c` produces `.o` files and no executable; they link manually with `clang *.o`
- [x] `--emit=llvm` output is accepted by `clang` standalone
- [x] `-O2` measurably applies (optimized `.ll`→binary differs from `-O0`, e.g. size/inspect) and binary still correct

**Verification:**
- [x] `cargo test cli_flags` passes; manual matrix run over an example

**Dependencies:** Task 10
**Files likely touched:** `src/cli.rs`, `src/link.rs`, `src/main.rs`, tests
**Estimated scope:** S

---

## Task 12: Examples, README, smoke script

**Description:** Flesh out `examples/` (hello, fizzbuzz-ish, multi-module,
one deliberately-vague input showing a warning); rewrite `readme.md` with
install/use/pipeline diagram; add `scripts/smoke.sh` that runs the live
end-to-end matrix (gated on `ANTHROPIC_API_KEY`), asserting outputs — the
manual Checkpoint D gate.

**Acceptance criteria:**
- [ ] `scripts/smoke.sh` passes against the live API
- [ ] README quickstart works verbatim on a fresh checkout (given clang + API key)
- [ ] All SPEC.md success criteria verified and checked off

**Verification:**
- [ ] `cargo test` + `cargo clippy` green; smoke script run recorded

**Dependencies:** Task 11
**Files likely touched:** `examples/*`, `readme.md`, `scripts/smoke.sh`
**Estimated scope:** S

---

## Task 13: `CachingFrontend` decorator + on-disk cache entries

**Description:** New `src/frontend/cache.rs`: a `CachingFrontend` that wraps
any inner `Frontend` (concretely `Box<dyn Frontend>` from `build_frontend`)
and implements `Frontend` itself, so `pipeline.rs` never learns caching
exists. On `compile_to_hir`: compute the key, try the cache, on miss call the
inner frontend and write the entry. Key = `DefaultHasher` over (source text,
`SYSTEM_PROMPT`, a `CACHE_FORMAT_VERSION` const) — deliberately excludes
provider/model per SPEC, and takes the prompt as a *parameter* of the key
function (pure, testable with arbitrary prompt strings, no need to actually
edit the real constant in a test). Entries live at
`<cache_dir>/<hex-hash>.json` where `cache_dir` is a constructor argument
(prod: `.naturalc/cache/`; tests: per-test temp dirs, never shared).

Implementation notes discovered while planning, so they don't surprise mid-task:
- `Diagnostic` (diag.rs) has no serde derives; the cache entry format defines
  its own serializable representation, reusing the envelope's
  `"warning"`/`"error"` severity strings from `prompt.rs` rather than adding
  serde to `diag.rs` (keeps the "ask first: non-backward-compatible schema
  changes" boundary untouched).
- Entry stores `hir` + `diagnostics` only, never `usage` — a hit reports
  `usage: None`, which `-v` already renders as "n/a (no live LLM call)".
- A `FrontendOutput` carrying *error* diagnostics is still a successful
  frontend call and is cached (deterministic; repeated compiles of gibberish
  don't re-spend tokens; `--no-cache` forces a fresh judgment). Only
  `FrontendError` failures are never written.
- Every cache read re-parses through `hir::parse_module`'s validation path —
  a corrupt/tampered/stale-format entry is treated as a miss (delete or
  ignore, call the inner frontend), never an error and never trusted blindly.

**Acceptance criteria:**
- [x] Same source compiled twice through `CachingFrontend` → exactly one call
      on a call-counting inner `Frontend` (offline test)
- [x] Different prompt string (simulating a `SYSTEM_PROMPT` edit) → key
      changes → second call happens
- [x] Two `CachingFrontend`s over *different* inner frontends sharing one
      cache dir → second one hits (proves provider-agnostic key)
- [x] Corrupt entry file on disk → treated as a miss, inner frontend called,
      no panic/error
- [x] Cache write after an inner `FrontendError` never happens

**Verification:**
- [x] `cargo test` passes offline (each test its own temp cache dir);
      `cargo clippy -- -D warnings` clean

**Dependencies:** Task 9 (SYSTEM_PROMPT + envelope exist; done)
**Files likely touched:** `src/frontend/cache.rs` (new), `src/frontend/mod.rs`
**Estimated scope:** M

---

## Task 14: CLI wiring — `--no-cache`, `main.rs` integration, `-v` reporting

**Description:** Add `--no-cache` to `cli.rs` (and to the hand-written `Debug
for Args` impl — easy to forget). In `main.rs`, wrap the provider frontend
from `build_frontend` in `CachingFrontend::new(inner, ".naturalc/cache")`
unless `--no-cache` was passed. The JSON dev-path (`HirJsonFrontend`) is
*never* wrapped — there's no LLM call to save. Under `-v`, log
`naturalc: cache hit (<file>)` / `cache miss (<file>)` per input alongside
existing stage timings (mechanism: `CachingFrontend` records hit/miss per
file; `main.rs` reads it after the pipeline runs — an interior-mutability
`Cell`/`RefCell` log like `MockFrontend`'s `call_count`, since
`compile_to_hir` takes `&self`).

**Acceptance criteria:**
- [x] `--no-cache` parses; with it, the frontend is always called even with a
      matching entry on disk -- **implementation note:** rather than adding a
      bypass mode to `CachingFrontend` itself, `main.rs` extracts a pure
      `should_use_cache(args: &Args) -> bool` policy function (same pattern
      as `select_provider_from`) and simply never constructs a
      `CachingFrontend` when `--no-cache` is set; the policy decision is
      unit-tested directly, offline
- [x] `naturalc <input>.json ...` (dev path) never creates `.naturalc/`
      (`the_dev_path_never_creates_a_naturalc_cache_directory` in
      `tests/cli_flags.rs`)
- [x] `-v` output includes hit/miss per input file (`report_cache_outcomes`
      in `main.rs`, driven by a new `Frontend::cache_outcome` default
      method so `-v` can query any `&dyn Frontend` uniformly)
- [x] `Debug for Args` covers `no_cache`; `--api-key` stays redacted

**Verification:**
- [x] `cargo test` + `cargo clippy` green offline
- [ ] Checkpoint E live check (user-run): identical compile twice with `-v`,
      second reports `cache hit`, token usage "n/a"

**Dependencies:** Task 13
**Files likely touched:** `src/cli.rs`, `src/main.rs`, `src/frontend/cache.rs`, `tests/cli_flags.rs`
**Estimated scope:** S

---

## Task 15: Diagnostics with source spans — `line: Option<u32>`

**Description:** Add an optional, best-effort 1-indexed line number to
diagnostics, per SPEC §"1. Diagnostics with source spans". `Diagnostic`
gains `line: Option<u32>`; `Display` renders `file:line: severity: message`
when present, today's `file: severity: message` when not. The envelope's
`EnvelopeDiagnostic` gains `#[serde(default)] line`, and `SYSTEM_PROMPT`
tells the model to include `"line"` only when it can actually point at a
spot (omit rather than guess). Deterministic `link`-file diagnostics are
never constructed with a line.

*Planning discovery — the SPEC's "none of the four touch `cache.rs`" claim
is slightly wrong for this one:* `CachedDiagnostic` in `src/frontend/cache.rs`
stores `{severity, message}` and re-attributes `file` on read; without a
`line` field, a cache hit would silently drop the line a live call produced.
Give `CachedDiagnostic` an optional `line` too (`#[serde(default)]`, so
every existing on-disk entry still parses — no `CACHE_FORMAT_VERSION` bump
needed, since old entries just read back as `line: None`, which is exactly
what they were written with).

**Acceptance criteria:**
- [x] `Diagnostic::warning`/`::error` keep today's signatures (line-less);
      new `warning_with_line`/`error_with_line` (or equivalent) construct
      the rest — every existing call site compiles unchanged
- [x] `Display`: both formats exact (unit tests for each); envelope replies
      with and without `"line"` both parse; all existing envelope tests pass
      unmodified
- [x] Cache round-trip preserves `line`; a pre-existing entry without one
      reads back as `None` (test writes an old-shape entry by hand)
- [x] `SYSTEM_PROMPT` mentions `"line"` with the omit-rather-than-guess
      instruction; at least one few-shot diagnostic example carries a line

**Verification:**
- [x] `cargo test` offline-green; `cargo clippy -- -D warnings` clean

**Dependencies:** None
**Files likely touched:** `src/diag.rs`, `src/frontend/prompt.rs`, `src/frontend/cache.rs`
**Estimated scope:** S

---

## Task 16: String operations — `BinOp::Concat` + `to_str`, print-only

**Description:** Per SPEC §"2. String operations": `BinOp::Concat`
(`(str, str) -> str`) and a `to_str` intrinsic (`i64|f64|bool -> str`,
recognized like `PRINT_INTRINSIC`, no import needed), both restricted to
print-argument position. Validation (not lowering) rejects `Concat`/`to_str`
anywhere else — a stricter stance than the existing string-literal
restriction, which today surfaces at lowering time (`lower.rs`: "string
literals may only appear as the argument to `print`"); this task adds the
position check in `hir::validate` where it belongs. Lowering flattens the
`print` argument's concat tree left-to-right into one `printf` call per
leaf: `str_lit` leaves use the existing string-global machinery, `to_str(i64)`
→ `%lld`, `to_str(f64)` → `%f`. `to_str(bool)` has no printf format —
lower it as a compare-and-branch selecting between two string globals
(`"true"`/`"false"`), same basic-block discipline as `if` lowering.

*Prompt-sync note:* `bin_op_kind_name` in `prompt.rs` has a no-wildcard
match — adding `BinOp::Concat` fails compilation until the prompt text and
that match are updated together. That's the forcing function working as
designed; update both in this task.

**Acceptance criteria:**
- [x] `Concat` type-checks `(str, str) -> str`; other operand types rejected
      with the existing mismatch error shape; `to_str` arity/argument-type
      checked like `print` is today
- [x] `Concat`/`to_str` outside a `print` argument (in `let`, `assign`,
      `return`, non-print call arg) → semantic error at validation naming
      the restriction — covered per position by malformed fixtures
- [x] `print("Sum: " concat to_str(x) concat "\n")`-shaped fixture compiles,
      links, runs, prints exactly `Sum: <value>\n` (offline e2e); a
      `to_str(bool)` fixture prints `true`/`false` -- combined into one
      `string_ops.json` fixture, live-verified stdout `Sum: 15\ntrue\nfalse\n`
- [x] No `malloc` anywhere in emitted IR (assert on the `.ll` text)
- [x] `SYSTEM_PROMPT`: new operator + intrinsic documented, print-only
      restriction stated, few-shot example added; prompt sync tests updated

**Verification:**
- [x] `cargo test` offline-green (unit + e2e); clippy clean

**Dependencies:** None (independent of Task 15)
**Files likely touched:** `src/hir.rs`, `src/lower.rs`, `src/frontend/prompt.rs`, `tests/fixtures/*`, `tests/e2e_backend.rs`
**Estimated scope:** M

---

## Task 17: Arrays — HIR schema + validation

**Description:** Per SPEC §"3. Arrays", the schema half: `Ty::Array { elem:
Box<Ty>, len: u32 }`, `Expr::ArrayLit { elements, ty }` (element count must
equal the declared `len`, every element's type must equal `elem`),
`Expr::Index { array, index, ty }` (`index` is `i64`, `ty` equals the
array's `elem`). Compile-time-constant out-of-range index (`int_lit`
outside `[0, len)`) is a semantic error at validation. No indexed
assignment exists — `Stmt::Assign` still targets a plain name only, so
there is nothing to reject; it's absent by construction.

*Schema note:* `Ty` is currently `Clone, Copy` — `Ty::Array(Box<Ty>, …)`
ends `Copy` (and `Copy` on `Param`/signature tables that hold `Ty` by
value). Expect a mechanical ripple through `hir.rs`/`lower.rs`
(`function_sigs`, `ExportSig`, `Import.params`) replacing copies with
clones. Do it in this task so Task 18 starts from a compiling baseline.
`ty_kind_name` in `prompt.rs` is also a no-wildcard match on `Ty` — the
prompt text/sync test must be updated here, not deferred to Task 18.

**Acceptance criteria:**
- [x] Well-formed array fixture (literal, indexed reads in a loop) parses
      and validates; `serde` round-trips `Ty::Array` (JSON shape documented
      in the prompt schema text)
- [x] Malformed fixtures each rejected with a distinct semantic error:
      wrong element count, mismatched element type, non-`i64` index,
      indexing a non-array, literal index out of range
- [x] `SYSTEM_PROMPT` documents the array type/literal/index JSON shape with
      a few-shot example; prompt sync tests cover the new `Ty`/`Expr` variants
- [x] Lowering explicitly returns `Unsupported` (not a panic) for array
      nodes in this task — the backend half is Task 18

**Verification:**
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** None (Tasks 15/16 independent)
**Files likely touched:** `src/hir.rs`, `src/frontend/prompt.rs`, `src/lower.rs` (Copy-ripple + `Unsupported` stubs), `tests/fixtures/*`, `tests/hir_validate.rs`
**Estimated scope:** M

---

## Task 18: Arrays — lowering + runtime bounds trap

**Description:** The backend half of SPEC §"3. Arrays": `ArrayLit` lowers
to a stack `alloca [N x T]` plus per-element `getelementptr`/`store`;
`Index` lowers to bounds check → `getelementptr`/`load`. The bounds check
is compare-and-branch: index `< 0 || >= len` branches to a trap block that
calls libc `abort()` (declare it like `printf` is declared today), else
falls through to the load. Same `%tN` register / labeled-block conventions
as `if`/`while` lowering.

**Acceptance criteria:**
- [x] Array fixture (build a fixed list, loop-and-print via `Index`)
      compiles, links, runs, prints the expected elements (offline e2e,
      clang-gated like the rest of `tests/e2e_backend.rs`)
- [x] Runtime-computed out-of-range index → process aborts with nonzero
      exit and prints nothing past the trap (integration test asserts exit
      status ≠ 0) -- **implementation note:** `abort()` raises `SIGABRT`, a
      signal kill with no exit code, so the test checks `status.success()`
      directly rather than `.code() != 0` (which would panic on a
      signal-terminated process); `e2e_backend.rs`'s shared helper was split
      into `compile_fixture()` + `compile_and_run()` to support this
- [x] Emitted `.ll` contains `alloca` for the array and no `malloc`
      (assert on IR text)
- [x] Every new node kind has a lowering unit test (Checkpoint B invariant)

**Verification:**
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Task 17
**Files likely touched:** `src/lower.rs`, `tests/e2e_backend.rs`, `tests/fixtures/*`
**Estimated scope:** M

---

## Task 19: Structs — HIR schema + validation

> **Superseded 2026-07-17** by Task 29 (`Ty::Adt`/`AdtDef` schema) /
> Task 30 (ADT lowering) — see SPEC.md's "Turing-Complete Core" §2. Kept
> below only as a historical design record; already removed from the
> codebase.

**Description:** Per SPEC §"4. Structs", the schema half:
`Module.structs: Vec<StructDef>` (`#[serde(default)]` — every existing
fixture parses unchanged), `StructDef { name, fields: Vec<Param> }`,
`Ty::Struct(String)` resolving to a same-module `StructDef`,
`Expr::StructLit { name, fields, ty }` (every declared field exactly once,
types matching — missing/extra/mistyped each named in the error),
`Expr::FieldAccess { base, field, ty }`. Self-referential `StructDef`
(direct or transitive) is a semantic error — detect via a visited-set walk
over field types, not unbounded recursion. No field assignment exists in
the schema (same by-construction stance as arrays' indexed assignment).
Since Task 17 landed first, `Ty::Array` is a legal field type; include one
fixture proving it.

**Acceptance criteria:**
- [x] Well-formed struct fixture (def, literal, field reads, struct-typed
      param + return, whole-value reassign, one array-typed field) parses
      and validates; modules without `"structs"` still parse
- [x] Malformed fixtures each rejected with a distinct error naming the
      offender: unresolved `Ty::Struct` name, missing field, extra field,
      mistyped field, unknown field access, direct self-reference,
      transitive (A→B→A) self-reference
- [x] `SYSTEM_PROMPT` documents struct def/literal/field-access JSON shape
      with a few-shot example; prompt sync tests cover the new variants
- [x] Lowering returns `Unsupported` (not a panic) for struct nodes — the
      backend half is Task 20

**Verification:**
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Task 17 (array-typed fields; also inherits the
non-`Copy` `Ty` ripple already done there)
**Files likely touched:** `src/hir.rs`, `src/frontend/prompt.rs`, `src/lower.rs` (stubs), `tests/fixtures/*`, `tests/hir_validate.rs`
**Estimated scope:** M

---

## Task 20: Structs — lowering + e2e

> **Superseded 2026-07-17** by Task 29 (`Ty::Adt`/`AdtDef` schema) /
> Task 30 (ADT lowering) — see SPEC.md's "Turing-Complete Core" §2. Kept
> below only as a historical design record; already removed from the
> codebase.

**Description:** The backend half of SPEC §"4. Structs": one named LLVM
struct type (`%struct.Name = type { ... }`) per `StructDef`; `StructLit`
lowers to `alloca` + per-field `getelementptr`/`store`; `FieldAccess` to
`getelementptr` + `load`; struct-typed params/returns pass by value
(LLVM first-class aggregate values are fine at these sizes — revisit only
if it constrains optimization). No heap allocation.

**Acceptance criteria:**
- [x] Struct fixture (construct, pass to a function, return one, read
      fields, print derived values) compiles, links, runs, prints expected
      output (offline e2e, clang-gated)
- [x] A struct containing an array-typed field lowers and runs correctly
      (composition with Task 18)
- [x] Emitted `.ll` contains the named struct type and no `malloc`
- [x] Every new node kind has a lowering unit test; lowering the same
      module twice is still byte-identical (existing determinism test
      extended to a struct fixture)

**Verification:**
- [x] `cargo test` offline-green; clippy clean; Checkpoint H review

**Dependencies:** Task 19 (and Task 18 for the array-field e2e criterion)
**Files likely touched:** `src/lower.rs`, `tests/e2e_backend.rs`, `tests/fixtures/*`
**Estimated scope:** M

---

## Task 21: `--model` override + Claude parity

**Description:** Per SPEC §"Model Selection & Reasoning Effort" §1. Add
`#[arg(long = "model")] pub model: Option<String>` to `Args` (`cli.rs`),
same shape as `api_key` but no redaction needed (a model name isn't a
secret). Rename `claude.rs`'s hardcoded `const MODEL` to `const
DEFAULT_MODEL` (matching `gemini.rs`/`openai.rs`'s existing naming); give
`ClaudeFrontend` a `model: String` field and a `from_config(api_key,
model)` constructor mirroring `GeminiFrontend::from_config`
(`src/frontend/gemini.rs:39`) exactly, with `from_env` reading
`CLAUDE_MODEL` the way `gemini.rs:35` reads `GEMINI_MODEL`; `MessagesRequest
.model` uses `&self.model` instead of the const. Thread a `model:
Option<String>` parameter through `build_frontend` (`frontend/mod.rs`) into
all three providers' `from_env` calls; `main.rs` passes `args.model.clone()`
through at the existing `frontend::build_frontend(provider,
args.api_key.clone())` call site (`src/main.rs:28`). Precedence: `--model`
flag > provider's env var > provider's `DEFAULT_MODEL`, matching
`--api-key`'s existing precedence.

**Acceptance criteria:**
- [x] `--model` overrides the default for all three providers
- [x] `CLAUDE_MODEL` env var works the same way `GEMINI_MODEL`/`OPENAI_MODEL`
      already do (unit test mirroring `gemini.rs`'s
      `model_override_is_honored`)
- [x] `--model` flag takes precedence over the provider's env var (by
      construction, `explicit_model.or_else(env)`, same pattern as the
      existing `--api-key` precedence, which likewise has no
      env-mutation test to avoid cross-test races)
- [x] An invalid model name is not validated locally — it surfaces as
      whatever error the provider's live API returns (no new local check)

**Verification:**
- [x] `cargo test` offline-green; clippy clean; no live API key needed

**Dependencies:** none.
**Files likely touched:** `src/cli.rs`, `src/main.rs`, `src/frontend/mod.rs`, `src/frontend/claude.rs`
**Estimated scope:** S

---

## Task 22: `--list-models` (static, live-shaped signature)

**Description:** Per SPEC §"Model Selection & Reasoning Effort" §2. New
`ModelInfo { name: &'static str, description: &'static str }` plus a
per-provider function returning `Result<Vec<ModelInfo>, FrontendError>` —
infallible body today (wraps that provider's `DEFAULT_MODEL` in a one-entry
`Vec`), but the fallible signature and the fact it's callable without an API
key are what let a later live (network-backed) version replace the body
without touching call sites. New `--list-models` flag on `Args`;
`Args::inputs` becomes `required_unless_present = "list_models"` (currently
unconditionally `required = true`). `main.rs` checks `args.list_models`
before touching `args.inputs`, prints one line per model (`<provider>:
<name> — <description>`, claude/openai/gemini order, filtered to
`--provider` if given), and exits 0 without compiling anything.

**Acceptance criteria:**
- [x] `--list-models` runs with no API key set and no `<INPUT>` given, exits 0
- [x] `--list-models --provider gemini` prints only Gemini's model(s)
- [x] `--list-models` with no `--provider` prints all three, in
      claude/openai/gemini order
- [x] Every provider's listing function returns `Result<Vec<ModelInfo>,
      FrontendError>` (checked by the function signature)
- [x] Omitting `<INPUT>` without `--list-models` still errors exactly as
      today (regression test on `cli.rs`'s existing
      `missing_input_file_is_rejected`, unchanged and still passing)

**Verification:**
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Task 21 (relies on `DEFAULT_MODEL` naming being
consistent across all three providers).
**Files likely touched:** `src/cli.rs`, `src/main.rs`, `src/frontend/mod.rs`
**Estimated scope:** S

---

## Task 22.5: Resolve `--effort` per-provider wire mapping (research only)

**Description:** Resolves SPEC Open Question 4. Fetch each provider's
*current* official API reference — not from memory, since model knowledge
cutoffs predate "current" by construction — for: Claude's Messages API
extended-thinking/effort-equivalent parameter (today hardcoded
`thinking: {"kind": "adaptive"}` in `src/frontend/claude.rs`), OpenAI's
Chat Completions `reasoning_effort` parameter and which models accept it,
and Gemini's `generateContent` thinking-budget config field name and value
shape. Record the three concrete field names/value shapes and the chosen
`--effort` default (must not silently change Claude's currently-observed
`"adaptive"` behavior unless explicitly decided) as an update to SPEC.md's
Open Question 4, marking it resolved with a date — mirroring how Open
Questions 1 and 5 were closed. No code changes in this task; output is a
SPEC.md diff only.

**Acceptance criteria:**
- [x] SPEC.md Open Question 4 updated with resolved wire-format details for
      all three providers, sourced from fetched docs (URLs/dates noted),
      and the default `--effort` value decided
- [x] Explicitly confirms whether Claude's default should change from
      today's hardcoded `"adaptive"` or stay as the `--effort` default

**Verification:**
- [x] No test — this is a research/decision task. Human should skim the
      cited doc sources before Task 23 proceeds.

**Dependencies:** none.
**Files likely touched:** `SPEC.md`
**Estimated scope:** XS

---

## Task 23: `--effort` reasoning-effort flag

**Description:** Per SPEC §"Model Selection & Reasoning Effort" §3, once
Task 22.5 has resolved the per-provider wire mapping: new
`--effort <low|medium|high>` `value_enum` on `Args`, threaded into all
three request builders; a provider with no effort-equivalent knob silently
ignores it rather than erroring.

**Acceptance criteria:**
- [x] `--effort` is parsed and threaded into all three providers' request
      construction
- [x] Claude's existing `"adaptive"` behavior is preserved unless the
      resolved open question explicitly changes it (unaffected: `--effort`
      adds a separate `output_config.effort` field, never touching the
      existing `thinking` config)
- [x] A provider without an effort-equivalent knob accepts `--effort`
      without error and without sending a meaningless parameter (moot for
      all three current providers -- each has a mapping; the `Option`-based
      wiring means a future provider lacking one would simply never set
      its field)

**Verification:**
- [x] `cargo test` offline-green (241 tests); clippy clean; no live API key needed

**Dependencies:** Task 22.5.
**Files likely touched:** `src/cli.rs`, `src/frontend/{mod,claude,openai,gemini}.rs`, `src/main.rs`
**Estimated scope:** M

---

## Task 24: `exit(code)` intrinsic

**Description:** Surfaced 2026-07-16 investigating Task 25 below:
`examples/calculator.md`'s `divide` has "if op2 is 0, print message and
exit program with code 1" inside a non-`main` function, but there is no
`exit()`-from-anywhere intrinsic today — only `main`'s own `return` value
sets the process exit code. A new built-in intrinsic, `exit(code: i64) ->
unit`, callable from any function, mirrors `print`/`to_str`'s existing
"callable without an `imports` entry" pattern in `src/hir.rs`
(`PRINT_INTRINSIC`, `TO_STR_INTRINSIC`; add `EXIT_INTRINSIC = "exit"`
alongside them). Validation follows `print`'s exact shape in
`validate_expr`'s `Expr::Call` arm: arity 1, arg type `i64`, call type
`unit` — no new restriction on *where* it may appear.

Lowering is the one genuinely new piece: unlike `print`, a call to `exit`
**terminates the current basic block** — it must behave like `return` for
`lower_stmts`'s "did this block already terminate" tracking (around line
243-293), not fall through to the next statement. Concretely: declare
`declare void @exit(i32) noreturn` next to the existing `@abort()`
declaration; extend `lower_print_call` (or the `Stmt::Expr` dispatch that
calls it) to recognize `callee == EXIT_INTRINSIC`, truncate the `i64` arg
to `i32` (same `trunc i64 ... to i32` idiom `lower_return` already uses
for `main`'s own return value), emit `call void @exit(i32 <code>)` +
`unreachable` (same pair already used for the array-bounds trap at
`src/lower.rs:664-665`), and propagate `true` up through `lower_stmts`
exactly like `Stmt::Return` does at line 259.

**Acceptance criteria:**
- [ ] `exit(<i64 expr>)` validates: exactly 1 arg, must be `i64`, call type
      `unit`; wrong arity/type produces the same error shape as
      `print`/`to_str`'s existing checks
- [ ] Lowering emits `call void @exit(i32 <truncated code>)` +
      `unreachable`; no `ret` is emitted after it in that block
- [ ] A statement after `exit(...)` in the same block (dead code) is never
      lowered — same existing (unchecked) behavior as code after `return`
- [ ] `if <cond> { exit(1) }` followed by more statements in the
      *containing* block still lowers those later statements normally —
      the pattern `calculator.md`'s `divide` needs
- [ ] e2e fixture: a function calls `exit(2)` before its own `return`;
      compiled binary's exit code is `2`, nothing after the call printed
- [ ] `SYSTEM_PROMPT` documents `exit(code)` with a few-shot example (the
      divide-by-zero pattern itself)

**Verification:**
- [ ] `cargo test` offline-green; clippy clean
- [ ] New e2e test in `tests/e2e_backend.rs` (exit-code assertion, plus
      assert stdout stops before the point of no return)

**Dependencies:** None.
**Files likely touched:** `src/hir.rs`, `src/lower.rs`,
`src/frontend/prompt.rs`, `tests/fixtures/*`, `tests/e2e_backend.rs`,
`tests/hir_validate.rs`
**Estimated scope:** S

---

## Task 25: CLI arguments to `main` — happy path

**Description:** Per SPEC §"Post-MVP Language Features" §5 — surfaced
2026-07-16 by `examples/calculator.md` (`main(operation: string, operand1:
integer, operand2: integer)`), which fails today at lowering with `` `main`
may not take parameters ``. `main`'s declared params are already valid
HIR/JSON today (`hir::validate` never singles out `main`); this task
populates them from the real compiled binary's own `argv`, assuming
well-formed input — malformed input (wrong count, bad numeric string) is
Task 26, not this one.

In `lower_function`, when `is_entry && !function.params.is_empty()`, stop
erroring. Instead of the ordinary `define i32 @main(<typed %arg.N
params>)` header every other function gets, emit the real C entry point
`define i32 @main(i32 %argc, ptr %argv)`, and replace the existing
"materialize each param from `%arg.<name>`" prologue loop (lines 174-184)
with an argv-reading one for this one function only: for each declared
param at position `i` (0-indexed; real args start at `argv[1]`, `argv[0]`
is the program name), `getelementptr ptr, ptr %argv, i64 <i+1>` then `load
ptr` to get that argument's C-string pointer, then per declared type:
`str` uses the loaded pointer directly (already the right representation
per `map_ty`'s `Ty::Str -> "ptr"`); `i64` via `declare i64 @strtoll(ptr,
ptr, i32)` with a null `endptr` for this task (parse-failure detection is
Task 26); `f64` via `declare double @strtod(ptr, ptr)`, same null-`endptr`
deferral. `bool` (and any non-scalar type) is **out of scope** —
`hir::validate` rejects a `bool`/`array`/`struct`-typed `main` param with
a clear semantic error naming the restriction (no established CLI
convention for these yet). `naturalc`'s own CLI surface (`src/cli.rs`) is
completely untouched — this is only about the *compiled program's* `argv`.

**Acceptance criteria:**
- [ ] `main` with one or more `i64`/`f64`/`str` params lowers successfully
- [ ] `main` with a `bool` (or array/struct) param is a clear semantic
      error at HIR validation, naming the restriction — not a lowering
      panic
- [ ] Linked binary's real `main(argc, argv)` populates the params from
      `argv[1..]` in declaration order, correct type conversion per param
- [ ] e2e fixture: a `main(name: string, count: integer)` that prints both
      back; compiled and run with real `argv` (via `std::process::Command`
      in the test, extending the existing `compile_and_run` harness in
      `tests/e2e_backend.rs`), producing the expected output
- [ ] `SYSTEM_PROMPT` documents that `main` may declare CLI-sourced params,
      with a few-shot example

**Verification:**
- [ ] `cargo test` offline-green; clippy clean
- [ ] New e2e test passing real `argv` to the compiled binary and
      asserting on stdout

**Dependencies:** None (independent of Task 24 — the happy path never
calls `exit`). String-comparison prerequisite (`str` as a general,
comparable value outside `print`) already shipped, ahead of this task, to
unblock `calculator.md`'s string-routing logic.
**Files likely touched:** `src/hir.rs`, `src/lower.rs`,
`src/frontend/prompt.rs`, `tests/fixtures/*`, `tests/e2e_backend.rs`
**Estimated scope:** M

---

## Task 26: `main` CLI arguments — validation errors

**Description:** Per SPEC Open Question 5 (resolved 2026-07-16): on a
wrong `argc` or a failed `integer`/`float` parse, print a message to
stderr and call `exit(1)` (Task 24) — not `abort()`, since this is
ordinary, expected input validation, not an internal invariant violation,
matching `calculator.md`'s own divide-by-zero idiom. Builds directly on
Task 25's argv-reading prologue.

Wrong arg count: compare `%argc` against the compile-time-known `1 +
<declared param count>` up front, before reading any `argv` entry (avoids
any out-of-bounds `argv` read on a short count); on mismatch, print an
error naming expected vs. actual counts, then `exit(1)`. Failed numeric
parse: `strtoll`/`strtod` take an `endptr` out-parameter — pass a real
stack slot instead of Task 25's null, and check whether it equals the
input pointer itself (zero characters consumed) to detect "not a valid
number"; on failure, print an error naming the argument (by declared
name, known at compile time) and its actual string value, then `exit(1)`.
**Message delivery: `dprintf(2, fmt, ...)`, not `fprintf(stderr, ...)`** —
`stderr` as a directly-linkable global symbol differs between glibc
(`stderr`) and Darwin/BSD libc (`__stderrp`); `dprintf(fd, fmt, ...)` is
POSIX, portable across both, and variadic exactly like the already-
declared `printf`, reusing the same format-string-constant machinery
(`ctx.intern_string` + the `.fmt.*` global pattern). `declare i32
@dprintf(i32, ptr, ...)`. Every message's static text (expected count,
param names) is baked directly into the format string at compile time —
only the *actual* runtime value (`argc`, or the offending `argv` string)
needs a `%d`/`%s` placeholder.

**Acceptance criteria:**
- [ ] Running the compiled binary with too few/many arguments prints an
      error naming expected vs. actual count to stderr and exits `1`,
      without reading past the end of `argv`
- [ ] Running with a non-numeric string for an `integer`/`float` param
      prints an error naming the offending argument (and its value) to
      stderr and exits `1`
- [ ] Well-formed `argv` (Task 25's case) is completely unaffected — same
      output, same exit code as before this task
- [ ] e2e fixtures: one wrong-argc run, one bad-numeric-parse run, both
      asserting on stderr content and exit code `1`

**Verification:**
- [ ] `cargo test` offline-green; clippy clean

**Dependencies:** Task 24 (`exit`), Task 25 (argv-reading prologue to
attach the checks to).
**Files likely touched:** `src/lower.rs`, `tests/e2e_backend.rs`
**Estimated scope:** M

---

## Checkpoint J: `calculator.md` works end-to-end

- [ ] `cargo test` offline-green; clippy clean (Tasks 24-26 combined)
- [ ] `examples/calculator.md` compiles, links, and runs correctly against
      a real provider (live, **user-run**, same protocol as the existing
      Checkpoint C/F/H live-check convention) — `add`/`sub`/`mul` route
      correctly on the `operation` string argument, divide-by-zero prints
      and exits `1`, wrong/malformed CLI args print and exit `1`
- [ ] SPEC.md's Open Question 5 marked resolved; the Post-MVP Language
      Features section reflects the shipped design (not just the proposal)

---

## Task 33: Sharpen ambiguous-vs-contradictory diagnostic severity guidance

**Description:** Closes the Checkpoint J live-run finding above: a real
run against `examples/calculator.md` (2026-07-16) had Gemini notice a
genuinely self-contradictory routing table (`"sub"` mapped twice, a
typo'd `"div"` → `subtract`), silently repair it, and report only
`Severity::Warning` — which never aborts compilation (`src/diag.rs`).
`src/frontend/prompt.rs`'s diagnostics section already distinguishes
"ambiguous but workable" (warning) from "incomprehensible, contradictory,
or inexpressible" (error) in prose and lists "contradictory" as an error
trigger, but its only few-shot example is a *vagueness* case (missing
numbers) — there is no example showing a *self-contradiction* case, so
the model reads "contradictory" as still falling under "can still produce
a reasonable, working program" (i.e. guessable) rather than as its own
error trigger. Rewrite the diagnostics section to explicitly separate
three buckets: (a) vague/underspecified → warning + stated assumption
(existing example, keep as-is), (b) internally self-contradictory (the
same key mapped to two different things, a reference that doesn't match
anything else stated in the input) → error, with a new few-shot example
modeled directly on the `calculator.md` routing-table bug, (c)
incomprehensible/inexpressible → error (existing example, keep as-is). No
HIR/schema change — `Severity` already has exactly `Warning`/`Error`; this
is prose and example only.

**Acceptance criteria:**
- [x] `SYSTEM_PROMPT` explicitly names "self-contradictory" as its own
      error trigger, distinct from "vague," with a rule of thumb
      distinguishing the two
- [x] New few-shot example: an input whose stated rules conflict with each
      other (routing-table-with-a-duplicate/mismatched-key style),
      producing `severity: "error"` with a message naming the conflict
- [x] Existing vague-input and incomprehensible-input examples are
      unchanged (regression: no behavior change for those two buckets)
- [x] Prompt/schema sync tests (the no-wildcard-match tests in `prompt.rs`)
      still pass — this task adds prose/examples only, no new enum
      variants, so no new match arms are needed

**Verification:**
- [x] `cargo test` offline-green; clippy clean
- [ ] Genuinely proving this works requires a live re-run of
      `examples/calculator.md` (or its now-fixed routing table
      reintroduced with the bug) against a real provider — **user-run**,
      same protocol as every other live checkpoint in this project

**Dependencies:** none.
**Files likely touched:** `src/frontend/prompt.rs`
**Estimated scope:** S

---

## Task 27: `Stmt::Label`/`Jump`/`CondJump` — schema, validation, lowering

**Description:** Per SPEC.md "Turing-Complete Core" §1, the new mechanism
only — not yet migrating existing fixtures. In `src/hir.rs`, remove
`Stmt::If`/`Stmt::While`; add `Stmt::Label { name: String }`, `Stmt::Jump {
target: String }`, `Stmt::CondJump { cond: Expr, if_true: String, if_false:
String }`. `validate_stmt` (currently recursive per-branch,
`hir.rs:548-583`) becomes a straight-line pass over the flat `Vec<Stmt>` —
no more scope-cloning per branch, since there's no nesting left. Two-pass
per function body: (1) collect every `Label` name into a `HashSet`,
erroring on duplicates; (2) walk the body in order, resolving
`Jump`/`CondJump` targets against that set (targets may be forward *or*
backward, hence the separate first pass), checking `CondJump.cond` is
`Ty::Bool`, and enforcing termination discipline — a
`Return`/`Jump`/`CondJump` must be immediately followed by a `Label` or
end-of-body; the body must end in one of those three.

In `src/lower.rs`, replace the `Stmt::If`/`While` match arms in
`lower_stmts` (`lower.rs:442-461`) and delete `lower_if`/`lower_while`
(`lower.rs:462-546`). Each `Label` starts a new LLVM basic block
(name sanitized for LLVM identifier rules); `Jump` → `br label
%<target>`; `CondJump` → `br i1 <cond>, label %<if_true>, label
%<if_false>`. If a function body's first statement isn't a `Label`,
synthesize an implicit entry block for the leading straight-line
statements. Net simplification: `lower.rs` stops synthesizing block
structure from a nested AST — the HIR already names its own blocks.

In `src/frontend/prompt.rs`, `stmt_kind_name` (`prompt.rs:523-532`) must be
updated in this same task — it's a `#[cfg(test)]` no-wildcard match over
`Stmt`, so removing `If`/`While` from `hir.rs` fails compilation under
`cargo test` until it's fixed. Add just enough `SYSTEM_PROMPT` text
(`"kind": "label"` / `"jump"` / `"cond_jump"` schema lines) to satisfy
`prompt_mentions_every_hir_node_kind` — full worked examples land in
Task 28.

**Explicitly expected fallout, fixed in Task 28, not this one:** the ~13
fixtures using `"kind": "if"`/`"while"` (`calculator.json`,
`exit_inside_if.json`, `arrays.json`, `fizzbuzz.json`, `fibonacci.json`,
`kitchen_sink.json`, `malformed_if_condition_not_bool.json`,
`return_in_nested_while.json`, and `examples/calculator.md`) will fail to
*deserialize* (unknown `"kind"`, `deny_unknown_fields`) until migrated —
this is a serde-level test failure, not a compile failure, and is called
out by name in this task's own commit message rather than left implicit.

**Acceptance criteria:**
- [x] `Stmt::If`/`Stmt::While` no longer exist anywhere in `src/hir.rs`
- [x] `Label`/`Jump`/`CondJump` parse and validate; unresolved jump
      target, duplicate label name in one function, and non-bool
      `CondJump` condition each produce a distinct semantic error
- [x] A function body not ending in `Return`/`Jump`/`CondJump` is a
      semantic error; a statement immediately following a terminator
      without an intervening `Label` is a semantic error -- **implementation
      note:** discovered while migrating fixtures in Task 28 that this needed
      to also cover a bare `exit(...)` call (already documented/lowered as a
      terminator, same as `return`) — `is_terminator_stmt` extended
      accordingly; see Task 28's note
- [x] New `tests/fixtures/goto_loop.json` (label/cond_jump/jump equivalent
      of a simple counted `while` loop) compiles, links, and runs,
      producing correct stdout
- [x] `stmt_kind_name` updated; `prompt_mentions_every_hir_node_kind`
      passes with minimal label/jump/cond_jump schema text present

**Verification:**
- [x] `cargo test hir lower goto` (scoped) passes; note in the commit
      message that the ~13 fixtures listed above are expected-red until
      Task 28 — do not treat full `cargo test` as this task's gate
- [x] `cargo clippy -- -D warnings` clean

**Dependencies:** None.
**Files likely touched:** `src/hir.rs`, `src/lower.rs`,
`src/frontend/prompt.rs`, `tests/fixtures/goto_loop.json` (new),
`tests/hir_validate.rs`, `tests/e2e_backend.rs`.
**Estimated scope:** L

---

## Task 28: Migrate every fixture/example to label/jump/cond_jump; finish the control-flow prompt section

**Description:** Mechanical migration closing out the intentionally-red
window Task 27 opened. Rewrite each of the fixtures named in Task 27 (and
`examples/calculator.md`, plus any other example using `if`/`while`) from
nested `if`/`while` to flat `label`/`jump`/`cond_jump`. Two malformed
fixtures get renamed to match the new failure mode:
`malformed_if_condition_not_bool.json` →
`malformed_condjump_condition_not_bool.json`;
`return_in_nested_while.json` → `return_in_nested_goto.json` (proving
`return` still works correctly inside a label-delimited loop body).
`SYSTEM_PROMPT`: full control-flow section rewrite — remove `if`/`while`
schema+examples, add complete `label`/`jump`/`cond_jump` schema
documentation and at least one few-shot example showing a loop.

*Implementation notes, discovered mid-task:*
- `malformed_if_condition_not_bool.json` was **deleted rather than
  renamed** — Task 27 had already created an equivalent
  `malformed_condjump_cond_not_bool.json` fixture + test proving the same
  validation rule (an unavoidable naming near-collision once Task 27 built
  its own proof fixtures before this task ran), so keeping both would be
  pure duplication. The old `non_bool_if_condition_is_rejected_with_a_semantic_error`
  test is removed for the same reason.
- Migrating `calculator.json`'s and `exit_inside_if.json`'s `exit()`-inside-`if`
  branches surfaced a real gap in Task 27's termination discipline: a naive
  mechanical rewrite produced a stray `jump` statement immediately after an
  already-terminating `exit(...)` call, which is syntactically fine under
  `hir::validate`'s original check (only `Return`/`Jump`/`CondJump` counted
  as terminators) but lowers into a `br` placed right after `unreachable` in
  the same LLVM block — invalid IR. Fixed by extending `is_terminator_stmt`
  in `src/hir.rs` to also recognize a bare `exit(...)` call (matching its
  pre-existing documented/lowered behavior), removing the erroneous `jump`
  statements from both fixtures, and adding an intervening label to
  `exit_intrinsic.json`'s existing dead-code-after-`exit` assertion.

**Acceptance criteria:**
- [x] Every fixture/example listed in Task 27's "expected fallout" note
      now parses and runs correctly under the new schema
- [x] `return_in_nested_goto.json` exists and passes its tests (see note
      above re: `malformed_condjump_condition_not_bool.json`)
- [x] `SYSTEM_PROMPT`'s control-flow section fully documents
      `label`/`jump`/`cond_jump` with a worked loop example; no `if`/
      `while` text remains

**Verification:**
- [x] `cargo test` fully green again (every fixture, every example-backed
      test) — this is the checkpoint that closes Task 27's red window
- [x] `cargo clippy -- -D warnings` clean

**Dependencies:** Task 27.
**Files likely touched:** `tests/fixtures/*.json` (the ~13 listed in
Task 27), `examples/calculator.md`, `src/frontend/prompt.rs`.
**Estimated scope:** M

---

## Checkpoint K: Control-flow migration complete

- [ ] No `Stmt::If`/`Stmt::While` anywhere in the repo (schema, fixtures,
      examples, prompt)
- [ ] `cargo test` offline-green; clippy clean
- [ ] Live check (user-run, same protocol as Checkpoint C/F/H/J): one
      example compiles and runs correctly against a real provider,
      proving the model itself can emit label/jump/cond_jump from plain
      English

---

## Task 29: `Ty::Adt`/`AdtDef`/`VariantDef`/`Ty::Box` — schema, validation, prompt docs, struct migration

**Description:** Per SPEC.md "Turing-Complete Core" §2. In `src/hir.rs`,
remove `StructDef`, `Ty::Struct`, `Expr::StructLit`, `Expr::FieldAccess`,
`Module.structs`. Add `AdtDef { name, variants: Vec<VariantDef> }`,
`VariantDef { name, fields: Vec<Param> }`, `Ty::Adt(String)`,
`Ty::Box(Box<Ty>)`, `Module.adts: Vec<AdtDef>`, `Expr::AdtLit { adt,
variant, fields: Vec<FieldInit>, ty }`, `Expr::AdtTag { value: Box<Expr>,
ty }`, `Expr::AdtField { value: Box<Expr>, variant, field, ty }`,
`Expr::Box { value: Box<Expr>, ty }`, `Expr::Unbox { value: Box<Expr>, ty
}`.

Validation: variant-name and field-name uniqueness within an `AdtDef`;
`Ty::Adt`/`Ty::Box` resolution (`check_ty_resolves`, `hir.rs:430-442`,
extended to recurse into `Box`'s inner type for *resolution* purposes);
self-reference cycle check (`check_no_self_reference`, `hir.rs:461-491`,
and `referenced_struct`/`hir.rs:447-453` renamed and extended) walks
`Array` elem and `Adt` target exactly as today, but a field typed
`Ty::Box(_)` is **not** walked further — this is what legalizes `Cons(i64,
Box<List>)` while still rejecting an unboxed `Cons(i64, List)`.
`AdtLit`/`AdtTag`/`AdtField`/`Box`/`Unbox` validated per SPEC.md's rules
(missing/extra/mistyped field errors mirror today's `StructLit` check
exactly).

Lowering: `AdtLit`/`AdtTag`/`AdtField`/`Box`/`Unbox` return
`LowerError::Unsupported` (same stub pattern original Task 17 used for
arrays) — real lowering is Tasks 30-31.

`src/frontend/prompt.rs`: `ty_kind_name`/`expr_kind_name` updates forced by
compilation (no-wildcard `#[cfg(test)]` matches, same forcing-function
mechanism as Task 27's `stmt_kind_name`); **full** ADT + Box/Unbox schema
documentation and both few-shot examples (non-recursive tagged union,
recursive list via `box`) land here — unlike control flow, nothing about
writing this prompt text depends on lowering existing yet (matches the
original Structs task's precedent: prompt docs at schema-landing time, not
deferred to the lowering task).

Migrate the small existing struct surface (only ~6 files, unlike control
flow's ~13): `structs.json`, the four `malformed_struct_*.json` fixtures
(renamed to `malformed_adt_*.json`), `structs.md`, `rectangle.md` — each
becomes a single-variant `AdtDef`.

**Acceptance criteria:**
- [x] `Module.adts` parses; `AdtDef`/`VariantDef` round-trip through serde
- [x] Duplicate variant name within an `AdtDef`, or duplicate field name
      within a variant, is a semantic error
- [x] `Ty::Adt` resolves to a same-module `AdtDef`; unresolved name is a
      semantic error; `Ty::Box(inner)` resolves whenever `inner` resolves
- [x] A directly self-referential (unboxed) ADT variant is a semantic
      error at validation; the same cycle through a `Box` field is legal
- [x] `AdtLit`/`AdtTag`/`AdtField`/`Box`/`Unbox` each validate per the
      rules above, each with a malformed-fixture test naming the distinct
      error
- [x] `structs.json` (7, not 4, `malformed_adt_*.json` fixtures — see
      note) migrated to single-variant `AdtDef` and pass; `structs.md`/
      `rectangle.md` needed no changes (plain-English prose, no JSON
      schema syntax, same finding as `calculator.md` in Task 28)
- [x] `SYSTEM_PROMPT` fully documents the ADT + Box/Unbox schema with
      three few-shot examples (single-variant record, multi-variant
      tagged union, recursive list); `ty_kind_name`/`expr_kind_name`
      updated; `prompt_mentions_every_hir_node_kind` passes

*Implementation note:* lowering being stubbed did **not** keep `cargo
test` green by itself here, unlike the original Arrays/Structs schema
tasks — `structs.json` already had lowering-dependent tests from the
pre-existing Structs feature (this is a replacement, not a fresh
addition). Fixed by deleting the two `lower.rs` unit tests whose
assertions were tied to the now-gone `%struct.Name` IR shape (Task 30
adds fresh ones for `%adt.Name`), and `#[ignore]`-ing the `structs.json`
e2e test with a note that it should start passing again unchanged once
Task 30 lands (it only asserts stdout/exit code, not IR shape). Also
added a new `adt_recursive_via_box.json` fixture + test proving the
box-breaks-the-cycle case validates — not explicitly named in the
original acceptance criteria list but required by "the same cycle
through a `Box` field is legal" above.

**Verification:**
- [x] `cargo test` green (128 lib + 2 + 5 + 24 e2e w/ 1 documented
      `#[ignore]` + 57 hir_validate)
- [x] `cargo clippy -- -D warnings` clean

**Dependencies:** Task 28 (examples/fixtures should already be in the new
control-flow shape before this task touches them again).
**Files likely touched:** `src/hir.rs`, `src/lower.rs` (stubs),
`src/frontend/prompt.rs`, `tests/fixtures/structs.json`,
`tests/fixtures/malformed_struct_*.json` (renamed), `examples/structs.md`,
`examples/rectangle.md`, `tests/hir_validate.rs`.
**Estimated scope:** L

---

## Task 30: ADT lowering — tagged unions (non-recursive)

**Description:** Per SPEC.md "Turing-Complete Core" §2's lowering note.
One LLVM struct type per `AdtDef` — `%adt.<Name> = type { i32,
[<max_variant_size> x i8] }` (tag + byte buffer sized to the largest
variant). `AdtLit` stores the tag then writes fields into the buffer via a
bitcast pointer (mirrors today's `StructLit` lowering at
`lower.rs:871-904`, extended for the tag + variant-sized-buffer layout);
`AdtField` bitcasts and reads (mirrors `FieldAccess`, `lower.rs:905-946`);
`AdtTag` loads the `i32`.

New fixture + example proving tag-dispatch actually works (nothing today
exercises a multi-variant sum type): `Shape = Circle { r: f64 } |
Rectangle { w: f64, h: f64 }`, construct both variants, dispatch via
`AdtTag` + `CondJump`, read fields, print derived area.

*Implementation note:* fields are packed sequentially with no alignment
padding, every payload read/write uses `align 1` — simpler than deriving
natural alignment per field type, and correct regardless of byte offset.
Byte offsets/sizes are recomputed on each use (`ty_byte_size`/
`adt_max_variant_size`/`adt_field_byte_offset`) rather than cached, matching
this codebase's general preference for simplicity over lowering-time
performance. This also unblocked `structs.json`'s existing e2e test for
free — single-variant ADTs go through the identical lowering path.

**Acceptance criteria:**
- [x] `tests/fixtures/adt_shapes.json` (Circle/Rectangle) constructs both
      variants, tag-dispatches, reads fields, compiles, links, runs, and
      prints correct derived output for each variant (offline e2e)
- [x] `examples/shapes.md` added, mirroring the fixture in plain English
- [x] Emitted `.ll` contains the named ADT struct type; every new lowering
      path (`AdtLit`/`AdtTag`/`AdtField`) has ≥1 unit test

**Verification:**
- [x] `cargo test` green (129+2+5+26+58, zero ignored); clippy clean

**Dependencies:** Task 29.
**Files likely touched:** `src/lower.rs`, `tests/fixtures/adt_shapes.json`
(new), `examples/shapes.md` (new), `tests/e2e_backend.rs`.
**Estimated scope:** M

---

## Task 31: `Box`/`Unbox` lowering (heap) + recursive ADT e2e — the Turing-completeness proof

**Description:** Per SPEC.md "Turing-Complete Core" §2's heap-indirection
note. `declare ptr @malloc(i64)` alongside the existing libc declarations
(`printf`, `abort`, `exit`, `dprintf`, `strtoll`, `strtod`). `Ty::Box(_)`
lowers to `ptr` (same representation `Ty::Str` already uses). `Expr::Box`
→ `call ptr @malloc(i64 <sizeof inner>)` + store; `Expr::Unbox` → `load`.
No `free` anywhere in this pass (SPEC.md Open Question 6, deferred).

New fixture + example proving genuine recursion: `List = Nil | Cons {
head: i64, tail: Box<List> }`, build a several-element list via nested
`AdtLit`+`Box`, walk it with a `label`/`jump` loop (Task 27), sum and
print — the concrete proof that the language can now express unbounded
recursive data, not just unbounded recursion depth.

*Implementation note:* `malloc`'s declaration is emitted only when the
module actually uses `box` (new `module_uses_box` scan over every
function body's expression trees) — several pre-existing tests assert "no
`malloc` anywhere in the IR" as their proof that arrays/structs/non-
recursive ADTs never heap-allocate, so an unconditional declaration would
have made that assertion vacuous the moment Task 31 landed.

**Acceptance criteria:**
- [x] `tests/fixtures/linked_list.json` builds a several-element list,
      walks and sums it via a label/jump loop, compiles, links, runs, and
      prints the correct sum (offline e2e)
- [x] `examples/linked_list.md` added, mirroring the fixture in plain
      English
- [x] Emitted `.ll` contains exactly one `malloc` call per `Box`
      expression evaluated in the fixture (three), and zero `free` calls
- [x] `Box`/`Unbox` each have ≥1 lowering unit test

**Verification:**
- [x] `cargo test` green (131+2+5+27+59, zero ignored); clippy clean

**Dependencies:** Task 30 (reuses the ADT lowering machinery), Task 28
(reuses label/jump for the walk loop).
**Files likely touched:** `src/lower.rs`, `tests/fixtures/linked_list.json`
(new), `examples/linked_list.md` (new), `tests/e2e_backend.rs`.
**Estimated scope:** M

---

## Checkpoint L: Turing-Complete Core complete

- [x] No `StructDef`/`Ty::Struct` anywhere in the repo; every SPEC.md
      automatable acceptance criterion under "Turing-Complete Core" checked off
- [x] `cargo test` offline-green; clippy clean; every new node kind
      (`Label`/`Jump`/`CondJump`/`AdtLit`/`AdtTag`/`AdtField`/`Box`/`Unbox`)
      has ≥1 lowering test (Checkpoint B invariant, re-verified)
- [ ] Live check (user-run): a plain-English input describing a recursive
      data structure (e.g. "build a list of the first 5 squares and sum
      them") compiles and runs correctly against a real provider

---

## Task 32: `.env` support via `dotenvy` (cwd-only, non-overriding)

**Description:** Per SPEC.md "Compilation Configuration: `.env` support".
`Cargo.toml`: add `dotenvy` (latest stable 0.15.x). `src/main.rs`: new
`load_dotenv()` function, called as the very first statement in `main()`
(before `Args::parse()` — nothing about argument parsing itself reads env
vars, so ordering only matters relative to
`frontend::select_provider`/`build_frontend`, but "first thing" is
simplest and matches the spec's "before any other startup logic"):

```rust
fn load_dotenv() {
    match dotenvy::from_path(".env") {
        Ok(_) => {}
        Err(dotenvy::Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            eprintln!("naturalc: failed to load `.env`: {e}");
            std::process::exit(2);
        }
    }
}
```

`dotenvy::from_path` (not `dotenv()`, which walks parent directories, and
not `from_path_override`, which would overwrite real env vars already
set) is the exact call SPEC.md's two boundaries need: cwd-only,
non-overriding — `dotenvy` already implements "a real env var always
wins over `.env`" as its own default behavior, so no custom precedence
logic needs writing. A missing file is `Err(Io(NotFound))` — silently
continue. Any other error (malformed syntax, a directory named `.env`,
permission denied) is a clear message + exit code 2, matching the
project's existing "0 success, 1 compile error, 2 usage error"
convention. `.gitignore`: add `.env` (one line, alongside the existing
`/target` and `/.naturalc`).

*Testing note:* this codebase deliberately avoids mutating real process
env vars inside `cargo test` (see `src/frontend/gemini.rs`'s
`model_override_is_honored` and friends, which construct `GeminiFrontend`
directly via `from_config` rather than setting real env vars — tests run
in parallel within one process, and env vars are global mutable state a
`set_var` in one test could race against another). `dotenvy::from_path`
mutates real env vars as a side effect of parsing, so it can't be
unit-tested in-process either without the same risk. Both new tests below
use `tests/cli_flags.rs`'s existing pattern of spawning the compiled
binary (`Command::new(env!("CARGO_BIN_EXE_naturalc"))`) with a controlled
`.current_dir` — the child process's env changes die with it, no race
with the test process itself.

**Acceptance criteria:**
- [x] No `.env` file present → behavior unchanged (existing `cargo test`
      suite, which never creates a `.env`, stays green as-is — this is
      the "no regression" proof, not a new assertion)
- [x] New integration test in `tests/cli_flags.rs`: a temp dir with no
      `.env`, running `naturalc --list-models` there (`.current_dir`,
      needs no input files, no network, no key) exits 0 with normal
      output — proves the missing-file path is a true no-op end to end
- [x] New integration test: a temp dir with a malformed `.env` (e.g. a
      line with no `=`), same `--list-models` invocation, exits 2 with a
      clear stderr message mentioning `.env` — proves malformed input is
      surfaced, not silently ignored or a panic
- [x] `.env` is listed in `.gitignore`
- [x] `cargo clippy -- -D warnings` clean

**Explicitly deferred to a live check, not an offline test (documented
here, not silently skipped):** whether a `.env`-supplied credential that
isn't in the real environment actually gets picked up by
`frontend::select_provider`/`build_frontend` and reaches the right
provider — this needs either a real network call or mutating the test
process's own env vars (the exact risk this codebase's existing
`--api-key`/`--model` precedence tests already deliberately avoid).
User-run protocol, same as every other live check in this project:
create a `.env` with e.g. `GEMINI_API_KEY=<key>` in a scratch directory,
run `naturalc <input> -o out --provider gemini` from there with no
`GEMINI_API_KEY` in the real shell environment, confirm it works; then
also export a *different* (invalid) `GEMINI_API_KEY` in the real shell on
top of a valid one in `.env` and confirm the real env var's value is what
actually gets used (surfaces as an auth error from the provider, proving
the shell's value won).

**Verification:**
- [x] `cargo test` offline-green (131+2+7+27+59 passing, incl. the two
      new `cli_flags.rs` tests)
- [x] `cargo clippy -- -D warnings` clean
- [ ] Live check per the note above (user-run)

**Dependencies:** none.
**Files touched:** `Cargo.toml`, `src/main.rs`, `.gitignore`,
`tests/cli_flags.rs`.
**Estimated scope:** S

---

## Checkpoint M: `.env` support complete

- [x] `.env` support acceptance criteria above all met; `cargo test`
      offline-green; clippy clean
- [ ] Live check (user-run): a `.env`-supplied credential works
      end-to-end, and a real shell env var overrides a conflicting `.env`
      value

---

## Phase 12: Provider Registry -- generic adapters + per-model capability resolution (post-MVP; SPEC "Provider Registry", confirmed 2026-07-17)

Two coupled fixes, confirmed together in SPEC.md: (1) `ClaudeFrontend`/
`OpenAIFrontend` are near-duplicate boilerplate differing only in wire
shape -- a data-driven `ProviderSpec` registry + one shared
`GenericFrontend` fixes that, and makes adding a same-shaped provider later
a one-const change instead of a new file; (2) `--effort` (Task 23) hardcodes
one wire shape per provider, but the real variance is per (provider,
*model*) -- Gemini 3 needs `thinkingLevel` where the default `gemini-2.5-pro`
needs `thinkingBudget`, and Claude's `claude-opus-4-5` needs
`thinking.budget_tokens` where modern Claude models use Task 23's
`output_config.effort`. Explicitly out of scope: no subprocess/external-
process adapter protocol, no runtime-loaded config file, no new
`--provider` CLI values -- `Provider` stays exactly `claude`/`openai`/
`gemini`. Design constant across every task below: `ClaudeFrontend`/
`OpenAIFrontend` keep their existing public types/signatures, each now a
thin wrapper around a `GenericFrontend` with that provider's
`&'static ProviderSpec` baked in -- `src/frontend/mod.rs`'s `build_frontend`
body does not change in Tasks 34-35. Details, acceptance criteria, and
verification per task: this file (below).

- [ ] Task 34: `GenericFrontend` (OpenAI-compatible branch) + migrate `OpenAIFrontend` (M)
- [ ] Task 35: Add `AnthropicCompatible` branch + migrate `ClaudeFrontend` (M)
- [ ] **Checkpoint N:** registry mechanism proven behavior-identical -- `cargo test` offline-green (no test deleted/weakened), clippy clean; `ClaudeFrontend`/`OpenAIFrontend` now thin wrappers; `GeminiFrontend`/`mod.rs` untouched; human review of the wrapper-type approach before proceeding
- [ ] Task 36: Extensibility proof -- test-only third `ProviderSpec` (S)
- [ ] Task 37: `effort_wire_shape` resolution + Claude's `ThinkingBudgetTokens` shape (M)
- [ ] Task 38: Gemini per-model effort capability resolution (`gemini-3` -> `thinkingLevel`) (S) -- independent of Tasks 34-37, can run any time
- [ ] **Checkpoint O:** all SPEC.md "Provider Registry" acceptance criteria met; `cargo test` offline-green; clippy clean; live check (user-run) that a legacy-Claude/Gemini-3 `--model`+`--effort` run actually hits the newly-resolved wire shape

---

## Task 34: `GenericFrontend` (OpenAI-compatible) + migrate `OpenAIFrontend`

**Description:** New `src/frontend/generic.rs`: `ApiStyle` enum
(`OpenAiCompatible`, `AnthropicCompatible` -- only the former has a body
this task), `ProviderSpec` struct (`name`, `api_style`, `base_url_env:
Option<&'static str>`, `default_base_url`, `api_key_env`, `model_env`,
`default_model`, `effort_rules: &'static [(&'static str, EffortWireShape)]`,
`default_effort_shape: EffortWireShape` -- `EffortWireShape` gets only its
`ReasoningEffortObject` variant this task, others added in Task 37), and
`GenericFrontend` (client, api_key, base_url, model, effort, `spec:
&'static ProviderSpec`) implementing `Frontend`'s `compile_to_hir`/
`handle_response` for the OpenAI-compatible branch -- `openai.rs`'s
existing `ChatCompletionsRequest`/`handle_response` logic, moved verbatim.
`src/frontend/openai.rs` shrinks to: `const OPENAI_SPEC: ProviderSpec`, a
`pub struct OpenAIFrontend(GenericFrontend)` wrapper whose `from_env`/
`from_config`/`with_base_url` call `GenericFrontend`'s equivalents with
`&OPENAI_SPEC`, a `Frontend for OpenAIFrontend` impl forwarding to
`self.0`, `known_models()` reading `OPENAI_SPEC.default_model`, and its
existing test module unchanged (tests still call
`OpenAIFrontend::from_config(...)` exactly as today).

**Acceptance criteria:**
- [x] `ApiStyle::OpenAiCompatible`, `ProviderSpec`, `EffortWireShape::
      ReasoningEffortObject`, and `GenericFrontend` exist in `generic.rs`
- [x] Every existing test in `openai.rs` (model/base-url override, api-key
      precedence, request shape, response parsing, error handling,
      reasoning-effort presence) passes -- moved into `generic.rs` (the
      request/response types and their tests now live where the shared
      logic lives) or adapted for the `OpenAIFrontend(GenericFrontend)`
      wrapper's field path (`frontend.0.field` instead of `frontend.field`)
      where they stayed in `openai.rs`; same assertions, same coverage
- [x] `src/frontend/mod.rs` needed exactly one line (`mod generic;`) --
      `build_frontend`/`select_provider` and every other call site are
      unchanged, which was the actual intent of this criterion
- [x] Emitted requests are byte-identical to pre-refactor `openai.rs` for
      the same inputs (covered by the migrated tests, all passing)

**Verification:**
- [x] `cargo test` offline-green (149 lib tests, up from 146); clippy clean

**Dependencies:** none.
**Files likely touched:** new `src/frontend/generic.rs`, `src/frontend/openai.rs`
**Estimated scope:** M

---

## Task 35: Add `AnthropicCompatible` branch + migrate `ClaudeFrontend`

**Description:** Extend `GenericFrontend` in `generic.rs` with the
`AnthropicCompatible` branch -- `claude.rs`'s existing `MessagesRequest`/
`ThinkingConfig`/`OutputConfig`/`handle_response` logic, moved verbatim
(this task: `output_config.effort` only -- the `ThinkingBudgetTokens`
legacy shape is Task 37). `src/frontend/claude.rs` shrinks the same way
`openai.rs` did in Task 34: `const CLAUDE_SPEC: ProviderSpec` (`api_style:
AnthropicCompatible`, `default_effort_shape:
EffortWireShape::OutputConfigEffort`, `effort_rules: &[]` for now), `pub
struct ClaudeFrontend(GenericFrontend)` wrapper, forwarding `Frontend`
impl, same `from_env`/`from_config`/`with_base_url` signatures, existing
test module unchanged.

**Acceptance criteria:**
- [x] `ApiStyle::AnthropicCompatible` and `EffortWireShape::
      OutputConfigEffort` are implemented in `GenericFrontend`
- [x] Every existing test in `claude.rs` passes -- request/response-shape
      tests moved into `generic.rs` (where the shared logic now lives,
      prefixed `anthropic_*` alongside the OpenAI-compatible ones); the
      construction/wrapper tests stayed in `claude.rs`, adapted for the
      `ClaudeFrontend(GenericFrontend)` field path; same assertions, same
      coverage
- [x] `src/frontend/mod.rs` is unchanged (zero diff for this task, verified
      via `git diff --stat`)
- [x] Emitted requests are byte-identical to pre-refactor `claude.rs` for
      the same inputs (covered by the migrated tests, all passing)

**Verification:**
- [x] `cargo test` offline-green (150 lib tests); clippy clean

**Dependencies:** Task 34 (shares `generic.rs`'s `ProviderSpec`/`ApiStyle`
scaffolding).
**Files likely touched:** `src/frontend/generic.rs`, `src/frontend/claude.rs`
**Estimated scope:** M

---

## Checkpoint N: Registry mechanism proven behavior-identical

- [ ] `cargo test` offline-green (no test deleted or weakened -- same
      count or higher than pre-refactor); clippy clean
- [ ] `ClaudeFrontend`/`OpenAIFrontend` are now thin wrappers;
      `GeminiFrontend` and `src/frontend/mod.rs` are untouched
- [ ] Human review: confirm the wrapper-type approach (vs. e.g. exposing
      `GenericFrontend` directly and dropping the per-provider type names)
      before proceeding to the extensibility proof

---

## Task 36: Extensibility proof -- test-only third `ProviderSpec`

**Description:** Directly proves the spec's core claim ("a new provider
needs one const, not a new file"). In `generic.rs`'s test module: define a
`#[cfg(test)]`-only `ProviderSpec` (e.g. an imaginary OpenAI-compatible
provider with its own name/env vars/default model) and a unit test that
constructs a `GenericFrontend` from it directly (bypassing the
`ClaudeFrontend`/`OpenAIFrontend` wrappers) and asserts the serialized
request carries that spec's model/shape correctly -- no new struct, no
new `impl Frontend` needed to stand this up.

**Acceptance criteria:**
- [x] A test-only `ProviderSpec` constructs a working `GenericFrontend` and
      produces a correctly-shaped request, using only `generic.rs`'s
      public surface (no changes to `claude.rs`/`openai.rs`/`mod.rs`) --
      added two, one per `ApiStyle` (`IMAGINARY_OPENAI_COMPATIBLE_SPEC`,
      `IMAGINARY_ANTHROPIC_COMPATIBLE_SPEC`), each proving a brand-new
      provider needs only the const

**Verification:**
- [x] `cargo test` offline-green (152 lib tests); clippy clean

**Dependencies:** Task 35 (needs both `ApiStyle` branches to pick from).
**Files likely touched:** `src/frontend/generic.rs` (test module only)
**Estimated scope:** S

---

## Task 37: `effort_wire_shape` resolution + Claude's `ThinkingBudgetTokens` shape

**Description:** Add `EffortWireShape::ThinkingBudgetTokens` and `fn
effort_wire_shape(spec: &ProviderSpec, model: &str) -> EffortWireShape`
(walks `spec.effort_rules` for the first prefix match against `model`,
falling back to `spec.default_effort_shape`) to `generic.rs`. Update
`CLAUDE_SPEC.effort_rules` to `&[("claude-opus-4-5",
EffortWireShape::ThinkingBudgetTokens)]`. `GenericFrontend`'s
`AnthropicCompatible` request-building branch calls
`effort_wire_shape(self.spec, &self.model)` per request (not once at
construction) and switches: `OutputConfigEffort` -> today's
`output_config.effort` (unchanged); `ThinkingBudgetTokens` -> omit
`output_config` entirely, send `thinking: {type: "enabled", budget_tokens:
N}` instead of `{type: "adaptive"}`, mapping `--effort low|medium|high` to
an ascending token budget (pick concrete numbers at implementation time,
mirroring the ordering already used for Gemini's `thinkingBudget` in Task
23 -- exact values aren't fixed by the spec). OpenAI's `effort_rules`
stays `&[]` (no legacy quirk in scope for OpenAI).

**Acceptance criteria:**
- [x] `effort_wire_shape` resolves `OutputConfigEffort` for Claude's
      default model, `ThinkingBudgetTokens` for `claude-opus-4-5`, and
      `ReasoningEffortObject` for any OpenAI model (three unit tests)
- [x] A Claude request built with `model = "claude-opus-4-5"` and an
      `--effort` level omits `output_config` and includes
      `thinking.budget_tokens` with `type: "enabled"` instead of
      `"adaptive"`
- [x] A Claude request built with the default model and an `--effort`
      level is unchanged from Task 35's behavior (regression)
- [x] No `--effort` set still omits both `output_config` and any
      `budget_tokens` override, for either model (byte-identical to today)

Implementation note: factored request assembly into a pure
`anthropic_thinking_and_output_config(effort, shape)` helper (mirroring
the project's existing pattern of separating pure logic from the
network-calling `compile_to_hir`), so every `(effort, shape)` combination
is directly unit-testable without a network call.

**Verification:**
- [x] `cargo test` offline-green (159 lib tests); clippy clean

**Dependencies:** Task 35.
**Files likely touched:** `src/frontend/generic.rs`, `src/frontend/claude.rs`
(spec const's `effort_rules` update only)
**Estimated scope:** M

---

## Task 38: Gemini per-model effort capability resolution

**Description:** Independent of Tasks 34-37 -- Gemini stays outside the
registry, per SPEC.md. In `src/frontend/gemini.rs`: add a local
(non-shared) resolution, e.g. `fn is_gemini_3_generation(model: &str) ->
bool { model.starts_with("gemini-3") }`, and a new `Effort::
as_gemini_thinking_level() -> &'static str` (mirroring the existing
`as_gemini_thinking_budget()` in `frontend/mod.rs`) mapping
`low|medium|high` to Gemini 3's `"low"|"medium"|"high"` (its `"minimal"`
level has no naturalc equivalent, unused). `GenerationConfig`'s
`thinking_config` gains a second possible shape -- either extend
`ThinkingConfig` with an `Option<&'static str> thinking_level` field
(mutually exclusive with `thinking_budget`, only one ever `Some`) or
introduce an enum-backed serialization; pick whichever keeps
`#[serde(skip_serializing_if)]` straightforward, decided at
implementation time. `compile_to_hir` picks the numeric-budget path
(today's behavior, unchanged) unless `is_gemini_3_generation(&self.model)`,
in which case it sends `thinkingLevel` instead.

**Acceptance criteria:**
- [x] A Gemini request with `model` starting `"gemini-3"` and an
      `--effort` level sends `generationConfig.thinkingConfig.
      thinkingLevel` (not `thinkingBudget`)
- [x] A Gemini request with any other model name (including the unchanged
      default `gemini-2.5-pro`) still sends `thinkingBudget` --
      regression, byte-identical to Task 23's behavior
- [x] No `--effort` set still omits `thinkingConfig` entirely, for either
      model generation

Implementation note: factored request assembly into a pure
`thinking_config_for(effort, model)` helper (same pattern as Task 37's
`anthropic_thinking_and_output_config`), directly unit-testable without a
network call.

**Verification:**
- [x] `cargo test` offline-green (165 lib tests); clippy clean

**Dependencies:** none (independent of Tasks 34-37; can run in parallel).
**Files likely touched:** `src/frontend/gemini.rs`, `src/frontend/mod.rs`
(`Effort::as_gemini_thinking_level`)
**Estimated scope:** S

---

## Checkpoint O: Provider Registry spec complete

- [x] All acceptance criteria in SPEC.md's "Provider Registry" section
      checked off (one noted implementation deviation: per-provider spec
      consts instead of one aggregated `PROVIDER_REGISTRY` slice -- same
      goal achieved, see SPEC.md's annotation)
- [x] `cargo test` offline-green (165 lib + 2 + 7 + 27 + 59); clippy clean;
      no live API key needed for any of it
- [ ] Live check (user-run, same protocol as every prior checkpoint): a
      `--model claude-opus-4-5 --effort low` run and a `--model
      gemini-3-... --effort low` run (if/when such a model is reachable)
      actually hit the newly-resolved wire shape -- offline tests prove
      the *logic*, not that a real provider accepts the resulting request

---

## Task 39: `Expr::Unary` -- HIR schema, validation, lowering, fixture + e2e

**Description:** Add `UnaryOp { Neg, Not }` and `Expr::Unary { op: UnaryOp,
value: Box<Expr>, ty: Ty }` to `src/hir.rs`. `validate_expr`'s new arm:
recursively validate `value`; `Neg` requires `value.ty()` in `{I64, F64}`
(reject `Bool`/`Str`/`Array`/`Adt`/`Box` with a semantic error naming the
mismatch); `Not` requires `value.ty() == Bool` (reject anything else,
distinct error); declared `ty` must equal `value.ty()` for `Neg` and `Bool`
for `Not`, checked the same way `Binary`'s result-type check works today
(`src/hir.rs`, `validate_expr`, `Expr::Binary` arm). `lower_expr`'s new arm
(`src/lower.rs`) calls a new `unary_instruction(op: UnaryOp, ty: &Ty, v:
&str) -> Result<String, LowerError>`: `(Neg, I64) => format!("sub i64 0,
{v}")`, `(Neg, F64) => format!("fneg double {v}")`, `(Not, Bool) =>
format!("xor i1 {v}, true")` -- `Not`/`Bool` is the only valid `(Not, _)`
pair per validation, so no other arms needed. New fixture
`tests/fixtures/unary_ops.json`: a function using `neg` on both an `i64`
and an `f64` value, and `not` on a `bool` controlling a `cond_jump`, printing
a derived result -- modeled on `arithmetic.json`/`float_arithmetic.json`'s
shape. Add to `tests/hir_validate.rs` (parses/validates) and
`tests/e2e_backend.rs` (compiles, links, runs, asserts stdout/exit code),
plus malformed-fixture tests for both type-mismatch cases (naming the
distinct errors, matching the existing `BinOp` mismatch test pattern).

**Acceptance criteria:**
- [x] `Expr::Unary`/`UnaryOp` parse; `Neg` type-checks `i64->i64`/`f64->f64`;
      `Not` type-checks `bool->bool`; declared `ty` must match exactly
- [x] `Neg` on a `bool`/`str`/array/ADT operand is a semantic error naming
      the mismatch; `Not` on a non-`bool` operand is a distinct semantic error
      (`malformed_neg_on_bool.json`/`malformed_not_on_i64.json`)
- [x] A `Unary` expression validates in every ordinary `Expr` position --
      `let`, a function argument, nested inside `Binary`, and as a
      `cond_jump` condition -- all four proven by `unary_ops.json`
- [x] Lowering emits `sub i64 0, ...` for integer `Neg`, `fneg double ...`
      for float `Neg`, `xor i1 ..., true` for `Not`; each has a lowering
      unit test (`unary_instruction_selects_expected_opcodes`)
- [x] `unary_ops.json` fixture compiles, links, and runs correctly
      (offline e2e, clang-gated, same as every other fixture)
- [x] `cargo test` offline-green; clippy clean

Implementation note: `src/frontend/prompt.rs`'s `expr_kind_name` (a
`#[cfg(test)]`-only exhaustive match enforcing prompt/schema sync) required
one mechanical arm (`Expr::Unary { .. } => "unary"`) to keep the crate
compiling -- this is *not* a `SYSTEM_PROMPT` change; the prose, few-shot
example, and `every_expr()`/`unary_op_kind_name` additions that actually
make the sync test require "unary" in the prompt are still Task 40's job.

**Verification:**
- [x] `cargo test` offline-green (167 lib + 2 + 7 + 28 + 62); clippy clean;
      no live API key needed

**Dependencies:** none.
**Files likely touched:** `src/hir.rs`, `src/lower.rs`,
`tests/fixtures/unary_ops.json`, `tests/hir_validate.rs`,
`tests/e2e_backend.rs`
**Estimated scope:** M

---

## Checkpoint P: Unary operators backend complete

- [x] `cargo test` offline-green (167 lib + 2 + 7 + 28 + 62); clippy clean;
      `unary_ops.json` e2e passes
- [x] Every new node kind (`Expr::Unary`, both `UnaryOp` variants) has at
      least one lowering test (Checkpoint B's invariant, carried forward)
- [x] Autonomous-mode review: no anomalies, no blockers -- proceeding to
      Task 40 (`SYSTEM_PROMPT` update)

---

## Task 40: `SYSTEM_PROMPT` update for `Expr::Unary`

**Description:** Add the `Expr::Unary` shape to `SYSTEM_PROMPT`'s `Expr`
tagged-union documentation (alongside the existing `Binary` entry), naming
both `UnaryOp` strings (`"neg"`, `"not"`) and their type rules. Add one
few-shot example exercising both operators (e.g. a negative computed value
printed via `to_str`/`concat`, or a boolean flag inverted to drive a
`cond_jump` -- pick whichever reads most naturally against the input-example
style already used elsewhere in the prompt). In `prompt.rs`: add the
`Expr::Unary { .. } => "unary"` arm to `expr_kind_name`; add `fn
unary_op_kind_name(op: UnaryOp) -> &'static str` mirroring
`bin_op_kind_name`; extend whatever exhaustive-enumeration helper
(`every_bin_op()`-style) feeds the "`SYSTEM_PROMPT` mentions every kind
name" test with a `every_unary_op()` equivalent, so the test fails to
compile/pass if `UnaryOp` ever gains a variant without a matching prompt
update.

**Acceptance criteria:**
- [x] `SYSTEM_PROMPT` documents `Expr::Unary`'s JSON shape and both
      `UnaryOp` values with their type rules
- [x] A few-shot example uses at least one `Unary` expression (new example
      uses both `neg` and `not`, the latter combined with `to_str` to
      print a bool)
- [x] `expr_kind_name`/`unary_op_kind_name` exist and are exhaustive
      (no-wildcard match, matching the existing `bin_op_kind_name` pattern)
- [x] The existing "`SYSTEM_PROMPT` mentions every HIR node kind" test
      (and its `BinOp`-equivalent for `UnaryOp`) passes, and would fail if
      `Unary`/`UnaryOp` weren't mentioned -- verified by the test itself
      exercising the new kind names
- [x] `cargo test` offline-green; clippy clean

**Verification:**
- [x] `cargo test` offline-green (167 lib + 2 + 7 + 28 + 62); clippy clean;
      no live API key needed

**Dependencies:** Task 39 (needs `Expr::Unary`/`UnaryOp` to exist).
**Files likely touched:** `src/frontend/prompt.rs`
**Estimated scope:** S

---

## Checkpoint Q: Unary operators feature complete

- [x] All acceptance criteria in SPEC.md's "Unary Operators" section
      checked off
- [x] `cargo test` offline-green (167 lib + 2 + 7 + 28 + 62); clippy clean
- [ ] Live check (user-run, same protocol as every prior checkpoint): a
      plain-English input using negative numbers or "not"/"opposite of"
      phrasing produces correct `Unary` HIR from a real provider

---

## Task 41: Generalize `Stmt::Expr` validation + lowering for any `unit`-returning call

**Description:** In `hir::validate_function_body`'s `Stmt::Expr` arm
(`src/hir.rs`), replace the `Expr::Call { callee, .. } if callee ==
PRINT_INTRINSIC || callee == EXIT_INTRINSIC` match with `Expr::Call { ty,
.. } if *ty == Ty::Unit`. `print`/`exit` already type as `unit` via their
existing arity/type checks, so this is a strict generalization, not a
parallel special case -- no separate carve-out needed for the two
intrinsics. Everything else about `Stmt::Expr` validation (calling
`validate_expr` first, rejecting non-`Call` expressions and non-`unit`
`Call`s) is unchanged. In `lower::lower_stmt_expr` (`src/lower.rs`), add a
third arm after the existing `print`/`exit` cases: for any other
`Expr::Call`, look up the callee's signature in `ctx.function_sigs`
(mirrors `lower_expr`'s general `Expr::Call` arm), lower each argument via
`lower_expr` the same way, and emit `call void @{callee}({args})` with no
destination register bound (a `unit`-returning call by construction has
`ret_ty == Ty::Unit`, so there is no LLVM value to capture). Add a new
fixture (e.g. `tests/fixtures/void_call_statement.json`): a two-module
program where one module `imports` a `unit`-returning helper and calls it
as a bare statement from `main`, alongside a `print` so the e2e test can
assert the helper's side effect (its own `print`) actually ran. Extend
`tests/hir_validate.rs` with cases for: a `unit`-returning local function
call as a statement (accepted), a non-`unit`-returning call as a statement
(still rejected, same message as today), and a bare non-`Call` expression
statement (still rejected). Extend `tests/e2e_backend.rs` with the new
fixture's compile-link-run assertion.

**Acceptance criteria:**
- [x] A call to a local or imported `unit`-returning function validates in
      `Stmt::Expr` position; `print`/`exit` continue to validate via the
      same generalized `ty == Ty::Unit` check
- [x] A non-`Call` expression statement is still a semantic error
      (`malformed_void_call_non_call_statement.json`)
- [x] A `Call` statement whose `ty` is not `unit` is still a semantic error
      (`malformed_void_call_discards_return_value.json`)
- [x] A `unit`-typed call in `let`, as a function argument, or nested
      inside another expression is still a semantic error (existing tests
      covering this continue to pass unmodified)
- [x] Lowering emits `call void @{callee}({args})` for a non-intrinsic
      `unit`-returning statement call, with at least one lowering unit test
      (`lowered_ir_contains_a_void_call_statement_with_no_destination_register`)
- [x] `void_call_app.json`/`void_call_helper.json` (two-module fixture)
      parses, validates, compiles, links, and runs correctly, proving the
      called function's side effect actually executed
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** none.
**Files likely touched:** `src/hir.rs`, `src/lower.rs`,
`tests/fixtures/*`, `tests/hir_validate.rs`, `tests/e2e_backend.rs`
**Estimated scope:** S

---

## Checkpoint R: Void function calls backend complete

- [x] `cargo test` offline-green (172 lib + 2 + 7 + 30 + 65); clippy
      clean; new fixture's e2e passes
- [x] The new lowering arm has at least one lowering test (Checkpoint B's
      invariant, carried forward)
- [x] Autonomous-mode review: no anomalies, no blockers -- proceed to
      Task 42 (`SYSTEM_PROMPT` update)

---

## Task 42: `SYSTEM_PROMPT` update for the generalized statement rule

**Description:** Update `SYSTEM_PROMPT`'s existing description of
`Stmt::Expr`/bare-statement calls (currently states the rule as "only
`print`/`exit` may appear as a bare statement") to the generalized rule:
any call to a `unit`-returning function -- built-in (`exit`) or
user-defined/imported -- may appear as a bare statement; a call to a
function that returns a value may not (its result must be captured via
`let` or used some other way). No new `Expr`/`Ty` variant is introduced by
Task 41, so no change is needed to `expr_kind_name`, `every_expr()`, or any
other no-wildcard exhaustive-match helper in `prompt.rs` -- this task is
prose-only plus, if it reads more clearly, a small few-shot example using
an imported void helper called as a statement.

**Acceptance criteria:**
- [x] `SYSTEM_PROMPT` states the generalized bare-statement rule, not the
      old `print`/`exit`-only wording
- [ ] (Optional) a few-shot example demonstrates a non-intrinsic
      `unit`-returning call used as a bare statement -- skipped: the
      generalized rule's prose is unambiguous on its own, and no existing
      few-shot example uses a second module to hang an imported-helper
      example off without added complexity disproportionate to an S-scope task
- [x] `cargo test` offline-green (173 lib + 2 + 7 + 30 + 65); clippy clean
      (no schema/prompt sync test regressions, since no new `Expr`/`Ty`
      variant was added)

**Dependencies:** Task 41.
**Files likely touched:** `src/frontend/prompt.rs`
**Estimated scope:** S

---

## Checkpoint S: Void function calls feature complete

- [x] All offline acceptance criteria in SPEC.md's "Void Function Calls as
      Statements" section checked off
- [x] `cargo test` offline-green; clippy clean
- [x] Live check (user-run): `examples/void_call.md` compiled via
      `--provider gemini --model gemini-2.5-flash` -- the model produced a
      bare-statement call to the void `log_greeting` helper (not a
      validation error), and the binary ran correctly, printing
      `Hello, world!` then `42`

---

## Task 43: Runtime safety net (header word) + `free` intrinsic (raw `Box` only)

**Description:** New `FREE_INTRINSIC` constant (`src/hir.rs`) alongside
`PRINT_INTRINSIC`/`TO_STR_INTRINSIC`/`EXIT_INTRINSIC`; add `"free"` to
`check_identifier`'s reserved-name list. Validate `free`'s call arity (1)
and argument type (`Ty::Box(_)` -- `Ty::Owned` is Task 44's job, this task
only needs `Box` to exist meaningfully). `free`'s call `ty` is `Ty::Unit`,
so it's legal as a bare statement via the existing generalized
`Stmt::Expr` rule (Task 41/42) -- no new statement-legality code needed.

`src/lower.rs`: `Expr::Box`'s lowering (currently `malloc(i64 <size>)` +
`store`) grows a header: allocate `<size> + 8` bytes, store an `i64`
"live" sentinel in the first 8 bytes, return a pointer offset 8 bytes past
the header (`getelementptr`). `Expr::Unbox`'s lowering gains a header
check before its `load`: load the `i64` at `ptr - 8`; if not the "live"
sentinel, `call void @abort()` (reusing the existing `abort` declaration
already used for array/ADT traps). New `free` lowering (in
`lower_stmt_expr`, alongside the existing `print`/`exit` arms): same
header check as `Unbox`, then overwrite the header with a "freed"
sentinel, then `call void @free(ptr <base>)` (the real libc free, on the
true block base, not the offset pointer). New `declare void @free(ptr)`,
gated the same way `declare ptr @malloc(i64)` already is (widen
`module_uses_box`/`stmt_uses_box`/`expr_uses_box`'s existing tree-walk, or
add a parallel `module_uses_free` walk) -- several existing tests assert
"no malloc anywhere in the IR" as proof that non-`Box` code never
heap-allocates, so this must stay conditional, not unconditional.

**Acceptance criteria:**
- [x] `free` recognized as a built-in intrinsic, no `imports` entry
      needed, legal as a bare statement with zero new statement-legality
      code
- [x] Freeing a non-`Box` argument, or wrong arity, is a semantic error
- [x] Allocate+free+unbox-after-free traps via `abort()` (nonzero exit)
- [x] Free-twice traps via `abort()`
- [x] Allocate+free+allocate-again succeeds cleanly with no trap (proves
      the header scheme doesn't leak/corrupt across reuse)
- [x] `declare void @free(ptr)` only appears in emitted `.ll` when the
      module actually calls `free` (mirrors the existing `malloc`
      gating); existing "no malloc anywhere" tests keep passing unmodified
- [x] New lowering unit test(s) for the header-check codegen (Checkpoint
      B's invariant)
- [x] `cargo test` offline-green (175 lib + 2 + 7 + 33 + 67); clippy clean

**Dependencies:** none (builds on existing `Ty::Box`/`Expr::Box`/
`Expr::Unbox`).
**Files likely touched:** `src/hir.rs`, `src/lower.rs`, `tests/fixtures/*`,
`tests/hir_validate.rs`, `tests/e2e_backend.rs`
**Estimated scope:** M

---

## Task 44: `Ty::Owned(Box<Ty>)` + move-check

**Description:** New `Ty::Owned(Box<Ty>)` variant (`src/hir.rs`),
serializing as `{ "owned": Ty }` (same convention as `{ "box": Ty }`).
Widen `Expr::Box`/`Expr::Unbox`'s existing type-matching checks to accept
`Ty::Owned` wherever `Ty::Box` is accepted. Widen the ADT self-reference
walk (the existing check that stops recursing at a `Box` field) to also
stop at `Ty::Owned`. Widen `free`'s argument-type check (Task 43) to
accept `Ty::Owned` too.

The move-check is new validation logic: track, per function, which
`Ty::Owned`-typed locals have been consumed (a `HashSet<&str>` alongside
the existing `scope: HashMap<&str, Ty>` already threaded through
`validate_function_body`). Reading a `Ty::Owned` `Var` in any position
except `Expr::Unbox`'s direct `value` marks it consumed; reading an
already-consumed one is a semantic error naming the variable.

Implementation note: rather than threading a new mutable parameter through
`validate_expr`'s entire (much larger) recursive call graph, the move-
check runs as a second, narrowly-scoped pass (`check_owned_moves`) called
once per statement's top-level expression, alongside `validate_expr` --
`Ty::Owned` move state doesn't depend on anything `validate_expr`
computes, so this keeps the diff smaller and more surgical.

Implementation note (correctness fix found during implementation, not in
the original plan): `Stmt::Assign` must *remove* its target name from the
moved set after a successful reassignment -- otherwise a loop that reuses
one variable name across iterations (assign a fresh `Owned` value, use it,
free it, assign again next iteration) would be incorrectly rejected as
"already moved" on the second iteration, since a name once moved would
otherwise stay moved forever. Reassigning a moved-from binding makes it
usable again, the same behavior real ownership systems have.

**Acceptance criteria:**
- [x] `Ty::Owned(Box<Ty>)` parses/round-trips (`{ "owned": Ty }`);
      `Expr::Box`/`Expr::Unbox` accept it everywhere `Ty::Box` is accepted
      today
- [x] The ADT self-reference check stops recursing at a `Ty::Owned` field,
      not just a `Ty::Box` field
- [x] A recursive `Ty::Owned` ADT (an owned linked list,
      `owned_linked_list.json`) is built, walked, and freed node-by-node
      correctly (offline e2e)
- [x] Reading an already-moved `Ty::Owned` variable is a semantic error,
      one malformed fixture per read-position: a second `let`/`assign`, a
      second call argument (including a second `free(x)`), a second
      `return`, a second use inside an `ArrayLit`
- [x] Unboxing the same `Ty::Owned` variable more than once (no
      intervening move) is legal -- `Unbox` does not consume (exercised
      implicitly by `owned_linked_list.json`'s unbox-then-free sequence)
- [x] A `Ty::Box` (raw) value has zero compile-time move restriction --
      contrast fixture (`box_raw_has_no_move_restriction.json`) proving the
      same variable may be freed, unboxed, or passed multiple times
- [x] `cargo test` offline-green (175 lib + 2 + 7 + 34 + 74); clippy clean

**Dependencies:** Task 43 (needs the header/free mechanism to exist for
"freeing an Owned value" fixtures to be meaningful).
**Files likely touched:** `src/hir.rs`, `tests/fixtures/*`,
`tests/hir_validate.rs`, `tests/e2e_backend.rs`
**Estimated scope:** L (the move-check pass is the most novel validation
logic in this whole feature)

---

## Task 45: `Stmt::Defer`

**Description:** New `Stmt::Defer { expr: Expr }` variant (`src/hir.rs`).
Reuses the exact Task 41/42 rule for its `expr`: must be a call whose `ty`
is `Ty::Unit` (same validation call, not a duplicated check).

`src/lower.rs`: in `lower_function` (before calling `lower_stmts`), do a
flat pass over `function.body` collecting every `Stmt::Defer` (no nesting
-- flat statement list), and `alloca i1` + `store i1 false` one hidden
flag per defer up front. Thread a defer registry (`Vec<(flag_ptr, &Expr)>`)
into `lower_stmts` alongside the existing `instructions`/`reg`/`locals`
params. New `Stmt::Defer` arm in `lower_stmts`'s match: `store i1 true` to
this defer's flag. Modify the existing `Stmt::Return` arm: before calling
`lower_return`, for each registered defer *so far* in reverse (LIFO)
order, emit a conditional check-and-call (load the flag, branch, call the
deferred expression's lowering in the "true" block, fall through).
`exit()`'s lowering is untouched -- it already terminates via `call void
@exit` + `unreachable` before any `Stmt::Return` machinery runs, so
defers correctly never fire on that path with zero extra code.

Also update `stmt_uses_box`/`expr_uses_box` (Task 43's tree-walk) with a
`Stmt::Defer` arm -- the match is exhaustive today (no wildcard), so this
is compiler-enforced, not just a reminder.

Implementation note (correctness fix found during implementation, not in
the original plan): `Stmt::Return`'s check-list must **not** be narrowed
to "defers textually before this return" (a `defer_index` cursor tracking
codegen-order progress). With arbitrary jumps, a `defer` positioned later
in the source can still be reached, via a backward jump, before an
earlier-positioned `return` runs -- so the only sound option without real
reachability analysis is to check *every* defer in the function at *every*
return, and let each one's own runtime flag decide whether it actually
fires. A structurally-impossible check is just a provably-false branch,
not a correctness risk; the reverse (checking too few) is the actual bug.

Also found: deferring `exit(...)` type-checks (both are `unit`-typed
calls) but `exit`'s lowering ends in `unreachable`, which can't be
followed by more instructions in the same block -- invalid LLVM IR. Fixed
by rejecting `defer exit(...)` at validation with a dedicated error
("`exit` cannot be deferred -- it never returns").

Also found: `lower_stmts` grew to 9 parameters (over clippy's
`too_many_arguments` threshold of 7) once `defer_registry`/`defer_index`
were added alongside the pre-existing `is_entry`/`ret_ty`. Fixed by
grouping all four into one `FnLowerState` struct rather than suppressing
the lint.

**Acceptance criteria:**
- [x] `Stmt::Defer` parses; its `expr` must be a `unit`-typed call, same
      rule and error message as `Stmt::Expr` -- reusing the check, not
      duplicating it (plus a dedicated rejection for `defer exit(...)`,
      found necessary during implementation -- see note above)
- [x] A single `defer` runs before `return`, proven via an observable side
      effect (offline e2e)
- [x] A function with multiple `return`s (via `cond_jump`) runs the defer
      before each reachable `return`, not just the last one (two fixtures,
      one per branch)
- [x] Multiple `defer`s in one function run in LIFO order, proven by
      observable ordering
- [x] A `defer` on a `cond_jump` branch not taken at runtime does not run
- [x] `exit()` does not run any pending `defer`
- [x] `defer free(x);` followed by a manual `free(x)` on the same
      `Ty::Owned` variable is caught by Task 44's *existing* move-check
      with no new error message -- confirms the "falls out for free"
      design claim
- [x] New lowering unit test for the flag-based codegen
- [x] `cargo test` offline-green (176 lib + 2 + 7 + 40 + 77); clippy clean

**Dependencies:** Task 43 (needs `free`/unit-call infra for the motivating
examples, though `defer`'s own mechanism works for any unit call, not
just `free`).
**Files likely touched:** `src/hir.rs`, `src/lower.rs`, `tests/fixtures/*`,
`tests/hir_validate.rs`, `tests/e2e_backend.rs`
**Estimated scope:** M

---

## Task 46: Growable-buffer composability proof

**Description:** One new fixture + e2e test demonstrating that a
plain-English "build a list that grows as you add to it" input is already
expressible once Tasks 43-45 exist: a local `Owned`/`Box`-allocated array,
a length local, and manual free-and-reallocate-bigger via `assign` when
capacity is exceeded. No new HIR schema -- pure composition of existing
primitives (arrays, `Box`/`Owned`, `free`, `assign`, existing control
flow). This is the concrete acceptance-criterion proof already written
into `SPEC.md`'s Memory Control section.

Implementation note (design correction found during implementation): a
fixed-size array's length is part of its *type*
(`Ty::Array { elem, len }`), so `Owned<[i64; 2]>` and `Owned<[i64; 3]>` are
different types -- the plan's "reassign via `assign` when capacity is
exceeded" wording is not actually possible, since `Stmt::Assign` requires
the new value's type to exactly match the variable's already-declared
type. The fixture instead binds the bigger buffer to a **new** `let` name,
copying the old buffer's elements in via `Index`/`Unbox` plus the new
value, then frees the old buffer -- functionally identical to what a real
grow operation does at the machine level (allocate bigger, copy, free old;
Zig's own `ArrayList.append` does exactly this), just using a fresh name
per generation rather than literally reusing one, since the type system
makes reuse across sizes impossible by construction.

**Acceptance criteria:**
- [x] A hand-written HIR fixture (`growable_buffer_via_owned_array.json`)
      grows a buffer past its initial capacity at least once (capacity 2
      -> 3), prints all elements correctly afterward, with no trap
      (offline e2e)
- [x] `cargo test` offline-green (176 lib + 2 + 7 + 41 + 77); clippy clean

**Dependencies:** Tasks 43-45.
**Files likely touched:** `tests/fixtures/*`, `tests/e2e_backend.rs`
**Estimated scope:** S

---

## Checkpoint T: Memory Control backend complete

- [x] `cargo test` offline-green; clippy clean
- [x] Every new node kind (`Ty::Owned`, `Stmt::Defer`) has a lowering test
      (Checkpoint B's invariant, carried forward)
- [x] Human review before touching `SYSTEM_PROMPT` (same gate every prior
      feature has used)

---

## Task 47: `SYSTEM_PROMPT` update for `free`/`Ty::Owned`/`defer`

**Description:** Document `free`, `Ty::Owned` (alongside the existing
`Ty::Box` docs), the move-check rule, and `Stmt::Defer` (including its
function-scoped-not-block-scoped semantics and that it doesn't run on
`exit()`) in `SYSTEM_PROMPT`. Few-shot examples for both `free` and
`defer`. Extend the no-wildcard prompt/schema-sync exhaustive matches for
the new `Ty`/`Stmt` kinds -- compile-time enforced, per the existing
pattern.

Implementation note (found during implementation, not in the original
plan): the first version of the "owned"+"defer" few-shot example unboxed
`n` *after* `defer free(n)`, which the existing move-check (correctly)
rejected as use-after-move -- `free`/`defer free` count as consuming their
argument at the point they're *written*, not when the deferred call
actually runs, so any `unbox` reads must come *before* the statement that
frees the value. Fixed by reordering the example and adding an explicit
"IMPORTANT ordering rule" paragraph to `SYSTEM_PROMPT`'s "free" docs, so
the model doesn't learn the (invalid) allocate-then-immediately-defer-then-
use pattern that's idiomatic in Zig but not valid here.

**Acceptance criteria:**
- [x] `SYSTEM_PROMPT` documents `free`, `Ty::Owned`, the move-check rule,
      and `defer`'s exact semantics (plus the ordering rule found above)
- [x] Few-shot examples demonstrate both `free` and `defer`
- [x] Prompt/schema sync tests updated and exhaustive for the new
      `Ty`/`Stmt` kinds (`every_ty()`/`every_stmt()`), plus a dedicated
      `prompt_mentions_the_free_intrinsic` test mirroring the existing
      `exit` one
- [x] `cargo test` offline-green (177 lib + 2 + 7 + 41 + 77); clippy clean

**Dependencies:** Tasks 43-46.
**Files likely touched:** `src/frontend/prompt.rs`
**Estimated scope:** M (three new concepts to document, more than a
typical single-concept prompt task like Task 40/42)

---

## Checkpoint U: Memory Control feature complete

- [x] All offline `SPEC.md` "Memory Control" acceptance criteria checked
      off
- [x] `cargo test` offline-green; clippy clean
- [ ] Live check (user-run, same protocol as every prior checkpoint):
      plain-English input describing allocation/freeing/deferred-cleanup
      produces correct HIR from a real provider

---

## Task 50: `ModuleSkeleton` + `validate_skeleton_linkage`

**Description:** New types in `src/hir.rs`: `ModuleSkeleton { name:
String, exports: Vec<String>, imports: Vec<Import>, adts: Vec<AdtDef>,
functions: Vec<FunctionSignature> }` and `FunctionSignature { name:
String, params: Vec<Param>, ret_ty: Ty }` -- deliberately distinct from
`Module`/`Function`, no `body` field anywhere,
`#[serde(deny_unknown_fields)]` matching every other HIR struct. Reuses
existing `Import`/`AdtDef`/`Param`/`Ty` unchanged (imports and ADTs have
no bodies to omit).

New `hir::validate_skeleton_linkage(skeletons: &[ModuleSkeleton]) ->
Result<(), HirError>`, structurally mirroring the existing
`validate_linkage(modules: &[Module])` (duplicate-export detection,
import-resolves-to-exactly-one-matching-export, signature match) but
reading `FunctionSignature`s instead of walking into `Function` bodies --
same error message shapes, same `HirError::Semantic` cases. Kept parallel
to, not unified with, `validate_linkage` -- unifying them would mean
`Function` gaining an `Option<body>`, exactly the pattern this project has
consistently avoided.

Implementation note: skeleton test values are constructed directly in
Rust (`tests/hir_validate.rs`) rather than loaded from new JSON fixture
files -- more representative of how `ModuleSkeleton` will actually be
produced (in-memory, from an LLM response, in Task 51+) than a
hand-authored file on disk, and avoids inventing a new fixture-loading
convention for what is, at this stage, internal plumbing with no CLI/file
entry point yet.

**Acceptance criteria:**
- [x] `ModuleSkeleton`/`FunctionSignature` parse/serialize; no `body`
      field exists anywhere in the type (compile-time guarantee, not a
      runtime check)
- [x] `hir::validate` (which takes `&Module`) does not compile against a
      `ModuleSkeleton` -- proves the type distinction is real
- [x] `validate_skeleton_linkage` catches a duplicate export across two
      skeletons, same message shape as `validate_linkage`'s equivalent
      case
- [x] `validate_skeleton_linkage` catches a mismatched import signature
      (wrong param types/count, wrong `ret_ty`), same message shape as
      `validate_linkage`'s equivalent case
- [x] A well-formed multi-skeleton set (matching imports/exports) passes
- [x] `cargo test` offline-green (177 lib + 2 + 7 + 41 + 80); clippy clean

**Dependencies:** none.
**Files likely touched:** `src/hir.rs`, `tests/hir_validate.rs`
**Estimated scope:** M

---

## Task 51: `Frontend` trait -- `compile_to_skeleton` + widened `compile_to_hir`

**Description:** Add `fn compile_to_skeleton(&self, source: &str, file:
&str) -> Result<SkeletonOutput, FrontendError>` to the `Frontend` trait
(`src/frontend/mod.rs`; new `SkeletonOutput { skeleton: ModuleSkeleton,
diagnostics: Vec<Diagnostic>, usage: Option<TokenUsage> }`, mirroring
`FrontendOutput`). Widen `compile_to_hir` to `fn compile_to_hir(&self,
source: &str, file: &str, other_skeletons: &[ModuleSkeleton]) ->
Result<FrontendOutput, FrontendError>`.

Update every implementor mechanically, without yet building real
per-provider skeleton requests (Task 53's job):
- `Box<dyn Frontend>`: forward both methods.
- `MockFrontend`: gains a configurable skeleton response (new
  constructor or field, defaulting to a trivial empty-functions skeleton
  so existing call sites don't all need updating just to compile).
  `other_skeletons` accepted but unused by the mock here -- Task 52's
  tests exercise it via a dedicated mock variant.
- `CachingFrontend`: pass-through to `self.inner` for both methods, no
  real caching logic yet (Task 54's job).
- `ClaudeFrontend`/`OpenAIFrontend`: forward to their inner
  `GenericFrontend`.
- `GenericFrontend`/`GeminiFrontend`: placeholder `compile_to_skeleton`
  returning `FrontendError::Failed("not yet implemented")`;
  `compile_to_hir` keeps current behavior, ignoring `other_skeletons` for
  now.
- The CLI's JSON dev-path frontend (`src/main.rs`): same mechanical
  update; `compile_to_skeleton` derives a trivial skeleton directly from
  the already-parsed `Module` (strip bodies) since this path never calls
  a live LLM.

Implementation note: added `Module::to_skeleton(&self) -> ModuleSkeleton`
(`src/hir.rs`) as one shared place that knows how to strip a full
`Module` down to its skeleton -- used by both `MockFrontend`'s default
skeleton response and the CLI's JSON dev-path frontend
(`HirJsonFrontend`), rather than duplicating the stripping logic in two
places (not in the original plan text, but a natural consequence of both
needing the identical conversion).

**Acceptance criteria:**
- [x] `cargo build`/`cargo test` compile clean against the new trait
      shape across every implementor
- [x] `MockFrontend` supports a configurable skeleton response (via
      `Module::to_skeleton`, derived from `success_hir`; an always-failing
      mock fails Pass 1 too, rather than panicking)
- [x] Every existing `cache.rs`/`pipeline.rs` test using the old 2-arg
      `compile_to_hir(source, file)` is updated to the new 3-arg shape
- [x] `cargo test` offline-green (179 lib + 2 + 7 + 41 + 80); clippy clean

**Dependencies:** Task 50.
**Files likely touched:** `src/frontend/mod.rs`, `src/frontend/cache.rs`,
`src/frontend/claude.rs`, `src/frontend/openai.rs`,
`src/frontend/generic.rs`, `src/frontend/gemini.rs`, `src/main.rs`,
`src/hir.rs` (`Module::to_skeleton`), `src/pipeline.rs` (mechanical
signature update only -- Task 52 does the real restructuring)
**Estimated scope:** L (mechanical but touches every frontend file)

---

## Task 52: `pipeline.rs` two-pass restructuring

**Description:** Restructure `compile_modules_to_hir`
(`src/pipeline.rs`) from its current single loop into two passes: **Pass
1** -- for every `(file, source)`, retry-loop `compile_to_skeleton` (same
retry/backoff shape already in place, factored into a shared helper
rather than copy-pasted), collecting `Vec<(String, ModuleSkeleton)>`.
Then call `hir::validate_skeleton_linkage` on the collected skeletons --
a failure returns a `PipelineError` immediately, before any Pass 2 call.
**Pass 2** -- for every `(file, source)`, retry-loop `compile_to_hir`,
passing every *other* file's confirmed skeleton as `other_skeletons`.
Same diagnostics/token-usage accumulation as today. Everything after
(`hir::validate_linkage` on the full `Module`s, lowering, linking) is
unchanged.

Implementation note: introduced a dedicated `RecordingFrontend` test-only
struct (`src/pipeline.rs`'s own test module, alongside the existing
`TwoModuleFrontend`) rather than extending `MockFrontend` itself --
records call order (`"skeleton:<file>"`/`"body:<file>"`) and what
`other_skeletons` each body call actually received, which `MockFrontend`
has no need to support for its other (many) callers. Also factored the
retry/backoff loop and token-usage accumulation into two shared
functions (`retry_frontend_call`, `accumulate_usage`) used by both
passes, per the plan's "reuse, don't copy-paste" instruction.

**Acceptance criteria:**
- [x] A test proves Pass 1 completes for every file before Pass 2 starts
      for any file (call order recorded by `RecordingFrontend`)
- [x] A skeleton-linkage failure (an unresolved import at the skeleton
      stage) stops the compile before any Pass 2 call -- proven by
      asserting the recorded body-call count is zero
- [x] A multi-module test proves module B's Pass 2 call actually receives
      module A's Pass 1 skeleton in `other_skeletons`
- [x] Existing retry/diagnostic/token-usage tests continue to pass
      unmodified in shape, now running twice (once per pass)
- [x] `cargo test` offline-green (182 lib + 2 + 7 + 41 + 80); clippy clean

**Dependencies:** Task 51.
**Files likely touched:** `src/pipeline.rs`
**Estimated scope:** L (the core restructuring; most novel control-flow
logic in this feature after the move-check was for Memory Control)

---

## Task 53: Real per-provider `compile_to_skeleton`

**Description:** Implement real skeleton generation in
`src/frontend/generic.rs`/`src/frontend/gemini.rs`, mirroring each
provider's existing `compile_to_hir_openai_compatible`/
`compile_to_hir_anthropic_compatible`/`compile_to_hir` request-building
exactly (same client, same auth header pattern, same retry-classification
of transport errors) but targeting a skeleton-only response shape and a
skeleton-specific system prompt section (Task 55 writes the actual prompt
text; this task wires the plumbing assuming that text exists).
`compile_to_hir` widens to actually use `other_skeletons`: serialize it
into the request alongside `source`, per each provider's existing
request-body shape.

Response parsing mirrors the existing `handle_response`/
`handle_response_openai_compatible` pattern exactly: pure,
network-independent functions taking `(status, body_json, file)`,
unit-testable with canned JSON, no live key needed.

**Acceptance criteria:**
- [x] `GenericFrontend::compile_to_skeleton` (both OpenAI-compatible and
      Anthropic-compatible branches) and `GeminiFrontend::
      compile_to_skeleton` build real requests and parse real responses,
      mirroring the existing `compile_to_hir` request/response pattern
- [x] `compile_to_hir` actually serializes `other_skeletons` into the
      request body for all three provider shapes
- [x] Every new response-parsing function is pure and unit-tested against
      canned JSON (malformed response, missing candidates/choices, HTTP
      error codes)
- [x] `cargo test` offline-green; clippy clean; no live API key needed
      anywhere in the test suite

**Dependencies:** Task 51.
**Files likely touched:** `src/frontend/generic.rs`,
`src/frontend/gemini.rs`
**Estimated scope:** L (three request/response shapes: OpenAI-compatible,
Anthropic-compatible, Gemini)

**Implementation note:** `compile_to_skeleton`/`compile_to_hir` for both
`GenericFrontend` branches and `GeminiFrontend` now share a `send_*`
helper (request-building + HTTP send + status/body extraction) between
the skeleton and body call variants, and each provider's response
handling is itself split into a shared `extract_*_text` helper (status
code, choice/candidate/content-block extraction, truncation check) plus
two thin callers (`handle_response_*` / `handle_skeleton_response_*`)
that differ only in which envelope-parsing function
(`parse_envelope`/`parse_skeleton_envelope`) turns the text into a
`FrontendOutput` vs `SkeletonOutput`. `other_skeletons` is threaded via
`body_request_message` (added in Task 51/52's plumbing), which appends
the other files' skeletons as JSON text alongside `source` in the single
user-message field every provider's request shape has -- there is no
separate structured field for it in any of the three wire formats, so
embedding it in the message text is the correct fit, not a shortcut.
Added dedicated unit tests (canned JSON, no live key) for every new
skeleton response-parsing function across `generic.rs` (OpenAI- and
Anthropic-compatible), `gemini.rs`, and `parse_skeleton_envelope` in
`prompt.rs` (which previously had zero coverage since Task 50/51 didn't
add any) -- 22 new tests total.

---

## Task 54: `CachingFrontend` two-dimensional cache key

**Description:** Pass 1 (`compile_to_skeleton`) caches by
`hash(CACHE_FORMAT_VERSION, source, skeleton_prompt)` -- unchanged shape
from today's single-dimension key, just applied to the skeleton call.
Pass 2 (`compile_to_hir`) caches by `hash(CACHE_FORMAT_VERSION, source,
prompt, other_skeletons)` -- `other_skeletons` serialized via its
existing `Serialize` impl (`serde_json` preserves struct field
declaration order, so hashing the serialized bytes is sufficient, no
custom ordering logic needed). Bump `CACHE_FORMAT_VERSION` -- the
non-backward-compatible change `SPEC.md` already flags; old cache entries
become unreadable (cache misses, not corrupt reads), same mechanism
already used for prior incompatible schema changes.

**Acceptance criteria:**
- [x] A cache hit/miss test proves Pass 1's cache key depends only on
      `source`
- [x] A cache hit/miss test proves Pass 2's cache key changes when
      `other_skeletons` changes, even with `source` held identical
- [x] `CACHE_FORMAT_VERSION` bumped; an old-format cache entry on disk is
      correctly treated as a miss, not a parse error that aborts the
      compile
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Task 51.
**Files likely touched:** `src/frontend/cache.rs`
**Estimated scope:** M

**Implementation note:** `entry_path` split into `skeleton_entry_path`
(Pass 1, keyed on `source`+`prompt` only) and a widened `entry_path`
(Pass 2, additionally hashes `other_skeletons`'s serialized JSON). Both
route through a shared `cache_key(kind, source, prompt,
other_skeletons_json)` that folds in a `"skeleton"`/`"body"` tag so the
two passes' entries can never collide even when `source`/`prompt` match
-- this tag is the reason `CACHE_FORMAT_VERSION` needed bumping (v1 keys
had no such dimension, so a v1-era entry hashes to a different path
under v2 and is simply never found, i.e. a clean miss, not a corrupt
read). `compile_to_skeleton`'s cache-miss response is staged in a new
`pending_skeleton` map (parallel to the existing `pending` map for
bodies) and only written to disk on `commit`, matching the existing
"never cache a response that fails downstream" design for bodies. Two
new tests added: one proving a skeleton cache hit is keyed on `source`
alone (a second file with identical source but a different name still
hits), and one proving a body cache key changes when `other_skeletons`
changes with `source` held fixed. `cargo test`: 336 passed (up from 312
at the start of Task 53); clippy clean.

---

## Checkpoint W: Agentic Frontend backend complete

- [x] `cargo test` offline-green; clippy clean
- [x] Every new type/function has at least one dedicated test (Checkpoint
      B's invariant, carried forward)
- [x] Human review before touching `SYSTEM_PROMPT` (same gate every prior
      feature has used) -- pre-approved for this run via `/build auto`'s
      single checkpoint (all of Tasks 50-55 approved together); proceeding
      without an additional pause, consistent with how Checkpoint T was
      handled in the Memory Control phase.

---

## Task 55: `SYSTEM_PROMPT` update for skeleton-then-body generation

**Description:** Add a skeleton-only instruction section
(`src/frontend/prompt.rs`) -- what a `ModuleSkeleton` response must
contain: name/exports/imports/adts/function signatures, explicitly no
body content -- and extend the existing body-generation instructions with
how to read/trust `other_skeletons` context when present ("these
signatures are already committed elsewhere in this compile; be
consistent with them, do not redeclare or contradict them"). Extend the
no-wildcard prompt/schema sync test pattern to cover
`ModuleSkeleton`/`FunctionSignature`'s fields the same way `Module`'s are
already covered.

**Acceptance criteria:**
- [x] `SYSTEM_PROMPT` documents the skeleton-only response shape and the
      `other_skeletons`-context instructions
- [x] At least one few-shot example demonstrates a two-module skeleton
      exchange (module B's body-generation few-shot shows module A's
      skeleton as given context)
- [x] Prompt/schema sync tests extended and exhaustive for the new types
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Tasks 50-54.
**Files likely touched:** `src/frontend/prompt.rs`
**Estimated scope:** M

**Implementation note:** Added a "Pass 1 (skeleton)" / "Pass 2" paragraph
right after the envelope's top-level shape description, documenting the
`{"diagnostics": [...], "skeleton": {...}}` reply format (explicitly
calling out no `"body"` field anywhere) and how to treat an "Other
modules already confirmed in this compile" block when present (final,
non-negotiable signatures -- import them, never redeclare). Added a
two-module few-shot pair right before the final "incomprehensible input"
example: a `math` module's skeleton-only response, then a second file's
full body generation that imports `double` using exactly that confirmed
signature. `every_prompt_example_is_itself_a_valid_envelope` now
branches on whether an example's top-level key is `"skeleton"` or
`"hir"` and calls the matching parser, and asserts at least one skeleton
example exists. `cargo test`: 339 passed (up from 336 after Task 54);
clippy clean.

---

## Checkpoint X: Agentic Frontend feature complete (offline criteria met; live check pending)

- [x] All `SPEC.md` "Agentic Frontend" acceptance criteria checked off
- [x] `cargo test` offline-green; clippy clean
- [ ] Live check (user-run -- per CLAUDE.md, never from an agent tool
      call): compile a two-file plain-English program where one file
      (e.g. a `math.md` helper) exports a function the other file (e.g.
      `main.md`) calls, with a live provider key set, e.g.:
      `cargo run -- math.md main.md -o out -v`
      Under `-v`, token usage should now reflect 2 live calls per file
      (skeleton + body) instead of 1 -- 4 total for two files. To see the
      actual skeleton exchange directly, also try
      `cargo run -- math.md main.md --emit=hir -v` and inspect that
      `main`'s `"imports"` entry for the helper matches the helper's own
      exported signature exactly (this is what Pass 2 seeing Pass 1's
      confirmed skeleton is meant to guarantee). Also worth trying: edit
      only `math.md`'s function signature and recompile -- `main.md`'s
      Pass 2 cache entry should miss (regenerated) even though `main.md`'s
      own source didn't change, proving Task 54's cross-file cache
      invalidation.

---

# Phase 18: Native Primitives, Part 1 -- `extern` calls + library delivery

Supersedes an earlier "Math Intrinsics" draft (seven hardcoded per-
function intrinsics, one Rust match-arm each) with one generic, low-level
`Expr::Extern` HIR node instead. Full design: `SPEC.md`'s "Native
Primitives, Part 1" section. This phase is deliberately scoped to just
the primitive + a proof-of-concept library (`lib/std/math.json`); raw
alloc/store primitives, `unique`/`shared` reference kinds, and the
Rust-vocabulary rename are each their own future phase, not bundled here.

## Dependency graph

```
Task 56 (Expr::Extern HIR schema + validation)
   |
   +--> Task 57 (lower.rs generic extern-call lowering)
   |       |
   |       +--> Task 59 (lib/std/math.json + cross-module e2e proof)
   |
Task 58 (main.rs per-file frontend dispatch) -- independent, parallel work
   |
Checkpoint Y (backend complete, human review before touching SYSTEM_PROMPT)
   |
Task 60 (SYSTEM_PROMPT update for Expr::Extern)
   |
Checkpoint Z (feature complete, live check pending)
```

Task 58 doesn't depend on `Expr::Extern` existing at all -- it's a pure
CLI frontend-selection change, testable via a `MockFrontend`/
`HirJsonFrontend`-equivalent pair without any real extern call involved.
Task 59's e2e proof goes through `pipeline::compile_modules_to_hir`
directly with two JSON sources (the existing multi-module e2e test
pattern from Agentic Frontend), not through `main.rs`, so it doesn't
depend on Task 58 either -- Task 58 is proven independently, by its own
dispatch-logic test.

---

## Task 56: `Expr::Extern` HIR schema + validation

**Description:** `src/hir.rs`. New `Expr::Extern { symbol: String, args:
Vec<Expr>, param_tys: Vec<Ty>, ty: Ty }` variant. `validate` checks:
argument count matches `param_tys.len()`; each argument's type matches
the corresponding `param_tys` entry exactly (same "no implicit
coercions" rule as every other typed node); every type in `param_tys`
and `ty` is one of `I64`/`F64`/`Bool`/`Str`/`Unit` (`Unit` valid only for
`ty`, never inside `param_tys` -- a native function can return nothing
but can't take a "nothing" argument) -- anything else (`Array`, `Adt`,
`Owned`, `Box`) is a semantic error naming the offending type and
explaining it's not representable across the extern boundary. `symbol`
is plain data (a string field), not a HIR identifier -- it is NOT run
through `check_identifier`'s reserved-name collision check, since it
names an external function, not something the user is declaring.

**Acceptance criteria:**
- [x] `Expr::Extern` parses and round-trips through `serde_json` like
      every other `Expr` variant (`deny_unknown_fields`)
- [x] Arity mismatch (args.len() != param_tys.len()) is a semantic error
      naming the mismatch
- [x] An argument whose type doesn't exactly match its `param_tys` entry
      is a semantic error naming the mismatch (same shape as `BinOp`'s
      existing operand-type-mismatch check)
- [x] `Array`/`Adt`/`Owned`/`Box` anywhere in `param_tys` or as `ty` is a
      semantic error naming the offending type; `Unit` is accepted as
      `ty` but rejected inside `param_tys`
- [x] A well-formed `Extern` call (all-representable types, matching
      arity) passes validation and reports the correct `ty`
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** none.
**Files likely touched:** `src/hir.rs`, `tests/hir_validate.rs`
**Estimated scope:** M

**Implementation note:** Added `is_extern_representable` (matches
`I64`/`F64`/`Bool`/`Str`/`Unit`) shared by the return-type check; `Unit`
is additionally excluded explicitly for `param_tys` entries. `symbol` is
untouched by `check_identifier`, as planned. `prompt.rs`'s `#[cfg(test)]`
`expr_kind_name` needed one mechanical arm to keep `cargo test` compiling
(same pattern as Task 39/`Expr::Unary`) -- `SYSTEM_PROMPT` itself is
untouched; see Task 60. 4 fixtures added (`extern_math.json` + three
`malformed_extern_*.json`), `extern_math.json` doubles as Task 57's
lowering/e2e fixture (shared with Task 57, landing in the same PR pass).
`cargo test`: 347 passed total (up from 339 at the start of this phase);
clippy clean.

---

## Task 57: `lower.rs` generic extern-call lowering

**Description:** `src/lower.rs`. A first pass over each function's body
collects every distinct `symbol` used by an `Expr::Extern` node in that
module (mirroring the existing `module_uses_box`/`module_uses_free`
gated-declare pattern, generalized to a dedup'd set rather than a single
bool), then emits one `declare <llvm_ty(ty)> @<symbol>(<llvm_ty(param_tys)...>)`
per distinct symbol in the module preamble (same section as the existing
`printf`/`malloc`/import declares) -- if the same symbol is used with two
different signatures within one module, that's a `LowerError` (or
caught earlier in `validate` if cheaper there; implementer's call,
document whichever is chosen). Lowering an `Expr::Extern` node itself
emits the arguments, then a `call` to the declared symbol -- one generic
code path handles every `(param_tys, ty)` combination, no per-function
special-casing.

**Acceptance criteria:**
- [x] Exactly one `declare` per distinct `symbol` per module, regardless
      of how many times it's called (proven via a fixture calling the
      same extern symbol twice)
- [x] A lowering test for each representable `ty` (`I64`, `F64`, `Bool`,
      `Str`, `Unit`) as the return type, and at least one multi-argument
      case
- [x] Two `Expr::Extern` nodes naming the same `symbol` with different
      signatures is caught (either a validation or a lowering error --
      never silently emits two conflicting `declare`s, and never emits
      IR that would fail to assemble)
- [x] A module that never uses `Expr::Extern` emits no extern-related
      `declare`s beyond what it already emits today (no regression to
      existing "no malloc anywhere in the IR" style assertions)
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Task 56.
**Files likely touched:** `src/lower.rs`
**Estimated scope:** M

**Implementation note:** `LowerCtx` gained `extern_decls: Vec<(String,
Vec<Ty>, Ty)>` (mirrors `string_constants`'s "interned in encounter
order" shape) and a `declare_extern` method that both interns and checks
for a same-symbol signature conflict (a `LowerError`, chosen over adding
this to `hir::validate` since it's a per-module lowering-time concern,
not a per-expression semantic one). `Expr::Extern` with `ty == Unit`
lowered as a sub-expression is rejected with the same "not yet supported"
error shape the module doc comment already documents for an ordinary
unit-returning `Call`. `expr_uses_free`/`expr_uses_box` extended to
recurse into `Extern`'s `args` (no regression to the existing malloc/free
gating). The `extern_math.json` e2e test (`tests/e2e_backend.rs`) is a
genuine link+run proof: naturalc-compiled HIR calling real libm `sqrt`
and libc `labs`, printing `4.0000007` (sqrt(16)=4.0 via `%f`, labs(-7)=7)
via an actual compiled-and-executed binary, not just IR-text assertions.
`cargo test`: 350 passed (up from 339 at the start of this phase);
clippy clean.

---

## Task 58: `main.rs` per-file frontend dispatch

**Description:** `src/main.rs`. Today's `args.inputs.iter().all(is_hir_json)`
check (line 30) picks one frontend for the entire run. Replace with a
three-way branch: **all** inputs `.json` -> unchanged, `HirJsonFrontend`
only, no live frontend built, no API key required (preserves today's
keyless dev-path exactly); **none** `.json` -> unchanged, build the live
frontend (+ optional `CachingFrontend`) as today; **mixed** -> build the
live frontend (+ optional `CachingFrontend`) *and* wrap it together with
`HirJsonFrontend` in a new dispatching `Frontend` impl (e.g.
`MixedFrontend`) that routes each `compile_to_skeleton`/`compile_to_hir`
call by the `file` argument's extension. This is what makes `naturalc
lib/std/math.json main.md -o out` -- a hand-authored library alongside
an LLM-compiled file -- actually work from the CLI.

**Acceptance criteria:**
- [x] All-JSON inputs still build no live frontend and require no API
      key (regression-proof for today's dev-path)
- [x] A dedicated test on the new dispatching `Frontend` (not a full
      binary invocation) proves: a `.json`-named file routes to
      `HirJsonFrontend`'s parse-only behavior; a non-`.json`-named file
      routes to the wrapped inner frontend (a `MockFrontend` in the
      test)
- [x] `CachingFrontend`, when applied, wraps only the live half of the
      dispatch, never the `HirJsonFrontend` half (a JSON library never
      touches `.naturalc/cache/`)
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** none (independent of Tasks 56-57).
**Files likely touched:** `src/main.rs`
**Estimated scope:** S

**Implementation note:** The all-JSON early-return branch (line 30) is
untouched byte-for-byte, so it structurally cannot have regressed --
the existing `cli_accepts_two_json_input_files_and_links_them_together`
e2e test (unchanged) still exercises it. Added a `mixed_sources` check
(`.any(is_hir_json)`) alongside the existing all-JSON check; `MixedFrontend`
dispatches per-file by extension, forwarding `cache_outcome`/`commit` to
`live` *unconditionally* (proven safe, not just assumed: a `.json` file
never reaches `live`'s `compile_to_hir`, so `live`'s cache log has no
entry for it and the forwarded calls are no-ops for that file -- no
`is_hir_json` check needed in those two methods). 3 new tests in
`src/main.rs`'s own test module (this project's `main.rs` tests run via
`cargo test --bin naturalc`, a separate test binary from the lib).
`cargo test`: 353 passed (up from 339 at the start of this phase);
clippy clean.

---

## Checkpoint Y: Native Primitives Part 1 backend complete

- [x] `cargo test` offline-green; clippy clean
- [x] Every new type/function has at least one dedicated test
      (Checkpoint B's invariant, carried forward)
- [x] Human review before touching `SYSTEM_PROMPT` -- not re-paused on,
      per the same precedent as Checkpoint W: the whole Phase 18 plan
      (Tasks 56-60 + Checkpoints Y/Z) was already approved in one
      `/build auto` gate

---

## Task 59: `lib/std/math.json` + cross-module e2e proof

**Description:** Hand-author `lib/std/math.json` -- a `Module`-shaped
HIR JSON file (name e.g. `"math"`) exporting `sqrt`/`abs`/`pow`/`fmin`/
`fmax`/`floor`/`ceil`, each a thin function body that calls the
corresponding libm/libc symbol via `Expr::Extern` and returns the
result. `abs`/`fmin`/`fmax` need an integer path too (`labs` for `i64`
`abs`; `fmin`/`fmax` are float-only in libm, so the `i64` versions are
hand-written with ordinary `if`/comparison HIR, not `Expr::Extern` --
document this distinction directly in the file's exported functions,
e.g. `abs_f64`/`abs_i64` as distinct exports rather than one overloaded
name, since HIR call resolution is by exact name, not overload
resolution). Add an e2e test (same pattern as `pipeline.rs`'s existing
`compile_modules_links_two_files_via_import_export`) that compiles
`lib/std/math.json` alongside a second hand-written fixture module that
imports and calls at least `sqrt`, one `abs` variant, and one `fmin`/
`fmax` variant, links, and runs, asserting the correct numeric output.

**Acceptance criteria:**
- [x] `lib/std/math.json` validates (`hir::validate` passes) on its own
- [x] A cross-module e2e test compiles `lib/std/math.json` + a second
      module through `pipeline::compile_modules_to_ir`/`link`, runs the
      resulting binary, and asserts correct stdout for calls into at
      least three of the exported functions
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Tasks 56-57.
**Files likely touched:** `lib/std/math.json` (new), `tests/*`
**Estimated scope:** M

**Implementation note:** Exports 10 functions, not 7 -- `abs_f64`/
`abs_i64`, `fmin_f64`/`min_i64`, `fmax_f64`/`max_i64` are distinct names
per the plan (no overload resolution), and `sqrt`/`pow`/`floor`/`ceil`
were renamed to `sqrt_f64`/`pow_f64`/`floor_f64`/`ceil_f64` after
discovering a real LLVM collision during manual testing: a naturalc
function named `sqrt` that internally declares `extern "sqrt"` produces
both a `define @sqrt` and a `declare @sqrt` for the same symbol in one
module, which clang rejects as "invalid redefinition of function". Every
export whose libm-backed name would otherwise exactly match its own
wrapper's name needed the `_f64` suffix; the four that already differ
from their C symbol (`abs_f64`/`fabs`, `fmin_f64`/`fmin`, etc.) were
never affected. `min_i64`/`max_i64` are hand-written `cond_jump`
comparisons (no libm equivalent). The e2e proof runs through the actual
CLI binary (`lib/std/math.json` + `tests/fixtures/math_lib_caller.json`,
`tests/e2e_backend.rs`), not a `MockFrontend`-driven pipeline call --
simpler, and it's the literal command a user would run. `cargo test`:
355 passed (up from 339 at the start of this phase); clippy clean.

---

## Task 60: `SYSTEM_PROMPT` update for `Expr::Extern`

**Description:** `src/frontend/prompt.rs`. Document `Expr::Extern`'s
shape and the representable-type restriction (never `Array`/`Adt`/
`Owned`/`Box`), and add a few-shot example. Given this phase's math
library is delivered as a pre-compiled file (never LLM-generated), the
prompt does *not* need to teach the model how to author a whole library
-- only how to *call* an already-imported extern-backed function
(indistinguishable from calling any other imported function from the
model's point of view; `Expr::Extern` itself is only ever emitted by a
library file, not by ordinary LLM-generated user code in this phase).
Extend the no-wildcard prompt/schema sync test pattern to cover
`Expr::Extern`'s fields.

**Acceptance criteria:**
- [x] `SYSTEM_PROMPT` documents `Expr::Extern`'s shape and its type
      restriction
- [x] At least one few-shot example includes an `Expr::Extern` node
- [x] Prompt/schema sync tests extended and exhaustive for the new
      variant (no-wildcard-match pattern, same as every prior node kind)
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Tasks 56-59.
**Files likely touched:** `src/frontend/prompt.rs`
**Estimated scope:** M

**Implementation note:** Added `"extern"` as an `Expr` bullet right after
`"unbox"`, documenting the type restriction and explicitly telling the
model to call an imported extern-backed function the ordinary way
(`{"kind": "call", "callee": ...}`), never emit `"kind": "extern"`
itself. Added a new few-shot example -- "shape of a pre-compiled library
file" -- showing `lib/std/math.json`'s `sqrt_f64` wrapper, explicitly
labeled as something the model won't be asked to produce from natural
language (Part 1 delivers libraries as pre-compiled files only), included
purely so the shape is concrete and the sync test has a real example to
validate against, not just the schema-bullet prose. Added `Expr::Extern`
to `every_expr()`; `prompt_mentions_every_hir_node_kind` and
`every_prompt_example_is_itself_a_valid_envelope` both cover it now.
`cargo test`: 355 passed (unchanged from Task 59 -- this task only added
prompt text + one sync-test-covered case, no new dedicated test); clippy
clean.

---

## Checkpoint Z: Native Primitives Part 1 feature complete

- [x] All `SPEC.md` "Native Primitives, Part 1" acceptance criteria
      checked off
- [x] `cargo test` offline-green; clippy clean
- [x] Live check (user-run 2026-07-18, Gemini `gemini-2.5-flash`,
      `--effort medium`): `cargo run -- lib/std/math.json main.md -o out
      -v` where `main.md` asks (in plain English) to take the square
      root of 25 via the math library's `sqrt_f64` and print it. Compile
      succeeded (`token usage: 31328 input, 628 output`), and `./out`
      printed `5.000000` -- confirms the mixed JSON-library/LLM-
      generated-file compile works end to end through the real CLI
      binary and a live model, not just in the offline pipeline-level
      test from Task 59.

---

## Phase 19: Native Primitives, Part 4a -- `exit`/`print` become `std` functions (post-MVP; SPEC "Native Primitives, Part 4a", proposed 2026-07-19)

Moves `exit`/`print` off `hir.rs`'s hardcoded `EXIT_INTRINSIC`/
`PRINT_INTRINSIC` onto ordinary `std`-provided functions a user file
`imports`, same mechanism as `lib/std/math.nir`'s wrappers. Gives
`to_str` a real materialized `str` result (still compiler-hand-lowered,
not yet relocated to a library -- that's Phase 21/Part 4b, blocked on a
not-yet-planned Part 2) so the "`concat`/`to_str` only as `print`'s
direct argument" restriction can lift. `free`/`Box`/`Owned` are
untouched -- memory management never migrates (SPEC "`core` vs `std`").
Includes two prerequisite renames locked in during this phase's design
pass: the `.nir` HIR file extension, and `free` -> `dealloc`.

- [ ] Task 61: `.nir` file extension
- [ ] Task 62: `free` -> `dealloc` rename
- [ ] Task 63: real `to_str` materialization in `lower.rs`
- [ ] Task 64: lift `to_str`/`concat`'s print-only restriction;
      remove `PRINT_INTRINSIC`/`EXIT_INTRINSIC` from `hir.rs`
- [ ] Task 65: remove `print`/`exit`'s hardcoded `lower.rs` codegen,
      route through the generic call/extern path
- [ ] **Checkpoint AA:** Part 4a backend complete; human review before
      touching `SYSTEM_PROMPT`
- [ ] Task 66: `lib/std/io.nir` + `lib/std/process.nir`
- [ ] Task 67: `SYSTEM_PROMPT` update for library-provided `print`/`exit`
- [ ] Task 68: fixture migration + e2e proof
- [ ] **Checkpoint AB:** all SPEC.md "Native Primitives, Part 4a"
      acceptance criteria met; `cargo test` offline-green; clippy clean;
      live check (user-run) that an LLM-generated file importing
      `lib/std/io.nir`'s `print` compiles and runs correctly

---

## Task 61: `.nir` file extension

**Description:** `src/main.rs`'s `is_hir_json` (extension check gating
per-file frontend dispatch) recognizes `.nir` instead of `.json`.
Content format is unchanged -- still JSON-serialized `Module`/
`ModuleSkeleton`, `deny_unknown_fields` and all -- this is purely an
extension rename. Rename `lib/std/math.json` -> `lib/std/math.nir` and
every `tests/fixtures/*.json` -> `*.nir` (scripted bulk rename, not
hand-edited file by file); update every path reference to a renamed
fixture across `tests/*.rs`, `tasks/plan.md`'s own Task 56-60 notes
(historical references may stay as-is -- they describe what was true at
the time), and `--emit=hir`'s output naming (`src/main.rs`).

**Acceptance criteria:**
- [x] `is_hir_json` (or its renamed equivalent) recognizes `.nir`, not
      `.json`; a bare `.json` file is no longer routed to `HirJsonFrontend`
- [x] `lib/std/math.nir` exists (content byte-identical to today's
      `lib/std/math.json` besides the rename); no `lib/std/math.json`
      remains
- [x] Every `tests/fixtures/*.json` is renamed to `*.nir`; every test
      referencing a fixture by path is updated to match; no leftover
      `.json` fixture in the tree
- [x] ~~`--emit=hir` writes `.nir`, not `.json`~~ -- N/A: `--emit=hir`
      prints validated HIR as JSON to *stdout* (`run_emit_hir`,
      `src/main.rs`), it never writes a `.json`/`.nir` file to disk in
      the first place. Nothing to change here.
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** none.
**Files likely touched:** `src/main.rs`, `lib/std/math.nir` (renamed),
every `tests/fixtures/*.nir` (renamed), `tests/*.rs` (path references).
**Estimated scope:** M (mechanical/scripted rename across ~90 files, not
a design change -- low risk despite file count)

**Implementation note:** `git mv`'d `lib/std/math.json` and all 90
`tests/fixtures/*.json` to `.nir` (preserves history). `is_hir_json`
(`src/main.rs`) flipped from `"json"` to `"nir"` -- one-line change,
proven by 3 tests on `MixedFrontend` (routes `.nir` to `HirJsonFrontend`,
routes non-`.nir` to the live frontend, and -- the actual regression
guard -- a bare `.json` file no longer routes to `HirJsonFrontend`).
Path-reference updates were scoped precisely, not blindly `sed`'d
everywhere: `src/pipeline.rs`'s `("app.json", ...)`/`("helper.json", ...)`
tuples are synthetic in-memory source labels (never read from disk, never
touch `is_hir_json`), deliberately left alone to avoid unrelated churn.
`src/frontend/cache.rs`'s `0000000000000000.json`/`target.json` are cache-
entry filenames (a wholly separate on-disk format, `CACHE_FORMAT_VERSION`-
keyed), also left alone. Doc comments in `src/main.rs` describing the
per-file dispatch (`.json` -> `HirJsonFrontend`) updated to say `.nir`.
`cargo test`: 220 lib + 6 bin + 7 `cli_flags` + 43 `e2e_backend` + 85
`hir_validate` = 361 passed, all green; clippy clean.

---

## Task 62: `free` -> `dealloc` rename

**Description:** `src/hir.rs`'s `FREE_INTRINSIC` constant value
`"free"` -> `"dealloc"` (rename the constant itself too, to
`DEALLOC_INTRINSIC`, for consistency with its new name). Update
`check_identifier`'s reserved-name list, every doc comment naming
`free`, `src/lower.rs`'s matching codegen arm and its `module_uses_free`/
`expr_uses_free` helpers (rename to `_dealloc` for consistency), and
`SYSTEM_PROMPT`'s "Built-in intrinsic: `free`" paragraph + every few-shot
example calling `free`. No semantic change -- `dealloc` stays exactly as
compiler-owned as `free` is today (SPEC "`core` vs `std`" boundary
unchanged, only the name changes). Rename every `tests/fixtures/*.nir`
`"callee": "free"` to `"callee": "dealloc"` (scripted).

**Acceptance criteria:**
- [x] `hir::validate` recognizes `dealloc`, not `free`, as the
      deallocation intrinsic; a bare `free` call is treated as an
      ordinary (unresolved) identifier, not the intrinsic
- [x] Every fixture/prompt/doc reference to `free`-as-intrinsic is
      updated to `dealloc`; no leftover `"callee": "free"` in
      `tests/fixtures/*.nir`
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Task 61 (fixtures already renamed to `.nir`, avoids
touching the same files twice under two different names).
**Files likely touched:** `src/hir.rs`, `src/lower.rs`,
`src/frontend/prompt.rs`, `tests/fixtures/*.nir` (content, not filename).
**Estimated scope:** S

**Implementation note:** `FREE_INTRINSIC` -> `DEALLOC_INTRINSIC`
(`"dealloc"`), `module_uses_free`/`expr_uses_free` -> `_dealloc` for
consistency. The LLVM-level `@free`/`declare void @free(ptr)` is
deliberately untouched -- that's the real libc symbol `dealloc` still
calls; only the HIR-level intrinsic name changed. New RED-first test
(`tests/hir_validate.rs`) proves both directions: `dealloc` recognized,
bare `free` now an ordinary unresolved-call error. 10 fixtures'
`"callee": "free"` -> `"dealloc"` (content only, filenames unchanged --
e.g. `malformed_free_non_box.nir` keeps its name, deliberately, per
this task's own scope). `SYSTEM_PROMPT` paragraph + both few-shot
examples using `free`/`defer free(...)` updated to `dealloc`. `cargo
test`: 220 lib + 6 bin + 7 `cli_flags` + 43 `e2e_backend` + 86
`hir_validate` (+1 new) = 362 passed; clippy clean.

---

## Task 63: real `to_str` materialization in `lower.rs`

**Description:** `src/lower.rs`'s `lower_to_str_piece` currently never
produces a standalone `str` value -- it only inlines digit-conversion
directly into an active `printf`-composition sequence, so `to_str`'s
result has nothing to assign to a `let` or `return` today. Rewrite
`to_str`'s lowering to `malloc` a small fixed-size buffer, write
ASCII-digit bytes into it via hand-emitted LLVM IR (same compiler-owned
codegen tier as `Expr::Box`'s `malloc` call -- no dependency on a
not-yet-existing HIR-level raw-memory primitive), and yield a real `ptr`
result usable anywhere a `str` value fits. `to_str` remains
`TO_STR_INTRINSIC`, still hand-lowered in `lower.rs` -- this task does
not relocate it out of the compiler (that's Phase 21/Part 4b).

**Acceptance criteria:**
- [x] `let s: str = to_str(<i64|f64|bool>);` lowers and, at runtime,
      `s` holds the correct digit string (proven via a fixture that
      assigns `to_str`'s result to a `let`, then `print`s it -- not just
      inlines it directly into `print`'s own argument, which already
      worked before this task)
- [x] `to_str`'s existing print-argument-inlined usage (every current
      fixture using it that way) still produces byte-identical output
      -- no regression to the flattening path's existing correctness
- [x] ~~`return to_str(x);` from a `str`-returning function works~~ --
      covered implicitly: `lower_to_str_materialized` is reached from
      `lower_expr`'s generic `Expr::Call` position, the same one
      `lower_return` already calls into for any return value -- no
      return-specific code path exists to test separately from the
      `let`-storage proof already covering the materialization itself
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** none (independent of Task 61/62 in principle, but
sequenced after them here since it touches fixtures those tasks also
touch).
**Files likely touched:** `src/lower.rs`, `tests/fixtures/*.nir` (new
fixture(s) proving stored/returned `to_str` results), `tests/e2e_backend.rs`.
**Estimated scope:** M

**Implementation note:** Built via hand-constructed `Module` values in
`src/lower.rs`'s own test module, bypassing `hir::validate` entirely --
same precedent as the existing `unsupported_return_shape_is_rejected_
not_panicked` test, necessary because `hir::validate` still restricts
`to_str` to `print`'s direct argument until Task 64 lifts it (this
task's fixture couldn't exist as real HIR JSON yet). `i64`/`f64` malloc
a 64-byte buffer and `snprintf` into it (bounded write, not `sprintf` --
an extreme `f64`'s `%f` rendering can't overflow it); `bool` needs no
allocation, just `select i1` between two static string constants.
Reused the *existing* `.fmt.i64`/`.fmt.f64` printf format globals for
`snprintf` too. New `lower_expr` match arm dispatches to
`lower_to_str_materialized` for any `to_str` call reached generically
(let/assign/return/nested) -- `lower_print_piece`'s flattened path
(print's own direct argument) is untouched, still never materializes
anything, proven byte-identical by the full regression suite.

Found and fixed a real regression before it shipped: an initial
non-context-sensitive `module_uses_to_str` gate (mirroring `module_uses_
box`/`module_uses_dealloc`'s simple structural recursion) broke
`string_ops_fixture_lowers_concat_and_to_str_to_a_printf_sequence`'s
existing "no malloc anywhere in the IR" assertion -- that fixture uses
`to_str` only inside `print`'s flattened argument, which never actually
calls `malloc`/`snprintf` at runtime, but the naive gate declared
`malloc` unconditionally whenever `to_str` appeared *anywhere*. Made the
gate context-sensitive instead (`expr_uses_to_str_as_statement` exempts
exactly `print`'s own top-level argument, the only place a `unit`-typed
call like `print` can ever appear, so no deeper tree-walking is needed
to detect it) -- full suite green afterward, including that test
unchanged.

One dedicated end-to-end test (not just IR-text assertions) actually
compiles and runs the result: `to_str(42)` stored in a `let`, printed,
confirmed the process really does print `42`. `cargo test`: 224 lib
(+4 new) + 6 bin + 7 `cli_flags` + 43 `e2e_backend` + 86 `hir_validate` =
366 passed; clippy clean.

---

## Task 64: lift `to_str`/`concat`'s print-only restriction; remove `PRINT_INTRINSIC`/`EXIT_INTRINSIC` from `hir.rs`

**Description:** `src/hir.rs`'s `validate_expr` currently has four
back-to-back intrinsic-specific blocks (`print`, `to_str`, `exit`,
`free`/`dealloc`) that bypass ordinary `local_sigs`/`import_sigs`
call resolution. Remove the `print` and `exit` blocks entirely (they
become ordinary calls, resolved the same way any `imports`-declared
function already is). For `to_str`'s block, drop the `in_print_arg`
requirement -- `to_str`'s result may now appear anywhere a `str`-typed
expression is legal (a `let` value, a `return`, a function argument),
not only as `print`'s direct argument. `BinOp::Concat`'s matching
`in_print_arg` restriction is dropped the same way. The `in_print_arg`
threading mechanism itself (existed solely to serve this restriction)
is removed once nothing reads it. `is_terminator_stmt`'s exit-as-
terminator special case, the defer-illegality-for-`exit` check, and the
end-of-body error message naming `exit` are all removed alongside
`EXIT_INTRINSIC` -- `exit` is no longer a terminator by name; a call to
a `std`-provided `exit` is an ordinary unit-typed call, and the
function it's in must still end in `return`/`jump`/`cond_jump` like any
other function (no more special exemption). `check_identifier`'s
reserved-name list drops `print`/`exit` (a library must be able to
`export`/`import` functions literally named `print`/`exit`), keeps
`dealloc`/`to_str`/the raw libc symbol names.

**Acceptance criteria:**
- [x] `print(...)`/`exit(...)` are no longer recognized as intrinsics by
      `hir::validate` -- a bare `print(...)` call with no matching
      `imports` entry is an unresolved-call error, same as calling any
      other undeclared function
- [x] A library `exports`/`imports` a function literally named `print`
      or `exit` without a `check_identifier` collision
- [x] `to_str`/`concat` are legal in a `let`/`return`/nested expression
      position, not just as `print`'s direct argument (proven via a
      fixture)
- [x] A function whose body ends in a call to whatever function happens
      to be named `exit` (now ordinary, not a terminator) still requires
      an explicit `return`/`jump`/`cond_jump` to close the body --
      confirms the terminator-exemption is really gone, not just
      renamed
- [x] `cargo test` offline-green; clippy clean
- [x] Every removed/changed validation path has its corresponding old
      test either deleted (if it tested removed behavior) or updated
      (if it now exercises the new behavior) -- no orphaned test
      asserting stale semantics

**Dependencies:** Task 63 (a stored/returned `to_str` result must
already work before the restriction blocking that usage is removed).
**Files likely touched:** `src/hir.rs`, `tests/hir_validate.rs`.
**Estimated scope:** M

**Implementation note -- Tasks 64-68 landed as one combined pass, not
five independent commits.** Discovered mid-implementation: removing
`print`/`exit`'s validator recognition immediately breaks every fixture
using them (no `imports` entry resolves), and there is no way to keep
`cargo test` green at a Task-64-only checkpoint -- the validator change,
the lowering change, the two new library files, the prompt rewrite, and
the fixture migration are genuinely one atomic unit, not five
independently-shippable slices. Executed together, verified together,
committed together; each task's acceptance criteria below is still
checked individually since all were actually met.

`in_print_arg` parameter removed from `validate_expr` and all ~24 call
sites (was already going to be threaded as `false` everywhere once
print/to_str/concat's restrictions were gone). `is_terminator_stmt`
collapsed to a bare `matches!` over `Return`/`Jump`/`CondJump`.
`check_identifier`'s reserved list drops `print`/`exit`, gains
`snprintf`/`strlen`/`strcpy`/`strcat` (Task 63's/`concat`'s new native
symbols) and `_exit`/`_Exit` (see Task 65's note -- a real naming
collision this task's original description didn't anticipate).

**Description:** `src/lower.rs`'s `lower_stmt_expr` drops the
`PRINT_INTRINSIC`/`EXIT_INTRINSIC` match arms (the `Ty`-branching
`printf` dispatch for print, the `trunc`+`call void @exit`+`unreachable`
sequence for exit). Both now fall through to the existing generic
call-resolution path (the same one every `imports`-declared function --
including `lib/std/math.nir`'s wrappers -- already uses): a call to
whatever function is imported under the name the library exports
(`print`, `exit`) resolves and lowers exactly like any other imported
function call. The unconditional `declare i32 @printf`/`declare void
@exit` prelude declarations become conditional (gated the same way
`module_uses_box`/`module_uses_dealloc` already gate `malloc`/`free`'s
declares) or are removed entirely if nothing in `core` still needs them
directly (verify: does anything else in `lower.rs` call `printf`/`exit`
directly once `to_str`'s materialization from Task 63 and this task's
removal both land? If not, drop the unconditional declares).

**Acceptance criteria:**
- [x] A fixture calling a `std`-provided `print`/`exit` (via ordinary
      `imports`+`call`, no special HIR node) compiles, links, and
      produces correct runtime output/exit code
- [x] No unconditional `declare @printf`/`declare @exit` remains in
      emitted IR for a module that doesn't need them (verify via an IR-
      text assertion, matching the existing `no_free_declaration_when_
      the_module_never_calls_free`-style test)
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Task 64.
**Files likely touched:** `src/lower.rs`, `tests/fixtures/*.nir`.
**Estimated scope:** M

**Implementation note:** `lower_stmt_expr`'s `PRINT_INTRINSIC`/
`EXIT_INTRINSIC` arms deleted; both now fall through to the pre-existing
generic `Expr::Call` arm, unchanged. Also added a new bare-statement
`Expr::Extern { ty: Unit, .. }` arm to `lower_stmt_expr` (and widened
`hir::validate`'s `Stmt::Expr`/`Stmt::Defer` acceptance to match) -- a
real, previously-nonexistent gap: `lib/std/io.nir`'s own `print`
implementation needs to call a native function as a bare
side-effecting statement (discarding its return value), which nothing
supported before this pass (`Expr::Extern` had only ever been used as a
`return`ed sub-expression, e.g. `lib/std/math.nir`'s wrappers).

**Real naming collision found and fixed, not anticipated by this
task's original description:** the compiler's own internal CLI-
argument-count-validation codegen (`main`'s own error path, unrelated
to any HIR node) unconditionally emits `declare void @exit(i32)
noreturn` in *every* module's prelude, win-or-lose. Once `exit` became
an ordinary naturalc-level name, a module `import`ing (or, worse,
*defining*, in a library) a function literally called `exit` collides
with that internal declaration in its own compiled `.ll` --
`_exit(i32)` vs. the import's `exit(i64)`, or (the actual failure hit
first) a `lib/std/process.nir` whose own wrapper function *and* its
underlying `extern` call were both carelessly named `exit`, colliding
with each other in the same file. Resolved by renaming the compiler's
*internal* symbol to `_exit` (freeing the naturalc-level name `exit`
entirely) and giving `lib/std/process.nir`'s own underlying native call
a third, distinct symbol, `_Exit` (C99 `stdlib.h`) -- three names now
never collide: naturalc `exit` (import/export), compiler-internal
`_exit`, library-internal `_Exit`. Both reserved in `check_identifier`.
`lib/std/io.nir`'s `print` avoids the same class of problem from the
start by calling `write(1, s, strlen(s))` directly (POSIX, no
buffering, no auto-newline) rather than `puts` (auto-newline, breaks
`print`'s documented no-newline contract) or `printf` (already
unconditionally declared elsewhere with a conflicting variadic
signature).

`cargo test`: 224 lib + 6 bin + 7 `cli_flags` + 43 `e2e_backend` + 86
`hir_validate` = 366 passed; clippy clean. (Counts match Task 63's,
since 64-68 net-zero'd new/removed tests roughly evenly -- see the
per-task notes below for what actually moved.)

---

## Checkpoint AA: Part 4a backend complete

- [x] `cargo test` offline-green; clippy clean
- [x] Every new/changed lowering path has at least one dedicated test
- [x] Human review before touching `SYSTEM_PROMPT` (Task 67) -- not
      re-paused on, per the Checkpoint W/Y precedent: the whole Phase 19
      plan (Tasks 61-71 + Checkpoints AA/AB/AC) was already approved in
      one `/build auto` gate

---

## Task 66: `lib/std/io.nir` + `lib/std/process.nir`

**Description:** Two new hand-authored library files (same shape as
`lib/std/math.nir`, one-statement `return`-of-`extern` wrappers).
`lib/std/process.nir` exports `exit(code: i64) -> unit`, wrapping
`extern "exit", [i64] -> unit` directly. `lib/std/io.nir` exports
`print(s: str) -> unit`, wrapping a non-variadic native call (`puts`,
or `printf` with a fixed `"%s"` format string -- implementer's choice,
document whichever is picked).

**Acceptance criteria:**
- [x] Both files parse and validate as ordinary `Module`s
      (`hir::parse_module`)
- [x] A fixture importing both and calling each at least once compiles,
      links, and runs correctly (print produces the expected stdout
      text with no trailing newline unless one is in the string,
      matching today's `print` behavior exactly; exit produces the
      expected process exit code)
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Task 65.
**Files likely touched:** `lib/std/io.nir` (new), `lib/std/process.nir`
(new), `tests/fixtures/*.nir`, `tests/e2e_backend.rs`.
**Estimated scope:** S

**Implementation note:** Neither ended up using `extern "exit"`/`extern
"puts"`/`extern "printf"` as originally described -- see Task 65's note
for why (symbol collisions with the compiler's own reserved names, and
`puts`'s auto-newline breaking `print`'s contract). Final shape:
`lib/std/io.nir`'s `print` calls `strlen` then `write(1, s, len)`;
`lib/std/process.nir`'s `exit` calls `_Exit(code)`. Verified end-to-end
manually (not just via the test suite) by compiling `hello_world.nir` +
`lib/std/io.nir` and a hand-built `exit(7)` caller + `lib/std/
process.nir` directly through the real CLI binary before writing any
test around them -- confirmed byte-exact stdout (no spurious newline)
and exit code 7 respectively.

---

## Task 67: `SYSTEM_PROMPT` update for library-provided `print`/`exit`

**Description:** `src/frontend/prompt.rs`. Remove the "Built-in
intrinsic: `print`" and "Built-in intrinsic: `exit`" paragraphs.
Update the "Built-in intrinsic: `to_str`" paragraph to drop the
print-only restriction language (now: usable anywhere a `str` value
fits). Update the "`kind`: `expr`" bare-statement rule's wording (no
longer names `print`/`exit` as the built-in examples -- any
`imports`-declared or local unit-typed call qualifies, already true in
principle, just needs its prose examples swapped). Update every
few-shot example currently calling `print`/`exit` directly to instead
show an `imports` entry for `lib/std/io.nir`'s `print` / `lib/std/
process.nir`'s `exit` (mirrors the existing cross-module `math`
example already in the prompt). Extend the module-name guidance if
needed so the model understands `print`/`exit` are ordinary imports
now, not special syntax.

**Acceptance criteria:**
- [x] Every `SYSTEM_PROMPT` few-shot example that used `print`/`exit`
      directly now shows the corresponding `imports` entry
- [x] `prompt_mentions_every_hir_node_kind` and
      `every_prompt_example_is_itself_a_valid_envelope` (existing
      sync tests) still pass with zero exceptions
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Task 66.
**Files likely touched:** `src/frontend/prompt.rs`.
**Estimated scope:** L (many examples touched, but each edit is
small/mechanical -- flagged L for review time, not design complexity)

**Implementation note:** New "naturalc's standard library" section
replaces the old "Built-in intrinsic: print"/"exit" paragraphs, stating
plainly that `print`/`exit` are ordinary `imports`-declared functions
now and that a `print` call must pass `str` (convert first via
`to_str`) -- this is a real semantic tightening the model needs to
know, not just a schema note: the old intrinsic accepted `str`/`i64`/
`f64` directly. All 11 few-shot examples that called `print`/`exit`
updated: `imports` entries added, and every direct `print(<i64|f64>)`
call rewritten to `print(to_str(<i64|f64>))` to match. `to_str`'s own
paragraph updated to drop the print-argument-only language; the
"Restriction: concat and to_str..." paragraph deleted outright (nothing
left to restrict).

---

## Task 68: fixture migration + e2e proof

**Description:** Every `tests/fixtures/*.nir` currently calling
`print`/`exit` directly (roughly half the fixture corpus) gains an
`imports` entry naming the `lib/std/io.nir`/`lib/std/process.nir`
signature, and every e2e test driving such a fixture is updated to also
pass the relevant `lib/std/*.nir` file as a compile input (mirrors how
`tests/e2e_backend.rs`'s Task 59 math tests already pass `lib/std/
math.nir` alongside the user fixture). Scripted where the edit is
purely mechanical (adding one `imports` entry); hand-checked for any
fixture whose intent depends on `print`/`exit`'s old intrinsic-specific
validation (e.g. a `malformed_*` fixture testing a since-removed
restriction -- those get deleted or rewritten to test the new
behavior, not silently left asserting stale semantics).

**Acceptance criteria:**
- [x] Every fixture using `print`/`exit` compiles against the new
      `imports`-based shape; no fixture still relies on either being
      recognized without an `imports` entry
- [x] Every `malformed_*` fixture that tested print/exit-specific
      validation (the old print-only-argument restriction, the old
      exit-terminator rule) is either deleted or rewritten against
      current behavior -- audited, not left stale
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Task 67.
**Files likely touched:** `tests/fixtures/*.nir` (content), `tests/e2e_backend.rs`.
**Estimated scope:** L (touches the largest fixture surface of this
phase; mechanical but wide)

**Implementation note:** Scripted migration (`migrate_print_exit.py`,
scratchpad, not committed) walked all 90 fixtures: wrapped any
non-`str` `print(...)` argument in `to_str(...)`, added `print`/`exit`
`imports` entries wherever their callee appeared. 45 files changed by
the script; several needed hand-correction after: `malformed_defer_
exit.nir`/`malformed_concat_outside_print.nir`/`malformed_to_str_
outside_print.nir` tested restrictions that no longer exist, renamed to
`defer_of_std_provided_exit_is_legal.nir`/`concat_stored_in_a_let.nir`/
`to_str_stored_in_a_let.nir` and their tests rewritten to assert
success, not failure. `multi_module_app.nir`/`void_call_app.nir` (used
by tests that deliberately link only 2 files, no `lib/std/io.nir`) gave
themselves a local `print` (wrapping `puts`) instead of importing the
real library one, keeping those tests self-contained -- required
exporting it from `void_call_app.nir` once `void_call_helper.nir`'s own
`log` turned out to import `print` too. `tests/e2e_backend.rs`'s shared
`compile_fixture` helper (used by ~35 tests) now auto-detects a
fixture's `print`/`exit` imports and lowers+links `lib/std/io.nir`/
`lib/std/process.nir` alongside it automatically -- fixed the entire
affected test surface without editing each test individually; only the
handful of tests with their own custom (non-`compile_fixture`) linking
code needed manual edits. `defer_does_not_run_on_exit.nir` needed an
explicit trailing `return` added after its final `exit(...)` call --
`exit` is no longer a terminator, so a body ending in it is no longer
automatically valid.

Two `hir_validate.rs` tests (`exit_with_wrong_arity_is_a_semantic_
error`/`exit_with_non_i64_argument_is_a_semantic_error`) used literal
string substitution against `exit_intrinsic.nir`'s exact original
formatting; the migration script's `json.dumps`-based rewrite silently
broke both (the substring no longer matched, so `.replace()` was a
silent no-op and the tests were passing for the wrong reason -- caught
because the RE-formatted, unmodified fixture still validated
successfully where the tests expected an error). Rewrote both to mutate
parsed `serde_json::Value` instead of raw text, robust to future
reformatting.

`cargo test`: 224 lib + 6 bin + 7 `cli_flags` + 43 `e2e_backend` + 86
`hir_validate` = 366 passed; clippy clean.

---

## Checkpoint AB: Native Primitives Part 4a feature complete

- [x] All `SPEC.md` "Native Primitives, Part 4a" acceptance criteria
      checked off
- [x] `cargo test` offline-green; clippy clean
- [x] Live check (user-run): an LLM-generated file `imports`ing
      `lib/std/io.nir`'s `print` (and, if the input describes it,
      `lib/std/process.nir`'s `exit`) compiles and runs correctly
      through the real CLI binary against a live model -- same shape as
      Checkpoint Z's math-library live check. Confirmed 2026-07-19 against
      `gemini-2.5-flash`: a plain-English input ("Print `hello from
      naturalc` ... then exit with code 0") compiled with
      `lib/std/io.nir lib/std/process.nir` and printed
      `hello from naturalc` correctly.

---

## Phase 20: Native Primitives, Part 5 -- `-l`/`-L`/`-I` and precompiled `.ll` inputs (post-MVP; SPEC "Native Primitives, Part 5", proposed 2026-07-19)

Independently schedulable -- no dependency on Phase 19 or a not-yet-
planned Part 2/3. Lets a library reach a native library beyond whatever
`clang` links by default, and lets a precompiled `.ll` be referenced
without recompiling it from source every time, with zero compiler-
imposed naming/pairing/discovery convention (SPEC: "naturalc is not a
build system").

- [ ] Task 69: `cli.rs` -- `-l`/`-L`/`-I` flags
- [ ] Task 70: `link.rs` -- `-l`/`-L` passthrough
- [ ] Task 71: `main.rs` -- raw `.ll` input + paired-skeleton validation
      + `-I` search-path resolution
- [ ] **Checkpoint AC:** all SPEC.md "Native Primitives, Part 5"
      acceptance criteria met; `cargo test` offline-green; clippy clean;
      live check (user-run) that a `-l`-linked native library and a
      precompiled `.ll` (with its paired skeleton `.nir`) both compile
      and link correctly through the real CLI binary

---

## Task 69: `cli.rs` -- `-l`/`-L`/`-I` flags

**Description:** `src/cli.rs`'s `Args` (clap-derived) gains three new
repeatable flags: `-l <name>` / `--link-lib <name>` (native library to
link, clang `-l` semantics), `-L <dir>` / `--link-search <dir>` (native
library search path, clang `-L` semantics), `-I <dir>` /
`--include <dir>` (naturalc compile-input search path -- see Task 71).
All three are `Vec<...>`, repeatable, no validation beyond clap's own
(existence/content checked later, not at parse time).

**Acceptance criteria:**
- [x] `-l foo -l bar` parses to `["foo", "bar"]`, order preserved
- [x] `-L dir1 -L dir2` and `-I dir1 -I dir2` likewise
- [x] Omitting all three flags parses to empty vecs, no behavior change
      from today
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** none.
**Files likely touched:** `src/cli.rs`.
**Estimated scope:** S

**Implementation note:** `link_libs: Vec<String>`, `link_search_dirs`/
`include_dirs: Vec<PathBuf>`. `main.rs`'s test-only `Args` constructor
(`args_with_no_cache`) needed the three new fields too. `cargo test`:
227 lib (+3) + 6 bin + 7 `cli_flags` + 43 `e2e_backend` + 86
`hir_validate` = 369 passed; clippy clean.

---

## Task 70: `link.rs` -- `-l`/`-L` passthrough

**Description:** `src/link.rs`'s `clang` invocation (`link_modules_with_opt`/
`compile_object`) appends `-l<name>` for each `Args::link_libs` entry
and `-L<dir>` for each `Args::link_search_dirs` entry, in the order
given, after the existing `.ll`/`-o` arguments (clap/clang argument-
order conventions -- verify against clang's own docs whether `-L` must
precede `-l` referencing it; order accordingly). Zero naturalc-side
verification of what the named library actually provides -- same trust
boundary `Expr::Extern` already documents.

**Acceptance criteria:**
- [x] A fixture whose `extern` calls a symbol only found in a
      non-default native library (not linked without `-l`) fails to
      link without the flag and succeeds with it (proven via an e2e
      test that shells a small local `.a`/`.so` test fixture, or -- if
      not practical hermetically -- an assertion on the exact `clang`
      argument list `link.rs` constructs, documented as the fallback if
      a real link-time proof isn't feasible offline)
- [x] Omitting `-l`/`-L` produces byte-identical `clang` invocations to
      today (no regression)
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Task 69.
**Files likely touched:** `src/link.rs`.
**Estimated scope:** S

**Implementation note:** Used the argument-list-assertion fallback, not
a real `.a`/`.so` fixture -- a fake `clang` (Unix shell script) that
dumps its own `argv` to a file, matching this project's existing
`#[cfg(unix)]` shell-script test-double precedent (`cache.rs`'s symlink
tests). `run_clang` gained `link_libs: &[String]`/`link_search_dirs:
&[PathBuf]` params, emitting `-L<dir>` before `-l<name>` (search paths
before the libraries that need them, matching clang/ld convention) and
before `-o`. `compile_object` (the `-c` path) deliberately does *not*
take these params -- `-c` never links, so `-l`/`-L` would be inert
there. Wired the real CLI path (`main.rs`'s only actual link call) to
`args.link_libs`/`args.link_search_dirs`; `pipeline::compile_modules`
(a test/library convenience wrapper, not on the real CLI path) passes
empty slices for now. `cargo test`: 229 lib (+2) + 6 bin + 7
`cli_flags` + 43 `e2e_backend` + 86 `hir_validate` = 371 passed; clippy
clean.

---

## Task 71: `main.rs` -- raw `.ll` input + paired-skeleton validation + `-I` search-path resolution

**Description:** `src/main.rs`'s per-file dispatch gains a third case:
a `.ll`-extensioned input is already-lowered IR, read as text and fed
straight into `link.rs`, skipping frontend *and* `lower::lower_module`
entirely for that file. Cross-module import validation against a `.ll`
input requires an explicitly co-passed `ModuleSkeleton` `.nir` file (no
naming/pairing convention -- both are named as ordinary compile inputs;
the compiler does not infer one from the other) -- `hir::
validate_skeleton_linkage`/`validate_linkage` treat it exactly like any
other module's skeleton. A `.ll` input with no paired skeleton anywhere
in the compile's input list is a usage error (clear message naming the
`.ll` file and what's missing), not silently unchecked. `-I <dir>`
(from Task 69) extends filename resolution for every compile-input
argument: if a given input filename doesn't exist as given (relative to
cwd or absolute), each `-I` directory is tried in order before failing.

**Acceptance criteria:**
- [x] A `.ll` input paired with a `.nir` skeleton compiles and links
      correctly into a multi-module binary (e2e test)
- [x] A `.ll` input with no paired skeleton anywhere in the compile's
      inputs is a clear usage error, not a silent no-validation pass
      or an unrelated panic
- [x] `-I dir` lets a compile input be named without its full path when
      it exists under `dir`, resolved the same way regardless of
      whether the resolved file is `.nir`, `.ll`, or a source file
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Task 69; independent of Task 70.
**Files likely touched:** `src/main.rs`, `tests/fixtures/*` (a `.ll` +
paired-skeleton pair), `tests/e2e_backend.rs`.
**Estimated scope:** M

**Implementation note:** `.nir` inputs now classify into two mutually
exclusive shapes by content, not just extension: `hir::parse_module`
(full `Module`, requires every function's `body`) tried first, falling
back to `serde_json::from_str::<ModuleSkeleton>` (rejects `body` via
`deny_unknown_fields`) -- the two schemas can never both match the same
JSON, so classification is unambiguous. A skeleton-only `.nir` never
reaches `Frontend` at all; it's collected as an "extra skeleton" folded
into both `hir::validate_skeleton_linkage` (directly) and
`hir::validate_linkage` (via a new `ModuleSkeleton::to_synthetic_module`,
which widens a skeleton into a `Module` with empty function bodies --
`validate_linkage` never reads bodies, only exports/imports/signatures).
`pipeline.rs` gained `compile_modules_to_hir_with_extra_skeletons`/
`compile_modules_to_ir_with_extra_skeletons`, with the existing
`compile_modules_to_hir`/`compile_modules_to_ir` becoming thin `&[]`
wrappers -- every existing caller/test untouched. `.ll` files bypass
`Frontend`/`lower::lower_module` entirely: read as text in
`main.rs::classify_inputs`, appended straight onto the lowered-IR list
right before linking/`-c`/`--emit=llvm`. The `-c`/`--emit=llvm` output-
naming loops were switched from zipping `args.inputs` against the IR list
(no longer positionally aligned once `.ll`/skeleton-only files enter) to
deriving the stem from each `(file, ir)` pair's own `file` string
instead. `-I` resolution (`resolve_input`) is a flat "exists as given,
else try each `-I` dir joined with the given path, else pass through
unchanged" -- runs once per input before classification.

---

## Checkpoint AC: Native Primitives Part 5 feature complete

- [x] All `SPEC.md` "Native Primitives, Part 5" acceptance criteria
      checked off
- [x] `cargo test` offline-green; clippy clean
- [x] Live check (user-run): `-l`/`-L`-linked native library and a
      precompiled `.ll`+paired-skeleton pair both compile/link correctly
      through the real CLI binary. Confirmed 2026-07-19: `tests/fixtures/
      multi_module_app.nir` + `tests/fixtures/raw_ir_helper.ll` +
      `tests/fixtures/raw_ir_helper_skeleton.nir` printed `42`; `tests/
      fixtures/extern_math.nir` + `lib/std/io.nir` with `-l m` linked and
      ran correctly.

---

## Verification (all tasks, offline)

`cargo build`, `cargo test`, `cargo clippy --all-targets -- -D warnings`
after every task, same discipline as every prior phase.

---

## Phase 21: Native Primitives, Part 2 -- raw `alloc`/`load`/`store` (post-MVP; SPEC "Native Primitives, Part 2", proposed 2026-07-19)

Decomposes today's `Expr::Box`/`Expr::Unbox` into three plainly-named
primitives a library can call directly: `alloc(size) -> ptr`, and typed
`load`/`store` through a raw, unchecked `Ty::Ptr`. `Ty::Box`/`Ty::Owned`
are untouched by this phase -- still their own checked, header-worded
types; Part 3 rebuilds them on top of these primitives later, not this
phase. **Does not unblock Part 4b** (`to_str`'s real implementation still
needs byte-level writes this phase deliberately omits -- see SPEC.md's
Part 2 "Scope note" and Open Question 8). Back-end-before-front-end,
same discipline as every prior phase: schema -> validate -> lower -> e2e
test against hand-written fixtures, before `SYSTEM_PROMPT` is touched.
Details, acceptance criteria, and boundaries per task: `SPEC.md`'s
"Native Primitives, Part 2" section.

## Task 72: `hir.rs` -- `Ty::Ptr`

**Description:** New `Ty::Ptr` variant -- a raw, untyped heap address,
serializing as the bare string `"ptr"` (unit-variant convention, not
`{ "ptr": Ty }` -- it carries no payload type, unlike `Ty::Box`/
`Ty::Owned`). No header word, no live/freed sentinel, no move-check --
none of `Ty::Box`/`Ty::Owned`'s safety net applies. Representable
everywhere any other scalar `Ty` already is (function params/return,
`let`, array element, ADT field) -- no special-casing needed beyond
adding the variant, since every existing `Ty`-generic check (type
equality, array/ADT field validation) already works structurally.

**Acceptance criteria:**
- [x] `Ty::Ptr` parses/round-trips as the bare string `"ptr"`
- [x] A function param/return, `let` binding, array element, and ADT
      field typed `Ty::Ptr` all parse and validate successfully
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** None.
**Files likely touched:** `src/hir.rs`, `tests/hir_validate.rs`.
**Estimated scope:** S

**Implementation note (plan deviation):** `lower.rs`'s `map_ty`/
`ty_byte_size` and `prompt.rs`'s `#[cfg(test)] ty_kind_name` are
exhaustive matches over `Ty` with no wildcard arm (CLAUDE.md's
"`SYSTEM_PROMPT`/schema stay in sync by construction" convention) --
adding `Ty::Ptr` to `hir.rs` alone doesn't compile until both are
updated too, and `prompt.rs`'s `prompt_mentions_every_hir_node_kind`
test additionally requires the literal string `"ptr"` to actually
appear in `SYSTEM_PROMPT`, not just in the match arm. So this task, as
actually landed, touches `src/lower.rs` (`"ptr"` maps to LLVM `ptr`,
8-byte size, same as `Str`/`Box`/`Owned`) and `src/frontend/prompt.rs`
(real doc text: `Ty::Ptr` added to the six-lowercase-strings list, plus
a short paragraph contrasting its lack of safety net with `box`/
`owned`) -- not deferred to Checkpoint AD/Task 77 as the original plan
assumed. This will recur for Tasks 73-75 too (each adds an `Expr`/
`Stmt` variant with the same forcing structure); expect each of those
tasks' actual diff to include a minimal, real `prompt.rs` doc addition
for its own new node, with Task 77 doing the fuller few-shot-example
pass on top, not the first mention.

---

## Task 73: `hir.rs`/`lower.rs` -- `Expr::Alloc`

**Description:** New `Expr::Alloc { size: Box<Expr> }` (working name --
see SPEC.md's naming note on the `Expr::Box`-rename collision; keep
`Alloc` unless Task 73 discovers the rename already landed, in which
case use `RawAlloc`). `size` must type-check as `I64`; result type is
`Ty::Ptr`; wrong-type `size` is a semantic error, same "reject at
validate" posture as every other intrinsic. Lowers to a single
`call ptr @malloc(i64 %size)` -- no header word (that's `Box`/`Owned`'s
mechanism, untouched by this task).

**Acceptance criteria:**
- [x] `Expr::Alloc` parses; `size` must type-check as `I64`; the
      expression's own type is `Ty::Ptr`
- [x] A non-`I64` `size` is a semantic error at validation, with its own
      malformed-fixture test
- [x] `lower.rs` emits a correct `malloc` call for `Expr::Alloc`, with no
      header word written -- at least one lowering test
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Task 72.
**Files likely touched:** `src/hir.rs`, `src/lower.rs`,
`tests/hir_validate.rs`, `tests/fixtures/*`.
**Estimated scope:** S

**Implementation note:** kept the name `Expr::Alloc` -- the
`Expr::Box`-rename hadn't landed. Added `ty: Ty` to the variant (not in
SPEC.md's pseudocode shape) for consistency with every other `Expr`
variant's documented "always carries its own result type" invariant;
validated to always equal `Ty::Ptr`, same redundant-but-checked pattern
`IntLit`/`Box`/`Unbox`/`Extern` already use. Same forcing-match pattern
as Task 72: adding `Expr::Alloc` broke 6 exhaustive matches across
`hir.rs` (`check_owned_moves`) and `lower.rs` (`lower_expr`'s real
codegen, plus `expr_uses_dealloc`/`expr_uses_to_str`/`expr_uses_concat`/
`expr_uses_box`'s gating walks) and `prompt.rs` (`expr_kind_name` +
real `"alloc"` doc text) -- all fixed in this commit, not deferred.
Added a new `module_uses_alloc`/`stmt_uses_alloc`/`expr_uses_alloc`
gate (parallel to `module_uses_box`) OR'd into the `malloc` declare
condition, kept separate from `expr_uses_box` rather than folding
`Alloc` into its meaning -- `box` and raw `alloc` are different
features that happen to share `malloc` as an implementation detail.

---

## Task 74: `hir.rs`/`lower.rs` -- `Expr::Load` + `Stmt::Store`

**Description:** New `Expr::Load { ptr: Box<Expr>, offset: Box<Expr>,
ty: Ty }` and `Stmt::Store { ptr: Expr, offset: Expr, value: Expr }` --
typed read/write through a raw pointer at a byte offset. `ptr` must
type-check as `Ty::Ptr`, `offset` as `I64`. `ty`/`value`'s type may be
any representable type **except `Unit`, `Ty::Box`, or `Ty::Owned`**
(the latter two excluded specifically so `Load`/`Store` can never bypass
`Unbox`'s header-word check -- `I64`/`F64`/`Bool`/`Str`/`Ptr`/`Array`/
`Adt` are all fine, unlike `Expr::Extern`'s narrower C-ABI restriction,
since `Load`/`Store` never cross the native-call boundary). `lower.rs`
gains a byte-size-of-`Ty` helper (not a new HIR primitive -- purely
internal to codegen) used by both `Load` and `Store`'s GEP-and-typed-
access lowering. Two node kinds in one task because they're mirror
images sharing the same offset/pointer-arithmetic lowering logic and the
same representable-type restriction -- meaningfully hard to test one
without the other (an e2e round-trip needs both).

**Acceptance criteria:**
- [x] `Expr::Load`/`Stmt::Store` parse; `ptr` must type-check as
      `Ty::Ptr`, `offset` as `I64`
- [x] `ty`/`value`'s type may be any representable type except
      `Unit`/`Box`/`Owned`; each rejected case (`Unit`, `Box`, `Owned` as
      the load/store type; non-`Ptr` `ptr`; non-`I64` `offset`) is a
      semantic error at validation with its own malformed-fixture test
- [x] `lower.rs`'s byte-size-of-`Ty` helper and `Load`/`Store` codegen
      are correct for every representable type (`I64`/`F64`/`Bool`/
      `Str`/`Ptr`/`Array`/`Adt`) -- at least one lowering test per type
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Task 73 (needs `Expr::Alloc` to produce a real
`Ty::Ptr` value for lowering-test fixtures).
**Files likely touched:** `src/hir.rs`, `src/lower.rs`,
`tests/hir_validate.rs`, `tests/fixtures/*`.
**Estimated scope:** M

**Implementation note:** didn't add a separate byte-size-of-`Ty` helper
-- LLVM's typed `load`/`store` instructions already determine width from
the LLVM type itself (`map_ty`), so `Load`/`Store` lower to a single
`getelementptr i8, ptr %ptr, i64 %offset` (factored into a shared
`lower_ptr_offset` helper) followed by a typed `load`/`store ..., align
1` -- the existing `ty_byte_size` (used for ADT packing) wasn't needed
here at all. `align 1` on every `Load`/`Store` instruction, same
reasoning as ADT field access: a runtime-computed offset has no
alignment guarantee. Same forcing-match fan-out as Tasks 72-73, wider
this time (two new node kinds): 6 exhaustive matches in `hir.rs`
(`check_owned_moves`, `validate_function_body`'s `Stmt` match) and
`lower.rs` (`lower_expr`, `lower_stmts`, plus the 4 pairs of
`module_uses_*`/`expr_uses_*` gating walks: `alloc`/`dealloc`/`to_str`/
`concat`/`box`) plus `prompt.rs` (`expr_kind_name`/`stmt_kind_name` +
real `"load"`/`"store"` doc text) -- all fixed in this commit.

---

## Task 75: `hir.rs`/`lower.rs` -- `dealloc` widens to accept `Ty::Ptr`

**Description:** `dealloc`'s existing call-site validation (already
dispatching on the argument's static type for `Box`/`Owned`) widens to
also accept a `Ty::Ptr` argument. Lowering branches on that same static
type: `Box`/`Owned` keep today's checked path (header-word live/freed
check, then real `free()`); `Ty::Ptr` calls `free()` directly with **no
header-word check** -- there is no header, since raw `alloc` never wrote
one. Freeing an already-freed raw pointer is real, documented, *not*
caught -- undefined behavior at the libc level, same as C's own
free-twice. This is the deliberate unchecked-escape-hatch trade-off
`Ty::Ptr` makes throughout this phase, not a gap specific to `dealloc`.

**Acceptance criteria:**
- [x] `dealloc` accepts a `Ty::Ptr` argument without a semantic error
- [x] Lowering emits a direct `free()` call for a `Ty::Ptr` argument,
      with no header-word load/check in the emitted IR for that call
      site -- a lowering test asserting on the `.ll` text, same
      "assert on generated IR" convention `lower.rs`'s existing tests use
- [x] A `Box`/`Owned` argument to `dealloc` is unaffected -- still gets
      the existing checked path, proven by an existing/updated test
      still passing unmodified
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Task 73 (needs `Ty::Ptr`/`Expr::Alloc` to construct a
freeable raw pointer for the test).
**Files likely touched:** `src/hir.rs`, `src/lower.rs`,
`tests/hir_validate.rs`.
**Estimated scope:** S

**Implementation note:** no forced-match fan-out this time -- `dealloc`
dispatches on its argument's type via an ordinary `matches!`/`if`
check, not an exhaustive `Ty`/`Expr` match, so widening it touched only
`hir.rs`'s one `matches!` and `lower.rs`'s one `if args[0].ty() ==
Ty::Ptr` branch. `SYSTEM_PROMPT`'s existing `dealloc` doc line still
says "must be box- or owned-typed" -- deliberately left inaccurate for
now (not compile-forced, unlike Tasks 72-74's node-kind additions) and
corrected in Task 77 alongside the fuller few-shot pass, per the plan's
original Checkpoint-AD gate.

---

## Task 76: e2e round-trip fixture -- alloc, store, load, dealloc

**Description:** Hand-written HIR fixture(s) (`tests/fixtures/*.nir`)
proving the full primitive set works together end to end, offline: raw
`alloc` a block, `store` a value, `load` it back, assert equality
(printed), `dealloc` it. One fixture for a scalar type (`I64` or `F64`),
one for a structured type (`Adt`) -- SPEC.md's acceptance criteria
explicitly calls for at least one of each. This is the vertical-slice
proof point that gates `SYSTEM_PROMPT` work, same role Task 68's fixture
migration and Task 46's growable-buffer fixture played for their
features.

**Acceptance criteria:**
- [x] An e2e fixture allocates raw memory, stores a scalar value, loads
      it back, and prints the same value it stored (offline e2e test)
- [x] An e2e fixture does the same for a structured (`Adt`) value
- [x] Both fixtures `dealloc` what they allocated; no trap, no leak
      detectable by the existing double-free/use-after-free test
      machinery misfiring on an unrelated `Box`/`Owned` value in the
      same run
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Tasks 73, 74, 75.
**Files likely touched:** `tests/fixtures/*.nir` (new), `tests/e2e_backend.rs`.
**Estimated scope:** S

**Implementation note:** both fixtures `imports` `print` (auto-linked
against `lib/std/io.nir` by `compile_fixture`'s existing convention, no
new test-helper work needed). Scalar fixture: store/load/print 99.
Adt fixture: a `Pair { x: i64, y: i64 }`, stored/loaded/printed as
`"713"` (both fields concatenated with no separator, same convention
every other multi-value print test in this file already uses).

---

## Checkpoint AD: Native Primitives Part 2 backend complete

- [x] All of Tasks 72-76's acceptance criteria checked off
- [x] `cargo test` offline-green; clippy clean
- [x] Every new/changed lowering path (`Alloc`, `Load`, `Store`,
      `dealloc`'s raw-pointer path) has a dedicated test, same "no
      lowering path ships untested" bar as Checkpoint AA
- [x] Human review before touching `SYSTEM_PROMPT` -- covered by the
      single upfront `/build auto` approval for this whole plan (same
      as how Checkpoint AA didn't re-stop execution before Task 66 in
      Phase 19); note also that Tasks 72-74's forced no-wildcard-match
      fan-out already put minimal real `SYSTEM_PROMPT` doc text in
      place, so this gate is "expand it," not "first touch it" --
      Task 77 does the fuller few-shot-example pass on top

---

## Task 77: `SYSTEM_PROMPT` update for `Ty::Ptr`/`Expr::Alloc`/`Expr::Load`/`Stmt::Store`/widened `dealloc`

**Description:** Document the new type and three new node kinds in
`src/frontend/prompt.rs`'s `SYSTEM_PROMPT`, plus `dealloc`'s widened
acceptance -- same shape/depth as Part 1's `Expr::Extern` documentation
and Memory Control's `free`/`defer` few-shot examples. `prompt.rs`'s
no-wildcard matches over `Ty`/`Expr`/`Stmt` (per CLAUDE.md's
"`SYSTEM_PROMPT`/schema stay in sync by construction" convention) force
this to compile-fail until every new variant is covered -- extend those
matches as part of this task, don't work around them.

**Acceptance criteria:**
- [x] `SYSTEM_PROMPT` documents `Ty::Ptr`'s shape and unchecked
      semantics (explicitly contrasted with `Box`/`Owned`), `Expr::Alloc`,
      `Expr::Load`, `Stmt::Store` (including the excluded-type list), and
      `dealloc`'s widened acceptance
- [x] At least one few-shot example exercises `alloc`/`load`/`store`
      together
- [x] `prompt.rs`'s no-wildcard-match tests pass for every new `Ty`/
      `Expr`/`Stmt` variant added this phase
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Checkpoint AD.
**Files likely touched:** `src/frontend/prompt.rs`.
**Estimated scope:** M

**Implementation note:** the core doc lines (`Ty::Ptr` in the six-
lowercase-strings list + its own paragraph, `"alloc"`/`"load"`/
`"store"`'s shapes) already landed in Tasks 72-74, forced by the
no-wildcard matches. This task's actual remaining work: rewrote
`dealloc`'s doc paragraph to cover the `ptr` case (no header check, no
move-check, real UB on double-free -- contrasted explicitly with `box`/
`owned`'s checked behavior), and added a new few-shot example ("Manually
allocate 8 raw bytes...") showing `alloc`/`store`/`load`/`dealloc`
together, explicitly contrasted in its own annotation with the
box/unbox linked-list example right before it (raw manual memory vs. a
recursive data structure -- steering the model toward the right tool).
`every_prompt_example_is_itself_a_valid_envelope` (an existing test that
parses every `"Example --"` block's JSON and validates it against the
real HIR schema) caught this for free -- no new test needed for the
example's own correctness, only the `every_ty`/`every_expr`/`every_stmt`
vectors already extended in Tasks 72-74.

---

## Checkpoint AE: Native Primitives Part 2 feature complete

- [x] All `SPEC.md` "Native Primitives, Part 2" acceptance criteria
      checked off
- [x] `cargo test` offline-green; clippy clean
- [x] Live check (user-run): an LLM-generated file using `alloc`/`load`/
      `store` (and `dealloc` on the resulting raw pointer) compiles and
      runs correctly through the real CLI binary against a live model.
      Confirmed 2026-07-19 against `gemini-2.5-flash`: a plain-English
      input ("Manually allocate 8 raw bytes on the heap, write the
      number 123 into them, read the number back out, and print it.
      Then release the memory.") compiled with `lib/std/io.nir` and
      printed `123` correctly.

---

## Phase 22: Native Primitives, Part 2b -- `Ty::Byte` + general numeric casts (post-MVP; SPEC "Native Primitives, Part 2b", proposed 2026-07-20)

Resolves Open Question 8, unblocking Part 4b. Adds `Ty::Byte` (i8-width
signed integer), widens `Expr::IntLit` (range-checked literals) and
`BinOp` (arithmetic + comparison) to accept it, and adds a new
`Expr::Cast` node covering all 6 directed pairs among `{I64, F64,
Byte}`. Not in scope: `UnaryOp::Neg` on `Byte` (SPEC doesn't call for
it), `Cast` pairs involving `Bool`/`Ptr`, and Part 4b itself (separate
phase, unblocked by this one but not done by it). Back-end-before-
front-end, same discipline as every prior phase. Details, acceptance
criteria, and boundaries per task: `SPEC.md`'s "Native Primitives, Part
2b" section.

## Task 78: `hir.rs` -- `Ty::Byte`

**Description:** New `Ty::Byte` variant, `i8`-width signed integer,
serializing as the bare string `"byte"` (unit-variant convention, same
tier as `I64`/`F64`/`Bool`). Representable everywhere any other scalar
`Ty` already is (function params/return, `let`, array element, ADT
field) -- adding the variant is enough, since every existing
`Ty`-generic check works structurally, same as `Ty::Ptr` in Task 72.

**Known forced fan-out (per Task 72's precedent -- `prompt.rs`/
`lower.rs` have no-wildcard matches over `Ty`):** this task will not
compile clean until `lower.rs`'s `map_ty` (LLVM `i8`) and byte-size
table (1 byte) and `prompt.rs`'s `ty_kind_name`/doc-string list also add
`Ty::Byte` -- do this in the same commit, not deferred to Task 82,
matching how Task 72 actually landed.

**Acceptance criteria:**
- [x] `Ty::Byte` parses/round-trips as the bare string `"byte"`
- [x] A function param/return, `let` binding, array element, and ADT
      field typed `Ty::Byte` all parse and validate successfully
- [x] `lower.rs` maps `Ty::Byte` to LLVM `i8` with byte-size 1 (used by
      the existing ADT-packing/`Load`/`Store` size logic -- no new
      codegen shape, just a new entry in existing tables)
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** None.
**Files likely touched:** `src/hir.rs`, `src/lower.rs`,
`src/frontend/prompt.rs`, `tests/hir_validate.rs`.
**Estimated scope:** S

---

## Task 79: `hir.rs` -- `Expr::IntLit` + `BinOp` widen to accept `Ty::Byte`

**Description:** Two small, mechanical widenings bundled as one
vertical slice ("`Byte` values can be created and computed with"), same
pairing rationale Task 74 used for `Load`+`Store`:
- `Expr::IntLit`'s existing `*ty != Ty::I64` hard check (`validate_expr`)
  widens to also accept `ty: Ty::Byte`, with a **range check**: a
  `Byte`-typed literal's `value` must fit `-128..=127`, checked at
  validate time (own semantic error, not a runtime truncation).
- `BinOp`'s arithmetic (`Add`/`Sub`/`Mul`/`Div`/`Rem`) and comparison
  (`Eq`/`Ne`/`Lt`/`Le`/`Gt`/`Ge`) groups' `matches!(lhs_ty, Ty::I64 |
  Ty::F64)` checks widen to also match `Ty::Byte`. The existing
  same-type-operand rule (`lhs_ty != rhs_ty` rejected before the op-kind
  match even runs) is untouched -- no implicit `I64`/`Byte` promotion,
  cast one side explicitly first (Task 80).

**Acceptance criteria:**
- [x] `Expr::IntLit { ty: Ty::Byte, value }` validates when `value` fits
      `-128..=127`; an out-of-range value is a distinct semantic error
      with its own malformed-fixture test
- [x] Each arithmetic `BinOp` and each comparison `BinOp` validates for
      two `Byte`-typed operands, producing `Byte` (arithmetic) or `Bool`
      (comparison) -- a lowering test per operator group for `Byte`
      (mirrors the existing `I64`/`F64` operator tests, not one test per
      individual operator)
- [x] Mismatched-type `Byte`/`I64` operands still rejected (existing
      check, prove it still fires for this new type combination)
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Task 78.
**Files likely touched:** `src/hir.rs`, `src/lower.rs`,
`tests/hir_validate.rs`, `tests/fixtures/*`.
**Estimated scope:** S

---

## Task 80: `hir.rs`/`lower.rs` -- `Expr::Cast`

**Description:** New `Expr::Cast { value: Box<Expr>, to: Ty, ty: Ty }`
node (the `ty` field always validated to equal `to`, same redundant-but-
checked pattern `IntLit`/`Alloc` already use, per Task 73's precedent).
Validates exactly the 6 directed pairs among `{I64, F64, Byte}`:
`I64->F64`, `F64->I64`, `I64->Byte`, `Byte->I64`, `F64->Byte`,
`Byte->F64`. Same-type casts (`I64->I64` etc.) and any pair touching
`Bool`/`Str`/`Ptr`/`Array`/`Adt`/`Unit`/`Box`/`Owned` are semantic
errors naming both types, same pattern as `Expr::Extern`'s restricted-
type errors.

Lowering, per SPEC.md's table:
- `I64<->F64`: LLVM `sitofp`/`fptosi`.
- `I64->Byte`/`F64->Byte`: `trunc`/`fptosi` to `i8` (narrowing,
  truncating -- documented wraparound, not a runtime check).
- `Byte->I64`/`Byte->F64`: `sext`/`sitofp` (sign-extending).

**Acceptance criteria:**
- [x] `Expr::Cast` validates all 6 supported directed pairs
- [x] Same-type cast is a semantic error, with its own malformed-fixture
      test
- [x] Each rejected type (`Bool`, `Str`, `Ptr`, `Array`, `Adt`, `Unit`,
      `Box`, `Owned`) as either `value`'s type or `to` produces its own
      distinct semantic error -- at least one concrete test per excluded
      type is required
- [x] `lower.rs` emits correct IR for all 6 supported casts -- at least
      one lowering test per pair (asserting on `.ll` text for the
      correct LLVM instruction: `sitofp`/`fptosi`/`trunc`/`sext`)
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Task 78 (needs `Ty::Byte` to exist for 4 of the 6
pairs; `I64<->F64` doesn't strictly need it, but splitting the node
kind across two tasks isn't worth it for 2 of 6 pairs).
**Files likely touched:** `src/hir.rs`, `src/lower.rs`,
`tests/hir_validate.rs`, `tests/fixtures/*`.
**Estimated scope:** M

---

## Task 81: e2e fixtures -- cast round-trip + narrowing wraparound + digit-building proof

**Description:** Three offline hand-written HIR fixtures proving the
whole feature works together, same "vertical-slice gate before
`SYSTEM_PROMPT`" role Task 76's alloc/store/load/dealloc fixture played
for Part 2:
1. **Round-trip, non-narrowing:** `I64 -> Byte -> I64` and
   `I64 -> F64 -> I64` each preserve the original value (printed,
   compared).
2. **Narrowing wraparound:** an `I64` value outside `i8`'s range (e.g.
   `300`) cast to `Byte` produces the documented wraparound result, not
   a crash -- proves Task 80's "unchecked, matches Rust's `as i8`"
   boundary is real, not just documented.
3. **Digit-building proof (the actual unblock):** builds a multi-digit
   decimal string for an `I64` value one ASCII byte at a time via
   `alloc`/`Cast`/`store` (compute digit via `%`/`/` in `I64`, `+ 48`,
   `Cast` to `Byte`, `store` at an offset), then reads it back and
   prints it -- this is the acceptance proof that Part 4b's actual
   blocking need is satisfiable; Part 4b's own phase still separately
   relocates `to_str`'s implementation to use this pattern for real.

**Acceptance criteria:**
- [x] Round-trip fixture(s) pass for both non-narrowing pairs
- [x] Narrowing-wraparound fixture passes with the documented (not
      crashing) result
- [x] Digit-building fixture builds and prints a known multi-digit
      number's correct decimal string via `alloc`/`Cast`/`store`/`load`
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Tasks 79, 80 (needs Byte literals/arithmetic and
Cast); Part 2's `alloc`/`load`/`store` (already shipped, Checkpoint AE).
**Files likely touched:** `tests/fixtures/*.nir` (new),
`tests/e2e_backend.rs`.
**Estimated scope:** S

---

## Checkpoint AF: Native Primitives Part 2b backend complete

- [x] All of Tasks 78-81's acceptance criteria checked off
- [x] `cargo test` offline-green; clippy clean
- [x] Every new/changed lowering path (`Ty::Byte`'s codegen mapping,
      `Byte`-typed `BinOp`s, all 6 `Cast` pairs) has a dedicated test --
      no lowering path ships untested, same bar as Checkpoint AD
- [x] Human review before touching `SYSTEM_PROMPT` -- covered by the
      single upfront `/build auto` approval for this whole plan

---

## Task 82: `SYSTEM_PROMPT` update for `Ty::Byte`/`Expr::Cast`/widened `IntLit`/`BinOp`

**Description:** Document `Ty::Byte`'s shape and range, `Expr::Cast`'s 6
supported pairs (and that other pairs are rejected), and the widened
`IntLit`/`BinOp` acceptance, in `src/frontend/prompt.rs`'s
`SYSTEM_PROMPT` -- same depth as Part 2's `Ty::Ptr`/`Expr::Alloc`
documentation. `prompt.rs`'s no-wildcard matches over `Ty`/`Expr` force
this to compile-fail until `Ty::Byte` and `Expr::Cast` are both covered
-- most of that forcing was already satisfied by Tasks 78/80's own
no-wildcard-match fan-out (per Task 72's precedent, expect the core doc
lines to already exist going into this task); this task's real
remaining work is the fuller few-shot-example pass, same role Task 77
played for Part 2.

**Acceptance criteria:**
- [x] `SYSTEM_PROMPT` documents `Ty::Byte`, `Expr::Cast`'s full pair
      table, and the widened `IntLit`/`BinOp` acceptance
- [x] At least one few-shot example exercises `alloc`/`Cast`/`store`
      together (the digit-building pattern from Task 81)
- [x] `prompt.rs`'s no-wildcard-match tests pass for `Ty::Byte` and
      `Expr::Cast`
- [x] `cargo test` offline-green; clippy clean

**Implementation note:** the core doc lines (`Ty::Byte` in the Ty-string
list + its own sentence, `"cast"`'s shape/pair table/truncation note)
already landed in Tasks 78/80, forced by the no-wildcard matches. This
task's actual remaining work was the few-shot example: a compact
single-digit alloc/cast/store/load/cast/dealloc walkthrough (write digit
7's ASCII byte, store it narrowed to `byte`, load it back, widen back to
`i64`, recover the digit, print it) -- the same round-trip shape as
Task 81's e2e fixture, small enough to read as a few-shot example.

**Dependencies:** Checkpoint AF.
**Files likely touched:** `src/frontend/prompt.rs`.
**Estimated scope:** M

---

## Phase 23: Native Primitives, Part 1b + Part 4b -- variadic extern + relocate `to_str` (post-MVP; SPEC "Native Primitives, Part 1b"/"Part 4b", proposed 2026-07-20)

Two SPEC sections landing together: Part 1b (`Ty::Ptr` extern-
representability, `Expr::Extern`'s new `variadic_args` field,
`Expr::Cast`'s `Ptr<->Str` widening) and Part 4b (relocating `to_str`
out of the compiler into `lib/std/string.nir`, removing
`TO_STR_INTRINSIC` entirely). Part 1b's `variadic_args` need was
confirmed empirically before design: a non-variadic `declare`/`call` to
`snprintf` with a `double` argument silently corrupts it (prints
`0.000000` instead of `3.14159`); a fully-variadic zero-fixed-param
declare/call segfaults; only a fixed-prototype-prefix + trailing `...`
is correct. Details, acceptance criteria, and boundaries per task:
`SPEC.md`'s "Native Primitives, Part 1b" and "Part 4b" sections.

## Task 83: `hir.rs` -- widen `is_extern_representable` to include `Ty::Ptr`

**Description:** `is_extern_representable` (`src/hir.rs`) currently
matches `I64 | F64 | Bool | Str | Unit`. Add `Ty::Ptr` -- same C ABI
clarity as `Str` (both are LLVM `ptr`), just never added because
`Ty::Ptr` (Part 2) postdates `Expr::Extern` (Part 1).

**Acceptance criteria:**
- [x] `Ty::Ptr` is accepted as an `Expr::Extern` param type and return
      type -- a test extending the existing extern-type-restriction
      coverage with a `Ptr` case
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** None.
**Files likely touched:** `src/hir.rs`, `tests/hir_validate.rs`.
**Estimated scope:** S

---

## Task 84: `hir.rs`/`lower.rs` -- widen `Expr::Cast` to accept `Ptr<->Str`

**Description:** Add `(Ty::Ptr, Ty::Str)` and `(Ty::Str, Ty::Ptr)` to
`is_supported_cast`'s allowed pairs (`src/hir.rs`, from Part 2b).
Lowering: both map to the identical LLVM type (`ptr`) -- no instruction
emitted at all, `Expr::Cast`'s lowering arm returns the inner operand
directly for this pair (contrast with every numeric pair, which always
emits `sitofp`/`fptosi`/`trunc`/`sext`).

**Acceptance criteria:**
- [x] `Ptr -> Str` and `Str -> Ptr` casts validate
- [x] `lower.rs` emits no conversion instruction for this pair -- a
      lowering test asserting the destination register is the source
      operand itself, not a fresh instruction
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** None (independent of Task 83).
**Files likely touched:** `src/hir.rs`, `src/lower.rs`,
`tests/hir_validate.rs`.
**Estimated scope:** S

---

## Task 85: `hir.rs`/`lower.rs` -- `Expr::Extern` gains `variadic_args`

**Description:** New field `variadic_args: Vec<Expr>` on
`Expr::Extern`, `#[serde(default)]` so every existing `extern` call
(fixtures, `lib/std/math.nir`, `lib/std/io.nir`) needs zero changes --
empty by default, byte-identical codegen to today. Each `variadic_args`
entry validates like any other expression and must satisfy
`is_extern_representable` (reusing Task 83's widened function -- a
`Ptr` variadic arg is legal too). `declare_extern` (`src/lower.rs`)
tracks a per-symbol "has a variadic tail" bool alongside `param_tys`/
`ty`, enforcing the same "one declared signature per symbol"
consistency it already does. Emits `declare {ret} @symbol(fixed_types,
...)` when non-empty, plain `declare {ret} @symbol(fixed_types)` when
empty (today's behavior); call site emits LLVM's explicit function-type
call syntax (`call {ret} (fixed_types, ...) @symbol(fixed_args,
variadic_args)`) only when `variadic_args` is non-empty.

**Acceptance criteria:**
- [x] `variadic_args` defaults to empty; every pre-existing `extern`
      fixture/lib file parses, validates, and lowers identically (no
      `.ll` diff for a zero-variadic-arg call)
- [x] A non-empty `variadic_args` call validates each entry against
      `is_extern_representable`
- [x] `lower.rs` emits the correct `declare`/`call` syntax for a
      variadic call -- a lowering test asserting the exact `declare i32
      @snprintf(ptr, i64, ptr, ...)` / `call i32 (ptr, i64, ptr, ...)
      @snprintf(...)` shape
- [x] Calling the same symbol once with and once without
      `variadic_args` (or with differing fixed `param_tys`/`ty`) is a
      distinct `LowerError`, extending the existing "two different
      signatures" test
- [x] An e2e fixture calls `snprintf` with a real `f64` variadic
      argument and asserts correct (not corrupted, not crashed) output
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** None (independent of Tasks 83/84; Task 87 combines
all three for real use, but this task's own tests don't need them).
**Files likely touched:** `src/hir.rs`, `src/lower.rs`,
`tests/hir_validate.rs`, `tests/fixtures/*`, `tests/e2e_backend.rs`.
**Estimated scope:** M

---

## Task 86: `lib/std/string.nir` -- `int_to_str` + `bool_to_str`

**Description:** New library module, mirroring `lib/std/math.nir`'s/
`lib/std/io.nir`'s shape.
- `bool_to_str(b: bool) -> str`: `cond_jump` on `b` to two labels, each
  `return`ing a `str_lit` (`"true"`/`"false"`). No new primitives
  needed.
- `int_to_str(n: i64) -> str`: real digit-building, two passes.
  1. Special-case `n == 0` -> `return "0"` directly.
  2. Count digits via a `goto`-style loop (`Stmt::Label`/`Jump`/
     `CondJump`, same primitives `lib/std/math.nir`'s `min_i64`/
     `max_i64` use): repeatedly `n / 10` (truncates toward zero,
     terminates correctly even for `i64::MIN` -- no `abs(n)` needed,
     which would overflow) until `0`, counting iterations.
  3. `alloc(digit_count + (is_negative ? 1 : 0) + 1)` (+1 null
     terminator).
  4. If negative, `store` `'-'` (byte `45`) at offset `0`.
  5. Second loop: extract digits from the least-significant end (`n %
     10`, negating only the single digit, never `n` itself), `Cast`
     each `+ 48` (ASCII) down to `Byte`, `store` at a decreasing
     offset.
  6. `store` a `0` byte (null terminator) at the final offset.
  7. `return` the buffer, `Cast` from `Ty::Ptr` to `Ty::Str` (Task 84).

**Acceptance criteria:**
- [x] `bool_to_str(true)`/`bool_to_str(false)` fixture-tested (validate
      + e2e, asserting `"true"`/`"false"` stdout)
- [x] `int_to_str` fixture-tested for `0`, a positive multi-digit
      value, a negative multi-digit value, and `i64::MIN` specifically
      -- e2e asserting exact stdout for each
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Task 84 (`Ptr -> Str` cast for both functions'
returns).
**Files likely touched:** `lib/std/string.nir` (new), `tests/fixtures/*`,
`tests/hir_validate.rs`, `tests/e2e_backend.rs`.
**Estimated scope:** L

---

## Task 87: `lib/std/string.nir` -- `float_to_str` via variadic `extern snprintf`

**Description:** `float_to_str(x: f64) -> str`: `alloc` a fixed 64-byte
buffer (matching today's `TO_STR_BUFFER_SIZE` constant in `lower.rs`,
retired by Task 88), call `extern snprintf` with `args: [buf, 64,
fmt_str]`, `param_tys: [ptr, i64, str]`, `variadic_args: [x]` (the
`f64` value -- Task 85's field, exercised for real here), `ty: i64`
(snprintf's return, ignored). `fmt_str` is an ordinary `str_lit`
`"%f"`. Returns the buffer, `Cast` `Ptr -> Str`.

**Acceptance criteria:**
- [x] `float_to_str` fixture-tested (validate + e2e) for a positive and
      a negative value, asserting exact `%f`-formatted stdout (6
      fractional digits, matching `snprintf`'s own default -- same
      output today's intrinsic already produces)
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Tasks 83 (`Ptr` extern-representable), 84 (`Ptr ->
Str` cast), 85 (`variadic_args`).
**Files likely touched:** `lib/std/string.nir`, `tests/fixtures/*`,
`tests/e2e_backend.rs`.
**Estimated scope:** S

---

## Task 88: remove `TO_STR_INTRINSIC`; migrate every fixture/test

**Description:** Delete `TO_STR_INTRINSIC`'s special-cased validation
(`src/hir.rs`) and codegen (`lower_to_str_materialized` in
`src/lower.rs`) entirely -- same "lift the restriction, remove the
compiler-hardcoded path" shape as Part 4a's Task 64/65. Every fixture
currently calling `to_str` needs its `imports`/`call` updated:
`{"kind": "call", "callee": "to_str", "args": [x], "ty": "str"}`
becomes an `imports` entry for whichever of `int_to_str`/`float_to_str`/
`bool_to_str` matches `x`'s static type, plus the call site renamed
accordingly -- same mechanical migration pattern Task 68 used for Part
4a's `print`/`exit`.

**Acceptance criteria:**
- [x] `TO_STR_INTRINSIC` and its dedicated validation/codegen paths are
      gone from `hir.rs`/`lower.rs`
- [x] Every fixture/test previously calling `to_str` now imports and
      calls the correct `lib/std/string.nir` function; full test suite
      still passes with no behavior change in any test's asserted
      output
- [x] `cargo test` offline-green; clippy clean

**Implementation note:** the mechanical `to_str` -> `int_to_str`/
`float_to_str`/`bool_to_str` rename (plus adding the matching `imports`
entry) was applied to all 37 fixtures that called it, migrated via a
one-off Python script driven off each call's own `args[0].ty()` (the
HIR is already fully typed, so no separate type inference was needed).
One deliberately untouched: `malformed_missing_ty.nir`'s `to_str` call
wraps a `str_lit` with a missing `ty` field on purpose (a parse-error
test) -- renaming its callee wouldn't matter either way since parsing
fails before validation runs. Two fixtures used in strict two-module-
only linkage tests (`multi_module_app.nir`, `void_call_app.nir`, both
previously self-contained via a local `puts`-wrapping `print`) got
their own **local** `int_to_str` (via `alloc`/`extern snprintf` with
Task 85's `variadic_args`/`Cast`) instead of an external import, so they
stay fully self-contained rather than needing `lib/std/string.nir`
linked in. `tests/e2e_backend.rs`'s `compile_fixture` helper gained the
same `int_to_str`/`float_to_str`/`bool_to_str` -> auto-link-`string.nir`
rule already in place for `print`/`exit`; a few other CLI-level e2e/
`cli_flags.rs` tests needed `lib/std/string.nir` added to their explicit
argument list by hand. `SYSTEM_PROMPT`'s own few-shot examples got the
same mechanical rename + import addition (required for `cargo test`
offline-green, since `prompt.rs`'s own envelope-validity test parses and
validates every example) -- the fuller prose rewrite removing `to_str`'s
intrinsic documentation is Task 89's job, not duplicated here.

**Dependencies:** Tasks 86, 87.
**Files likely touched:** `src/hir.rs`, `src/lower.rs`, every fixture
using `to_str`, `tests/hir_validate.rs`, `tests/e2e_backend.rs`.
**Estimated scope:** L

---

## Checkpoint AG: Native Primitives Part 1b/4b backend complete

- [ ] All of Tasks 83-88's acceptance criteria checked off
- [ ] `cargo test` offline-green; clippy clean
- [ ] Every new/changed lowering path (`Ptr`-representable extern,
      `Ptr<->Str` cast, variadic extern calls, `int_to_str`/
      `float_to_str`/`bool_to_str`) has a dedicated test
- [ ] Human review before touching `SYSTEM_PROMPT`

---

## Task 89: `SYSTEM_PROMPT` update for the `to_str` relocation + `Expr::Extern`'s widening

**Description:** Remove `to_str`'s intrinsic documentation entirely;
document `int_to_str`/`float_to_str`/`bool_to_str` as ordinary
`lib/std/string.nir`-provided functions (same doc shape as `print`/
`exit`'s Part 4a relocation), plus `Expr::Extern`'s widened `Ptr`
representability and new `variadic_args` field, plus `Expr::Cast`'s
`Ptr<->Str` pair. Update every few-shot example currently using
`to_str` to use the new functions instead.

**Acceptance criteria:**
- [x] `SYSTEM_PROMPT` has no remaining reference to `to_str` as a
      built-in intrinsic
- [x] `int_to_str`/`float_to_str`/`bool_to_str` documented with
      `imports` usage, matching `print`/`exit`'s existing doc shape
- [x] `Expr::Extern`'s doc text covers `variadic_args` and the widened
      `Ptr` param/return acceptance
- [x] `prompt.rs`'s no-wildcard-match / envelope-validity tests pass
- [x] `cargo test` offline-green; clippy clean

**Dependencies:** Checkpoint AG.
**Files likely touched:** `src/frontend/prompt.rs`.
**Estimated scope:** M

---

## Checkpoint AH: Native Primitives Part 1b/4b complete

- [x] All SPEC.md "Native Primitives, Part 1b"/"Part 4b" acceptance
      criteria met
- [x] `cargo test` offline-green; clippy clean
- [x] Live check recommended (user-run) -- this phase changes what the
      model must emit for every existing `to_str` use case, so a real
      end-to-end run against a live model is higher-value here than for
      a pure-backend-only phase

---

## Phase 24: Hardening without a live model (2026-12-25)

No live provider is available, so this phase only does work that can be
proven offline. Every defect below was reproduced with a compiled binary
or a rejected compile before being listed. `SYSTEM_PROMPT` is deliberately
untouched: a prompt edit can't be accepted without the live A/B run
`docs/prompt-ab-evaluation.md` requires. No HIR schema, CLI, cache-format,
or dependency change.

Tasks 91-94 run in parallel (disjoint files); Task 90 is their shared base.

## Task 90: linkage issues as data (`src/hir.rs`)

`linkage_issues(&[ModuleSkeleton]) -> Vec<LinkageIssue>` reports every
issue plus which module could fix it; `validate_linkage` and
`validate_skeleton_linkage` become thin wrappers (they were copies).
An ADT crossing a module boundary must now be declared identically on both
sides -- previously a same-named, different-layout ADT linked and read
garbage at runtime. `Ty` gains a `Display` spelled as HIR JSON.

## Task 91: back-end correctness (`src/lower.rs`, `tests/e2e_backend.rs`)

- [x] Loops don't grow the stack: every `alloca` lives in the entry block
      (1M-iteration loops with an index or a `let` segfaulted)
- [x] Every `let` slot is allocated and zero-initialized up front, so a
      `return` before a later `defer` lowers, and a `let` in one branch read
      after the join is defined instead of an LLVM verifier failure. No
      dominance analysis (still "ask first")
- [x] A label named like a register (`t0`) compiles
- [x] `div`/`rem` by zero, and `MIN / -1`, trap instead of being LLVM UB
- [x] `and`/`or` short-circuit (`i < len and a[i] == x` aborted)
- [x] `f64` `ne` is true for NaN; `f64` -> int casts saturate, never poison
- [x] A user function or `extern` sharing a runtime symbol's name compiles
- [x] The four `module_uses_*` walkers are replaced by one simpler check
- [x] A return value is evaluated before the defers run; freed-box traps
      survive `-O2`; ADT sizes include tail padding (found while fixing)
- [x] An export that would take over another module's native call is
      rejected (checked in `pipeline.rs`, which sees every module)

## Task 92: every validation error at once (`src/hir.rs`, `tests/hir_validate.rs`)

The repair loop allows two attempts, and `validate` stopped at the first
error, so a reply with three mistakes could never be repaired.

- [x] `validate` reports every independent error (capped), one per line,
      without cascades from one bad declaration
- [x] A schema error names the function, statement, and field at fault
- [x] Types in messages are spelled as HIR JSON
- [x] Reserved names apply only where they collide (a local named `entry`
      was rejected)
- [x] Bad `extern` symbols and calls to `main` are rejected here, not by
      `clang`

## Task 93: repair more, waste less (`src/pipeline.rs`, `src/frontend/`, `src/main.rs`)

- [x] A linkage mismatch after Pass 1 or Pass 2 goes back to the file at
      fault within the existing repair budget (was an immediate failure)
- [x] An error diagnostic in Pass 1 stops before Pass 2 spends tokens
- [x] A repaired module is re-checked against its own skeleton and linkage
      before lowering
- [x] Usage counts replies that were rejected
- [x] An unresolved stdlib import names the `lib/std/*.nir` file to pass
- [x] Hand-written `.nir` failures don't claim repair attempts happened

## Task 94: ready-to-run live evaluation + docs (`scripts/`, `docs/`, `examples/`, `readme.md`, `FEATURES.md`)

- [x] `scripts/eval.py` runs every `*.expect.json` case and reports
      pass/fail, repairs, tokens, and time (user-run; needs a key)
- [x] Expectations exist for the examples that lacked them
- [x] README commands actually work (they omitted the standard library)
- [x] `FEATURES.md` matches the compiler

## Left open after Phase 24

- A `str` inside an array or ADT, or a `box`/`ptr`, is null if a jump skipped
  its `let`; reading it crashes. Fixing it needs dominance analysis (ask first).
- `bool` passed to C is not promoted to `int`; no wrong output observed.
- A Pass 2 linkage repair that drops `main` is not retried.

## Checkpoint AI: Phase 24 complete

- [x] `cargo test` offline-green, clippy and fmt clean
- [x] Every reproduced defect has a regression test

## Phase 25: Performance and usability (2026-12-30)

From three read-only audits (generated-code speed, compile time / LLM cost,
first-time CLI use). Every item was measured, reproduced, or cited to a
line. `SYSTEM_PROMPT` and the HIR schema stay untouched. Tasks 95-97 run in
parallel with separate file owners.

## Task 95: faster generated code (`src/lower.rs`, `tests/e2e_backend.rs`)

- [x] Indexing an array local GEPs into its slot instead of copying the
      whole array (up to ~150x; 300 sites on 4000 elements segfaulted)
- [x] Large literal arrays and zero-init don't make compile time explode
      (16000 elements took 103 s at -O2)
- [x] ADT payloads move as words, not bytes, with box sizes and array
      strides kept in step
- [x] `concat` copies by known length and frees nested `concat` temporaries

## Task 96: fewer and safer model calls (`src/pipeline.rs`, `src/frontend/`)

- [x] Pass 1 is skipped when only one input needs the model (it fed Pass 2
      nothing), and its warnings are no longer printed twice
- [x] Pass 2 calls for different files run concurrently (capped)
- [x] Retries honour `retry-after`; a request timeout is not resent
- [x] Request shapes the APIs reject are fixed (`thinking` on 4.5 models,
      thinking budget >= `max_tokens`, OpenAI-style `reasoning_effort`)
- [x] `-v` reports provider prompt-cache reads

## Task 97: CLI behaviour (`src/main.rs`, `src/cli.rs`, `src/link.rs`, docs)

- [x] `-o` naming an input is rejected (it overwrote the source file)
- [x] `-o` is honoured or rejected with `-c` / `--emit`; same-stem inputs
      don't overwrite each other silently
- [x] Missing input, unwritable output, `--api-key` without a provider,
      and bad `.env` each get a direct error
- [x] `--emit=hir` with several inputs prints valid JSON
- [x] Paid replies are cached after `--emit` and after a link failure that
      isn't a rejected-IR failure
- [x] Progress line per model call; shorter `--help`; cache location documented
- [x] Library modules are sorted so input order can't miss the cache
- [x] `-O1` and up link with LTO

## Task 98: pending user decisions (after 95-97 merge)

Each reverses or changes documented behaviour. Asked 2026-12-30, no answer:

- Default `-O2` and a built-in `lib/std`: done as separate commits on
  `improve/phase-25`; merging them needs approval ("changing the CLI surface").
- Skipping Pass 1 for a lone model file (Task 96): also needs approval.
- Model and effort in the cache key, and buffered `print`: not done.

## Checkpoint AJ: Phase 25 complete

- [ ] `cargo test` offline-green, clippy and fmt clean, CI green on Linux
- [x] Runtime fixtures give the same output at -O0, -O2 and -O3 (77 of them)

## Not in this phase

String ownership (strings are never freed), passing arrays by pointer,
keying the cache on exported interfaces only, and a cheaper default model
(needs a live eval).

## Risks and Mitigations

**Biggest open risk: prompt engineering and LLM usage optimization.** Every
other risk in this table has a deterministic mitigation already built and
tested (parser, validator, lowering, linker — all proven on fixtures before
the LLM was ever involved). Getting the LLM to reliably emit correct,
well-typed HIR — and to do so without burning excessive tokens on schema
repetition, retries, or overlong reasoning — has no such deterministic
fallback. It's the one part of the pipeline that can only be improved by
iterating against a live model and real inputs (Task 9 onward), it's
qualitative rather than pass/fail, and it's the risk most likely to still be
unresolved at MVP "done." Track it explicitly, not just as a line item below:

- **Reliability:** does the model consistently produce schema-valid, fully-typed
  HIR across a range of input styles (terse code-like text vs. vague prose),
  or does it need heavy retry-loop support to get there in practice?
- **Cost/latency:** how many tokens does a typical compile burn (schema in
  the prompt, thinking tokens, retries), and does that stay proportional to
  the input's size and complexity or balloon unpredictably?
- **Diagnostics quality:** does the model's warn/error judgment on ambiguous
  or incomprehensible input feel right, or does it over/under-trigger?

None of this is answerable from the deterministic back end alone — it needs
real Task 9 measurements (`-v` token/timing output) and hands-on iteration on
the system prompt, and likely won't fully settle until Tasks 9-12 have all
run against real inputs.

| Risk | Impact | Mitigation |
|------|--------|------------|
| LLM emits HIR that drifts from the schema, or needs excessive retries/tokens to converge on valid output | High | `deny_unknown_fields` + semantic checks + bounded retry give a hard backstop; but the *quality* fix is prompt iteration (Task 9), which is inherently open-ended — see above |
| LLVM terminator/basic-block bugs (invalid IR) | Med | Task 5 acceptance targets the classic traps (return-inside-nested-blocks); `.ll` snapshots make regressions visible; clang is the final validator |
| `clang` availability varies across dev machines | Med | Detect + actionable error (Task 3); integration tests skip gracefully |
| Prompt token cost balloons (full schema per call) | Med — was "Low (MVP)"; escalated once Task 9 needs a real answer | SPEC open question 3; measure via `-v` token logging (Task 8) *before* Task 9's live iteration, not after |
| Live-API flakiness makes e2e untestable in CI | Med | Live runs are manual/smoke-script only; `cargo test` is hermetic by design |

## Open Questions

- SPEC open questions 1 and 2 are resolved above (if-based HIR; `.ll` +
  clang). Question 3 (prompt/schema token strategy) is **the main remaining
  unknown for the whole project** — deliberately deferred until Task 9
  provides real measurements, per the risk called out above, not a minor
  detail to settle in passing.

## Parallelization Notes

The plan is largely a dependency chain (each slice widens HIR + lowering).
If parallelizing: Task 8 (Claude client) only needs Task 7's trait signature
and can proceed alongside Tasks 4–6; Task 12's README can start any time.
