//! Regression coverage through the public Cortex front end and check command.

use std::{fs, process::Command};

use cortex::{
    ast::Type,
    compile_check, compile_check_with_modules,
    module::{ModuleMap, discover_modules, extract_api},
    typed_ast::TypedDeclaration,
};

#[test]
fn checked_module_apis_expose_only_imported_public_members() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("archive.synapse")).unwrap();
    fs::write(
        dir.path().join("math.synapse"),
        "value offset = 1\npub value answer = offset + 41\npub function id(Int x) -> Int\n  returns x",
    )
    .unwrap();

    let mut modules = ModuleMap::new();
    for (name, path) in discover_modules(dir.path()) {
        let program = compile_check(&fs::read_to_string(path).unwrap()).unwrap();
        let api = extract_api(&name, &program);
        modules.insert(name, api);
    }
    assert_eq!(modules.len(), 1);
    let src = "import math\nfunction main() -> Int\n  returns math.id(math.answer)";
    compile_check_with_modules(src, &modules).unwrap();
    for invalid in [
        src.replace("answer", "offset"),
        src.replace("import math", ""),
        src.replace("math.answer", "false"),
        src.replace("math.answer", "1, 2"),
    ] {
        assert!(compile_check_with_modules(&invalid, &modules).is_err(), "{invalid}");
    }
}

#[test]
fn truncated_token_slices_produce_a_diagnostic() {
    let mut tokens = cortex::lexer::lex("value x = 1").unwrap();
    tokens.pop();
    let err = cortex::parser::parse(&tokens).unwrap_err();
    assert!(err.to_string().contains("EOF"));
}

#[test]
fn check_command_reports_source_errors_before_rust_emission() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("program.synapse");
    for (source, error) in [
        ("value xs = Cons(1, Cons(false, Nil))", "type mismatch"),
        ("value x = match true\n  when 0 -> 1\n  otherwise -> 0", "type mismatch"),
        ("value x = match true\n  when true -> 1", "non-exhaustive match"),
        (
            "value x = match true\n  when true -> 1 otherwise -> 2",
            "expected newline",
        ),
        (
            "import builtins\n\nimport missing\nvalue x = 0",
            "3:1: unknown module 'missing'",
        ),
        (
            "function main(List<Int> xs) -> List<Int>\n  returns xs",
            "main parameters",
        ),
        ("function f(Int x, Int x) -> Int\n  returns x", "duplicate binding"),
        (
            "function f() -> Int\n  returns 1\nvalue x = builtins.f()",
            "unknown module 'builtins'",
        ),
    ] {
        fs::write(&path, source).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_cortex"))
            .arg("check")
            .arg(&path)
            .output()
            .unwrap();
        let diagnostic = String::from_utf8(output.stderr).unwrap();
        assert!(!output.status.success(), "{source}");
        assert!(diagnostic.contains(error), "{diagnostic}");
    }
}

#[test]
fn nested_match_binding_infers_nil_from_the_return_type() {
    let source = "function f(Bool b) -> List<List<String>>\n  value x = match b\n    when true -> match b\n      otherwise -> Nil\n    when false -> Cons(Nil, Nil)\n  returns x";
    let program = compile_check(source).unwrap();
    let TypedDeclaration::Function(f) = &program.declarations[0] else {
        panic!("expected f")
    };
    let cortex::typed_ast::TypedStatement::Value(v) = &f.body[0] else {
        panic!("expected x")
    };
    assert_eq!(v.ty, Type::List(Box::new(Type::List(Box::new(Type::Str)))));
    assert_eq!(f.return_type, v.value.ty);
}
