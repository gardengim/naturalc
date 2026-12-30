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
    #[error(
        "clang rejected the LLVM IR -- unless it came from your own `.ll` input, this is a \
         naturalc compiler bug, not a problem with your program:\n{0}"
    )]
    InvalidIr(String),
}

/// Compile and link several modules' LLVM IR text into one native
/// executable at `output`, at optimization level 0. Resolves cross-module
/// symbol references (declared via `declare`/exported via non-`internal`
/// `define`) in the same clang invocation.
pub fn link_modules(irs: &[&str], output: &Path) -> Result<(), LinkError> {
    link_modules_with_opt(irs, output, 0, &[], &[])
}

/// Like [`link_modules`], with an explicit `-O<opt_level>` passed through
/// to clang (`0..=3`, matching the CLI's `-O` flag), and `link_libs`/
/// `link_search_dirs` passed through as `-l<name>`/`-L<dir>` (the CLI's
/// `-l`/`-L` flags, SPEC.md "Native Primitives, Part 5") -- pure
/// passthrough, no naturalc-side verification that a named library
/// actually provides whatever `extern` symbols a module declares, same
/// trust boundary `Expr::Extern` itself already documents.
pub fn link_modules_with_opt(
    irs: &[&str],
    output: &Path,
    opt_level: u8,
    link_libs: &[String],
    link_search_dirs: &[std::path::PathBuf],
) -> Result<(), LinkError> {
    run_clang(
        irs,
        output,
        "clang",
        opt_level,
        false,
        link_libs,
        link_search_dirs,
    )
}

/// Compile a single module's LLVM IR text to a standalone object file
/// (`clang -c`, no linking) at `output`, for the CLI's `-c` flag. Each
/// input module gets its own `compile_object` call -- unlike linking,
/// clang rejects `-c` with multiple inputs and one `-o`. No `link_libs`/
/// `link_search_dirs` parameters -- `-c` never links, so `-l`/`-L` would
/// be meaningless here.
pub fn compile_object(ir: &str, output: &Path, opt_level: u8) -> Result<(), LinkError> {
    run_clang(&[ir], output, "clang", opt_level, true, &[], &[])
}

fn run_clang(
    irs: &[&str],
    output: &Path,
    clang_bin: &str,
    opt_level: u8,
    object_only: bool,
    link_libs: &[String],
    link_search_dirs: &[std::path::PathBuf],
) -> Result<(), LinkError> {
    let mut ir_files = Vec::with_capacity(irs.len());
    for ir in irs {
        ir_files.push(write_temp_ir(ir)?);
    }

    // LTO pays off when linking an optimised program. A `-c` object is a
    // single module that the later link step optimises, so it skips LTO.
    let lto = !object_only && opt_level > 0;
    let mut result = invoke_clang(
        clang_bin,
        &ir_files,
        output,
        opt_level,
        object_only,
        lto,
        link_libs,
        link_search_dirs,
    )?;
    // Some hosts (Linux CI, for one) have no LLVM gold plugin for `-flto`.
    // Retry without LTO when that is what failed, so the program still links.
    if !result.status.success() && lto && lto_unavailable(&result.stderr) {
        result = invoke_clang(
            clang_bin,
            &ir_files,
            output,
            opt_level,
            object_only,
            false,
            link_libs,
            link_search_dirs,
        )?;
    }

    if !result.status.success() {
        let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
        // A linker failure (a missing symbol or `-l` library) is the
        // program's; GNU ld can name the `.ll` file too, so rule it out first.
        let rejected_ir = !stderr.contains("linker command failed")
            && (stderr.contains("invalid LLVM IR")
                || stderr.contains("Broken module")
                || ir_files
                    .iter()
                    .any(|f| stderr.contains(&format!("{}:", f.path().display()))));
        return Err(if rejected_ir {
            LinkError::InvalidIr(stderr)
        } else {
            LinkError::ClangFailed(stderr)
        });
    }
    Ok(())
}

