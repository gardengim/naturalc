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
cargo run -- tests/fixtures/hello_world.nir -o hello && ./hello
```

### The standard library is built in

Printing, number-to-text conversion, `exit`, and math functions live in
`lib/std/*.nir`. They are built into the compiler and added to a compile only
when a program imports from them, so you don't pass them yourself. A file you
do pass wins: an input that exports the same function is used instead. With
`-c` or `--emit=llvm`, a library the program needs is written next to your own
output as `naturalc_std_<name>.o` / `.ll`; link it too.

| Source | Provides |
|------|----------|
| `lib/std/io.nir` | `print`, plus raw-terminal input (`read_key`, `enable_raw_mode`, `disable_raw_mode`, `sleep_ms`) |
| `lib/std/string.nir` | `int_to_str`, `float_to_str`, `bool_to_str` |
| `lib/std/process.nir` | `exit` |
| `lib/std/math.nir` | `sqrt_f64`, `pow_f64`, `abs_*`, `min_i64`/`max_i64`, `fmin_f64`/`fmax_f64`, `floor_f64`, `ceil_f64` |

## Configuring a provider

naturalc supports five LLM providers behind one interface. Set exactly one
of these environment variables (or pass `--provider` to name one explicitly
when more than one is set; `--api-key` must be paired with `--provider`):

| Provider | API key env var    | Model override env var | Notes |
|----------|---------------------|-------------------------|-------|
| Claude   | `ANTHROPIC_API_KEY` | `CLAUDE_MODEL`           | |
| OpenAI   | `OPENAI_API_KEY`    | `OPENAI_MODEL`           | `OPENAI_BASE_URL` also works for any OpenAI-compatible proxy (Azure, local servers, etc.) |
| Gemini   | `GEMINI_API_KEY`    | `GEMINI_MODEL`           | |
| xAI      | `XAI_API_KEY`       | `XAI_MODEL`              | Grok, via the same OpenAI-compatible request shape as OpenAI itself |
| Mistral  | `MISTRAL_API_KEY`   | `MISTRAL_MODEL`          | Also via the OpenAI-compatible shape |

`--model` also accepts a `"<provider>/<name>"` prefix (e.g.
`gemini/gemini-3-flash-preview`, `xai/grok-4`) to set both at once --
useful with `--list-models` when no provider is picked yet.

### Provider support status

Every provider goes through the same offline-tested request/response
code (`cargo test` covers all five with canned JSON, no live key
needed). "Live-verified" means someone has actually run a real compile
against that provider and confirmed correct output -- not every
provider has had that happen yet.

| Provider | Offline tests | Live-verified |
|----------|:---:|:---:|
| Gemini   | ✅ | ✅ confirmed working (gemini-2.5-flash, gemini-3.5-flash, gemini-3-flash-preview) |
| Claude   | ✅ | ⚠️ implemented, not yet live-tested |
| OpenAI   | ✅ | ⚠️ implemented, not yet live-tested |
| xAI      | ✅ | ⚠️ implemented, not yet live-tested |
| Mistral  | ✅ | ⚠️ implemented, not yet live-tested |

If you try one of the ⚠️ providers and it works (or doesn't), that's
useful signal -- the code path is identical in shape to Gemini's, but
each provider's real API has its own quirks offline tests can't catch
(exact error JSON shapes, rate limits, model-name validity, whether
`reasoning.effort`/`cache_control` are actually honored as sent).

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
  -O <0-3>                optimization level (default: 2)
  -p, --provider <NAME>   claude | openai | gemini | xai | mistral (default: auto-detected from env vars)
  --api-key <KEY>         override the provider's env var (prefer the env var when possible)
  -m, --model <NAME>      override the provider's default model; also
                          accepts "<provider>/<name>" (e.g.
                          "gemini/gemini-3-flash-preview") to set both
  --list-models           print known model(s) per provider and exit -- no key or <INPUT> needed
  --effort <LEVEL>        low | medium | high reasoning effort, if the provider supports it
  --no-cache              bypass HIR caching for this invocation
  -l, --link-lib <NAME>   link a native library, as with clang's -l (repeatable)
  -L, --link-search <DIR> directory to search for libraries named by -l (repeatable)
  -I, --include <DIR>     directory to search for an input file not found as given (repeatable)
  -v, --verbose           print pipeline stage timings, each raw model
                          reply (and thinking trace, where the provider
                          returns one), per-call and total token usage
```

Multiple input files compile as multiple modules, linked together (symbol
export/import resolved across them -- see `examples/multi/`). An input ending
in `.nir` is read as HIR JSON and one ending in `.ll` as LLVM IR; neither
calls a model.

Run `cargo run -- --help` for the authoritative, always-up-to-date list.

### HIR cache

Model replies are cached in `.naturalc/cache/`, relative to the directory you
run naturalc from. A repeat compile of an unchanged input (same source,
system prompt and library modules) skips the model call (with
`-v`, it prints `cache hit`). Replies are only cached once clang has accepted the IR, or after
`--emit`, so a reply clang rejects is never replayed. Use `--no-cache` to skip
the cache for one run, and delete the directory to clear it:

```
rm -rf .naturalc/cache
```

`.nir` and `.ll` inputs never touch the cache or the model.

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
examples/            sample input programs (+ *.expect.json expectation cases)
lib/std/             the standard library, as HIR
scripts/eval.py      runs the examples through a live model and scores them
tests/               fixture-driven integration tests (no live API needed)
docs/writing-input.md   guide to the language + phrasing guidelines
SPEC.md              the full technical spec (contract, all features, open questions)
```

For the technical contract (exact HIR schema, every feature's acceptance
criteria, testing strategy, and boundaries), see **`SPEC.md`** -- it is the
source of truth for anything this README summarizes.

## Measuring a model

`scripts/eval.py` compiles every example that has a `*.expect.json` file with
a live model, runs the result, and reports which passed, which needed a
repair, and the tokens and time spent:

```sh
cargo build --release
python3 scripts/eval.py -n 3 -- --provider gemini
```

It costs real tokens, needs a provider key, and is never run by `cargo test`.
See `docs/prompt-ab-evaluation.md` for comparing two prompts with it.

## Status

Actively growing. The deterministic back end (HIR → LLVM → binary) is
solid and fixture-tested; the front end (prompt engineering for reliable
HIR generation) is the ongoing, harder half of the project. See `SPEC.md`
and `tasks/todo.md` for what's shipped and what's in progress.
