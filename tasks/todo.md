# naturalc MVP — Task Checklist

Details, acceptance criteria, and verification per task: `tasks/plan.md`.

## Phase 1: Walking skeleton
- [x] Task 1: Project scaffold + CLI argument surface (M)
- [x] Task 2: HIR v0 + fixture deserialization (M)
- [x] Task 3: Lower "hello world" HIR to `.ll` and link a running binary (M)
- [x] **Checkpoint A:** tests/clippy green offline; fixture HIR → running binary; human review

## Phase 2: Language features (fixture-driven vertical slices)
- [x] Task 4: Expressions, variables, and typed lets (M)
- [x] Task 5: Control flow — if/else, while (M)
- [x] Task 6: Function definitions and calls within one module (M)
- [x] **Checkpoint B:** every HIR node kind has a lowering test; full-feature fixture runs correctly

## Phase 3: Front end
- [x] Task 7: Frontend trait, diagnostics model, validation + retry loop (M)
- [x] Task 8: Claude API client — `ClaudeFrontend` (M)
- [x] Task 8.5: Multi-provider frontend support — OpenAI, Gemini, `--provider` (M)
- [~] Task 9: Prompt design + `--emit=hir` + first live end-to-end run (M) — implementation complete (real system prompt, `{diagnostics, hir}` envelope, `--emit=hir`, `main.rs` wired to `select_provider`/`build_frontend`), offline-tested; the live run itself is **for the user to do themselves** — see the note in `tasks/plan.md`'s Task 9 section (the agent won't type a raw API key into any tool call)
- [ ] **Checkpoint C:** live `examples/main.txt` → binary; gibberish → error/exit≠0; `cargo test` still offline-green — offline part done, live part pending user

## Phase 4: Compiler features + polish
- [x] Task 10: Multi-module compilation and symbol linkage (M) — `examples/multi/add_one/` and `examples/multi/geometry/` (2026-07-17); live two-file run confirmed against Gemini (surfaced and fixed a SYSTEM_PROMPT gap: a pure helper file got a spurious `main` synthesized until the "main only if this input describes top-level behavior" wording landed)
- [x] Task 11: CLI completeness — `-c`, `--emit=llvm`, `-O`, `-v` (S)
- [ ] Task 12: Examples, README, smoke script (S) — **blocked: acceptance criteria require the live API (`scripts/smoke.sh` against a real provider key)**
- [ ] **Checkpoint D:** all SPEC.md success criteria met; MVP complete

## Phase 5: HIR caching (post-MVP; SPEC "HIR Caching" section)
- [x] Task 13: `CachingFrontend` decorator + on-disk cache entries (M)
- [x] Task 14: CLI wiring — `--no-cache`, `main.rs` integration, `-v` hit/miss reporting (S)
- [~] **Checkpoint E:** SPEC "HIR Caching" acceptance criteria all met; tests/clippy offline-green — done. Live same-input-twice check (user-run) showing `cache hit` + no API call on the second run — **pending user, same protocol as Checkpoint C**

## Phase 6: Post-MVP language features (SPEC "Post-MVP Language Features")
- [x] Task 15: Diagnostics with source spans — `line: Option<u32>` (S)
- [x] Task 16: String operations — `BinOp::Concat` + `to_str`, print-only (M)
- [~] **Checkpoint F:** spans + string ops offline-green — done, and live-verified offline via `string_ops.json`'s e2e test (real compile+link+run, stdout `Sum: 15\ntrue\nfalse\n`). A true *live-LLM* check (the model itself producing this pattern from plain English, not a hand-written fixture) is still pending user, same protocol as Checkpoint C
- [x] Task 17: Arrays — HIR schema + validation (M)
- [x] Task 18: Arrays — lowering + runtime bounds trap (M)
- [x] **Checkpoint G:** array fixture e2e green; runtime OOB index traps with nonzero exit
- [x] ~~Task 19: Structs — HIR schema + validation (M)~~ — superseded
      2026-07-17 by ADTs; see Task 29
- [x] ~~Task 20: Structs — lowering + e2e (M)~~ — superseded 2026-07-17
      by ADTs; see Task 30
