use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use naturalc::{hir, link, lower};

fn clang_available() -> bool {
    Command::new("clang").arg("--version").output().is_ok()
}

/// Lowers `lib/std/{name}.nir` -- shared by [`compile_fixture`] for every
/// fixture that `imports` a standard-library function (`print`/`exit`,
/// SPEC.md "Native Primitives, Part 4a" -- no longer compiler intrinsics,
/// so any fixture using them needs the real library module linked
/// alongside it now, same as `lib/std/math.nir` already required for
/// extern-wrapped math functions).
fn lower_std_lib(name: &str) -> String {
    let json = std::fs::read_to_string(format!("lib/std/{name}.nir"))
        .unwrap_or_else(|e| panic!("lib/std/{name}.nir should exist: {e}"));
    let module = hir::parse_module(&json)
        .unwrap_or_else(|e| panic!("lib/std/{name}.nir should validate: {e}"));
    lower::lower_module(&module).unwrap_or_else(|e| panic!("lib/std/{name}.nir should lower: {e}"))
}

/// Compile a fixture through the full HIR -> LLVM IR -> native binary
/// pipeline and return the path to the linked executable. Returns `None` if
/// clang isn't available on this machine, so callers can skip gracefully.
/// Automatically links `lib/std/io.nir`/`lib/std/process.nir` alongside the
/// fixture whenever its own `imports` names `print`/`exit` -- every caller
/// gets this for free rather than needing to know or care.
fn compile_fixture(fixture_name: &str) -> Option<std::path::PathBuf> {
    if !clang_available() {
        eprintln!("skipping: clang not found on PATH");
        return None;
    }

    let json = std::fs::read_to_string(format!("tests/fixtures/{fixture_name}"))
        .expect("fixture should exist");
    let module = hir::parse_module(&json).expect("fixture should validate");

    let mut irs = vec![lower::lower_module(&module).expect("fixture should lower")];
    let imports_std = |name: &str| module.imports.iter().any(|i| i.name == name);
    if imports_std("print") {
        irs.push(lower_std_lib("io"));
    }
    if imports_std("exit") {
        irs.push(lower_std_lib("process"));
    }
    if imports_std("int_to_str") || imports_std("float_to_str") || imports_std("bool_to_str") {
        irs.push(lower_std_lib("string"));
    }

    // Unique per call: several tests share a fixture and run in parallel.
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let output_path = std::env::temp_dir().join(format!(
        "naturalc-e2e-{}-{}-{}",
        fixture_name.replace('.', "_"),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let ir_refs: Vec<&str> = irs.iter().map(String::as_str).collect();
    link::link_modules(&ir_refs, &output_path).expect("fixture should link");
    Some(output_path)
}

/// Compile and run a fixture, returning its captured stdout and exit code.
/// Returns `None` if clang isn't available. Panics if the process didn't
/// exit normally (e.g. was killed by a signal) -- use [`compile_fixture`]
/// directly for tests that expect that (an abort trap, say).
fn compile_and_run(fixture_name: &str) -> Option<(String, i32)> {
    let (stdout, _stderr, code) = compile_and_run_with_args(fixture_name, &[])?;
    Some((stdout, code))
}

/// Like [`compile_and_run`], but passes `args` as the compiled binary's own
/// `argv[1..]` and also captures stderr -- for fixtures whose `main` reads
/// CLI arguments, and for asserting on error messages.
fn compile_and_run_with_args(fixture_name: &str, args: &[&str]) -> Option<(String, String, i32)> {
    let output_path = compile_fixture(fixture_name)?;
    let run = Command::new(&output_path)
        .args(args)
        .output()
        .expect("compiled binary should run");
    let _ = std::fs::remove_file(&output_path);

    let code = run.status.code().expect("process should exit normally");
    Some((
        String::from_utf8_lossy(&run.stdout).into_owned(),
        String::from_utf8_lossy(&run.stderr).into_owned(),
        code,
    ))
}

#[test]
fn extern_io_terminal_fixture_reads_no_key_when_stdin_has_none() {
    // No stdin attached (Command::output() default), so the non-blocking
    // read_key() finds nothing ready and returns -1, same as an
    // interactive terminal with no key pressed yet.
    let Some((stdout, code)) = compile_and_run("extern_io_terminal.nir") else {
        return;
    };
    assert_eq!(stdout, "-1");
    assert_eq!(code, 0);
}

#[test]
fn hello_world_fixture_compiles_and_runs() {
    let Some((stdout, code)) = compile_and_run("hello_world.nir") else {
        return;
    };
    assert_eq!(stdout, "Hello, world!\n");
    assert_eq!(code, 0);
}

#[test]
fn goto_loop_fixture_counts_via_label_jump_cond_jump() {
    let Some((stdout, code)) = compile_and_run("goto_loop.nir") else {
        return;
    };
    assert_eq!(stdout, "1\n2\n3\n");
    assert_eq!(code, 0);
}

#[test]
fn arithmetic_fixture_computes_and_prints_correctly() {
    // (2 + 3) * 4 = 20
    let Some((stdout, code)) = compile_and_run("arithmetic.nir") else {
        return;
    };
    assert_eq!(stdout, "20");
    assert_eq!(code, 0);
}

#[test]
fn unary_ops_fixture_negates_and_inverts_correctly() {
    // neg(5) + 1 = -4; neg(5) directly as a call argument = -5;
    // neg(2.5) = -2.5 (printed via "%f"); not(true) = false, so the
    // cond_jump takes its if_false branch ("flag was true").
    let Some((stdout, code)) = compile_and_run("unary_ops.nir") else {
        return;
    };
    assert_eq!(stdout, "-4\n-5\n-2.500000\nflag was true\n");
    assert_eq!(code, 0);
}

#[test]
fn string_ops_fixture_prints_composed_output_via_concat_and_to_str() {
    let Some((stdout, code)) = compile_and_run("string_ops.nir") else {
        return;
    };
    assert_eq!(stdout, "Sum: 15\ntrue\nfalse\n");
    assert_eq!(code, 0);
}

#[test]
fn string_eq_fixture_compares_strings_by_content_not_pointer_identity() {
    // "add" == "add" (distinct string constants) -> true; "add" == "sub" ->
    // false; "add" != "sub" -> true; "add" < "sub" -> true (byte-lexicographic).
    let Some((stdout, code)) = compile_and_run("string_eq.nir") else {
        return;
    };
    assert_eq!(stdout, "true\nfalse\ntrue\ntrue\n");
    assert_eq!(code, 0);
}

#[test]
fn exit_intrinsic_terminates_the_process_with_the_given_code() {
    let Some((stdout, code)) = compile_and_run("exit_intrinsic.nir") else {
        return;
    };
    // "after\n" is dead code following the exit(2) call -- it must never run.
    assert_eq!(stdout, "before\n");
    assert_eq!(code, 2);
}

#[test]
fn exit_inside_an_untaken_if_branch_does_not_stop_the_containing_block() {
    let Some((stdout, code)) = compile_and_run("exit_inside_if.nir") else {
        return;
    };
    assert_eq!(stdout, "reached\n");
    assert_eq!(code, 0);
}

#[test]
fn main_cli_args_fixture_receives_real_argv() {
    let Some((stdout, _stderr, code)) =
        compile_and_run_with_args("main_cli_args.nir", &["Alice", "42"])
    else {
        return;
    };
    assert_eq!(stdout, "Alice\n42\n");
    assert_eq!(code, 0);
}

#[test]
fn wrong_argc_prints_an_error_and_exits_1() {
    let Some((stdout, stderr, code)) = compile_and_run_with_args("main_cli_args.nir", &["Alice"])
    else {
        return;
    };
    assert_eq!(
        stdout, "",
        "no output should have been produced before the argc check"
    );
    assert!(
        stderr.contains('2'),
        "stderr should name the expected count: {stderr}"
    );
    assert!(
        stderr.contains('1'),
        "stderr should name the actual count: {stderr}"
    );
    assert_eq!(code, 1);
}

#[test]
fn wrong_argc_with_too_many_arguments_also_prints_an_error_and_exits_1() {
    let Some((stdout, stderr, code)) =
        compile_and_run_with_args("main_cli_args.nir", &["Alice", "42", "extra"])
    else {
        return;
    };
    assert_eq!(stdout, "");
    assert!(!stderr.is_empty());
    assert_eq!(code, 1);
}

#[test]
fn a_non_numeric_argument_for_an_i64_param_prints_an_error_and_exits_1() {
    let Some((stdout, stderr, code)) =
        compile_and_run_with_args("main_cli_args.nir", &["Alice", "notanumber"])
    else {
        return;
    };
    assert_eq!(stdout, "");
    assert!(
        stderr.contains("count"),
        "stderr should name the offending param: {stderr}"
    );
    assert!(
        stderr.contains("notanumber"),
        "stderr should include the actual value: {stderr}"
    );
    assert_eq!(code, 1);
}

#[test]
fn well_formed_cli_args_are_unaffected_by_the_validation_added_for_malformed_ones() {
    let Some((stdout, stderr, code)) =
        compile_and_run_with_args("main_cli_args.nir", &["Alice", "42"])
    else {
        return;
    };
    assert_eq!(stdout, "Alice\n42\n");
    assert_eq!(stderr, "");
    assert_eq!(code, 0);
}

/// Offline stand-in for the live check in Checkpoint J: a hand-built HIR
/// mirroring `examples/calculator.md`'s exact shape (string-routed `main`
/// with CLI args, calling helper functions, `divide`'s exit-on-zero using
/// the `exit` intrinsic) -- proves Tasks 24-26 work together on the
/// program that motivated all three, without needing a live LLM call.
#[test]
fn calculator_fixture_routes_on_the_operation_string_argument() {
    let Some((stdout, code)) =
        compile_and_run_with_args("calculator.nir", &["add", "7", "8"]).map(|(o, _, c)| (o, c))
    else {
        return;
    };
    assert_eq!(stdout, "15\n");
    assert_eq!(code, 0);

    let Some((stdout, code)) =
        compile_and_run_with_args("calculator.nir", &["sub", "10", "4"]).map(|(o, _, c)| (o, c))
    else {
        return;
    };
    assert_eq!(stdout, "6\n");
    assert_eq!(code, 0);

    let Some((stdout, code)) =
        compile_and_run_with_args("calculator.nir", &["mul", "6", "7"]).map(|(o, _, c)| (o, c))
    else {
        return;
    };
    assert_eq!(stdout, "42\n");
    assert_eq!(code, 0);
}

#[test]
fn arrays_fixture_builds_a_list_and_prints_each_element_via_index() {
    let Some((stdout, code)) = compile_and_run("arrays.nir") else {
        return;
    };
    assert_eq!(stdout, "10\n20\n30\n");
    assert_eq!(code, 0);
}

#[test]
fn structs_fixture_constructs_passes_returns_and_reads_fields_correctly() {
    // structs.json builds a Point via a function call (construct + pass +
    // return by value), composes it into a Line ADT value (nested ADT
    // fields + an array-typed field), and prints `line.start.x` via chained
    // adt_field -- exercises every Task 20 (now Task 30) acceptance
    // criterion in one fixture.
    let Some((stdout, code)) = compile_and_run("structs.nir") else {
        return;
    };
    assert_eq!(stdout, "3");
    assert_eq!(code, 0);
}

#[test]
fn adt_shapes_fixture_tag_dispatches_and_computes_correct_area_per_variant() {
    // Constructs both variants of a multi-variant ADT (Circle, Rectangle),
    // dispatches on each via adt_tag + cond_jump, reads fields via
    // adt_field, and prints the derived area for each -- the concrete
    // proof that non-recursive tagged-union lowering (Task 30) works.
    let Some((stdout, code)) = compile_and_run("adt_shapes.nir") else {
        return;
    };
    assert_eq!(stdout, "12.566360\n20.000000\n");
    assert_eq!(code, 0);
}

#[test]
fn a_runtime_adt_field_variant_mismatch_traps_before_reading_the_payload() {
    let Some(output_path) = compile_fixture("adt_field_runtime_mismatch.nir") else {
        return;
    };
    let run = Command::new(&output_path)
        .output()
        .expect("compiled binary should run");
    let _ = std::fs::remove_file(&output_path);

    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "",
        "nothing should print after the mismatched field read"
    );
    assert!(
        !run.status.success(),
        "a mismatched ADT field read should abort, not exit 0"
    );
}

#[test]
fn unboxing_a_freed_box_traps_instead_of_reading_freed_memory() {
    let Some(output_path) = compile_fixture("box_free_then_unbox_traps.nir") else {
        return;
    };
    let run = Command::new(&output_path)
        .output()
        .expect("compiled binary should run");
    let _ = std::fs::remove_file(&output_path);

    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "",
        "nothing should print after unboxing a freed pointer"
    );
    assert!(
        !run.status.success(),
        "unboxing a freed pointer should abort, not exit 0"
    );
}

