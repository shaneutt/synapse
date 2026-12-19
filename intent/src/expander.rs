use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    time::Instant,
};

use cortex::{
    ast::Import,
    module::{ModuleApi, ModuleMap},
    typed_ast::{TypedDeclaration, TypedProgram},
};

use crate::{
    ast::{Capability, CapabilityKind, Example, IntentProgram, Module, Pipeline},
    error::IntentError,
    llm::{self, ExpandedApplication},
    provider::{Attempt, Candidate, Claude, Generation, Outcome, Route, Target, digest, elapsed_us},
    templates, validator,
};

/// Expands an [`IntentProgram`] into valid `.synapse` source code
/// using templates only.
///
/// Validates the program first, then expands each capability using
/// template matching and each pipeline into a chained function call.
/// Returns [`IntentError::NoTemplateMatch`] for capabilities that
/// do not match any built-in template.
///
/// # Errors
///
/// Returns [`IntentError`] if validation fails, no template matches
/// a capability's intent phrase, or the resulting code cannot be
/// compiled by cortex.
///
/// ```
/// # use intent::{lexer::lex, parser::parse, expander::expand};
/// let src = "\
/// module math:
///   capability factorial:
///     input: Int n
///     output: Int
///     intent: compute factorial using recursion
/// ";
/// let tokens = lex(src).unwrap();
/// let program = parse(&tokens).unwrap();
/// let synapse = expand(&program).unwrap();
/// assert!(synapse.contains("function factorial"));
/// ```
///
/// [`IntentProgram`]: crate::ast::IntentProgram
/// [`IntentError`]: crate::error::IntentError
/// [`IntentError::NoTemplateMatch`]: crate::error::IntentError::NoTemplateMatch
pub fn expand(program: &IntentProgram) -> Result<String, IntentError> {
    let (expanded, _) = expand_checked(program, false, &HashMap::new())?;
    Ok(expanded.main_synapse)
}

/// Expands using templates first, falling back to the `claude` CLI
/// for capabilities that do not match any template.
///
/// # Errors
///
/// Returns [`IntentError`] if expansion, validation, or LLM fails.
///
/// ```no_run
/// # use intent::{lexer::lex, parser::parse, expander::expand_with_llm};
/// let src = "module m:\n  capability custom:\n    input: Int n\n    output: Int\n    intent: do something novel\n";
/// let tokens = lex(src).unwrap();
/// let program = parse(&tokens).unwrap();
/// let synapse = expand_with_llm(&program).unwrap();
/// ```
///
/// [`IntentError`]: crate::error::IntentError
pub fn expand_with_llm(program: &IntentProgram) -> Result<String, IntentError> {
    let (expanded, _) = expand_checked(program, true, &HashMap::new())?;
    Ok(expanded.main_synapse)
}

/// Expands an [`IntentProgram`] with resolved capability APIs.
///
/// The APIs are forwarded to the LLM prompt so it sees exactly
/// which functions each capability provides.
///
/// # Errors
///
/// Returns [`IntentError`] if expansion fails.
///
/// [`IntentProgram`]: crate::ast::IntentProgram
/// [`IntentError`]: crate::error::IntentError
pub fn expand_with_llm_and_apis(
    program: &IntentProgram,
    apis: &HashMap<String, ModuleApi>,
) -> Result<String, IntentError> {
    let (expanded, _) = expand_checked(program, true, apis)?;
    Ok(expanded.main_synapse)
}

/// Expands an [`IntentProgram`] with LLM support, returning an
/// [`ExpandedApplication`] that includes both the main `.synapse`
/// source and any generated module sources.
///
/// For applications with `new module` capabilities, each module
/// is generated via a separate LLM call before the main expansion.
///
/// # Errors
///
/// Returns [`IntentError`] if expansion fails.
///
/// [`IntentProgram`]: crate::ast::IntentProgram
/// [`ExpandedApplication`]: crate::llm::ExpandedApplication
/// [`IntentError`]: crate::error::IntentError
pub fn expand_with_llm_and_apis_full(
    program: &IntentProgram,
    apis: &HashMap<String, ModuleApi>,
) -> Result<ExpandedApplication, IntentError> {
    Ok(expand_checked(program, true, apis)?.0)
}