- [x] Task 20.5: `str` operands for `Eq`/`Ne`/`Lt`/`Le`/`Gt`/`Ge` — content/lexicographic comparison via `strcmp`, matching Rust's `str` semantics; `str` values usable outside `print` (S) — prerequisite for Task 25, unblocks `calculator.md`'s string-routing logic
- [ ] **Checkpoint H:** SPEC "Post-MVP Language Features" §§1-3 (spans,
      string ops, arrays) criteria met; §4 (Structs) superseded by
      Checkpoint L (ADTs) — no longer gates this checkpoint; every HIR
      node kind has a lowering test; live combined check (user-run)

## Phase 7: Model selection & reasoning effort (post-MVP; SPEC "Model Selection & Reasoning Effort" section)
- [x] Task 21: `--model` override + Claude parity (`CLAUDE_MODEL`, `DEFAULT_MODEL` rename) (S)
- [x] Task 22: `--list-models` (static, live-shaped signature) (S)
- [x] Task 22.5: Resolve `--effort` per-provider wire mapping (research
      only, resolves SPEC Open Question 4) (XS)
- [x] Task 23: `--effort` reasoning-effort flag, threaded per-provider (M) — depends on Task 22.5
- [ ] **Checkpoint I:** SPEC "Model Selection & Reasoning Effort" criteria met (offline-verifiable ones done); `cargo test` offline-green; live check that `--model` actually changes the model a live call hits, and that `--effort` visibly changes response behavior (user-run)

## Phase 8: CLI arguments to `main` (post-MVP; SPEC "Post-MVP Language Features" §5)
- [x] Task 24: `exit(code)` intrinsic — callable from any function, terminates the current basic block like `return` (S) — surfaced by `calculator.md`'s divide-by-zero branch, which needs it
- [x] Task 25: `main` CLI arguments — happy path — `argv[1..]` positionally threaded into `main`'s declared `i64`/`f64`/`str` params via `strtoll`/`strtod`; `bool`/array/struct params rejected at validation (M)
- [x] Task 26: `main` CLI arguments — validation errors — wrong `argc` or failed numeric parse → `dprintf(2, ...)` + `exit(1)` (Task 24), per resolved SPEC Open Question 5 (M) — depends on Tasks 24 and 25
- [~] **Checkpoint J:** `cargo test` offline-green; clippy clean — done (206 tests). Offline stand-in for the live check: a hand-built HIR mirroring `examples/calculator.md`'s exact shape (`calculator.json` fixture) compiles, links, and runs correctly for `add`/`sub`/`mul`, proving Tasks 24-26 work together on the program that motivated them. The live check itself (the model producing this from `examples/calculator.md`'s plain English, not a hand-written fixture) is still **pending user**, same protocol as Checkpoint C
  - **Live-run finding (user, 2026-07-16), not yet acted on:** `examples/calculator.md`'s own routing table has real bugs -- `"sub" -> subtract` listed twice, and (after a manual edit) `"div"` mapped to `subtract` (a typo for `divide`). The frontend (Gemini) noticed both, silently reinterpreted the input to what it inferred was intended, and reported this only as a `Severity::Warning` (`src/diag.rs`) -- which never aborts compilation (see `src/diag.rs`'s doc comment: only `Error` does). User expectation: an input this self-contradictory should be an `Error` that aborts, not a warning the model quietly papers over. Severity choice is entirely the LLM's own judgment call today (`SYSTEM_PROMPT` doesn't distinguish "ambiguous, needs a guessed fix" from "contradictory, should fail") -- this is a `SYSTEM_PROMPT`/prompt-engineering gap, not a deterministic-backend one. Needs its own task before Checkpoint C-style live-run acceptance can be considered met.
- [x] Task 33: Sharpen ambiguous-vs-contradictory diagnostic severity
      guidance in SYSTEM_PROMPT (S) — closes the Checkpoint J live-run
      finding above (self-contradictory calculator.md routing table
      silently repaired and reported as Warning instead of Error)

## Phase 9: Turing-Complete Core -- primitive control flow (post-MVP; SPEC "Turing-Complete Core" §1, confirmed 2026-07-17)

