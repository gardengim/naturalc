use std::path::{Path, PathBuf};

use clap::Parser;
use naturalc::cli::Args;
use naturalc::frontend::{Frontend, FrontendError, FrontendOutput};
use naturalc::{hir, pipeline};

fn main() {
    let args = Args::parse();

    if args.verbose {
        eprintln!("naturalc: {args:?}");
    }

    if args.inputs.iter().all(|p| is_hir_json(p)) {
        run_hir_backend(&args.inputs, &args.output);
        return;
    }

    eprintln!(
        "naturalc: compilation pipeline not yet implemented for source input (see tasks/plan.md)"
    );
    std::process::exit(1);
}

fn is_hir_json(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some("json")
}

/// Dev-only frontend that treats the input file as literal HIR JSON,
/// bypassing the LLM entirely. Lets the deterministic pipeline (retry
/// policy, diagnostics, cross-module linkage, lowering, linking) be
/// exercised end to end before the real front end exists (Task 9).
struct HirJsonFrontend;

impl Frontend for HirJsonFrontend {
    fn compile_to_hir(&self, source: &str, file: &str) -> Result<FrontendOutput, FrontendError> {
        hir::parse_module(source)
            .map(|hir| FrontendOutput { hir, diagnostics: Vec::new() })
            .map_err(|e| FrontendError::Failed(format!("{file}: error: {e}")))
    }
}

/// Compile one module per input file (each file is its own module, per
/// SPEC), resolving cross-module imports/exports, then link them all into
/// one executable at `output`.
fn run_hir_backend(inputs: &[PathBuf], output: &Path) {
    let mut sources = Vec::with_capacity(inputs.len());
    for input in inputs {
        match std::fs::read_to_string(input) {
            Ok(text) => sources.push((input.display().to_string(), text)),
            Err(e) => {
                eprintln!("naturalc: failed to read `{}`: {e}", input.display());
                std::process::exit(1);
            }
        }
    }

    match pipeline::compile_modules(&HirJsonFrontend, &sources, output) {
        Ok(diagnostics) => {
            for diagnostic in &diagnostics {
                eprintln!("{diagnostic}");
            }
        }
        Err(e) => {
            eprintln!("naturalc: {e}");
            std::process::exit(1);
        }
    }
}
