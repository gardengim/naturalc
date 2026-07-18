//! Orchestrates one or more input files through the full compilation
//! pipeline: frontend (with bounded retry, per file) -> diagnostic gating
//! -> cross-module linkage checks -> lowering -> linking.
//!
//! This is the one piece of the compiler that's identical whether the
//! frontend is a [`crate::frontend::MockFrontend`] (tests) or a live LLM --
//! everything here is generic over [`Frontend`].

use std::path::Path;

use thiserror::Error;

use crate::diag::Diagnostic;
use crate::frontend::{Frontend, FrontendError, TokenUsage};
use crate::hir::{Module, ModuleSkeleton};
use crate::{hir, link, lower};

/// How many times to retry the frontend after it fails to produce any HIR
/// before giving up with a compile error. `2` means up to 3 total attempts.
pub const MAX_FRONTEND_RETRIES: usize = 2;

/// Backoff before the first retry (doubles, capped at 16s, on each
/// subsequent attempt). Near-zero under `cargo test` so retry tests don't
/// spend real wall-clock time sleeping.
#[cfg(not(test))]
const INITIAL_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(1);
#[cfg(test)]
const INITIAL_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(1);

/// Errors that stop the pipeline before a binary is produced.
#[derive(Debug, Error)]
pub enum PipelineError {
    /// The frontend never produced HIR at all, even after retrying.
    #[error("{0}")]
    Frontend(String),
    /// At least one diagnostic (from a frontend, or from cross-module
    /// linkage checks) was an error -- e.g. incomprehensible input, a
    /// missing/duplicated `main`, or an unresolved/mismatched import.
    #[error("{0}")]
    Diagnostics(String),
    #[error(transparent)]
    Lower(#[from] lower::LowerError),
    #[error(transparent)]
    Link(#[from] link::LinkError),
}

/// Compile `source` (attributed to `file` in diagnostics) through
/// `frontend` and link the result to a native executable at `output_path`,
/// at optimization level 0. A thin single-file wrapper over
/// [`compile_modules`].
pub fn compile<F: Frontend + ?Sized>(
    frontend: &F,
    source: &str,
    file: &str,
    output_path: &Path,
) -> Result<Vec<Diagnostic>, PipelineError> {
    compile_modules(frontend, &[(file.to_string(), source.to_string())], output_path, 0)
}

/// Compile every `(file, source)` pair through `frontend`, then lower and
/// link every module together into a native executable at `output_path`
/// with `-O<opt_level>`. See [`compile_modules_to_ir`] for the
/// frontend/diagnostic/linkage-checking phase this builds on.
pub fn compile_modules<F: Frontend + ?Sized>(
    frontend: &F,
    sources: &[(String, String)],
    output_path: &Path,
    opt_level: u8,
) -> Result<Vec<Diagnostic>, PipelineError> {
    let (irs, diagnostics, _usage) = compile_modules_to_ir(frontend, sources)?;
    let ir_refs: Vec<&str> = irs.iter().map(|(_file, ir)| ir.as_str()).collect();
    link::link_modules_with_opt(&ir_refs, output_path, opt_level)?;
    // Only now -- lowered *and* successfully linked by clang -- is each
    // file's frontend response worth persisting to a cache; see
    // `Frontend::commit`'s doc comment.
    for (file, _source) in sources {
        frontend.commit(file);
    }
    Ok(diagnostics)
}

/// `(file, module)` pairs in input order, every diagnostic produced, and
/// the total token usage across all modules that reported any -- see
/// [`compile_modules_to_hir`].
type ModulesToHirResult = (Vec<(String, Module)>, Vec<Diagnostic>, Option<TokenUsage>);

/// `(file, ir)` pairs in input order, every diagnostic produced, and the
/// total token usage across all modules that reported any -- see
/// [`compile_modules_to_ir`].
type ModulesToIrResult = (Vec<(String, String)>, Vec<Diagnostic>, Option<TokenUsage>);

/// Retries `call` up to [`MAX_FRONTEND_RETRIES`] times with exponential
/// backoff, the same policy [`compile_modules_to_hir`]'s two passes both
/// need -- shared here so the retry/backoff logic exists in exactly one
/// place instead of being duplicated per pass.
fn retry_frontend_call<T>(
    file: &str,
    mut call: impl FnMut() -> Result<T, FrontendError>,
) -> Result<T, PipelineError> {
    let mut last_failure = String::new();
    let mut retry_delay = INITIAL_RETRY_DELAY;
    for attempt in 0..=MAX_FRONTEND_RETRIES {
        match call() {
            Ok(out) => return Ok(out),
            Err(FrontendError::Retryable(message)) => {
                last_failure = message;
                if attempt < MAX_FRONTEND_RETRIES {
                    std::thread::sleep(retry_delay);
                    retry_delay = std::cmp::min(retry_delay * 2, std::time::Duration::from_secs(16));
                }
            }
            Err(FrontendError::Failed(message)) => {
                last_failure = message;
                break;
            }
        }
    }
    Err(PipelineError::Frontend(format!(
        "{file}: error: frontend failed after {} attempt(s): {last_failure}",
        MAX_FRONTEND_RETRIES + 1
    )))
}

/// Adds `usage` (if any) into the running `total`, initializing it on the
/// first report -- shared between both of [`compile_modules_to_hir`]'s
/// passes.
fn accumulate_usage(total: &mut Option<TokenUsage>, usage: Option<TokenUsage>) {
    if let Some(usage) = usage {
        let running = total.unwrap_or(TokenUsage { input_tokens: 0, output_tokens: 0 });
        *total = Some(TokenUsage {
            input_tokens: running.input_tokens + usage.input_tokens,
            output_tokens: running.output_tokens + usage.output_tokens,
        });
    }
}

/// Compile every `(file, source)` pair through `frontend` -- each retried
/// independently up to [`MAX_FRONTEND_RETRIES`] times if it fails to
/// produce HIR -- then check cross-module linkage (exactly one `main`
/// across all modules; every import resolves to exactly one matching
/// export; see [`hir::validate_linkage`]). Does *not* lower or link --
/// backs both [`compile_modules_to_ir`] (which lowers) and the CLI's
/// `--emit=hir` path (which just wants validated HIR). Returns `(file,
/// module)` pairs in input order, every diagnostic produced (including
/// warnings on an otherwise-successful compile), and the total token usage
/// across all modules that reported any (for `-v`; `None` if none did,
/// e.g. the CLI's JSON dev-path frontend, which never calls an LLM).
pub fn compile_modules_to_hir<F: Frontend + ?Sized>(
    frontend: &F,
    sources: &[(String, String)],
) -> Result<ModulesToHirResult, PipelineError> {
    let mut diagnostics = Vec::new();
    let mut total_usage: Option<TokenUsage> = None;

    // Pass 1: every file's skeleton (signatures only, no bodies), each
    // independently retried. See SPEC.md's "Agentic Frontend" section --
    // this lets cross-module import/export mismatches be caught (below)
    // before any body-generation call is ever made.
    let mut skeletons: Vec<ModuleSkeleton> = Vec::with_capacity(sources.len());
    for (file, source) in sources {
        let output = retry_frontend_call(file, || frontend.compile_to_skeleton(source, file))?;
        diagnostics.extend(output.diagnostics);
        accumulate_usage(&mut total_usage, output.usage);
        skeletons.push(output.skeleton);
    }

    if let Err(e) = hir::validate_skeleton_linkage(&skeletons) {
        let messages = Diagnostic::error("link", e.to_string()).to_string();
        return Err(PipelineError::Diagnostics(messages));
    }

    // Pass 2: every file's full body, each independently retried, given
    // every *other* file's now-confirmed skeleton as context.
    let mut modules: Vec<Module> = Vec::with_capacity(sources.len());
    for (i, (file, source)) in sources.iter().enumerate() {
        let other_skeletons: Vec<ModuleSkeleton> = skeletons
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(_, s)| s.clone())
            .collect();
        let output =
            retry_frontend_call(file, || frontend.compile_to_hir(source, file, &other_skeletons))?;
        diagnostics.extend(output.diagnostics);
        accumulate_usage(&mut total_usage, output.usage);
        modules.push(output.hir);
    }

    // An executable needs exactly one entry point, wherever it lives among
    // the modules being linked together.
    let main_modules: Vec<&str> = modules
        .iter()
        .filter(|m| m.functions.iter().any(|f| f.name == "main"))
        .map(|m| m.name.as_str())
        .collect();
    match main_modules.len() {
        1 => {}
        0 => diagnostics.push(Diagnostic::error(
            "link",
            "no `main` function found in any module; an executable needs a `main` entry point",
        )),
        _ => diagnostics.push(Diagnostic::error(
            "link",
            format!(
                "`main` is defined in more than one module ({}); an executable needs exactly one",
                main_modules.join(", ")
            ),
        )),
    }

    if let Err(e) = hir::validate_linkage(&modules) {
        diagnostics.push(Diagnostic::error("link", e.to_string()));
    }

    if diagnostics.iter().any(Diagnostic::is_error) {
        let messages = diagnostics
            .iter()
            .filter(|d| d.is_error())
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        return Err(PipelineError::Diagnostics(messages));
    }

    let modules: Vec<(String, Module)> = sources
        .iter()
        .zip(modules)
        .map(|((file, _), module)| (file.clone(), module))
        .collect();

    Ok((modules, diagnostics, total_usage))
}

/// [`compile_modules_to_hir`] plus lowering every module to LLVM IR text.
/// Used both by [`compile_modules`] (which links, too) and by the CLI's
/// `-c`/`--emit=llvm` paths (which don't link).
pub fn compile_modules_to_ir<F: Frontend + ?Sized>(
    frontend: &F,
    sources: &[(String, String)],
) -> Result<ModulesToIrResult, PipelineError> {
    let (modules, diagnostics, total_usage) = compile_modules_to_hir(frontend, sources)?;

    let irs: Vec<(String, String)> = modules
        .iter()
        .map(|(file, module)| lower::lower_module(module).map(|ir| (file.clone(), ir)))
        .collect::<Result<_, lower::LowerError>>()?;

    Ok((irs, diagnostics, total_usage))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::MockFrontend;
    use crate::hir;

    fn hello_world_module() -> crate::hir::Module {
        fixture_module("hello_world.json")
    }

    fn fixture_module(name: &str) -> crate::hir::Module {
        let json =
            std::fs::read_to_string(format!("tests/fixtures/{name}")).expect("fixture should exist");
        hir::parse_module(&json).expect("fixture should validate")
    }

    /// A frontend that returns one of two canned modules depending on which
    /// file it's asked to compile -- lets a MockFrontend-style test drive
    /// `compile_modules` across more than one input.
    struct TwoModuleFrontend {
        app: crate::hir::Module,
        helper: crate::hir::Module,
    }

    impl Frontend for TwoModuleFrontend {
        fn compile_to_skeleton(
            &self,
            _source: &str,
            file: &str,
        ) -> Result<crate::frontend::SkeletonOutput, FrontendError> {
            let hir = if file.contains("helper") { self.helper.clone() } else { self.app.clone() };
            Ok(crate::frontend::SkeletonOutput {
                skeleton: hir.to_skeleton(),
                diagnostics: Vec::new(),
                usage: None,
            })
        }

        fn compile_to_hir(
            &self,
            _source: &str,
            file: &str,
            _other_skeletons: &[crate::hir::ModuleSkeleton],
        ) -> Result<crate::frontend::FrontendOutput, FrontendError> {
            let hir = if file.contains("helper") { self.helper.clone() } else { self.app.clone() };
            Ok(crate::frontend::FrontendOutput { hir, diagnostics: Vec::new(), usage: None })
        }
    }

    /// A frontend that records the order of every `compile_to_skeleton`/
    /// `compile_to_hir` call it receives, and what `other_skeletons` each
    /// `compile_to_hir` call was actually given -- proves Pass 1 completes
    /// before Pass 2 starts, and that cross-module skeleton visibility
    /// actually works, without needing a live LLM.
    struct RecordingFrontend {
        modules: std::collections::HashMap<String, crate::hir::Module>,
        calls: std::cell::RefCell<Vec<String>>,
        other_skeletons_seen: std::cell::RefCell<std::collections::HashMap<String, Vec<crate::hir::ModuleSkeleton>>>,
    }

    impl RecordingFrontend {
        fn new(modules: Vec<(&str, crate::hir::Module)>) -> Self {
            Self {
                modules: modules.into_iter().map(|(f, m)| (f.to_string(), m)).collect(),
                calls: std::cell::RefCell::new(Vec::new()),
                other_skeletons_seen: std::cell::RefCell::new(std::collections::HashMap::new()),
            }
        }
    }

    impl Frontend for RecordingFrontend {
        fn compile_to_skeleton(
            &self,
            _source: &str,
            file: &str,
        ) -> Result<crate::frontend::SkeletonOutput, FrontendError> {
            self.calls.borrow_mut().push(format!("skeleton:{file}"));
            let module = self.modules.get(file).expect("test should only ask for configured files");
            Ok(crate::frontend::SkeletonOutput {
                skeleton: module.to_skeleton(),
                diagnostics: Vec::new(),
                usage: None,
            })
        }

        fn compile_to_hir(
            &self,
            _source: &str,
            file: &str,
            other_skeletons: &[crate::hir::ModuleSkeleton],
        ) -> Result<crate::frontend::FrontendOutput, FrontendError> {
            self.calls.borrow_mut().push(format!("body:{file}"));
            self.other_skeletons_seen
                .borrow_mut()
                .insert(file.to_string(), other_skeletons.to_vec());
            let module = self.modules.get(file).expect("test should only ask for configured files");
            Ok(crate::frontend::FrontendOutput { hir: module.clone(), diagnostics: Vec::new(), usage: None })
        }
    }

    #[test]
    fn pass_1_completes_for_every_file_before_pass_2_starts_for_any_file() {
        let frontend = RecordingFrontend::new(vec![
            ("app.json", fixture_module("multi_module_app.json")),
            ("helper.json", fixture_module("multi_module_helper.json")),
        ]);
        let sources = [
            ("app.json".to_string(), String::new()),
            ("helper.json".to_string(), String::new()),
        ];

        compile_modules_to_hir(&frontend, &sources).expect("well-formed two-module compile should succeed");

        let calls = frontend.calls.borrow();
        let last_skeleton_call = calls.iter().rposition(|c| c.starts_with("skeleton:")).unwrap();
        let first_body_call = calls.iter().position(|c| c.starts_with("body:")).unwrap();
        assert!(
            last_skeleton_call < first_body_call,
            "expected every skeleton call before any body call, got order: {calls:?}"
        );
    }

    #[test]
    fn pass_2_receives_the_other_files_confirmed_skeleton() {
        let helper_module = fixture_module("multi_module_helper.json");
        let frontend = RecordingFrontend::new(vec![
            ("app.json", fixture_module("multi_module_app.json")),
            ("helper.json", helper_module.clone()),
        ]);
        let sources = [
            ("app.json".to_string(), String::new()),
            ("helper.json".to_string(), String::new()),
        ];

        compile_modules_to_hir(&frontend, &sources).expect("well-formed two-module compile should succeed");

        let seen = frontend.other_skeletons_seen.borrow();
        let app_saw = seen.get("app.json").expect("app.json's body call should have been recorded");
        assert_eq!(
            app_saw,
            &vec![helper_module.to_skeleton()],
            "app.json's body-generation call should have received helper's confirmed skeleton"
        );
    }

    #[test]
    fn skeleton_linkage_failure_stops_before_any_pass_2_call() {
        let frontend = RecordingFrontend::new(vec![
            ("app.json", fixture_module("multi_module_app.json")),
            // Deliberately missing the "helper.json" that exports
            // `add_one` -- app.json's skeleton imports it, so skeleton
            // linkage must fail before any body call is ever made.
        ]);
        let sources = [("app.json".to_string(), String::new())];

        let err = compile_modules_to_hir(&frontend, &sources)
            .expect_err("an unresolved import at the skeleton stage should fail the compile");

        assert!(matches!(err, PipelineError::Diagnostics(_)));
        let body_calls = frontend.calls.borrow().iter().filter(|c| c.starts_with("body:")).count();
        assert_eq!(body_calls, 0, "no body-generation call should ever be made after a skeleton-linkage failure");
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

    #[test]
    fn compile_modules_to_hir_returns_validated_modules_without_lowering() {
        let frontend = MockFrontend::succeeding(hello_world_module());

        let (modules, diagnostics, usage) =
            compile_modules_to_hir(&frontend, &[("main.txt".to_string(), "irrelevant".to_string())])
                .expect("a single well-formed module should validate");

        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].0, "main.txt");
        assert_eq!(modules[0].1.name, "main");
        assert!(diagnostics.is_empty());
        assert_eq!(usage, None);
    }