#[test]
fn freeing_a_box_twice_traps_instead_of_corrupting_memory() {
    let Some(output_path) = compile_fixture("box_double_free_traps.nir") else {
        return;
    };
    let run = Command::new(&output_path)
        .output()
        .expect("compiled binary should run");
    let _ = std::fs::remove_file(&output_path);

    assert!(
        !run.status.success(),
        "freeing the same pointer twice should abort, not exit 0"
    );
}

#[test]
fn freeing_a_box_then_allocating_again_succeeds_cleanly() {
    let Some((stdout, code)) = compile_and_run("box_free_then_realloc_succeeds.nir") else {
        return;
    };
    assert_eq!(stdout, "99");
    assert_eq!(code, 0);
}

#[test]
fn linked_list_fixture_builds_walks_and_sums_a_recursive_adt() {
    // The concrete Turing-completeness proof: `List = Nil | Cons { head:
    // i64, tail: Box<List> }` builds a 3-element list via nested
    // box/adt_lit, walks it with a label/jump loop dispatching on
    // adt_tag, and sums it via unbox + adt_field -- a genuinely recursive
    // data structure, not just unbounded recursion depth.
    let Some((stdout, code)) = compile_and_run("linked_list.nir") else {
        return;
    };
    assert_eq!(stdout, "6");
    assert_eq!(code, 0);
}

