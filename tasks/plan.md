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

- [ ] Task 10: Multi-module compilation and symbol linkage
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

- [x] Task 19: Structs — HIR schema + validation (`StructDef`, `StructLit`, `FieldAccess`)
- [x] Task 20: Structs — lowering + e2e

### Checkpoint H: Language features complete
- [x] All acceptance criteria in SPEC's "Post-MVP Language Features" section
      checked off (offline-verifiable ones)
- [x] `cargo test` + clippy green; every HIR node kind (old and new) still has
      a lowering test (Checkpoint B's invariant, re-verified)
- [ ] Live check (user-run): one plain-English input exercising strings +
      arrays + structs together compiles and runs correctly

### Phase 7: Model selection & reasoning effort (post-MVP; SPEC "Model Selection & Reasoning Effort" section, confirmed 2026-07-16)

Independent of Phase 6 — touches only `cli.rs`/`main.rs`/`frontend/`, no HIR
schema contact. Build order: Claude parity + `--model` first (smallest,
unblocks the others reusing the same `from_config` shape), then
`--list-models` (needs `DEFAULT_MODEL` consts to already be named
consistently across all three), then `--effort` last (needs the per-provider
wire-format open question resolved first — see SPEC Open Question 4).

- [ ] Task 21: `--model` override + Claude parity (`CLAUDE_MODEL`, `DEFAULT_MODEL` rename)
- [ ] Task 22: `--list-models` (static, live-shaped signature)
- [ ] Task 23: `--effort` reasoning-effort flag, threaded per-provider

### Checkpoint I: Model selection complete
- [ ] All acceptance criteria in SPEC's "Model Selection & Reasoning Effort"
      section checked off
- [ ] `cargo test` offline-green; clippy clean; none of the three requires a
      live API key to test
- [ ] Live check (user-run): `--model` override actually changes which model
      a live call hits (visible in the request or in provider-side logs)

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
- [ ] Live two-file example (`examples/multi/`) works end-to-end (manual) -- **blocked on Task 9** (needs a working LLM front end + a configured provider key; done autonomously, this task's deterministic 2/3 of the work went ahead of Task 9 since none of it needs a live key -- the CLI's dev path already accepts N `.json` files and links them, proven via `cli_accepts_two_json_input_files_and_links_them_together`)

**Verification:**
- [x] Deterministic linkage: `cargo test` passes offline (fixture-driven: `hir::validate_linkage`, `pipeline::compile_modules`, and a real two-module clang link+run)
- [ ] Live two-file example -- deferred to whenever Task 9 unblocks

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

## Task 23: `--effort` reasoning-effort flag

**Description:** Per SPEC §"Model Selection & Reasoning Effort" §3 —
**blocked on SPEC Open Question 4** (exact per-provider wire mapping for
Claude's `thinking` field, OpenAI's `reasoning_effort`, Gemini's
thinking-budget config, and what default preserves today's Claude
`"adaptive"` behavior) being resolved first, via
`source-driven-development`/current provider API docs, not assumption. Once
resolved: new `--effort <low|medium|high>` `value_enum` on `Args`, threaded
into all three request builders; a provider with no effort-equivalent knob
silently ignores it rather than erroring.

**Acceptance criteria:**
- [ ] `--effort` is parsed and threaded into all three providers' request
      construction
- [ ] Claude's existing `"adaptive"` behavior is preserved unless the
      resolved open question explicitly changes it
- [ ] A provider without an effort-equivalent knob accepts `--effort`
      without error and without sending a meaningless parameter

**Verification:**
- [ ] `cargo test` offline-green; clippy clean; no live API key needed

**Dependencies:** SPEC Open Question 4 resolved.
**Files likely touched:** `src/cli.rs`, `src/frontend/{claude,openai,gemini}.rs`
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