/// Expands the source and returns the typed tree checked against the exact
/// expansion and resolved APIs. Generated module signatures also participate
/// in the application's type check. Callers must recheck cached or edited text.
///
/// # Errors
///
/// Returns [`IntentError`] on structural, generation or type errors. With
/// `use_llm` disabled, only template-backed modules can be expanded.
///
/// ```
/// # use intent::{lexer::lex, parser::parse, expander::expand_checked};
/// # use cortex::module::ModuleMap;
/// let source = "module math:\n  capability gcd:\n    input: Int a, Int b\n    output: Int\n    intent: gcd\n  pipeline p:\n    gcd(x, y)";
/// let program = parse(&lex(source).unwrap()).unwrap();
/// let (generated, typed) = expand_checked(&program, false, &ModuleMap::new()).unwrap();
/// assert!(generated.main_synapse.contains("function p(Int x, Int y)"));
/// assert_eq!(typed, cortex::compile_check(&generated.main_synapse).unwrap());
/// let invalid = parse(&lex(&source.replace("gcd(x, y)", "gcd(x)")).unwrap()).unwrap();
/// assert!(expand_checked(&invalid, false, &ModuleMap::new()).is_err());
/// ```
pub fn expand_checked(
    program: &IntentProgram,
    use_llm: bool,
    apis: &ModuleMap,
) -> Result<(ExpandedApplication, TypedProgram), IntentError> {
    let mut claude = Claude::default();
    expand_with(
        program,
        apis,
        &mut Generation::new(true, use_llm.then_some(&mut claude)),
    )
}

/// Expand a program with caller-selected routes and an optional trace.
///
/// An absent provider disables model calls. Disabling templates forces
/// every capability through the provider. Applications always require a
/// provider, while pipeline wiring is deterministic in either mode.
///
/// ```
/// # use cortex::module::ModuleMap;
/// # use intent::{expander::expand_with, lexer::lex, parser::parse, provider::{Fixture, Generation, Outcome}};
/// let source = "module m:\n  capability f:\n    input: Int x\n    output: Int\n    intent: factorial";
/// let program = parse(&lex(source)?)?;
/// let mut fixture = Fixture::new(["invalid", "function f(Int x) -> Int\n  returns x"]);
/// let mut trace = Vec::new();
/// let mut generation = Generation::new(false, Some(&mut fixture)).with_trace(&mut trace);
/// let (expanded, _) = expand_with(&program, &ModuleMap::new(), &mut generation)?;
/// assert!(expanded.main_synapse.contains("returns x"));
/// assert_eq!(trace.len(), 2);
/// assert_eq!(trace[0].outcome, Outcome::Invalid);
/// assert_eq!(trace[1].outcome, Outcome::Accepted);
/// # Ok::<(), intent::error::IntentError>(())
/// ```
///
/// # Errors
///
/// Returns [`IntentError`] on validation, routing, provider or compilation
/// failure. Any attempts made before the failure remain in the trace.
pub fn expand_with(
    program: &IntentProgram,
    apis: &ModuleMap,
    generation: &mut Generation<'_>,
) -> Result<(ExpandedApplication, TypedProgram), IntentError> {
    generation.candidate = Candidate::default();
    validator::validate_for_expansion(program)?;
    if let Some(app) = program.applications.first() {
        if generation.provider.is_none() {
            return Err(IntentError::LlmUnavailable {
                message: "application expansion requires LLM (remove --no-llm)".to_owned(),
            });
        }
        return expand_application_with_modules(app, apis, generation);
    }

    expand_modules(&program.modules, apis, generation, None)
}

/// The only runtime information that may accompany an inline example.
/// Raw standard streams and process diagnostics stay with the test runner.
#[derive(Clone, Copy, Debug)]
pub enum ExampleFailure {
    /// The returned value differed from the expected literal.
    Mismatch,
    /// The process failed before returning a value.
    Crash,
    /// The example exceeded its execution budget.
    Timeout,
}