#[test]
fn owned_linked_list_fixture_walks_and_frees_each_node_correctly() {
    // Same shape as `linked_list_fixture_builds_walks_and_sums_a_recursive_adt`
    // but with Ty::Owned instead of Ty::Box on the recursive `tail` field,
    // explicitly freeing each node's tail pointer while walking -- the
    // concrete proof that an owned recursive structure can be correctly
    // allocated, walked, and torn down without a trap.
    let Some((stdout, code)) = compile_and_run("owned_linked_list.nir") else {
        return;
    };
    assert_eq!(stdout, "6");
    assert_eq!(code, 0);
}

#[test]
fn a_single_defer_runs_before_return() {
    let Some((stdout, code)) = compile_and_run("defer_runs_before_return.nir") else {
        return;
    };
    assert_eq!(stdout, "before\ndeferred\n");
    assert_eq!(code, 0);
}

#[test]
fn a_defer_runs_before_the_first_of_two_reachable_returns() {
    let Some((stdout, code)) = compile_and_run("defer_runs_before_branch_a_return.nir") else {
        return;
    };
    assert_eq!(stdout, "A\ncleanup\n");
    assert_eq!(code, 0);
}

#[test]
fn a_defer_runs_before_the_second_of_two_reachable_returns() {
    let Some((stdout, code)) = compile_and_run("defer_runs_before_branch_b_return.nir") else {
        return;
    };
    assert_eq!(stdout, "B\ncleanup\n");
    assert_eq!(code, 0);
}

#[test]
fn multiple_defers_run_in_lifo_order() {
    let Some((stdout, code)) = compile_and_run("defer_multiple_run_in_lifo_order.nir") else {
        return;
    };
    assert_eq!(stdout, "third\nsecond\nfirst\n");
    assert_eq!(code, 0);
}

#[test]
fn a_defer_on_an_untaken_branch_does_not_run() {
    let Some((stdout, code)) = compile_and_run("defer_on_untaken_branch_does_not_run.nir") else {
        return;
    };
    assert_eq!(stdout, "B\n");
    assert_eq!(code, 0);
}

#[test]
fn a_pending_defer_does_not_run_on_exit() {
    let Some((stdout, code)) = compile_and_run("defer_does_not_run_on_exit.nir") else {
        return;
    };
    assert_eq!(stdout, "before exit\n");
    assert_eq!(code, 7);
}

