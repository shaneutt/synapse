use std::collections::{HashMap, HashSet};

use cortex::token::TokenKind;

use crate::{
    ast::{Application, Capability, CapabilityKind, Example, IntentProgram, Literal, Pipeline},
    error::IntentError,
    prompt,
};

/// Validates an [`IntentProgram`] for structural correctness.
///
/// Checks:
/// 1. No duplicate type, module, or capability names.
/// 2. Pipeline steps reference defined capabilities.
/// 3. All type references resolve to defined or built-in types.
/// 4. Every capability has an intent phrase.
/// 5. Application capability declarations are unique.
/// 6. Application property references resolve to declared capabilities.
/// 7. Application descriptions are non-empty.
/// 8. Applications have at least one property (when structured).
/// 9. Application arguments and environment bindings are distinct, valid Synapse identifiers with type `String`, `Bool`
///    or `Int`.
/// 10. Example calls match their declarations and agree on repeated inputs.
///
/// # Errors
///
/// Returns all detected errors in a [`Vec`].
///
/// ```
/// # use intent::{lexer::lex, parser::parse, validator::validate};
/// let tokens = lex(
///     "module m:\n  capability f:\n    input: Int n\n    output: Int\n    intent: do something\n",
/// )
/// .unwrap();
/// let prog = parse(&tokens).unwrap();
/// let errors = validate(&prog);
/// assert!(errors.is_empty());
/// ```
///
/// [`IntentProgram`]: crate::ast::IntentProgram
pub fn validate(program: &IntentProgram) -> Vec<IntentError> {
    tracing::debug!("validating intent program");
    let mut errors = Vec::new();

    check_duplicate_types(program, &mut errors);
    check_duplicate_modules(program, &mut errors);
    check_module_calls(program, &mut errors);
    check_type_references(program, &mut errors);
    check_missing_intents(program, &mut errors);
    for app in &program.applications {
        check_application(app, &mut errors);
    }

    errors
}

/// Checks an entire program before cache reuse, dependency lookup or expansion.
/// Unused capabilities remain warnings, available through [`validate`].
///
/// # Errors
///
/// Returns the first structural error, including unsupported `new crate` declarations.
///
/// ```
/// # use intent::{lexer::lex, parser::parse, validator::validate_for_expansion};
/// let valid = parse(&lex("application a:\n  intent: say hello").unwrap()).unwrap();
/// validate_for_expansion(&valid).unwrap();
/// let source = "application a:\n  intent:\n    description: test\n    properties:\n      - uses missing to print";
/// let invalid = parse(&lex(source).unwrap()).unwrap();
/// assert!(validate_for_expansion(&invalid).is_err());
/// let unsupported = source.replace("  intent:", "  capabilities:\n    missing: new crate\n  intent:");
/// assert!(validate_for_expansion(&parse(&lex(&unsupported).unwrap()).unwrap()).is_err());
/// ```
///
/// Arguments and environment bindings share the generated `main` signature.
///
/// ```
/// # use intent::{lexer::lex, parser::parse, validator::validate_for_expansion};
/// let source = "application demo:\n  args:\n    flag: --limit Int default -1\n  environment:\n    - Bool trace from TRACE default false\n  intent: report";
/// let check = |s: &str| validate_for_expansion(&parse(&lex(s).unwrap()).unwrap());
/// check(source).unwrap();
/// assert!(check(&source.replace("Bool trace", "Bool limit")).is_err());
/// assert!(check(&source.replace("Bool trace", "List<Int> trace")).is_err());
/// assert!(check(&source.replace("--limit", "--value")).is_err());
/// ```
pub fn validate_for_expansion(program: &IntentProgram) -> Result<(), IntentError> {
    require_valid(validate(program))
}

/// Applies application validation to direct calls to the model client.
pub(crate) fn validate_application(app: &Application) -> Result<(), IntentError> {
    let mut errors = Vec::new();
    check_application(app, &mut errors);
    require_valid(errors)
}

