//! Integration tests for the CLI completeness flags (`-c`, `--emit=llvm`,
//! `-O`) against the compiled `naturalc` binary, driven through the JSON
//! dev-path so no live LLM call is needed. See `tests/e2e_backend.rs` for
//! the broader HIR -> LLVM -> binary pipeline tests.

use std::path::PathBuf;
use std::process::Command;

fn clang_available() -> bool {
    Command::new("clang").arg("--version").output().is_ok()
}

/// A scratch directory (removed on drop) so each test's stem-named output
/// files (`hello_world.o`, `hello_world.ll`, ...) don't collide with each
/// other or with a real `cargo build` running concurrently in the repo root.
struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("naturalc-cli-flags-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir should be creatable");
        Self(dir)
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Provider key variables are removed from the child's environment, so a
/// test never reaches a live model by accident.
const PROVIDER_KEY_VARS: [&str; 5] = [
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "XAI_API_KEY",
    "MISTRAL_API_KEY",
];

fn naturalc(args: &[&str], cwd: &std::path::Path) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_naturalc"));
    for var in PROVIDER_KEY_VARS {
        cmd.env_remove(var);
    }
    cmd.args(args)
        .current_dir(cwd)
        .output()
        .expect("naturalc binary should run")
}

fn fixture_path(name: &str) -> PathBuf {
    std::env::current_dir()
        .unwrap()
        .join("tests/fixtures")
        .join(name)
}

fn lib_std_path(name: &str) -> PathBuf {
    std::env::current_dir().unwrap().join("lib/std").join(name)
}

#[test]
fn compile_only_produces_an_object_file_and_no_executable() {
    if !clang_available() {
        eprintln!("skipping: clang not found on PATH");
        return;
    }
    let scratch = ScratchDir::new("compile-only");
    let input = fixture_path("hello_world.nir");
    // `print` is no longer a compiler intrinsic (SPEC.md "Native
    // Primitives, Part 4a") -- `hello_world.nir` `imports` it now, so
    // `lib/std/io.nir` must be compiled alongside it, same as any other
    // multi-module compile.
    let io_lib = lib_std_path("io.nir");

    let run = naturalc(
        &[input.to_str().unwrap(), io_lib.to_str().unwrap(), "-c"],
        &scratch.0,
    );
    assert!(
        run.status.success(),
        "compile should succeed: {:?}",
        run.stderr
    );

    let object_path = scratch.0.join("hello_world.o");
    let io_object_path = scratch.0.join("io.o");
    assert!(object_path.exists(), "-c should produce hello_world.o");
    assert!(io_object_path.exists(), "-c should produce io.o");
    assert!(
        !scratch.0.join("a.out").exists(),
        "-c should not produce a linked executable"
    );

    // The object files link manually into a correct, runnable executable.
    let exe_path = scratch.0.join("linked");
    let link = Command::new("clang")
        .arg(&object_path)
        .arg(&io_object_path)
        .arg("-o")
        .arg(&exe_path)
        .output()
        .expect("clang should run");
    assert!(
        link.status.success(),
        "manual link should succeed: {:?}",
        link.stderr
    );

    let program = Command::new(&exe_path)
        .output()
        .expect("linked binary should run");
    assert_eq!(String::from_utf8_lossy(&program.stdout), "Hello, world!\n");
    assert_eq!(program.status.code(), Some(0));
}

#[test]
fn emit_llvm_output_is_accepted_by_clang_standalone() {
    if !clang_available() {
        eprintln!("skipping: clang not found on PATH");
        return;
    }
    let scratch = ScratchDir::new("emit-llvm");
    let input = fixture_path("hello_world.nir");
    // `hello_world.nir` `imports` `print` now (SPEC.md "Native Primitives,
    // Part 4a") -- `lib/std/io.nir` must be compiled alongside it.
    let io_lib = lib_std_path("io.nir");

    let run = naturalc(
        &[
            input.to_str().unwrap(),
            io_lib.to_str().unwrap(),
            "--emit=llvm",
        ],
        &scratch.0,
    );
    assert!(
        run.status.success(),
        "compile should succeed: {:?}",
        run.stderr
    );

    let ll_path = scratch.0.join("hello_world.ll");
    let io_ll_path = scratch.0.join("io.ll");
    assert!(
        ll_path.exists(),
        "--emit=llvm should produce hello_world.ll"
    );
    assert!(io_ll_path.exists(), "--emit=llvm should produce io.ll");

    let exe_path = scratch.0.join("from_ll");
    let compile = Command::new("clang")
        .arg(&ll_path)
        .arg(&io_ll_path)
        .arg("-o")
        .arg(&exe_path)
        .output()
        .expect("clang should run");
    assert!(
        compile.status.success(),
        "clang should accept the emitted IR standalone: {:?}",
        compile.stderr
    );

    let program = Command::new(&exe_path)
        .output()
        .expect("compiled binary should run");
    assert_eq!(String::from_utf8_lossy(&program.stdout), "Hello, world!\n");
    assert_eq!(program.status.code(), Some(0));
}

