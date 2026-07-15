use std::path::{Path, PathBuf};
use std::time::Instant;

use clap::Parser;
use naturalc::cli::{Args, EmitKind};
use naturalc::frontend::{Frontend, FrontendError, FrontendOutput};
use naturalc::{hir, link, pipeline};

fn main() {
    let args = Args::parse();

    if args.verbose {
        eprintln!("naturalc: {args:?}");
    }

    if args.inputs.iter().all(|p| is_hir_json(p)) {
        run_hir_backend(&args);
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
            .map(|hir| FrontendOutput { hir, diagnostics: Vec::new(), usage: None })
            .map_err(|e| FrontendError::Failed(format!("{file}: error: {e}")))
    }
}

/// Per-module dump path for `-c` (`.o`) and `--emit=llvm` (`.ll`): the
/// input file's stem in the current directory, e.g. `app.txt` -> `app.o`.
/// Always derived from the input, never from `-o` -- clang itself rejects
/// `-c`/`-o` together with more than one source, and this keeps `-c` and
/// `--emit=llvm` consistent with each other regardless of input count.
fn stem_output_path(input: &Path, extension: &str) -> PathBuf {
    let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("out");
    PathBuf::from(format!("{stem}.{extension}"))
}

/// Compile one module per input file (each file is its own module, per
/// SPEC), resolving cross-module imports/exports, then either dump
/// intermediates (`--emit=llvm`), emit object files (`-c`), or link them
/// all into one executable at `-o`.
fn run_hir_backend(args: &Args) {
    if args.emit == Some(EmitKind::Hir) {
        eprintln!("naturalc: --emit=hir is not yet implemented (see tasks/plan.md, Task 9)");
        std::process::exit(1);
    }

    let mut sources = Vec::with_capacity(args.inputs.len());
    for input in &args.inputs {
        match std::fs::read_to_string(input) {
            Ok(text) => sources.push((input.display().to_string(), text)),
            Err(e) => {
                eprintln!("naturalc: failed to read `{}`: {e}", input.display());
                std::process::exit(1);
            }
        }
    }

    let frontend_start = Instant::now();
    let (irs, diagnostics, usage) =
        match pipeline::compile_modules_to_ir(&HirJsonFrontend, &sources) {
            Ok(result) => result,
            Err(e) => {
                eprintln!("naturalc: {e}");
                std::process::exit(1);
            }
        };

    for diagnostic in &diagnostics {
        eprintln!("{diagnostic}");
    }

    if args.verbose {
        eprintln!("naturalc: frontend + lowering: {:?}", frontend_start.elapsed());
        match usage {
            Some(u) => eprintln!(
                "naturalc: token usage: {} input, {} output",
                u.input_tokens, u.output_tokens
            ),
            None => eprintln!("naturalc: token usage: n/a (no live LLM call)"),
        }
    }

    if args.emit == Some(EmitKind::Llvm) {
        for (input, (_file, ir)) in args.inputs.iter().zip(&irs) {
            let path = stem_output_path(input, "ll");
            if let Err(e) = std::fs::write(&path, ir) {
                eprintln!("naturalc: failed to write `{}`: {e}", path.display());
                std::process::exit(1);
            }
            if args.verbose {
                eprintln!("naturalc: wrote {}", path.display());
            }
        }
        return;
    }

    if args.compile_only {
        for (input, (_file, ir)) in args.inputs.iter().zip(&irs) {
            let path = stem_output_path(input, "o");
            if let Err(e) = link::compile_object(ir, &path, args.opt_level) {
                eprintln!("naturalc: {e}");
                std::process::exit(1);
            }
            if args.verbose {
                eprintln!("naturalc: wrote {}", path.display());
            }
        }
        return;
    }

    let link_start = Instant::now();
    let ir_refs: Vec<&str> = irs.iter().map(|(_file, ir)| ir.as_str()).collect();
    if let Err(e) = link::link_modules_with_opt(&ir_refs, &args.output, args.opt_level) {
        eprintln!("naturalc: {e}");
        std::process::exit(1);
    }
    if args.verbose {
        eprintln!("naturalc: linking: {:?}", link_start.elapsed());
    }
}
