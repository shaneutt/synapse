//! Compile one temporary entry point and run each example in its own process.

use std::{
    collections::HashSet,
    error::Error,
    fmt::{self, Write as _},
    fs,
    io::{self, Read as _},
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use cortex::{
    emitter,
    typed_ast::{TypedDeclaration, TypedProgram},
};
use intent::ast::{Example, Literal, Module};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Wall-clock budget for a single invocation, excluding compilation.
const CASE_TIMEOUT: Duration = Duration::from_secs(5);

/// Keep failures readable even for an unexpectedly large result.
const MAX_DIAGNOSTIC: u64 = 65_536; // 64 KiB

/// Equality is structural. Formatting only runs after a mismatch.
const CHECK: &str = r#"
trait __AxonValue: PartialEq {
    fn show(&self) -> String;
}

impl __AxonValue for i64 { fn show(&self) -> String { self.to_string() } }
impl __AxonValue for bool { fn show(&self) -> String { self.to_string() } }
impl __AxonValue for String { fn show(&self) -> String { format!("{self:?}") } }

fn __axon_check<T: __AxonValue>(actual: T, expected: T) -> std::process::ExitCode {
    if actual == expected {
        std::process::ExitCode::SUCCESS
    } else {
        eprintln!("actual {}", actual.show());
        std::process::ExitCode::FAILURE
    }
}
"#;

/// A flat vector keeps Rust expression nesting independent of list length.
const LISTS: &str = r#"
fn __axon_list<T>(values: Vec<T>) -> List<T> {
    values.into_iter().rev().fold(List::Nil, |tail, head| List::Cons(head, Box::new(tail)))
}

impl<T: __AxonValue> __AxonValue for List<T> {
    fn show(&self) -> String {
        let mut text = String::from("[");
        let mut current = self;
        while let List::Cons(head, tail) = current {
            if text.len() > 1 { text.push_str(", "); }
            text.push_str(&head.show());
            current = tail;
        }
        text.push(']');
        text
    }
}
"#;

// ---------------------------------------------------------------------------
// Example selection and execution
// ---------------------------------------------------------------------------

/// Reject an empty suite before generation.
pub(super) fn has_cases(modules: &[Module]) -> bool {
    modules.iter().any(|module| {
        module.capabilities.iter().any(|cap| !cap.examples.is_empty())
            || module.pipelines.iter().any(|pipe| !pipe.examples.is_empty())
    })
}

/// Take ownership only after validation and expansion have seen the whole program.
pub(super) fn collect(modules: Vec<Module>) -> Vec<Example> {
    modules
        .into_iter()
        .flat_map(|module| {
            module
                .capabilities
                .into_iter()
                .flat_map(|cap| cap.examples)
                .chain(module.pipelines.into_iter().flat_map(|pipe| pipe.examples))
        })
        .collect()
}

/// Run every case against the same executable, including after a failed case.
pub(super) fn run(entry: &str, program: &TypedProgram, cases: &[Example]) -> Result<usize, Box<dyn Error>> {
    let scratch = tempfile::tempdir()?;
    let source = scratch.path().join("examples.rs");
    let binary = scratch.path().join(format!("examples{}", std::env::consts::EXE_SUFFIX));
    let log = scratch.path().join("stderr");
    fs::write(&source, harness(program, cases)?)?;
    super::compile_native(&source, &binary)?;

    let mut failures = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let mut command = Command::new(&binary);
        command
            .arg(index.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(&log)?);
        let reason = match execute(&mut command, CASE_TIMEOUT) {
            Ok(status) if status.success() => continue,
            Ok(status) => {
                let mut bytes = Vec::new();
                fs::File::open(&log)?.take(MAX_DIAGNOSTIC).read_to_end(&mut bytes)?;
                let diagnostic = String::from_utf8_lossy(&bytes);
                if status.code() == Some(1) && diagnostic.starts_with("actual ") {
                    diagnostic.trim_end().to_owned()
                } else {
                    format!("process failed ({status}) {}", diagnostic.trim())
                }
            },
            Err(error) => error.to_string(),
        };
        failures.push(format!("{entry}:{}: expected {case}, {reason}", case.span));
    }
    if failures.is_empty() {
        Ok(cases.len())
    } else {
        Err(failures.join("\n").into())
    }
}

