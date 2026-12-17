//! Integration tests for the cortex compiler pipeline.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

// ---------------------------------------------------------------------------
// Test Utilities
// ---------------------------------------------------------------------------

/// Returns the workspace root (one level up from cortex's `CARGO_MANIFEST_DIR`).
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_owned()
}

/// Compiles a `.synapse` file to a binary via cortex, runs it,
/// and returns stdout.
fn compile_and_run(rel_path: &str) -> String {
    let source_path = workspace_root().join(rel_path);
    let source =
        fs::read_to_string(&source_path).unwrap_or_else(|e| panic!("cannot read {}: {e}", source_path.display()));

    let tokens = cortex::lexer::lex(&source).unwrap_or_else(|e| panic!("lex error: {e}"));
    let ast = cortex::parser::parse(&tokens).unwrap_or_else(|e| panic!("parse error: {e}"));
    let typed = cortex::checker::check(&ast).unwrap_or_else(|e| panic!("type error: {e}"));
    let rust = cortex::emitter::emit(&typed);

    let dir = tempfile::tempdir().unwrap();
    let tmp_rs = dir.path().join("program.rs");
    let tmp_bin = dir.path().join("program");
    fs::write(&tmp_rs, &rust).unwrap();

    let status = Command::new("rustc")
        .arg(&tmp_rs)
        .arg("-o")
        .arg(&tmp_bin)
        .status()
        .expect("failed to run rustc");
    assert!(status.success(), "rustc failed for {rel_path}.\nEmitted Rust:\n{rust}");

    let output = Command::new(&tmp_bin).output().expect("failed to run binary");
    assert!(output.status.success(), "binary failed for {rel_path}");

    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn factorial() {
    let result = compile_and_run("tests/programs/factorial.synapse");
    assert_eq!(result, "3628800", "10! = 3628800");
}

#[test]
fn fibonacci() {
    let result = compile_and_run("tests/programs/fibonacci.synapse");
    assert_eq!(result, "55", "fib(10) = 55");
}

#[test]
fn list_length() {
    let result = compile_and_run("tests/programs/list_length.synapse");
    assert_eq!(result, "3", "length([1,2,3]) = 3");
}

#[test]
fn list_sum() {
    let result = compile_and_run("tests/programs/list_sum.synapse");
    assert_eq!(result, "15", "sum([1,2,3,4,5]) = 15");
}

#[test]
fn cortex_cli_check() {
    let bin = Path::new(env!("CARGO_BIN_EXE_cortex"));
    let prog = workspace_root().join("tests/programs/factorial.synapse");
    let status = Command::new(bin)
        .args(["check", &prog.to_string_lossy()])
        .status()
        .expect("failed to run cortex");
    assert!(status.success(), "cortex check should pass");
}

#[test]
fn cortex_cli_emit() {
    let bin = Path::new(env!("CARGO_BIN_EXE_cortex"));
    let prog = workspace_root().join("tests/programs/factorial.synapse");
    let output = Command::new(bin)
        .args(["emit", &prog.to_string_lossy()])
        .output()
        .expect("failed to run cortex");
    assert!(output.status.success(), "cortex emit should pass");
    let rust = String::from_utf8(output.stdout).unwrap();
    assert!(rust.contains("fn factorial"), "should contain function");
}

#[test]
fn multifile_compiles_and_runs() {
    let example_dir = workspace_root().join("examples/synapse/multifile");

    let math_source = fs::read_to_string(example_dir.join("math.synapse")).expect("cannot read math.synapse");
    let math_tokens = cortex::lexer::lex(&math_source).expect("lex math");
    let math_ast = cortex::parser::parse(&math_tokens).expect("parse math");
    let math_typed = cortex::checker::check(&math_ast).expect("check math");
    let math_api = cortex::module::extract_api("math", &math_typed);
    let math_rust = cortex::emitter::emit(&math_typed);

    let mut modules = HashMap::new();
    modules.insert("math".to_owned(), math_api);

    let main_source = fs::read_to_string(example_dir.join("main.synapse")).expect("cannot read main.synapse");
    let main_tokens = cortex::lexer::lex(&main_source).expect("lex main");
    let main_ast = cortex::parser::parse(&main_tokens).expect("parse main");
    let main_typed = cortex::checker::check_with_modules(&main_ast, &modules).expect("check main with modules");
    let main_rust = cortex::emitter::emit(&main_typed);

    let dir = tempfile::tempdir().unwrap();
    let tmp_dir = dir.path();

    fs::write(tmp_dir.join("math.rs"), &math_rust).unwrap();
    fs::write(tmp_dir.join("main.rs"), &main_rust).unwrap();

    let tmp_bin = tmp_dir.join("program");
    let status = Command::new("rustc")
        .arg(tmp_dir.join("main.rs"))
        .arg("-o")
        .arg(&tmp_bin)
        .status()
        .expect("failed to run rustc");
    assert!(
        status.success(),
        "rustc failed for multifile.\nmath.rs:\n{math_rust}\nmain.rs:\n{main_rust}"
    );

    let output = Command::new(&tmp_bin).output().expect("failed to run binary");
    assert!(output.status.success(), "multifile binary failed");

    let result = String::from_utf8(output.stdout).unwrap().trim().to_owned();
    assert_eq!(result, "3628800", "math.factorial(10) = 3628800");
}

#[test]
fn simultaneous_compiles_keep_inputs_private() {
    let dir = tempfile::tempdir().unwrap();
    let shared = dir.path().join("tmp");
    fs::create_dir(&shared).unwrap();
    let sentinel = shared.join("synapse_output.rs");
    fs::write(&sentinel, "unchanged").unwrap();
    let mut children = Vec::new();
    for value in [1, 2] {
        let source = dir.path().join(format!("case{value}.synapse"));
        let binary = dir.path().join(format!("bin{value}"));
        fs::write(&source, format!("function main() -> Int\n  returns {value}\n")).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_cortex"))
            .env("TMPDIR", &shared)
            .arg("compile")
            .arg(source)
            .arg("-o")
            .arg(&binary)
            .spawn()
            .unwrap();
        children.push((child, binary, value));
    }
    for (mut child, binary, value) in children {
        assert!(child.wait().unwrap().success());
        let output = Command::new(binary).output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, format!("{value}\n").as_bytes());
    }
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "unchanged");
    assert_eq!(fs::read_dir(shared).unwrap().count(), 1);
}
