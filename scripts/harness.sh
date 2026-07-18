#!/usr/bin/env bash
# scripts/harness.sh -- runs every examples/*.expect.json (and
# examples/multi/*/expect.json) case through the naturalc CLI against
# every LLM provider with an API key set in the environment, checking
# observable behavior (compiles, exit code, stdout substrings, an error
# diagnostic being present) -- never exact HIR/.ll equality, which would
# be brittle against equally-valid model output. See SPEC.md's "LLM
# Evaluation Harness" section for the full design and expectation-file
# schema. Fulfills Task 12's `scripts/smoke.sh` requirement.
#
# Requires: jq. The naturalc binary must already be built (this script
# does not build it) -- override its path with NATURALC_BIN, and the
# examples directory with EXAMPLES_DIR (both mainly for the self-test in
# scripts/harness_selftest.sh).
#
# This script makes real network calls to whichever provider(s) have a
# key set -- it is meant to be run by a human with API keys configured,
# never invoked from an agent tool call.
set -uo pipefail

BIN="${NATURALC_BIN:-target/debug/naturalc}"
EXAMPLES_DIR="${EXAMPLES_DIR:-examples}"
TMP_DIR=$(mktemp -d)
trap 'rm -rf "$TMP_DIR"' EXIT

if ! command -v jq >/dev/null 2>&1; then
    echo "harness.sh: jq is required but not found on PATH" >&2
    exit 2
fi

declare -a PROVIDERS=()
[ -n "${ANTHROPIC_API_KEY:-}" ] && PROVIDERS+=("claude")
[ -n "${OPENAI_API_KEY:-}" ] && PROVIDERS+=("openai")
[ -n "${GEMINI_API_KEY:-}" ] && PROVIDERS+=("gemini")

PASS_COUNT=0
FAIL_COUNT=0
SKIP_COUNT=0

# run_case <case_name> <expect_file> <input_file>...
run_case() {
    local case_name="$1"
    local expect_file="$2"
    shift 2
    local -a inputs=("$@")

    if [ ${#PROVIDERS[@]} -eq 0 ]; then
        echo "SKIP $case_name: no provider API key set (ANTHROPIC_API_KEY / OPENAI_API_KEY / GEMINI_API_KEY)"
        SKIP_COUNT=$((SKIP_COUNT + 1))
        return
    fi

    local expect_compiles
    expect_compiles=$(jq -r '.compiles' "$expect_file")

    for provider in "${PROVIDERS[@]}"; do
        local out_bin="$TMP_DIR/${case_name}_${provider}"
        local stderr_file="$TMP_DIR/${case_name}_${provider}.stderr"

        "$BIN" "${inputs[@]}" -o "$out_bin" --provider "$provider" --no-cache >/dev/null 2>"$stderr_file"
        local compile_exit=$?

        if [ "$expect_compiles" = "true" ]; then
            if [ "$compile_exit" -ne 0 ]; then
                echo "FAIL $case_name [$provider]: expected to compile, naturalc exited $compile_exit"
                sed 's/^/    /' "$stderr_file"
                FAIL_COUNT=$((FAIL_COUNT + 1))
                continue
            fi

            local expect_exit_code run_stdout run_exit
            expect_exit_code=$(jq -r '.exit_code' "$expect_file")
            run_stdout=$("$out_bin")
            run_exit=$?

            local case_ok=1
            if [ "$run_exit" -ne "$expect_exit_code" ]; then
                echo "FAIL $case_name [$provider]: expected exit code $expect_exit_code, got $run_exit"
                case_ok=0
            fi
            while IFS= read -r substr; do
                [ -z "$substr" ] && continue
                if [[ "$run_stdout" != *"$substr"* ]]; then
                    echo "FAIL $case_name [$provider]: stdout missing expected substring: $substr"
                    case_ok=0
                fi
            done < <(jq -r '.stdout_contains[]? // empty' "$expect_file")

            if [ "$case_ok" -eq 1 ]; then
                echo "PASS $case_name [$provider]"
                PASS_COUNT=$((PASS_COUNT + 1))
            else
                FAIL_COUNT=$((FAIL_COUNT + 1))
            fi
        else
            if [ "$compile_exit" -eq 0 ]; then
                echo "FAIL $case_name [$provider]: expected compilation to fail, it succeeded"
                FAIL_COUNT=$((FAIL_COUNT + 1))
                continue
            fi

            local expect_error_diag
            expect_error_diag=$(jq -r '.expect_error_diagnostic // false' "$expect_file")
            if [ "$expect_error_diag" = "true" ] && ! grep -q ': error: ' "$stderr_file"; then
                echo "FAIL $case_name [$provider]: expected an error diagnostic in stderr, none found"
                sed 's/^/    /' "$stderr_file"
                FAIL_COUNT=$((FAIL_COUNT + 1))
                continue
            fi

            echo "PASS $case_name [$provider]"
            PASS_COUNT=$((PASS_COUNT + 1))
        fi
    done
}

# Single-module cases: examples/<name>.expect.json paired with
# examples/<name>.md or examples/<name>.txt.
shopt -s nullglob
for expect_file in "$EXAMPLES_DIR"/*.expect.json; do
    name=$(basename "$expect_file" .expect.json)
    input=""
    for ext in md txt; do
        if [ -f "$EXAMPLES_DIR/$name.$ext" ]; then
            input="$EXAMPLES_DIR/$name.$ext"
            break
        fi
    done
    if [ -z "$input" ]; then
        echo "FAIL $name: no matching input file ($EXAMPLES_DIR/$name.md or .txt)"
        FAIL_COUNT=$((FAIL_COUNT + 1))
        continue
    fi
    run_case "$name" "$expect_file" "$input"
done

# Multi-module cases: examples/multi/<name>/expect.json paired with every
# .md/.txt file in that directory.
if [ -d "$EXAMPLES_DIR/multi" ]; then
    for dir in "$EXAMPLES_DIR"/multi/*/; do
        expect_file="${dir}expect.json"
        [ -f "$expect_file" ] || continue
        name=$(basename "$dir")
        inputs=("$dir"*.md "$dir"*.txt)
        if [ ${#inputs[@]} -eq 0 ]; then
            echo "FAIL $name: no input files found in $dir"
            FAIL_COUNT=$((FAIL_COUNT + 1))
            continue
        fi
        run_case "$name" "$expect_file" "${inputs[@]}"
    done
fi
shopt -u nullglob

echo
echo "== $PASS_COUNT passed, $FAIL_COUNT failed, $SKIP_COUNT skipped =="
[ "$FAIL_COUNT" -eq 0 ]