/// Runs one clang invocation over `ir_files`, returning its raw output so
/// the caller can decide whether to retry.
#[allow(clippy::too_many_arguments)]
fn invoke_clang(
    clang_bin: &str,
    ir_files: &[NamedTempFile],
    output: &Path,
    opt_level: u8,
    object_only: bool,
    lto: bool,
    link_libs: &[String],
    link_search_dirs: &[std::path::PathBuf],
) -> Result<std::process::Output, LinkError> {
    let mut cmd = Command::new(clang_bin);
    cmd.arg(format!("-O{opt_level}"));
    // Each `.ll` is its own module, so clang's warning about a module
    // overriding the target triple is noise here.
    cmd.arg("-Wno-override-module");
    if lto {
        cmd.arg("-flto");
    }
    if object_only {
        cmd.arg("-c");
    }
    for file in ir_files {
        cmd.arg(file.path());
    }
    for dir in link_search_dirs {
        cmd.arg(format!("-L{}", dir.display()));
    }
    for lib in link_libs {
        cmd.arg(format!("-l{lib}"));
    }
    // Linux keeps libm (`sqrt`, `pow`, ... -- lib/std/math) out of libc and
    // clang doesn't link it for C; on macOS this is a no-op.
    if !object_only {
        cmd.arg("-lm");
    }
    cmd.arg("-o").arg(output);
    match cmd.output() {
        Ok(o) => Ok(o),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(LinkError::ClangNotFound),
        Err(e) => Err(LinkError::Io(e)),
    }
}