#[test]
fn the_dev_path_never_creates_a_naturalc_cache_directory() {
    if !clang_available() {
        eprintln!("skipping: clang not found on PATH");
        return;
    }
    let scratch = ScratchDir::new("no-cache-dir");
    // Cache-dir/reporting behavior is unrelated to `print` -- a trivial,
    // self-contained fixture avoids needing `lib/std/io.nir` alongside it.
    let input = fixture_path("trivial_return.nir");

    let run = naturalc(&[input.to_str().unwrap(), "-o", "out", "-v"], &scratch.0);
    assert!(
        run.status.success(),
        "compile should succeed: {:?}",
        run.stderr
    );

    assert!(
        !scratch.0.join(".naturalc").exists(),
        "the JSON dev-path never calls an LLM, so it must never create .naturalc/"
    );

    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        !stderr.contains("cache hit") && !stderr.contains("cache miss"),
        "no cache reporting should appear for a frontend with no caching concept: {stderr}"
    );
}

#[test]
fn emit_hir_prints_valid_pretty_printed_hir_json_to_stdout() {
    let scratch = ScratchDir::new("emit-hir");
    // A single input prints one module object -- `trivial_return.nir` is a
    // `print`-free fixture, so no second input is needed to parse it.
    let input = fixture_path("trivial_return.nir");

    let run = naturalc(&[input.to_str().unwrap(), "--emit=hir"], &scratch.0);
    assert!(
        run.status.success(),
        "compile should succeed: {:?}",
        run.stderr
    );

    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        stdout.contains("\n  "),
        "expected pretty-printed (indented) JSON, got: {stdout}"
    );

    let value: serde_json::Value =
        serde_json::from_str(&stdout).expect("stdout should be a single valid JSON document");
    assert_eq!(value["name"], "main");
    assert_eq!(value["functions"][0]["name"], "main");
}

#[test]
fn missing_dotenv_file_is_a_true_no_op() {
    // No `.env` in the scratch dir -- `--list-models` needs no key, no
    // network, no `<INPUT>`, so this proves the missing-file path doesn't
    // change behavior at all, not just "doesn't crash".
    let scratch = ScratchDir::new("dotenv-missing");

    let run = naturalc(&["--list-models"], &scratch.0);
    assert!(
        run.status.success(),
        "should succeed with no .env present: {:?}",
        run.stderr
    );
    assert!(
        run.stderr.is_empty(),
        "no .env-related message should print when there is no .env: {:?}",
        run.stderr
    );

    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(stdout.contains("claude:") && stdout.contains("openai:") && stdout.contains("gemini:"));
}

#[test]
fn malformed_dotenv_file_produces_a_clear_error_and_exits_2() {
    let scratch = ScratchDir::new("dotenv-malformed");
    std::fs::write(scratch.0.join(".env"), "THIS_LINE_HAS_NO_EQUALS_SIGN\n")
        .expect("scratch .env should be writable");

    let run = naturalc(&["--list-models"], &scratch.0);
    assert_eq!(
        run.status.code(),
        Some(2),
        "a malformed .env should be a usage error: {:?}",
        run
    );

    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        stderr.contains(".env"),
        "error should mention .env: {stderr}"
    );
    assert!(
        stderr.contains("line 1"),
        "error should name the line: {stderr}"
    );
}

#[test]
fn malformed_dotenv_error_names_the_offending_line_number() {
    let scratch = ScratchDir::new("dotenv-line-number");
    std::fs::write(
        scratch.0.join(".env"),
        "GOOD=1\n# a comment\nANOTHER=2\nBROKEN LINE\n",
    )
    .expect("scratch .env should be writable");

    let run = naturalc(&["--list-models"], &scratch.0);
    assert_eq!(run.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.contains("`.env` line 4"), "{stderr}");
    assert!(stderr.contains("BROKEN LINE"), "{stderr}");
}