/// Keeps non-fatal diagnostics available to callers of [`validate`].
fn require_valid(diagnostics: Vec<IntentError>) -> Result<(), IntentError> {
    match diagnostics
        .into_iter()
        .find(|e| !matches!(e, IntentError::UnusedCapability { .. }))
    {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// Validation Rules
// ---------------------------------------------------------------------------

/// Reports duplicate type names.
fn check_duplicate_types(program: &IntentProgram, errors: &mut Vec<IntentError>) {
    let mut seen = HashSet::new();
    for td in &program.types {
        if !seen.insert(&td.name) {
            tracing::warn!(name = %td.name, "duplicate type name");
            errors.push(IntentError::DuplicateName {
                kind: "type".to_owned(),
                name: td.name.clone(),
            });
        }
    }
}

/// Reports duplicate module names.
fn check_duplicate_modules(program: &IntentProgram, errors: &mut Vec<IntentError>) {
    let mut seen = HashSet::new();
    for m in &program.modules {
        if !seen.insert(&m.name) {
            tracing::warn!(name = %m.name, "duplicate module name");
            errors.push(IntentError::DuplicateName {
                kind: "module".to_owned(),
                name: m.name.clone(),
            });
        }
    }
}

/// The ordered arguments and result of a compiled pipeline.
#[derive(Debug, PartialEq, Eq)]
pub struct PipelineSignature<'a> {
    /// Parameter type and binding for each distinct first-step argument.
    pub inputs: Vec<(&'a str, &'a str)>,
    /// Return type of the last capability.
    pub output: &'a str,
}

/// Derives the same signature for example validation and code generation.
///
/// # Errors
///
/// Returns an error for an empty pipeline, an unknown step, a wrong number
/// of arguments, conflicting first-step bindings or incompatible adjacent steps.
///
/// ```
/// # use intent::{lexer::lex, parser::parse, validator::pipeline_signature};
/// let src = "module m:\n  capability gcd:\n    input: Int a, Int b\n    output: Int\n    intent: gcd\n  pipeline p:\n    gcd(x, x)";
/// let program = parse(&lex(src).unwrap()).unwrap();
/// let module = &program.modules[0];
/// let signature = pipeline_signature(&module.pipelines[0], &module.capabilities).unwrap();
/// assert_eq!(signature.inputs, [("Int", "x")]);
/// assert_eq!(signature.output, "Int");
/// ```
pub fn pipeline_signature<'a>(
    pipe: &'a Pipeline,
    capabilities: &'a [Capability],
) -> Result<PipelineSignature<'a>, IntentError> {
    derive_signature(pipe, |name| capabilities.iter().find(|cap| cap.name == name))
}

/// Validation indexes capabilities once when checking several pipelines.
fn derive_signature<'a>(
    pipe: &'a Pipeline,
    resolve: impl Fn(&str) -> Option<&'a Capability>,
) -> Result<PipelineSignature<'a>, IntentError> {
    if pipe.steps.is_empty() {
        return Err(IntentError::CompilationFailed {
            message: format!("pipeline '{}' has no steps", pipe.name),
        });
    }
    let mut inputs = Vec::new();
    let mut bindings = HashMap::new();
    let mut output: Option<&str> = None;
    for (i, step) in pipe.steps.iter().enumerate() {
        let cap = resolve(&step.capability).ok_or_else(|| IntentError::UndefinedCapability {
            pipeline: pipe.name.clone(),
            capability: step.capability.clone(),
        })?;
        if step.args.len() != cap.inputs.len() {
            return Err(IntentError::CompilationFailed {
                message: format!(
                    "pipeline '{}' step '{}' expects {} arguments, got {}",
                    pipe.name,
                    cap.name,
                    cap.inputs.len(),
                    step.args.len()
                ),
            });
        }
        if i == 0 {
            for (param, arg) in cap.inputs.iter().zip(&step.args) {
                if let Some(previous) = bindings.insert(arg, &param.ty) {
                    if previous != &param.ty {
                        return Err(IntentError::CompilationFailed {
                            message: format!("pipeline '{}' binding '{arg}' has conflicting types", pipe.name),
                        });
                    }
                } else {
                    inputs.push((param.ty.as_str(), arg.as_str()));
                }
            }
        } else {
            let first = cap.inputs.first().ok_or_else(|| IntentError::CompilationFailed {
                message: format!(
                    "pipeline '{}' step '{}' must accept the previous result",
                    pipe.name, cap.name
                ),
            })?;
            // A template can infer a list output even if the capability omitted it.
            if let Some(ty) = output.filter(|&ty| ty != first.ty) {
                return Err(IntentError::CompilationFailed {
                    message: format!(
                        "pipeline '{}' step '{}' expects {} but receives {ty}",
                        pipe.name, cap.name, first.ty
                    ),
                });
            }
        }
        output = cap.output.as_deref();
    }
    Ok(PipelineSignature {
        inputs,
        output: output.unwrap_or("Int"),
    })
}

