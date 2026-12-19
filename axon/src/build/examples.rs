//! Compile one temporary entry point and run each example in its own process.

use std::{
    collections::HashSet,
    error::Error,
    fmt::{self, Write as _},
    fs,
    io::{self, Read as _},
    path::Path,
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use cortex::{
    emitter,
    typed_ast::{TypedDeclaration, TypedProgram},
};
use intent::{
    ast::{Example, Literal, Module},
    expander::ExampleFailure,
};

use super::suite::{Application, Filter, Predicate};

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

/// Both properties matter. In particular, every member of an empty list
/// satisfies the predicate even when the input has matches.
const FILTER: &str = r#"
fn __axon_filter(
    filter: fn(List<i64>) -> List<i64>, input: Vec<i64>, keep: fn(i64) -> bool,
) -> std::process::ExitCode {
    let expected = __axon_list(input.iter().copied().filter(|x| keep(*x)).collect());
    let actual = filter(__axon_list(input));
    let mut current = &actual;
    while let List::Cons(head, tail) = current {
        if !keep(*head) {
            eprintln!("actual {} contains a value outside the predicate: {head}", actual.show());
            return std::process::ExitCode::FAILURE;
        }
        current = tail;
    }
    if actual == expected {
        std::process::ExitCode::SUCCESS
    } else {
        eprintln!("actual {}, expected all matches in order {}", actual.show(), expected.show());
        std::process::ExitCode::FAILURE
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

/// Keep printable failures separate from the typed, inline feedback.
pub(super) struct Report<'suite> {
    /// Number of examples and filter inputs exercised.
    count: usize,
    /// Local diagnostics, including any project cases and process output.
    failures: Vec<String>,
    /// Only author-provided examples are eligible for model feedback.
    pub(super) visible: Vec<(&'suite Example, ExampleFailure)>,
}

impl Report<'_> {
    /// Report every failure from the selected program.
    pub(super) fn finish(self) -> Result<usize, Box<dyn Error>> {
        result(self.count, &self.failures)
    }
}

/// Both kinds of calls use the same per-input timeout and failure reporting.
enum Call<'suite> {
    /// User-supplied input and result.
    Example(&'suite Example),
    /// Filter specification and concrete generated input.
    Filter(&'suite Filter, Vec<i64>),
}

/// Run every case against the same executable, including after a failed case.
pub(super) fn run<'suite>(
    entry: &str,
    program: &TypedProgram,
    modules: &'suite [Module],
    filters: &'suite [Filter],
    output: &mut crate::cache::OutputHashes,
) -> Result<Report<'suite>, Box<dyn Error>> {
    let calls: Vec<_> = modules
        .iter()
        .flat_map(|module| {
            module
                .capabilities
                .iter()
                .flat_map(|cap| &cap.examples)
                .chain(module.pipelines.iter().flat_map(|pipe| &pipe.examples))
        })
        .map(Call::Example)
        .chain(
            filters
                .iter()
                .flat_map(|filter| filter.inputs().map(move |input| Call::Filter(filter, input))),
        )
        .collect();
    let scratch = tempfile::tempdir()?;
    let source = scratch.path().join("examples.rs");
    let binary = scratch.path().join(format!("examples{}", std::env::consts::EXE_SUFFIX));
    let log = scratch.path().join("stderr");
    let rust = harness(program, &calls)?;
    output.rust = crate::cache::hash_string(&rust);
    fs::write(&source, rust)?;
    super::compile_native(&source, &binary)?;
    output.binary = crate::cache::hash_file(&binary)?;

    let mut failures = Vec::new();
    let mut visible = Vec::new();
    for (index, call) in calls.iter().enumerate() {
        let mut command = Command::new(&binary);
        command
            .arg(index.to_string())
            .env_clear()
            .env("PATH", scratch.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(&log)?);
        let (reason, kind) = match execute(&mut command, CASE_TIMEOUT) {
            Ok(status) if status.success() => continue,
            Ok(status) => {
                let mut bytes = Vec::new();
                fs::File::open(&log)?.take(MAX_DIAGNOSTIC).read_to_end(&mut bytes)?;
                let diagnostic = String::from_utf8_lossy(&bytes);
                if status.code() == Some(1) && diagnostic.starts_with("actual ") {
                    (diagnostic.trim_end().to_owned(), Some(ExampleFailure::Mismatch))
                } else {
                    (
                        format!("process failed ({status}) {}", diagnostic.trim()),
                        Some(ExampleFailure::Crash),
                    )
                }
            },
            Err(error) => (
                error.to_string(),
                (error.kind() == io::ErrorKind::TimedOut).then_some(ExampleFailure::Timeout),
            ),
        };
        failures.push(match call {
            Call::Example(case) => {
                if let Some(kind) = kind {
                    visible.push((*case, kind));
                }
                format!("{entry}:{}: expected {case}, {reason}", case.span)
            },
            Call::Filter(filter, input) => format!(
                "examples.toml: {:?} filter seed {}: {}({input:?}), {reason}",
                filter.predicate, filter.seed, filter.function
            ),
        });
    }
    Ok(Report {
        count: calls.len(),
        failures,
        visible,
    })
}

/// Exercise the real CLI in the project directory with only the case environment.
/// Without an explicit PATH, service clients such as curl must stay unavailable.
pub(super) fn run_application(
    dir: &Path,
    scratch: &Path,
    binary: &Path,
    cases: &[Application],
) -> Result<usize, Box<dyn Error>> {
    let stdout = scratch.join("stdout");
    let stderr = scratch.join("stderr");
    let mut failures = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let mut command = Command::new(binary);
        command
            .current_dir(dir)
            .args(&case.args)
            .env_clear()
            .env("PATH", scratch)
            .envs(&case.env)
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout)?)
            .stderr(fs::File::create(&stderr)?);
        let mut differences = Vec::new();
        match execute(&mut command, CASE_TIMEOUT) {
            Ok(status) => {
                if status.code() != Some(i32::from(case.status)) {
                    differences.push(format!("expected exit {}, actual {status}", case.status));
                }
                for (stream, path, expected) in [("stdout", &stdout, &case.stdout), ("stderr", &stderr, &case.stderr)] {
                    if let Some(diff) = compare(path, stream, expected)? {
                        differences.push(diff);
                    }
                }
            },
            Err(error) => differences.push(error.to_string()),
        }
        if !differences.is_empty() {
            failures.push(format!(
                "examples.toml: application #{}: {}",
                index + 1,
                differences.join(", ")
            ));
        }
    }
    result(cases.len(), &failures)
}

