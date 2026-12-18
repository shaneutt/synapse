//! Project builds through the Axon CLI with isolated compiler and model fixtures.

#![cfg(unix)]

use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    process::{Command, Output},
};

/// An isolated project and its private executable search path.
struct Project(tempfile::TempDir);

impl Project {
    /// Creates a project with a model stub that records every invocation.
    fn new(entry: &str) -> Self {
        let project = Self(tempfile::tempdir().unwrap());
        project.configure("demo", entry);
        project.script(
            "claude",
            "#!/bin/sh\nprintf 'call\\n' >> claude.log\ncase \"$2\" in\n  *'Synapse MODULE named'*) exec cat module.response;;\nesac\nexec cat main.response\n",
        );
        project
    }

    /// Writes a fixture relative to the project directory.
    fn write(&self, path: &str, contents: &str) {
        let path = self.0.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    /// Selects a project name and entry.
    fn configure(&self, name: &str, entry: &str) {
        self.write(
            "synapse.toml",
            &format!("[project]\nname = \"{name}\"\nversion = \"0.1.0\"\n[build]\nentry = \"{entry}\"\n"),
        );
    }

    /// Installs an executable in the project's private search path.
    fn script(&self, name: &str, script: &str) {
        let path = format!("bin/{name}");
        self.write(&path, script);
        fs::set_permissions(self.0.path().join(path), fs::Permissions::from_mode(0o700)).unwrap();
    }

    /// Runs Axon with no access to the real model executable.
    fn axon(&self, args: &[&str]) -> Output {
        let inherited_path = env::var_os("PATH").unwrap();
        let path = env::join_paths(std::iter::once(self.0.path().join("bin")).chain(env::split_paths(&inherited_path)))
            .unwrap();
        Command::new(env!("CARGO_BIN_EXE_axon"))
            .current_dir(self.0.path())
            .env("PATH", path)
            .env("TMPDIR", self.0.path())
            .env("PROJECT_TEST_ORIGINAL_PATH", inherited_path)
            .args(args)
            .output()
            .unwrap()
    }

    /// Asserts a command succeeded and produced the expected stdout.
    fn succeeds(&self, args: &[&str], stdout: &[u8]) {
        let result = self.axon(args);
        assert!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(result.stdout, stdout);
    }

    /// Checks whether a path exists in the project.
    fn exists(&self, path: &str) -> bool {
        self.0.path().join(path).exists()
    }
}

/// A template-only program whose result changes after editing the intent.
fn math(intent: &str) -> String {
    format!("module math:\n  capability main:\n    input: Int n\n    output: Int\n    intent: compute {intent} of n\n")
}

#[test]
fn filters_with_different_predicates_take_different_expansion_paths() {
    let project = Project::new("main.synapse");
    let positive = "module selection:
  capability keep:
    input: List<Int> xs
    output: List<Int>
    intent: filter the list to keep only positive integers";
    let expand = ["expand", "selection.intent", "--no-llm"];
    project.write("selection.intent", positive);
    let supported = project.axon(&expand);
    assert!(supported.status.success(), "{supported:?}");
    project.write("selection.intent", &positive.replace("positive", "negative"));
    let rejected = project.axon(&expand);
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("no template matches intent"));
    assert!(!project.exists("claude.log"));

    project.write(
        "main.response",
        "function keep(List<Int> xs) -> List<Int>
  returns match xs
    when Nil -> Nil
    when Cons(x, rest) -> match x < 0
      when true -> Cons(x, keep(rest))
      otherwise -> keep(rest)",
    );
    let generated = project.axon(&["expand", "selection.intent"]);
    assert!(generated.status.success(), "{generated:?}");
    assert_eq!(
        fs::read_to_string(project.0.path().join("claude.log")).unwrap(),
        "call\n"
    );
    let main = "
function main(Int mode) -> List<Int>
  returns match mode
    when 0 -> keep(Nil)
    otherwise -> keep(Cons(0 - 2, Cons(0, Cons(3, Nil))))
";
    for (code, expected) in [(supported.stdout, "[3]\n"), (generated.stdout, "[-2]\n")] {
        let mut source = String::from_utf8(code).unwrap();
        source.push_str(main);
        project.write("main.synapse", &source);
        project.succeeds(&["run", "--", "0"], b"[]\n");
        project.succeeds(&["run", "--", "1"], expected.as_bytes());
    }
}