/// Checks cases throughout the program before generation can make its first call.
fn check_module_calls(program: &IntentProgram, errors: &mut Vec<IntentError>) {
    for module in &program.modules {
        let mut capabilities = HashMap::new();
        for cap in &module.capabilities {
            if capabilities.insert(cap.name.as_str(), cap).is_some() {
                tracing::warn!(module = %module.name, capability = %cap.name, "duplicate capability name");
                errors.push(IntentError::DuplicateName {
                    kind: "capability".to_owned(),
                    name: cap.name.clone(),
                });
            }
            check_capability_examples(cap, errors);
        }
        for pipe in &module.pipelines {
            match derive_signature(pipe, |name| capabilities.get(name).copied()) {
                Ok(sig) => check_examples(&pipe.name, &pipe.examples, &sig.inputs, Some(sig.output), errors),
                Err(error) => errors.push(error),
            }
        }
    }
}

/// Direct model calls must also reject malformed cases.
pub(crate) fn validate_capability_examples(cap: &Capability) -> Result<(), IntentError> {
    let mut errors = Vec::new();
    check_capability_examples(cap, &mut errors);
    require_valid(errors)
}

/// Only materialize the borrowed signature when the author supplied examples.
fn check_capability_examples(cap: &Capability, errors: &mut Vec<IntentError>) {
    if !cap.examples.is_empty() {
        let inputs: Vec<_> = cap.inputs.iter().map(|p| (p.ty.as_str(), p.name.as_str())).collect();
        check_examples(&cap.name, &cap.examples, &inputs, cap.output.as_deref(), errors);
    }
}

/// Checks arguments and results in declaration order. Keep the first expected
/// result for each input so contradictory cases point back to the original.
fn check_examples(
    name: &str,
    examples: &[Example],
    inputs: &[(&str, &str)],
    output: Option<&str>,
    errors: &mut Vec<IntentError>,
) {
    let mut seen = HashMap::new();
    for case in examples {
        let message = if case.name != name {
            format!("expected a call to '{name}', found '{}'", case.name)
        } else if case.args.len() != inputs.len() {
            format!("expected {} arguments, found {}", inputs.len(), case.args.len())
        } else if let Some(((ty, binding), _)) = inputs
            .iter()
            .zip(&case.args)
            .find(|((ty, _), arg)| !matches_literal(ty, arg))
        {
            format!("argument '{binding}' must be {ty}")
        } else if let Some(ty) = output {
            if matches_literal(ty, &case.expected) {
                let (first, span) = seen.entry(&case.args).or_insert((&case.expected, case.span));
                if *first == &case.expected {
                    continue;
                }
                format!("result contradicts the case at {span}")
            } else {
                format!("expected result must be {ty}")
            }
        } else {
            "declare an output type when providing examples".into()
        };
        errors.push(IntentError::InvalidExample {
            span: case.span,
            name: name.to_owned(),
            message,
        });
    }
}

/// Resolve the scalar type even for an empty list, which provides no element to check.
fn matches_literal(mut ty: &str, value: &Literal) -> bool {
    let mut depth = 0;
    while let Some(inner) = ty.strip_prefix("List<").and_then(|rest| rest.strip_suffix('>')) {
        depth += 1;
        ty = inner;
    }
    matches!(ty, "Int" | "Bool" | "String") && matches_shape(value, ty, depth)
}

/// Checks every element, including siblings after a nested empty list.
fn matches_shape(value: &Literal, scalar: &str, depth: usize) -> bool {
    match value {
        Literal::Int(_) => depth == 0 && scalar == "Int",
        Literal::Bool(_) => depth == 0 && scalar == "Bool",
        Literal::String(_) => depth == 0 && scalar == "String",
        Literal::List(items) => depth > 0 && items.iter().all(|item| matches_shape(item, scalar, depth - 1)),
    }
}