#[test]
fn optimization_level_2_applies_and_binary_is_still_correct() {
    if !clang_available() {
        eprintln!("skipping: clang not found on PATH");
        return;
    }
    let scratch = ScratchDir::new("opt-level");
    let input = fixture_path("arithmetic.nir");
    // `arithmetic.nir` `imports` `print` and `int_to_str` (SPEC.md "Native
    // Primitives, Part 4a"/"Part 4b") -- `lib/std/io.nir` and
    // `lib/std/string.nir` must be compiled alongside it. `-o` links
    // everything into one binary regardless of input count, so no extra
    // per-file bookkeeping is needed here (unlike `-c`/`--emit=llvm`).
    let io_lib = lib_std_path("io.nir");
    let string_lib = lib_std_path("string.nir");

    let o0_path = scratch.0.join("o0");
    let o2_path = scratch.0.join("o2");

    let run_o0 = naturalc(
        &[
            input.to_str().unwrap(),
            io_lib.to_str().unwrap(),
            string_lib.to_str().unwrap(),
            "-O0",
            "-o",
            o0_path.to_str().unwrap(),
        ],
        &scratch.0,
    );
    assert!(
        run_o0.status.success(),
        "-O0 compile should succeed: {:?}",
        run_o0.stderr
    );

    let run_o2 = naturalc(
        &[
            input.to_str().unwrap(),
            io_lib.to_str().unwrap(),
            string_lib.to_str().unwrap(),
            "-O2",
            "-o",
            o2_path.to_str().unwrap(),
        ],
        &scratch.0,
    );
    assert!(
        run_o2.status.success(),
        "-O2 compile should succeed: {:?}",
        run_o2.stderr
    );

    let o0_bytes = std::fs::read(&o0_path).expect("O0 binary should exist");
    let o2_bytes = std::fs::read(&o2_path).expect("O2 binary should exist");
    assert_ne!(
        o0_bytes, o2_bytes,
        "-O2 should measurably change the generated binary"
    );

    // (2 + 3) * 4 = 20, regardless of optimization level.
    for path in [&o0_path, &o2_path] {
        let program = Command::new(path).output().expect("binary should run");
        assert_eq!(String::from_utf8_lossy(&program.stdout), "20");
        assert_eq!(program.status.code(), Some(0));
    }
}

#[test]
fn a_conflicting_provider_prefix_and_explicit_provider_flag_is_a_clear_usage_error() {
    // Resolved before any network call is ever made, so this is safe to
    // run regardless of which (if any) real provider API keys are set in
    // this environment.
    let scratch = ScratchDir::new("provider-model-conflict");
    let run = naturalc(
        &[
            "--list-models",
            "--provider=claude",
            "--model=gemini/gemini-3-flash-preview",
        ],
        &scratch.0,
    );

    assert!(!run.status.success());
    assert_eq!(run.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.contains("--provider=claude"), "stderr: {stderr}");
    assert!(
        stderr.contains("--model=gemini/gemini-3-flash-preview"),
        "stderr: {stderr}"
    );
}

#[test]
fn a_provider_prefixed_model_with_no_explicit_provider_flag_is_accepted() {
    // Routed through the JSON dev-path (a `.nir` input never calls a live
    // Frontend at all) specifically so this test never makes a network
    // call regardless of which real provider API keys happen to be set in
    // this environment -- it only proves the provider/model prefix
    // resolution itself doesn't error out when unopposed by --provider.
    let scratch = ScratchDir::new("provider-model-prefix-ok");
    let input = fixture_path("hello_world.nir");
    let io_lib = lib_std_path("io.nir");
    let output = scratch.0.join("out");
    let run = naturalc(
        &[
            input.to_str().unwrap(),
            io_lib.to_str().unwrap(),
            "--model=gemini/gemini-3-flash-preview",
            "-o",
            output.to_str().unwrap(),
        ],
        &scratch.0,
    );

    assert!(
        run.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        !stderr.contains("conflicts with the provider prefix"),
        "stderr: {stderr}"
    );
}

#[test]
fn the_standard_library_is_added_when_a_program_imports_from_it() {
    if !clang_available() {
        return;
    }
    let scratch = ScratchDir::new("builtin-std");
    let input = fixture_path("hello_world.nir");

    let build = naturalc(&[input.to_str().unwrap(), "-o", "hello"], &scratch.0);
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(scratch.0.join("hello"))
        .output()
        .expect("binary should run");
    assert_eq!(String::from_utf8_lossy(&run.stdout), "Hello, world!\n");
}

