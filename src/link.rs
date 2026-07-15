//! Object emission and linking via clang. Writes generated LLVM IR text to
//! one temporary `.ll` file per module and shells out to `clang` to
//! assemble and link them all -- against libc, and against each other for
//! any cross-module symbol references -- into a single native executable.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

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
/// `output` by invoking clang.
pub fn link_ir(ir: &str, output: &Path) -> Result<(), LinkError> {
    link_modules(&[ir], output)
}

/// Compile and link several modules' LLVM IR text into one native
/// executable at `output`, resolving cross-module symbol references
/// (declared via `declare`/exported via non-`internal` `define`) in the
/// same clang invocation.
pub fn link_modules(irs: &[&str], output: &Path) -> Result<(), LinkError> {
    link_with(irs, output, "clang")
}

fn link_with(irs: &[&str], output: &Path, clang_bin: &str) -> Result<(), LinkError> {
    let mut ir_paths = Vec::with_capacity(irs.len());
    for ir in irs {
        let path = unique_temp_path(".ll");
        if let Err(e) = std::fs::write(&path, ir) {
            cleanup(&ir_paths);
            return Err(LinkError::Io(e));
        }
        ir_paths.push(path);
    }

    let mut cmd = Command::new(clang_bin);
    for path in &ir_paths {
        cmd.arg(path);
    }
    cmd.arg("-o").arg(output);
    let run = cmd.output();

    cleanup(&ir_paths);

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

fn cleanup(paths: &[PathBuf]) {
    for path in paths {
        let _ = std::fs::remove_file(path);
    }
}

fn unique_temp_path(suffix: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("naturalc-{}-{id}{suffix}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_clang_binary_is_a_clear_error_not_a_panic() {
        let output = unique_temp_path(".out");
        let result = link_with(
            &["; empty module\n"],
            &output,
            "naturalc-definitely-not-a-real-binary-xyz",
        );
        assert!(matches!(result, Err(LinkError::ClangNotFound)));
    }
}