/// Whether clang's failure output points at LTO itself or at the linker
/// plugin it needs (`LLVMgold` / "linker plugin"), not at the program.
fn lto_unavailable(stderr: &[u8]) -> bool {
    let lower = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    lower.contains("lto") || lower.contains("linker plugin") || lower.contains("llvmgold")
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
            &[],
            &[],
        );
        assert!(matches!(result, Err(LinkError::ClangNotFound)));
    }

    /// A fake `clang` (a shell script, not a real binary) that just dumps
    /// its own argv to `captured_args_path` and exits 0 -- lets a test
    /// assert on the exact command `run_clang` constructs without needing
    /// a real link to succeed. Only built on Unix (matches this project's
    /// existing `#[cfg(unix)]` precedent for shell-script-based test
    /// doubles, e.g. `cache.rs`'s symlink tests).
    #[cfg(unix)]
    fn fake_clang_capturing_args() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let captured_args_path = dir.path().join("args.txt");
        let script_path = dir.path().join("fake-clang.sh");
        std::fs::write(
            &script_path,
            format!(
                "#!/bin/sh\necho \"$@\" > {}\n",
                captured_args_path.display()
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script_path, perms).unwrap();
        (dir, script_path, captured_args_path)
    }

    #[cfg(unix)]
    #[test]
    fn link_libs_and_search_dirs_are_passed_through_to_clang() {
        let (_dir, clang_path, captured_args_path) = fake_clang_capturing_args();
        let output = tempfile::Builder::new().suffix(".out").tempfile().unwrap();

        run_clang(
            &["; empty module\n"],
            output.path(),
            clang_path.to_str().unwrap(),
            0,
            false,
            &["curl".to_string(), "m".to_string()],
            &[std::path::PathBuf::from("/opt/homebrew/lib")],
        )
        .expect("fake clang should succeed");

        let captured = std::fs::read_to_string(&captured_args_path).unwrap();
        assert!(captured.contains("-lcurl"), "captured args: {captured}");
        assert!(captured.contains("-lm"), "captured args: {captured}");
        assert!(
            captured.contains("-L/opt/homebrew/lib"),
            "captured args: {captured}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn omitting_link_libs_and_search_dirs_produces_no_extra_flags() {
        let (_dir, clang_path, captured_args_path) = fake_clang_capturing_args();
        let output = tempfile::Builder::new().suffix(".out").tempfile().unwrap();

        run_clang(
            &["; empty module\n"],
            output.path(),
            clang_path.to_str().unwrap(),
            0,
            false,
            &[],
            &[],
        )
        .expect("fake clang should succeed");

        let captured = std::fs::read_to_string(&captured_args_path).unwrap();
        // `-lm` is always there, and nothing else is.
        assert!(captured.contains("-lm"), "captured args: {captured}");
        assert_eq!(
            captured.matches("-l").count(),
            1,
            "captured args: {captured}"
        );
        assert!(!captured.contains("-L"), "captured args: {captured}");
    }

    #[test]
    fn llvm_temp_file_is_removed_when_dropped() {
        let path = {
            let file = write_temp_ir("; empty module\n").unwrap();
            assert!(file.path().exists());
            assert_eq!(
                file.path().extension().and_then(|ext| ext.to_str()),
                Some("ll")
            );
            file.path().to_owned()
        };

        assert!(!path.exists());
    }

    #[test]
    fn ir_clang_rejects_is_reported_as_a_compiler_bug() {
        if Command::new("clang").arg("--version").output().is_err() {
            eprintln!("skipping: clang not found on PATH");
            return;
        }
        let output = tempfile::Builder::new().suffix(".out").tempfile().unwrap();
        let undefined_value = "define i32 @main() {\n  ret i32 %x\n}\n";
        let fails_the_verifier = "define i32 @main() {\n  %x = add i32 %y, 1\n  \
                                  %y = add i32 %x, 1\n  ret i32 %x\n}\n";

        for ir in [undefined_value, fails_the_verifier] {
            let error = link_modules(&[ir], output.path()).unwrap_err();
            assert!(matches!(error, LinkError::InvalidIr(_)), "{error}");
            assert!(error.to_string().contains("compiler bug"), "{error}");
        }
    }

    #[test]
    fn a_linker_failure_is_not_blamed_on_the_compiler() {
        if Command::new("clang").arg("--version").output().is_err() {
            eprintln!("skipping: clang not found on PATH");
            return;
        }
        let output = tempfile::Builder::new().suffix(".out").tempfile().unwrap();
        let undefined_symbol = "declare void @naturalc_no_such_symbol()\n\
             define i32 @main() {\n  call void @naturalc_no_such_symbol()\n  ret i32 0\n}\n";
        let fine = "define i32 @main() {\n  ret i32 0\n}\n";
        let missing_lib = ["naturalc_no_such_lib".to_string()];

        for error in [
            link_modules(&[undefined_symbol], output.path()).unwrap_err(),
            link_modules_with_opt(&[fine], output.path(), 0, &missing_lib, &[]).unwrap_err(),
        ] {
            assert!(matches!(error, LinkError::ClangFailed(_)), "{error}");
        }
    }

    /// A fake `clang` that records its argv and fails with an LTO/plugin
    /// message whenever `-flto` is among them, as on a host without the
    /// gold plugin.
    #[cfg(unix)]
    fn fake_clang_failing_on_lto() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let captured_args_path = dir.path().join("args.txt");
        let script_path = dir.path().join("fake-clang.sh");
        std::fs::write(
            &script_path,
            format!(
                "#!/bin/sh\n\
                 echo \"$@\" >> {captured}\n\
                 case \"$*\" in *-flto*)\n\
                   echo \"/usr/bin/ld: cannot load plugin LLVMgold.so: linker plugin error\" >&2\n\
                   exit 1;;\n\
                 esac\n",
                captured = captured_args_path.display()
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script_path, perms).unwrap();
        (dir, script_path, captured_args_path)
    }

    #[cfg(unix)]
    #[test]
    fn lto_is_used_only_when_optimising_a_link() {
        let (_dir, clang_path, captured_args_path) = fake_clang_capturing_args();
        let output = tempfile::Builder::new().suffix(".out").tempfile().unwrap();
        let clang = clang_path.to_str().unwrap();

        run_clang(&["; m\n"], output.path(), clang, 2, false, &[], &[]).unwrap();
        let linked = std::fs::read_to_string(&captured_args_path).unwrap();
        assert!(linked.contains("-flto"), "{linked}");
        assert!(linked.contains("-Wno-override-module"), "{linked}");

        run_clang(&["; m\n"], output.path(), clang, 0, false, &[], &[]).unwrap();
        let unoptimised = std::fs::read_to_string(&captured_args_path).unwrap();
        assert!(!unoptimised.lines().last().unwrap().contains("-flto"));

        run_clang(&["; m\n"], output.path(), clang, 2, true, &[], &[]).unwrap();
        let object = std::fs::read_to_string(&captured_args_path).unwrap();
        let last = object.lines().last().unwrap();
        assert!(!last.contains("-flto"), "{last}");
        assert!(last.contains("-Wno-override-module"), "{last}");
    }

    #[cfg(unix)]
    #[test]
    fn an_lto_linker_failure_is_retried_without_lto() {
        let (_dir, clang_path, captured_args_path) = fake_clang_failing_on_lto();
        let output = tempfile::Builder::new().suffix(".out").tempfile().unwrap();

        run_clang(
            &["; m\n"],
            output.path(),
            clang_path.to_str().unwrap(),
            2,
            false,
            &[],
            &[],
        )
        .expect("the retry without -flto should link");

        let invocations = std::fs::read_to_string(&captured_args_path).unwrap();
        let lines: Vec<&str> = invocations.lines().collect();
        assert_eq!(lines.len(), 2, "{invocations}");
        assert!(lines[0].contains("-flto"));
        assert!(!lines[1].contains("-flto"));
    }
}
