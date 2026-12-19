use std::{collections::HashMap, fmt::Write as _};

use cortex::module::{ModuleApi, ModuleMap};

use crate::{
    ast::{Application, Capability, CapabilityKind, Pipeline, Property},
    provider::Target,
};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Revision of the generation prompts, including embedded language guidance.
pub const VERSION: u32 = 2;

/// The Synapse language reference, compiled in from `docs/language.md`.
const LANGUAGE_SPEC: &str = include_str!("../../docs/language.md");

/// Built-in function signatures, repeated prominently in every prompt.
const BUILTIN_SIGNATURES: &str = "\
BUILT-IN FUNCTIONS (these exist and MUST be used correctly):
  print(String) -> Int       : prints a string to stdout, returns 0
  http_get(String) -> String : fetches a URL, returns the response body as String
  concat(String, String) -> String : concatenates two strings, returns String

CRITICAL TYPE RULES:
  - http_get ALWAYS returns String, never Int
  - print ALWAYS returns Int, never String
  - concat ALWAYS returns String
  - A function that calls http_get and returns its result MUST have return type String
  - A function that calls print and returns its result MUST have return type Int
  - main should return Int (0 for success)";

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Keep the original signatures, examples and constraints on the repair call.
pub(crate) fn append_repair(prompt: &mut String, target: Target, name: &str, diagnostic: &str) {
    let declaration = match target {
        Target::Application => "application",
        Target::Capability => "capability",
        Target::Module => "module",
    };
    write!(
        prompt,
        "\n\nREPAIR {declaration} '{name}'\n{diagnostic}\nReturn the complete corrected Synapse source only."
    )
    .expect("write to string");
}

/// Builds a prompt for the provider to expand a single [`Capability`]
/// into valid Synapse code. Includes the full language specification.
///
/// ```
/// # use intent::{lexer::lex, parser::parse, prompt::build_prompt};
/// let source = "module demo:\n  capability hello:\n    output: Int\n    intent: print hello";
/// let program = parse(&lex(source).unwrap()).unwrap();
/// let prompt = build_prompt(&program.modules[0].capabilities[0]);
/// assert!(prompt.contains("imports before any function declarations"));
/// ```
///
/// [`Capability`]: crate::ast::Capability
pub fn build_prompt(cap: &Capability) -> String {
    build_capability_prompt(cap, &[], &ModuleMap::new())
}

/// Attach only visible examples for this declaration and chains that use it.
pub(crate) fn build_capability_prompt(cap: &Capability, pipelines: &[Pipeline], apis: &ModuleMap) -> String {
    let apis_section = format_apis(apis, None);
    let mut examples = String::new();
    if !cap.examples.is_empty() {
        examples.push_str("\nREQUIRED EXAMPLES:\n");
        for case in &cap.examples {
            writeln!(examples, "  {case}").expect("write to string");
        }
    }
    for pipe in pipelines {
        if pipe.examples.is_empty() || !pipe.steps.iter().any(|step| step.capability == cap.name) {
            continue;
        }
        let chain = pipe
            .steps
            .iter()
            .map(|step| format!("{}({})", step.capability, step.args.join(", ")))
            .collect::<Vec<_>>()
            .join(" -> ");
        writeln!(
            examples,
            "\nPipeline {} calls {chain}. These examples apply to the whole pipeline. Do not implement it.",
            pipe.name
        )
        .expect("write to string");
        for case in &pipe.examples {
            writeln!(examples, "  {case}").expect("write to string");
        }
    }
    let params = format_parameters(cap);
    let output = cap.output.as_deref().unwrap_or("Int");

    format!(
        r#"You are generating code in Synapse, a purely functional language.

Prompt version {VERSION}
{BUILTIN_SIGNATURES}

SYNAPSE LANGUAGE REFERENCE:
{LANGUAGE_SPEC}
{apis_section}
RULES:
1. ONLY use Cons/Nil patterns when the scrutinee is a List type
2. ONLY use true/false patterns when the scrutinee is a Bool expression
3. ONLY use integer literal patterns when the scrutinee is an Int
4. All variables must be declared as function parameters or value bindings
5. Every variable used must be defined. Do not reference undefined names.
6. If you need helper functions, define them BEFORE the main function.
7. The function MUST return type {output}. Verify your return expression matches.

GENERATE THIS FUNCTION:
  Name: {name}
  Parameters: {params}
  Return type: {output}
  Behavior: {intent}
{examples}
Output ONLY valid Synapse code. No markdown, no backticks, no explanation, no comments.
Place any required imports before any function declarations."#,
        name = cap.name,
        intent = cap.intent,
    )
}

