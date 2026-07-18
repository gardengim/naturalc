//! Object emission and linking via clang. Writes generated LLVM IR text to
//! one temporary `.ll` file per module and shells out to `clang` to either
//! assemble each into a standalone object file (`-c`) or assemble and link
//! them all -- against libc, and against each other for any cross-module
//! symbol references -- into a single native executable.

use std::io::Write;
use std::path::Path;
use std::process::Command;

use tempfile::NamedTempFile;
use thiserror::Error;

/// Errors produced while linking LLVM IR into a native executable.
#[derive(Debug, Error)]
pub enum LinkError {
    #[error(
        "clang not found on PATH -- install LLVM/clang (e.g. `xcode-select --install` on \
         macOS, or your package manager) to compile naturalc output"
    )]
    ClangNotFound,
    #[error("I/O error while linking: {0}")]
    Io(#[from] std::io::Error),
    #[error("clang failed:\n{0}")]
    ClangFailed(String),
}

/// Compile a single module's LLVM IR text to a native executable at
/// `output` by invoking clang, at optimization level 0.
pub fn link_ir(ir: &str, output: &Path) -> Result<(), LinkError> {
    link_modules(&[ir], output)
}

/// Compile and link several modules' LLVM IR text into one native
/// executable at `output`, at optimization level 0. Resolves cross-module
/// symbol references (declared via `declare`/exported via non-`internal`
/// `define`) in the same clang invocation.
pub fn link_modules(irs: &[&str], output: &Path) -> Result<(), LinkError> {
    link_modules_with_opt(irs, output, 0)
}

/// Like [`link_modules`], with an explicit `-O<opt_level>` passed through
/// to clang (`0..=3`, matching the CLI's `-O` flag).
pub fn link_modules_with_opt(irs: &[&str], output: &Path, opt_level: u8) -> Result<(), LinkError> {
    run_clang(irs, output, "clang", opt_level, false)
}

/// Compile a single module's LLVM IR text to a standalone object file
/// (`clang -c`, no linking) at `output`, for the CLI's `-c` flag. Each
/// input module gets its own `compile_object` call -- unlike linking,
/// clang rejects `-c` with multiple inputs and one `-o`.
pub fn compile_object(ir: &str, output: &Path, opt_level: u8) -> Result<(), LinkError> {
    run_clang(&[ir], output, "clang", opt_level, true)
}

fn run_clang(
    irs: &[&str],
    output: &Path,
    clang_bin: &str,
    opt_level: u8,
    object_only: bool,
) -> Result<(), LinkError> {
    let mut ir_files = Vec::with_capacity(irs.len());
    for ir in irs {
        ir_files.push(write_temp_ir(ir)?);
    }

    let mut cmd = Command::new(clang_bin);
    cmd.arg(format!("-O{opt_level}"));
    if object_only {
        cmd.arg("-c");
    }
    for file in &ir_files {
        cmd.arg(file.path());
    }
    cmd.arg("-o").arg(output);
    let run = cmd.output();

    drop(ir_files);

    let result = match run {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(LinkError::ClangNotFound),
        Err(e) => return Err(LinkError::Io(e)),
    };

    if !result.status.success() {
        return Err(LinkError::ClangFailed(
            String::from_utf8_lossy(&result.stderr).into_owned(),
        ));
    }
    Ok(())
}

fn write_temp_ir(ir: &str) -> Result<NamedTempFile, LinkError> {
    let mut file = NamedTempFile::with_suffix(".ll")?;
    file.write_all(ir.as_bytes())?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_clang_binary_is_a_clear_error_not_a_panic() {
        let output = tempfile::Builder::new().suffix(".out").tempfile().unwrap();
        let result = run_clang(
            &["; empty module\n"],
            output.path(),
            "naturalc-definitely-not-a-real-binary-xyz",
            0,
            false,
        );
        assert!(matches!(result, Err(LinkError::ClangNotFound)));
    }

    #[test]
    fn llvm_temp_file_is_removed_when_dropped() {
        let path = {
            let file = write_temp_ir("; empty module\n").unwrap();
            assert!(file.path().exists());
            assert_eq!(file.path().extension().and_then(|ext| ext.to_str()), Some("ll"));
            file.path().to_owned()
        };

        assert!(!path.exists());
    }
}