Breaking replacement of `Stmt::If`/`While` with flat `Label`/`Jump`/`CondJump`,
on the theory that an explicit, assembly-like control-flow schema is more
reliable for an LLM front end to emit than nested structured control flow.
Details, acceptance criteria, and verification per task: `tasks/plan.md`.

- [x] Task 27: `Stmt::Label`/`Jump`/`CondJump` -- schema, validation, lowering (new mechanism only; migration deferred to Task 28) (L)
- [x] Task 28: Migrate every fixture/example to label/jump/cond_jump; finish the control-flow `SYSTEM_PROMPT` section (M) -- also fixed a real gap surfaced by the migration: `exit(...)` now counts as a terminator in `hir::validate`'s termination discipline, matching its documented/lowered behavior (previously only `return`/`jump`/`cond_jump` did)
- [~] **Checkpoint K:** no `Stmt::If`/`Stmt::While` anywhere in the repo; `cargo test` offline-green (128+2+5+25+56 passing); clippy clean -- done. Live check (user-run) still pending, same protocol as Checkpoint C/F/H/J

## Phase 10: Turing-Complete Core -- Algebraic Data Types (post-MVP; SPEC "Turing-Complete Core" §2, confirmed 2026-07-17)

Breaking replacement of `Ty::Struct`/`StructDef` with `Ty::Adt`/`AdtDef`/
`VariantDef` (sum-of-products) plus a new `Ty::Box` for heap indirection --
the mechanism that closes the practical gap in Turing-completeness
(recursive data structures like linked lists), backed by `malloc` with no
`free`/GC in this pass (SPEC.md Open Question 6, deferred).

- [x] Task 29: `Ty::Adt`/`AdtDef`/`VariantDef`/`Ty::Box` -- schema, validation, prompt docs, struct-fixture migration (lowering stubbed) (L) -- leaves `structs.json`'s e2e test `#[ignore]`d pending Task 30
- [x] Task 30: ADT lowering -- tagged unions, non-recursive (`Shape` fixture/example) (M) -- also un-blocked `structs.json`'s e2e test automatically (single-variant ADTs share the same lowering path)
- [x] Task 31: `Box`/`Unbox` lowering (heap) + recursive ADT e2e (`List` fixture/example) -- the Turing-completeness proof (M)
- [~] **Checkpoint L:** no `StructDef`/`Ty::Struct` anywhere in the repo; all SPEC.md "Turing-Complete Core" acceptance criteria met; `cargo test` offline-green (131+2+5+27+59, zero ignored); clippy clean -- done. Live check (user-run) still pending, same protocol as every prior checkpoint

## Phase 11: Compilation configuration (post-MVP; SPEC "Compilation Configuration: `.env` support", confirmed 2026-07-17)

`.env` file support (cwd only, no parent-directory search) to fill in
whichever of the already-documented provider env vars aren't already set
in the real environment -- not a general compiler-config mechanism, no
bespoke schema, per explicit "no compiler-dedicated config file" scope
decision. `dotenvy::from_path` already implements the required "real env
always wins" precedence as its own default, so no custom logic needed for
that part. Details, acceptance criteria, and verification: `tasks/plan.md`.

- [x] Task 32: `.env` support via `dotenvy` (cwd-only, non-overriding) (S)
- [~] **Checkpoint M:** acceptance criteria met; `cargo test` offline-green (131+2+7+27+59); clippy clean -- done. Live check (user-run) still pending

## Phase 12: Provider Registry -- generic adapters + per-model capability resolution (post-MVP; SPEC "Provider Registry", confirmed 2026-07-17)

`ClaudeFrontend`/`OpenAIFrontend` are near-duplicate boilerplate differing
only in wire shape; a data-driven `ProviderSpec` registry + one shared
`GenericFrontend` fixes that (adding a same-shaped provider later becomes
one const, not a new file) and also fixes `--effort`'s per-model gap
(Gemini 3's `thinkingLevel` vs. the default model's `thinkingBudget`;
Claude's legacy `claude-opus-4-5` `budget_tokens` vs. Task 23's modern
`output_config.effort`). No subprocess/external-process adapter protocol,
no runtime config file, no new `--provider` CLI values -- explicitly out
of scope for this phase. Details, acceptance criteria, and verification
per task: `tasks/plan.md`.

