# naturalc

Compile natural language (or pseudocode, or plain code) into a native
binary. An LLM front end reads your input file and translates it into a
strongly typed intermediate representation; a deterministic Rust back end
lowers that IR through LLVM into a real executable.

```
input file ──▶ LLM front end ──▶ typed JSON HIR ──▶ deterministic lowering ──▶ LLVM ──▶ native binary
 (txt/md/…)     (Claude/OpenAI/                      (validated, never
                 Gemini)                              re-interpreted)
```

This is a personal exploration of one question: **can an LLM be a reliable
compiler front end if the IR contract is strict enough?** The back end is
deterministic and thoroughly tested; the interesting, unsolved part is
getting the model to reliably emit correct IR from ambiguous human input.

## Quick start

```sh
# Build
cargo build

# Run the full offline test suite (no network, no API key needed)
cargo test

# Lint
cargo clippy -- -D warnings

# Compile and run a plain-English program (needs a provider API key -- see below)
cargo run -- examples/fizzbuzz.txt -o fizzbuzz && ./fizzbuzz

# Compile from hand-written HIR JSON directly -- no LLM call, no key needed
cargo run -- tests/fixtures/hello_world.json -o hello && ./hello
```

## Configuring a provider

naturalc supports three LLM providers behind one interface. Set exactly one
of these environment variables (or pass `--api-key`/`--provider` explicitly
if more than one happens to be set):

| Provider | API key env var    | Model override env var | Notes |
|----------|---------------------|-------------------------|-------|
| Claude   | `ANTHROPIC_API_KEY` | `CLAUDE_MODEL`           | |
| OpenAI   | `OPENAI_API_KEY`    | `OPENAI_MODEL`           | `OPENAI_BASE_URL` also works for any OpenAI-compatible proxy (Azure, local servers, etc.) |
| Gemini   | `GEMINI_API_KEY`    | `GEMINI_MODEL`           | |

A `.env` file in the current directory is picked up automatically (never
overriding a real environment variable that's already set) -- convenient for
per-project keys without polluting your shell profile. See
`cargo run -- --list-models` to check what naturalc will actually call
without spending a token.

## CLI reference

```
naturalc <INPUT>... [-o <OUTPUT>]     compile and link to an executable
  -o, --output <PATH>    output path (default: a.out)
  -c                      compile to object file(s), do not link
  --emit <hir|llvm>       dump the intermediate representation instead of linking
  -O <0-3>                optimization level (default: 0)
  --provider <NAME>       claude | openai | gemini (default: auto-detected from env vars)
  --api-key <KEY>         override the provider's env var (prefer the env var when possible)
  --model <NAME>          override the provider's default model
  --list-models           print known model(s) per provider and exit -- no key or <INPUT> needed
  --effort <LEVEL>        low | medium | high reasoning effort, if the provider supports it
  --no-cache              bypass HIR caching for this invocation
  -v, --verbose           print pipeline stage timings and token usage
  --harness               run the LLM evaluation harness -- no key or <INPUT> needed up front
  --examples-dir <DIR>    case directory for --harness (default: examples)
```

Multiple input files compile as multiple modules, linked together (symbol
export/import resolved across them -- see `examples/multi/`).

Run `cargo run -- --help` for the authoritative, always-up-to-date list.

## Evaluating the LLM front end (harness)

`cargo test` proves the deterministic back end; it can't prove the LLM
reliably turns plain English into correct HIR, since that needs a real
provider call. `--harness` closes that gap: it runs every
`examples/*.expect.json` (and `examples/multi/*/expect.json`) case through
the compiler against every provider that has an API key set, and checks
observable behavior -- does it compile, exit code, stdout substrings,
whether a compile failure was correctly reported as an error diagnostic --
never exact HIR/`.ll` equality, since that would fail on any equally-valid
alternate encoding a model might produce. It's a native part of the
compiler (`src/harness.rs`), not a separate script -- it reuses the same
`Frontend`/`pipeline` code every ordinary compile goes through.

```sh
# Build first
cargo build

# At least one provider key set (same env vars as above)
export ANTHROPIC_API_KEY=...   # or OPENAI_API_KEY / GEMINI_API_KEY
cargo run -- --harness
```

Each line printed is `PASS`/`FAIL <case> [<provider>]` (or one `SKIP <case>`
line per case if no provider key is set at all). Exits non-zero if
anything failed. This makes real network calls -- run it yourself, never
from an agent tool call.

To add a case: drop a `<name>.expect.json` next to `examples/<name>.md`
(or `.txt`), or an `expect.json` inside an `examples/multi/<name>/`
directory. See `SPEC.md`'s "LLM Evaluation Harness" section for the exact
schema. The harness's own pass/fail/skip logic (`check_success`/
`check_failure` in `src/harness.rs`) is covered by ordinary, hermetic
`cargo test` -- no fake stub binary or separate self-test script needed.

Known gap: examples whose `main` reads CLI arguments (`cli_args.md`,
`calculator.md`) aren't covered yet -- the expectation schema has no field
for passing runtime arguments to the compiled binary.

## Writing input files

naturalc accepts plain prose, structured pseudocode, or a mix of both -- see
**[docs/writing-input.md](docs/writing-input.md)** for the language's
supported features and a set of guidelines for phrasing input so the model
translates it correctly. The `examples/` directory has real, working input
files covering arithmetic, control flow, arrays, sum types (ADTs), recursive
data structures, multi-file programs, and CLI arguments.

## Project layout

```
src/hir.rs           HIR type definitions (serde structs) + semantic validation
src/lower.rs         HIR -> LLVM IR text
src/link.rs          object emission, linking via clang
src/frontend/        Frontend trait, per-provider clients, SYSTEM_PROMPT, HIR caching
src/cli.rs           command-line argument surface
src/pipeline.rs       frontend retry policy, diagnostic gating, lower+link orchestration
src/harness.rs        --harness: LLM front-end evaluation harness (live, user-run)
examples/            sample input programs (+ *.expect.json harness cases)
tests/               fixture-driven integration tests (no live API needed)
docs/writing-input.md   guide to the language + phrasing guidelines
SPEC.md              the full technical spec (contract, all features, open questions)
```

For the technical contract (exact HIR schema, every feature's acceptance
criteria, testing strategy, and boundaries), see **`SPEC.md`** -- it is the
source of truth for anything this README summarizes.

## Status

Actively growing. The deterministic back end (HIR → LLVM → binary) is
solid and fixture-tested; the front end (prompt engineering for reliable
HIR generation) is the ongoing, harder half of the project. See `SPEC.md`
and `tasks/todo.md` for what's shipped and what's in progress.
