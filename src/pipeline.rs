//! Orchestrates a single input file through the full compilation pipeline:
//! frontend (with bounded retry) -> diagnostic gating -> lowering -> linking.
//!
//! This is the one piece of the compiler that's identical whether the
//! frontend is a [`crate::frontend::MockFrontend`] (tests) or a live LLM
//! (Task 8's `ClaudeFrontend`) -- everything here is generic over
//! [`Frontend`].

use std::path::Path;

use thiserror::Error;

use crate::diag::Diagnostic;
use crate::frontend::{Frontend, FrontendError};
use crate::{link, lower};

/// How many times to retry the frontend after it fails to produce any HIR
/// before giving up with a compile error. `2` means up to 3 total attempts.
pub const MAX_FRONTEND_RETRIES: usize = 2;

/// Errors that stop the pipeline before a binary is produced.
#[derive(Debug, Error)]
pub enum PipelineError {
    /// The frontend never produced HIR at all, even after retrying.
    #[error("{0}")]
    Frontend(String),
    /// The frontend produced HIR, but at least one diagnostic was an
    /// error (e.g. incomprehensible input, or a missing `main`).
    #[error("{0}")]
    Diagnostics(String),
    #[error(transparent)]
    Lower(#[from] lower::LowerError),
    #[error(transparent)]
    Link(#[from] link::LinkError),
}

/// Compile `source` (attributed to `file` in diagnostics) through
/// `frontend` -- retrying up to [`MAX_FRONTEND_RETRIES`] times if it fails
/// to produce HIR -- then lower and link the result to a native executable
/// at `output_path`. Returns every diagnostic produced, including warnings
/// on an otherwise-successful compile, so the caller can render them.
pub fn compile<F: Frontend>(
    frontend: &F,
    source: &str,
    file: &str,
    output_path: &Path,
) -> Result<Vec<Diagnostic>, PipelineError> {
    let mut last_failure = String::new();
    let mut frontend_output = None;

    for _ in 0..=MAX_FRONTEND_RETRIES {
        match frontend.compile_to_hir(source, file) {
            Ok(out) => {
                frontend_output = Some(out);
                break;
            }
            Err(FrontendError::Failed(message)) => last_failure = message,
        }
    }

    let mut output = frontend_output.ok_or_else(|| {
        PipelineError::Frontend(format!(
            "{file}: error: frontend failed after {} attempt(s): {last_failure}",
            MAX_FRONTEND_RETRIES + 1
        ))
    })?;

    // An executable needs an entry point. This is folded into the normal
    // diagnostic-gating flow below rather than checked separately, so it
    // gets the same clear-error, no-binary treatment as any other error
    // diagnostic. (Revisit for Task 10: library-style modules meant only
    // to be imported by others won't need `main`.)
    if !output.hir.functions.iter().any(|f| f.name == "main") {
        output.diagnostics.push(Diagnostic::error(
            file,
            "no `main` function found; an executable needs a `main` entry point",
        ));
    }

    if output.diagnostics.iter().any(Diagnostic::is_error) {
        let messages = output
            .diagnostics
            .iter()
            .filter(|d| d.is_error())
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        return Err(PipelineError::Diagnostics(messages));
    }

    let ir = lower::lower_module(&output.hir)?;
    link::link_ir(&ir, output_path)?;
    Ok(output.diagnostics)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::MockFrontend;
    use crate::hir;

    fn hello_world_module() -> crate::hir::Module {
        let json = std::fs::read_to_string("tests/fixtures/hello_world.json")
            .expect("fixture should exist");
        hir::parse_module(&json).expect("fixture should validate")
    }

    fn temp_output(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("naturalc-pipeline-test-{name}-{}", std::process::id()))
    }

    /// Tests asserting a *successful* compile go all the way through
    /// `link::link_ir`, which shells out to clang. Skip gracefully if it
    /// isn't on PATH, matching `tests/e2e_backend.rs`'s convention; tests
    /// that only exercise error paths never reach clang and don't need
    /// this gate.
    fn clang_available() -> bool {
        std::process::Command::new("clang")
            .arg("--version")
            .output()
            .is_ok()
    }

    #[test]
    fn pipeline_runs_end_to_end_with_a_mock_frontend() {
        if !clang_available() {
            eprintln!("skipping: clang not found on PATH");
            return;
        }
        let frontend = MockFrontend::succeeding(hello_world_module());
        let output = temp_output("end-to-end");

        let result = compile(&frontend, "irrelevant source", "main.txt", &output);

        let cleanup = std::fs::remove_file(&output);
        match &result {
            Ok(_) => {}
            Err(e) => panic!("expected the pipeline to succeed, got: {e}"),
        }
        assert!(cleanup.is_ok(), "pipeline should have produced a binary at {output:?}");
    }

    #[test]
    fn frontend_failing_twice_then_succeeding_still_compiles() {
        if !clang_available() {
            eprintln!("skipping: clang not found on PATH");
            return;
        }
        let frontend = MockFrontend::failing_then_succeeding(2, hello_world_module());
        let output = temp_output("retry-then-succeed");

        let result = compile(&frontend, "irrelevant source", "main.txt", &output);
        let _ = std::fs::remove_file(&output);

        assert!(result.is_ok(), "two failures then a success should still compile: {result:?}");
    }

    #[test]
    fn frontend_failing_three_times_is_a_compile_error() {
        let frontend = MockFrontend::always_failing();
        let output = temp_output("always-failing");

        let result = compile(&frontend, "irrelevant source", "main.txt", &output);
        let _ = std::fs::remove_file(&output);

        match result {
            Err(PipelineError::Frontend(message)) => {
                assert!(message.contains("3 attempt"), "message: {message}");
            }
            other => panic!("expected a Frontend error after exhausting retries, got: {other:?}"),
        }
    }

    #[test]
    fn error_diagnostic_produces_no_binary_and_a_compile_error() {
        let frontend = MockFrontend::succeeding_with_diagnostics(
            hello_world_module(),
            vec![Diagnostic::error("main.txt", "incomprehensible input")],
        );
        let output = temp_output("error-diagnostic");

        let result = compile(&frontend, "irrelevant source", "main.txt", &output);

        assert!(matches!(result, Err(PipelineError::Diagnostics(_))));
        assert!(!output.exists(), "no binary should be produced when there's an error diagnostic");
    }

    #[test]
    fn warning_diagnostic_still_produces_a_binary() {
        if !clang_available() {
            eprintln!("skipping: clang not found on PATH");
            return;
        }
        let frontend = MockFrontend::succeeding_with_diagnostics(
            hello_world_module(),
            vec![Diagnostic::warning("main.txt", "slightly ambiguous phrasing")],
        );
        let output = temp_output("warning-diagnostic");

        let result = compile(&frontend, "irrelevant source", "main.txt", &output);
        let cleanup = std::fs::remove_file(&output);

        let diagnostics = result.expect("a warning should not block compilation");
        assert_eq!(diagnostics.len(), 1);
        assert!(!diagnostics[0].is_error());
        assert!(cleanup.is_ok(), "binary should have been produced despite the warning");
    }

    #[test]
    fn missing_main_is_an_error_diagnostic_not_a_frontend_failure() {
        let module_without_main = {
            let json = std::fs::read_to_string("tests/fixtures/malformed_missing_main.json")
                .expect("fixture should exist");
            hir::parse_module(&json).expect("fixture should validate")
        };
        let frontend = MockFrontend::succeeding(module_without_main);
        let output = temp_output("missing-main");

        let result = compile(&frontend, "irrelevant source", "helper_only.txt", &output);

        match result {
            Err(PipelineError::Diagnostics(message)) => {
                assert!(message.contains("main"), "message: {message}");
            }
            other => panic!("expected a Diagnostics error for missing main, got: {other:?}"),
        }
        assert!(!output.exists());
    }
}