#[test]
fn templates_and_pipelines_run_without_main_in_one_temporary_binary() -> std::io::Result<()> {
    let project = Project::new("src/lists.intent");
    let source = include_str!("../../examples/intent/modules/list_processing.intent");
    project.write("src/lists.intent", source);
    project.script(
        "rustc",
        "#!/bin/sh\necho compile >> rustc.log\nPATH=\"$PROJECT_TEST_ORIGINAL_PATH\" exec rustc \"$@\"\n",
    );
    let passed = project.axon(&["test", "--no-llm"]);
    assert!(passed.status.success(), "{passed:?}");
    assert!(String::from_utf8_lossy(&passed.stderr).contains("4 examples passed"));
    assert_eq!(fs::read_to_string(project.0.path().join("rustc.log"))?, "compile\n");
    assert!(!project.exists("target"));
    assert!(!project.exists(".synapse-cache/manifest.toml"));

    project.write("src/lists.intent", &source.replace("-> 3", "-> 4"));
    project.succeeds(&["check", "--no-llm"], b"");
    let failed = project.axon(&["test", "--no-llm"]);
    assert!(!failed.status.success());
    let errors = String::from_utf8_lossy(&failed.stderr);
    assert!(errors.contains("double_then_count([3, -2, 0]) -> 4"), "{errors}");
    assert!(errors.contains("actual 3"), "{errors}");
    assert!(!project.exists("target"));
    assert!(!project.exists("claude.log"));
    Ok(())
}

#[test]
fn checked_model_output_can_fail_examples_and_correct_output_passes() -> std::io::Result<()> {
    let source = "module selection:
  capability keep:
    input: List<Int> xs
    output: List<Int>
    intent: filter negative integers
    examples:
      - keep([-2, 0, 3]) -> [-2]
      - keep([]) -> []";
    let implementation = "function keep(List<Int> xs) -> List<Int>
  returns match xs
    when Nil -> Nil
    when Cons(x, rest) -> match x < 0
      when true -> Cons(x, keep(rest))
      otherwise -> keep(rest)";
    let wrong = Project::new("src/selection.intent");
    wrong.write("src/selection.intent", source);
    wrong.write("main.response", &implementation.replace("x < 0", "x > 0"));
    wrong.succeeds(&["check"], b"");
    let failed = wrong.axon(&["test"]);
    assert!(!failed.status.success());
    let errors = String::from_utf8_lossy(&failed.stderr);
    assert!(
        errors.contains("src/selection.intent:7:7: expected keep([-2, 0, 3]) -> [-2]"),
        "{errors}"
    );
    assert!(errors.contains("actual [3]"), "{errors}");
    assert_eq!(fs::read_to_string(wrong.0.path().join("claude.log"))?, "call\n");

    let correct = Project::new("src/selection.intent");
    correct.write("src/selection.intent", source);
    correct.write("main.response", implementation);
    correct.succeeds(&["test"], b"");
    assert_eq!(fs::read_to_string(correct.0.path().join("claude.log"))?, "call\n");
    Ok(())
}