/// Checks that all type references resolve to built-in or defined types.
fn check_type_references(program: &IntentProgram, errors: &mut Vec<IntentError>) {
    let builtin: HashSet<&str> = ["Int", "Bool", "String", "List"].iter().copied().collect();

    let user_types: HashSet<&str> = program.types.iter().map(|t| t.name.as_str()).collect();

    for td in &program.types {
        for field in &td.fields {
            if !check_all_type_parts(&field.ty, &builtin, &user_types) {
                tracing::warn!(ty = %field.ty, "unresolved type");
                errors.push(IntentError::UnresolvedType { name: field.ty.clone() });
            }
        }
    }

    for m in &program.modules {
        for cap in &m.capabilities {
            for param in &cap.inputs {
                if !check_all_type_parts(&param.ty, &builtin, &user_types) {
                    tracing::warn!(ty = %param.ty, "unresolved type");
                    errors.push(IntentError::UnresolvedType { name: param.ty.clone() });
                }
            }
            if let Some(ref out_ty) = cap.output {
                if !check_all_type_parts(out_ty, &builtin, &user_types) {
                    tracing::warn!(ty = %out_ty, "unresolved type");
                    errors.push(IntentError::UnresolvedType { name: out_ty.clone() });
                }
            }
        }
    }
}

/// Checks that every capability has a non-empty intent phrase.
fn check_missing_intents(program: &IntentProgram, errors: &mut Vec<IntentError>) {
    for m in &program.modules {
        for cap in &m.capabilities {
            if cap.intent.trim().is_empty() {
                tracing::warn!(
                    capability = %cap.name,
                    "missing intent phrase"
                );
                errors.push(IntentError::MissingIntent { name: cap.name.clone() });
            }
        }
    }
}

/// Checks the same signature used for prompting and checking the generated entry point.
fn check_application_parameters(app: &Application, errors: &mut Vec<IntentError>) {
    let mut seen = HashSet::new();
    for (ty, name) in prompt::main_parameters(app) {
        if !seen.insert(name) {
            errors.push(IntentError::DuplicateName {
                kind: "application binding".to_owned(),
                name: name.to_owned(),
            });
        }
        // Intent and Synapse have different keywords. Require the complete
        // binding to lex as one identifier, even for hand-built ASTs.
        let valid = cortex::lexer::lex(name).is_ok_and(
            |tokens| matches!(tokens.first().map(|token| &token.kind), Some(TokenKind::Identifier(id)) if id == name),
        );
        if !valid {
            errors.push(IntentError::InvalidBinding { name: name.to_owned() });
        }
        if !matches!(ty, "Int" | "Bool" | "String") {
            errors.push(IntentError::UnsupportedBindingType {
                name: name.to_owned(),
                ty: ty.to_owned(),
            });
        }
    }
}

/// Validates the entry point, capability declarations and structured intent.
fn check_application(app: &Application, errors: &mut Vec<IntentError>) {
    check_application_parameters(app, errors);
    let mut cap_names = HashSet::new();
    for cap in &app.capabilities {
        if cap.kind == CapabilityKind::NewCrate {
            errors.push(IntentError::UnsupportedNewCrate { name: cap.name.clone() });
        }
        if !cap_names.insert(&cap.name) {
            errors.push(IntentError::DuplicateCapability { name: cap.name.clone() });
        }
    }

    if app.intent.description.trim().is_empty() {
        errors.push(IntentError::EmptyDescription);
    }
    if !app.capabilities.is_empty() && app.intent.properties.is_empty() {
        errors.push(IntentError::NoProperties);
    }
    let mut referenced = HashSet::new();
    for prop in &app.intent.properties {
        if !cap_names.contains(&prop.capability) {
            errors.push(IntentError::UndefinedCapabilityRef {
                property: prop.action.clone(),
                capability: prop.capability.clone(),
            });
        }
        referenced.insert(&prop.capability);
    }
    for cap in &app.capabilities {
        if !referenced.contains(&cap.name) {
            tracing::warn!(name = %cap.name, "declared capability not referenced by any property");
            errors.push(IntentError::UnusedCapability { name: cap.name.clone() });
        }
    }
}

// ---------------------------------------------------------------------------
// Type Reference Utilities
// ---------------------------------------------------------------------------

