//! Verifies generated programs through the same public boundaries as Axon.

use std::{env, fs, path::PathBuf, process::Command};

use cortex::module::ModuleMap;
use intent::{
    ast::IntentProgram,
    error::IntentError,
    expander::{expand_checked, expand_with},
    lexer::lex,
    parser::parse,
    provider::{Fixture, Generation, Outcome, Repair, Response, Route, Target, Usage},
};
use sha2::{Digest as _, Sha256};

/// Test-owned files, isolated even when the Rust test runner uses multiple threads.
struct Scratch(PathBuf);

impl Scratch {
    /// Create a new directory without reusing any existing files.
    fn new(case: &str) -> Self {
        let dir = env::temp_dir().join(format!("intent-{case}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

/// Parses a complete fixture.
fn program(source: &str) -> IntentProgram {
    parse(&lex(source).unwrap()).unwrap()
}

#[test]
fn linear_fibonacci_uses_collision_free_helpers_and_handles_the_signed_range() {
    let source = "\
module math:
  capability main:
    input: Int index
    output: Int
    intent: compute Fibonacci
  capability main_helper:
    input: Int n
    output: Int
    intent: factorial
  pipeline main_helper0:
    main_helper(input_value)
";
    let (expansion, typed) = expand_checked(&program(source), false, &ModuleMap::new()).unwrap();
    assert_eq!(typed, cortex::compile_check(&expansion.main_synapse).unwrap());
    assert!(expansion.main_synapse.contains("function main_helper00("));
    assert_eq!(expansion.main_synapse.matches("main_helper00(").count(), 3);
    let dir = Scratch::new("fib");
    let rust = dir.0.join("fib.rs");
    let bin = dir.0.join(format!("fib{}", env::consts::EXE_SUFFIX));
    fs::write(&rust, cortex::emitter::emit(&typed)).unwrap();
    let build = Command::new("rustc").arg(rust).arg("-o").arg(&bin).output().unwrap();
    assert!(build.status.success(), "{}", String::from_utf8_lossy(&build.stderr));
    for (input, expected) in [
        (i64::MIN, -1_i64),
        (-1, -1),
        (0, 0),
        (1, 1),
        (2, 1),
        (10, 55),
        (36, 14_930_352),
        (92, 7_540_113_804_746_346_429),
        (93, -1),
        (i64::MAX, -1),
    ] {
        let result = Command::new(&bin).arg(input.to_string()).output().unwrap();
        assert!(
            result.status.success(),
            "index {input}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            String::from_utf8(result.stdout).unwrap().trim(),
            expected.to_string(),
            "index {input}"
        );
    }
}

#[test]
fn declaration_collisions_and_invalid_template_signatures_are_diagnostics() {
    let source = "module a:\n  capability calc:\n    input: Int n\n    output: Int\n    intent: factorial\n";
    let duplicate = format!(
        "{source}{}",
        source.replace("module a:", "module b:").replace("factorial", "fib")
    );
    let check = |input: &str| expand_checked(&program(input), false, &ModuleMap::new());
    assert!(matches!(check(&duplicate), Err(IntentError::DuplicateName { .. })));
    assert!(matches!(
        check(&source.replace("Int n", "Int n, Int weight")),
        Err(IntentError::NoTemplateMatch { .. })
    ));
    let gcd = "module m:\n  capability gcd:\n    input: Int a, Int b\n    output: Int\n    intent: gcd\n  pipeline p:\n    gcd(x, y)";
    assert!(check(gcd).unwrap().0.main_synapse.contains("function p(Int x, Int y)"));
    let repeated = check(&gcd.replace("x, y", "x, x")).unwrap().0;
    assert!(
        repeated
            .main_synapse
            .contains("function p(Int x) -> Int\n  returns gcd(x, x)")
    );
    assert!(matches!(
        check(&gcd.replace("x, y", "x")),
        Err(IntentError::CompilationFailed { .. })
    ));
}

#[cfg(unix)]
#[test]
fn model_responses_are_validated_in_context() {
    use std::os::unix::fs::PermissionsExt;

    // Only the subprocess sees the fake CLI. No process-wide environment mutation.
    if env::var_os("SYNAPSE_INTENT_FIXTURE").is_none() {
        let dir = Scratch::new("responses");
        let stub = dir.0.join("claude");
        fs::write(
            &stub,
            r#"#!/bin/sh
set -eu
n=0
if [ -f count ]; then read -r n <count; fi
n=$((n+1))
echo "$n" >count
printf '%s' "$2" >"prompt$n"
exec /bin/cat "response$n"
"#,
        )
        .unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();
        let child = Command::new(env::current_exe().unwrap())
            .args(["--exact", "model_responses_are_validated_in_context", "--nocapture"])
            .current_dir(&dir.0)
            .env("PATH", &dir.0)
            .env("SYNAPSE_INTENT_FIXTURE", &dir.0)
            .output()
            .unwrap();
        assert!(child.status.success(), "{}", String::from_utf8_lossy(&child.stderr));
        assert_eq!(fs::read_to_string(dir.0.join("count")).unwrap().trim(), "11");
        return;
    }
    assert_eq!(env::var_os("SYNAPSE_INTENT_FIXTURE"), env::var_os("PATH"));
    let responses = [
        "function private() -> Int\n  returns 7",
        "import math\npub function calculate() -> Int\n  returns math.answer()",
        "import calculator\nfunction main() -> Int\n  returns calculator.calculate()",
        "```",
        "import builtins\npub function answer(Int n) -> Int\n  returns builtins.print(\"hello\")",
        "function unrelated(Int n) -> Int\n  returns n",
        "function answer(Bool n) -> Int\n  returns 3",
        "function even(Int n) -> Bool\n  returns n % 2 == 0",
        "function broken(Int n) -> Int\n  returns n\nfunction factorial(Int n) -> Int\n  returns 42",
        "this is not valid synapse",
        "function weighted_factorial(Int n, Int weight) -> Int\n  returns n * weight",
    ];
    for (index, response) in responses.iter().enumerate() {
        fs::write(format!("response{}", index + 1), response).unwrap();
    }
    let math = cortex::compile_check("pub function answer() -> Int\n  returns 42").unwrap();
    let mut apis = ModuleMap::from([("math".to_owned(), cortex::module::extract_api("math", &math))]);
    let app = program(
        "\
application demo:
  capabilities:
    math: import
    calculator: new module
  intent:
    description: calculate
    properties:
      - uses calculator to calculate
      - uses math to supply the answer",
    );
    assert!(matches!(
        expand_checked(&app, false, &apis),
        Err(IntentError::LlmUnavailable { .. })
    ));
    for args in [
        "flag: --value",
        "positional: xs List<Int>",
        "verb: run\n    flag: --run",
    ] {
        let invalid = program(&format!("application demo:\n  args:\n    {args}\n  intent: report"));
        assert!(expand_checked(&invalid, true, &apis).is_err());
        assert!(intent::llm::expand_application(&invalid.applications[0], &apis).is_err());
        assert!(!std::path::Path::new("count").exists());
    }
    let invalid = program(
        "module m:\n  capability first:\n    output: Int\n    intent: give me a number\n  capability later:\n    output: Int\n    intent: another number\n    examples:\n      - later() -> true",
    );
    for error in [
        expand_checked(&invalid, true, &apis).unwrap_err(),
        intent::llm::expand_with_claude(&invalid.modules[0].capabilities[1]).unwrap_err(),
    ] {
        assert!(matches!(error, IntentError::InvalidExample { .. }), "{error}");
    }
    assert!(!std::path::Path::new("count").exists());
    let mut fixture = Fixture::new(responses[..3].iter().copied());
    let mut attempts = Vec::new();
    let mut generation = Generation::new(true, Some(&mut fixture)).with_trace(&mut attempts);
    let actual = expand_with(&app, &apis, &mut generation).unwrap();
    let expected = expand_checked(&app, true, &apis).unwrap();
    assert_eq!(actual, expected);
    assert_eq!(
        attempts
            .iter()
            .map(|a| (a.name.as_str(), a.target, a.outcome))
            .collect::<Vec<_>>(),
        [
            ("calculator", Target::Module, Outcome::Invalid),
            ("calculator", Target::Module, Outcome::Accepted),
            ("demo", Target::Application, Outcome::Accepted),
        ],
    );
    for (idx, attempt) in attempts.iter().enumerate() {
        let prompt = fs::read(format!("prompt{}", idx + 1)).unwrap();
        assert_eq!(attempt.input_sha256, format!("{:x}", Sha256::digest(prompt)));
    }
    assert_eq!(attempts[1].repair, Some(Repair::Compiler));
    let diagnostic = fs::read_to_string("prompt2").unwrap();
    assert!(diagnostic.contains("REPAIR module 'calculator'"));
    assert!(diagnostic.contains("expected at least one public function"));
    let (generated, typed) = expected;
    let module = cortex::compile_check_with_modules(&generated.modules["calculator"], &apis).unwrap();
    apis.insert(
        "calculator".to_owned(),
        cortex::module::extract_api("calculator", &module),
    );
    assert_eq!(
        typed,
        cortex::compile_check_with_modules(&generated.main_synapse, &apis).unwrap()
    );
    assert!(fs::read_to_string("prompt3").unwrap().contains("calculate() -> Int"));
    assert!(
        fs::read_to_string("prompt1")
            .unwrap()
            .contains("imports before any function declarations")
    );

    let module = "module m:\n  capability factorial:\n    input: Int n\n    output: Int\n    intent: factorial\n  capability answer:\n    input: Int n\n    output: Int\n    intent: display greeting";
    let (generated, typed) = expand_checked(&program(module), true, &ModuleMap::new()).unwrap();
    assert!(
        fs::read_to_string("prompt4")
            .unwrap()
            .contains("imports before any function declarations")
    );
    assert!(generated.main_synapse.starts_with("import builtins\n"));
    assert!(generated.main_synapse.contains("pub function answer("));
    assert_eq!(typed, cortex::compile_check(&generated.main_synapse).unwrap());
    assert!(matches!(
        expand_checked(&program(module), true, &ModuleMap::new()),
        Err(IntentError::LlmOutputInvalid { .. })
    ));

    let mixed = "module m:\n  capability even:\n    input: Int n\n    output: Bool\n    intent: determine whether n is even\n  capability factorial:\n    input: Int n\n    output: Int\n    intent: factorial\n  pipeline p:\n    even(x) -> factorial(result)";
    assert!(matches!(
        expand_checked(&program(mixed), true, &ModuleMap::new()),
        Err(IntentError::CompilationFailed { .. })
    ));
    assert_eq!(fs::read_to_string("count").unwrap().trim(), "7");
    let inferred = "module m:\n  capability even:\n    input: Int n\n    output: Bool\n    intent: determine whether n is even\n  capability rev:\n    input: List<Int> xs\n    intent: reverse list\n  pipeline p:\n    rev(xs) -> even(result)";
    assert!(matches!(
        expand_checked(&program(inferred), true, &ModuleMap::new()),
        Err(IntentError::CompilationFailed { .. })
    ));
    assert_eq!(fs::read_to_string("count").unwrap().trim(), "8");
    let conflict = module.replace("answer", "broken");
    assert!(matches!(
        expand_checked(&program(&conflict), true, &ModuleMap::new()),
        Err(IntentError::CompilationFailed { .. })
    ));
    let weighted = program(
        "module m:\n  capability weighted_factorial:\n    input: Int n, Int weight\n    output: Int\n    intent: factorial",
    );
    let (expanded, _) = expand_checked(&weighted, true, &ModuleMap::new()).unwrap();
    assert!(expanded.main_synapse.contains("Int weight"));
}

#[test]
fn templates_and_generation_are_independent_and_every_call_is_traced() {
    let source = "module m:\n  capability number:\n    input: Int n\n    output: Int\n    intent: factorial";
    let input = program(source);
    let apis = ModuleMap::new();
    let mut trace = vec![];
    let mut fixture = Fixture::new([
        "function number(Bool n) -> Int\n  returns 1",
        "```synapse\nfunction number(Int n) -> Int\n  returns n\n```",
    ]);

    let (template, _) = expand_with(
        &input,
        &apis,
        &mut Generation::new(true, Some(&mut fixture)).with_trace(&mut trace),
    )
    .unwrap();
    assert_eq!(trace.len(), 1);
    assert!(matches!(
        trace[0].route,
        Route::Template {
            template: "factorial",
            template_version: intent::templates::VERSION,
        }
    ));
    assert_eq!(
        trace[0].output_sha256,
        Some(format!("{:x}", Sha256::digest(template.main_synapse.as_bytes())))
    );
    assert!(matches!(
        expand_with(&input, &apis, &mut Generation::new(false, None).with_trace(&mut trace)),
        Err(IntentError::NoTemplateMatch { .. })
    ));
    assert_eq!(trace.len(), 1);

    let (model, typed) = expand_with(
        &input,
        &apis,
        &mut Generation::new(false, Some(&mut fixture)).with_trace(&mut trace),
    )
    .unwrap();
    assert_eq!(typed, cortex::compile_check(&model.main_synapse).unwrap());
    assert_ne!(template, model);
    assert_eq!(trace.len(), 3);
    assert_eq!(trace[1].outcome, Outcome::Invalid);
    assert_eq!(trace[1].attempt, 1);
    assert_eq!(trace[2].outcome, Outcome::Accepted);
    assert_eq!(trace[2].attempt, 2);
    assert_eq!(trace[1].repair, None);
    assert_eq!(trace[2].repair, Some(Repair::Compiler));
    assert_ne!(trace[1].input_sha256, trace[2].input_sha256);
    assert!(matches!(&trace[2].route, Route::Provider {
        provider, model: None, prompt_version: intent::prompt::VERSION, usage
    } if provider == "fixture" && *usage == Usage::default()));
    let prompt = intent::prompt::build_prompt(&input.modules[0].capabilities[0]);
    assert_eq!(
        trace[1].input_sha256,
        format!("{:x}", Sha256::digest(prompt.as_bytes()))
    );
    assert_ne!(trace[1].output_sha256, trace[2].output_sha256);

    let exhausted = expand_with(
        &input,
        &apis,
        &mut Generation::new(false, Some(&mut fixture)).with_trace(&mut trace),
    );
    assert!(matches!(exhausted, Err(IntentError::LlmFailed { .. })));
    assert_eq!(trace.len(), 4);
    assert!(
        trace
            .iter()
            .all(|a| a.target == Target::Capability && a.name == "number")
    );
    assert_eq!(trace[3].outcome, Outcome::Failed);
    assert_eq!(trace[3].output_sha256, None);
}

#[test]
fn invalid_responses_retain_usage_and_raw_output_digests() {
    let input = program("module m:\n  capability f:\n    output: Int\n    intent: return a number");
    let usage = Usage {
        input_tokens: Some(40),
        output_tokens: Some(2),
        cost_microusd: Some(0),
    };
    let mut fixture = Fixture::new([
        Response {
            bytes: vec![255],
            usage,
        },
        Response::from("function f() -> Int\n  returns true"),
    ]);
    let mut attempts = vec![];
    let mut generation = Generation::new(true, Some(&mut fixture)).with_trace(&mut attempts);
    let error = expand_with(&input, &ModuleMap::new(), &mut generation).unwrap_err();
    assert!(matches!(error, IntentError::LlmOutputInvalid { .. }));
    assert_eq!(attempts.len(), 2);
    assert!(attempts.iter().all(|a| a.outcome == Outcome::Invalid));
    assert_eq!(attempts[0].output_sha256, Some(format!("{:x}", Sha256::digest([255]))));
    assert!(matches!(attempts[0].route, Route::Provider { usage: actual, .. } if actual == usage));
}

#[test]
fn capability_prompts_and_type_checks_share_the_resolved_apis() {
    let input = program("module demo:\n  capability f:\n    output: Int\n    intent: use math");
    let math = cortex::compile_check("pub function answer() -> Int\n  returns 42").unwrap();
    let apis = ModuleMap::from([("math".to_owned(), cortex::module::extract_api("math", &math))]);
    let mut fixture = Fixture::new(["import math\nfunction f() -> Int\n  returns math.answer()"]);
    let mut generation = Generation::new(true, Some(&mut fixture));
    let (expanded, typed) = expand_with(&input, &apis, &mut generation).unwrap();
    assert_eq!(
        typed,
        cortex::compile_check_with_modules(&expanded.main_synapse, &apis).unwrap()
    );
}

#[test]
fn each_program_shares_one_repair_across_all_declarations() {
    let app = program(
        "application demo:
  capabilities:
    alpha: new module
    beta: new module
  intent:
    description: calculate
    properties:
      - uses alpha to get a number
      - uses beta to compute an answer",
    );
    let modules = program(
        "module m:
  capability first:
    output: Int
    intent: give me a number
module n:
  capability last:
    output: Int
    intent: give me another number",
    );
    for (input, first, second, name) in [
        (
            &app,
            "pub function f() -> Int\n  returns 1",
            "pub function g() -> Int\n  returns 2",
            "demo",
        ),
        (&modules, "function first() -> Int\n  returns 1", "", "last"),
    ] {
        let mut responses = vec!["invalid", first];
        if !second.is_empty() {
            responses.push(second);
        }
        responses.extend(["invalid", "unexpected retry"]);
        let mut fixture = Fixture::new(responses);
        let mut trace = vec![];
        let mut generation = Generation::new(false, Some(&mut fixture)).with_trace(&mut trace);
        let error = expand_with(input, &ModuleMap::new(), &mut generation);
        assert!(matches!(error, Err(IntentError::LlmOutputInvalid {name: actual, ..}) if actual == name));
        let expected = if second.is_empty() { 3 } else { 4 };
        assert_eq!(generation.candidate.calls(), expected);
        assert_eq!(trace.len(), expected);
        assert_eq!(trace.iter().filter(|attempt| attempt.repair.is_some()).count(), 1);
        assert_eq!(trace.last().map(|attempt| attempt.outcome), Some(Outcome::Invalid));
    }
}
