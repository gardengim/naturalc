use naturalc::hir::{self, FunctionSignature, HirError, Import, Module, ModuleSkeleton, Ty};

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("tests/fixtures/{name}")).expect("fixture should exist")
}

fn fixture_module(name: &str) -> Module {
    hir::parse_module(&fixture(name)).unwrap_or_else(|e| panic!("{name} should parse: {e}"))
}

#[test]
fn well_formed_hello_world_fixture_parses_and_validates() {
    let json = fixture("hello_world.json");
    let module = hir::parse_module(&json).expect("hello_world fixture should parse and validate");

    assert_eq!(module.name, "main");
    assert_eq!(module.functions.len(), 1);
    assert_eq!(module.functions[0].name, "main");
}

#[test]
fn unknown_field_is_rejected_with_a_parse_error() {
    let json = fixture("malformed_unknown_field.json");
    let err = hir::parse_module(&json).expect_err("unknown field should fail to parse");

    assert!(matches!(err, HirError::Parse(_)));
    assert!(err.to_string().contains("unknown field"));
}

#[test]
fn missing_ty_is_rejected_with_a_parse_error() {
    let json = fixture("malformed_missing_ty.json");
    let err = hir::parse_module(&json).expect_err("missing ty should fail to parse");

    assert!(matches!(err, HirError::Parse(_)));
    assert!(err.to_string().contains("ty"));
}

