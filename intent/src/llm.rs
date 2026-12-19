use std::{collections::HashMap, time::Instant};

use cortex::{
    module::{ModuleApi, ModuleMap, extract_api},
    typed_ast::{TypedDeclaration, TypedProgram},
};

use crate::{
    ast::{Application, Capability, Pipeline, Property},
    error::IntentError,
    guardrails, prompt,
    provider::{Attempt, Claude, Generation, Outcome, Repair, Route, Target, Usage, digest, elapsed_us},
    validator,
};

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// The result of expanding an application that may include generated modules.
///
/// Contains the main `.synapse` source and any separately generated
/// module sources keyed by module name.
///
/// ```
/// # use intent::llm::ExpandedApplication;
/// # use std::collections::HashMap;
/// let ea = ExpandedApplication {
///     main_synapse: "function main() -> Int\n  returns 0\n".to_owned(),
///     modules: HashMap::new(),
/// };
/// assert!(ea.modules.is_empty());
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandedApplication {
    /// The main `.synapse` source code.
    pub main_synapse: String,
    /// Generated module sources, keyed by module name.
    pub modules: HashMap<String, String>,
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Expands a single [`Capability`] by calling the `claude` CLI.
///
/// Builds a structured prompt, invokes `claude -p`, validates
/// the response through cortex, and returns the generated
/// Synapse source. Requests one correction if the first attempt produces
/// invalid code.
///
/// # Errors
///
/// Returns [`IntentError`] if the `claude` CLI is unavailable,
/// fails, or produces invalid output.
///
/// [`Capability`]: crate::ast::Capability
/// [`IntentError`]: crate::error::IntentError
pub fn expand_with_claude(cap: &Capability) -> Result<String, IntentError> {
    validator::validate_capability_examples(cap)?;
    let mut claude = Claude::default();
    Ok(generate_capability(
        cap,
        &[],
        &ModuleMap::new(),
        None,
        &mut Generation::new(false, Some(&mut claude)),
    )?
    .0)
}

/// Generates a standalone `.synapse` module via the `claude` CLI.
///
/// Builds a module-specific prompt, invokes `claude -p`, validates
/// the response through cortex, and returns the generated Synapse
/// source. Requests one correction if the first attempt produces invalid code.
///
/// # Errors
///
/// Returns [`IntentError`] if the `claude` CLI is unavailable,
/// fails, or produces invalid output after two attempts.
///
/// [`IntentError`]: crate::error::IntentError
pub fn expand_new_module(
    module_name: &str,
    properties: &[Property],
    other_apis: &HashMap<String, ModuleApi>,
) -> Result<String, IntentError> {
    let mut claude = Claude::default();
    Ok(generate_module(
        module_name,
        properties,
        other_apis,
        None,
        &mut Generation::new(false, Some(&mut claude)),
    )?
    .0)
}

/// Expands an [`Application`] directly into `.synapse` source code
/// by calling the `claude` CLI.
///
/// `apis` provides the resolved public API for each declared
/// capability so the prompt shows the LLM exactly what functions
/// are available.
///
/// Returns the validated `.synapse` source string. Requests one correction
/// if the first attempt produces invalid code.
///
/// ```no_run
/// # use std::collections::HashMap;
/// # use intent::ast::*;
/// # use intent::llm::expand_application;
/// let app = Application {
///     name: "demo".to_owned(),
///     args: ArgsDef::default(),
///     capabilities: vec![],
///     environment: vec![],
///     intent: StructuredIntent {
///         description: "print hello world".to_owned(),
///         properties: vec![],
///     },
/// };
/// let synapse = expand_application(&app, &HashMap::new()).unwrap();
/// assert!(synapse.contains("function main"));
/// ```
///
/// # Errors
///
/// Returns [`IntentError`] if the `claude` CLI is unavailable,
/// fails, or produces invalid output.
///
/// [`Application`]: crate::ast::Application
/// [`IntentError`]: crate::error::IntentError
pub fn expand_application(app: &Application, apis: &HashMap<String, ModuleApi>) -> Result<String, IntentError> {
    validator::validate_application(app)?;
    let mut claude = Claude::default();
    Ok(generate_application(app, apis, &mut Generation::new(false, Some(&mut claude)))?.0)
}

/// Checks the declared imports and exact entry signature of a typed application.
/// This also applies when the code came from a cache.
///
/// # Errors
///
/// Returns [`IntentError::LlmOutputInvalid`] on an undeclared import or
/// a mismatch in name, parameter order, parameter type or return type.
///
/// ```
/// # use intent::{lexer::lex, parser::parse, llm::validate_application_output};
/// let src = "application demo:\n  args:\n    positional: city String\n  intent: greet";
/// let app = &parse(&lex(src).unwrap()).unwrap().applications[0];
/// let valid = cortex::compile_check("function main(String city) -> Int\n  returns 0").unwrap();
/// validate_application_output(app, &valid).unwrap();
/// let missing = cortex::compile_check("function helper() -> Int\n  returns 0").unwrap();
/// assert!(validate_application_output(app, &missing).is_err());
/// ```
pub fn validate_application_output(app: &Application, typed: &TypedProgram) -> Result<(), IntentError> {
    check_imports(app, typed)?;
    require_signature(&app.name, typed, "main", prompt::main_parameters(app), Some("Int"))
}

/// Extracts an API for a generated module after type checking it with its dependencies.
///
/// # Errors
///
/// Returns [`IntentError::LlmOutputInvalid`] for an application entry point or
/// a module that exports no functions.
///
/// ```
/// # use intent::llm::generated_module_api;
/// let valid = cortex::compile_check("pub function f() -> Int\n  returns 7").unwrap();
/// assert_eq!(
///     generated_module_api("math", &valid)
///         .unwrap()
///         .functions
///         .len(),
///     1
/// );
/// let private = cortex::compile_check("function f() -> Int\n  returns 7").unwrap();
/// assert!(generated_module_api("math", &private).is_err());
/// ```
pub fn generated_module_api(module_name: &str, typed: &TypedProgram) -> Result<ModuleApi, IntentError> {
    if typed
        .declarations
        .iter()
        .any(|decl| matches!(decl, TypedDeclaration::Function(f) if f.name == "main"))
    {
        return Err(invalid(module_name, "a generated module cannot define main"));
    }
    let api = extract_api(module_name, typed);
    if api.functions.is_empty() {
        return Err(invalid(module_name, "expected at least one public function"));
    }
    Ok(api)
}

/// Generates the main program and retains the actual typed tree for Axon.
pub(crate) fn generate_application(
    app: &Application,
    apis: &ModuleMap,
    generation: &mut Generation<'_>,
) -> Result<(String, TypedProgram), IntentError> {
    generate(
        generation,
        Target::Application,
        &app.name,
        prompt::build_application_prompt(app, apis),
        None,
        apis,
        |typed| {
            validate_application_output(app, &typed)?;
            Ok(typed)
        },
    )
}

/// Verifies exports inside the retry boundary, using all previously resolved module APIs.
pub(crate) fn generate_module(
    name: &str,
    properties: &[Property],
    apis: &ModuleMap,
    app: Option<&Application>,
    generation: &mut Generation<'_>,
) -> Result<(String, ModuleApi), IntentError> {
    generate(
        generation,
        Target::Module,
        name,
        prompt::build_new_module_prompt(name, properties, apis),
        None,
        apis,
        |typed| {
            if let Some(app) = app {
                check_imports(app, &typed)?;
            }
            generated_module_api(name, &typed)
        },
    )
}

/// Validates the requested capability and retains the parsed imports for composition.
pub(crate) fn generate_capability(
    cap: &Capability,
    pipelines: &[Pipeline],
    apis: &ModuleMap,
    example: Option<String>,
    generation: &mut Generation<'_>,
) -> Result<(String, TypedProgram), IntentError> {
    generate(
        generation,
        Target::Capability,
        &cap.name,
        prompt::build_capability_prompt(cap, pipelines, apis),
        example,
        apis,
        |typed| {
            let params = cap.inputs.iter().map(|p| (p.ty.as_str(), p.name.as_str()));
            require_signature(
                &cap.name,
                &typed,
                &cap.name,
                params,
                Some(cap.output.as_deref().unwrap_or("Int")),
            )?;
            Ok(typed)
        },
    )
}

/// Validates each response before accepting it. Only invalid generated text is retryable.
fn generate<T>(
    generation: &mut Generation<'_>,
    target: Target,
    name: &str,
    mut prompt: String,
    example: Option<String>,
    apis: &ModuleMap,
    verify: impl Fn(TypedProgram) -> Result<T, IntentError>,
) -> Result<(String, T), IntentError> {
    let provider = generation
        .provider
        .as_deref_mut()
        .ok_or_else(|| IntentError::LlmUnavailable {
            message: "model generation is disabled".to_owned(),
        })?;
    let check = |bytes: &[u8]| {
        let response = std::str::from_utf8(bytes).map_err(|_| invalid(name, "response is not UTF-8"))?;
        let code = extract_source(response).ok_or_else(|| invalid(name, "incomplete markdown fence"))?;
        let typed = cortex::compile_check_with_modules(code, apis).map_err(|e| invalid(name, e.to_string()))?;
        let checked = verify(typed)?;
        Ok((code.to_owned(), checked))
    };

    let mut feedback = example.map(|diagnostic| (Repair::Example, diagnostic));
    loop {
        let repair = feedback.as_ref().map(|(kind, _)| *kind);
        if let Some((kind, diagnostic)) = feedback.take() {
            generation.candidate.repair = Some(kind);
            prompt::append_repair(&mut prompt, target, name, &diagnostic);
        }
        generation.candidate.calls += 1;
        let start = Instant::now();
        let response = provider.generate(&prompt);
        let elapsed_us = elapsed_us(start);
        let (response, result) = match response {
            Ok(response) => {
                let result = check(&response.bytes);
                (Some(response), result)
            },
            Err(error) => (None, Err(error.into())),
        };
        if let Some(trace) = &mut generation.trace {
            trace.push(Attempt {
                name: name.to_owned(),
                attempt: if repair.is_some() { 2 } else { 1 },
                repair,
                elapsed_us,
                input_sha256: digest(prompt.as_bytes()),
                outcome: match (&response, &result) {
                    (None, _) => Outcome::Failed,
                    (Some(_), Err(_)) => Outcome::Invalid,
                    (Some(_), Ok(_)) => Outcome::Accepted,
                },
                output_sha256: response.as_ref().map(|r| digest(&r.bytes)),
                route: Route::Provider {
                    model: provider.model().map(str::to_owned),
                    prompt_version: prompt::VERSION,
                    provider: provider.name().to_owned(),
                    usage: response.map_or_else(Usage::default, |r| r.usage),
                },
                target,
            });
        }
        match result {
            Err(IntentError::LlmOutputInvalid { message, .. }) if generation.candidate.repair.is_none() => {
                generation.candidate.fragments.clear();
                feedback = Some((Repair::Compiler, format!("Compiler error: {message}")));
            },
            result => return result,
        }
    }
}

/// Removes a complete outer Markdown fence, including its optional language tag.
fn extract_source(response: &str) -> Option<&str> {
    let trimmed = response.trim();
    if !trimmed.starts_with("```") {
        return Some(trimmed);
    }
    let (_, fenced) = trimmed.split_once('\n')?;
    let (code, closing) = fenced.rsplit_once('\n')?;
    (closing.trim() == "```").then(|| code.trim())
}

/// Checks imports without parsing the same source twice.
fn check_imports(app: &Application, typed: &TypedProgram) -> Result<(), IntentError> {
    guardrails::check_imports(&typed.imports, &app.capabilities)
        .map_err(|suggestions| invalid(&app.name, guardrails::format_suggestions(&suggestions)))
}

/// Checks parameter names too, since swapping same-typed arguments silently changes behavior.
pub(crate) fn require_signature<'a>(
    owner: &str,
    typed: &TypedProgram,
    name: &str,
    mut parameters: impl Iterator<Item = (&'a str, &'a str)>,
    result: Option<&str>,
) -> Result<(), IntentError> {
    let func = typed
        .declarations
        .iter()
        .find_map(|decl| match decl {
            TypedDeclaration::Function(f) if f.name == name => Some(f),
            _ => None,
        })
        .ok_or_else(|| invalid(owner, format!("missing function '{name}'")))?;
    let matches = func.params.iter().all(|p| {
        parameters
            .next()
            .is_some_and(|(ty, binding)| p.name == binding && p.ty.to_string() == ty)
    }) && parameters.next().is_none();
    if !matches || result.is_some_and(|ty| func.return_type.to_string() != ty) {
        return Err(invalid(owner, format!("signature mismatch for '{name}'")));
    }
    Ok(())
}

