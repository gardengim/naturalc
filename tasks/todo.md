# naturalc MVP — Task Checklist

Details, acceptance criteria, and verification per task: `tasks/plan.md`.

## Phase 1: Walking skeleton
- [x] Task 1: Project scaffold + CLI argument surface (M)
- [x] Task 2: HIR v0 + fixture deserialization (M)
- [x] Task 3: Lower "hello world" HIR to `.ll` and link a running binary (M)
- [ ] **Checkpoint A:** tests/clippy green offline; fixture HIR → running binary; human review

## Phase 2: Language features (fixture-driven vertical slices)
- [ ] Task 4: Expressions, variables, and typed lets (M)
- [ ] Task 5: Control flow — if/else, while (M)
- [ ] Task 6: Function definitions and calls within one module (M)
- [ ] **Checkpoint B:** every HIR node kind has a lowering test; full-feature fixture runs correctly

## Phase 3: Front end
- [ ] Task 7: Frontend trait, diagnostics model, validation + retry loop (M)
- [ ] Task 8: Claude API client — `ClaudeFrontend` (M)
- [ ] Task 9: Prompt design + `--emit=hir` + first live end-to-end run (M)
- [ ] **Checkpoint C:** live `examples/main.txt` → binary; gibberish → error/exit≠0; `cargo test` still offline-green

## Phase 4: Compiler features + polish
- [ ] Task 10: Multi-module compilation and symbol linkage (M)
- [ ] Task 11: CLI completeness — `-c`, `--emit=llvm`, `-O`, `-v` (S)
- [ ] Task 12: Examples, README, smoke script (S)
- [ ] **Checkpoint D:** all SPEC.md success criteria met; MVP complete
