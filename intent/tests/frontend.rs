//! Application input and validation regressions through the public pipeline.

use intent::{
    error::IntentError, expander::expand, lexer::lex, parser::parse, prompt::build_application_prompt,
    validator::validate_for_expansion,
};

#[test]
fn action_and_signed_defaults_survive_parsing() {
    let source = r#"application sample:
  args:
    flag: --offset Int default -1
  environment:
    - Int level from LEVEL default -7
  capabilities:
    print_intent: import
  intent:
    description: print text
    properties:
      - uses print_intent to print café("hello"),  then exit!"#;
    let program = parse(&lex(source).unwrap()).unwrap();
    validate_for_expansion(&program).unwrap();
    let app = &program.applications[0];
    assert_eq!(app.args.flags[0].default.as_deref(), Some("-1"));
    assert_eq!(app.environment[0].default.as_deref(), Some("-7"));
    let prompt = build_application_prompt(app, &std::collections::HashMap::new());
    assert!(prompt.contains(r#"uses print_intent to print café("hello"),  then exit!"#));
}

#[test]
fn invalid_inputs_stop_before_expansion() {
    let source = "application a:\n  intent:\n    description: run\n    properties:\n      - uses engine to run";
    let program = parse(&lex(source).unwrap()).unwrap();
    assert!(matches!(
        expand(&program),
        Err(IntentError::UndefinedCapabilityRef { .. })
    ));
    let unsupported = source.replace("  intent:", "  capabilities:\n    engine: new crate\n  intent:");
    let program = parse(&lex(&unsupported).unwrap()).unwrap();
    assert!(matches!(expand(&program), Err(IntentError::UnsupportedNewCrate { .. })));

    for invalid in [
        "application a:\n  args:\n    flag: --name String default \"oops\n  intent: demo",
        "application a:\n  args:\n    flag: --port Int default high\n  intent: demo",
        "application a:\n  environment:\n    - Bool trace from TRACE default yes\n  intent: demo",
        "application a:\n  args:\n    flag: --name String\n   intent: demo",
        "module demo:\n  pipeline run:\n    f(x) ->",
    ] {
        assert!(lex(invalid).and_then(|tokens| parse(&tokens)).is_err(), "{invalid}");
    }
}

#[test]
fn invalid_bindings_are_rejected_before_the_expansion_mode_is_considered() {
    for args in [
        "flag: --value",
        "positional: tags List<String>",
        "verb: operation\n    flag: --operation",
        "positional: key String\n  environment:\n    - String key from KEY",
    ] {
        let source = format!("application a:\n  args:\n    {args}\n  intent: report");
        let program = parse(&lex(&source).unwrap()).unwrap();
        let error = validate_for_expansion(&program).unwrap_err();
        assert_eq!(expand(&program).unwrap_err(), error);
    }
}

#[test]
fn pipeline_examples_use_distinct_first_bindings_and_the_final_result() {
    let source = "module m:
  capability gcd:
    input: Int a, Int b
    output: Int
    intent: gcd
    examples:
      - gcd(2, 6) -> 2
  capability reverse:
    input: List<Int> xs
    output: List<Int>
    intent: reverse list
  capability sum:
    input: List<Int> xs
    output: Int
    intent: sum
  pipeline repeated:
    gcd(x, x)
    examples:
      - repeated(3) -> 3
  pipeline total:
    reverse(xs) -> sum(ys)
    examples:
      - total([1, -2]) -> -1
      - total([]) -> 0";
    let program = parse(&lex(source).unwrap()).unwrap();
    let expanded = expand(&program).unwrap();
    assert!(expanded.contains("function repeated(Int x) -> Int"));
    assert!(expanded.contains("function total(List<Int> xs) -> Int"));
    for (valid, invalid) in [
        ("repeated(3)", "repeated(3, 3)"),
        ("total([])", "total(0)"),
        ("total([]) -> 0", "total([]) -> []"),
        ("total([]) -> 0", "total([1, -2]) -> 0"),
    ] {
        let program = parse(&lex(&source.replace(valid, invalid)).unwrap()).unwrap();
        assert!(
            matches!(expand(&program), Err(IntentError::InvalidExample { .. })),
            "{invalid}"
        );
    }
}
