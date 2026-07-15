use std::process::Command;

use naturalc::{hir, link, lower};

fn clang_available() -> bool {
    Command::new("clang").arg("--version").output().is_ok()
}

#[test]
fn hello_world_fixture_compiles_and_runs() {
    if !clang_available() {
        eprintln!("skipping: clang not found on PATH");
        return;
    }

    let json =
        std::fs::read_to_string("tests/fixtures/hello_world.json").expect("fixture should exist");
    let module = hir::parse_module(&json).expect("fixture should validate");
    let ir = lower::lower_module(&module).expect("fixture should lower");

    let output_path =
        std::env::temp_dir().join(format!("naturalc-e2e-hello-{}", std::process::id()));
    link::link_ir(&ir, &output_path).expect("fixture should link");

    let run = Command::new(&output_path)
        .output()
        .expect("compiled binary should run");

    let _ = std::fs::remove_file(&output_path);

    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), "Hello, world!\n");
}