impl ExampleFailure {
    /// No process output or project cases are available to the provider.
    fn diagnostic(self, case: &Example) -> String {
        let reason = match self {
            Self::Mismatch => "returned a different result",
            Self::Crash => "crashed",
            Self::Timeout => "timed out",
        };
        format!("Visible example at {} {reason}. Expected {case}", case.span)
    }
}

/// Repair the first failing inline example that uses a generated capability.
/// For pipelines, choose the first generated step in execution order.
/// Returns `None` when disabled, exhausted or no such example exists.
/// Callers must test the complete replacement program again.
///
/// ```
/// # use cortex::module::ModuleMap;
/// # use intent::{expander::{ExampleFailure, expand_with, repair_example}, lexer::lex,
/// #     parser::parse, provider::{Fixture, Generation}};
/// let source = "module m:\n  capability f:\n    output: Int\n    intent: one\n    examples:\n      - f() -> 1";
/// let program = parse(&lex(source)?)?;
/// let apis = ModuleMap::new();
/// let mut fixture = Fixture::new(["function f() -> Int\n  returns 0", "function f() -> Int\n  returns 1"]);
/// let mut generation = Generation::new(false, Some(&mut fixture)).with_example_repair();
/// expand_with(&program, &apis, &mut generation)?;
/// let case = &program.modules[0].capabilities[0].examples[0];
/// let failures = [(case, ExampleFailure::Mismatch)];
/// let (fixed, _) = repair_example(&program.modules, &apis, &mut generation, &failures)?.unwrap();
/// assert!(fixed.main_synapse.contains("returns 1"));
/// assert_eq!(generation.candidate.calls(), 2);
/// # Ok::<(), intent::error::IntentError>(())
/// ```
///
/// # Errors
///
/// Returns an error if the correction fails generation or compilation.
pub fn repair_example(
    modules: &[Module],
    apis: &ModuleMap,
    generation: &mut Generation<'_>,
    failures: &[(&Example, ExampleFailure)],
) -> Result<Option<(ExpandedApplication, TypedProgram)>, IntentError> {
    let generated = &generation.candidate.fragments;
    if !generation.repair_examples
        || generation.provider.is_none()
        || generation.candidate.repair.is_some()
        || generated.is_empty()
    {
        return Ok(None);
    }
    for &(case, failure) in failures {
        let target = modules.iter().find_map(|module| {
            if generated.contains_key(&case.name)
                && module
                    .capabilities
                    .iter()
                    .any(|cap| cap.name == case.name && cap.examples.contains(case))
            {
                return Some(&case.name);
            }
            module
                .pipelines
                .iter()
                .find(|pipe| pipe.name == case.name && pipe.examples.contains(case))?
                .steps
                .iter()
                .map(|step| &step.capability)
                .find(|name| generated.contains_key(*name))
        });
        if let Some(target) = target {
            let result = expand_modules(modules, apis, generation, Some((target, case, failure)));
            generation.candidate.fragments.clear();
            return result.map(Some);
        }
    }
    Ok(None)
}