#[test]
fn growable_buffer_via_owned_array_grows_past_initial_capacity_correctly() {
    // Concrete proof (SPEC.md "Memory Control") that growable-collection-
    // shaped behavior is already expressible once Box/Owned/free exist,
    // with no dedicated Vec type or stdlib entry: a capacity-2 buffer is
    // grown to capacity 3 by allocating a bigger owned array, copying the
    // old elements in plus one new one, then freeing the old buffer.
    let Some((stdout, code)) = compile_and_run("growable_buffer_via_owned_array.nir") else {
        return;
    };
    assert_eq!(stdout, "10\n20\n30\n");
    assert_eq!(code, 0);
}

#[test]
fn a_runtime_out_of_range_index_traps_instead_of_reading_out_of_bounds_memory() {
    let Some(output_path) = compile_fixture("array_index_runtime_out_of_range.nir") else {
        return;
    };
    // abort() raises SIGABRT -- the process is killed by a signal, not a
    // normal exit, so this checks status.success() rather than .code()
    // (which panics on signal termination; see compile_and_run's doc comment).
    let run = Command::new(&output_path)
        .output()
        .expect("compiled binary should run");
    let _ = std::fs::remove_file(&output_path);

    // The index (2 + 3 = 5) is computed at runtime, not a literal, so
    // hir::validate can't reject it -- the bounds check in the generated
    // IR must trap before the print statement after it ever runs.
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "",
        "nothing should print after the trap"
    );
    assert!(
        !run.status.success(),
        "an out-of-range index should abort, not exit 0"
    );
}

#[test]
fn div_mod_fixture_truncates_toward_zero_like_c() {
    // -7 / 2 = -3, -7 % 2 = -1 (signed truncating division, C/LLVM semantics)
    let Some((stdout, code)) = compile_and_run("div_mod.nir") else {
        return;
    };
    assert_eq!(stdout, "-3-1");
    assert_eq!(code, 0);
}

#[test]
fn float_arithmetic_fixture_prints_with_printf_f_formatting() {
    // 1.5 + 2.5 = 4.0, printed via "%f" (six fractional digits, C default)
    let Some((stdout, code)) = compile_and_run("float_arithmetic.nir") else {
        return;
    };
    assert_eq!(stdout, "4.000000");
    assert_eq!(code, 0);
}

#[test]
fn extern_math_fixture_calls_libm_sqrt_and_libc_labs_correctly() {
    // sqrt(16.0) = 4.0 ("%f", six fractional digits); labs(-7) = 7.
    let Some((stdout, code)) = compile_and_run("extern_math.nir") else {
        return;
    };
    assert_eq!(stdout, "4.0000007");
    assert_eq!(code, 0);
}

#[test]
fn extern_variadic_snprintf_formats_an_f64_argument_correctly() {
    // SPEC.md "Native Primitives, Part 1b": proves the empirical .ll
    // finding (fixed-prototype-prefix + trailing "..." is the only
    // correct declare/call shape for a truly variadic C function)
    // generalizes through naturalc's own compile+link+run pipeline, not
    // just hand-written IR -- a non-variadic or fully-variadic
    // zero-fixed-param call would corrupt or crash instead.
    let Some((stdout, code)) = compile_and_run("extern_variadic_snprintf.nir") else {
        return;
    };
    assert_eq!(stdout, "3.141590");
    assert_eq!(code, 0);
}

#[test]
fn fizzbuzz_fixture_produces_correct_output_through_nested_cond_jumps_and_a_goto_loop() {
    let Some((stdout, code)) = compile_and_run("fizzbuzz.nir") else {
        return;
    };
    let expected = "1\n2\nFizz\n4\nBuzz\nFizz\n7\n8\nFizz\nBuzz\n11\nFizz\n13\n14\nFizzBuzz\n";
    assert_eq!(stdout, expected);
    assert_eq!(code, 0);
}

#[test]
fn return_inside_nested_cond_jumps_produces_valid_ir_and_exits_correctly() {
    let Some((stdout, code)) = compile_and_run("return_in_nested_goto.nir") else {
        return;
    };
    // Prints i = 0, 1, 2 (no separators), then returns 3 from inside the
    // if once i == 3 -- proving the nested return produced valid,
    // clang-accepted LLVM IR with no dead code after a terminator.
    assert_eq!(stdout, "012");
    assert_eq!(code, 3);
}

#[test]
fn kitchen_sink_fixture_using_every_v1_node_kind_compiles_and_runs_correctly() {
    // Checkpoint B: a single fixture exercising every v1 HIR node kind
    // (all Expr and Stmt variants) end to end. See the fixture file for the
    // hand-traced expected total (13) and float value (1.5).
    let Some((stdout, code)) = compile_and_run("kitchen_sink.nir") else {
        return;
    };
    assert_eq!(stdout, "13\n1.500000\n");
    assert_eq!(code, 13);
}

#[test]
fn fibonacci_fixture_computes_correctly_via_recursion() {
    let Some((stdout, code)) = compile_and_run("fibonacci.nir") else {
        return;
    };
    assert_eq!(stdout, "55");
    assert_eq!(code, 0);
}

#[test]
fn two_module_program_compiles_links_and_runs_correctly() {
    if !clang_available() {
        eprintln!("skipping: clang not found on PATH");
        return;
    }

    let app_json = std::fs::read_to_string("tests/fixtures/multi_module_app.nir")
        .expect("fixture should exist");
    let helper_json = std::fs::read_to_string("tests/fixtures/multi_module_helper.nir")
        .expect("fixture should exist");

    let app = hir::parse_module(&app_json).expect("app module should validate");
    let helper = hir::parse_module(&helper_json).expect("helper module should validate");

    let app_ir = lower::lower_module(&app).expect("app module should lower");
    let helper_ir = lower::lower_module(&helper).expect("helper module should lower");

    let output_path =
        std::env::temp_dir().join(format!("naturalc-e2e-multi-module-{}", std::process::id()));
    link::link_modules(&[&app_ir, &helper_ir], &output_path).expect("modules should link together");

    let run = Command::new(&output_path)
        .output()
        .expect("compiled binary should run");
    let _ = std::fs::remove_file(&output_path);

    // main() calls add_one(41) from the other module -> 42
    assert_eq!(String::from_utf8_lossy(&run.stdout), "42\n");
    assert_eq!(run.status.code(), Some(0));
}