/// Parameter order and spelling are part of the generation request.
pub(crate) fn format_parameters(cap: &Capability) -> String {
    cap.inputs
        .iter()
        .map(|p| format!("{} {}", p.ty, p.name))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The application entry point uses the same order for prompting and validation.
/// Each pair contains the declared Synapse type and binding name.
pub(crate) fn main_parameters(app: &Application) -> impl Iterator<Item = (&str, &str)> {
    app.args
        .verb
        .iter()
        .map(|name| ("String", name.as_str()))
        .chain(
            app.args
                .flags
                .iter()
                .map(|flag| (flag.ty.as_deref().unwrap_or("Bool"), flag.long_name.as_str())),
        )
        .chain(
            app.args
                .positionals
                .iter()
                .map(|pos| (pos.ty.as_str(), pos.binding.as_str())),
        )
        .chain(
            app.environment
                .iter()
                .map(|env| (env.ty.as_str(), env.binding.as_str())),
        )
}

/// Builds a prompt for the provider to expand an [`Application`]
/// directly into valid `.synapse` code in a single LLM call.
///
/// The prompt includes the full language spec, built-in signatures,
/// declared capabilities with their resolved APIs, the structured intent
/// (description + properties), and complete `.synapse` examples.
///
/// When `apis` is non-empty, each capability's known function
/// signatures are listed so the LLM sees exactly what is available.
///
/// [`Application`]: crate::ast::Application
pub fn build_application_prompt(app: &Application, apis: &HashMap<String, ModuleApi>) -> String {
    let main_params = main_parameters(app)
        .map(|(ty, name)| format!("{ty} {name}"))
        .collect::<Vec<_>>()
        .join(", ");
    let main_sig = format!("function main({main_params}) -> Int");

    let capabilities_section = format_capabilities(app, apis);
    let intent_section = format_intent(app);

    format!(
        r#"You are generating a complete program in Synapse, a purely functional language.

Prompt version {VERSION}
{BUILTIN_SIGNATURES}

SYNAPSE LANGUAGE REFERENCE:
{LANGUAGE_SPEC}
{capabilities_section}
APPLICATION TO IMPLEMENT:
  Name: {name}
  Main signature: {main_sig}
{intent_section}
RULES:
1. Output a complete, valid .synapse program (one or more function definitions)
2. The main function MUST have this exact signature: {main_sig}
3. main MUST return Int (0 for success)
4. If you need helper functions, define them BEFORE main
5. ONLY use Cons/Nil patterns when the scrutinee is a List type
6. ONLY use true/false patterns when the scrutinee is a Bool expression
7. ONLY use integer literal patterns when the scrutinee is an Int
8. All variables must be declared as function parameters or value bindings
9. Every variable used must be defined. Do not reference undefined names.
10. Verify return types: http_get returns String, print returns Int, concat returns String
11. You may ONLY use capabilities declared in AVAILABLE CAPABILITIES above
12. When builtins capability is declared, use `import builtins` and call functions as builtins.print(), builtins.http_get(), builtins.concat()

EXAMPLE 1 (pure computation):

function factorial(Int n) -> Int
  returns match n
    when 0 -> 1
    otherwise -> n * factorial(n - 1)

function main() -> Int
  returns factorial(10)

EXAMPLE 2 (IO with built-ins, taking a CLI arg):

import builtins

function fetch_weather(String city) -> String
  value url = builtins.concat("https://wttr.in/", builtins.concat(city, "?format=3"))
  returns builtins.http_get(url)

function main(String city) -> Int
  value report = fetch_weather(city)
  value _ = builtins.print(report)
  returns 0

Output ONLY valid Synapse code. No markdown, no backticks, no explanation, no comments.
Start directly with "import" or "function"."#,
        name = app.name,
    )
}

/// Builds a prompt for the provider to generate a standalone
/// `.synapse` module with `pub` functions.
///
/// The prompt includes:
/// - The module name
/// - Properties that reference this module (filtered from `properties`)
/// - APIs of other capabilities the module may reference
/// - The Synapse language spec and built-in signatures
/// - Instructions requiring all functions to be `pub`
///
/// ```
/// # use std::collections::HashMap;
/// # use intent::prompt::build_new_module_prompt;
/// # use intent::ast::Property;
/// let props = vec![Property {
///     capability: "calculator".to_owned(),
///     action: "compute the factorial".to_owned(),
/// }];
/// let prompt = build_new_module_prompt("calculator", &props, &HashMap::new());
/// assert!(prompt.contains("calculator"));
/// assert!(prompt.contains("compute the factorial"));
/// assert!(prompt.contains("pub"));
/// assert!(prompt.contains("imports before any function declarations"));
/// ```
pub fn build_new_module_prompt(
    module_name: &str,
    properties: &[Property],
    other_apis: &HashMap<String, ModuleApi>,
) -> String {
    let relevant: Vec<&Property> = properties.iter().filter(|p| p.capability == module_name).collect();

    let mut purpose = String::new();
    for prop in &relevant {
        purpose.push_str(&format!("  - {}\n", prop.action));
    }
    if purpose.is_empty() {
        purpose.push_str("  - (no specific properties provided)\n");
    }

    let apis_section = format_apis(other_apis, Some(module_name));

    format!(
        r#"You are generating a Synapse MODULE named "{module_name}".

Prompt version {VERSION}
{BUILTIN_SIGNATURES}

SYNAPSE LANGUAGE REFERENCE:
{LANGUAGE_SPEC}
{apis_section}MODULE TO GENERATE:
  Name: {module_name}
  Purpose:
{purpose}
RULES:
1. ALL functions MUST be declared with `pub`
2. Output valid .synapse code only
3. No markdown, no backticks, no explanation, no comments
4. Do NOT define a main function
5. Place any required imports before any function declarations
6. ONLY use Cons/Nil patterns when the scrutinee is a List type
7. ONLY use true/false patterns when the scrutinee is a Bool expression
8. ONLY use integer literal patterns when the scrutinee is an Int
9. All variables must be declared as function parameters or value bindings
10. Every variable used must be defined. Do not reference undefined names.
11. If you need helper functions, define them with `pub` BEFORE the functions that use them
12. Verify return types: http_get returns String, print returns Int, concat returns String

EXAMPLE MODULE:

pub function factorial(Int n) -> Int
  returns match n
    when 0 -> 1
    otherwise -> n * factorial(n - 1)

pub function double(Int x) -> Int
  returns x * 2

Output ONLY valid Synapse code."#,
    )
}

// ---------------------------------------------------------------------------
// Prompt Formatting Utilities
// ---------------------------------------------------------------------------

/// Keep the API order independent of randomized map iteration.
fn format_apis(other_apis: &ModuleMap, exclude: Option<&str>) -> String {
    let mut apis_section = String::new();
    if !other_apis.is_empty() {
        apis_section.push_str("\nOTHER AVAILABLE MODULE APIs:\n");
        let mut modules: Vec<_> = other_apis.iter().collect();
        modules.sort_unstable_by_key(|(name, _)| *name);
        for (name, api) in modules {
            if Some(name.as_str()) == exclude {
                continue;
            }
            apis_section.push_str(&format!("  {name}:\n"));
            format_api_functions(&mut apis_section, Some(api));
        }
        apis_section.push('\n');
    }
    apis_section
}

/// Formats the capabilities section for the application prompt.
///
/// When resolved APIs are available, function signatures are listed
/// under each capability so the LLM knows exactly what to call.
fn format_capabilities(app: &Application, apis: &HashMap<String, ModuleApi>) -> String {
    if app.capabilities.is_empty() {
        return String::new();
    }

    let mut out = String::from("\nAVAILABLE CAPABILITIES:\n");

    for cap in &app.capabilities {
        out.push_str(&format!("\n  {} ({})", cap.name, describe_kind(&cap.kind)));

        match &cap.kind {
            CapabilityKind::Import { .. } if cap.name == "builtins" => {
                out.push_str(":\n");
                format_api_functions(&mut out, apis.get(&cap.name));
                out.push_str(
                    "    Use `import builtins` and call as \
                     builtins.print(), etc.\n",
                );
            },
            CapabilityKind::Import { .. } => {
                out.push_str(":\n");
                format_api_functions(&mut out, apis.get(&cap.name));
                if api_is_empty(apis.get(&cap.name)) {
                    out.push_str(&format!("    Import resolved by name '{name}'\n", name = cap.name,));
                } else {
                    out.push_str(&format!(
                        "    Use `import {name}` and call with \
                         {name}.<function>().\n",
                        name = cap.name,
                    ));
                }
            },
            CapabilityKind::ImportRustCrate { spec } => {
                let mut desc = format!(":\n    Cargo crate {}", spec.name);
                if let Some(ref v) = spec.version {
                    desc.push_str(&format!(" {v}"));
                }
                desc.push('\n');
                out.push_str(&desc);
                if api_is_empty(apis.get(&cap.name)) {
                    out.push_str(
                        "    (API not yet available \
                         - use standard patterns)\n",
                    );
                } else {
                    format_api_functions(&mut out, apis.get(&cap.name));
                }
            },
            CapabilityKind::NewModule => {
                out.push_str(":\n");
                if api_is_empty(apis.get(&cap.name)) {
                    out.push_str(
                        "    YOU MUST GENERATE THIS MODULE.\n\
                         \x20   Define it with `pub` functions \
                         before `main`.\n",
                    );
                } else {
                    format_api_functions(&mut out, apis.get(&cap.name));
                    out.push_str(&format!(
                        "    This module has been generated. Use \
                         `import {name}` and call with \
                         {name}.<function>().\n\
                         \x20   Do NOT redefine these functions. \
                         Only call them.\n",
                        name = cap.name,
                    ));
                }
            },
            CapabilityKind::NewCrate => {
                out.push_str(":\n");
                out.push_str("    Crate generation is unsupported.\n");
            },
        }
    }

    out.push('\n');
    out
}

/// Checks whether an optional API has no public declarations.
fn api_is_empty(api: Option<&ModuleApi>) -> bool {
    api.is_none_or(|a| a.functions.is_empty() && a.values.is_empty())
}

/// Appends public signatures and value types from a resolved API to the output.
fn format_api_functions(out: &mut String, api: Option<&ModuleApi>) {
    let Some(api) = api else { return };
    for (name, ty) in &api.values {
        out.push_str(&format!("    value {name}: {ty}\n"));
    }
    for f in &api.functions {
        let params = f
            .params
            .iter()
            .map(|(_, ty)| format_synapse_type(ty))
            .collect::<Vec<_>>()
            .join(", ");
        let ret = format_synapse_type(&f.return_type);
        out.push_str(&format!("    {}({params}) -> {ret}\n", f.name));
    }
}

/// Formats a cortex [`Type`] as a Synapse type name.
///
/// [`Type`]: cortex::ast::Type
fn format_synapse_type(ty: &cortex::ast::Type) -> String {
    match ty {
        cortex::ast::Type::Int => "Int".to_owned(),
        cortex::ast::Type::Bool => "Bool".to_owned(),
        cortex::ast::Type::Str => "String".to_owned(),
        cortex::ast::Type::List(inner) => {
            format!("List<{}>", format_synapse_type(inner))
        },
    }
}

/// Returns a human-readable description of a [`CapabilityKind`].
///
/// [`CapabilityKind`]: crate::ast::CapabilityKind
fn describe_kind(kind: &CapabilityKind) -> &'static str {
    match kind {
        CapabilityKind::Import { .. } => "import",
        CapabilityKind::ImportRustCrate { .. } => "rust crate",
        CapabilityKind::NewModule => "new module",
        CapabilityKind::NewCrate => "new crate",
    }
}