#[test]
fn bad_arity_is_rejected_with_a_semantic_error() {
    let json = fixture("malformed_bad_arity.json");
    let err = hir::parse_module(&json).expect_err("bad arity should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("expects 1 argument"));
}

#[test]
fn use_of_an_owned_value_after_a_second_let_read_is_a_semantic_error() {
    let json = fixture("malformed_owned_use_after_move_let.json");
    let err = hir::parse_module(&json).expect_err("reading a moved-from owned value should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("use of already-moved value `p`"));
}

#[test]
fn use_of_an_owned_value_after_a_second_assign_read_is_a_semantic_error() {
    let json = fixture("malformed_owned_use_after_move_assign.json");
    let err = hir::parse_module(&json).expect_err("reading a moved-from owned value should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("use of already-moved value `p`"));
}

#[test]
fn use_of_an_owned_value_after_a_second_call_argument_read_is_a_semantic_error() {
    let json = fixture("malformed_owned_use_after_move_call_arg.json");
    let err = hir::parse_module(&json).expect_err("a second free() on the same owned value should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("use of already-moved value `p`"));
}

#[test]
fn use_of_an_owned_value_after_a_second_return_read_is_a_semantic_error() {
    let json = fixture("malformed_owned_use_after_move_return.json");
    let err = hir::parse_module(&json).expect_err("returning a moved-from owned value should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("use of already-moved value `p`"));
}

#[test]
fn use_of_an_owned_value_twice_inside_an_array_lit_is_a_semantic_error() {
    let json = fixture("malformed_owned_use_after_move_array_lit.json");
    let err = hir::parse_module(&json).expect_err("using an owned value twice in one array_lit should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("use of already-moved value `p`"));
}

#[test]
fn a_raw_box_value_has_no_move_restriction() {
    let json = fixture("box_raw_has_no_move_restriction.json");
    hir::parse_module(&json).expect("a raw box value should be freely reusable, no move-check");
}

#[test]
fn defer_with_a_non_unit_call_is_a_semantic_error() {
    let json = fixture("malformed_defer_non_unit_call.json");
    let err = hir::parse_module(&json).expect_err("deferring an i64-returning call should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("defer must be a call to a function that returns unit"));
}

#[test]
fn deferring_exit_is_a_semantic_error() {
    let json = fixture("malformed_defer_exit.json");
    let err = hir::parse_module(&json).expect_err("deferring exit() should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("cannot be deferred"));
}

#[test]
fn defer_free_then_manual_free_on_the_same_owned_value_is_a_semantic_error() {
    let json = fixture("malformed_defer_free_then_manual_free.json");
    let err = hir::parse_module(&json)
        .expect_err("a manual free() after `defer free(x)` should fail the existing move-check, no new logic needed");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("use of already-moved value `p`"));
}

#[test]
fn freeing_a_non_box_argument_is_a_semantic_error() {
    let json = fixture("malformed_free_non_box.json");
    let err = hir::parse_module(&json).expect_err("freeing an i64 should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("does not support arguments of type"));
}

#[test]
fn free_with_wrong_arity_is_a_semantic_error() {
    let json = fixture("malformed_free_wrong_arity.json");
    let err = hir::parse_module(&json).expect_err("free() with no arguments should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("expects 1 argument"));
}

#[test]
fn a_non_call_expression_statement_is_a_semantic_error() {
    let json = fixture("malformed_void_call_non_call_statement.json");
    let err = hir::parse_module(&json).expect_err("bare non-call statement should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("expression statement must be a call to a function that returns unit"));
}

#[test]
fn a_call_statement_discarding_a_non_unit_return_value_is_a_semantic_error() {
    let json = fixture("malformed_void_call_discards_return_value.json");
    let err =
        hir::parse_module(&json).expect_err("discarding an i64 return value as a statement should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("expression statement must be a call to a function that returns unit"));
}

#[test]
fn unresolved_name_is_rejected_with_a_semantic_error() {
    let json = fixture("malformed_unresolved_name.json");
    let err = hir::parse_module(&json).expect_err("unresolved call target should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("unresolved function"));
}

#[test]
fn binary_operand_type_mismatch_is_rejected_with_a_semantic_error() {
    let json = fixture("malformed_type_mismatch.json");
    let err = hir::parse_module(&json).expect_err("i64 + f64 should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("mismatched types"));
}

#[test]
fn goto_loop_fixture_parses_and_validates() {
    let module = fixture_module("goto_loop.json");
    assert_eq!(module.functions[0].name, "main");
}

#[test]
fn duplicate_label_is_rejected_with_a_semantic_error() {
    let json = fixture("malformed_label_duplicate.json");
    let err = hir::parse_module(&json).expect_err("duplicate label should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("duplicate label"));
}

#[test]
fn jump_to_an_unresolved_label_is_a_semantic_error() {
    let json = fixture("malformed_jump_target_unresolved.json");
    let err = hir::parse_module(&json).expect_err("jump to an unknown label should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("unresolved label"));
}

#[test]
fn cond_jump_to_an_unresolved_label_is_a_semantic_error() {
    let json = fixture("malformed_condjump_target_unresolved.json");
    let err =
        hir::parse_module(&json).expect_err("cond_jump to an unknown label should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("is not a label"));
}

#[test]
fn cond_jump_with_a_non_bool_condition_is_a_semantic_error() {
    let json = fixture("malformed_condjump_cond_not_bool.json");
    let err = hir::parse_module(&json).expect_err("cond_jump on an i64 condition should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("cond_jump condition must be bool"));
}

#[test]
fn a_function_body_not_ending_in_a_terminator_is_a_semantic_error() {
    let json = fixture("malformed_terminator_missing.json");
    let err = hir::parse_module(&json).expect_err("a body ending in `let` should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("must end in return, jump, cond_jump"));
}

#[test]
fn dead_code_immediately_after_a_jump_is_a_semantic_error() {
    let json = fixture("malformed_dead_code_after_jump.json");
    let err =
        hir::parse_module(&json).expect_err("a statement right after a jump, with no label, should fail");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("unreachable statement"));
}

#[test]
fn string_ops_fixture_parses_and_validates() {
    let json = fixture("string_ops.json");
    let module = hir::parse_module(&json).expect("string_ops fixture should parse and validate");

    assert_eq!(module.name, "main");
}

#[test]
fn string_eq_fixture_parses_and_validates() {
    let json = fixture("string_eq.json");
    let module = hir::parse_module(&json).expect("string_eq fixture should parse and validate");

    assert_eq!(module.name, "main");
}

#[test]
fn exit_intrinsic_fixture_parses_and_validates() {
    let json = fixture("exit_intrinsic.json");
    let module = hir::parse_module(&json).expect("exit_intrinsic fixture should parse and validate");

    assert_eq!(module.name, "main");
}

#[test]
fn exit_inside_if_fixture_parses_and_validates() {
    let json = fixture("exit_inside_if.json");
    let module = hir::parse_module(&json).expect("exit_inside_if fixture should parse and validate");

    assert_eq!(module.name, "main");
}

#[test]
fn exit_with_wrong_arity_is_a_semantic_error() {
    let json = fixture("exit_intrinsic.json").replace(
        r#""args": [ { "kind": "int_lit", "value": 2, "ty": "i64" } ]"#,
        r#""args": []"#,
    );
    let err = hir::parse_module(&json).expect_err("exit() with 0 args should be a semantic error");
    let HirError::Semantic(message) = err else {
        panic!("expected a semantic error, got {err:?}");
    };
    assert!(message.contains("exit"), "message should name `exit`: {message}");
    assert!(!message.contains("unresolved"), "should be an arity error, not \"unresolved function\": {message}");
}

#[test]
fn main_cli_args_fixture_parses_and_validates() {
    let json = fixture("main_cli_args.json");
    let module = hir::parse_module(&json).expect("main_cli_args fixture should parse and validate");

    assert_eq!(module.name, "main");
}

#[test]
fn main_with_a_bool_param_is_a_semantic_error() {
    let json = r#"{
        "name": "main",
        "exports": [],
        "imports": [],
        "functions": [
            {
                "name": "main",
                "params": [ { "name": "flag", "ty": "bool" } ],
                "ret_ty": "i64",
                "body": [ { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } } ]
            }
        ]
    }"#;
    let err = hir::parse_module(json).expect_err("main with a bool param should be a semantic error");
    let HirError::Semantic(message) = err else {
        panic!("expected a semantic error, got {err:?}");
    };
    assert!(message.contains("main"), "message should name `main`: {message}");
}

#[test]
fn calculator_fixture_parses_and_validates() {
    let json = fixture("calculator.json");
    let module = hir::parse_module(&json).expect("calculator fixture should parse and validate");

    assert_eq!(module.name, "main");
}

#[test]
fn exit_with_non_i64_argument_is_a_semantic_error() {
    let json = fixture("exit_intrinsic.json").replace(
        r#"{ "kind": "int_lit", "value": 2, "ty": "i64" }"#,
        r#"{ "kind": "str_lit", "value": "2", "ty": "str" }"#,
    );
    let err = hir::parse_module(&json).expect_err("exit(str) should be a semantic error");
    let HirError::Semantic(message) = err else {
        panic!("expected a semantic error, got {err:?}");
    };
    assert!(message.contains("exit"), "message should name `exit`: {message}");
    assert!(!message.contains("unresolved"), "should be a type error, not \"unresolved function\": {message}");
}

#[test]
fn concat_outside_a_print_argument_is_rejected_with_a_semantic_error() {
    let json = fixture("malformed_concat_outside_print.json");
    let err = hir::parse_module(&json).expect_err("concat in a let value should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("concat"));
    assert!(err.to_string().contains("print"));
}

#[test]
fn to_str_outside_a_print_argument_is_rejected_with_a_semantic_error() {
    let json = fixture("malformed_to_str_outside_print.json");
    let err = hir::parse_module(&json).expect_err("to_str in a let value should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("to_str"));
    assert!(err.to_string().contains("print"));
}

#[test]
fn concat_with_non_str_operands_is_rejected_with_a_semantic_error() {
    let json = fixture("malformed_concat_non_str_operands.json");
    let err = hir::parse_module(&json).expect_err("concat(i64, i64) should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("concat"));
    assert!(err.to_string().contains("str operands"));
}

#[test]
fn arrays_fixture_parses_and_validates() {
    let json = fixture("arrays.json");
    let module = hir::parse_module(&json).expect("arrays fixture should parse and validate");

    assert_eq!(module.name, "main");
}

#[test]
fn array_literal_with_wrong_element_count_is_a_semantic_error() {
    let json = fixture("malformed_array_wrong_element_count.json");
    let err = hir::parse_module(&json).expect_err("2 elements for a len-3 array should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("element"));
}

#[test]
fn array_literal_with_mismatched_element_type_is_a_semantic_error() {
    let json = fixture("malformed_array_element_type_mismatch.json");
    let err = hir::parse_module(&json).expect_err("an f64 element in an i64 array should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("array element"));
}

#[test]
fn indexing_with_a_non_i64_index_is_a_semantic_error() {
    let json = fixture("malformed_array_non_i64_index.json");
    let err = hir::parse_module(&json).expect_err("a bool index should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("index must be i64"));
}

#[test]
fn indexing_a_non_array_value_is_a_semantic_error() {
    let json = fixture("malformed_array_index_non_array.json");
    let err = hir::parse_module(&json).expect_err("indexing an i64 should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("expected an array"));
}

#[test]
fn a_literal_out_of_range_index_is_a_semantic_error() {
    let json = fixture("malformed_array_index_out_of_range.json");
    let err = hir::parse_module(&json).expect_err("index 5 into a len-2 array should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("out of range"));
}

#[test]
fn structs_fixture_parses_and_validates() {
    let json = fixture("structs.json");
    let module = hir::parse_module(&json).expect("structs fixture should parse and validate");

    assert_eq!(module.name, "main");
}

#[test]
fn adt_shapes_fixture_parses_and_validates() {
    let json = fixture("adt_shapes.json");
    let module = hir::parse_module(&json).expect("adt_shapes fixture should parse and validate");

    assert_eq!(module.adts[0].variants.len(), 2);
}

#[test]
fn linked_list_fixture_parses_and_validates() {
    let json = fixture("linked_list.json");
    hir::parse_module(&json).expect("linked_list fixture should parse and validate");
}

#[test]
fn owned_linked_list_fixture_parses_and_validates() {
    let json = fixture("owned_linked_list.json");
    hir::parse_module(&json).expect("owned_linked_list fixture should parse and validate");
}

#[test]
fn modules_without_adts_field_still_parse() {
    // "adts" is `#[serde(default)]` -- every pre-Task-29 fixture (which has
    // no "adts" key at all) must still parse unchanged.
    let json = fixture("hello_world.json");
    hir::parse_module(&json).expect("a fixture with no \"adts\" key should still parse");
}

#[test]
fn adt_field_with_unresolved_type_name_is_a_semantic_error() {
    let json = fixture("malformed_adt_unresolved_ty.json");
    let err = hir::parse_module(&json).expect_err("an unknown ADT name should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("unresolved ADT type"));
    assert!(err.to_string().contains("Ghost"));
}

#[test]
fn adt_literal_missing_a_field_is_a_semantic_error() {
    let json = fixture("malformed_adt_missing_field.json");
    let err = hir::parse_module(&json).expect_err("an ADT literal missing a field should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("missing field"));
    assert!(err.to_string().contains("y"));
}

#[test]
fn adt_literal_with_an_extra_field_is_a_semantic_error() {
    let json = fixture("malformed_adt_extra_field.json");
    let err = hir::parse_module(&json).expect_err("an ADT literal with an unknown field should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("extra field"));
    assert!(err.to_string().contains("z"));
}

#[test]
fn adt_literal_with_a_mistyped_field_is_a_semantic_error() {
    let json = fixture("malformed_adt_mistyped_field.json");
    let err = hir::parse_module(&json).expect_err("an f64 value for an i64 field should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("field `x`"));
}

#[test]
fn accessing_an_unknown_field_is_a_semantic_error() {
    let json = fixture("malformed_adt_unknown_field_access.json");
    let err = hir::parse_module(&json).expect_err("accessing a nonexistent field should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("unknown field access"));
    assert!(err.to_string().contains("z"));
}

#[test]
fn a_directly_self_referential_adt_is_a_semantic_error() {
    let json = fixture("malformed_adt_direct_self_reference.json");
    let err = hir::parse_module(&json).expect_err("Node { next: Node } (unboxed) should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("self-referential"));
    assert!(err.to_string().contains("Node"));
}

#[test]
fn a_transitively_self_referential_adt_is_a_semantic_error() {
    let json = fixture("malformed_adt_transitive_self_reference.json");
    let err = hir::parse_module(&json).expect_err("A -> B -> A should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("self-referential"));
}

#[test]
fn a_self_reference_through_box_is_legal() {
    // The whole point of `Ty::Box`: `Cons(i64, Box<List>)` must validate
    // where an unboxed `Cons(i64, List)` (the two tests above) is rejected.
    let json = fixture("adt_recursive_via_box.json");
    hir::parse_module(&json).expect("a recursive ADT via box should parse and validate");
}

#[test]
fn assign_to_undeclared_variable_is_rejected_with_a_semantic_error() {
    let json = fixture("malformed_assign_undeclared.json");
    let err = hir::parse_module(&json).expect_err("assign to undeclared variable should fail");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("undeclared variable"));
}

#[test]
fn let_type_mismatch_is_rejected_with_a_semantic_error() {
    let json = fixture("malformed_let_type_mismatch.json");
    let err = hir::parse_module(&json).expect_err("let with mismatched initializer should fail");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("initializer has type"));
}

#[test]
fn arithmetic_fixture_parses_and_validates() {
    let json = fixture("arithmetic.json");
    hir::parse_module(&json).expect("arithmetic fixture should parse and validate");
}

#[test]
fn div_mod_fixture_parses_and_validates() {
    let json = fixture("div_mod.json");
    hir::parse_module(&json).expect("div_mod fixture should parse and validate");
}

#[test]
fn unary_ops_fixture_parses_and_validates() {
    let json = fixture("unary_ops.json");
    hir::parse_module(&json).expect("unary_ops fixture should parse and validate");
}

#[test]
fn extern_math_fixture_parses_and_validates() {
    let json = fixture("extern_math.json");
    hir::parse_module(&json).expect("extern_math fixture should parse and validate");
}

#[test]
fn lib_std_math_validates_on_its_own() {
    // Not under tests/fixtures/ -- this is the real shipped library
    // (SPEC.md "Native Primitives, Part 1"), validated the same way any
    // standalone module is: hir::validate has no "must have a main"
    // requirement (that's a pipeline/cross-module linkage concern), so a
    // library with no main function validates cleanly on its own.
    let json = std::fs::read_to_string("lib/std/math.json").expect("lib/std/math.json should exist");
    let module = hir::parse_module(&json).expect("lib/std/math.json should parse and validate");

    assert_eq!(module.name, "math");
    for name in [
        "sqrt_f64", "abs_f64", "abs_i64", "pow_f64", "fmin_f64", "min_i64", "fmax_f64", "max_i64", "floor_f64",
        "ceil_f64",
    ] {
        assert!(
            module.exports.contains(&name.to_string()),
            "math library should export `{name}`"
        );
    }
}

#[test]
fn extern_with_wrong_arity_is_a_semantic_error() {
    let json = fixture("malformed_extern_wrong_arity.json");
    let err = hir::parse_module(&json).expect_err("extern call with 0 args against a 1-param_tys signature should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("extern call expects 1 argument"));
}

#[test]
fn extern_argument_type_mismatch_is_a_semantic_error() {
    let json = fixture("malformed_extern_arg_type_mismatch.json");
    let err = hir::parse_module(&json).expect_err("an i64 argument against an f64 param_tys entry should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("extern call argument 1 has type"));
}

#[test]
fn extern_with_an_array_param_type_is_a_semantic_error() {
    let json = fixture("malformed_extern_unrepresentable_param.json");
    let err = hir::parse_module(&json)
        .expect_err("an array param_tys entry is not representable across the extern boundary");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("not representable across the extern boundary"));
}

#[test]
fn neg_on_a_bool_operand_is_a_semantic_error() {
    let json = fixture("malformed_neg_on_bool.json");
    let err = hir::parse_module(&json).expect_err("neg on a bool operand should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("requires a numeric operand"));
}

#[test]
fn not_on_a_non_bool_operand_is_a_semantic_error() {
    let json = fixture("malformed_not_on_i64.json");
    let err = hir::parse_module(&json).expect_err("not on an i64 operand should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("requires a bool operand"));
}

#[test]
fn float_arithmetic_fixture_parses_and_validates() {
    let json = fixture("float_arithmetic.json");
    hir::parse_module(&json).expect("float_arithmetic fixture should parse and validate");
}

#[test]
fn fizzbuzz_fixture_parses_and_validates() {
    let json = fixture("fizzbuzz.json");
    hir::parse_module(&json).expect("fizzbuzz fixture should parse and validate");
}

#[test]
fn return_in_nested_goto_fixture_parses_and_validates() {
    let json = fixture("return_in_nested_goto.json");
    hir::parse_module(&json).expect("return_in_nested_goto fixture should parse and validate");
}

#[test]
fn fibonacci_fixture_parses_and_validates() {
    let json = fixture("fibonacci.json");
    hir::parse_module(&json).expect("fibonacci fixture should parse and validate");
}

#[test]
fn call_with_wrong_argument_type_is_rejected_naming_the_function() {
    let json = fixture("malformed_call_wrong_arg_type.json");
    let err = hir::parse_module(&json).expect_err("f64 argument to an i64 param should fail");

    assert!(matches!(err, HirError::Semantic(_)));
    let message = err.to_string();
    assert!(message.contains("fib"), "error should name the function: {message}");
    assert!(message.contains("argument"));
}

#[test]
fn module_without_main_still_validates_semantically() {
    // hir::validate has no opinion on whether a module is meant to produce
    // an executable -- "main required" is enforced by the CLI's dev path
    // (main.rs), not here, so library-style modules can validate cleanly.
    let json = fixture("malformed_missing_main.json");
    hir::parse_module(&json).expect("a module with no `main` should still validate");
}

#[test]
fn kitchen_sink_fixture_using_every_v1_node_kind_parses_and_validates() {
    let json = fixture("kitchen_sink.json");
    hir::parse_module(&json).expect("kitchen_sink fixture should parse and validate");
}

#[test]
fn void_call_statement_fixture_parses_and_validates() {
    let app = fixture_module("void_call_app.json");
    let helper = fixture_module("void_call_helper.json");
    hir::validate_linkage(&[app, helper]).expect("imported unit-returning call should link");
}

#[test]
fn two_module_program_resolves_import_export_linkage() {
    let app = fixture_module("multi_module_app.json");
    let helper = fixture_module("multi_module_helper.json");
    hir::validate_linkage(&[app, helper]).expect("matching import/export should link");
}

#[test]
fn import_with_no_matching_export_is_a_linkage_error() {
    // app.json alone, with no helper module supplying `add_one`.
    let app = fixture_module("multi_module_app.json");
    let err = hir::validate_linkage(&[app]).expect_err("unresolved import should fail linkage");

    assert!(matches!(err, HirError::Semantic(_)));
    let message = err.to_string();
    assert!(message.contains("add_one"));
    assert!(message.contains("no module exports"));
}

#[test]
fn duplicate_export_across_modules_is_a_linkage_error() {
    let helper = fixture_module("multi_module_helper.json");
    let helper2 = fixture_module("multi_module_duplicate_export.json");
    let err =
        hir::validate_linkage(&[helper, helper2]).expect_err("duplicate export should fail linkage");

    assert!(matches!(err, HirError::Semantic(_)));
    let message = err.to_string();
    assert!(message.contains("duplicate export"));
    assert!(message.contains("add_one"));
}

#[test]
fn mismatched_import_signature_is_a_linkage_error() {
    let helper = fixture_module("multi_module_helper.json");
    let app_bad = fixture_module("multi_module_mismatched_import.json");
    let err = hir::validate_linkage(&[app_bad, helper])
        .expect_err("f64 import of an i64-typed export should fail linkage");

    assert!(matches!(err, HirError::Semantic(_)));
    let message = err.to_string();
    assert!(message.contains("add_one"));
    assert!(message.contains("F64") || message.contains("f64"));
}

#[test]
fn all_four_malformed_fixtures_produce_distinct_error_messages() {
    let names = [
        "malformed_unknown_field.json",
        "malformed_missing_ty.json",
        "malformed_bad_arity.json",
        "malformed_unresolved_name.json",
    ];
    let messages: Vec<String> = names
        .iter()
        .map(|name| hir::parse_module(&fixture(name)).unwrap_err().to_string())
        .collect();

    for i in 0..messages.len() {
        for j in (i + 1)..messages.len() {
            assert_ne!(messages[i], messages[j], "errors for {} and {} were identical", names[i], names[j]);
        }
    }
}

fn add_one_skeleton() -> ModuleSkeleton {
    ModuleSkeleton {
        name: "helper".to_string(),
        exports: vec!["add_one".to_string()],
        imports: vec![],
        adts: vec![],
        functions: vec![FunctionSignature {
            name: "add_one".to_string(),
            params: vec![naturalc::hir::Param { name: "n".to_string(), ty: Ty::I64 }],
            ret_ty: Ty::I64,
        }],
    }
}

fn app_skeleton_importing_add_one() -> ModuleSkeleton {
    ModuleSkeleton {
        name: "app".to_string(),
        exports: vec![],
        imports: vec![Import { name: "add_one".to_string(), params: vec![Ty::I64], ret_ty: Ty::I64 }],
        adts: vec![],
        functions: vec![FunctionSignature { name: "main".to_string(), params: vec![], ret_ty: Ty::I64 }],
    }
}

#[test]
fn well_formed_skeletons_resolve_import_export_linkage() {
    hir::validate_skeleton_linkage(&[app_skeleton_importing_add_one(), add_one_skeleton()])
        .expect("matching import/export should link at the skeleton stage");
}

#[test]
fn duplicate_export_across_skeletons_is_a_linkage_error() {
    let mut second_exporter = add_one_skeleton();
    second_exporter.name = "helper2".to_string();

    let err = hir::validate_skeleton_linkage(&[add_one_skeleton(), second_exporter])
        .expect_err("duplicate export across skeletons should fail linkage");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("duplicate export"));
}

#[test]
fn mismatched_import_signature_across_skeletons_is_a_linkage_error() {
    let mut mismatched_importer = app_skeleton_importing_add_one();
    mismatched_importer.imports[0].params = vec![Ty::F64];

    let err = hir::validate_skeleton_linkage(&[mismatched_importer, add_one_skeleton()])
        .expect_err("mismatched import signature across skeletons should fail linkage");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("imports `add_one`"));
}
