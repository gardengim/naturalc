use std::process::Command;

use naturalc::{hir, link, lower};

fn clang_available() -> bool {
    Command::new("clang").arg("--version").output().is_ok()
}

/// Compile a fixture through the full HIR -> LLVM IR -> native binary
/// pipeline and return its captured stdout. Returns `None` if clang isn't
/// available on this machine, so callers can skip gracefully.
fn compile_and_run(fixture_name: &str) -> Option<String> {
    if !clang_available() {
        eprintln!("skipping: clang not found on PATH");
        return None;
    }

    let json = std::fs::read_to_string(format!("tests/fixtures/{fixture_name}"))
        .expect("fixture should exist");
    let module = hir::parse_module(&json).expect("fixture should validate");
    let ir = lower::lower_module(&module).expect("fixture should lower");

    let output_path = std::env::temp_dir().join(format!(
        "naturalc-e2e-{}-{}",
        fixture_name.replace('.', "_"),
        std::process::id()
    ));
    link::link_ir(&ir, &output_path).expect("fixture should link");

    let run = Command::new(&output_path)
        .output()
        .expect("compiled binary should run");

    let _ = std::fs::remove_file(&output_path);

    assert!(run.status.success(), "binary for {fixture_name} exited non-zero");
    Some(String::from_utf8_lossy(&run.stdout).into_owned())
}

#[test]
fn hello_world_fixture_compiles_and_runs() {
    let Some(stdout) = compile_and_run("hello_world.json") else {
        return;
    };
    assert_eq!(stdout, "Hello, world!\n");
}

#[test]
fn arithmetic_fixture_computes_and_prints_correctly() {
    // (2 + 3) * 4 = 20
    let Some(stdout) = compile_and_run("arithmetic.json") else {
        return;
    };
    assert_eq!(stdout, "20");
}

#[test]
fn div_mod_fixture_truncates_toward_zero_like_c() {
    // -7 / 2 = -3, -7 % 2 = -1 (signed truncating division, C/LLVM semantics)
    let Some(stdout) = compile_and_run("div_mod.json") else {
        return;
    };
    assert_eq!(stdout, "-3-1");
}

#[test]
fn float_arithmetic_fixture_prints_with_printf_f_formatting() {
    // 1.5 + 2.5 = 4.0, printed via "%f" (six fractional digits, C default)
    let Some(stdout) = compile_and_run("float_arithmetic.json") else {
        return;
    };
    assert_eq!(stdout, "4.000000");
}
