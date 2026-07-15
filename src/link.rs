//! Object emission and linking via clang. Writes generated LLVM IR text to a
//! temporary `.ll` file and shells out to `clang` to assemble and link it
//! against libc into a native executable.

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

/// Compile LLVM IR text to a native executable at `output` by invoking clang.
pub fn link_ir(ir: &str, output: &Path) -> Result<(), LinkError> {
    link_with(ir, output, "clang")
}

fn link_with(ir: &str, output: &Path, clang_bin: &str) -> Result<(), LinkError> {
    let ir_path = unique_temp_path(".ll");
    std::fs::write(&ir_path, ir)?;

    let run = Command::new(clang_bin)
        .arg(&ir_path)
        .arg("-o")
        .arg(output)
        .output();

    let _ = std::fs::remove_file(&ir_path);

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
            "; empty module\n",
            &output,
            "naturalc-definitely-not-a-real-binary-xyz",
        );
        assert!(matches!(result, Err(LinkError::ClangNotFound)));
    }
}