/// A matching prefix alone cannot pass. Read at most one unexpected byte past
/// the expected length or the diagnostic budget, whichever is larger.
fn compare(path: &Path, stream: &str, expected: &str) -> io::Result<Option<String>> {
    let mut actual = Vec::new();
    let budget = u64::try_from(expected.len()).unwrap_or(u64::MAX).max(MAX_DIAGNOSTIC);
    fs::File::open(path)?
        .take(budget.saturating_add(1))
        .read_to_end(&mut actual)?;
    Ok((actual != expected.as_bytes()).then(|| {
        format!(
            "{stream} expected {expected:?}, actual {:?}",
            String::from_utf8_lossy(&actual)
        )
    }))
}

/// Report all mismatches instead of hiding later failures behind the first one.
fn result(count: usize, failures: &[String]) -> Result<usize, Box<dyn Error>> {
    if failures.is_empty() {
        Ok(count)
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
fn harness(program: &TypedProgram, cases: &[Call]) -> Result<String, Box<dyn Error>> {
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
    if cases.iter().any(|case| match case {
        Call::Example(example) => example
            .args
            .iter()
            .chain([&example.expected])
            .any(|value| matches!(value, Literal::List(_))),
        Call::Filter(..) => true,
    }) {
        rust.push_str(LISTS);
    }
    if cases.iter().any(|case| matches!(case, Call::Filter(..))) {
        rust.push_str(FILTER);
    }
    rust.push_str("fn main() -> std::process::ExitCode {\n    match std::env::args().nth(1).as_deref() {\n");
    for (index, case) in cases.iter().enumerate() {
        write!(rust, "        Some(\"{index}\") => ")?;
        match case {
            Call::Example(case) => {
                let function = functions
                    .get(case.name.as_str())
                    .ok_or_else(|| format!("{}: expansion has no function named '{}'", case.span, case.name))?;
                let name = emitter::function_name(function);
                write!(rust, "__axon_check({name}(")?;
                for arg in &case.args {
                    emit_literal(&mut rust, arg)?;
                    rust.push(',');
                }
                rust.push_str("), ");
                emit_literal(&mut rust, &case.expected)?;
                rust.push_str("),\n");
            },
            Call::Filter(filter, input) => {
                let function = functions
                    .get(filter.function.as_str())
                    .ok_or_else(|| format!("examples.toml: expansion has no function named '{}'", filter.function))?;
                let name = emitter::function_name(function);
                let operator = match filter.predicate {
                    Predicate::Positive => ">",
                    Predicate::Negative => "<",
                };
                writeln!(rust, "__axon_filter({name}, vec!{input:?}, |x| x {operator} 0),")?;
            },
        }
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
            matches!(harness(&program, &[Call::Example(&case)]), Err(error) if error.to_string().contains("12:7: expansion has no function named 'absent'"))
        );
        Ok(())
    }

    #[test]
    fn stream_checks_reject_invalid_utf8_and_trailing_bytes_beyond_the_diagnostic_limit() -> Result<(), Box<dyn Error>>
    {
        let temp = tempfile::tempdir()?;
        let log = temp.path().join("stdout");
        fs::write(&log, [0xFF])?;
        assert!(compare(&log, "stdout", "\u{fffd}")?.is_some());
        let expected = "x".repeat(usize::try_from(MAX_DIAGNOSTIC)?);
        fs::write(&log, format!("{expected}x"))?;
        assert!(compare(&log, "stdout", &expected)?.is_some());
        assert!(compare(&log, "stdout", &format!("{expected}x"))?.is_none());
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
