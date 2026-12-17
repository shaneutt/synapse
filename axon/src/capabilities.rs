use std::{collections::HashMap, error::Error, path::Path};

use cortex::{
    ast::Type,
    module::{FunctionSig, ModuleApi},
};
use intent::ast::CapabilityDef;

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Resolves public APIs for each declared capability.
///
/// Returns a map from capability name to its [`ModuleApi`]. The API
/// is used in the LLM prompt so the model knows exactly what
/// functions are available from each capability. Rust files expose
/// one-line public free functions taking `i64`, `bool`, `String` or `&str`.
/// They may return an owned scalar or unit. Unit becomes the integer zero.
///
/// ```
/// # use axon::capabilities::resolve_capability_apis;
/// # use intent::ast::{CapabilityDef, CapabilityKind};
/// # let tmp = tempfile::tempdir()?;
/// std::fs::write(
///     tmp.path().join("helper.rs"),
///     "pub fn f(n: i32) -> i32 { n }",
/// )?;
/// let cap = CapabilityDef {
///     name: "helper".into(),
///     kind: CapabilityKind::Import {
///         path: Some("helper.rs".into()),
///     },
/// };
/// let apis = resolve_capability_apis(tmp.path(), &[cap])?;
/// assert!(apis["helper"].functions.is_empty());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// Returns an error if an existing synapse module cannot be compiled
/// or a rust module file cannot be read.
///
/// ```
/// # use std::collections::HashMap;
/// # use intent::ast::{CapabilityDef, CapabilityKind};
/// # use axon::capabilities::resolve_capability_apis;
/// let caps = vec![CapabilityDef {
///     name: "builtins".to_owned(),
///     kind: CapabilityKind::Import { path: None },
/// }];
/// let apis = resolve_capability_apis(std::path::Path::new("."), &caps).unwrap();
/// assert_eq!(apis["builtins"].functions.len(), 3);
/// ```
///
/// [`ModuleApi`]: cortex::module::ModuleApi
pub fn resolve_capability_apis(
    dir: &Path,
    capabilities: &[CapabilityDef],
) -> Result<HashMap<String, ModuleApi>, Box<dyn Error>> {
    let mut modules = crate::modules::Modules::default();
    modules.capabilities(dir, capabilities, &mut crate::cache::CacheManifest::default())?;
    Ok(capabilities
        .iter()
        .map(|cap| {
            let api = modules.apis.remove(&cap.name).unwrap_or_else(|| empty_api(&cap.name));
            (cap.name.clone(), api)
        })
        .collect())
}

/// Returns the built-in synapse API (print, `http_get`, concat).
pub(crate) fn builtin_api(name: &str) -> ModuleApi {
    ModuleApi {
        values: vec![],
        name: name.to_owned(),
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
    }
}

/// Returns an empty API for capabilities whose API is not yet available.
fn empty_api(name: &str) -> ModuleApi {
    ModuleApi {
        values: vec![],
        name: name.to_owned(),
        functions: vec![],
    }
}