#[test]
fn void_call_statement_fixture_compiles_links_and_runs() {
    if !clang_available() {
        eprintln!("skipping: clang not found on PATH");
        return;
    }

    let app_json =
        std::fs::read_to_string("tests/fixtures/void_call_app.nir").expect("fixture should exist");
    let helper_json = std::fs::read_to_string("tests/fixtures/void_call_helper.nir")
        .expect("fixture should exist");

    let app = hir::parse_module(&app_json).expect("app module should validate");
    let helper = hir::parse_module(&helper_json).expect("helper module should validate");

    let app_ir = lower::lower_module(&app).expect("app module should lower");
    let helper_ir = lower::lower_module(&helper).expect("helper module should lower");

    let output_path =
        std::env::temp_dir().join(format!("naturalc-e2e-void-call-{}", std::process::id()));
    link::link_modules(&[&app_ir, &helper_ir], &output_path).expect("modules should link together");

    let run = Command::new(&output_path)
        .output()
        .expect("compiled binary should run");
    let _ = std::fs::remove_file(&output_path);

    // main() calls the imported void `log("starting\n")` as a bare statement
    // (proving it actually ran, and that execution fell through past it
    // rather than treating it as a terminator), then prints 41 + 1 via its
    // own local `print` (not `lib/std/io.nir` -- keeping this a 2-module
    // link, same as this fixture always was, rather than dragging a third
    // module in just to satisfy `print`; see `void_call_app.nir`'s own
    // `print` function, which wraps `puts` and so appends a newline of its
    // own on top of "starting\n"'s own embedded one -- unlike the real
    // `lib/std/io.nir` print, this test-only stub isn't newline-transparent).
    assert_eq!(String::from_utf8_lossy(&run.stdout), "starting\n\n42\n");
    assert_eq!(run.status.code(), Some(0));
}

#[test]
fn lib_std_string_library_links_against_a_caller_module_and_runs_correctly() {
    // SPEC.md "Native Primitives, Part 4b": lib/std/string.nir's
    // int_to_str/float_to_str/bool_to_str, proven end to end -- 0, a
    // positive multi-digit value, a negative multi-digit value,
    // i64::MIN specifically (the overflow edge case int_to_str's
    // digit-extraction design avoids by only ever negating a single
    // digit, never `n` itself), a positive and negative f64 value via
    // float_to_str's variadic-extern-wrapped snprintf, and both
    // bool_to_str cases.
    let output_path =
        std::env::temp_dir().join(format!("naturalc-string-lib-{}", std::process::id()));

    let run = Command::new(env!("CARGO_BIN_EXE_naturalc"))
        .arg("lib/std/string.nir")
        .arg("lib/std/io.nir")
        .arg("tests/fixtures/string_lib_caller.nir")
        .arg("-o")
        .arg(&output_path)
        .output()
        .expect("naturalc binary should run");
    assert!(
        run.status.success(),
        "compile should succeed: {:?}",
        String::from_utf8_lossy(&run.stderr)
    );

    let program_run = Command::new(&output_path)
        .output()
        .expect("binary should run");
    let _ = std::fs::remove_file(&output_path);

    assert_eq!(
        String::from_utf8_lossy(&program_run.stdout),
        "0\n12345\n-678\n-9223372036854775808\n3.500000\n-2.250000\ntrue\nfalse"
    );
    assert_eq!(program_run.status.code(), Some(0));
}

#[test]
fn lib_std_math_json_library_links_against_a_caller_module_and_runs_correctly() {
    // Proves SPEC.md "Native Primitives, Part 1" end to end: a
    // hand-authored library (lib/std/math.nir, outside tests/fixtures/)
    // compiles alongside a separate caller module through the real CLI
    // binary, calling into three of its exported functions (sqrt_f64,
    // abs_i64, fmax_f64). sqrt_f64(25)=5.0, abs_i64(-3)=3,
    // fmax_f64(2,9)=9.0 -- printed back to back with no separators, the
    // same "%f"/"%lld" formatting convention every other float/int print
    // test in this file relies on.
    let output_path =
        std::env::temp_dir().join(format!("naturalc-math-lib-{}", std::process::id()));

    let run = Command::new(env!("CARGO_BIN_EXE_naturalc"))
        .arg("lib/std/math.nir")
        .arg("lib/std/io.nir")
        .arg("lib/std/string.nir")
        .arg("tests/fixtures/math_lib_caller.nir")
        .arg("-o")
        .arg(&output_path)
        .output()
        .expect("naturalc binary should run");
    assert!(
        run.status.success(),
        "compile should succeed: {:?}",
        String::from_utf8_lossy(&run.stderr)
    );

    let program_run = Command::new(&output_path)
        .output()
        .expect("binary should run");
    let _ = std::fs::remove_file(&output_path);

    assert_eq!(
        String::from_utf8_lossy(&program_run.stdout),
        "5.00000039.000000"
    );
    assert_eq!(program_run.status.code(), Some(0));
}