/// Formats the intent section for the application prompt.
fn format_intent(app: &Application) -> String {
    if app.capabilities.is_empty() && app.intent.properties.is_empty() {
        return format!("  Intent: {}\n", app.intent.description);
    }

    let mut out = String::new();
    out.push_str(&format!("  Description: {}\n", app.intent.description));

    if !app.intent.properties.is_empty() {
        out.push_str("  Properties:\n");
        for prop in &app.intent.properties {
            out.push_str(&format!("    - uses {} to {}\n", prop.capability, prop.action));
        }
    }

    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use cortex::{
        ast::Type,
        module::{FunctionSig, ModuleApi},
    };

    use super::*;
    use crate::ast::{
        ArgsDef, CapabilityDef, CapabilityKind, PositionalDef, Property, RustCrateSpec, StructuredIntent,
    };

    #[test]
    fn capability_prompts_scope_visible_examples_to_their_target_and_show_resolved_apis() {
        let input = r#"module demo:
  capability render:
    input: String text
    output: String
    intent: quote the text
    examples:
      - render("one") -> "\"one\""
  capability echo:
    input: String text
    output: String
    intent: echo
    examples:
      - echo("unrelated") -> "unrelated"
  pipeline chain:
    render(x) -> echo(y)
    examples:
      - chain("two") -> "\"two\""
  pipeline other:
    echo(x)
    examples:
      - other("unused") -> "unused""#;
        let parsed = crate::parser::parse(&crate::lexer::lex(input).unwrap()).unwrap();
        crate::validator::validate_for_expansion(&parsed).unwrap();
        let module = &parsed.modules[0];
        let api = cortex::compile_check("pub function answer() -> Int\n  returns 42").unwrap();
        let apis = ModuleMap::from([("math".to_owned(), cortex::module::extract_api("math", &api))]);
        let prompt = build_capability_prompt(&module.capabilities[0], &module.pipelines, &apis);
        assert!(prompt.contains(r#"render("one") -> "\"one\"""#));
        assert!(prompt.contains("render(x) -> echo(y)"));
        assert!(prompt.contains(r#"chain("two") -> "\"two\"""#));
        assert!(!prompt.contains("unrelated"));
        assert!(!prompt.contains("unused"));
        assert!(prompt.contains("math:\n    answer() -> Int"));
        assert!(prompt.contains(&format!("Prompt version {VERSION}")));
    }

    #[test]
    fn generated_capabilities_and_modules_allow_leading_imports() {
        let cap = Capability {
            examples: vec![],
            name: "hello".to_owned(),
            inputs: vec![],
            output: Some("Int".to_owned()),
            intent: "print a greeting".to_owned(),
        };
        for prompt in [
            build_prompt(&cap),
            build_new_module_prompt("demo", &[], &HashMap::new()),
        ] {
            assert!(prompt.contains("imports before any function declarations"));
            assert!(!prompt.contains("Start directly with"));
        }
    }

    #[test]
    fn prompt_includes_builtin_api_from_resolved_apis() {
        let app = make_app(vec![CapabilityDef {
            name: "builtins".to_owned(),
            kind: CapabilityKind::Import { path: None },
        }]);

        let mut apis = HashMap::new();
        apis.insert(
            "builtins".to_owned(),
            ModuleApi {
                values: vec![],
                name: "builtins".to_owned(),
                functions: vec![
                    FunctionSig {
                        name: "print".to_owned(),
                        params: vec![("s".to_owned(), Type::Str)],
                        return_type: Type::Int,
                    },
                    FunctionSig {
                        name: "http_get".to_owned(),
                        params: vec![("url".to_owned(), Type::Str)],
                        return_type: Type::Str,
                    },
                    FunctionSig {
                        name: "concat".to_owned(),
                        params: vec![("a".to_owned(), Type::Str), ("b".to_owned(), Type::Str)],
                        return_type: Type::Str,
                    },
                ],
            },
        );

        let prompt = build_application_prompt(&app, &apis);
        assert!(
            prompt.contains("print(String) -> Int"),
            "prompt should contain print signature"
        );
        assert!(
            prompt.contains("http_get(String) -> String"),
            "prompt should contain http_get signature"
        );
        assert!(
            prompt.contains("concat(String, String) -> String"),
            "prompt should contain concat signature"
        );
        assert!(
            prompt.contains("import builtins"),
            "prompt should mention import builtins"
        );
    }

    #[test]
    fn prompt_includes_new_module_generation_directive() {
        let app = make_app(vec![CapabilityDef {
            name: "weather_api".to_owned(),
            kind: CapabilityKind::NewModule,
        }]);

        let prompt = build_application_prompt(&app, &HashMap::new());
        assert!(
            prompt.contains("YOU MUST GENERATE THIS MODULE"),
            "prompt should tell LLM to generate: {prompt}"
        );
        assert!(
            prompt.contains("weather_api (new module)"),
            "prompt should label the capability"
        );
    }

    #[test]
    fn public_values_are_available_to_apps_and_generated_modules() {
        let app = make_app(vec![CapabilityDef {
            name: "constants".to_owned(),
            kind: CapabilityKind::Import { path: None },
        }]);
        let api = ModuleApi {
            name: "constants".to_owned(),
            values: vec![("answer".to_owned(), Type::Int)],
            functions: vec![],
        };
        let apis = HashMap::from([(api.name.clone(), api)]);
        let main = build_application_prompt(&app, &apis);
        assert!(main.contains("value answer: Int"));
        assert!(main.contains("import constants"));
        assert!(build_new_module_prompt("calc", &[], &apis).contains("value answer: Int"));
    }

    #[test]
    fn prompt_includes_imported_module_api() {
        let app = make_app(vec![CapabilityDef {
            name: "math".to_owned(),
            kind: CapabilityKind::Import { path: None },
        }]);

        let mut apis = HashMap::new();
        apis.insert(
            "math".to_owned(),
            ModuleApi {
                values: vec![],
                name: "math".to_owned(),
                functions: vec![FunctionSig {
                    name: "factorial".to_owned(),
                    params: vec![("n".to_owned(), Type::Int)],
                    return_type: Type::Int,
                }],
            },
        );

        let prompt = build_application_prompt(&app, &apis);
        assert!(
            prompt.contains("factorial(Int) -> Int"),
            "prompt should list factorial: {prompt}"
        );
        assert!(prompt.contains("import math"), "prompt should mention import math");
    }

    #[test]
    fn prompt_rust_crate_shows_not_yet_available() {
        let app = make_app(vec![CapabilityDef {
            name: "serde_json".to_owned(),
            kind: CapabilityKind::ImportRustCrate {
                spec: RustCrateSpec {
                    name: "serde_json".to_owned(),
                    version: Some("1.0.140".to_owned()),
                    path: None,
                    git: None,
                },
            },
        }]);

        let prompt = build_application_prompt(&app, &HashMap::new());
        assert!(
            prompt.contains("serde_json 1.0.140"),
            "prompt should show crate name and version"
        );
        assert!(
            prompt.contains("API not yet available"),
            "prompt should note API unavailable"
        );
    }

    #[test]
    fn prompt_with_empty_apis_still_works() {
        let app = make_app(vec![CapabilityDef {
            name: "builtins".to_owned(),
            kind: CapabilityKind::Import { path: None },
        }]);

        let prompt = build_application_prompt(&app, &HashMap::new());
        assert!(
            prompt.contains("AVAILABLE CAPABILITIES"),
            "prompt should have capabilities section"
        );
        assert!(prompt.contains("builtins (import)"), "prompt should label import");
    }

    #[test]
    fn prompt_no_capabilities_omits_section() {
        let app = make_app(vec![]);
        let prompt = build_application_prompt(&app, &HashMap::new());
        assert!(
            !prompt.contains("\nAVAILABLE CAPABILITIES:\n"),
            "no capabilities section header when none declared"
        );
    }

    #[test]
    fn format_synapse_type_list() {
        assert_eq!(format_synapse_type(&Type::List(Box::new(Type::Int))), "List<Int>");
        assert_eq!(
            format_synapse_type(&Type::List(Box::new(Type::List(Box::new(Type::Str))))),
            "List<List<String>>"
        );
    }

    #[test]
    fn prompt_includes_imported_rust_module_functions() {
        let app = make_app(vec![CapabilityDef {
            name: "helper".to_owned(),
            kind: CapabilityKind::Import {
                path: Some("helper.rs".to_owned()),
            },
        }]);

        let mut apis = HashMap::new();
        apis.insert(
            "helper".to_owned(),
            ModuleApi {
                values: vec![],
                name: "helper".to_owned(),
                functions: vec![FunctionSig {
                    name: "greet".to_owned(),
                    params: vec![("name".to_owned(), Type::Str)],
                    return_type: Type::Str,
                }],
            },
        );

        let prompt = build_application_prompt(&app, &apis);
        assert!(
            prompt.contains("greet(String) -> String"),
            "prompt should list greet: {prompt}"
        );
        assert!(prompt.contains("import helper"), "prompt should mention import helper");
    }

    #[test]
    fn new_module_prompt_includes_module_name() {
        let props = vec![Property {
            capability: "calculator".to_owned(),
            action: "compute the factorial".to_owned(),
        }];
        let prompt = build_new_module_prompt("calculator", &props, &HashMap::new());
        assert!(
            prompt.contains("calculator"),
            "prompt must mention the module name: {prompt}"
        );
    }

    #[test]
    fn new_module_prompt_includes_relevant_properties() {
        let props = vec![
            Property {
                capability: "calculator".to_owned(),
                action: "compute the factorial".to_owned(),
            },
            Property {
                capability: "builtins".to_owned(),
                action: "print the result".to_owned(),
            },
        ];
        let prompt = build_new_module_prompt("calculator", &props, &HashMap::new());
        assert!(
            prompt.contains("compute the factorial"),
            "prompt must include calculator property: {prompt}"
        );
        assert!(
            !prompt.contains("print the result"),
            "prompt must not include unrelated property: {prompt}"
        );
    }

    #[test]
    fn new_module_prompt_includes_other_apis() {
        let props = vec![Property {
            capability: "parser".to_owned(),
            action: "parse input".to_owned(),
        }];
        let mut apis = HashMap::new();
        apis.insert(
            "builtins".to_owned(),
            ModuleApi {
                values: vec![],
                name: "builtins".to_owned(),
                functions: vec![FunctionSig {
                    name: "print".to_owned(),
                    params: vec![("s".to_owned(), Type::Str)],
                    return_type: Type::Int,
                }],
            },
        );
        let prompt = build_new_module_prompt("parser", &props, &apis);
        assert!(
            prompt.contains("print(String) -> Int"),
            "prompt must list other module's API: {prompt}"
        );
        assert!(
            prompt.contains("builtins:"),
            "prompt must label the other module: {prompt}"
        );
    }

    #[test]
    fn new_module_prompt_requires_pub() {
        let prompt = build_new_module_prompt("calc", &[], &HashMap::new());
        assert!(prompt.contains("pub"), "prompt must require pub functions: {prompt}");
    }

    #[test]
    fn new_module_prompt_forbids_main() {
        let prompt = build_new_module_prompt("calc", &[], &HashMap::new());
        assert!(
            prompt.contains("Do NOT define a main function"),
            "prompt must forbid main: {prompt}"
        );
    }

    #[test]
    fn new_module_prompt_includes_language_spec() {
        let prompt = build_new_module_prompt("calc", &[], &HashMap::new());
        assert!(
            prompt.contains("SYNAPSE LANGUAGE REFERENCE"),
            "prompt must include language spec: {prompt}"
        );
    }

    #[test]
    fn application_prompt_with_generated_module_api() {
        let app = make_app(vec![CapabilityDef {
            name: "calculator".to_owned(),
            kind: CapabilityKind::NewModule,
        }]);

        let mut apis = HashMap::new();
        apis.insert(
            "calculator".to_owned(),
            ModuleApi {
                values: vec![],
                name: "calculator".to_owned(),
                functions: vec![FunctionSig {
                    name: "factorial".to_owned(),
                    params: vec![("n".to_owned(), Type::Int)],
                    return_type: Type::Int,
                }],
            },
        );

        let prompt = build_application_prompt(&app, &apis);
        assert!(
            prompt.contains("factorial(Int) -> Int"),
            "prompt must show generated module's API: {prompt}"
        );
        assert!(
            prompt.contains("import calculator"),
            "prompt must tell LLM to import the module: {prompt}"
        );
        assert!(
            prompt.contains("Do NOT redefine"),
            "prompt must tell LLM not to redefine: {prompt}"
        );
        assert!(
            !prompt.contains("YOU MUST GENERATE THIS MODULE"),
            "prompt must not ask LLM to generate when API exists: {prompt}"
        );
    }

    // ---------------------------------------------------------------------------
    // Test Utilities
    // ---------------------------------------------------------------------------

    /// Creates a minimal application with given capabilities.
    fn make_app(capabilities: Vec<CapabilityDef>) -> Application {
        let props: Vec<Property> = capabilities
            .iter()
            .map(|c| Property {
                capability: c.name.clone(),
                action: "do something".to_owned(),
            })
            .collect();

        Application {
            name: "test".to_owned(),
            args: ArgsDef {
                verb: None,
                flags: vec![],
                positionals: vec![PositionalDef {
                    binding: "city".to_owned(),
                    ty: "String".to_owned(),
                }],
            },
            capabilities,
            environment: vec![],
            intent: StructuredIntent {
                description: "test application".to_owned(),
                properties: props,
            },
        }
    }
}
