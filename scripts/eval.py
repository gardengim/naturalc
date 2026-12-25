#!/usr/bin/env python3
"""Run every example that has an expectation file through a live model.

Needs a provider key in the environment or .env (never on the command line):

    cargo build --release
    python3 scripts/eval.py                          # every case, once
    python3 scripts/eval.py fizzbuzz shapes -n 3     # some cases, three trials
    python3 scripts/eval.py -- --provider gemini --effort low

Arguments after `--` go to naturalc unchanged. Prints one Markdown table row
per trial (see docs/prompt-ab-evaluation.md) and exits 1 if any trial failed.

Expectation file: `examples/NAME.expect.json` for `NAME.md`/`NAME.txt`, or
`examples/multi/NAME/expect.json` for every input in that directory.

    compiles                 whether naturalc must succeed
    expect_error_diagnostic  it must fail by judging the *input* wrong, not
                             through an API, repair, or clang failure
    args                     command-line arguments for the compiled program
    exit_code                the program's exit code
    stdout_contains          strings its stdout must contain
"""

import argparse
import json
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LOG_DIR = ROOT / ".naturalc" / "eval"
COMPILE_TIMEOUT = 1800  # two passes plus repairs per file, on a slow model
RUN_TIMEOUT = 10
# Failures that say nothing about the model's judgment of the input.
NOT_A_JUDGMENT = re.compile(
    r"repair|frontend failed|clang|API|request to|failed to (parse|read)|no LLM provider"
)


def find_cases():
    """Case name -> (input files, expectation)."""
    cases = {}
    for expect in sorted((ROOT / "examples").glob("*.expect.json")):
        name = expect.name.removesuffix(".expect.json")
        inputs = [p for ext in (".md", ".txt") if (p := expect.with_name(name + ext)).exists()]
        cases[name] = (inputs, json.loads(expect.read_text()))
    for expect in sorted((ROOT / "examples" / "multi").glob("*/expect.json")):
        cases[expect.parent.name] = (sorted(expect.parent.glob("*.md")), json.loads(expect.read_text()))
    return cases


def check_compile(expect, returncode, stderr):
    """None if the compile went as expected, else why not."""
    if expect["compiles"]:
        return None if returncode == 0 else "did not compile"
    if returncode == 0:
        return "compiled, but should have been rejected"
    if expect.get("expect_error_diagnostic"):
        errors = [line for line in stderr.splitlines() if line.startswith("naturalc: ") and "error: " in line]
        if not errors or any(NOT_A_JUDGMENT.search(line) for line in errors):
            return "failed for a reason other than an error diagnostic"
    return None


def check_run(expect, returncode, stdout):
    """None if the program behaved as expected, else why not."""
    if returncode != expect.get("exit_code", 0):
        return f"exit code {returncode}, expected {expect.get('exit_code', 0)}"
    missing = [s for s in expect.get("stdout_contains", []) if s not in stdout]
    return f"stdout lacks {missing[0]!r}" if missing else None


def tokens(stderr, kind):
    """(input, output) tokens naturalc -v reported for `kind`, or None."""
    m = re.search(rf"token usage \({kind}\): (\d+) input, (\d+) output", stderr)
    return (int(m[1]), int(m[2])) if m else None


def run_trial(binary, name, inputs, expect, passthrough, trial):
    libs = sorted((ROOT / "lib" / "std").glob("*.nir"))
    with tempfile.TemporaryDirectory() as tmp:
        program = Path(tmp) / name
        start = time.monotonic()
        try:
            compiled = subprocess.run(
                [binary, *inputs, *libs, "-o", program, "--no-cache", "-v", *passthrough],
                cwd=ROOT, capture_output=True, text=True, errors="replace", timeout=COMPILE_TIMEOUT,
            )
        except subprocess.TimeoutExpired:
            return {"problem": f"compile timed out after {COMPILE_TIMEOUT}s", "seconds": COMPILE_TIMEOUT}
        seconds = time.monotonic() - start

        problem, output = check_compile(expect, compiled.returncode, compiled.stderr), ""
        if problem is None and expect["compiles"]:
            try:
                ran = subprocess.run(
                    [program, *expect.get("args", [])],
                    capture_output=True, text=True, errors="replace",
                    stdin=subprocess.DEVNULL, timeout=RUN_TIMEOUT,
                )
                output = ran.stdout
                problem = check_run(expect, ran.returncode, output)
            except subprocess.TimeoutExpired:
                problem = f"program still running after {RUN_TIMEOUT}s"

    LOG_DIR.mkdir(parents=True, exist_ok=True)
    (LOG_DIR / f"{name}.{trial}.log").write_text(f"{compiled.stderr}\n--- program stdout ---\n{output}")
    return {
        "problem": problem,
        "seconds": seconds,
        "initial": tokens(compiled.stderr, "initial"),
        "repair": tokens(compiled.stderr, "repair"),
    }