/// On repair, rebuild the same module graph with just one replacement.
/// Preserve every other model response including its imports and helpers.
fn expand_modules(
    modules: &[Module],
    apis: &ModuleMap,
    generation: &mut Generation<'_>,
    repair: Option<(&str, &Example, ExampleFailure)>,
) -> Result<(ExpandedApplication, TypedProgram), IntentError> {
    let has_examples = modules.iter().any(|module| {
        module.capabilities.iter().any(|cap| !cap.examples.is_empty())
            || module.pipelines.iter().any(|pipe| !pipe.examples.is_empty())
    });
    let reserved = declaration_names(modules)?;
    let mut output = String::new();
    let mut imports = Vec::new();
    for module in modules {
        for cap in &module.capabilities {
            if let Some((target, ..)) = repair {
                if cap.name != target {
                    if let Some(code) = generation.candidate.fragments.get(&cap.name) {
                        let typed = cortex::compile_check_with_modules(code, apis)
                            .map_err(|e| IntentError::CompilationFailed { message: e.to_string() })?;
                        append_fragment(&mut output, &mut imports, code, typed);
                    } else {
                        let (_, code) = templates::expand_with_names(cap, &reserved).ok_or_else(|| {
                            IntentError::CompilationFailed {
                                message: format!("missing fragment for '{}'", cap.name),
                            }
                        })?;
                        output.push_str(&code);
                    }
                    continue;
                }
            } else if let Some(code) = select_template(cap, &reserved, generation) {
                output.push_str(&code);
                continue;
            }
            if generation.provider.is_none() {
                return Err(IntentError::NoTemplateMatch {
                    name: cap.name.clone(),
                    intent: cap.intent.clone(),
                });
            }
            let diagnostic = repair.map(|(_, case, failure)| failure.diagnostic(case));
            let (code, typed) = llm::generate_capability(cap, &module.pipelines, apis, diagnostic, generation)?;
            append_fragment(&mut output, &mut imports, &code, typed);
            if has_examples && generation.candidate.repair.is_none() {
                generation.candidate.fragments.insert(cap.name.clone(), code);
            }
        }
        for pipe in &module.pipelines {
            output.push_str(&expand_pipeline(pipe, &module.capabilities)?);
        }
    }

    if !imports.is_empty() {
        let mut header = String::new();
        for import in imports {
            match import {
                Import::Builtins => header.push_str("import builtins\n"),
                Import::SynapseModule(name) => header.push_str(&format!("import {name}\n")),
                Import::RustCrate(name) => header.push_str(&format!("import rust {name}\n")),
            }
        }
        output.insert_str(0, &header);
    }
    let typed = cortex::compile_check_with_modules(&output, apis)
        .map_err(|e| IntentError::CompilationFailed { message: e.to_string() })?;
    Ok((
        ExpandedApplication {
            main_synapse: output,
            modules: HashMap::new(),
        },
        typed,
    ))
}

/// Template selection uses the declaration and helper namespace. Its trace
/// identifies the actual operation even when the function uses an alias.
fn select_template(cap: &Capability, reserved: &HashSet<&str>, generation: &mut Generation<'_>) -> Option<String> {
    if !generation.templates {
        return None;
    }
    let start = Instant::now();
    let (template, code) = templates::expand_with_names(cap, reserved)?;
    if let Some(trace) = &mut generation.trace {
        let elapsed_us = elapsed_us(start);
        let params = crate::prompt::format_parameters(cap);
        let output = cap.output.as_deref().unwrap_or("?");
        let request = format!("{}({params}) -> {output}\n{}", cap.name, cap.intent);
        trace.push(Attempt {
            name: cap.name.clone(),
            attempt: 1,
            elapsed_us,
            input_sha256: digest(request.as_bytes()),
            outcome: Outcome::Accepted,
            output_sha256: Some(digest(code.as_bytes())),
            repair: None,
            route: Route::Template {
                template,
                template_version: templates::VERSION,
            },
            target: Target::Capability,
        });
    }
    Some(code)
}

/// Verify a restored module against the current declarations, including
/// functions without examples. Undeclared result types may be inferred.
///
/// ```
/// # use intent::{lexer::lex, parser::parse, expander::validate_module_output};
/// let source =
///     "module m:\n  capability f:\n    input: Int x\n    output: Int\n    intent: increment";
/// let program = parse(&lex(source)?)?;
/// let typed = cortex::compile_check("function f(Int x) -> Int\n  returns x + 1")?;
/// validate_module_output(&program, &typed)?;
/// let renamed = parse(&lex(&source.replace("Int x", "Int y"))?)?;
/// assert!(validate_module_output(&renamed, &typed).is_err());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// Returns an error if the expanded names overlap, a signature is invalid
/// or a required function is missing.
pub fn validate_module_output(program: &IntentProgram, typed: &TypedProgram) -> Result<(), IntentError> {
    declaration_names(&program.modules)?;
    for module in &program.modules {
        for cap in &module.capabilities {
            let params = cap.inputs.iter().map(|p| (p.ty.as_str(), p.name.as_str()));
            llm::require_signature(&cap.name, typed, &cap.name, params, cap.output.as_deref())?;
        }
        for pipe in &module.pipelines {
            let signature = validator::pipeline_signature(pipe, &module.capabilities)?;
            llm::require_signature(
                &pipe.name,
                typed,
                &pipe.name,
                signature.inputs.into_iter(),
                Some(signature.output),
            )?;
        }
    }
    Ok(())
}

