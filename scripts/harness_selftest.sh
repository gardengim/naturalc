#!/usr/bin/env bash
# scripts/harness_selftest.sh -- hermetic, offline test of harness.sh's
# OWN pass/fail/skip logic. Uses a fake `naturalc`-shaped stub binary
# (never the real compiler, never a live LLM call) whose behavior is
# driven by a "SCENARIO:" directive in the fake input file, the same way
# MockFrontend stands in for a live LLM in `cargo test`. Safe to run from
# anywhere, including an agent tool call -- it makes no network calls.
#
# Usage: scripts/harness_selftest.sh
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORK_DIR=$(mktemp -d)
trap 'rm -rf "$WORK_DIR"' EXIT

FAKE_BIN="$WORK_DIR/fake_naturalc"
cat > "$FAKE_BIN" << 'STUB'
#!/usr/bin/env bash
# Fake naturalc for the harness self-test -- NOT the real compiler.
# Reads a "SCENARIO:" directive from the first input file to decide how
# to behave, so harness_selftest.sh can exercise harness.sh's pass/fail
# logic without ever calling a real LLM.
first_input="$1"
args=("$@")
out=""
for ((i = 0; i < ${#args[@]}; i++)); do
    if [ "${args[$i]}" = "-o" ]; then
        out="${args[$((i + 1))]}"
    fi
done

scenario=$(grep -m1 '^SCENARIO:' "$first_input" | cut -d: -f2-)

case "$scenario" in
    compile_fail_with_error_diagnostic)
        echo "fake.md: error: simulated compile failure" >&2
        exit 1
        ;;
    compile_fail_no_error_diagnostic)
        echo "fake: some other failure, not a diagnostic" >&2
        exit 1
        ;;
    compile_ok:*)
        payload="${scenario#compile_ok:}"
        stdout_val="${payload%%:*}"
        exit_val="${payload##*:}"
        {
            echo '#!/usr/bin/env bash'
            echo "printf '%s' \"$stdout_val\""
            echo "exit $exit_val"
        } > "$out"
        chmod +x "$out"
        exit 0
        ;;
    *)
        echo "fake_naturalc: unrecognized SCENARIO in $first_input" >&2
        exit 3
        ;;
esac
STUB
chmod +x "$FAKE_BIN"

EXAMPLES_DIR="$WORK_DIR/examples"
mkdir -p "$EXAMPLES_DIR"

write_case() {
    local name="$1" scenario="$2" expect_json="$3"
    echo "SCENARIO:$scenario" > "$EXAMPLES_DIR/$name.md"
    echo "$expect_json" > "$EXAMPLES_DIR/$name.expect.json"
}

write_case "case_pass" "compile_ok:hello:0" '{"compiles": true, "exit_code": 0, "stdout_contains": ["hello"]}'
write_case "case_wrong_exit_code" "compile_ok:hello:0" '{"compiles": true, "exit_code": 7}'
write_case "case_missing_substring" "compile_ok:hello:0" '{"compiles": true, "exit_code": 0, "stdout_contains": ["goodbye"]}'
write_case "case_compile_should_fail_but_succeeded" "compile_ok:hello:0" '{"compiles": false}'
write_case "case_expected_error_diag_present" "compile_fail_with_error_diagnostic" '{"compiles": false, "expect_error_diagnostic": true}'
write_case "case_expected_error_diag_missing" "compile_fail_no_error_diagnostic" '{"compiles": false, "expect_error_diagnostic": true}'
write_case "case_expected_compile_fail_but_it_compiled" "compile_ok:hello:0" '{"compiles": false}'

failures=0
check() {
    local desc="$1" expected="$2" actual="$3"
    if [ "$expected" != "$actual" ]; then
        echo "SELFTEST FAIL: $desc -- expected [$expected], got [$actual]"
        failures=$((failures + 1))
    else
        echo "SELFTEST OK: $desc"
    fi
}

# --- Scenario A: an API key is set, mixed pass/fail cases ---
output_a=$(ANTHROPIC_API_KEY=fake-key-for-selftest EXAMPLES_DIR="$EXAMPLES_DIR" NATURALC_BIN="$FAKE_BIN" bash "$SCRIPT_DIR/harness.sh" 2>&1)
exit_a=$?

echo "$output_a" | grep -q "^PASS case_pass \[claude\]$" && check "case_pass PASSes" "0" "0" || check "case_pass PASSes" "0" "1"
echo "$output_a" | grep -q "^FAIL case_wrong_exit_code \[claude\]: expected exit code 7, got 0$" && check "case_wrong_exit_code FAILs with the right message" "0" "0" || check "case_wrong_exit_code FAILs with the right message" "0" "1"
echo "$output_a" | grep -q "^FAIL case_missing_substring \[claude\]: stdout missing expected substring: goodbye$" && check "case_missing_substring FAILs with the right message" "0" "0" || check "case_missing_substring FAILs with the right message" "0" "1"
echo "$output_a" | grep -q "^FAIL case_compile_should_fail_but_succeeded \[claude\]: expected compilation to fail, it succeeded$" && check "case_compile_should_fail_but_succeeded FAILs" "0" "0" || check "case_compile_should_fail_but_succeeded FAILs" "0" "1"
echo "$output_a" | grep -q "^PASS case_expected_error_diag_present \[claude\]$" && check "case_expected_error_diag_present PASSes" "0" "0" || check "case_expected_error_diag_present PASSes" "0" "1"
echo "$output_a" | grep -q "^FAIL case_expected_error_diag_missing \[claude\]: expected an error diagnostic" && check "case_expected_error_diag_missing FAILs" "0" "0" || check "case_expected_error_diag_missing FAILs" "0" "1"
check "overall exit code is non-zero when any case fails" "1" "$([ $exit_a -ne 0 ] && echo 1 || echo 0)"

# --- Scenario B: no API key set at all -> every case SKIPs, exit 0 ---
rm -rf "$EXAMPLES_DIR"
mkdir -p "$EXAMPLES_DIR"
write_case "case_pass" "compile_ok:hello:0" '{"compiles": true, "exit_code": 0, "stdout_contains": ["hello"]}'

output_b=$(env -u ANTHROPIC_API_KEY -u OPENAI_API_KEY -u GEMINI_API_KEY EXAMPLES_DIR="$EXAMPLES_DIR" NATURALC_BIN="$FAKE_BIN" bash "$SCRIPT_DIR/harness.sh" 2>&1)
exit_b=$?
echo "$output_b" | grep -q "^SKIP case_pass: no provider API key set" && check "no-key case is SKIPped" "0" "0" || check "no-key case is SKIPped" "0" "1"
check "overall exit code is zero when nothing failed (only skipped)" "0" "$exit_b"

echo
if [ "$failures" -eq 0 ]; then
    echo "harness_selftest.sh: all checks passed"
    exit 0
else
    echo "harness_selftest.sh: $failures check(s) failed"
    exit 1
fi
