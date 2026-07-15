use naturalc::hir::{self, HirError};

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("tests/fixtures/{name}")).expect("fixture should exist")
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
fn unresolved_name_is_rejected_with_a_semantic_error() {
    let json = fixture("malformed_unresolved_name.json");
    let err = hir::parse_module(&json).expect_err("unresolved call target should fail validation");

    assert!(matches!(err, HirError::Semantic(_)));
    assert!(err.to_string().contains("unresolved function"));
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
