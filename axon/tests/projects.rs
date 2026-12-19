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

    /// Verify the chosen expansion route as well as the test result.
    fn expect_test(&self, args: &[&str], success: bool, message: &str) {
        let result = self.axon(args);
        assert_eq!(result.status.success(), success, "{args:?}: {result:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(message),
            "{args:?}: {result:?}"
        );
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
fn only_complete_passes_are_replayable_across_failed_regeneration_and_force() -> std::io::Result<()> {
    let project = Project::new("main.intent");
    project.write(
        "main.intent",
        include_str!("../../examples/intent/applications/app_math_module.intent"),
    );
    project.write("module.response", "pub function calculate() -> Int\n  returns 42");
    project.write(
        "main.response",
        "import calculator\nfunction main() -> Int\n  returns calculator.calculate()",
    );
    let cases = "[[application]]\nstdout=\"42\\n\"\nstderr=''\nstatus=0\nenv={TOKEN='fixture-secret'}";
    project.write("examples.toml", cases);
    let root = project.0.path();
    let file = format!("{}.toml", axon::cache::hash_string("main.intent"));
    let checked = root.join(".synapse-cache/expanded").join(&file);
    let passed = root.join(".synapse-cache/passed").join(&file);
    let calls = || fs::read_to_string(root.join("claude.log")).unwrap().lines().count();

    project.succeeds(&["check"], b"");
    assert!(checked.is_file() && !passed.exists());
    project.expect_test(&["test", "--replay"], false, "no intact passing expansion");
    assert_eq!(calls(), 2);
    project.expect_test(&["test"], true, "expansion cache hit");
    assert_eq!(calls(), 2);

    let saved = fs::read_to_string(&passed)?;
    assert!(!saved.contains("fixture-secret"));
    let record = saved.parse::<toml::Table>().unwrap();
    assert!(record["main"].as_str().unwrap().contains("calculator.calculate()"));
    assert!(record["modules"]["calculator"].as_str().unwrap().contains("returns 42"));
    assert_eq!(
        record["passed"]["examples_toml"].as_str().unwrap(),
        axon::cache::hash_string(cases)
    );
    let hashes = &record["inputs"]["output"];
    assert_eq!(
        hashes["expansion"].as_str().unwrap(),
        axon::cache::hash_file(&checked).unwrap()
    );
    assert_eq!(hashes["binary"].as_str().unwrap().len(), 64);

    project.write("module.response", "pub function calculate() -> Int\n  returns 9");
    project.expect_test(&["test", "--fresh", "--repair"], false, "fresh expansion");
    assert_eq!(calls(), 4);
    project.expect_test(&["test"], false, "expansion cache hit");
    project.expect_test(&["test", "--replay"], true, "replaying saved expansion");
    assert_eq!(calls(), 4);
    assert_eq!(fs::read_to_string(&passed)?, saved);

    project.write("examples.toml", &cases.replace("42", "9"));
    project.expect_test(&["test", "--replay"], false, "stdout expected");
    assert_eq!(calls(), 4);
    project.write("examples.toml", cases);
    project.script("claude", "#!/bin/sh\necho call >> claude.log\nexit 1\n");
    assert!(!project.axon(&["build", "--force"]).status.success());
    assert!(!checked.exists());
    project.expect_test(&["test", "--replay"], true, "1 example passed");
    project.expect_test(&["test"], false, "fresh expansion");
    assert_eq!(calls(), 6);
    assert_eq!(fs::read_to_string(&passed)?, saved);

    fs::write(&passed, saved.replace("returns 42", "returns 43"))?;
    project.expect_test(&["test", "--replay"], false, "no intact passing expansion");
    assert_eq!(calls(), 6);
    Ok(())
}

#[test]
fn current_cases_and_dependencies_are_checked_on_every_run() -> std::io::Result<()> {
    let project = Project::new("main.intent");
    project.write("main.intent", "application demo:\n  capabilities:\n    service: import\n  intent:\n    description: ask service\n    properties:\n      - uses service to compute an answer");
    project.write("src/service.synapse", "pub function answer() -> Int\n  returns 1");
    project.write(
        "main.response",
        "import service\nfunction main() -> Int\n  returns service.answer()",
    );
    let cases = "[[application]]\nstdout=\"1\\n\"\nstderr=''\nstatus=0";
    project.write("examples.toml", cases);
    project.expect_test(&["test"], true, "fresh expansion");
    project.write("examples.toml", &cases.replace("1", "2"));
    project.expect_test(&["test"], false, "expansion cache hit");
    project.write("examples.toml", cases);
    project.write("src/service.synapse", "pub function answer() -> Int\n  returns 2");
    project.expect_test(&["test"], false, "fresh expansion");
    project.expect_test(&["test", "--replay"], false, "stdout expected");
    project.write("src/service.synapse", "pub function renamed() -> Int\n  returns 1");
    project.expect_test(&["test", "--replay"], false, "answer");
    assert_eq!(fs::read_to_string(project.0.path().join("claude.log"))?, "call\ncall\n");
    Ok(())
}

#[test]
fn generation_settings_and_current_signatures_control_reuse() -> std::io::Result<()> {
    let project = Project::new("main.intent");
    let source = format!("{}    examples:\n      - main(3) -> 6", math("factorial"));
    project.write("main.intent", &source);
    project.write("main.response", "function main(Int n) -> Int\n  returns 6");
    let pinned = ["test", "--model", "a", "--no-templates"];
    project.expect_test(&pinned, true, "fresh expansion");
    project.write("main.response", "function main(Int n) -> Int\n  returns n");
    project.expect_test(&pinned, true, "expansion cache hit");
    project.expect_test(&["test", "--model", "b", "--no-templates"], false, "fresh expansion");
    project.expect_test(&["test", "--model", "b"], true, "fresh expansion");
    project.expect_test(&["test", "--no-llm"], true, "fresh expansion");
    project.write("main.intent", &source.replace("-> 6", "-> 7"));
    project.expect_test(&["test", "--replay"], false, "actual 6");
    project.expect_test(&["test", "--no-llm"], false, "fresh expansion");
    project.write("main.intent", &source.replace("Int n", "Int x"));
    project.expect_test(&["test", "--replay"], false, "signature mismatch");
    assert_eq!(fs::read_to_string(project.0.path().join("claude.log"))?, "call\ncall\n");
    Ok(())
}

#[test]
fn a_failed_fresh_request_cannot_silently_reuse_an_old_binary_or_expansion() {
    let project = Project::new("main.intent");
    project.write("main.intent", "application demo:\n  intent: return seven");
    project.write("main.response", "function main() -> Int\n  returns 7");
    project.write("examples.toml", "[[application]]\nstdout=\"7\\n\"\nstderr=''\nstatus=0");
    project.succeeds(&["run"], b"7\n");
    project.succeeds(&["test"], b"");
    project.script("claude", "#!/bin/sh\nexit 1\n");
    project.expect_test(&["test", "--fresh"], false, "fresh expansion");
    project.expect_test(&["test", "--replay"], true, "replaying saved expansion");
    for command in ["run", "check", "test"] {
        assert!(!project.axon(&[command]).status.success(), "{command}");
    }
    for other in ["--no-llm", "--no-templates", "--fresh", "--repair"] {
        assert_eq!(project.axon(&["test", "--replay", other]).status.code(), Some(2));
    }
}

#[test]
fn passing_record_uses_the_cases_read_before_compilation() -> std::io::Result<()> {
    let project = Project::new("main.intent");
    let cases = "[[application]]\nstdout=\"7\\n\"\nstderr=''\nstatus=0";
    project.write("main.intent", "application demo:\n  intent: return seven");
    project.write("main.response", "function main() -> Int\n  returns 7");
    project.write("examples.toml", cases);
    project.write("next.toml", &cases.replace("7", "8"));
    project.script(
        "rustc",
        "#!/bin/sh\nset -e\ncp next.toml examples.toml\nPATH=\"$PROJECT_TEST_ORIGINAL_PATH\" exec rustc \"$@\"\n",
    );
    project.succeeds(&["test"], b"");
    let path = format!(".synapse-cache/passed/{}.toml", axon::cache::hash_string("main.intent"));
    let saved = fs::read_to_string(project.0.path().join(path))?;
    assert!(saved.contains(&axon::cache::hash_string(cases)));
    project.expect_test(&["test", "--replay"], false, "stdout expected");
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
    for command in ["build", "check", "run", "test"] {
        assert!(!project.axon(&[command, "--no-llm"]).status.success());
    }
    assert!(!project.exists("claude.log"));
    project.succeeds(&["run"], b"1\n");
    for command in ["build", "check", "run", "test"] {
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

#[test]
fn application_cases_run_the_wrapper_with_local_services_and_compare_all_outputs() -> std::io::Result<()> {
    let project = Project::new("src/main.intent");
    project.write(
        "src/main.intent",
        "application demo:
  args:
    flag: --bonus Int default 5
    positional: city String
  environment:
    - Int offset from PROJECT_TEST_ORIGINAL_PATH default 2
  capabilities:
    builtins: import
    scale: import
  intent:
    description: print a report and return the total
    properties:
      - uses builtins to look up the city
      - uses scale to add the bonus and offset",
    );
    project.write(
        "src/scale.synapse",
        "pub function total(Int x, Int y) -> Int\n  returns x + y",
    );
    project.write(
        "main.response",
        "import builtins
import scale
function main(Int bonus, String city, Int offset) -> Int
  value _ = print(http_get(city))
  returns scale.total(bonus, offset)",
    );
    project.script("curl", "#!/bin/sh\n[ \"$3\" = 'New York' ] && printf clear\n");
    project.script(
        "claude",
        "#!/bin/sh\nprintf '%s' \"$2\" > prompt\nexec cat main.response\n",
    );
    let cases = r#"[[application]]
args = ["New York", "--bonus", "8"]
env = { PATH = "bin", PROJECT_TEST_ORIGINAL_PATH = "10", FIXTURE = "case-only" }
stdout = "clear\n18\n"
stderr = ""
status = 0

[[application]]
args = ["New York"]
env = { PATH = "bin" }
stdout = "clear\n7\n"
stderr = ""
status = 0

[[application]]
args = ["--bonus"]
stdout = ""
stderr = "missing value for --bonus\n"
status = 1
"#;
    project.write("examples.toml", cases);
    let passed = project.axon(&["test"]);
    assert!(passed.status.success(), "{passed:?}");
    assert!(String::from_utf8_lossy(&passed.stderr).contains("3 examples passed"));
    assert!(!fs::read_to_string(project.0.path().join("prompt"))?.contains("case-only"));
    assert!(!project.exists("target"));
    assert!(!project.exists(".synapse-cache/manifest.toml"));

    project.write(
        "examples.toml",
        &cases.replace("missing value for --bonus", "missing required argument: city"),
    );
    let wrong = project.axon(&["test"]);
    assert!(!wrong.status.success());
    let errors = String::from_utf8_lossy(&wrong.stderr);
    assert!(errors.contains("application #3: stderr expected"), "{errors}");
    assert!(errors.contains(r#"actual "missing value for --bonus\n""#), "{errors}");
    assert!(!errors.contains("expected exit"), "{errors}");
    assert!(!errors.contains("case-only"), "{errors}");

    project.write(
        "examples.toml",
        &cases
            .replace(r#"clear\n18\n"#, r#"clear\n18"#)
            .replace("status = 1", "status = 0"),
    );
    let wrong = project.axon(&["test"]);
    assert!(!wrong.status.success());
    let errors = String::from_utf8_lossy(&wrong.stderr);
    assert!(errors.contains("application #1: stdout expected"), "{errors}");
    assert!(errors.contains("application #3: expected exit 0"), "{errors}");
    assert!(!project.exists("target"));
    Ok(())
}

#[test]
fn invalid_project_cases_fail_before_generation() {
    let project = Project::new("main.intent");
    let module = "module demo:\n  capability keep:\n    input: Int n\n    output: Int\n    intent: compute a value";
    let app = "application demo:\n  intent: do something";
    let filter = "[[filter]]\nfunction='keep'\npredicate='positive'\nseed=12";
    let cli = "[[application]]\nstatus=1\nstdout=''\nstderr=''";
    for (entry, cases) in [
        (app, filter.to_owned()),
        (module, cli.to_owned()),
        (module, filter.to_owned()),
        (module, filter.replace("keep", "unknown")),
        (module, filter.replace("positive", "zero")),
        (app, format!("{cli}\nstder='misspelled'")),
        (app, format!("{cli}\nenv={{'bad=key'='error'}}")),
        (app, format!("{cli}\nargs=[\"\\u0000\"]")),
        (app, "[[application]]\nstatus=0".to_owned()),
        (app, "unknown=[]".to_owned()),
    ] {
        project.write("main.intent", entry);
        project.write("examples.toml", &cases);
        let failed = project.axon(&["test"]);
        assert!(!failed.status.success(), "{cases}");
        assert!(
            String::from_utf8_lossy(&failed.stderr).contains("examples.toml"),
            "{failed:?}"
        );
    }
    assert!(!project.exists("claude.log"));
}

#[test]
fn filter_properties_run_alongside_examples_on_capabilities_and_pipelines() {
    let project = Project::new("main.intent");
    project.write(
        "main.intent",
        "module demo:
  capability keep:
    input: List<Int> xs
    output: List<Int>
    intent: filter positive integers
    examples:
      - keep([0, 4]) -> [4]
  pipeline select:
    keep(xs)",
    );
    let filter = "[[filter]]\nfunction='keep'\npredicate='positive'\nseed=0";
    project.write(
        "examples.toml",
        &format!("{filter}\n{}", filter.replace("keep", "select")),
    );
    let passed = project.axon(&["test", "--no-llm"]);
    assert!(passed.status.success(), "{passed:?}");
    assert!(String::from_utf8_lossy(&passed.stderr).contains("21 examples passed"));
    assert!(!project.exists("claude.log"));
}

#[test]
fn filter_properties_reject_wrong_membership_omission_deduplication_and_reordering() {
    let source = "module demo:
  capability keep:
    input: List<Int> xs
    output: List<Int>
    intent: retain strictly negative values";
    let filter = "[[filter]]\nfunction='keep'\npredicate='negative'\nseed=42";
    let keep = "function keep(List<Int> xs) -> List<Int>
  returns match xs
    when Nil -> Nil
    when Cons(x, rest) -> match x < 0
      when true -> Cons(x, keep(rest))
      otherwise -> keep(rest)";
    let distinct = "function distinct(List<Int> xs, Int last) -> List<Int>
  returns match xs
    when Nil -> Nil
    when Cons(x, rest) -> match x < 0 && x != last
      when true -> Cons(x, distinct(rest, x))
      otherwise -> distinct(rest, last)
function keep(List<Int> xs) -> List<Int>
  returns distinct(xs, 0)";
    let reverse = "function collect(List<Int> xs, List<Int> acc) -> List<Int>
  returns match xs
    when Nil -> acc
    when Cons(x, rest) -> match x < 0
      when true -> collect(rest, Cons(x, acc))
      otherwise -> collect(rest, acc)
function keep(List<Int> xs) -> List<Int>
  returns collect(xs, Nil)";
    let good = Project::new("main.intent");
    good.write("main.intent", source);
    good.write("main.response", keep);
    good.write("examples.toml", filter);
    good.succeeds(&["test"], b"");

    for (implementation, reason) in [
        (
            keep.replace("x < 0", "x > 0"),
            "actual [3, 3, 7] contains a value outside the predicate",
        ),
        (
            keep.replace("Cons(x, keep(rest))", "keep(rest)"),
            "actual [], expected all matches in order",
        ),
        (distinct.to_owned(), "actual [-2, -1], expected all matches in order"),
        (reverse.to_owned(), "actual [-1, -2, -2], expected all matches in order"),
    ] {
        let project = Project::new("main.intent");
        project.write("main.intent", source);
        project.write("main.response", &implementation);
        project.write("examples.toml", filter);
        project.succeeds(&["check"], b"");
        let failed = project.axon(&["test", "--repair"]);
        assert!(!failed.status.success(), "{implementation}");
        assert_eq!(
            fs::read_to_string(project.0.path().join("claude.log")).unwrap(),
            "call\n"
        );
        let errors = String::from_utf8_lossy(&failed.stderr);
        assert!(errors.contains("seed 42: keep([3, -2, 0, 3, -2, 7, -1])"), "{errors}");
        assert!(errors.contains(reason), "{errors}");
    }
}

#[test]
fn application_examples_compile_project_relative_crates_outside_the_build_tree() -> std::io::Result<()> {
    let project = Project::new("src/main.intent");
    project.write(
        "src/main.intent",
        r#"application demo:
  capabilities:
    fixture_dep: import rust crate path "vendor/fixture_dep"
    service: import
  intent:
    description: get the fixture value
    properties:
      - uses service to read the value
      - uses fixture_dep for the offline implementation"#,
    );
    project.write(
        "vendor/fixture_dep/Cargo.toml",
        "[package]\nname='fixture_dep'\nversion='1.0.0'\nedition='2024'",
    );
    project.write("vendor/fixture_dep/src/lib.rs", "pub fn answer() -> i64 { 42 }");
    project.write("src/service.rs", "pub fn read() -> i64 { fixture_dep::answer() }");
    project.write(
        "main.response",
        "import service\nfunction main() -> Int\n  returns service.read()",
    );
    project.write(
        "examples.toml",
        "[[application]]\nstdout=\"42\\n\"\nstderr=''\nstatus=0",
    );
    project.write("target/bin/demo", "previous build");
    project.succeeds(&["test"], b"");
    assert_eq!(
        fs::read_to_string(project.0.path().join("target/bin/demo"))?,
        "previous build"
    );
    assert!(!project.exists("target/rust"));
    assert!(!project.exists(".synapse-cache/manifest.toml"));
    project.write("vendor/fixture_dep/src/lib.rs", "pub fn answer() -> i64 { 43 }");
    project.expect_test(&["test", "--replay"], false, "stdout expected");
    Ok(())
}

#[test]
fn expand_can_force_each_route_and_trace_success_and_failure_without_source() {
    let project = Project::new("math.intent");
    project.write(
        "math.intent",
        &format!("{}    examples:\n      - main(7) -> 5040\n", math("factorial")),
    );
    project.write("examples.toml", "hidden = 'private case'");
    project.script(
        "claude",
        r#"#!/bin/sh
set -eu
[ "$5" = "--model" ]
[ "$6" = "pinned-model" ]
printf '%s' "$2" > prompt
exec cat main.response
"#,
    );
    let load = |path: &str| {
        let text = fs::read_to_string(project.0.path().join(path)).unwrap();
        for secret in [
            "main(7) -> 5040",
            "private case",
            "returns n",
            "broken response",
            "REQUIRED EXAMPLES",
        ] {
            assert!(!text.contains(secret), "{text}");
        }
        text.parse::<toml::Table>().unwrap()
    };
    let template = project.axon(&["expand", "math.intent", "--no-llm", "--trace", "template.toml"]);
    assert!(template.status.success(), "{template:?}");
    assert!(!project.exists("prompt"));
    let trace = load("template.toml");
    assert_eq!(trace["success"].as_bool(), Some(true));
    let attempts = trace["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["template"].as_str(), Some("factorial"));

    let expand = |path| {
        project.axon(&[
            "expand",
            "math.intent",
            "--no-templates",
            "--model",
            "pinned-model",
            "--trace",
            path,
        ])
    };
    assert!(!expand("math.intent").status.success(), "refuse to overwrite input");
    assert!(!project.exists("prompt"));
    project.write("main.response", "function main(Int n) -> Int\n  returns n");
    let model = expand("model.toml");
    assert!(model.status.success(), "{model:?}");
    assert_ne!(model.stdout, template.stdout);
    let prompt = fs::read_to_string(project.0.path().join("prompt")).unwrap();
    assert!(prompt.contains("main(7) -> 5040"));
    assert!(!prompt.contains("private case"));
    let trace = load("model.toml");
    assert_eq!(trace["templates"].as_bool(), Some(false));
    let attempts = trace["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(attempt["provider"].as_str(), Some("claude"));
    assert_eq!(attempt["model"].as_str(), Some("pinned-model"));
    assert_eq!(attempt["outcome"].as_str(), Some("accepted"));
    assert_eq!(
        attempt["input_sha256"].as_str().unwrap(),
        axon::cache::hash_string(&prompt)
    );
    assert!(attempt.get("input_tokens").is_none());
    assert!(attempt["elapsed_us"].as_integer().unwrap() >= 0);

    project.write("main.response", "broken response");
    let failed = expand("failed.toml");
    assert!(!failed.status.success());
    assert!(failed.stdout.is_empty());
    let trace = load("failed.toml");
    assert_eq!(trace["success"].as_bool(), Some(false));
    let attempts = trace["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert!(attempts.iter().all(|a| a["outcome"].as_str() == Some("invalid")));
    assert_eq!(attempts[1]["attempt"].as_integer(), Some(2));

    project.script("claude", "#!/bin/sh\necho 'private case' >&2\nexit 1\n");
    let transport = expand("transport.toml");
    assert!(!transport.status.success());
    let trace = load("transport.toml");
    let attempts = trace["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["outcome"].as_str(), Some("failed"));
    assert!(attempts[0].get("output_sha256").is_none());

    project.write("math.intent", "invalid");
    assert!(!expand("empty.toml").status.success());
    let trace = load("empty.toml");
    assert_eq!(trace["success"].as_bool(), Some(false));
    assert!(trace["attempts"].as_array().unwrap().is_empty());
    assert!(!project.exists(".synapse-cache"));
}

#[test]
fn cached_pipeline_repair_reuses_other_fragments_and_rechecks_the_whole_suite() -> Result<(), Box<dyn std::error::Error>>
{
    let project = Project::new("main.intent");
    project.write(
        "main.intent",
        "module m:
  capability double:
    input: Int x
    output: Int
    intent: multiply the input by two
  capability add:
    input: Int x
    output: Int
    intent: increment by one
    examples:
      - add(3) -> 4
  pipeline compute:
    double(n) -> add(doubled)
    examples:
      - compute(2) -> 5",
    );
    project.script(
        "claude",
        r#"#!/bin/sh
set -eu
echo call >> claude.log
printf '%s' "$2" >prompt
case "$2" in
  *"REPAIR capability 'double'"*) printf 'function double(Int x) -> Int\n  returns x * 2';;
  *'Name: add'*) printf 'function helper() -> Int\n  returns 1\nfunction add(Int x) -> Int\n  returns x + helper()';;
  *) printf 'function double(Int x) -> Int\n  returns x';;
esac
"#,
    );
    let root = project.0.path();
    project.expect_test(
        &["test", "--fresh", "--trace", "first.toml"],
        false,
        "compute(2) -> 5, actual 3",
    );
    project.expect_test(
        &["test", "--repair", "--trace", "final.toml"],
        true,
        "2 examples passed",
    );
    let prompt = fs::read_to_string(root.join("prompt"))?;
    assert!(prompt.contains("REPAIR capability 'double'"));
    assert!(prompt.contains("returned a different result. Expected compute(2) -> 5"));
    assert!(!prompt.contains("add(3) -> 4"));
    let trace = fs::read_to_string(root.join("final.toml"))?.parse::<toml::Table>()?;
    assert_eq!(trace["candidate_calls"].as_integer(), Some(3));
    let attempts = trace["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["name"].as_str(), Some("double"));
    assert_eq!(attempts[0]["repair"].as_str(), Some("example"));
    assert_eq!(attempts[0]["attempt"].as_integer(), Some(2));
    assert_eq!(
        attempts[0]["input_sha256"].as_str(),
        Some(axon::cache::hash_string(&prompt).as_str())
    );
    project.expect_test(&["test", "--replay"], true, "2 examples passed");
    project.expect_test(&["test", "--repair"], true, "expansion cache hit");
    assert_eq!(fs::read_to_string(root.join("claude.log"))?, "call\ncall\ncall\n");
    Ok(())
}

#[test]
fn one_repair_cannot_hide_regressions_or_be_repeated_on_a_cache_hit() -> Result<(), Box<dyn std::error::Error>> {
    let source = "module m:
  capability next:
    input: Int x
    output: Int
    intent: increment by one
    examples:
      - next(0) -> 1
      - next(1) -> 2";
    for (initial, correction, expected) in [
        ("1", "2", "next(0) -> 1, actual 2"),
        ("1", "true", "type mismatch"),
        ("true", "1", "next(1) -> 2, actual 1"),
    ] {
        let project = Project::new("main.intent");
        project.write("main.intent", source);
        project.script(
            "claude",
            r#"#!/bin/sh
set -eu
echo call >> claude.log
case "$2" in
  *"REPAIR capability 'next'"*) exec cat correction;;
  *) exec cat initial;;
esac
"#,
        );
        for (path, body) in [("initial", initial), ("correction", correction)] {
            project.write(path, &format!("function next(Int x) -> Int\n  returns {body}"));
        }
        project.expect_test(&["test", "--repair", "--trace", "repaired.toml"], false, expected);
        project.expect_test(
            &["test", "--repair", "--trace", "cached.toml"],
            false,
            "expansion cache hit",
        );
        project.expect_test(&["test", "--replay"], false, "no intact passing expansion");
        let root = project.0.path();
        assert_eq!(fs::read_to_string(root.join("claude.log"))?, "call\ncall\n");
        for (path, calls) in [("repaired.toml", 2), ("cached.toml", 0)] {
            let trace = fs::read_to_string(root.join(path))?.parse::<toml::Table>()?;
            assert_eq!(trace["success"].as_bool(), Some(false));
            assert_eq!(trace["candidate_calls"].as_integer(), Some(2));
            assert_eq!(trace["attempts"].as_array().unwrap().len(), calls);
        }
    }
    Ok(())
}

#[test]
fn example_feedback_excludes_filter_inputs_and_process_output() -> std::io::Result<()> {
    let project = Project::new("main.intent");
    project.write(
        "main.intent",
        "module m:
  capability keep:
    input: List<Int> xs
    output: List<Int>
    intent: preserve negative numbers
    examples:
      - keep([-2, 0]) -> [-2]",
    );
    project.write(
        "examples.toml",
        "[[filter]]\nfunction='keep'\npredicate='negative'\nseed=938471",
    );
    project.script(
        "claude",
        r#"#!/bin/sh
set -eu
echo call >> claude.log
printf '%s' "$2" >prompt
case "$2" in
  *"REPAIR capability 'keep'"*) printf 'function keep(List<Int> xs) -> List<Int>\n  returns Cons(0 - 2, Nil)';;
  *) printf 'function keep(List<Int> xs) -> List<Int>\n  returns Cons(873584, Nil)';;
esac
"#,
    );
    project.expect_test(&["test", "--repair"], false, "seed 938471");
    let prompt = fs::read_to_string(project.0.path().join("prompt"))?;
    assert!(prompt.contains("returned a different result. Expected keep([-2, 0]) -> [-2]"));
    for private in ["938471", "873584", "examples.toml", "outside the predicate"] {
        assert!(!prompt.contains(private));
    }
    assert_eq!(fs::read_to_string(project.0.path().join("claude.log"))?, "call\ncall\n");
    Ok(())
}

#[test]
fn deterministic_example_failures_do_not_call_a_provider() {
    let project = Project::new("main.intent");
    project.write(
        "main.intent",
        &format!("{}    examples:\n      - main(3) -> 7", math("factorial")),
    );
    project.expect_test(&["test", "--repair"], false, "actual 6");
    assert_eq!(project.axon(&["test", "--repair", "--no-llm"]).status.code(), Some(2));
    assert!(!project.exists("claude.log"));
}
