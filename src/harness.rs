//! `--harness` -- runs every `examples/*.expect.json` case through the
//! real naturalc pipeline against every provider with an API key set,
//! checking observable behavior (compiles, exit code, stdout substrings,
//! an error diagnostic being present) -- never exact HIR/`.ll` equality,
//! which would be brittle against equally-valid model output. See
//! SPEC.md's "LLM Evaluation Harness" section for the full design and
//! expectation-file schema.
//!
//! Native replacement for the former `scripts/harness.sh`: same
//! behavior, but implemented inside the compiler itself rather than a
//! separate bash+jq script, and reusing the exact same `Frontend`/
//! `pipeline` machinery a normal compile goes through -- no separate
//! code path to drift out of sync with.
//!
//! Makes real network calls -- run by a human, never from an agent tool
//! call, same boundary as every other live check in this project.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::frontend::{self, Frontend, Provider};
use crate::pipeline;

/// One case's expected observable behavior. `compiles` is required; every
/// other field only matters for the corresponding branch (`exit_code`/
/// `stdout_contains` when `compiles == true`, `expect_error_diagnostic`
/// when `compiles == false`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectFile {
    pub compiles: bool,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub stdout_contains: Vec<String>,
    #[serde(default)]
    pub expect_error_diagnostic: bool,
}

/// One discovered case: its expectation plus the input file(s) that
/// produce it (one file for a single-module case, several for a
/// multi-module case under `examples/multi/<name>/`).
#[derive(Debug)]
pub struct Case {
    pub name: String,
    pub expect: ExpectFile,
    pub inputs: Vec<PathBuf>,
}

fn parse_expect_file(path: &Path) -> Result<ExpectFile, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("failed to parse {}: {e}", path.display()))
}

