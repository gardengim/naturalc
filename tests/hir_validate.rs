use naturalc::hir::{self, FunctionSignature, HirError, Import, Module, ModuleSkeleton, Ty};

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("tests/fixtures/{name}")).expect("fixture should exist")
}

fn fixture_module(name: &str) -> Module {
    hir::parse_module(&fixture(name)).unwrap_or_else(|e| panic!("{name} should parse: {e}"))
}

#[test]
fn well_formed_hello_world_fixture_parses_and_validates() {
    let json = fixture("hello_world.nir");
    let module = hir::parse_module(&json).expect("hello_world fixture should parse and validate");

    assert_eq!(module.name, "main");
    assert_eq!(module.functions.len(), 1);
    assert_eq!(module.functions[0].name, "main");
}

#[test]
fn unknown_field_is_rejected_with_a_parse_error() {
    let json = fixture("malformed_unknown_field.nir");
    let err = hir::parse_module(&json).expect_err("unknown field should fail to parse");

    assert!(matches!(err, HirError::Parse(_)));
    assert!(err.to_string().contains("unknown field"));
}

#[test]
fn missing_ty_is_rejected_with_a_parse_error() {
    let json = fixture("malformed_missing_ty.nir");
    let err = hir::parse_module(&json).expect_err("missing ty should fail to parse");

    assert!(matches!(err, HirError::Parse(_)));
    assert!(err.to_string().contains("ty"));
}