/// Reserves user declarations in the single namespace emitted for all Intent modules.
fn declaration_names(modules: &[Module]) -> Result<HashSet<&str>, IntentError> {
    let mut names = HashSet::new();
    for module in modules {
        for name in module
            .capabilities
            .iter()
            .map(|cap| &cap.name)
            .chain(module.pipelines.iter().map(|pipe| &pipe.name))
        {
            if !names.insert(name.as_str()) {
                return Err(IntentError::DuplicateName {
                    kind: "expanded function".to_owned(),
                    name: name.clone(),
                });
            }
        }
    }
    Ok(names)
}

/// Hoists imports using the parsed declaration boundary. Preserve every
/// declaration verbatim so that Cortex can diagnose conflicting helpers.
fn append_fragment(output: &mut String, imports: &mut Vec<Import>, source: &str, typed: TypedProgram) {
    for import in typed.imports {
        if !imports.contains(&import) {
            imports.push(import);
        }
    }
    let Some(first) = typed.declarations.first() else {
        return;
    };
    let line = match first {
        TypedDeclaration::Function(f) => f.span.line,
        TypedDeclaration::Value(v) => v.span.line,
    };
    for text in source.lines().skip((line - 1) as usize) {
        output.push_str(text);
        output.push('\n');
    }
}

/// Generates modules in declaration order. The first generated API requires
/// extending the supplied map, while ordinary applications can borrow it.
fn expand_application_with_modules(
    app: &crate::ast::Application,
    base_apis: &ModuleMap,
    generation: &mut Generation<'_>,
) -> Result<(ExpandedApplication, TypedProgram), IntentError> {
    let mut apis = Cow::Borrowed(base_apis);
    let mut modules = HashMap::new();
    for cap in &app.capabilities {
        if cap.kind == CapabilityKind::NewModule {
            let (source, api) = llm::generate_module(&cap.name, &app.intent.properties, &apis, Some(app), generation)?;
            apis.to_mut().insert(cap.name.clone(), api);
            modules.insert(cap.name.clone(), source);
        }
    }
    let (main_synapse, typed) = llm::generate_application(app, &apis, generation)?;
    Ok((ExpandedApplication { main_synapse, modules }, typed))
}