/// Discovers every case under `examples_dir`: single-module
/// (`<name>.expect.json` paired with a sibling `<name>.md`/`.txt`) and
/// multi-module (`multi/<name>/expect.json` paired with every `.md`/
/// `.txt` file in that directory), in sorted order for reproducible
/// output.
pub fn discover_cases(examples_dir: &Path) -> Result<Vec<Case>, String> {
    let mut cases = Vec::new();

    let mut entries: Vec<PathBuf> = std::fs::read_dir(examples_dir)
        .map_err(|e| format!("failed to read {}: {e}", examples_dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();

    for path in &entries {
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let Some(name) = file_name.strip_suffix(".expect.json") else { continue };

        let expect = parse_expect_file(path)?;
        let input = ["md", "txt"]
            .iter()
            .map(|ext| examples_dir.join(format!("{name}.{ext}")))
            .find(|p| p.exists());
        let Some(input) = input else {
            return Err(format!("{name}: no matching input file ({name}.md or .txt)"));
        };
        cases.push(Case { name: name.to_string(), expect, inputs: vec![input] });
    }

    let multi_dir = examples_dir.join("multi");
    if multi_dir.is_dir() {
        let mut multi_entries: Vec<PathBuf> = std::fs::read_dir(&multi_dir)
            .map_err(|e| format!("failed to read {}: {e}", multi_dir.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        multi_entries.sort();

        for dir in &multi_entries {
            let expect_path = dir.join("expect.json");
            if !expect_path.exists() {
                continue;
            }
            let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
            let expect = parse_expect_file(&expect_path)?;
            let mut inputs: Vec<PathBuf> = std::fs::read_dir(dir)
                .map_err(|e| format!("failed to read {}: {e}", dir.display()))?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| matches!(p.extension().and_then(|e| e.to_str()), Some("md" | "txt")))
                .collect();
            inputs.sort();
            if inputs.is_empty() {
                return Err(format!("{name}: no input files found in {}", dir.display()));
            }
            cases.push(Case { name, expect, inputs });
        }
    }

    Ok(cases)
}

/// Checks a successful compile+run against `expect` (only meaningful when
/// `expect.compiles == true`). Pure -- no I/O, fully unit-testable
/// without a live LLM call.
pub fn check_success(expect: &ExpectFile, run_stdout: &str, run_exit_code: i32) -> Result<(), String> {
    let mut problems = Vec::new();
    if let Some(expected) = expect.exit_code
        && expected != run_exit_code
    {
        problems.push(format!("expected exit code {expected}, got {run_exit_code}"));
    }
    for substr in &expect.stdout_contains {
        if !run_stdout.contains(substr.as_str()) {
            problems.push(format!("stdout missing expected substring: {substr}"));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("; "))
    }
}

/// Checks a failed compile against `expect` (only meaningful when
/// `expect.compiles == false`). `error_message` is the compile error's
/// own `Display` text -- checked for `Diagnostic`'s `": error: "` marker
/// the same way a real error diagnostic renders it (`src/diag.rs`). Pure.
pub fn check_failure(expect: &ExpectFile, error_message: &str) -> Result<(), String> {
    if expect.expect_error_diagnostic && !error_message.contains(": error: ") {
        return Err(format!("expected an error diagnostic, none found in: {error_message}"));
    }
    Ok(())
}

/// One case-against-one-provider result.
enum Outcome {
    Pass,
    Fail(String),
}

/// Compiles and (if `expect.compiles`) runs `case` against `provider`,
/// returning the checked outcome. The only part of this module that
/// touches the network/filesystem for real -- everything it delegates to
/// (`check_success`/`check_failure`) is pure and separately tested.
fn run_one(case: &Case, provider: Provider) -> Outcome {
    let frontend: Box<dyn Frontend> = match frontend::build_frontend(provider, None, None, None) {
        Ok(f) => f,
        Err(e) => return Outcome::Fail(e.to_string()),
    };

    let mut sources = Vec::with_capacity(case.inputs.len());
    for input in &case.inputs {
        match std::fs::read_to_string(input) {
            Ok(text) => sources.push((input.display().to_string(), text)),
            Err(e) => return Outcome::Fail(format!("failed to read {}: {e}", input.display())),
        }
    }

    let out_path = std::env::temp_dir().join(format!(
        "naturalc-harness-{}-{}-{}",
        case.name,
        provider.as_str(),
        std::process::id()
    ));

    let result = pipeline::compile_modules(frontend.as_ref(), &sources, &out_path, 0);

    if case.expect.compiles {
        if let Err(e) = result {
            return Outcome::Fail(format!("expected to compile: {e}"));
        }
        let run = std::process::Command::new(&out_path).output();
        let _ = std::fs::remove_file(&out_path);
        let run = match run {
            Ok(r) => r,
            Err(e) => return Outcome::Fail(format!("failed to run compiled binary: {e}")),
        };
        let run_stdout = String::from_utf8_lossy(&run.stdout);
        let run_exit_code = run.status.code().unwrap_or(-1);
        match check_success(&case.expect, &run_stdout, run_exit_code) {
            Ok(()) => Outcome::Pass,
            Err(msg) => Outcome::Fail(msg),
        }
    } else {
        let _ = std::fs::remove_file(&out_path);
        match result {
            Ok(_) => Outcome::Fail("expected compilation to fail, it succeeded".to_string()),
            Err(e) => match check_failure(&case.expect, &e.to_string()) {
                Ok(()) => Outcome::Pass,
                Err(msg) => Outcome::Fail(msg),
            },
        }
    }
}

/// Runs every case in `examples_dir` against every provider with an API
/// key currently set, printing one `PASS`/`FAIL` line per case per
/// provider (or one `SKIP` line total if no provider key is set at all).
/// Returns `(passed, failed, skipped)`.
pub fn run(examples_dir: &Path) -> Result<(usize, usize, usize), String> {
    let cases = discover_cases(examples_dir)?;
    let providers = frontend::providers_with_keys_set();

    if providers.is_empty() {
        for case in &cases {
            println!(
                "SKIP {}: no provider API key set (ANTHROPIC_API_KEY / OPENAI_API_KEY / GEMINI_API_KEY)",
                case.name
            );
        }
        return Ok((0, 0, cases.len()));
    }

    let mut passed = 0;
    let mut failed = 0;

    for case in &cases {
        for &provider in &providers {
            match run_one(case, provider) {
                Outcome::Pass => {
                    println!("PASS {} [{}]", case.name, provider.as_str());
                    passed += 1;
                }
                Outcome::Fail(msg) => {
                    println!("FAIL {} [{}]: {msg}", case.name, provider.as_str());
                    failed += 1;
                }
            }
        }
    }

    Ok((passed, failed, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expect(compiles: bool) -> ExpectFile {
        ExpectFile { compiles, exit_code: None, stdout_contains: Vec::new(), expect_error_diagnostic: false }
    }

    #[test]
    fn check_success_passes_when_exit_code_and_substrings_match() {
        let e = ExpectFile {
            compiles: true,
            exit_code: Some(0),
            stdout_contains: vec!["hi".to_string()],
            expect_error_diagnostic: false,
        };
        assert!(check_success(&e, "hi there", 0).is_ok());
    }

    #[test]
    fn check_success_fails_on_exit_code_mismatch() {
        let e = ExpectFile { exit_code: Some(0), ..expect(true) };
        let err = check_success(&e, "", 1).expect_err("should fail");
        assert!(err.contains("expected exit code 0, got 1"));
    }

    #[test]
    fn check_success_fails_on_missing_substring() {
        let e = ExpectFile { stdout_contains: vec!["missing".to_string()], ..expect(true) };
        let err = check_success(&e, "present", -1).expect_err("should fail");
        assert!(err.contains("missing expected substring: missing"));
    }

    #[test]
    fn check_success_ignores_exit_code_when_not_specified() {
        let e = expect(true);
        assert!(check_success(&e, "anything", 42).is_ok());
    }

    #[test]
    fn check_failure_passes_when_no_error_diagnostic_is_required() {
        let e = expect(false);
        assert!(check_failure(&e, "some non-diagnostic failure").is_ok());
    }

    #[test]
    fn check_failure_passes_when_an_error_diagnostic_is_present() {
        let e = ExpectFile { expect_error_diagnostic: true, ..expect(false) };
        assert!(check_failure(&e, "input.md: error: incomprehensible input").is_ok());
    }

    #[test]
    fn check_failure_fails_when_an_error_diagnostic_is_required_but_absent() {
        let e = ExpectFile { expect_error_diagnostic: true, ..expect(false) };
        let err = check_failure(&e, "some other kind of failure").expect_err("should fail");
        assert!(err.contains("expected an error diagnostic"));
    }

    #[test]
    fn expect_file_parses_a_minimal_success_case() {
        let json = r#"{ "compiles": true, "exit_code": 0 }"#;
        let e: ExpectFile = serde_json::from_str(json).expect("should parse");
        assert!(e.compiles);
        assert_eq!(e.exit_code, Some(0));
        assert!(e.stdout_contains.is_empty());
    }

    #[test]
    fn expect_file_parses_a_failure_case() {
        let json = r#"{ "compiles": false, "expect_error_diagnostic": true }"#;
        let e: ExpectFile = serde_json::from_str(json).expect("should parse");
        assert!(!e.compiles);
        assert!(e.expect_error_diagnostic);
    }

    #[test]
    fn expect_file_rejects_unknown_fields() {
        let json = r#"{ "compiles": true, "typo_field": 1 }"#;
        assert!(serde_json::from_str::<ExpectFile>(json).is_err());
    }

    #[test]
    fn discover_cases_finds_single_and_multi_module_cases_in_the_real_examples_dir() {
        let cases = discover_cases(Path::new("examples")).expect("examples/ should discover cleanly");
        assert!(cases.iter().any(|c| c.name == "main"));
        assert!(cases.iter().any(|c| c.name == "gibberish"));
        assert!(!cases.is_empty());
    }

    #[test]
    fn discover_cases_reports_a_clear_error_for_a_missing_input_file() {
        let dir = std::env::temp_dir().join(format!("naturalc-harness-discover-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("should create temp dir");
        std::fs::write(dir.join("orphan.expect.json"), r#"{"compiles": true, "exit_code": 0}"#)
            .expect("should write expect file");

        let err = discover_cases(&dir).expect_err("should fail: no orphan.md/.txt");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(err.contains("orphan"));
        assert!(err.contains("no matching input file"));
    }
}