/// `-c` keeps `-o` for the user's module and writes the library it needs
/// beside it, so the objects still link by hand.
#[test]
fn compile_only_writes_the_needed_library_object_beside_the_users() {
    if !clang_available() {
        return;
    }
    let scratch = ScratchDir::new("builtin-std-c");
    let input = fixture_path("hello_world.nir");

    std::fs::create_dir(scratch.0.join("out")).expect("mkdir");
    let build = naturalc(
        &[input.to_str().unwrap(), "-c", "-o", "out/app.o"],
        &scratch.0,
    );
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    assert!(scratch.0.join("out/app.o").exists());
    assert!(scratch.0.join("out/naturalc_std_io.o").exists());
    assert!(!scratch.0.join("out/naturalc_std_math.o").exists());
}

#[test]
fn an_export_that_would_hijack_a_native_call_is_rejected() {
    let scratch = ScratchDir::new("hijack");
    let library = scratch.0.join("a.nir");
    std::fs::write(
        &library,
        r#"{ "name": "a", "exports": ["write"], "functions": [ { "name": "write", "ret_ty": "i64",
             "body": [ { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } } ] } ] }"#,
    )
    .expect("write a.nir");
    let input = fixture_path("hello_world.nir");
    let io = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lib/std/io.nir");

    let run = naturalc(
        &[
            input.to_str().unwrap(),
            library.to_str().unwrap(),
            io.to_str().unwrap(),
        ],
        &scratch.0,
    );

    assert_eq!(run.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.contains("module `a` exports `write`"), "{stderr}");
}

#[test]
fn an_exported_function_named_like_a_libc_builtin_is_not_replaced_when_optimizing() {
    if !clang_available() {
        return;
    }
    let scratch = ScratchDir::new("builtin-name");
    let input = scratch.0.join("m.nir");
    std::fs::write(
        &input,
        r#"{ "name": "m", "exports": ["llabs"], "functions": [
             { "name": "llabs", "params": [ { "name": "a", "ty": "i64" } ], "ret_ty": "i64", "body": [
               { "kind": "return", "value": { "kind": "binary", "op": "add", "ty": "i64",
                 "lhs": { "kind": "var", "name": "a", "ty": "i64" }, "rhs": { "kind": "int_lit", "value": 47, "ty": "i64" } } } ] },
             { "name": "main", "ret_ty": "i64", "body": [
               { "kind": "return", "value": { "kind": "call", "callee": "llabs", "ty": "i64",
                 "args": [ { "kind": "int_lit", "value": -5, "ty": "i64" } ] } } ] } ] }"#,
    )
    .expect("write m.nir");

    let build = naturalc(
        &[input.to_str().unwrap(), "-O", "2", "-o", "out"],
        &scratch.0,
    );
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(scratch.0.join("out"))
        .status()
        .expect("binary should run");
    assert_eq!(run.code(), Some(42));
}

#[test]
fn output_path_naming_an_input_is_a_usage_error_and_the_input_is_untouched() {
    let scratch = ScratchDir::new("output-is-input");
    let source = scratch.0.join("hello.nir");
    std::fs::copy(fixture_path("hello_world.nir"), &source).expect("copy fixture");
    let before = std::fs::read(&source).unwrap();

    for output in ["hello.nir", "./hello.nir"] {
        let run = naturalc(&["hello.nir", "-o", output], &scratch.0);
        assert_eq!(run.status.code(), Some(2), "output `{output}`");
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(stderr.contains("would overwrite the source"), "{stderr}");
        assert_eq!(std::fs::read(&source).unwrap(), before);
    }
}

/// A one-function module that needs no imports, written into `dir`.
fn write_standalone_module(dir: &std::path::Path, relative: &str) -> PathBuf {
    let path = dir.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        r#"{ "name": "m", "functions": [ { "name": "main", "ret_ty": "i64",
             "body": [ { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } } ] } ] }"#,
    )
    .expect("write module");
    path
}

#[test]
fn compile_only_honours_an_explicit_output_path_for_a_single_input() {
    if !clang_available() {
        return;
    }
    let scratch = ScratchDir::new("c-explicit-o");
    write_standalone_module(&scratch.0, "m.nir");

    let run = naturalc(&["m.nir", "-c", "-o", "named.o"], &scratch.0);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(scratch.0.join("named.o").exists());
    assert!(!scratch.0.join("m.o").exists());
}

