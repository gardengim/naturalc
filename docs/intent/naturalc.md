# Intent: naturalc

Confirmed 2026-07-14 via interview.

## Outcome

`naturalc` is a natural-language-to-native-binary compiler: an LLM front end
translates any program-shaped input file (txt, md, pseudocode, or actual code)
into a JSON-based high-level IR; a deterministic Rust back end lowers that IR
via LLVM into a native executable.

## CLI UX

Behaves like a typical compiler (`cc`, `rustc` style):
`naturalc main.txt -o main`, with familiar flags for output path, optimization
level, compile-without-link, linking, etc.

## IR contract

- The JSON high-level IR is **always fully typed**, even when the input omits
  types. The LLM infers missing types using default rules similar to Rust and
  other modern compiled languages. Untyped-ness exists only in the input,
  never in the IR.
- IR v1 covers only the basics — functions, variables, calls, basic control
  flow — and grows gradually.

## Compiler features

Real compiler behavior, not a toy wrapper:

- Modularization
- Symbol linkage: functions/variables correctly exported, imported, and called
  across modules
- Optimization
- Standard library via libc (for now)

## Diagnostics

The LLM is also the diagnostic layer:

- **Warning** on slightly ambiguous input
- **Compile error** on logic errors or incomprehensible text
- Vague-but-comprehensible input is accepted; it just consumes extra tokens

## Success (MVP)

`naturalc examples/main.txt -o main`, where `main.txt` describes a small but
real program, produces a correct native executable — the full pipeline
(LLM → typed JSON IR → LLVM → binary) working end to end.

## Out of scope (MVP)

- Dynamic typing or a dynamic runtime
- Structs, generics, closures, a full type system
- The LLM-drives-LLVM-directly-via-tool-calls approach (considered, rejected)
- Standard library beyond libc
- IR completeness beyond the basics

## Deliberately open (decide at design time)

- If-based vs. switch-based control flow as the IR primitive
- Building LLVM IR programmatically (e.g. inkwell) vs. emitting `.ll` text and
  invoking LLVM/Clang
