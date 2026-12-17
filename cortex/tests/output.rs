//! Native compilation and runtime checks for the public Cortex emitter.

use std::{fs, path::Path, process::Command};

use cortex::{
    compile_check, compile_check_with_modules,
    emitter::{AppEnvVar, AppFlag, AppMeta, AppPositional, emit, emit_module, emit_with_application},
    module::{ModuleMap, extract_api},
};
use tempfile::tempdir;

/// Build an entry in an isolated project directory and prepare it for execution.
fn build(dir: &Path, rust: &str) -> Command {
    let source = dir.join("entry.rs");
    let bin = dir.join("demo");
    fs::write(&source, rust).unwrap();
    let output = Command::new("rustc")
        .arg("--edition=2024")
        .arg(&source)
        .arg("-o")
        .arg(&bin)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{rust}",
        String::from_utf8_lossy(&output.stderr)
    );
    Command::new(bin)
}

/// Compare stdout exactly, including the output of the generated main wrapper.
fn expect_output(command: &mut Command, expected: &str) {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
}

/// Check, emit and run an ordinary program.
fn run(source: &str, args: &[&str], expected: &str) {
    let dir = tempdir().unwrap();
    let rust = emit(&compile_check(source).unwrap());
    expect_output(build(dir.path(), &rust).args(args), expected);
}

#[test]
fn local_builtin_names_and_rust_keywords_keep_their_meaning() {
    run(
        "function print(Int x) -> Int\n  returns x + 1\n\
         function concat() -> Int\n  returns 2\n\
         function http_get() -> Int\n  returns 3\n\
         function type(Int self) -> Int\n  returns print(self) + concat() + http_get()\n\
         function synapse_main(Int type) -> Int\n  returns type(type)\n\
         function main(Int args, Int next) -> Int\n  returns synapse_main(args + next)\n",
        &["11", "20"],
        "37\n",
    );
}

#[test]
fn repeated_owned_reads_and_shadowed_values_survive_calls_and_matches() {
    run(
        "import builtins\n\
         value answer = 42\n\
         value greeting = concat(\"hel\", \"lo\")\n\
         function id(String s) -> String\n  returns s\n\
         function count(List<Int> xs) -> Int\n  returns match xs\n    when Nil -> 0\n    when Cons(_, rest) -> 1 + count(rest)\n\
         function show(String s) -> String\n  value x = id(s)\n  returns concat(x, id(s))\n\
         function main() -> Int\n  value _ = print(show(greeting))\n  value xs = Cons(answer, Nil)\n  value answer = count(xs)\n  returns answer + count(xs)\n",
        &[],
        "hellohello\n2\n",
    );
}

#[test]
fn expression_only_lists_including_unconstrained_nil_compile() {
    run(
        "function main() -> Int\n  value unused = Nil\n  value xs = Cons(9, Nil)\n  returns match xs\n    when Cons(x, Nil) -> x\n    otherwise -> 0\n",
        &[],
        "9\n",
    );
}

#[test]
fn entry_initializers_run_once_and_reentrant_values_fail() {
    run(
        "import builtins\nvalue text = \"second\"\nvalue _ = print(\"first\")\nvalue _ = print(text)\nfunction main() -> Int\n  returns 7",
        &[],
        "first\nsecond\n7\n",
    );
    let dir = tempdir().unwrap();
    let source = "value x = compute()\nfunction compute() -> Int\n  returns x\nfunction main() -> Int\n  returns x";
    let rust = emit(&compile_check(source).unwrap());
    assert!(rust.contains("cyclic value initializer"));
    let result = build(dir.path(), &rust).output().unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("cyclic value initializer"));
}

#[test]
fn string_and_nested_list_patterns_preserve_order_and_bindings() {
    run(
        r#"import builtins
function classify(String s) -> String
  returns match s
    when "a\b" -> "exact"
    when other -> other
function pair(List<String> xs) -> String
  returns match xs
    when Cons("a\b", Nil) -> "one"
    when Cons(x, Cons("next", Nil)) -> x
    otherwise -> "other"
function head_tail(List<List<Int>> xs) -> List<Int>
  returns match xs
    when Cons(Cons(_, rest), _) -> rest
    otherwise -> Nil
function main() -> List<Int>
  value _ = print(classify("a\b"))
  value _ = print(classify("a\n"))
  value _ = print(pair(Cons("a\b", Nil)))
  value _ = print(pair(Cons("first", Cons("next", Nil))))
  value _ = print(pair(Cons("first", Cons("wrong", Nil))))
  returns head_tail(Cons(Cons(1, Cons(2, Nil)), Nil))
"#,
        &[],
        "exact\na\\n\none\nfirst\nother\n[2]\n",
    );
}

