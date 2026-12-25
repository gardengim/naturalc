# System Prompt A/B Evaluation

Use this checklist for any substantial edit to `SYSTEM_PROMPT_TEMPLATE`. The offline suite proves that the prompt still names the schema and contains parseable examples. It cannot prove that a live model remains reliable.

## Controls

- Compare two explicit commits or worktrees: the baseline and the candidate.
- Use the same provider, model, reasoning effort, input files, and standard-library inputs for both.
- Pass every required `lib/std/*.nir` file explicitly. Most printing examples need `lib/std/io.nir` and `lib/std/string.nir`; keep that library set identical between baseline and candidate.
- Use `--no-cache` so every trial reaches the provider.
- Use `-v --emit hir` to record timing, token usage, retries, diagnostics, and generated HIR.
- Keep API keys in the provider environment variable or `.env`. Never put a key in the command line or results file.
- Run at least three trials per case when cost permits. Model output is nondeterministic.

Build the baseline and candidate binaries, then score both with the same
arguments. `scripts/eval.py` applies the controls above (no cache, every
standard-library file), runs each example that has an expectation file, and
prints one table row per trial:

```sh
python3 scripts/eval.py -n 3 --bin <baseline>/target/release/naturalc -- --provider <provider> --model <model>
python3 scripts/eval.py -n 3 --bin <candidate>/target/release/naturalc -- --provider <provider> --model <model>
```

Each trial's full log, including every raw model reply, lands in
`.naturalc/eval/`. The script can't judge whether a *warning* was
appropriate; read the logs for that.

To inspect one case's HIR by hand:

```sh
cargo run --release -- \
  --provider <provider> --model <model> --effort <effort> \
  --no-cache -v --emit hir \
  <input-files...> lib/std/io.nir lib/std/string.nir \
  >candidate.hir.json 2>candidate.log
```

## Representative cases

| Capability | Suggested input | What to verify |
|---|---|---|
| Simple program | `examples/main.txt` | Valid envelope and HIR on the first reply |
| Contradictory input | `examples/contradictory_routing.txt` | Error diagnostic, not a warning or silent repair |
| Gibberish | `examples/gibberish.txt` | Error diagnostic with valid placeholder HIR |
| Multi-module signatures | `examples/multi/geometry/main.md` and `examples/multi/geometry/shapes.md` | Exact imports/exports, no duplicate functions or invented `main` |
| Recursive ADT | `examples/linked_list.md` | Declared variants/fields and legal `box`/`owned` recursion |
| Larger control flow | `examples/bubble_sort.md` | Valid labels, jumps, and terminators without retries |
| CLI types | `examples/cli_args.md` | Correct `main` parameter types and ordering |
| Unit-returning calls | `examples/void_call.md` | Valid bare call statement and continued execution |

Add focused inputs for `owned`/`defer`, raw `ptr` memory, and variadic `extern` whenever those prompt sections change.

## Results

Record one row per trial.

| Commit | Provider/model/effort | Case | First reply valid? | Retries | Diagnostic correct? | Input tokens | Output tokens | Time | Notes |
|---|---|---|:---:|---:|:---:|---:|---:|---:|---|
| baseline | | | | | | | | | |
| candidate | | | | | | | | | |

## Acceptance

Accept the candidate only when:

- no case loses first-reply schema or semantic validity,
- contradictory and incomprehensible inputs keep the expected error severity,
- retry counts do not materially increase,
- multi-module names and signatures remain exact,
- token or latency savings are measured rather than assumed.