#[test]
fn cli_accepts_two_json_input_files_and_links_them_together() {
    let output_path =
        std::env::temp_dir().join(format!("naturalc-cli-multi-module-{}", std::process::id()));

    let run = Command::new(env!("CARGO_BIN_EXE_naturalc"))
        .arg("tests/fixtures/multi_module_app.nir")
        .arg("tests/fixtures/multi_module_helper.nir")
        .arg("-o")
        .arg(&output_path)
        .output()
        .expect("naturalc binary should run");
    assert!(
        run.status.success(),
        "compile should succeed: {:?}",
        run.stderr
    );

    let program_run = Command::new(&output_path)
        .output()
        .expect("binary should run");
    let _ = std::fs::remove_file(&output_path);

    assert_eq!(String::from_utf8_lossy(&program_run.stdout), "42\n");
    assert_eq!(program_run.status.code(), Some(0));
}

#[test]
fn alloc_store_load_dealloc_round_trips_a_scalar_value() {
    // SPEC.md "Native Primitives, Part 2": raw alloc/store/load/dealloc,
    // proven end to end for a scalar (i64) value -- store 99, load it
    // back, print it, and the printed value must match what was stored.
    let Some((stdout, code)) = compile_and_run("alloc_store_load_scalar_e2e.nir") else {
        return;
    };
    assert_eq!(stdout, "99");
    assert_eq!(code, 0);
}

#[test]
fn alloc_store_load_dealloc_round_trips_a_structured_adt_value() {
    // Same round trip, for a structured (Adt) value -- store a Pair {x:
    // 7, y: 13}, load it back, print both fields.
    let Some((stdout, code)) = compile_and_run("alloc_store_load_adt_e2e.nir") else {
        return;
    };
    assert_eq!(stdout, "713");
    assert_eq!(code, 0);
}

#[test]
fn cast_round_trip_preserves_value_through_byte_and_through_float() {
    // SPEC.md "Native Primitives, Part 2b": i64 -> byte -> i64 and
    // i64 -> f64 -> i64 both round-trip a value that fits in i8/f64's
    // exact-integer range without loss.
    let Some((stdout, code)) = compile_and_run("cast_round_trip_e2e.nir") else {
        return;
    };
    assert_eq!(stdout, "42\n42");
    assert_eq!(code, 0);
}

#[test]
fn cast_narrowing_i64_to_byte_wraps_rather_than_crashing() {
    // 300 doesn't fit in i8 (-128..=127) -- truncating cast wraps around
    // (300 & 0xFF = 44), matching Rust's `as i8`/C's own narrowing
    // conversion, not a runtime check or a crash.
    let Some((stdout, code)) = compile_and_run("cast_narrow_wraparound_e2e.nir") else {
        return;
    };
    assert_eq!(stdout, "44");
    assert_eq!(code, 0);
}

#[test]
fn digit_building_via_alloc_cast_store_load_reconstructs_a_multi_digit_number() {
    // The actual unblock this phase exists for (Part 4b's to_str
    // relocation): each decimal digit of 429 is computed in i64, offset
    // by ASCII '0' (48), cast down to byte, and stored into a raw
    // buffer one byte at a time; reading the bytes back, casting up to
    // i64, and subtracting 48 recovers the original digits.
    let Some((stdout, code)) = compile_and_run("cast_digit_building_e2e.nir") else {
        return;
    };
    assert_eq!(stdout, "429");
    assert_eq!(code, 0);
}

#[test]
fn raw_ll_input_paired_with_a_skeleton_compiles_links_and_runs_correctly() {
    // SPEC.md "Native Primitives, Part 5": `raw_ir_helper.ll` is
    // already-lowered IR (never parsed as HIR, never passed through
    // `lower::lower_module`) for the same `helper` module
    // `multi_module_helper.nir` defines. `raw_ir_helper_skeleton.nir` is
    // its explicitly co-passed `ModuleSkeleton` -- no naming/pairing
    // convention connects the two files; both are just ordinary inputs.
    let output_path = std::env::temp_dir().join(format!("naturalc-raw-ll-{}", std::process::id()));

    let run = Command::new(env!("CARGO_BIN_EXE_naturalc"))
        .arg("tests/fixtures/multi_module_app.nir")
        .arg("tests/fixtures/raw_ir_helper.ll")
        .arg("tests/fixtures/raw_ir_helper_skeleton.nir")
        .arg("-o")
        .arg(&output_path)
        .output()
        .expect("naturalc binary should run");
    assert!(
        run.status.success(),
        "compile should succeed: {:?}",
        String::from_utf8_lossy(&run.stderr)
    );

    let program_run = Command::new(&output_path)
        .output()
        .expect("binary should run");
    let _ = std::fs::remove_file(&output_path);

    // main() calls add_one(41) from the raw-.ll module -> 42
    assert_eq!(String::from_utf8_lossy(&program_run.stdout), "42\n");
    assert_eq!(program_run.status.code(), Some(0));
}

#[test]
fn raw_ll_input_with_no_paired_skeleton_is_a_clear_usage_error() {
    let output_path = std::env::temp_dir().join(format!(
        "naturalc-raw-ll-no-skeleton-{}",
        std::process::id()
    ));

    let run = Command::new(env!("CARGO_BIN_EXE_naturalc"))
        .arg("tests/fixtures/multi_module_app.nir")
        .arg("tests/fixtures/raw_ir_helper.ll")
        .arg("-o")
        .arg(&output_path)
        .output()
        .expect("naturalc binary should run");

    assert!(!run.status.success());
    assert_eq!(run.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.contains("raw_ir_helper.ll"), "stderr: {stderr}");
    assert!(stderr.contains("paired"), "stderr: {stderr}");
}