/// Kill and reap the child on timeout. Child output must go to files or null so
/// it cannot fill a pipe while the parent waits.
fn execute(command: &mut Command, timeout: Duration) -> io::Result<ExitStatus> {
    let mut child = command.spawn()?;
    let started = Instant::now();
    let failure = loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if started.elapsed() >= timeout => {
                break io::Error::new(io::ErrorKind::TimedOut, format!("timed out after {timeout:?}"));
            },
            Ok(None) => thread::sleep(Duration::from_millis(1)),
            Err(error) => break error,
        }
    };
    let killed = child.kill();
    child.wait()?;
    killed?;
    Err(failure)
}

// ---------------------------------------------------------------------------
// Generated test entry point
// ---------------------------------------------------------------------------

/// Dispatch by index. The function signature determines the argument types,
/// and the result constrains the expected value even for nested empty lists.
fn harness(program: &TypedProgram, cases: &[Example]) -> Result<String, Box<dyn Error>> {
    let functions: HashSet<_> = program
        .declarations
        .iter()
        .filter_map(|decl| match decl {
            TypedDeclaration::Function(function) => Some(function.name.as_str()),
            TypedDeclaration::Value(_) => None,
        })
        .collect();
    let mut rust = emitter::emit_without_main(program);
    rust.push_str(CHECK);
    if cases
        .iter()
        .flat_map(|case| case.args.iter().chain([&case.expected]))
        .any(|value| matches!(value, Literal::List(_)))
    {
        rust.push_str(LISTS);
    }
    rust.push_str("fn main() -> std::process::ExitCode {\n    match std::env::args().nth(1).as_deref() {\n");
    for (index, case) in cases.iter().enumerate() {
        let function = functions
            .get(case.name.as_str())
            .ok_or_else(|| format!("{}: expansion has no function named '{}'", case.span, case.name))?;
        let name = emitter::function_name(function);
        write!(rust, "        Some(\"{index}\") => __axon_check({name}(")?;
        for arg in &case.args {
            emit_literal(&mut rust, arg)?;
            rust.push(',');
        }
        rust.push_str("), ");
        emit_literal(&mut rust, &case.expected)?;
        rust.push_str("),\n");
    }
    rust.push_str("        _ => std::process::ExitCode::FAILURE,\n    }\n}\n");
    Ok(rust)
}

/// Quote decoded string values as Rust literals, including control characters.
fn emit_literal(rust: &mut String, value: &Literal) -> fmt::Result {
    match value {
        Literal::Bool(value) => write!(rust, "{value}"),
        Literal::Int(value) => write!(rust, "{value}_i64"),
        Literal::String(value) => write!(rust, "{value:?}.to_owned()"),
        Literal::List(items) => {
            rust.push_str("__axon_list(vec![");
            for item in items {
                emit_literal(rust, item)?;
                rust.push(',');
            }
            rust.push_str("])");
            Ok(())
        },
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_and_integer_boundaries_are_rust_literals() -> fmt::Result {
        let mut rust = String::new();
        emit_literal(
            &mut rust,
            &Literal::List(vec![
                Literal::List(vec![]),
                Literal::List(vec![Literal::String("a\n\"\\\0é".into())]),
            ]),
        )?;
        assert_eq!(
            rust,
            r#"__axon_list(vec![__axon_list(vec![]),__axon_list(vec!["a\n\"\\\0é".to_owned(),]),])"#
        );
        rust.clear();
        emit_literal(&mut rust, &Literal::Int(i64::MIN))?;
        assert_eq!(rust, "-9223372036854775808_i64");
        Ok(())
    }

    #[test]
    fn missing_cached_function_fails_before_rust_compilation() -> Result<(), Box<dyn Error>> {
        let case = Example {
            name: "absent".into(),
            args: vec![],
            expected: Literal::Bool(false),
            span: intent::token::Span { line: 12, column: 7 },
        };
        let program = cortex::compile_check("function other() -> Bool\n  returns false")?;
        assert!(
            matches!(harness(&program, &[case]), Err(error) if error.to_string().contains("12:7: expansion has no function named 'absent'"))
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn execution_times_out_on_a_blocked_child() {
        let mut command = Command::new("sleep");
        command.arg("30");
        assert!(
            matches!(execute(&mut command, Duration::from_millis(10)), Err(error) if error.kind() == io::ErrorKind::TimedOut)
        );
    }
}
