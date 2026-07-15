use std::path::Path;

use clap::Parser;
use naturalc::cli::Args;
use naturalc::{hir, link, lower};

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

/// Dev path: compile a HIR JSON file directly, bypassing the LLM front end.
/// Lets the deterministic back end be exercised end-to-end before the front
/// end exists (Tasks 7-9).
fn run_hir_backend(input: &Path, output: &Path) {
    let json = match std::fs::read_to_string(input) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("naturalc: failed to read `{}`: {e}", input.display());
            std::process::exit(1);
        }
    };

    let module = match hir::parse_module(&json) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("naturalc: {e}");
            std::process::exit(1);
        }
    };

    if !module.functions.iter().any(|f| f.name == "main") {
        eprintln!(
            "naturalc: no `main` function found in `{}`; an executable needs a `main` entry point",
            input.display()
        );
        std::process::exit(1);
    }

    let ir = match lower::lower_module(&module) {
        Ok(ir) => ir,
        Err(e) => {
            eprintln!("naturalc: {e}");
            std::process::exit(1);
        }
    };

    if let Err(e) = link::link_ir(&ir, output) {
        eprintln!("naturalc: {e}");
        std::process::exit(1);
    }
}