def self_test():
    ok = {"compiles": True, "exit_code": 0, "stdout_contains": ["a\nb"]}
    reject = {"compiles": False, "expect_error_diagnostic": True}
    assert check_compile(ok, 0, "") is None and check_compile(ok, 1, "")
    assert check_compile(reject, 1, "naturalc: x.txt:1: error: rules conflict") is None
    assert check_compile(reject, 0, "")
    assert check_compile(reject, 1, "naturalc: x.txt: error: Claude API error: overloaded")
    assert check_compile(reject, 1, "naturalc: x.txt: error: semantic repair failed after 2 attempt(s)")
    assert check_run(ok, 0, "a\nb\n") is None
    assert check_run(ok, 0, "b\na\n") and check_run(ok, 1, "a\nb\n")
    assert tokens("naturalc: token usage (repair): 12 input, 34 output", "repair") == (12, 34)
    assert tokens("naturalc: token usage (initial): n/a", "initial") is None
    cases = find_cases()
    for name, (inputs, expect) in cases.items():
        assert inputs, f"{name}: expectation has no input file"
        known = {"compiles", "expect_error_diagnostic", "args", "exit_code", "stdout_contains"}
        assert expect.keys() <= known, f"{name}: unknown keys {expect.keys() - known}"
    print(f"ok ({len(cases)} cases)")


def main():
    argv, passthrough = sys.argv[1:], []
    if "--" in argv:
        split = argv.index("--")
        argv, passthrough = argv[:split], argv[split + 1:]
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("cases", nargs="*", help="case names (default: all)")
    parser.add_argument("-n", "--trials", type=int, default=1)
    parser.add_argument("--bin", default=str(ROOT / "target" / "release" / "naturalc"))
    parser.add_argument("--list", action="store_true", help="list case names and exit")
    parser.add_argument("--self-test", action="store_true", help="check this script offline and exit")
    args = parser.parse_args(argv)

    if args.self_test:
        return self_test()
    cases = find_cases()
    if args.list:
        return print("\n".join(cases))
    if unknown := [c for c in args.cases if c not in cases]:
        parser.error(f"unknown case(s): {', '.join(unknown)} (see --list)")
    if not Path(args.bin).exists():
        parser.error(f"{args.bin} not found; run `cargo build --release` first")

    passed = clean = total = 0
    print("| Case | Trial | Result | No repair? | Input tokens | Output tokens | Time |")
    print("|---|---:|---|:---:|---:|---:|---:|")
    for name in args.cases or cases:
        inputs, expect = cases[name]
        for trial in range(1, args.trials + 1):
            r = run_trial(args.bin, name, inputs, expect, passthrough, trial)
            spent = [t for t in (r.get("initial"), r.get("repair")) if t]
            first_try = r["problem"] is None and not r.get("repair")
            total, passed, clean = total + 1, passed + (r["problem"] is None), clean + first_try
            print(
                f"| {name} | {trial} | {'pass' if r['problem'] is None else 'FAIL: ' + r['problem']} "
                f"| {'yes' if first_try else 'no'} "
                f"| {sum(t[0] for t in spent) if spent else '-'} | {sum(t[1] for t in spent) if spent else '-'} "
                f"| {r['seconds']:.0f}s |",
                flush=True,
            )
    print(f"\n{passed}/{total} passed, {clean}/{total} without a repair. Logs: {LOG_DIR.relative_to(ROOT)}/")
    return 0 if passed == total else 1


if __name__ == "__main__":
    sys.exit(main())