#[test]
fn sibling_modules_share_public_values_and_lists_in_both_directions() {
    let dir = tempdir().unwrap();
    let library = compile_check(
        "pub value greeting = \"hi\"\npub function echo(List<String> xs) -> List<String>\n  returns xs\n",
    )
    .unwrap();
    fs::write(dir.path().join("type.rs"), emit_module(&library)).unwrap();
    let mut apis = ModuleMap::from([("type".to_owned(), extract_api("type", &library))]);
    let sibling = compile_check_with_modules(
        "import type\npub function pass(List<String> xs) -> List<String>\n  returns type.echo(Cons(type.greeting, xs))\n",
        &apis,
    ).unwrap();
    fs::write(dir.path().join("second.rs"), emit_module(&sibling)).unwrap();
    apis.insert("second".to_owned(), extract_api("second", &sibling));
    let main = compile_check_with_modules(
        "import type\nimport second\nfunction main() -> List<String>\n  returns second.pass(Cons(\"from root\", Nil))\n",
        &apis,
    ).unwrap();
    expect_output(&mut build(dir.path(), &emit(&main)), "[hi, from root]\n");
}

#[test]
fn application_defaults_and_parser_names_do_not_conflict() {
    let dir = tempdir().unwrap();
    let app = AppMeta {
        flags: vec![AppFlag {
            long_name: "args".to_owned(),
            default: None,
            ty: None,
        }],
        positionals: vec![AppPositional {
            binding: "positionals".to_owned(),
            ty: "String".to_owned(),
        }],
        env_vars: vec![
            AppEnvVar {
                binding: "type".to_owned(),
                default: Some("a\\b\"".to_owned()),
                ty: "String".to_owned(),
                var_name: "TEXT".to_owned(),
            },
            AppEnvVar {
                binding: "i".to_owned(),
                default: Some("-1".to_owned()),
                ty: "Int".to_owned(),
                var_name: "COUNT".to_owned(),
            },
        ],
        ..AppMeta::default()
    };
    let program = compile_check(
        "import builtins\nfunction main(Bool args, String positionals, String type, Int i) -> Int\n  value _ = print(concat(positionals, type))\n  returns match args\n    when true -> i\n    otherwise -> 0\n",
    ).unwrap();
    let rust = emit_with_application(&program, &app);
    let mut command = build(dir.path(), &rust);
    command.env_remove("TEXT").env_remove("COUNT").args(["--args", "x"]);
    expect_output(&mut command, "xa\\b\"\n-1\n");
    expect_output(command.env("TEXT", "abc").env("COUNT", "27"), "xabc\n27\n");
}

#[cfg(unix)]
#[test]
fn http_get_discards_partial_failures_and_missing_curl() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let source = "import builtins\nvalue response = builtins.http_get(\"https://example.invalid/\")\nfunction main() -> String\n  returns response\n";
    let mut command = build(dir.path(), &emit(&compile_check(source).unwrap()));
    command.env("PATH", dir.path());
    expect_output(&mut command, "\n");
    let curl = dir.path().join("curl");
    fs::write(&curl, "#!/bin/sh\nprintf response\nexit \"$STATUS\"\n").unwrap();
    fs::set_permissions(curl, fs::Permissions::from_mode(0o700)).unwrap();
    expect_output(command.env("STATUS", "18"), "\n");
    expect_output(command.env("STATUS", "0"), "response\n");
}

#[test]
fn expected_rust_matches_emission() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("tests");
    for name in ["factorial", "fibonacci", "list_length", "list_sum"] {
        let source = fs::read_to_string(root.join(format!("programs/{name}.synapse"))).unwrap();
        let expected = fs::read_to_string(root.join(format!("expected/{name}.rs"))).unwrap();
        assert_eq!(emit(&compile_check(&source).unwrap()), expected, "{name}");
    }
}

#[test]
fn ignored_names_and_escaped_names_remain_distinct() {
    run(
        "value _ = 1\nvalue _ = 2\n\
         function same(Int _, Bool _, Int type, Int __synapse_user_type) -> Int\n  returns type + __synapse_user_type\n\
         function main(Bool _, String _, Int x) -> Int\n  returns same(1, false, 2, x)\n",
        &["true", "unused", "40"],
        "42\n",
    );
}

#[test]
fn exhaustive_boxed_tail_patterns_use_structural_guards() {
    run(
        "function size(List<Int> xs) -> Int\n  returns match xs\n    when Nil -> 0\n    when Cons(_, Nil) -> 1\n    when Cons(_, Cons(_, rest)) -> 2 + size(rest)\n\
         function main() -> Int\n  returns size(Cons(1, Cons(2, Cons(3, Nil))))\n",
        &[],
        "3\n",
    );
}

#[test]
fn optimized_native_binary_detects_arithmetic_overflow() {
    let root = tempdir().unwrap();
    let source = root.path().join("main.synapse");
    let bin = root.path().join("demo");
    fs::write(&source, "function main(Int n) -> Int\n  returns n + 1").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_cortex"))
        .arg("compile")
        .arg(&source)
        .arg("-o")
        .arg(&bin)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    expect_output(Command::new(&bin).arg("41"), "42\n");
    let overflow = Command::new(bin).arg(i64::MAX.to_string()).output().unwrap();
    assert!(!overflow.status.success());
    assert!(String::from_utf8_lossy(&overflow.stderr).contains("overflow"));
}