#[test]
fn bad_arity_is_rejected_with_a_semantic_error() {
    let json = fixture("malformed_bad_arity.nir");
    let err = hir::parse_module(&json).expect_err("bad arity should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("expects 1 argument"));
}

#[test]
fn use_of_an_owned_value_after_a_second_let_read_is_a_semantic_error() {
    let json = fixture("malformed_owned_use_after_move_let.nir");
    let err = hir::parse_module(&json)
        .expect_err("reading a moved-from owned value should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("use of already-moved value `p`"));
}

#[test]
fn use_of_an_owned_value_after_a_second_assign_read_is_a_semantic_error() {
    let json = fixture("malformed_owned_use_after_move_assign.nir");
    let err = hir::parse_module(&json)
        .expect_err("reading a moved-from owned value should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("use of already-moved value `p`"));
}

#[test]
fn use_of_an_owned_value_after_a_second_call_argument_read_is_a_semantic_error() {
    let json = fixture("malformed_owned_use_after_move_call_arg.nir");
    let err = hir::parse_module(&json)
        .expect_err("a second free() on the same owned value should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("use of already-moved value `p`"));
}

#[test]
fn use_of_an_owned_value_after_a_second_return_read_is_a_semantic_error() {
    let json = fixture("malformed_owned_use_after_move_return.nir");
    let err = hir::parse_module(&json)
        .expect_err("returning a moved-from owned value should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("use of already-moved value `p`"));
}

#[test]
fn use_of_an_owned_value_twice_inside_an_array_lit_is_a_semantic_error() {
    let json = fixture("malformed_owned_use_after_move_array_lit.nir");
    let err = hir::parse_module(&json)
        .expect_err("using an owned value twice in one array_lit should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("use of already-moved value `p`"));
}

#[test]
fn a_raw_box_value_has_no_move_restriction() {
    let json = fixture("box_raw_has_no_move_restriction.nir");
    hir::parse_module(&json).expect("a raw box value should be freely reusable, no move-check");
}

#[test]
fn defer_with_a_non_unit_call_is_a_semantic_error() {
    let json = fixture("malformed_defer_non_unit_call.nir");
    let err = hir::parse_module(&json)
        .expect_err("deferring an i64-returning call should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(
        err.to_string()
            .contains("defer must be a call to a function that returns unit")
    );
}

/// `exit` is no longer a compiler intrinsic (SPEC.md "Native Primitives,
/// Part 4a") -- it's an ordinary `std`-provided function now, so deferring
/// it is legal, same as deferring any other unit-typed call. This test
/// used to assert the opposite (the fixture is the same one, just renamed
/// -- the intrinsic-era "exit cannot be deferred" restriction no longer
/// exists to test).
#[test]
fn defer_of_std_provided_exit_is_legal() {
    let json = fixture("defer_of_std_provided_exit_is_legal.nir");
    hir::parse_module(&json).expect("deferring an ordinary imported exit() should validate");
}

#[test]
fn defer_free_then_manual_free_on_the_same_owned_value_is_a_semantic_error() {
    let json = fixture("malformed_defer_free_then_manual_free.nir");
    let err = hir::parse_module(&json)
        .expect_err("a manual free() after `defer free(x)` should fail the existing move-check, no new logic needed");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("use of already-moved value `p`"));
}

#[test]
fn freeing_a_non_box_argument_is_a_semantic_error() {
    let json = fixture("malformed_free_non_box.nir");
    let err = hir::parse_module(&json).expect_err("freeing an i64 should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(
        err.to_string()
            .contains("does not support arguments of type")
    );
}

/// `free` was renamed to `dealloc` for clarity (pairs with the future
/// `alloc` primitive) -- `dealloc` must be recognized as the
/// deallocation intrinsic, and a bare `free` call must no longer be,
/// falling through to ordinary (unresolved-name) call resolution instead.
#[test]
fn dealloc_is_the_deallocation_intrinsic_and_bare_free_is_an_ordinary_unresolved_call() {
    let module_calling = |callee: &str| {
        format!(
            r#"{{
                "name": "main",
                "functions": [
                    {{ "name": "main", "params": [], "ret_ty": "i64",
                       "body": [
                         {{ "kind": "let", "name": "p", "ty": {{ "box": "i64" }},
                            "value": {{ "kind": "box", "value": {{ "kind": "int_lit", "value": 1, "ty": "i64" }}, "ty": {{ "box": "i64" }} }} }},
                         {{ "kind": "expr", "expr": {{ "kind": "call", "callee": "{callee}",
                              "args": [ {{ "kind": "var", "name": "p", "ty": {{ "box": "i64" }} }} ], "ty": "unit" }} }},
                         {{ "kind": "return", "value": {{ "kind": "int_lit", "value": 0, "ty": "i64" }} }}
                       ] }}
                ]
            }}"#
        )
    };

    hir::parse_module(&module_calling("dealloc"))
        .expect("dealloc should be recognized as the deallocation intrinsic");

    let err = hir::parse_module(&module_calling("free"))
        .expect_err("a bare `free` call should no longer be recognized as an intrinsic");
    assert!(matches!(err, HirError::Semantic(_)));
    assert!(
        err.to_string().contains("free"),
        "error should name the unresolved call: {err}"
    );
}

#[test]
fn free_with_wrong_arity_is_a_semantic_error() {
    let json = fixture("malformed_free_wrong_arity.nir");
    let err =
        hir::parse_module(&json).expect_err("free() with no arguments should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("expects 1 argument"));
}

#[test]
fn a_non_call_expression_statement_is_a_semantic_error() {
    let json = fixture("malformed_void_call_non_call_statement.nir");
    let err = hir::parse_module(&json).expect_err("bare non-call statement should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(
        err.to_string()
            .contains("expression statement must be a call to a function that returns unit")
    );
}

#[test]
fn a_call_statement_discarding_a_non_unit_return_value_is_a_semantic_error() {
    let json = fixture("malformed_void_call_discards_return_value.nir");
    let err = hir::parse_module(&json)
        .expect_err("discarding an i64 return value as a statement should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(
        err.to_string()
            .contains("expression statement must be a call to a function that returns unit")
    );
}

#[test]
fn unresolved_name_is_rejected_with_a_semantic_error() {
    let json = fixture("malformed_unresolved_name.nir");
    let err = hir::parse_module(&json).expect_err("unresolved call target should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("unresolved function"));
}

#[test]
fn binary_operand_type_mismatch_is_rejected_with_a_semantic_error() {
    let json = fixture("malformed_type_mismatch.nir");
    let err = hir::parse_module(&json).expect_err("i64 + f64 should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("mismatched types"));
}

#[test]
fn goto_loop_fixture_parses_and_validates() {
    let module = fixture_module("goto_loop.nir");
    assert_eq!(module.functions[0].name, "main");
}

#[test]
fn duplicate_label_is_rejected_with_a_semantic_error() {
    let json = fixture("malformed_label_duplicate.nir");
    let err = hir::parse_module(&json).expect_err("duplicate label should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("duplicate label"));
}

#[test]
fn jump_to_an_unresolved_label_is_a_semantic_error() {
    let json = fixture("malformed_jump_target_unresolved.nir");
    let err =
        hir::parse_module(&json).expect_err("jump to an unknown label should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("unresolved label"));
}

#[test]
fn cond_jump_to_an_unresolved_label_is_a_semantic_error() {
    let json = fixture("malformed_condjump_target_unresolved.nir");
    let err =
        hir::parse_module(&json).expect_err("cond_jump to an unknown label should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("is not a label"));
}

#[test]
fn cond_jump_with_a_non_bool_condition_is_a_semantic_error() {
    let json = fixture("malformed_condjump_cond_not_bool.nir");
    let err =
        hir::parse_module(&json).expect_err("cond_jump on an i64 condition should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("cond_jump condition must be bool"));
}

#[test]
fn a_function_body_not_ending_in_a_terminator_is_a_semantic_error() {
    let json = fixture("malformed_terminator_missing.nir");
    let err = hir::parse_module(&json).expect_err("a body ending in `let` should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(
        err.to_string()
            .contains("must end in return, jump, cond_jump")
    );
}

#[test]
fn dead_code_immediately_after_a_jump_is_a_semantic_error() {
    let json = fixture("malformed_dead_code_after_jump.nir");
    let err = hir::parse_module(&json)
        .expect_err("a statement right after a jump, with no label, should fail");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("unreachable statement"));
}

#[test]
fn string_ops_fixture_parses_and_validates() {
    let json = fixture("string_ops.nir");
    let module = hir::parse_module(&json).expect("string_ops fixture should parse and validate");

    assert_eq!(module.name, "main");
}

#[test]
fn string_eq_fixture_parses_and_validates() {
    let json = fixture("string_eq.nir");
    let module = hir::parse_module(&json).expect("string_eq fixture should parse and validate");

    assert_eq!(module.name, "main");
}

#[test]
fn exit_intrinsic_fixture_parses_and_validates() {
    let json = fixture("exit_intrinsic.nir");
    let module =
        hir::parse_module(&json).expect("exit_intrinsic fixture should parse and validate");

    assert_eq!(module.name, "main");
}

#[test]
fn exit_inside_if_fixture_parses_and_validates() {
    let json = fixture("exit_inside_if.nir");
    let module =
        hir::parse_module(&json).expect("exit_inside_if fixture should parse and validate");

    assert_eq!(module.name, "main");
}

/// Mutates `exit_intrinsic.nir`'s `exit(...)` call args in place via
/// `serde_json::Value`, not literal string substitution -- robust to the
/// fixture's own formatting, unlike matching exact whitespace/layout.
fn exit_intrinsic_with_args(new_args: serde_json::Value) -> String {
    let mut value: serde_json::Value =
        serde_json::from_str(&fixture("exit_intrinsic.nir")).expect("fixture should be valid JSON");
    let body = value["functions"][0]["body"]
        .as_array_mut()
        .expect("main's body should be an array");
    let exit_stmt = body
        .iter_mut()
        .find(|stmt| stmt["expr"]["callee"] == "exit")
        .expect("fixture should contain an exit(...) call");
    exit_stmt["expr"]["args"] = new_args;
    value.to_string()
}

#[test]
fn exit_with_wrong_arity_is_a_semantic_error() {
    let json = exit_intrinsic_with_args(serde_json::json!([]));
    let err = hir::parse_module(&json).expect_err("exit() with 0 args should be a semantic error");
    let HirError::Semantic(message) = err else {
        panic!("expected a semantic error, got {err:?}");
    };
    assert!(
        message.contains("exit"),
        "message should name `exit`: {message}"
    );
    assert!(
        !message.contains("unresolved"),
        "should be an arity error, not \"unresolved function\": {message}"
    );
}

#[test]
fn main_cli_args_fixture_parses_and_validates() {
    let json = fixture("main_cli_args.nir");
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
    let err =
        hir::parse_module(json).expect_err("main with a bool param should be a semantic error");
    let HirError::Semantic(message) = err else {
        panic!("expected a semantic error, got {err:?}");
    };
    assert!(
        message.contains("main"),
        "message should name `main`: {message}"
    );
}

#[test]
fn calculator_fixture_parses_and_validates() {
    let json = fixture("calculator.nir");
    let module = hir::parse_module(&json).expect("calculator fixture should parse and validate");

    assert_eq!(module.name, "main");
}

#[test]
fn exit_with_non_i64_argument_is_a_semantic_error() {
    let json = exit_intrinsic_with_args(
        serde_json::json!([{ "kind": "str_lit", "value": "2", "ty": "str" }]),
    );
    let err = hir::parse_module(&json).expect_err("exit(str) should be a semantic error");
    let HirError::Semantic(message) = err else {
        panic!("expected a semantic error, got {err:?}");
    };
    assert!(
        message.contains("exit"),
        "message should name `exit`: {message}"
    );
    assert!(
        !message.contains("unresolved"),
        "should be a type error, not \"unresolved function\": {message}"
    );
}

/// `concat`/`to_str` are no longer restricted to `print`'s direct argument
/// (SPEC.md "Native Primitives, Part 4a" -- `str` is an ordinary storable/
/// returnable value now). These two fixtures are the same ones that used
/// to prove the opposite, just renamed -- the restriction no longer exists
/// to test.
#[test]
fn concat_stored_in_a_let_validates() {
    let json = fixture("concat_stored_in_a_let.nir");
    hir::parse_module(&json).expect("concat in a let value should now validate");
}

#[test]
fn to_str_stored_in_a_let_validates() {
    let json = fixture("to_str_stored_in_a_let.nir");
    hir::parse_module(&json).expect("to_str in a let value should now validate");
}

#[test]
fn concat_with_non_str_operands_is_rejected_with_a_semantic_error() {
    let json = fixture("malformed_concat_non_str_operands.nir");
    let err = hir::parse_module(&json).expect_err("concat(i64, i64) should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("concat"));
    assert!(err.to_string().contains("str operands"));
}

#[test]
fn arrays_fixture_parses_and_validates() {
    let json = fixture("arrays.nir");
    let module = hir::parse_module(&json).expect("arrays fixture should parse and validate");

    assert_eq!(module.name, "main");
}

#[test]
fn array_literal_with_wrong_element_count_is_a_semantic_error() {
    let json = fixture("malformed_array_wrong_element_count.nir");
    let err =
        hir::parse_module(&json).expect_err("2 elements for a len-3 array should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("element"));
}

#[test]
fn array_literal_with_mismatched_element_type_is_a_semantic_error() {
    let json = fixture("malformed_array_element_type_mismatch.nir");
    let err = hir::parse_module(&json)
        .expect_err("an f64 element in an i64 array should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("array element"));
}

#[test]
fn indexing_with_a_non_i64_index_is_a_semantic_error() {
    let json = fixture("malformed_array_non_i64_index.nir");
    let err = hir::parse_module(&json).expect_err("a bool index should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("index must be i64"));
}

#[test]
fn indexing_a_non_array_value_is_a_semantic_error() {
    let json = fixture("malformed_array_index_non_array.nir");
    let err = hir::parse_module(&json).expect_err("indexing an i64 should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("expected an array"));
}

#[test]
fn a_literal_out_of_range_index_is_a_semantic_error() {
    let json = fixture("malformed_array_index_out_of_range.nir");
    let err =
        hir::parse_module(&json).expect_err("index 5 into a len-2 array should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("out of range"));
}

#[test]
fn structs_fixture_parses_and_validates() {
    let json = fixture("structs.nir");
    let module = hir::parse_module(&json).expect("structs fixture should parse and validate");

    assert_eq!(module.name, "main");
}

#[test]
fn adt_shapes_fixture_parses_and_validates() {
    let json = fixture("adt_shapes.nir");
    let module = hir::parse_module(&json).expect("adt_shapes fixture should parse and validate");

    assert_eq!(module.adts[0].variants.len(), 2);
}

#[test]
fn linked_list_fixture_parses_and_validates() {
    let json = fixture("linked_list.nir");
    hir::parse_module(&json).expect("linked_list fixture should parse and validate");
}

#[test]
fn owned_linked_list_fixture_parses_and_validates() {
    let json = fixture("owned_linked_list.nir");
    hir::parse_module(&json).expect("owned_linked_list fixture should parse and validate");
}

#[test]
fn modules_without_adts_field_still_parse() {
    // "adts" is `#[serde(default)]` -- every pre-Task-29 fixture (which has
    // no "adts" key at all) must still parse unchanged.
    let json = fixture("hello_world.nir");
    hir::parse_module(&json).expect("a fixture with no \"adts\" key should still parse");
}

#[test]
fn adt_field_with_unresolved_type_name_is_a_semantic_error() {
    let json = fixture("malformed_adt_unresolved_ty.nir");
    let err = hir::parse_module(&json).expect_err("an unknown ADT name should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("unresolved ADT type"));
    assert!(err.to_string().contains("Ghost"));
}

#[test]
fn adt_literal_missing_a_field_is_a_semantic_error() {
    let json = fixture("malformed_adt_missing_field.nir");
    let err = hir::parse_module(&json)
        .expect_err("an ADT literal missing a field should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("missing field"));
    assert!(err.to_string().contains("y"));
}

#[test]
fn adt_literal_with_an_extra_field_is_a_semantic_error() {
    let json = fixture("malformed_adt_extra_field.nir");
    let err = hir::parse_module(&json)
        .expect_err("an ADT literal with an unknown field should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("extra field"));
    assert!(err.to_string().contains("z"));
}

#[test]
fn adt_literal_with_a_mistyped_field_is_a_semantic_error() {
    let json = fixture("malformed_adt_mistyped_field.nir");
    let err =
        hir::parse_module(&json).expect_err("an f64 value for an i64 field should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("field `x`"));
}

#[test]
fn accessing_an_unknown_field_is_a_semantic_error() {
    let json = fixture("malformed_adt_unknown_field_access.nir");
    let err =
        hir::parse_module(&json).expect_err("accessing a nonexistent field should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("unknown field access"));
    assert!(err.to_string().contains("z"));
}

#[test]
fn a_directly_self_referential_adt_is_a_semantic_error() {
    let json = fixture("malformed_adt_direct_self_reference.nir");
    let err =
        hir::parse_module(&json).expect_err("Node { next: Node } (unboxed) should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("self-referential"));
    assert!(err.to_string().contains("Node"));
}

#[test]
fn a_transitively_self_referential_adt_is_a_semantic_error() {
    let json = fixture("malformed_adt_transitive_self_reference.nir");
    let err = hir::parse_module(&json).expect_err("A -> B -> A should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("self-referential"));
}

#[test]
fn a_self_reference_through_box_is_legal() {
    // The whole point of `Ty::Box`: `Cons(i64, Box<List>)` must validate
    // where an unboxed `Cons(i64, List)` (the two tests above) is rejected.
    let json = fixture("adt_recursive_via_box.nir");
    hir::parse_module(&json).expect("a recursive ADT via box should parse and validate");
}

#[test]
fn assign_to_undeclared_variable_is_rejected_with_a_semantic_error() {
    let json = fixture("malformed_assign_undeclared.nir");
    let err = hir::parse_module(&json).expect_err("assign to undeclared variable should fail");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("undeclared variable"));
}

#[test]
fn let_type_mismatch_is_rejected_with_a_semantic_error() {
    let json = fixture("malformed_let_type_mismatch.nir");
    let err = hir::parse_module(&json).expect_err("let with mismatched initializer should fail");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("initializer has type"));
}

#[test]
fn arithmetic_fixture_parses_and_validates() {
    let json = fixture("arithmetic.nir");
    hir::parse_module(&json).expect("arithmetic fixture should parse and validate");
}

#[test]
fn div_mod_fixture_parses_and_validates() {
    let json = fixture("div_mod.nir");
    hir::parse_module(&json).expect("div_mod fixture should parse and validate");
}

#[test]
fn unary_ops_fixture_parses_and_validates() {
    let json = fixture("unary_ops.nir");
    hir::parse_module(&json).expect("unary_ops fixture should parse and validate");
}

#[test]
fn extern_math_fixture_parses_and_validates() {
    let json = fixture("extern_math.nir");
    hir::parse_module(&json).expect("extern_math fixture should parse and validate");
}

#[test]
fn lib_std_math_validates_on_its_own() {
    // Not under tests/fixtures/ -- this is the real shipped library
    // (SPEC.md "Native Primitives, Part 1"), validated the same way any
    // standalone module is: hir::validate has no "must have a main"
    // requirement (that's a pipeline/cross-module linkage concern), so a
    // library with no main function validates cleanly on its own.
    let json = std::fs::read_to_string("lib/std/math.nir").expect("lib/std/math.nir should exist");
    let module = hir::parse_module(&json).expect("lib/std/math.nir should parse and validate");

    assert_eq!(module.name, "math");
    for name in [
        "sqrt_f64",
        "abs_f64",
        "abs_i64",
        "pow_f64",
        "fmin_f64",
        "min_i64",
        "fmax_f64",
        "max_i64",
        "floor_f64",
        "ceil_f64",
    ] {
        assert!(
            module.exports.contains(&name.to_string()),
            "math library should export `{name}`"
        );
    }
}

#[test]
fn lib_std_string_validates_on_its_own() {
    // SPEC.md "Native Primitives, Part 4b": lib/std/string.nir, the
    // real shipped library relocating to_str's implementation out of
    // the compiler.
    let json =
        std::fs::read_to_string("lib/std/string.nir").expect("lib/std/string.nir should exist");
    let module = hir::parse_module(&json).expect("lib/std/string.nir should parse and validate");

    assert_eq!(module.name, "string");
    for name in ["int_to_str", "float_to_str", "bool_to_str"] {
        assert!(
            module.exports.contains(&name.to_string()),
            "string library should export `{name}`"
        );
    }
}

#[test]
fn extern_with_wrong_arity_is_a_semantic_error() {
    let json = fixture("malformed_extern_wrong_arity.nir");
    let err = hir::parse_module(&json).expect_err(
        "extern call with 0 args against a 1-param_tys signature should fail validation",
    );

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("extern call expects 1 argument"));
}

#[test]
fn extern_argument_type_mismatch_is_a_semantic_error() {
    let json = fixture("malformed_extern_arg_type_mismatch.nir");
    let err = hir::parse_module(&json)
        .expect_err("an i64 argument against an f64 param_tys entry should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("extern call argument 1 has type"));
}

#[test]
fn extern_with_an_array_param_type_is_a_semantic_error() {
    let json = fixture("malformed_extern_unrepresentable_param.nir");
    let err = hir::parse_module(&json)
        .expect_err("an array param_tys entry is not representable across the extern boundary");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(
        err.to_string()
            .contains("not representable across the extern boundary")
    );
}

#[test]
fn extern_with_variadic_args_parses_and_validates() {
    // SPEC.md "Native Primitives, Part 1b": a real variadic C call
    // (snprintf with an f64 variadic argument), the actual unblock for
    // Part 4b's float_to_str.
    let json = fixture("extern_variadic_snprintf.nir");
    hir::parse_module(&json).expect("a variadic extern call should validate");
}

#[test]
fn extern_variadic_arg_with_an_unrepresentable_type_is_a_semantic_error() {
    let json = fixture("malformed_extern_variadic_unrepresentable.nir");
    let err = hir::parse_module(&json)
        .expect_err("an array-typed variadic_args entry is not representable");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(
        err.to_string()
            .contains("not representable across the extern boundary")
    );
}

#[test]
fn extern_with_a_ptr_param_and_return_type_parses_and_validates() {
    // SPEC.md "Native Primitives, Part 1b": Ty::Ptr postdates
    // Expr::Extern -- it has the same C ABI clarity as Str (both are
    // LLVM `ptr`) and was simply never added to the representable-type
    // list until now.
    let json = fixture("extern_ptr_representable.nir");
    hir::parse_module(&json).expect("a ptr param/return extern call should validate");
}

#[test]
fn neg_on_a_bool_operand_is_a_semantic_error() {
    let json = fixture("malformed_neg_on_bool.nir");
    let err = hir::parse_module(&json).expect_err("neg on a bool operand should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("requires a numeric operand"));
}

#[test]
fn not_on_a_non_bool_operand_is_a_semantic_error() {
    let json = fixture("malformed_not_on_i64.nir");
    let err = hir::parse_module(&json).expect_err("not on an i64 operand should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("requires a bool operand"));
}

#[test]
fn float_arithmetic_fixture_parses_and_validates() {
    let json = fixture("float_arithmetic.nir");
    hir::parse_module(&json).expect("float_arithmetic fixture should parse and validate");
}

#[test]
fn fizzbuzz_fixture_parses_and_validates() {
    let json = fixture("fizzbuzz.nir");
    hir::parse_module(&json).expect("fizzbuzz fixture should parse and validate");
}

#[test]
fn return_in_nested_goto_fixture_parses_and_validates() {
    let json = fixture("return_in_nested_goto.nir");
    hir::parse_module(&json).expect("return_in_nested_goto fixture should parse and validate");
}

#[test]
fn fibonacci_fixture_parses_and_validates() {
    let json = fixture("fibonacci.nir");
    hir::parse_module(&json).expect("fibonacci fixture should parse and validate");
}

#[test]
fn call_with_wrong_argument_type_is_rejected_naming_the_function() {
    let json = fixture("malformed_call_wrong_arg_type.nir");
    let err = hir::parse_module(&json).expect_err("f64 argument to an i64 param should fail");

    assert!(matches!(err, HirError::Semantic(_)));
    let message = err.to_string();
    assert!(
        message.contains("fib"),
        "error should name the function: {message}"
    );
    assert!(message.contains("argument"));
}

#[test]
fn module_without_main_still_validates_semantically() {
    // hir::validate has no opinion on whether a module is meant to produce
    // an executable -- "main required" is enforced by the CLI's dev path
    // (main.rs), not here, so library-style modules can validate cleanly.
    let json = fixture("malformed_missing_main.nir");
    hir::parse_module(&json).expect("a module with no `main` should still validate");
}

#[test]
fn alloc_with_a_non_i64_size_is_a_semantic_error() {
    let json = fixture("malformed_alloc_non_i64_size.nir");
    let err = hir::parse_module(&json).expect_err("a bool alloc size should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("alloc size"));
}

#[test]
fn alloc_basic_fixture_parses_and_validates() {
    let json = fixture("alloc_basic.nir");
    hir::parse_module(&json).expect("alloc_basic fixture should parse and validate");
}

#[test]
fn dealloc_raw_ptr_fixture_parses_and_validates() {
    let json = fixture("dealloc_raw_ptr.nir");
    hir::parse_module(&json).expect("dealloc_raw_ptr fixture should parse and validate");
}

#[test]
fn load_with_a_non_ptr_target_is_a_semantic_error() {
    let json = fixture("malformed_load_non_ptr_target.nir");
    let err = hir::parse_module(&json).expect_err("a non-ptr load target should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("load pointer"));
}

#[test]
fn load_with_a_non_i64_offset_is_a_semantic_error() {
    let json = fixture("malformed_load_non_i64_offset.nir");
    let err = hir::parse_module(&json).expect_err("a bool load offset should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("load offset"));
}

#[test]
fn load_with_a_unit_ty_is_a_semantic_error() {
    let json = fixture("malformed_load_unit_ty.nir");
    let err = hir::parse_module(&json).expect_err("a unit-typed load should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("load type"));
}

#[test]
fn load_with_a_box_ty_is_a_semantic_error() {
    let json = fixture("malformed_load_box_ty.nir");
    let err = hir::parse_module(&json).expect_err("a box-typed load should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("load type"));
}

#[test]
fn store_with_a_non_ptr_target_is_a_semantic_error() {
    let json = fixture("malformed_store_non_ptr_target.nir");
    let err = hir::parse_module(&json).expect_err("a non-ptr store target should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("store pointer"));
}

#[test]
fn load_store_all_types_fixture_parses_and_validates() {
    let json = fixture("load_store_all_types.nir");
    hir::parse_module(&json).expect("load_store_all_types fixture should parse and validate");
}

#[test]
fn ty_ptr_is_representable_as_a_param_return_array_element_and_adt_field() {
    // SPEC.md "Native Primitives, Part 2": `Ty::Ptr` is a raw, untyped
    // pointer with none of `Ty::Box`/`Ty::Owned`'s safety net -- this only
    // proves it's representable everywhere any other scalar `Ty` already
    // is; no `Expr` produces one yet (that's `Expr::Alloc`, a later task).
    let json = fixture("raw_ptr_ty.nir");
    hir::parse_module(&json).expect("a ptr param/return/array-elem/adt-field should validate");
}

#[test]
fn ty_byte_is_representable_as_a_param_return_array_element_and_adt_field() {
    // SPEC.md "Native Primitives, Part 2b": `Ty::Byte` is an i8-width
    // scalar, same tier as `I64`/`F64`/`Bool` -- this only proves it's
    // representable everywhere any other scalar `Ty` already is; no
    // `Expr` produces a computed one yet (that's `Expr::IntLit`/
    // `Expr::Cast`, later tasks).
    let json = fixture("byte_ty.nir");
    hir::parse_module(&json).expect("a byte param/return/array-elem/adt-field should validate");
}

#[test]
fn byte_arithmetic_and_comparison_fixture_parses_and_validates() {
    let json = fixture("byte_arithmetic.nir");
    hir::parse_module(&json).expect("byte_arithmetic fixture should parse and validate");
}

#[test]
fn byte_literal_out_of_range_is_a_semantic_error() {
    let json = fixture("malformed_byte_literal_out_of_range.nir");
    let err = hir::parse_module(&json).expect_err("byte literal 200 should be out of i8 range");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("out of range"));
}

#[test]
fn byte_and_i64_operands_are_a_mismatched_type_semantic_error() {
    let json = fixture("malformed_byte_i64_mismatch.nir");
    let err = hir::parse_module(&json).expect_err("byte + i64 operands should be mismatched types");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("mismatched types"));
}

#[test]
fn cast_ptr_to_str_and_back_fixture_parses_and_validates() {
    // SPEC.md "Native Primitives, Part 1b": Ptr<->Str is a zero-cost
    // bitcast (both are LLVM `ptr`), not a numeric conversion -- needed
    // so lib/std/string.nir can return a written raw buffer as a real
    // str value.
    let json = fixture("cast_ptr_str.nir");
    hir::parse_module(&json).expect("ptr <-> str casts should validate");
}

#[test]
fn cast_all_six_supported_pairs_fixture_parses_and_validates() {
    let json = fixture("cast_all_pairs.nir");
    hir::parse_module(&json).expect("cast_all_pairs fixture should parse and validate");
}

#[test]
fn cast_to_the_same_type_is_a_semantic_error() {
    let json = fixture("malformed_cast_same_type.nir");
    let err = hir::parse_module(&json).expect_err("i64 -> i64 cast should be rejected");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("cannot cast"));
}

#[test]
fn cast_to_each_excluded_type_is_a_semantic_error() {
    let names = [
        "malformed_cast_to_bool.nir",
        "malformed_cast_to_str.nir",
        "malformed_cast_to_ptr.nir",
        "malformed_cast_to_unit.nir",
        "malformed_cast_to_array.nir",
        "malformed_cast_to_box.nir",
        "malformed_cast_to_owned.nir",
        "malformed_cast_to_adt.nir",
    ];
    for name in names {
        let json = fixture(name);
        let err = hir::parse_module(&json).expect_err(&format!(
            "{name} should be rejected: cast to an excluded type"
        ));
        assert!(matches!(err, HirError::Semantic(_)), "{name}");
        assert!(err.to_string().contains("cannot cast"), "{name}");
    }
}

#[test]
fn kitchen_sink_fixture_using_every_v1_node_kind_parses_and_validates() {
    let json = fixture("kitchen_sink.nir");
    hir::parse_module(&json).expect("kitchen_sink fixture should parse and validate");
}

#[test]
fn void_call_statement_fixture_parses_and_validates() {
    let app = fixture_module("void_call_app.nir");
    let helper = fixture_module("void_call_helper.nir");
    hir::validate_linkage(&[app, helper]).expect("imported unit-returning call should link");
}

#[test]
fn two_module_program_resolves_import_export_linkage() {
    let app = fixture_module("multi_module_app.nir");
    let helper = fixture_module("multi_module_helper.nir");
    hir::validate_linkage(&[app, helper]).expect("matching import/export should link");
}

#[test]
fn import_with_no_matching_export_is_a_linkage_error() {
    // app.json alone, with no helper module supplying `add_one`.
    let app = fixture_module("multi_module_app.nir");
    let err = hir::validate_linkage(&[app]).expect_err("unresolved import should fail linkage");

    assert!(matches!(err, HirError::Semantic(_)));
    let message = err.to_string();
    assert!(message.contains("add_one"));
    assert!(message.contains("no module exports"));
}

#[test]
fn duplicate_export_across_modules_is_a_linkage_error() {
    let helper = fixture_module("multi_module_helper.nir");
    let helper2 = fixture_module("multi_module_duplicate_export.nir");
    let err = hir::validate_linkage(&[helper, helper2])
        .expect_err("duplicate export should fail linkage");

    assert!(matches!(err, HirError::Semantic(_)));
    let message = err.to_string();
    assert!(message.contains("duplicate export"));
    assert!(message.contains("add_one"));
}

#[test]
fn mismatched_import_signature_is_a_linkage_error() {
    let helper = fixture_module("multi_module_helper.nir");
    let app_bad = fixture_module("multi_module_mismatched_import.nir");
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
        "malformed_unknown_field.nir",
        "malformed_missing_ty.nir",
        "malformed_bad_arity.nir",
        "malformed_unresolved_name.nir",
    ];
    let messages: Vec<String> = names
        .iter()
        .map(|name| hir::parse_module(&fixture(name)).unwrap_err().to_string())
        .collect();

    for i in 0..messages.len() {
        for j in (i + 1)..messages.len() {
            assert_ne!(
                messages[i], messages[j],
                "errors for {} and {} were identical",
                names[i], names[j]
            );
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
            params: vec![naturalc::hir::Param {
                name: "n".to_string(),
                ty: Ty::I64,
            }],
            ret_ty: Ty::I64,
            doc: String::new(),
        }],
        doc: String::new(),
    }
}

fn app_skeleton_importing_add_one() -> ModuleSkeleton {
    ModuleSkeleton {
        name: "app".to_string(),
        exports: vec![],
        imports: vec![Import {
            name: "add_one".to_string(),
            params: vec![Ty::I64],
            ret_ty: Ty::I64,
        }],
        adts: vec![],
        functions: vec![FunctionSignature {
            name: "main".to_string(),
            params: vec![],
            ret_ty: Ty::I64,
            doc: String::new(),
        }],
        doc: String::new(),
    }
}

#[test]
fn to_skeleton_carries_doc_through_for_module_and_every_function() {
    let module = naturalc::hir::Module {
        name: "m".to_string(),
        exports: vec!["helper".to_string()],
        imports: vec![],
        adts: vec![],
        doc: "module doc".to_string(),
        functions: vec![naturalc::hir::Function {
            name: "helper".to_string(),
            params: vec![],
            ret_ty: Ty::Unit,
            body: vec![],
            doc: "function doc".to_string(),
        }],
    };

    let skeleton = module.to_skeleton();
    assert_eq!(skeleton.doc, "module doc");
    assert_eq!(skeleton.functions[0].doc, "function doc");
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

fn module_using_point(name: &str, field: &str, exports: bool) -> hir::Module {
    let point = r#"{ "adt": "P" }"#;
    let (exports, imports, functions) = if exports {
        let body =
            r#"[{ "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } }]"#;
        (
            r#"["f"]"#,
            "[]".to_string(),
            format!(
                r#"[{{ "name": "f", "params": [{{ "name": "p", "ty": {{ "box": {point} }} }}], "ret_ty": "i64", "body": {body} }}]"#
            ),
        )
    } else {
        (
            "[]",
            format!(r#"[{{ "name": "f", "params": [{{ "box": {point} }}], "ret_ty": "i64" }}]"#),
            "[]".to_string(),
        )
    };
    hir::parse_module(&format!(
        r#"{{ "name": "{name}", "exports": {exports}, "imports": {imports},
             "adts": [{{ "name": "P", "variants": [{{ "name": "P", "fields": [{{ "name": "{field}", "ty": "i64" }}] }}] }}],
             "functions": {functions} }}"#
    ))
    .expect("module should validate on its own")
}

#[test]
fn an_adt_crossing_a_module_boundary_must_be_declared_identically_on_both_sides() {
    let exporter = module_using_point("lib", "x", true);
    let same = module_using_point("app", "x", false);
    let different = module_using_point("app", "y", false);

    hir::validate_linkage(&[exporter.clone(), same]).expect("identical ADTs should link");
    let err = hir::validate_linkage(&[exporter, different])
        .expect_err("same ADT name, different layout")
        .to_string();
    assert!(err.contains("declare ADT `P` differently"), "{err}");
}

#[test]
fn linkage_reports_every_issue_and_blames_the_importer() {
    let importer = module_using_point("app", "x", false).to_skeleton();
    let mut second = importer.clone();
    second.name = "other".to_string();
    let issues = hir::linkage_issues(&[importer, second]);
    assert_eq!(issues.len(), 2);
    assert_eq!(issues[1].modules, vec![1]);
}

/// A one-function module whose `main` body is `stmts` plus a final return.
fn main_with(stmts: &str) -> String {
    format!(
        r#"{{ "name": "m", "functions": [ {{ "name": "main", "ret_ty": "i64", "body": [ {stmts}
            {{ "kind": "return", "value": {{ "kind": "int_lit", "value": 0, "ty": "i64" }} }} ] }} ] }}"#
    )
}

fn error_of(json: &str) -> String {
    hir::parse_module(json)
        .expect_err("module should be rejected")
        .to_string()
}

const INT: &str = r#"{ "kind": "int_lit", "value": 1, "ty": "i64" }"#;

#[test]
fn every_independent_error_is_reported_one_per_line_without_cascades() {
    let err = error_of(&main_with(&format!(
        r#"{{ "kind": "let", "name": "x", "ty": "str", "value": {INT} }},
           {{ "kind": "assign", "name": "y", "value": {INT} }},
           {{ "kind": "jump", "target": "nowhere" }},
           {{ "kind": "label", "name": "l" }},
           {{ "kind": "assign", "name": "x", "value": {{ "kind": "var", "name": "x", "ty": "str" }} }},"#
    )));
    let lines: Vec<&str> = err.lines().collect();
    // `x` stays declared despite its bad initializer, so line 5 adds nothing.
    assert_eq!(lines.len(), 3, "{err}");
    assert!(
        lines[0].contains("in function `main`: body[0] (let `x`)"),
        "{err}"
    );
    assert!(
        lines[0].contains("declared as str but initializer has type i64"),
        "{err}"
    );
    assert!(
        lines[1].contains("body[1]") && lines[1].contains("undeclared variable `y`"),
        "{err}"
    );
    assert!(
        lines[2].contains("body[2]") && lines[2].contains("`nowhere`"),
        "{err}"
    );
}

#[test]
fn the_error_list_is_capped() {
    let stmts = r#"{ "kind": "jump", "target": "nowhere" }, { "kind": "label", "name": "l" },"#;
    let many: String = (0..30)
        .map(|i| stmts.replace("\"l\"", &format!("\"l{i}\"")))
        .collect();
    let err = error_of(&main_with(&many));
    assert_eq!(err.lines().count(), 21, "{err}");
    assert!(err.ends_with("... and 10 more"), "{err}");
}

#[test]
fn types_and_operators_in_messages_are_spelled_as_hir_json() {
    let err = error_of(&main_with(&format!(
        r#"{{ "kind": "let", "name": "x", "ty": {{ "box": "i64" }}, "value": {INT} }},
           {{ "kind": "let", "name": "y", "ty": "bool", "value":
              {{ "kind": "binary", "op": "and", "lhs": {INT}, "rhs": {INT}, "ty": "bool" }} }},"#
    )));
    assert!(err.contains(r#"{"box":"i64"}"#), "{err}");
    assert!(
        err.contains("`and` requires bool operands, got i64"),
        "{err}"
    );
}

#[test]
fn a_schema_error_names_the_function_statement_and_field() {
    let err = error_of(&main_with(
        r#"{ "kind": "let", "name": "x", "ty": "i64", "value": { "kind": "int_lit", "value": 1 } },
           { "kind": "jump", "label": "a" },"#,
    ));
    assert!(
        err.contains("functions[0] (`main`) body[0].value: missing field `ty`"),
        "{err}"
    );
    assert!(err.contains("functions[0] (`main`) body[1]"), "{err}");
}

#[test]
fn an_unknown_expression_kind_keeps_serdes_list_of_expected_kinds() {
    let err = error_of(&main_with(
        r#"{ "kind": "expr", "expr": { "kind": "print", "ty": "unit" } },"#,
    ));
    assert!(err.contains("unknown variant `print`"), "{err}");
}

#[test]
fn a_skeleton_schema_error_is_located_and_bodies_are_rejected() {
    let err = hir::parse_skeleton(
        r#"{ "name": "m", "functions": [ { "name": "f", "ret_ty": "i64", "body": [] } ] }"#,
    )
    .expect_err("a skeleton has no bodies")
    .to_string();
    assert!(
        err.contains("functions[0] (`f`): unknown field `body`"),
        "{err}"
    );
}

#[test]
fn reserved_names_apply_only_where_they_collide() {
    hir::parse_module(&main_with(&format!(
        r#"{{ "kind": "let", "name": "entry", "ty": "i64", "value": {INT} }},
           {{ "kind": "let", "name": "strlen", "ty": "i64", "value": {INT} }},"#
    )))
    .expect("locals are not symbols");
    let err = error_of(&main_with(
        r#"{ "kind": "jump", "target": "entry" }, { "kind": "label", "name": "entry" },"#,
    ));
    assert!(err.contains("reserved compiler symbol"), "{err}");
}

#[test]
fn inputs_that_would_only_fail_later_in_clang_are_rejected_here() {
    let bad_symbol = main_with(&format!(
        r#"{{ "kind": "let", "name": "x", "ty": "i64", "value":
              {{ "kind": "extern", "symbol": "la bs", "args": [ {INT} ], "param_tys": [ "i64" ], "ty": "i64" }} }},"#
    ));
    assert!(error_of(&bad_symbol).contains("not a valid C identifier"));

    let calls_main = main_with(
        r#"{ "kind": "let", "name": "x", "ty": "i64", "value":
              { "kind": "call", "callee": "main", "args": [], "ty": "i64" } },"#,
    );
    assert!(error_of(&calls_main).contains("`main` cannot be called"));

    let nul = main_with(
        r#"{ "kind": "let", "name": "s", "ty": "str", "value": { "kind": "str_lit", "value": "a\u0000b", "ty": "str" } },"#,
    );
    assert!(error_of(&nul).contains("NUL byte"));

    let ghost_export =
        main_with("").replace(r#""name": "m","#, r#""name": "m", "exports": ["ghost"],"#);
    assert!(error_of(&ghost_export).contains("exports `ghost` but defines no function"));
}

#[test]
fn unresolved_names_get_a_hint() {
    let typo = main_with(&format!(
        r#"{{ "kind": "let", "name": "total", "ty": "i64", "value": {INT} }},
           {{ "kind": "assign", "name": "totl", "value": {INT} }},"#
    ));
    assert!(error_of(&typo).contains("did you mean `total`?"));

    let print = main_with(
        r#"{ "kind": "expr", "expr": { "kind": "call", "callee": "print", "args": [], "ty": "unit" } },"#,
    );
    assert!(error_of(&print).contains("must be declared in \"imports\""));
}

/// Every copy of `value` with one object key removed or one value replaced.
fn mutations(value: &serde_json::Value) -> Vec<serde_json::Value> {
    use serde_json::{Value, json};
    let mut out = vec![json!(null), json!(7), json!("zz"), json!([]), json!({})];
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let mut without = map.clone();
                without.remove(key);
                out.push(Value::Object(without));
                for mutated in mutations(child) {
                    let mut with = map.clone();
                    with.insert(key.clone(), mutated);
                    out.push(Value::Object(with));
                }
            }
        }
        Value::Array(items) => {
            for (i, child) in items.iter().enumerate() {
                for mutated in mutations(child) {
                    let mut with = items.clone();
                    with[i] = mutated;
                    out.push(Value::Array(with));
                }
            }
        }
        _ => {}
    }
    out
}

#[test]
fn no_malformed_module_makes_parsing_panic() {
    for name in [
        "kitchen_sink.nir",
        "owned_linked_list.nir",
        "adt_shapes.nir",
    ] {
        let json = std::fs::read_to_string(format!("tests/fixtures/{name}")).expect("fixture");
        let root: serde_json::Value = serde_json::from_str(&json).expect("fixture is JSON");
        for mutated in mutations(&root) {
            let text = mutated.to_string();
            let _ = hir::parse_module(&text);
            let _ = hir::parse_skeleton(&text);
        }
    }
}