#[test]
fn include_dir_resolves_an_input_named_without_its_full_path() {
    let output_path =
        std::env::temp_dir().join(format!("naturalc-include-dir-{}", std::process::id()));

    let run = Command::new(env!("CARGO_BIN_EXE_naturalc"))
        .arg("multi_module_app.nir")
        .arg("multi_module_helper.nir")
        .arg("-I")
        .arg("tests/fixtures")
        .arg("-o")
        .arg(&output_path)
        .output()
        .expect("naturalc binary should run");
    assert!(
        run.status.success(),
        "compile should succeed: {:?}",
        String::from_utf8_lossy(&run.stderr)
    );

    let program_run = Command::new(&output_path)
        .output()
        .expect("binary should run");
    let _ = std::fs::remove_file(&output_path);

    assert_eq!(String::from_utf8_lossy(&program_run.stdout), "42\n");
    assert_eq!(program_run.status.code(), Some(0));
}

#[test]
fn missing_main_produces_a_clear_compile_error_not_clang_gibberish() {
    let output_path =
        std::env::temp_dir().join(format!("naturalc-missing-main-{}", std::process::id()));

    let run = Command::new(env!("CARGO_BIN_EXE_naturalc"))
        .arg("tests/fixtures/malformed_missing_main.nir")
        .arg("-o")
        .arg(&output_path)
        .output()
        .expect("naturalc binary should run");

    let _ = std::fs::remove_file(&output_path);

    assert!(!run.status.success());
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        stderr.contains("main"),
        "stderr should mention the missing `main` function: {stderr}"
    );
    assert!(
        !stderr.to_lowercase().contains("undefined symbol"),
        "should surface our own message, not a raw clang/linker error: {stderr}"
    );
}

#[test]
fn a_long_loop_with_a_let_and_an_index_does_not_grow_the_stack() {
    let Some((stdout, code)) = compile_and_run("loop_stack.nir") else {
        return;
    };
    assert_eq!(stdout, "1999999\n");
    assert_eq!(code, 0);
}

#[test]
fn a_return_before_a_later_defer_lowers_and_skips_it() {
    let Some((stdout, code)) = compile_and_run("early_return_before_defer.nir") else {
        return;
    };
    assert_eq!(stdout, "early\n");
    assert_eq!(code, 0);
}

#[test]
fn a_let_in_one_branch_is_readable_after_the_join() {
    let Some((stdout, code)) = compile_and_run("let_in_branch.nir") else {
        return;
    };
    assert_eq!(stdout, "7\n");
    assert_eq!(code, 0);
}

#[test]
fn a_str_let_the_taken_path_skipped_reads_as_empty() {
    let Some((stdout, code)) = compile_and_run("let_skipped_str_is_empty.nir") else {
        return;
    };
    assert_eq!(stdout, "[]\n");
    assert_eq!(code, 0);
}

#[test]
fn labels_spelled_like_registers_or_main_params_compile() {
    let Some((stdout, _stderr, code)) =
        compile_and_run_with_args("label_like_register.nir", &["41"])
    else {
        return;
    };
    assert_eq!(stdout, "42\n");
    assert_eq!(code, 0);
}

#[test]
fn division_by_zero_and_min_over_minus_one_trap() {
    for fixture in [
        "div_by_zero_traps.nir",
        "rem_by_zero_traps.nir",
        "div_min_by_minus_one_traps.nir",
        "byte_rem_min_by_minus_one_traps.nir",
    ] {
        let Some(binary) = compile_fixture(fixture) else {
            return;
        };
        let run = Command::new(&binary).output().expect("binary should run");
        let _ = std::fs::remove_file(&binary);
        assert_eq!(run.status.code(), None, "{fixture} should abort");
    }
}

#[test]
fn division_with_safe_divisors_still_computes() {
    let Some((stdout, code)) = compile_and_run("div_edge_cases_that_do_not_trap.nir") else {
        return;
    };
    assert_eq!(stdout, "-3\n-1\n-7\n0\n3\n0\n");
    assert_eq!(code, 0);
}

#[test]
fn and_or_skip_the_right_operand_once_the_left_decides() {
    let Some((stdout, code)) = compile_and_run("and_or_short_circuit.nir") else {
        return;
    };
    assert_eq!(
        stdout,
        "falsetruefalsefalsefalsefalsetruetruefalsetruetruetruetruetrue"
    );
    assert_eq!(code, 0);
}

#[test]
fn f64_ne_is_true_for_nan_and_int_casts_saturate() {
    let Some((stdout, code)) = compile_and_run("float_ne_and_saturating_casts.nir") else {
        return;
    };
    assert_eq!(
        stdout,
        "true false false true \
         0\n9223372036854775807\n-9223372036854775808\n-7\n\
         0\n127\n-128\n65\n"
    );
    assert_eq!(code, 0);
}

#[test]
fn functions_and_externs_sharing_runtime_symbol_names_compile() {
    let Some((stdout, code)) = compile_and_run("runtime_symbol_names.nir") else {
        return;
    };
    // printf's output is buffered and flushes at exit; `print` writes directly.
    assert_eq!(stdout, "1\n4\n5\n2\n3\n6\n");
    assert_eq!(code, 0);
}

#[cfg(unix)]
#[test]
fn freed_box_checks_still_abort_when_optimized() {
    use std::os::unix::process::ExitStatusExt;
    if !clang_available() {
        return;
    }
    for fixture in ["box_double_free_traps", "box_free_then_unbox_traps"] {
        let json = std::fs::read_to_string(format!("tests/fixtures/{fixture}.nir")).unwrap();
        let module = hir::parse_module(&json).unwrap();
        let mut irs = vec![lower::lower_module(&module).unwrap()];
        for (import, lib) in [("print", "io"), ("int_to_str", "string")] {
            if module.imports.iter().any(|i| i.name == import) {
                irs.push(lower_std_lib(lib));
            }
        }
        let ir_refs: Vec<&str> = irs.iter().map(String::as_str).collect();
        let binary =
            std::env::temp_dir().join(format!("naturalc-o2-{fixture}-{}", std::process::id()));
        link::link_modules_with_opt(&ir_refs, &binary, 2, &[], &[]).unwrap();
        let run = Command::new(&binary).output().unwrap();
        let _ = std::fs::remove_file(&binary);
        assert_eq!(run.status.signal(), Some(6), "{fixture} should abort()");
    }
}