/// Expands a pipeline into a Synapse function that chains steps.
///
/// Each step binds its result to `value`, and the final step
/// uses `returns`.
fn expand_pipeline(pipe: &Pipeline, capabilities: &[Capability]) -> Result<String, IntentError> {
    tracing::info!(name = %pipe.name, "expanding pipeline");

    let signature = validator::pipeline_signature(pipe, capabilities)?;
    let input_params = signature
        .inputs
        .iter()
        .map(|(ty, binding)| format!("{ty} {binding}"))
        .collect::<Vec<_>>()
        .join(", ");
    let return_type = signature.output;
    let mut body = String::new();
    for (i, step) in pipe.steps.iter().enumerate() {
        let call = format!("{}({})", step.capability, step.args.join(", "));
        if let Some(next) = pipe.steps.get(i + 1) {
            let binding = next.args.first().ok_or_else(|| IntentError::CompilationFailed {
                message: format!(
                    "pipeline '{}' step '{}' must accept the previous result",
                    pipe.name, next.capability
                ),
            })?;
            body.push_str(&format!("  value {binding} = {call}\n"));
        } else {
            body.push_str(&format!("  returns {call}\n"));
        }
    }
    Ok(format!(
        "function {}({input_params}) -> {return_type}\n{body}",
        pipe.name
    ))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lexer::lex, parser::parse};

    #[test]
    fn only_inline_failures_can_request_a_replacement_and_helpers_are_rechecked() -> Result<(), IntentError> {
        use crate::provider::Fixture;

        let source = "module math:
  capability f:
    output: Int
    intent: return one
    examples:
      - f() -> 1
  capability fact:
    input: Int n
    output: Int
    intent: factorial";
        let program = parse(&lex(source)?)?;
        let modules = &program.modules;
        let apis = ModuleMap::new();
        let mut fixture = Fixture::new([
            "function f() -> Int\n  returns 0",
            "function f() -> Int\n  returns 1\nfunction fact(Int n) -> Int\n  returns 0",
        ]);
        let mut generation = Generation::new(true, Some(&mut fixture)).with_example_repair();
        expand_with(&program, &apis, &mut generation)?;
        let inline = &modules[0].capabilities[0].examples[0];
        let mut hidden = inline.clone();
        hidden.expected = crate::ast::Literal::Int(77);
        let private = [(&hidden, ExampleFailure::Mismatch)];
        assert_eq!(repair_example(modules, &apis, &mut generation, &private)?, None);
        assert_eq!(generation.candidate.calls(), 1);
        let visible = [(inline, ExampleFailure::Mismatch)];
        let repaired = repair_example(modules, &apis, &mut generation, &visible);
        assert!(
            matches!(repaired, Err(IntentError::CompilationFailed { message }) if message.contains("duplicate function 'fact'"))
        );
        assert_eq!(repair_example(modules, &apis, &mut generation, &visible)?, None);
        assert_eq!(generation.candidate.calls(), 2);
        Ok(())
    }

    #[test]
    fn expand_factorial() {
        let synapse = expand_intent(
            "module m:\n  capability factorial:\n    input: Int n\n    output: Int\n    intent: compute factorial using recursion\n",
        );
        assert!(
            synapse.contains("function factorial(Int n) -> Int"),
            "signature: {synapse}"
        );
        assert!(synapse.contains("factorial(n - 1)"), "recursive call: {synapse}");
    }

    #[test]
    fn expand_fibonacci() {
        let synapse = expand_intent(
            "module m:\n  capability fib:\n    input: Int n\n    output: Int\n    intent: compute fibonacci number\n",
        );
        assert!(
            synapse.contains("fib_helper(remaining - 1, current, previous + current)"),
            "linear recurrence: {synapse}"
        );
    }

    #[test]
    fn expand_list_sum() {
        let synapse = expand_intent(
            "module m:\n  capability list_sum:\n    input: List<Int> xs\n    output: Int\n    intent: sum all elements using recursion\n",
        );
        assert!(synapse.contains("x + list_sum(rest)"), "recursive sum: {synapse}");
    }

    #[test]
    fn expand_gcd() {
        let synapse = expand_intent(
            "module m:\n  capability gcd:\n    input: Int a, Int b\n    output: Int\n    intent: compute gcd using euclidean algorithm\n",
        );
        assert!(synapse.contains("gcd(b, a % b)"), "euclidean: {synapse}");
    }

    #[test]
    fn expand_power() {
        let synapse = expand_intent(
            "module m:\n  capability power:\n    input: Int base, Int exp\n    output: Int\n    intent: compute power/exponent\n",
        );
        assert!(
            synapse.contains("base * power(base, exp - 1)"),
            "recursive power: {synapse}"
        );
    }

    #[test]
    fn expand_reverse() {
        let synapse = expand_intent(
            "module m:\n  capability reverse:\n    input: List<Int> xs\n    output: List<Int>\n    intent: reverse list\n",
        );
        assert!(synapse.contains("reverse_helper"), "uses helper: {synapse}");
    }

    #[test]
    fn expand_length() {
        let synapse = expand_intent(
            "module m:\n  capability list_length:\n    input: List<Int> xs\n    output: Int\n    intent: compute length of list\n",
        );
        assert!(synapse.contains("1 + list_length(rest)"), "recursive length: {synapse}");
    }

    #[test]
    fn no_template_match_errors() {
        let tokens = lex(
            "module m:\n  capability custom:\n    input: Int x\n    output: Int\n    intent: do something completely novel\n",
        ).unwrap();
        let program = parse(&tokens).unwrap();
        let err = expand(&program).unwrap_err();
        assert!(
            matches!(err, IntentError::NoTemplateMatch { .. }),
            "expected NoTemplateMatch, got {err:?}"
        );
    }

    #[test]
    fn validation_error_propagated() {
        let program = IntentProgram {
            applications: vec![],
            types: vec![],
            modules: vec![Module {
                name: "m".to_owned(),
                capabilities: vec![Capability {
                    examples: vec![],
                    name: "f".to_owned(),
                    inputs: vec![],
                    intent: String::new(),
                    output: None,
                }],
                pipelines: vec![],
            }],
        };
        let err = expand(&program).unwrap_err();
        assert!(
            matches!(err, IntentError::MissingIntent { .. }),
            "expected MissingIntent, got {err:?}"
        );
    }

    #[test]
    fn expanded_code_compiles_through_cortex() {
        let synapse = expand_intent(
            "module math:\n  capability factorial:\n    input: Int n\n    output: Int\n    intent: compute factorial using recursion\n",
        );
        let tokens = cortex::lexer::lex(&synapse).unwrap();
        let ast = cortex::parser::parse(&tokens).unwrap();
        let result = cortex::checker::check(&ast);
        assert!(result.is_ok(), "cortex should accept expanded code: {result:?}");
    }

    #[test]
    fn expand_multiple_capabilities() {
        let source = "\
module math:
  capability factorial:
    input: Int n
    output: Int
    intent: compute factorial using recursion

  capability fibonacci:
    input: Int n
    output: Int
    intent: compute fibonacci number
";
        let synapse = expand_intent(source);
        assert!(synapse.contains("function factorial"), "has factorial: {synapse}");
        assert!(synapse.contains("function fibonacci"), "has fibonacci: {synapse}");
    }

    #[test]
    fn application_without_new_modules_returns_empty_modules_map() {
        let program = IntentProgram {
            applications: vec![],
            types: vec![],
            modules: vec![Module {
                name: "m".to_owned(),
                capabilities: vec![Capability {
                    examples: vec![],
                    name: "factorial".to_owned(),
                    inputs: vec![crate::ast::Param {
                        name: "n".to_owned(),
                        ty: "Int".to_owned(),
                    }],
                    intent: "compute factorial using recursion".to_owned(),
                    output: Some("Int".to_owned()),
                }],
                pipelines: vec![],
            }],
        };
        let (expanded, typed) = expand_checked(&program, false, &HashMap::new()).unwrap();
        assert_eq!(typed, cortex::compile_check(&expanded.main_synapse).unwrap());
        assert!(
            expanded.modules.is_empty(),
            "non-application expansion produces no modules"
        );
        assert!(
            expanded.main_synapse.contains("function factorial"),
            "main synapse contains factorial: {}",
            expanded.main_synapse
        );
    }

    #[test]
    fn pipeline_binds_multiple_inputs_and_rejects_wrong_arity() {
        let source = "module math:\n  capability gcd:\n    input: Int a, Int b\n    output: Int\n    intent: gcd\n  pipeline p:\n    gcd(x, y)";
        assert!(expand_intent(source).contains("function p(Int x, Int y)"));
        for args in ["x", "x, y, z"] {
            let invalid = source.replace("x, y", args);
            let program = parse(&lex(&invalid).unwrap()).unwrap();
            assert!(matches!(expand(&program), Err(IntentError::CompilationFailed { .. })));
        }
    }

    #[test]
    fn conflicts_are_errors_and_imported_fragments_keep_public_declarations() {
        let source = "module one:\n  capability calc:\n    input: Int x\n    intent: factorial\nmodule two:\n  capability calc:\n    input: Int x\n    intent: fib";
        let program = parse(&lex(source).unwrap()).unwrap();
        assert!(matches!(expand(&program), Err(IntentError::DuplicateName { .. })));

        let mut output = String::new();
        let mut imports = Vec::new();
        for name in ["a", "b"] {
            let code = format!("import builtins\n\npub function {name}() -> Int\n  returns 7");
            append_fragment(&mut output, &mut imports, &code, cortex::compile_check(&code).unwrap());
        }
        assert_eq!(imports, vec![Import::Builtins]);
        assert_eq!(output.matches("pub function").count(), 2);
        assert_eq!(cortex::compile_check(&output).unwrap().declarations.len(), 2);
    }

    // ---------------------------------------------------------------------------
    // Test Utilities
    // ---------------------------------------------------------------------------

    /// Lexes, parses, and expands an intent source.
    fn expand_intent(source: &str) -> String {
        let tokens = lex(source).unwrap();
        let program = parse(&tokens).unwrap();
        expand(&program).unwrap()
    }
}