/// Read simple one-line public signatures. Expose only functions callable
/// with Synapse scalar values. Borrowed strings and unit results require
/// adapters because the emitter passes owned strings and expects a result.
pub(crate) fn rust_module(source: String) -> (Vec<FunctionSig>, String) {
    let mut functions = Vec::new();
    let mut adapters = String::new();
    for line in source.lines() {
        let Some(signature) = line.trim().strip_prefix("pub fn ") else {
            continue;
        };
        let Some((name, rest)) = signature.split_once('(') else {
            continue;
        };
        let Some((params, result)) = rest.split_once(')') else {
            continue;
        };
        let name = name.trim();
        if !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            continue;
        }
        let Some(parameters) = rust_parameters(params) else {
            continue;
        };
        let result = result.split('{').next().unwrap_or_default().trim();
        let result = result.strip_prefix("->").map_or(result, str::trim);
        let unit = result.is_empty() || result == "()";
        let return_type = if unit {
            Type::Int
        } else if let Some(ty) = scalar_type(result) {
            ty
        } else {
            continue;
        };
        let mut args = Vec::new();
        let mut signature = Vec::new();
        if unit || parameters.iter().any(|(_, ty)| *ty == "&str") {
            for (index, (_, ty)) in parameters.iter().enumerate() {
                let (native, borrow) = if *ty == "&str" { ("String", "&") } else { (*ty, "") };
                signature.push(format!("arg{index}: {native}"));
                args.push(format!("{borrow}arg{index}"));
            }
            let (ty, suffix) = if unit { ("i64", "; 0") } else { (result, "") };
            adapters.push_str(&format!(
                "pub fn {name}({}) -> {ty} {{ __implementation::{name}({}){suffix} }}\n",
                signature.join(", "),
                args.join(", ")
            ));
        }
        functions.push(FunctionSig {
            name: name.to_owned(),
            params: parameters
                .into_iter()
                .map(|(arg, ty)| (arg.to_owned(), scalar_type(ty).unwrap_or(Type::Str)))
                .collect(),
            return_type,
        });
    }
    if adapters.is_empty() {
        (functions, source)
    } else {
        (
            functions,
            format!("mod __implementation {{\n{source}\n}}\npub use self::__implementation::*;\n{adapters}"),
        )
    }
}

/// Unsupported types and methods must never be advertised as callable free functions.
fn rust_parameters(parameters: &str) -> Option<Vec<(&str, &str)>> {
    parameters
        .split_terminator(',')
        .map(|part| {
            let (binding, ty) = part.split_once(':')?;
            let ty = ty.trim();
            if scalar_type(ty).is_none() && ty != "&str" {
                return None;
            }
            Some((binding.trim(), ty))
        })
        .collect()
}