#[test]
fn a_return_value_is_evaluated_before_the_defers_run() {
    // `return unbox(p) + 1` with `defer dealloc(p)` must not read freed memory.
    let Some((stdout, code)) = compile_and_run("return_value_before_defer.nir") else {
        return;
    };
    assert_eq!(stdout, "42\n");
    assert_eq!(code, 0);
}

#[test]
fn an_array_of_padded_adts_fits_inside_another_adt_and_a_box() {
    let Some((stdout, code)) = compile_and_run("nested_adt_layout.nir") else {
        return;
    };
    assert_eq!(stdout, "-1\ntruefalsetrue-1\ntruefalsetrue");
    assert_eq!(code, 0);
}

#[test]
fn elements_of_arrays_are_read_in_place_through_nesting_adts_and_boxes() {
    let Some((stdout, code)) = compile_and_run("index_in_place.nir") else {
        return;
    };
    assert_eq!(stdout, "6\n3\n4\n90\n5\n15\n31\n0\n23\n");
    assert_eq!(code, 0);
}

#[test]
fn a_nested_index_is_bounds_checked_at_each_level() {
    // `a[0][3]` of a [2 x [3 x i64]] is inside the object but outside the row.
    let Some(binary) = compile_fixture("index_nested_out_of_bounds.nir") else {
        return;
    };
    let run = Command::new(&binary).output().expect("binary should run");
    let _ = std::fs::remove_file(&binary);
    assert_eq!(run.status.code(), None, "should abort");
}

#[test]
fn array_literals_and_aggregate_copies_keep_value_semantics() {
    let Some((stdout, code)) = compile_and_run("array_literals.nir") else {
        return;
    };
    assert_eq!(
        stdout,
        "2\n1\n2\n4\n3\n7\n6\n-1\n4\ny\n10\n-128\ntrue\n2\n2\n2\n0\n"
    );
    assert_eq!(code, 0);
}

#[test]
fn small_fields_nested_in_adts_arrays_and_boxes_read_back_intact() {
    let Some((stdout, code)) = compile_and_run("adt_layout_roundtrip.nir") else {
        return;
    };
    assert_eq!(
        stdout,
        "truefalsefalsefalse1\ntrue2\ntruefalsefalsefalse11\ntrue12\ntruefalsetruefalsetruetrue1000000007\n-1\n0\ntruefalsetruefalse2\ntrue3\ntruefalsetruefalse12\ntrue13\ntruefalsetruefalsetruetrue2000000014\n-2\n0\ntruefalsefalsefalse1\ntrue2\ntruefalsefalsefalse11\ntrue12\ntruefalsetruefalsetruetrue1000000007\n-1\n0\ntruefalsetruefalse2\ntrue3\ntruefalsetruefalse12\ntrue13\ntruefalsetruefalsetruetrue2000000014\n-2\n0\n123456789\n"
    );
    assert_eq!(code, 0);
}

#[test]
fn box_sizes_match_llvms_layout_of_every_adt() {
    if !clang_available() {
        return;
    }
    // Bytes per ADT: a 4-byte tag, then the largest variant's packed fields
    // rounded up to 4. LLVM must agree (array strides are its layout), and
    // `box` must allocate that plus its 8-byte header.
    let sizes = [
        ("Flag", 8),
        ("Trio", 8),
        ("Five", 12),
        ("Nothing", 4),
        ("Num", 16),
        ("Mix", 40),
        ("Deep", 120),
    ];
    let json = std::fs::read_to_string("tests/fixtures/adt_layout_sizes.nir").unwrap();
    let module = hir::parse_module(&json).unwrap();
    let mut ir = lower::lower_module(&module).unwrap();
    let mut main = String::from("define i32 @main() {\n  %n0 = add i32 0, 0\n");
    for (i, (name, bytes)) in sizes.iter().enumerate() {
        let body = ir.split("define ").find(|f| {
            f.split('(')
                .next()
                .unwrap()
                .ends_with(&format!("@fn.box_{name}"))
        });
        let malloc = format!("call ptr @malloc(i64 {})", bytes + 8);
        assert!(body.unwrap().contains(&malloc), "{name}: {body:?}");
        main.push_str(&format!(
            "  %bad{i} = icmp ne i64 ptrtoint (ptr getelementptr (%adt.{name}, ptr null, i32 1) to i64), {bytes}\n  \
             %z{i} = zext i1 %bad{i} to i32\n  %n{} = add i32 %n{i}, %z{i}\n",
            i + 1
        ));
    }
    main.push_str(&format!("  ret i32 %n{}\n}}\n", sizes.len()));
    ir.push_str(&main);
    let binary = std::env::temp_dir().join(format!("naturalc-adt-sizes-{}", std::process::id()));
    link::link_modules(&[&ir], &binary).unwrap();
    let run = Command::new(&binary).output().unwrap();
    let _ = std::fs::remove_file(&binary);
    assert_eq!(run.status.code(), Some(0), "number of mismatched ADT sizes");
}

#[test]
fn concat_frees_its_temporaries_without_touching_live_or_literal_strings() {
    let Some((stdout, code)) = compile_and_run("concat_temporaries.nir") else {
        return;
    };
    assert_eq!(stdout, "ababab\nlitab1ab\n2ababab\n3ab\n\nabababablit");
    assert_eq!(code, 0);
}