- [x] Task 34: `GenericFrontend` (OpenAI-compatible branch) + migrate `OpenAIFrontend` (M)
- [x] Task 35: Add `AnthropicCompatible` branch + migrate `ClaudeFrontend` (M)
- [x] **Checkpoint N:** registry mechanism proven behavior-identical; `cargo test` offline-green (150 lib + 2 + 7 + 27 + 59, no test deleted/weakened), clippy clean; `ClaudeFrontend`/`OpenAIFrontend` now thin wrappers around `GenericFrontend`; `GeminiFrontend`/`mod.rs` untouched -- wrapper-type approach held up cleanly through both providers
- [x] Task 36: Extensibility proof -- test-only third `ProviderSpec` (S)
- [x] Task 37: `effort_wire_shape` resolution + Claude's `ThinkingBudgetTokens` shape (M)
- [x] Task 38: Gemini per-model effort capability resolution (`gemini-3` -> `thinkingLevel`) (S) -- independent of Tasks 34-37, can run any time
- [~] **Checkpoint O:** all SPEC.md "Provider Registry" acceptance criteria met (165 lib + 2 + 7 + 27 + 59 passing, up from 150 at Task 34's start); clippy clean -- done. Live check (user-run) that a legacy-Claude/Gemini-3 `--model`+`--effort` run actually hits the newly-resolved wire shape still pending, same protocol as every prior checkpoint

## Phase 13: Unary operators -- negation and boolean `not` (post-MVP; SPEC "Unary Operators", confirmed 2026-07-17)

`-5` and boolean inversion are missing entirely today (only `0 - 5` works;
no way to negate a `bool` at all) -- a genuine gap, not a deliberate MVP
cut. New `Expr::Unary { op: UnaryOp, value, ty }` with `UnaryOp` =
`Neg`(`i64`/`f64`) or `Not`(`bool`); no bitwise-not (no bitwise ops exist
anywhere yet); no placement restriction (unlike `Concat`/`to_str`, since
no allocation is involved). Per "back end before front end": schema +
lowering + fixture/e2e land first, `SYSTEM_PROMPT` second. Details,
acceptance criteria, and verification per task: `tasks/plan.md`.

- [x] Task 39: `Expr::Unary` -- HIR schema, validation, lowering, fixture + e2e (M)
- [x] **Checkpoint P:** backend complete; `cargo test` offline-green (167 lib + 2 + 7 + 28 + 62); `unary_ops.json` e2e passes; every new node kind has a lowering test; human review before touching `SYSTEM_PROMPT`
- [x] Task 40: `SYSTEM_PROMPT` update for `Expr::Unary` (S) -- depends on Task 39
- [~] **Checkpoint Q:** all SPEC.md "Unary Operators" acceptance criteria met; `cargo test` offline-green (167 lib + 2 + 7 + 28 + 62); clippy clean -- done. Live check (user-run) that plain-English negation/"not" phrasing produces correct `Unary` HIR still pending, same protocol as every prior checkpoint

## Phase 14: Void function calls as statements (post-MVP; SPEC "Void Function Calls as Statements", confirmed 2026-07-17)

`print`/`exit` are today the only two expressions allowed in bare-statement
position; a user-defined or imported `unit`-returning function can be
declared but never called (rejected both as a statement and via `let`).
Generalizes the `Stmt::Expr` rule from "callee is `print`/`exit`" to "the
call's `ty` is `unit`" -- subsumes both intrinsics rather than adding a
third special case. No new HIR node kind. Details, acceptance criteria,
and verification per task: `tasks/plan.md`.

- [x] Task 41: Generalize `Stmt::Expr` validation + lowering for any
      `unit`-returning call (S)
- [x] **Checkpoint R:** backend complete; `cargo test` offline-green (172
      lib + 2 + 7 + 30 + 65); clippy clean; new fixture's e2e passes; every
      new lowering arm has a lowering test; human review before touching
      `SYSTEM_PROMPT`
- [x] Task 42: `SYSTEM_PROMPT` update for the generalized statement rule
      (S) -- depends on Task 41
- [x] **Checkpoint S:** all offline SPEC.md "Void Function Calls as
      Statements" acceptance criteria met; `cargo test` offline-green (173
      lib + 2 + 7 + 30 + 65); clippy clean -- done. Live check (user-run,
      `examples/void_call.md` via `gemini-2.5-flash`) confirmed: model
      produced a bare-statement call to the void `log_greeting` helper,
      execution continued past it, output was `Hello, world!\n42`