#[test]
fn emit_llvm_honours_an_explicit_output_path_for_a_single_input() {
    let scratch = ScratchDir::new("emit-llvm-explicit-o");
    write_standalone_module(&scratch.0, "m.nir");

    let run = naturalc(&["m.nir", "--emit=llvm", "-o", "named.ll"], &scratch.0);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(scratch.0.join("named.ll").exists());
    assert!(!scratch.0.join("m.ll").exists());
}

#[test]
fn explicit_output_with_several_inputs_under_compile_only_is_a_usage_error() {
    let scratch = ScratchDir::new("c-o-several");
    write_standalone_module(&scratch.0, "a.nir");
    write_standalone_module(&scratch.0, "b.nir");

    let run = naturalc(&["a.nir", "b.nir", "-c", "-o", "x.o"], &scratch.0);
    assert_eq!(run.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.contains("needs a single input"), "{stderr}");
    assert!(!scratch.0.join("x.o").exists());
}

#[test]
fn inputs_with_the_same_stem_are_refused_instead_of_overwriting_each_other() {
    let scratch = ScratchDir::new("same-stem");
    write_standalone_module(&scratch.0, "a/x.nir");
    write_standalone_module(&scratch.0, "b/x.nir");

    for flag in ["-c", "--emit=llvm"] {
        let run = naturalc(&["a/x.nir", "b/x.nir", flag], &scratch.0);
        assert_eq!(run.status.code(), Some(2), "flag {flag}");
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(stderr.contains("would both write `x.*`"), "{stderr}");
        assert!(!scratch.0.join("x.o").exists());
        assert!(!scratch.0.join("x.ll").exists());
    }
}

#[test]
fn a_missing_input_is_reported_as_unreadable_even_with_no_api_key() {
    let scratch = ScratchDir::new("missing-input");

    let run = naturalc(&["notes.md"], &scratch.0);
    assert_eq!(run.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.contains("failed to read `notes.md`"), "{stderr}");
    assert!(
        stderr.contains("relative to the current directory"),
        "{stderr}"
    );
    assert!(stderr.contains("-I"), "{stderr}");
    assert!(!stderr.contains("no provider"), "{stderr}");
}

#[test]
fn an_output_that_is_a_directory_or_has_no_parent_fails_before_compiling() {
    let scratch = ScratchDir::new("bad-output-path");
    write_standalone_module(&scratch.0, "m.nir");
    std::fs::create_dir_all(scratch.0.join("outdir")).unwrap();

    let run = naturalc(&["m.nir", "-o", "outdir"], &scratch.0);
    assert_eq!(run.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.contains("is a directory"), "{stderr}");

    let run = naturalc(&["m.nir", "-o", "nodir/out"], &scratch.0);
    assert_eq!(run.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.contains("does not exist"), "{stderr}");
    assert!(!scratch.0.join("nodir").exists());
}

#[test]
fn api_key_without_a_provider_tells_the_user_to_pass_provider() {
    let scratch = ScratchDir::new("api-key-no-provider");
    write_standalone_module(&scratch.0, "m.nir");

    let run = naturalc(&["m.nir", "--api-key", "sk-test", "--emit=hir"], &scratch.0);
    assert_eq!(run.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.contains("needs `--provider`"), "{stderr}");

    let run = naturalc(
        &[
            "m.nir",
            "--api-key",
            "sk-test",
            "--provider=claude",
            "--emit=hir",
        ],
        &scratch.0,
    );
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn emit_hir_with_several_inputs_prints_one_json_array() {
    let scratch = ScratchDir::new("emit-hir-several");
    std::fs::write(
        scratch.0.join("a.nir"),
        r#"{ "name": "alpha", "functions": [ { "name": "main", "ret_ty": "i64",
             "body": [ { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } } ] } ] }"#,
    )
    .unwrap();
    std::fs::write(
        scratch.0.join("b.nir"),
        r#"{ "name": "beta", "functions": [ { "name": "helper", "ret_ty": "i64",
             "body": [ { "kind": "return", "value": { "kind": "int_lit", "value": 1, "ty": "i64" } } ] } ] }"#,
    )
    .unwrap();

    let run = naturalc(&["a.nir", "b.nir", "--emit=hir"], &scratch.0);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&run.stdout)
        .expect("several inputs should print one valid JSON document");
    let modules = value.as_array().expect("expected a JSON array of modules");
    assert_eq!(modules.len(), 2);
    assert_eq!(modules[0]["name"], "alpha");
    assert_eq!(modules[1]["name"], "beta");
}