/// Formats a retryable error for one model response.
fn invalid(name: &str, message: impl Into<String>) -> IntentError {
    IntentError::LlmOutputInvalid {
        name: name.to_owned(),
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lexer::lex, parser::parse};

    #[test]
    fn repair_contains_the_original_compiler_error_and_the_entry_name() -> Result<(), IntentError> {
        use crate::provider::{Provider, ProviderError, Response};

        /// Keep both requests for comparison.
        #[derive(Default)]
        struct Capture(Vec<String>);
        impl Provider for Capture {
            fn name(&self) -> &str {
                "capture"
            }

            fn generate(&mut self, prompt: &str) -> Result<Response, ProviderError> {
                self.0.push(prompt.to_owned());
                Ok(Response::from(if self.0.len() == 1 {
                    "function main() -> Int\n  returns missing"
                } else {
                    "function main() -> Int\n  returns 8"
                }))
            }
        }
        let program = parse(&lex("application demo:\n  intent: eight")?)?;
        let mut capture = Capture::default();
        let mut generation = Generation::new(false, Some(&mut capture));
        let (code, _) = generate_application(&program.applications[0], &ModuleMap::new(), &mut generation)?;
        assert!(code.contains("returns 8"));
        assert_eq!(generation.candidate.calls(), 2);
        assert_eq!(capture.0.len(), 2);
        assert!(capture.0[1].starts_with(&capture.0[0]));
        assert!(capture.0[1].contains("REPAIR application 'demo'"));
        assert!(capture.0[1].contains("undefined variable 'missing'"));
        Ok(())
    }

    #[test]
    fn fences_must_wrap_a_complete_body() {
        assert_eq!(extract_source("```\n"), None);
        assert_eq!(extract_source("```synapse\nabc"), None);
        assert_eq!(extract_source("```synapse\r\nabc\r\n```"), Some("abc"));
        assert_eq!(extract_source(" abc\n"), Some("abc"));
    }

    #[test]
    fn application_validation_checks_exact_entry_and_imports() {
        let source = "application demo:\n  args:\n    verb: command\n    positional: path String\n  intent: run";
        let app = &parse(&lex(source).unwrap()).unwrap().applications[0];
        for code in [
            "function other() -> Int\n  returns 1",
            "function main(String path, String command) -> Int\n  returns 1",
            "function main(String command, Int path) -> Int\n  returns 1",
            "function main(String command, String path) -> Bool\n  returns true",
            "import builtins\nfunction main(String command, String path) -> Int\n  returns 0",
        ] {
            let typed = cortex::compile_check(code).unwrap();
            assert!(validate_application_output(app, &typed).is_err(), "{code}");
        }
        let ok = cortex::compile_check("function main(String command, String path) -> Int\n  returns 0").unwrap();
        validate_application_output(app, &ok).unwrap();
    }

    #[test]
    fn module_needs_exports_and_cannot_contain_main() {
        for code in [
            "function helper() -> Int\n  returns 7",
            "pub function main() -> Int\n  returns 0",
        ] {
            let typed = cortex::compile_check(code).unwrap();
            assert!(generated_module_api("math", &typed).is_err());
        }
    }

    #[test]
    fn generated_api_preserves_public_signatures_and_excludes_private_helpers() {
        let code = "pub function add(Int x, Int y) -> Int\n  returns x + hidden(y)\nfunction hidden(Int y) -> Int\n  returns y";
        let typed = cortex::compile_check(code).unwrap();
        let api = generated_module_api("calc", &typed).unwrap();
        assert_eq!(api.name, "calc");
        assert_eq!(api.functions.len(), 1);
        assert_eq!(api.functions[0].name, "add");
        assert_eq!(api.functions[0].params.len(), 2);
    }
}