    #[test]
    fn compile_modules_links_two_files_via_import_export() {
        if !clang_available() {
            eprintln!("skipping: clang not found on PATH");
            return;
        }
        let frontend = TwoModuleFrontend {
            app: fixture_module("multi_module_app.json"),
            helper: fixture_module("multi_module_helper.json"),
        };
        let output = temp_output("two-module-link");

        let result = compile_modules(
            &frontend,
            &[
                ("app.txt".to_string(), "irrelevant".to_string()),
                ("helper.txt".to_string(), "irrelevant".to_string()),
            ],
            &output,
            0,
        );
        let cleanup = std::fs::remove_file(&output);

        assert!(result.is_ok(), "two matching modules should link: {result:?}");
        assert!(cleanup.is_ok(), "a binary should have been produced at {output:?}");
    }

    #[test]
    fn compile_modules_reports_unresolved_cross_module_import() {
        // Only app.txt this time -- nothing exports `add_one`.
        let frontend = TwoModuleFrontend {
            app: fixture_module("multi_module_app.json"),
            helper: fixture_module("multi_module_app.json"), // unused; file won't match "helper"
        };
        let output = temp_output("unresolved-import");

        let result = compile_modules(
            &frontend,
            &[("app.txt".to_string(), "irrelevant".to_string())],
            &output,
            0,
        );

        match result {
            Err(PipelineError::Diagnostics(message)) => {
                assert!(message.contains("add_one"), "message: {message}");
            }
            other => panic!("expected a Diagnostics error for the unresolved import, got: {other:?}"),
        }
        assert!(!output.exists());
    }
}
