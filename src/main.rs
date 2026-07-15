use std::path::Path;

use clap::Parser;
use naturalc::cli::Args;
use naturalc::frontend::{Frontend, FrontendError, FrontendOutput};
use naturalc::{hir, pipeline};

fn main() {
    let args = Args::parse();

    if args.verbose {
        eprintln!("naturalc: {args:?}");
    }

    if args.inputs.len() == 1 && is_hir_json(&args.inputs[0]) {
        run_hir_backend(&args.inputs[0], &args.output);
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
/// policy, diagnostics, lowering, linking) be exercised end to end before
/// the real front end exists (Tasks 8-9).
struct HirJsonFrontend;

impl Frontend for HirJsonFrontend {
    fn compile_to_hir(&self, source: &str, file: &str) -> Result<FrontendOutput, FrontendError> {
        hir::parse_module(source)
            .map(|hir| FrontendOutput { hir, diagnostics: Vec::new() })
            .map_err(|e| FrontendError::Failed(format!("{file}: error: {e}")))
    }
}

fn run_hir_backend(input: &Path, output: &Path) {
    let source = match std::fs::read_to_string(input) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("naturalc: failed to read `{}`: {e}", input.display());
            std::process::exit(1);
        }
    };

    let file = input.display().to_string();
    match pipeline::compile(&HirJsonFrontend, &source, &file, output) {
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