## Phase 15: Memory Control -- explicit `free`, ownership tracking, and RAII-style cleanup via `defer` (post-MVP; SPEC "Memory Control", confirmed 2026-07-17)

`Box`/`Unbox` exist today only for ADT recursion, `malloc`-backed and
never freed (Open Question 6, deliberately deferred). Adds a `free`
intrinsic + always-on runtime use-after-free/double-free detection (a
header word on every allocation, both for raw `Box` and the new opt-in
`Ty::Owned`); an opt-in `Ty::Owned` wrapper adding one compile-time
check (use-after-move, not a full borrow checker); and `Stmt::Defer` for
Zig-style function-scoped RAII cleanup, implemented via a runtime flag per
defer rather than control-flow analysis (avoids the "no dominance/liveness
analysis" limitation this project has twice already declined to lift).
Resolves Open Question 6. Details, acceptance criteria, and verification
per task: `tasks/plan.md`.

- [x] Task 43: Runtime safety net (header word) + `free` intrinsic (raw
      `Box` only) (M)
- [x] Task 44: `Ty::Owned(Box<Ty>)` + move-check (L) -- depends on Task 43
- [x] Task 45: `Stmt::Defer` (M) -- depends on Task 43
- [x] Task 46: Growable-buffer composability proof (S) -- depends on
      Tasks 43-45
- [x] **Checkpoint T:** backend complete; `cargo test` offline-green (176
      lib + 2 + 7 + 41 + 77); clippy clean; every new node kind has a
      lowering test; human review before touching `SYSTEM_PROMPT`
- [x] Task 47: `SYSTEM_PROMPT` update for `free`/`Ty::Owned`/`defer` (M)
      -- depends on Tasks 43-46
- [~] **Checkpoint U:** all offline SPEC.md "Memory Control" acceptance
      criteria met; `cargo test` offline-green (177 lib + 2 + 7 + 41 + 77);
      clippy clean -- done. Live check (user-run) that plain-English
      allocation/freeing/deferred-cleanup input produces correct HIR from
      a real provider still pending, same protocol as every prior
      checkpoint

## Phase 17: Agentic Frontend -- skeleton-then-body two-stage generation (post-MVP; SPEC "Agentic Frontend", confirmed 2026-07-18)

Every frontend call today is one shot: full `SYSTEM_PROMPT` + input in,
a complete `Module` (every function's full body) out. Splits this into
two LLM calls per module: Pass 1 produces a `ModuleSkeleton` (signatures
only, no bodies) for every input file; a new
`hir::validate_skeleton_linkage` checks cross-module import/export
consistency on skeletons alone, before any body is generated; Pass 2
generates full HIR for every file, now given every *other* file's
confirmed skeleton as context -- directly targeting the cross-module
signature-guessing class of bug Task 10 hit (a pure-helper file getting a
spurious `main` synthesized). Always two calls per module, no complexity
heuristic. Breaking `Frontend` trait change across all four
implementations; two-pass `pipeline.rs` restructuring; non-backward-
compatible `CachingFrontend` cache-key change (`CACHE_FORMAT_VERSION`
bump). Details, acceptance criteria, and verification per task:
`tasks/plan.md`.

- [x] Task 50: `ModuleSkeleton` + `validate_skeleton_linkage` (M)
- [x] Task 51: `Frontend` trait -- `compile_to_skeleton` + widened
      `compile_to_hir` (L) -- depends on Task 50
- [x] Task 52: `pipeline.rs` two-pass restructuring (L) -- depends on
      Task 51
- [x] Task 53: Real per-provider `compile_to_skeleton` (L) -- depends on
      Task 51
- [x] Task 54: `CachingFrontend` two-dimensional cache key (M) -- depends
      on Task 51
- [x] **Checkpoint W:** backend complete; `cargo test` offline-green;
      clippy clean; every new type/function has a dedicated test; human
      review before touching `SYSTEM_PROMPT`
- [x] Task 55: `SYSTEM_PROMPT` update for skeleton-then-body generation
      (M) -- depends on Tasks 50-54
- [~] **Checkpoint X:** all SPEC.md "Agentic Frontend" acceptance
      criteria met; `cargo test` offline-green; clippy clean (all done) --
      live check (user-run) that a multi-module plain-English input
      produces a Pass 2 call visibly consistent with another module's
      Pass 1 skeleton still pending

## Phase 18: Native Primitives, Part 1 -- `extern` calls + library delivery (post-MVP; SPEC "Native Primitives, Part 1", confirmed 2026-07-18)

Supersedes an earlier "Math Intrinsics" draft (seven hardcoded per-
function intrinsics) with one generic, low-level `Expr::Extern` HIR node
-- call a named native (C ABI) symbol with a declared signature, one
generic lowering path, no per-function compiler code ever again. A
"library" becomes just an ordinary HIR `Module` (hand-authored JSON or
LLM-compiled-once-and-frozen, no new file format), proven via a hand-
authored `lib/std/math.json`. `main.rs` gains per-file frontend dispatch
so a JSON library and an LLM-compiled user file can compile together.
First of several planned phases (raw alloc/store primitives; `unique`/
`shared` reference kinds; a Rust-vocabulary rename) -- only this phase is
in scope here. Details, acceptance criteria, and verification per task:
`tasks/plan.md`.

- [x] Task 56: `Expr::Extern` HIR schema + validation (M)
- [x] Task 57: `lower.rs` generic extern-call lowering (M) -- depends on
      Task 56
- [x] Task 58: `main.rs` per-file frontend dispatch (S) -- independent of
      Tasks 56-57
- [x] **Checkpoint Y:** backend complete; `cargo test` offline-green;
      clippy clean; every new type/function has a dedicated test; human
      review before touching `SYSTEM_PROMPT`
- [x] Task 59: `lib/std/math.json` + cross-module e2e proof (M) --
      depends on Tasks 56-57
- [x] Task 60: `SYSTEM_PROMPT` update for `Expr::Extern` (M) -- depends
      on Tasks 56-59
- [x] **Checkpoint Z:** all SPEC.md "Native Primitives, Part 1"
      acceptance criteria met; `cargo test` offline-green; clippy clean;
      live check (user-run 2026-07-18, Gemini) confirmed
      `naturalc lib/std/math.json main.md -o out` compiles a live
      LLM-generated file against the hand-authored library and runs
      correctly (`sqrt_f64(25)` printed `5.000000`)

## Phase 19: Native Primitives, Part 4a -- `exit`/`print` become `std` functions (post-MVP; SPEC "Native Primitives, Part 4a", proposed 2026-07-19)

Moves `exit`/`print` off compiler intrinsics onto ordinary `lib/std`-
provided functions; gives `to_str` a real materialized result (still
compiler-hand-lowered, not yet relocated to a library) so the print-
argument-only restriction on `to_str`/`concat` can lift. `free`/`Box`/
`Owned` untouched -- memory management never migrates. Includes two
prerequisite renames: the `.nir` HIR file extension, and `free` ->
`dealloc`. Details, acceptance criteria, and verification per task:
`tasks/plan.md`.

- [x] Task 61: `.nir` file extension (M) -- scripted rename, ~90 files
- [x] Task 62: `free` -> `dealloc` rename (S) -- depends on Task 61
- [x] Task 63: real `to_str` materialization in `lower.rs` (M)
- [x] Task 64: lift `to_str`/`concat`'s print-only restriction; remove
      `PRINT_INTRINSIC`/`EXIT_INTRINSIC` from `hir.rs` (M) -- depends on
      Task 63 (landed together with Tasks 65-68, see plan.md's note --
      couldn't be kept independently green)
- [x] Task 65: remove `print`/`exit`'s hardcoded `lower.rs` codegen (M)
      -- depends on Task 64
- [x] **Checkpoint AA:** Part 4a backend complete; `cargo test`
      offline-green; clippy clean; every new/changed lowering path has a
      dedicated test; human review before touching `SYSTEM_PROMPT`
- [x] Task 66: `lib/std/io.nir` + `lib/std/process.nir` (S) -- depends
      on Task 65
- [x] Task 67: `SYSTEM_PROMPT` update for library-provided `print`/
      `exit` (L) -- depends on Task 66
- [x] Task 68: fixture migration + e2e proof (L) -- depends on Task 67
- [x] **Checkpoint AB:** all SPEC.md "Native Primitives, Part 4a"
      acceptance criteria met; `cargo test` offline-green; clippy clean;
      live check confirmed 2026-07-19 (gemini-2.5-flash)

## Phase 20: Native Primitives, Part 5 -- `-l`/`-L`/`-I` and precompiled `.ll` inputs (post-MVP; SPEC "Native Primitives, Part 5", proposed 2026-07-19)

Independently schedulable -- no dependency on Phase 19. `-l`/`-L`
native-library passthrough, `-I` compile-input search path, raw `.ll`
inputs with an explicitly paired `ModuleSkeleton` `.nir` for
validation -- zero compiler-imposed naming/pairing convention. Details,
acceptance criteria, and verification per task: `tasks/plan.md`.

- [x] Task 69: `cli.rs` -- `-l`/`-L`/`-I` flags (S)
- [x] Task 70: `link.rs` -- `-l`/`-L` passthrough (S) -- depends on
      Task 69
- [x] Task 71: `main.rs` -- raw `.ll` input + paired-skeleton validation
      + `-I` search-path resolution (M) -- depends on Task 69
- [x] **Checkpoint AC:** all SPEC.md "Native Primitives, Part 5"
      acceptance criteria met; `cargo test` offline-green; clippy clean;
      live check confirmed 2026-07-19

## Phase 21: Native Primitives, Part 2 -- raw `alloc`/`load`/`store` (post-MVP; SPEC "Native Primitives, Part 2", proposed 2026-07-19)

Decomposes `Expr::Box`/`Unbox` into `alloc`/`load`/`store` primitives a
library can call directly, via a new unchecked `Ty::Ptr`. Does not
unblock Part 4b (byte-level access still missing -- separate follow-up).
Details, acceptance criteria, and verification per task: `tasks/plan.md`.

- [x] Task 72: `hir.rs` -- `Ty::Ptr` (S)
- [x] Task 73: `hir.rs`/`lower.rs` -- `Expr::Alloc` (S) -- depends on
      Task 72
- [x] Task 74: `hir.rs`/`lower.rs` -- `Expr::Load` + `Stmt::Store` (M)
      -- depends on Task 73
- [x] Task 75: `hir.rs`/`lower.rs` -- `dealloc` widens to accept
      `Ty::Ptr` (S) -- depends on Task 73
- [x] Task 76: e2e round-trip fixture -- alloc/store/load/dealloc (S)
      -- depends on Tasks 73-75
- [x] **Checkpoint AD:** Part 2 backend complete; every new/changed
      lowering path tested; human review before touching `SYSTEM_PROMPT`
- [x] Task 77: `SYSTEM_PROMPT` update (M) -- depends on Checkpoint AD
- [x] **Checkpoint AE:** all SPEC.md "Native Primitives, Part 2"
      acceptance criteria met; `cargo test` offline-green; clippy clean;
      live check confirmed 2026-07-19 (gemini-2.5-flash)

## Phase 22: Native Primitives, Part 2b -- `Ty::Byte` + general numeric casts (post-MVP; SPEC "Native Primitives, Part 2b", proposed 2026-07-20)

Resolves Open Question 8; unblocks Part 4b. Adds `Ty::Byte` (i8),
widens `Expr::IntLit`/`BinOp` to accept it, and adds `Expr::Cast` over
all `I64`/`F64`/`Byte` pairs. Details, acceptance criteria, and
verification per task: `tasks/plan.md`.

- [x] Task 78: `hir.rs` -- `Ty::Byte` (S)
- [x] Task 79: `hir.rs` -- `Expr::IntLit` + `BinOp` widen to accept
      `Ty::Byte` (S) -- depends on Task 78
- [x] Task 80: `hir.rs`/`lower.rs` -- `Expr::Cast` (M) -- depends on
      Task 78
- [x] Task 81: e2e fixtures -- cast round-trip + narrowing wraparound +
      digit-building proof (S) -- depends on Tasks 79-80
- [x] **Checkpoint AF:** Part 2b backend complete; every new/changed
      lowering path tested; human review before touching `SYSTEM_PROMPT`
- [x] Task 82: `SYSTEM_PROMPT` update (M) -- depends on Checkpoint AF

## Phase 23: Native Primitives, Part 1b + Part 4b -- variadic extern + relocate `to_str` (post-MVP; SPEC "Native Primitives, Part 1b"/"Part 4b", proposed 2026-07-20)

Part 1b: widens `is_extern_representable` to include `Ty::Ptr`, adds
`Expr::Extern`'s `variadic_args` field (needed for a real, ABI-correct
call to a variadic C function -- confirmed empirically that a non-
variadic or zero-fixed-param `declare`/`call` both silently corrupt/
crash), and widens `Expr::Cast` to accept `Ptr<->Str` (a zero-cost
bitcast, both are LLVM `ptr`). Part 4b: relocates `to_str` out of the
compiler into `lib/std/string.nir` (`int_to_str`/`float_to_str`/
`bool_to_str`), removing `TO_STR_INTRINSIC` entirely. Details,
acceptance criteria, and verification per task: `tasks/plan.md`.

- [x] Task 83: `hir.rs` -- widen `is_extern_representable` to include
      `Ty::Ptr` (S)
- [x] Task 84: `hir.rs`/`lower.rs` -- widen `Expr::Cast` to accept
      `Ptr<->Str` (S)
- [x] Task 85: `hir.rs`/`lower.rs` -- `Expr::Extern` gains
      `variadic_args` (M)
- [x] Task 86: `lib/std/string.nir` -- `int_to_str` + `bool_to_str` (L)
      -- depends on Task 84
- [x] Task 87: `lib/std/string.nir` -- `float_to_str` via variadic
      `extern snprintf` (S) -- depends on Tasks 83-85
- [x] Task 88: remove `TO_STR_INTRINSIC`; migrate every fixture/test
      (L) -- depends on Tasks 86-87
- [ ] **Checkpoint AG:** Part 1b/4b backend complete; every new/changed
      lowering path tested; human review before touching `SYSTEM_PROMPT`
- [x] Task 89: `SYSTEM_PROMPT` update (M) -- depends on Checkpoint AG
- [x] **Checkpoint AH:** all SPEC.md "Native Primitives, Part 1b"/
      "Part 4b" acceptance criteria met; `cargo test` offline-green;
      clippy clean; live check recommended (user-run) -- this phase
      changes what the model must emit for every string-conversion
      use case

## Phase 24: Hardening without a live model (2026-12-25)

Offline-provable work only; `SYSTEM_PROMPT` untouched. Details and
acceptance criteria per task: `tasks/plan.md`.

- [x] Task 90: linkage issues as data + cross-module ADT layout check (S)
- [x] Task 91: back-end correctness (L) -- depends on Task 90
- [x] Task 92: report every validation error at once (M) -- depends on Task 90
- [x] Task 93: linkage repair, early stop, honest usage (M) -- depends on Task 90
- [x] Task 94: evaluation script, expectations, docs (M)
- [x] **Checkpoint AI:** offline-green; clippy + fmt clean; every
      reproduced defect has a regression test

## Phase 25: Performance and usability (2026-12-30)

Details: `tasks/plan.md`.

- [x] Task 95: faster generated code (L)
- [x] Task 96: fewer and safer model calls (L)
- [x] Task 97: CLI behaviour (M)
- [ ] Task 98: pending user decisions (S-M)
- [ ] **Checkpoint AJ:** offline-green, CI green, -O0/-O2 agree