#[test]
fn a_nir_only_compile_prints_no_model_progress() {
    let scratch = ScratchDir::new("no-progress-nir");
    write_standalone_module(&scratch.0, "m.nir");

    let run = naturalc(&["m.nir", "--emit=hir"], &scratch.0);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(!stderr.contains("naturalc: asking"), "{stderr}");
}

/// A module with one function, `name() -> i64`, that it exports.
fn library(module: &str, name: &str) -> String {
    format!(
        r#"{{ "name": "{module}", "exports": ["{name}"], "functions": [ {{ "name": "{name}", "ret_ty": "i64",
             "body": [ {{ "kind": "return", "value": {{ "kind": "int_lit", "value": 7, "ty": "i64" }} }} ] }} ] }}"#
    )
}

#[test]
fn an_export_named_like_a_compiler_generated_call_is_rejected() {
    for name in ["memcpy", "memmove", "bzero"] {
        let scratch = ScratchDir::new(&format!("compiler-call-{name}"));
        std::fs::write(scratch.0.join("lib.nir"), library("lib", name)).expect("write lib.nir");
        let input = fixture_path("hello_world.nir");

        let run = naturalc(&[input.to_str().unwrap(), "lib.nir"], &scratch.0);

        assert_eq!(run.status.code(), Some(1), "{name}");
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(stderr.contains(&format!("exports `{name}`")), "{stderr}");
    }
}

/// The user's `sleep_ms` wins, and the rest of the built-in `io` (here,
/// `print`) is still available.
#[test]
fn a_users_export_takes_priority_over_the_same_name_in_a_built_in_library() {
    if !clang_available() {
        return;
    }
    let scratch = ScratchDir::new("builtin-shadow");
    std::fs::write(scratch.0.join("timer.nir"), library("timer", "sleep_ms"))
        .expect("write timer.nir");
    std::fs::write(
        scratch.0.join("app.nir"),
        r#"{ "name": "app",
             "imports": [ { "name": "print", "params": ["str"], "ret_ty": "unit" },
                          { "name": "sleep_ms", "params": [], "ret_ty": "i64" } ],
             "functions": [ { "name": "main", "ret_ty": "i64", "body": [
               { "kind": "expr", "expr": { "kind": "call", "callee": "print", "ty": "unit",
                 "args": [ { "kind": "str_lit", "value": "hi", "ty": "str" } ] } },
               { "kind": "return", "value": { "kind": "call", "callee": "sleep_ms", "args": [], "ty": "i64" } } ] } ] }"#,
    )
    .expect("write app.nir");

    let build = naturalc(&["app.nir", "timer.nir", "-o", "out"], &scratch.0);
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(scratch.0.join("out"))
        .output()
        .expect("binary should run");
    assert_eq!(run.status.code(), Some(7));
    assert_eq!(String::from_utf8_lossy(&run.stdout), "hi");
}

#[test]
fn outputs_that_differ_only_in_case_are_refused() {
    let scratch = ScratchDir::new("case-stems");
    std::fs::create_dir(scratch.0.join("sub")).expect("mkdir");
    std::fs::write(scratch.0.join("Util.nir"), library("a", "one")).expect("write");
    std::fs::write(scratch.0.join("sub/util.nir"), library("b", "two")).expect("write");

    let run = naturalc(&["Util.nir", "sub/util.nir", "-c"], &scratch.0);

    assert_eq!(run.status.code(), Some(2));
}

#[cfg(unix)]
#[test]
fn a_hard_link_to_an_input_is_not_overwritten() {
    let scratch = ScratchDir::new("hard-link");
    let source = library("a", "one");
    std::fs::write(scratch.0.join("app.nir"), &source).expect("write");
    std::fs::hard_link(scratch.0.join("app.nir"), scratch.0.join("out")).expect("link");

    let run = naturalc(&["app.nir", "--emit=llvm", "-o", "out"], &scratch.0);

    assert_eq!(run.status.code(), Some(2));
    assert_eq!(
        std::fs::read_to_string(scratch.0.join("app.nir")).unwrap(),
        source
    );
}

#[test]
fn emit_hir_writes_to_the_output_path_when_given() {
    let scratch = ScratchDir::new("emit-hir-o");
    let input = fixture_path("hello_world.nir");

    let run = naturalc(
        &[input.to_str().unwrap(), "--emit=hir", "-o", "app.json"],
        &scratch.0,
    );

    assert!(run.status.success());
    assert!(run.stdout.is_empty());
    let written = std::fs::read_to_string(scratch.0.join("app.json")).expect("app.json");
    assert!(written.contains("\"main\""), "{written}");
}