/// Scalar types with matching representations on both sides of a call.
fn scalar_type(ty: &str) -> Option<Type> {
    match ty {
        "i64" => Some(Type::Int),
        "bool" => Some(Type::Bool),
        "String" => Some(Type::Str),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use intent::ast::CapabilityKind;

    use super::*;

    #[test]
    fn builtin_synapse_returns_three_functions() {
        let caps = vec![CapabilityDef {
            name: "builtins".to_owned(),
            kind: CapabilityKind::Import { path: None },
        }];
        let apis = resolve_capability_apis(Path::new("."), &caps).unwrap();
        let api = &apis["builtins"];
        assert_eq!(api.functions.len(), 3, "builtins has 3 functions");

        let names: Vec<&str> = api.functions.iter().map(|f| f.name.as_str()).collect();
        assert!(names.contains(&"print"), "has print");
        assert!(names.contains(&"http_get"), "has http_get");
        assert!(names.contains(&"concat"), "has concat");
    }

    #[test]
    fn builtin_print_signature() {
        let api = builtin_api("builtins");
        let print = api.functions.iter().find(|f| f.name == "print").unwrap();
        assert_eq!(print.params.len(), 1, "print takes one param");
        assert_eq!(print.params[0].1, Type::Str, "print param is Str");
        assert_eq!(print.return_type, Type::Int, "print returns Int");
    }

    #[test]
    fn builtin_http_get_signature() {
        let api = builtin_api("builtins");
        let hg = api.functions.iter().find(|f| f.name == "http_get").unwrap();
        assert_eq!(hg.params.len(), 1, "http_get takes one param");
        assert_eq!(hg.params[0].1, Type::Str, "http_get param is Str");
        assert_eq!(hg.return_type, Type::Str, "http_get returns Str");
    }

    #[test]
    fn builtin_concat_signature() {
        let api = builtin_api("builtins");
        let c = api.functions.iter().find(|f| f.name == "concat").unwrap();
        assert_eq!(c.params.len(), 2, "concat takes two params");
        assert_eq!(c.params[0].1, Type::Str, "concat param 0 is Str");
        assert_eq!(c.params[1].1, Type::Str, "concat param 1 is Str");
        assert_eq!(c.return_type, Type::Str, "concat returns Str");
    }

    #[test]
    fn new_module_returns_empty_api() {
        let caps = vec![CapabilityDef {
            name: "weather".to_owned(),
            kind: CapabilityKind::NewModule,
        }];
        let apis = resolve_capability_apis(Path::new("."), &caps).unwrap();
        assert!(apis["weather"].functions.is_empty(), "new module has empty API");
    }

    #[test]
    fn import_rust_crate_returns_empty_api() {
        let caps = vec![CapabilityDef {
            name: "serde_json".to_owned(),
            kind: CapabilityKind::ImportRustCrate {
                spec: intent::ast::RustCrateSpec {
                    name: "serde_json".to_owned(),
                    version: Some("1.0.140".to_owned()),
                    path: None,
                    git: None,
                },
            },
        }];
        let apis = resolve_capability_apis(Path::new("."), &caps).unwrap();
        assert!(
            apis["serde_json"].functions.is_empty(),
            "rust crate has empty API for now"
        );
    }

    #[test]
    fn import_with_path_extracts_synapse_api() {
        let dir = tempfile::tempdir().unwrap();
        let synapse_path = dir.path().join("math.synapse");
        std::fs::write(
            &synapse_path,
            "pub function add(Int a, Int b) -> Int\n  returns a + b\n",
        )
        .unwrap();

        let caps = vec![CapabilityDef {
            name: "math".to_owned(),
            kind: CapabilityKind::Import {
                path: Some("math.synapse".to_owned()),
            },
        }];
        let apis = resolve_capability_apis(dir.path(), &caps).unwrap();
        let api = &apis["math"];
        assert_eq!(api.functions.len(), 1, "one pub function extracted");
        assert_eq!(api.functions[0].name, "add");
        assert_eq!(api.functions[0].params.len(), 2);
        assert_eq!(api.functions[0].return_type, Type::Int);
    }

    #[test]
    fn import_with_path_extracts_rust_pub_fns() {
        let dir = tempfile::tempdir().unwrap();
        let rs_path = dir.path().join("helper.rs");
        std::fs::write(
            &rs_path,
            "pub fn greet(name: &str) -> String {\n    format!(\"hello {name}\")\n}\n\nfn private() -> i32 {\n    42\n}\n\npub fn add(a: i64, b: i64) -> i64 {\n    a + b\n}\n",
        )
        .unwrap();

        let caps = vec![CapabilityDef {
            name: "helper".to_owned(),
            kind: CapabilityKind::Import {
                path: Some("helper.rs".to_owned()),
            },
        }];
        let apis = resolve_capability_apis(dir.path(), &caps).unwrap();
        let api = &apis["helper"];
        assert_eq!(api.functions.len(), 2, "two pub functions extracted");
        assert_eq!(api.functions[0].name, "greet");
        assert_eq!(api.functions[1].name, "add");
    }

    #[test]
    fn extract_rust_pub_fns_handles_no_return() {
        let (fns, source) = rust_module("pub fn init() {\n}\n".into());
        assert!(source.contains("__implementation::init(); 0"));
        assert_eq!(fns.len(), 1, "one function found");
        assert_eq!(fns[0].name, "init");
        assert_eq!(fns[0].return_type, Type::Int, "no return type defaults to Int");
    }

    #[test]
    fn rust_signatures_exclude_methods_and_unsupported_types() {
        let (fns, _) = rust_module("pub fn method(&self, x: i64) -> bool { true }\npub fn bump(x: i32) -> i32 { x + 1 }\npub fn bytes() -> Vec<u8> { vec![] }".into());
        assert!(fns.is_empty());
    }

    #[test]
    fn rust_type_mapping() {
        assert_eq!(scalar_type("i64"), Some(Type::Int));
        assert_eq!(scalar_type("i32"), None);
        assert_eq!(scalar_type("bool"), Some(Type::Bool));
        assert_eq!(scalar_type("String"), Some(Type::Str));
        assert_eq!(scalar_type("Vec<u8>"), None);
    }

    #[test]
    fn multiple_capabilities_resolved() {
        let caps = vec![
            CapabilityDef {
                name: "builtins".to_owned(),
                kind: CapabilityKind::Import { path: None },
            },
            CapabilityDef {
                name: "weather".to_owned(),
                kind: CapabilityKind::NewModule,
            },
        ];
        let apis = resolve_capability_apis(Path::new("."), &caps).unwrap();
        assert_eq!(apis.len(), 2, "two capabilities resolved");
        assert_eq!(apis["builtins"].functions.len(), 3);
        assert!(apis["weather"].functions.is_empty());
    }

    #[test]
    fn import_with_path_extracts_multiple_pub_fns() {
        let dir = tempfile::tempdir().unwrap();
        let synapse_path = dir.path().join("math.synapse");
        std::fs::write(
            &synapse_path,
            "pub function factorial(Int n) -> Int\n  returns match n\n    when 0 -> 1\n    otherwise -> n * factorial(n - 1)\n\npub function double(Int x) -> Int\n  returns x * 2\n\nfunction helper(Int x) -> Int\n  returns x + 1\n",
        )
        .unwrap();

        let caps = vec![CapabilityDef {
            name: "math".to_owned(),
            kind: CapabilityKind::Import {
                path: Some("math.synapse".to_owned()),
            },
        }];
        let apis = resolve_capability_apis(dir.path(), &caps).unwrap();
        let api = &apis["math"];
        assert_eq!(api.functions.len(), 2, "only pub functions extracted, not helper");

        let names: Vec<&str> = api.functions.iter().map(|f| f.name.as_str()).collect();
        assert!(names.contains(&"factorial"), "has factorial");
        assert!(names.contains(&"double"), "has double");
    }

    #[test]
    fn bare_import_resolves_builtins() {
        let caps = vec![CapabilityDef {
            name: "builtins".to_owned(),
            kind: CapabilityKind::Import { path: None },
        }];
        let apis = resolve_capability_apis(Path::new("."), &caps).unwrap();
        assert_eq!(apis["builtins"].functions.len(), 3, "builtins resolved by name");
    }

    #[test]
    fn bare_import_resolves_synapse_in_src() {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(
            src_dir.join("math.synapse"),
            "pub function add(Int a, Int b) -> Int\n  returns a + b\n",
        )
        .unwrap();

        let caps = vec![CapabilityDef {
            name: "math".to_owned(),
            kind: CapabilityKind::Import { path: None },
        }];
        let apis = resolve_capability_apis(dir.path(), &caps).unwrap();
        let api = &apis["math"];
        assert_eq!(api.functions.len(), 1, "resolved synapse module from src/");
        assert_eq!(api.functions[0].name, "add");
    }

    #[test]
    fn bare_import_resolves_rust_in_src() {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(
            src_dir.join("helper.rs"),
            "pub fn greet(name: &str) -> String {\n    format!(\"hello {name}\")\n}\n",
        )
        .unwrap();

        let caps = vec![CapabilityDef {
            name: "helper".to_owned(),
            kind: CapabilityKind::Import { path: None },
        }];
        let apis = resolve_capability_apis(dir.path(), &caps).unwrap();
        let api = &apis["helper"];
        assert_eq!(api.functions.len(), 1, "resolved rust module from src/");
        assert_eq!(api.functions[0].name, "greet");
    }

    #[test]
    fn bare_import_unresolvable_errors() {
        let dir = tempfile::tempdir().unwrap();
        let caps = vec![CapabilityDef {
            name: "nonexistent".to_owned(),
            kind: CapabilityKind::Import { path: None },
        }];
        let err = resolve_capability_apis(dir.path(), &caps).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("cannot resolve import"),
            "should indicate resolution failure: {msg}"
        );
    }
}