#[test]
fn main_and_escaped_names_accept_nested_lists_and_quoted_strings() {
    let project = Project::new("src/data.intent");
    let source = r#"module data:
  capability main:
    input: Int n
    output: Int
    intent: factorial
    examples:
      - main(4) -> 24
  capability reverse:
    input: List<List<String>> xs
    output: List<List<String>>
    intent: reverse list
    examples:
      - reverse([[], ["a, b", "café\n\"\\\t\r\0"]]) -> [["a, b", "café\n\"\\\t\r\0"], []]
      - reverse([[]]) -> [[]]
      - reverse([]) -> []
  pipeline type:
    reverse(items)
    examples:
      - type([["a, b"]]) -> [["a, b"]]
  pipeline synapse_main:
    reverse(items)
    examples:
      - synapse_main([["a"], ["b"]]) -> [["b"], ["a"]]"#;
    project.write("src/data.intent", source);
    project.succeeds(&["test", "--no-llm"], b"");

    project.write(
        "src/data.intent",
        &source.replace(r#"-> [["a, b"]]"#, r#"-> [["a", "b"]]"#),
    );
    let failed = project.axon(&["test", "--no-llm"]);
    assert!(!failed.status.success());
    let errors = String::from_utf8_lossy(&failed.stderr);
    assert!(errors.contains(r#"type([["a, b"]]) -> [["a", "b"]]"#), "{errors}");
    assert!(errors.contains(r#"actual [["a, b"]]"#), "{errors}");
    assert!(!project.exists("claude.log"));
}

#[test]
fn scalar_examples_compare_results_independently_of_printed_output() {
    let project = Project::new("src/scalars.intent");
    project.write(
        "src/scalars.intent",
        r#"module data:
  capability show:
    input: Int n, Bool enabled, String text
    output: String
    intent: return the supplied string
    examples:
      - show(-9223372036854775808, true, "hello\n\"world\"") -> "hello\n\"world\"""#,
    );
    project.write(
        "main.response",
        r#"import builtins
function show(Int n, Bool enabled, String text) -> String
  value _ = print("noise")
  returns text"#,
    );
    project.succeeds(&["test"], b"");
}

#[test]
fn crashing_examples_fail_without_stopping_later_cases_or_replacing_a_build() -> std::io::Result<()> {
    let project = Project::new("src/main.intent");
    project.write(
        "src/main.intent",
        &format!(
            "{}    examples:\n      - main(21) -> 0\n      - main(5) -> 125",
            math("factorial")
        ),
    );
    project.succeeds(&["run", "--no-llm", "--", "5"], b"120\n");
    let executable = project.0.path().join("target/bin/demo");
    let manifest = project.0.path().join(".synapse-cache/manifest.toml");
    let before = (fs::read(&executable)?, fs::read(&manifest)?);

    let failed = project.axon(&["test", "--no-llm"]);
    assert!(!failed.status.success());
    let errors = String::from_utf8_lossy(&failed.stderr);
    assert!(errors.contains("main(21) -> 0"), "{errors}");
    assert!(errors.contains("overflow"), "{errors}");
    assert!(errors.contains("main(5) -> 125"), "{errors}");
    assert!(errors.contains("actual 120"), "{errors}");
    assert_eq!((fs::read(executable)?, fs::read(manifest)?), before);
    Ok(())
}

#[test]
fn absent_examples_are_reported_before_generation_or_compilation() {
    let project = Project::new("src/input.intent");
    for (entry, source) in [
        ("src/input.synapse", "function main() -> Int\n  returns 1"),
        (
            "src/input.intent",
            "module demo:\n  capability answer:\n    output: Int\n    intent: say hello",
        ),
        ("src/input.intent", "application demo:\n  intent: do something"),
    ] {
        project.configure("demo", entry);
        project.write(entry, source);
        let failed = project.axon(&["test"]);
        assert!(!failed.status.success());
        let errors = String::from_utf8_lossy(&failed.stderr);
        assert!(errors.contains(entry) && errors.contains("examples"), "{errors}");
    }
    assert!(!project.exists("claude.log"));
    assert!(!project.exists(".synapse-cache"));
    assert!(!project.exists("target"));
}

#[test]
fn check_and_failed_compilation_do_not_certify_an_old_binary() {
    let project = Project::new("src/main.intent");
    project.write("src/main.intent", &math("factorial"));
    project.succeeds(&["run", "--no-llm", "--", "5"], b"120\n");
    project.write("src/main.intent", &math("fibonacci"));
    project.succeeds(&["check", "--no-llm"], b"");
    project.succeeds(&["run", "--no-llm", "--", "5"], b"5\n");

    project.write("src/main.intent", &math("factorial"));
    project.script("rustc", "#!/bin/sh\nexit 17\n");
    let result = project.axon(&["build", "--no-llm"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("rustc compilation failed"));
    fs::remove_file(project.0.path().join("bin/rustc")).unwrap();
    project.succeeds(&["run", "--no-llm", "--", "5"], b"120\n");
    assert!(!project.exists("claude.log"));
}

#[test]
fn build_tracks_entry_and_name_and_sibling_sources() {
    let project = Project::new("a/main.synapse");
    project.write("a/main.synapse", "function main() -> Int\n  returns 1\n");
    project.write("b/main.synapse", "function main() -> Int\n  returns 2\n");
    project.succeeds(&["run"], b"1\n");
    project.configure("demo", "b/main.synapse");
    project.succeeds(&["run"], b"2\n");
    project.configure("demo", "a/main.synapse");
    project.succeeds(&["run"], b"1\n");
    project.configure("renamed", "a/main.synapse");
    project.succeeds(&["run"], b"1\n");
    assert!(project.exists("target/bin/renamed"));

    project.write("a/helper.synapse", "pub function answer() -> Int\n  returns 3\n");
    project.write(
        "a/main.synapse",
        "import helper\nfunction main() -> Int\n  returns helper.answer()\n",
    );
    project.succeeds(&["run"], b"3\n");
    project.write("a/helper.synapse", "pub function answer() -> Int\n  returns 4\n");
    project.succeeds(&["run"], b"4\n");
    fs::remove_file(project.0.path().join("a/helper.synapse")).unwrap();
    assert!(!project.axon(&["build"]).status.success());
}

#[test]
fn bytes_changed_during_compilation_do_not_certify_the_old_binary() {
    let project = Project::new("src/main.synapse");
    project.write("src/main.synapse", "function main() -> Int\n  returns 1\n");
    project.write("updated.synapse", "function main() -> Int\n  returns 2\n");
    project.script(
        "rustc",
        "#!/bin/sh\nset -e\ncp updated.synapse src/main.synapse\ntouch compiler-ran\nPATH=\"$PROJECT_TEST_ORIGINAL_PATH\" exec rustc \"$@\"\n",
    );
    // A build may deliberately reject a source change during compilation.
    let _result = project.axon(&["build"]);
    assert!(project.exists("compiler-ran"));
    fs::remove_file(project.0.path().join("bin/rustc")).unwrap();
    project.succeeds(&["run"], b"2\n");
}

#[test]
fn application_no_llm_rejects_model_expansion_on_cold_and_warm_paths() {
    let project = Project::new("main.intent");
    project.write(
        "main.intent",
        include_str!("../../examples/intent/applications/app_factorial.intent"),
    );
    project.write("main.response", "function main() -> Int\n  returns 1\n");
    for command in ["build", "check", "run"] {
        assert!(!project.axon(&[command, "--no-llm"]).status.success());
    }
    assert!(!project.exists("claude.log"));
    project.succeeds(&["run"], b"1\n");
    for command in ["build", "check", "run"] {
        assert!(!project.axon(&[command, "--no-llm"]).status.success());
    }
    assert_eq!(
        fs::read_to_string(project.0.path().join("claude.log")).unwrap(),
        "call\n"
    );
}

#[test]
fn equal_stem_intent_entries_reuse_only_their_own_expansions() {
    let project = Project::new("a/main.intent");
    let intent = include_str!("../../examples/intent/applications/app_factorial.intent");
    project.write("a/main.intent", intent);
    project.write("b/main.intent", &intent.replace("of 10", "of 11"));
    project.write("main.response", "function main() -> Int\n  returns 10\n");
    project.succeeds(&["check"], b"");
    project.configure("demo", "b/main.intent");
    project.write("main.response", "function main() -> Int\n  returns 11\n");
    project.succeeds(&["check"], b"");
    project.configure("demo", "a/main.intent");
    project.succeeds(&["run"], b"10\n");
    assert_eq!(
        fs::read_to_string(project.0.path().join("claude.log")).unwrap(),
        "call\ncall\n"
    );
}

#[test]
fn generated_module_survives_check_then_build_and_matches_a_cold_build() {
    for check_first in [false, true] {
        let project = Project::new("main.intent");
        project.write(
            "main.intent",
            include_str!("../../examples/intent/applications/app_math_module.intent"),
        );
        project.write("module.response", "pub function calculate() -> Int\n  returns 42\n");
        project.write(
            "main.response",
            "import calculator\nfunction main() -> Int\n  returns calculator.calculate()\n",
        );
        if check_first {
            project.succeeds(&["check"], b"");
        }
        project.succeeds(&["run"], b"42\n");
        project.succeeds(&["run"], b"42\n");
        assert!(project.exists("target/synapse/calculator.synapse"));
        assert_eq!(
            fs::read_to_string(project.0.path().join("claude.log")).unwrap(),
            "call\ncall\n"
        );
    }
}

#[test]
fn run_passes_flags_and_positionals_to_a_generated_application() {
    let project = Project::new("main.intent");
    project.write(
        "main.intent",
        "application demo:\n  args:\n    positional: city String\n    flag: --port Int default 8080\n  capabilities:\n    builtins: import\n  intent:\n    description: return a supplied port\n    properties:\n      - uses builtins to compare the city\n",
    );
    project.write(
        "main.response",
        "function main(Int port, String city) -> Int\n  returns match city == \"New York\"\n    when true -> port\n    otherwise -> 0\n",
    );
    project.succeeds(&["run", "--", "New York", "--port", "9000"], b"9000\n");
    project.succeeds(&["run", "--", "New York"], b"8080\n");
}

#[test]
fn optimized_project_keeps_integer_overflow_checks() {
    let project = Project::new("src/main.synapse");
    project.write("src/main.synapse", "function main(Int n) -> Int\n  returns n + 1");
    project.succeeds(&["run", "41"], b"42\n");
    let overflow = project.axon(&["run", &i64::MAX.to_string()]);
    assert!(!overflow.status.success());
    assert!(String::from_utf8_lossy(&overflow.stderr).contains("overflow"));
}