/// Walks the single-parameter generic chain without recursion.
fn check_all_type_parts(mut ty: &str, builtin: &HashSet<&str>, user_types: &HashSet<&str>) -> bool {
    loop {
        let base = ty.split('<').next().unwrap_or(ty);
        if !builtin.contains(base) && !user_types.contains(base) {
            return false;
        }
        let Some(inner) = ty
            .strip_prefix(base)
            .and_then(|s| s.strip_prefix('<'))
            .and_then(|s| s.strip_suffix('>'))
        else {
            return base == ty;
        };
        ty = inner;
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lexer::lex, parser::parse};

    #[test]
    fn examples_report_each_bad_call_and_contradiction() {
        let src = r#"module m:
  capability f:
    input: List<List<Int>> xs, Bool enabled
    output: String
    intent: report
    examples:
      - f([[], [0]], true) -> "ok"
      - f([[], [-0]], true) -> "ok"
      - g([], true) -> "wrong name"
      - f([]) -> "wrong arity"
      - f([[], [1, false]], true) -> "wrong element"
      - f([], "true") -> "wrong scalar"
      - f([], true) -> 42
      - f([[], [0]], true) -> "different""#;
        let errors = validate(&parse_intent(src));
        assert_eq!(errors.len(), 6, "{errors:?}");
        for (i, hint) in [
            "call to 'f'",
            "2 arguments",
            "List<List<Int>>",
            "Bool",
            "String",
            "contradicts the case at 7:7",
        ]
        .iter()
        .enumerate()
        {
            let text = errors[i].to_string();
            assert!(
                text.starts_with(&format!("{}:7:", i + 9)) && text.contains(hint),
                "{text}"
            );
        }
    }

    #[test]
    fn examples_require_a_supported_signature_even_for_empty_lists() {
        let src = "types:\n  Pair:\n    - Int n\nmodule m:\n  capability f:\n    input: List<Pair> xs\n    output: Int\n    intent: count\n    examples:\n      - f([]) -> 0";
        let err = validate_for_expansion(&parse_intent(src)).unwrap_err();
        assert!(err.to_string().contains("List<Pair>"));
        let missing = src.replace("List<Pair>", "List<Int>").replace("    output: Int\n", "");
        let err = validate_for_expansion(&parse_intent(&missing)).unwrap_err();
        assert!(err.to_string().contains("declare an output type"));
    }

    #[test]
    fn pipeline_signatures_reject_conflicting_bindings_and_missing_inputs() {
        let source = "module m:\n  capability pair:\n    input: Int a, Bool b\n    output: Int\n    intent: pair\n  capability zero:\n    output: Int\n    intent: nothing\n  pipeline p:\n    ";
        for chain in ["pair(x, x)", "pair(x, y) -> zero()"] {
            let program = parse_intent(&format!("{source}{chain}"));
            assert!(matches!(
                validate_for_expansion(&program),
                Err(IntentError::CompilationFailed { .. })
            ));
        }
    }

    #[test]
    fn valid_program() {
        let prog = parse_intent(
            "module m:\n  capability f:\n    input: Int n\n    output: Int\n    intent: compute factorial\n",
        );
        let errors = validate(&prog);
        assert!(errors.is_empty(), "expected no errors, got {errors:?}");
    }

    #[test]
    fn application_bindings_share_the_generated_signature() {
        let source = "application a:\n  args:\n    verb: action\n    flag: --verbose\n    flag: --port Int default 8080\n    positional: file String\n  environment:\n    - Bool trace from TRACE default false\n  intent: report";
        assert!(validate(&parse_intent(source)).is_empty());
        for (original, duplicate) in [
            ("--verbose", "--action"),
            ("--port", "--verbose"),
            ("file String", "port String"),
            ("Bool trace", "Bool file"),
        ] {
            let program = parse_intent(&source.replace(original, duplicate));
            assert!(matches!(
                validate(&program).as_slice(),
                [IntentError::DuplicateName { .. }]
            ));
            assert!(validate_application(&program.applications[0]).is_err());
        }
        for (original, unsupported) in [
            ("--port Int", "--port Number"),
            ("file String", "file List<Int>"),
            ("Bool trace", "List<String> trace"),
        ] {
            let program = parse_intent(&source.replace(original, unsupported));
            assert!(matches!(
                validate(&program).as_slice(),
                [IntentError::UnsupportedBindingType { .. }]
            ));
        }
        for invalid in ["value", "returns", "foo bar", "true", ""] {
            let mut program = parse_intent(source);
            program.applications[0].args.verb = Some(invalid.to_owned());
            assert!(matches!(
                validate(&program).as_slice(),
                [IntentError::InvalidBinding { .. }]
            ));
        }
    }

    #[test]
    fn duplicate_type_names() {
        let prog = IntentProgram {
            applications: vec![],
            types: vec![
                crate::ast::TypeDef {
                    name: "Pair".to_owned(),
                    fields: vec![],
                },
                crate::ast::TypeDef {
                    name: "Pair".to_owned(),
                    fields: vec![],
                },
            ],
            modules: vec![],
        };
        let errors = validate(&prog);
        assert_eq!(errors.len(), 1, "one duplicate type error");
        assert!(
            matches!(
                &errors[0],
                IntentError::DuplicateName { kind, name }
                if kind == "type" && name == "Pair"
            ),
            "expected DuplicateName for Pair, got {:?}",
            errors[0]
        );
    }

    #[test]
    fn duplicate_module_names() {
        let prog = IntentProgram {
            applications: vec![],
            types: vec![],
            modules: vec![
                crate::ast::Module {
                    name: "m".to_owned(),
                    capabilities: vec![],
                    pipelines: vec![],
                },
                crate::ast::Module {
                    name: "m".to_owned(),
                    capabilities: vec![],
                    pipelines: vec![],
                },
            ],
        };
        let errors = validate(&prog);
        assert_eq!(errors.len(), 1, "one duplicate module error");
        assert!(
            matches!(
                &errors[0],
                IntentError::DuplicateName { kind, .. }
                if kind == "module"
            ),
            "expected DuplicateName for module, got {:?}",
            errors[0]
        );
    }

    #[test]
    fn duplicate_capability_names() {
        let prog = IntentProgram {
            applications: vec![],
            types: vec![],
            modules: vec![crate::ast::Module {
                name: "m".to_owned(),
                capabilities: vec![
                    Capability {
                        examples: vec![],
                        name: "f".to_owned(),
                        inputs: vec![],
                        intent: "do something".to_owned(),
                        output: None,
                    },
                    Capability {
                        examples: vec![],
                        name: "f".to_owned(),
                        inputs: vec![],
                        intent: "do another thing".to_owned(),
                        output: None,
                    },
                ],
                pipelines: vec![],
            }],
        };
        let errors = validate(&prog);
        assert_eq!(errors.len(), 1, "one duplicate capability error");
    }

    #[test]
    fn undefined_pipeline_capability() {
        let prog = IntentProgram {
            applications: vec![],
            types: vec![],
            modules: vec![crate::ast::Module {
                name: "m".to_owned(),
                capabilities: vec![Capability {
                    examples: vec![],
                    name: "a".to_owned(),
                    inputs: vec![],
                    intent: "do a".to_owned(),
                    output: None,
                }],
                pipelines: vec![Pipeline {
                    examples: vec![],
                    name: "p".to_owned(),
                    steps: vec![crate::ast::PipelineStep {
                        args: vec![],
                        capability: "nonexistent".to_owned(),
                    }],
                }],
            }],
        };
        let errors = validate(&prog);
        assert_eq!(errors.len(), 1, "one undefined capability error");
        assert!(
            matches!(
                &errors[0],
                IntentError::UndefinedCapability { pipeline, capability }
                if pipeline == "p" && capability == "nonexistent"
            ),
            "expected UndefinedCapability, got {:?}",
            errors[0]
        );
    }

    #[test]
    fn unresolved_type_reference() {
        let prog = IntentProgram {
            applications: vec![],
            types: vec![],
            modules: vec![crate::ast::Module {
                name: "m".to_owned(),
                capabilities: vec![Capability {
                    examples: vec![],
                    name: "f".to_owned(),
                    inputs: vec![crate::ast::Param {
                        name: "x".to_owned(),
                        ty: "Unknown".to_owned(),
                    }],
                    intent: "do something".to_owned(),
                    output: None,
                }],
                pipelines: vec![],
            }],
        };
        let errors = validate(&prog);
        assert_eq!(errors.len(), 1, "one unresolved type error");
        assert!(
            matches!(
                &errors[0],
                IntentError::UnresolvedType { name }
                if name == "Unknown"
            ),
            "expected UnresolvedType, got {:?}",
            errors[0]
        );
    }

    #[test]
    fn missing_intent_phrase() {
        let prog = IntentProgram {
            applications: vec![],
            types: vec![],
            modules: vec![crate::ast::Module {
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
        let errors = validate(&prog);
        assert_eq!(errors.len(), 1, "one missing intent error");
        assert!(
            matches!(
                &errors[0],
                IntentError::MissingIntent { name }
                if name == "f"
            ),
            "expected MissingIntent, got {:?}",
            errors[0]
        );
    }

    #[test]
    fn list_type_resolves() {
        let prog = parse_intent(
            "module m:\n  capability s:\n    input: List<Int> xs\n    output: Int\n    intent: sum elements\n",
        );
        let errors = validate(&prog);
        assert!(errors.is_empty(), "List<Int> should resolve, got {errors:?}");
    }

    #[test]
    fn user_defined_type_resolves() {
        let prog = IntentProgram {
            applications: vec![],
            types: vec![crate::ast::TypeDef {
                name: "Pair".to_owned(),
                fields: vec![crate::ast::Field {
                    name: "x".to_owned(),
                    ty: "Int".to_owned(),
                }],
            }],
            modules: vec![crate::ast::Module {
                name: "m".to_owned(),
                capabilities: vec![Capability {
                    examples: vec![],
                    name: "f".to_owned(),
                    inputs: vec![crate::ast::Param {
                        name: "p".to_owned(),
                        ty: "Pair".to_owned(),
                    }],
                    intent: "do something".to_owned(),
                    output: Some("Int".to_owned()),
                }],
                pipelines: vec![],
            }],
        };
        let errors = validate(&prog);
        assert!(errors.is_empty(), "Pair should resolve, got {errors:?}");
    }

    #[test]
    fn multiple_errors() {
        let prog = IntentProgram {
            applications: vec![],
            types: vec![],
            modules: vec![crate::ast::Module {
                name: "m".to_owned(),
                capabilities: vec![Capability {
                    examples: vec![],
                    name: "f".to_owned(),
                    inputs: vec![crate::ast::Param {
                        name: "x".to_owned(),
                        ty: "Unknown".to_owned(),
                    }],
                    intent: String::new(),
                    output: None,
                }],
                pipelines: vec![],
            }],
        };
        let errors = validate(&prog);
        assert_eq!(errors.len(), 2, "unresolved type + missing intent");
    }

    #[test]
    fn application_references_require_declarations_even_with_empty_capabilities() {
        let program = parse_intent(
            "application a:\n  intent:\n    description: test\n    properties:\n      - uses math to calculate",
        );
        assert!(matches!(
            validate_for_expansion(&program),
            Err(IntentError::UndefinedCapabilityRef { .. })
        ));
        assert_eq!(
            validate_for_expansion(&parse_intent("application a:\n  intent: hello")),
            Ok(())
        );
    }

    #[test]
    fn new_crates_are_rejected_before_generation() {
        let program = parse_intent(
            "application a:\n  capabilities:\n    engine: new crate\n  intent:\n    description: test\n    properties:\n      - uses engine to run",
        );
        assert!(matches!(
            validate_for_expansion(&program),
            Err(IntentError::UnsupportedNewCrate { .. })
        ));
    }

    #[test]
    fn duplicate_app_capability_names() {
        let prog = IntentProgram {
            applications: vec![Application {
                name: "app".to_owned(),
                args: crate::ast::ArgsDef::default(),
                capabilities: vec![
                    crate::ast::CapabilityDef {
                        name: "builtins".to_owned(),
                        kind: CapabilityKind::Import { path: None },
                    },
                    crate::ast::CapabilityDef {
                        name: "builtins".to_owned(),
                        kind: CapabilityKind::Import { path: None },
                    },
                ],
                environment: vec![],
                intent: crate::ast::StructuredIntent {
                    description: "test".to_owned(),
                    properties: vec![crate::ast::Property {
                        capability: "builtins".to_owned(),
                        action: "print".to_owned(),
                    }],
                },
            }],
            types: vec![],
            modules: vec![],
        };
        let errors = validate(&prog);
        assert!(
            errors
                .iter()
                .any(|e| matches!(e, IntentError::DuplicateCapability { .. })),
            "expected DuplicateCapability, got {errors:?}"
        );
    }

    #[test]
    fn undefined_capability_ref_in_property() {
        let prog = IntentProgram {
            applications: vec![Application {
                name: "app".to_owned(),
                args: crate::ast::ArgsDef::default(),
                capabilities: vec![crate::ast::CapabilityDef {
                    name: "builtins".to_owned(),
                    kind: CapabilityKind::Import { path: None },
                }],
                environment: vec![],
                intent: crate::ast::StructuredIntent {
                    description: "test".to_owned(),
                    properties: vec![crate::ast::Property {
                        capability: "nonexistent".to_owned(),
                        action: "do something".to_owned(),
                    }],
                },
            }],
            types: vec![],
            modules: vec![],
        };
        let errors = validate(&prog);
        assert!(
            errors.iter().any(|e| matches!(
                e,
                IntentError::UndefinedCapabilityRef { capability, .. }
                if capability == "nonexistent"
            )),
            "expected UndefinedCapabilityRef, got {errors:?}"
        );
    }

    #[test]
    fn empty_description_error() {
        let prog = IntentProgram {
            applications: vec![Application {
                name: "app".to_owned(),
                args: crate::ast::ArgsDef::default(),
                capabilities: vec![crate::ast::CapabilityDef {
                    name: "builtins".to_owned(),
                    kind: CapabilityKind::Import { path: None },
                }],
                environment: vec![],
                intent: crate::ast::StructuredIntent {
                    description: String::new(),
                    properties: vec![crate::ast::Property {
                        capability: "builtins".to_owned(),
                        action: "print".to_owned(),
                    }],
                },
            }],
            types: vec![],
            modules: vec![],
        };
        let errors = validate(&prog);
        assert!(
            errors.iter().any(|e| matches!(e, IntentError::EmptyDescription)),
            "expected EmptyDescription, got {errors:?}"
        );
    }

    #[test]
    fn no_properties_error() {
        let prog = IntentProgram {
            applications: vec![Application {
                name: "app".to_owned(),
                args: crate::ast::ArgsDef::default(),
                capabilities: vec![crate::ast::CapabilityDef {
                    name: "builtins".to_owned(),
                    kind: CapabilityKind::Import { path: None },
                }],
                environment: vec![],
                intent: crate::ast::StructuredIntent {
                    description: "test".to_owned(),
                    properties: vec![],
                },
            }],
            types: vec![],
            modules: vec![],
        };
        let errors = validate(&prog);
        assert!(
            errors.iter().any(|e| matches!(e, IntentError::NoProperties)),
            "expected NoProperties, got {errors:?}"
        );
    }

    #[test]
    fn unused_capability_warning() {
        let prog = IntentProgram {
            applications: vec![Application {
                name: "app".to_owned(),
                args: crate::ast::ArgsDef::default(),
                capabilities: vec![
                    crate::ast::CapabilityDef {
                        name: "builtins".to_owned(),
                        kind: CapabilityKind::Import { path: None },
                    },
                    crate::ast::CapabilityDef {
                        name: "unused".to_owned(),
                        kind: CapabilityKind::NewModule,
                    },
                ],
                environment: vec![],
                intent: crate::ast::StructuredIntent {
                    description: "test".to_owned(),
                    properties: vec![crate::ast::Property {
                        capability: "builtins".to_owned(),
                        action: "print".to_owned(),
                    }],
                },
            }],
            types: vec![],
            modules: vec![],
        };
        assert_eq!(validate_for_expansion(&prog), Ok(()));
        let errors = validate(&prog);
        assert!(
            errors.iter().any(|e| matches!(
                e,
                IntentError::UnusedCapability { name }
                if name == "unused"
            )),
            "expected UnusedCapability for 'unused', got {errors:?}"
        );
    }

    #[test]
    fn valid_application_with_capabilities() {
        let prog = parse_intent(
            "\
application weather:
  capabilities:
    builtins: import
  intent:
    description: fetch weather
    properties:
      - uses builtins to print output
",
        );
        let errors = validate(&prog);
        assert!(errors.is_empty(), "expected no errors, got {errors:?}");
    }

    // ---------------------------------------------------------------------------
    // Test Utilities
    // ---------------------------------------------------------------------------

    /// Lexes and parses Intent source into an `IntentProgram`.
    fn parse_intent(source: &str) -> IntentProgram {
        let tokens = lex(source).unwrap();
        parse(&tokens).unwrap()
    }
}
