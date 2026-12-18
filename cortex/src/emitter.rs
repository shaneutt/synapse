use std::{borrow::Cow, collections::HashSet};

use crate::{
    ast::{BinOp, Import, Pattern, Type},
    typed_ast::{
        TypedDeclaration, TypedExpr, TypedExprKind, TypedFunction, TypedMatchArm, TypedParam, TypedProgram,
        TypedStatement, TypedValueDecl,
    },
};

// ---------------------------------------------------------------------------
// Cargo.toml Generation
// ---------------------------------------------------------------------------

/// Specification for a Rust crate dependency in the generated `Cargo.toml`.
///
/// Maps directly to the `[dependencies]` entry format in `Cargo.toml`:
/// version-only, path-only, git-only, or a combination.
///
/// ```
/// # use cortex::emitter::CrateSpec;
/// let spec = CrateSpec {
///     name: "serde_json".to_owned(),
///     version: Some("1.0.140".to_owned()),
///     path: None,
///     git: None,
/// };
/// assert_eq!(spec.name, "serde_json");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrateSpec {
    /// Crate name (used as the dependency key).
    pub name: String,
    /// Version string (e.g. `"1.0.140"`).
    pub version: Option<String>,
    /// Local filesystem path to the crate.
    pub path: Option<String>,
    /// Git repository URL for the crate.
    pub git: Option<String>,
}

/// Generates a `Cargo.toml` for the build target.
///
/// Produces a complete `Cargo.toml` with `[package]` and
/// `[dependencies]` sections. Each [`CrateSpec`] maps to a
/// dependency entry using the appropriate TOML format. Registry dependencies
/// with no specified version accept any version.
///
/// ```
/// # use cortex::emitter::{generate_cargo_toml, CrateSpec};
/// let dep = CrateSpec {
///     name: "helper".into(),
///     version: None,
///     path: None,
///     git: None,
/// };
/// let manifest = generate_cargo_toml("demo", &[dep]);
/// assert!(manifest.contains("helper = \"*\""));
/// ```
///
/// ```
/// # use cortex::emitter::{generate_cargo_toml, CrateSpec};
/// let toml = generate_cargo_toml(
///     "weather",
///     &[CrateSpec {
///         name: "serde_json".to_owned(),
///         version: Some("1.0.140".to_owned()),
///         path: None,
///         git: None,
///     }],
/// );
/// assert!(toml.contains("serde_json = \"1.0.140\""));
/// assert!(toml.contains("name = \"weather\""));
/// ```
///
/// [`CrateSpec`]: crate::emitter::CrateSpec
pub fn generate_cargo_toml(project_name: &str, rust_crates: &[CrateSpec]) -> String {
    let mut out = String::new();
    out.push_str("[package]\n");
    out.push_str(&format!("name = {project_name:?}\n"));
    out.push_str("version = \"0.1.0\"\n");
    out.push_str("edition = \"2024\"\n\n[workspace]\n");

    out.push_str("\n[profile.release]\noverflow-checks = true\n");

    if !rust_crates.is_empty() {
        out.push_str("\n[dependencies]\n");
        for spec in rust_crates {
            out.push_str(&format_dep_entry(spec));
        }
    }

    out
}

/// Formats a single dependency entry for `Cargo.toml`.
fn format_dep_entry(spec: &CrateSpec) -> String {
    if spec.path.is_none() && spec.git.is_none() {
        let version = spec.version.as_deref().unwrap_or("*");
        return format!("{} = {version:?}\n", spec.name);
    }

    let mut parts = Vec::new();
    if let Some(v) = &spec.version {
        parts.push(format!("version = {v:?}"));
    }
    if let Some(p) = &spec.path {
        parts.push(format!("path = {p:?}"));
    }
    if let Some(g) = &spec.git {
        parts.push(format!("git = {g:?}"));
    }

    format!("{} = {{ {} }}\n", spec.name, parts.join(", "))
}

/// Emits a [`TypedProgram`] as valid Rust source code.
///
/// ```
/// # use cortex::{lexer::lex, parser::parse, checker::check, emitter::emit};
/// let tokens = lex("function f() -> Int\n  returns 42\n").unwrap();
/// let ast = parse(&tokens).unwrap();
/// let typed = check(&ast).unwrap();
/// let rust = emit(&typed);
/// assert!(rust.contains("fn f() -> i64"));
/// ```
///
/// The emitter handles owned values and literal patterns, including
/// lists used only inside a function.
///
/// ```
/// # use cortex::{compile_check, emitter::emit};
/// let source = r#"value word = "a\b"
/// function id(String x) -> String
///   returns x
/// function print(String x) -> Int
///   value words = Cons(id(x), Cons(id(x), Nil))
///   returns match words
///     when Cons("a\b", Cons(second, Nil)) -> 1
///     otherwise -> 0
/// function main() -> Int
///   returns print(word)
/// "#;
/// let rust = emit(&compile_check(source).unwrap());
/// assert!(rust.contains("enum List"));
/// assert!(rust.contains("x.clone()"));
/// assert!(rust.contains("print(__synapse_value_word())"));
/// assert!(rust.contains(r#".as_str() == "a\\b""#));
/// assert!(rust.contains("matches!("));
/// ```
///
/// Named values are initialized lazily. Top-level discards in an entry
/// program run before its main function.
///
/// ```
/// # use cortex::{compile_check, emitter::emit};
/// let source = "import builtins\nvalue _ = print(\"start\")\nfunction main() -> Int\n  returns 7";
/// let rust = emit(&compile_check(source).unwrap());
/// assert!(rust.contains("__synapse_init_0();"));
/// ```
///
/// Built-in helpers are included only when called. A failed HTTP
/// subprocess cannot contribute a partial response.
///
/// ```
/// # use cortex::{compile_check, emitter::emit};
/// let source =
///     "import builtins\nfunction type(String self) -> String\n  returns http_get(self)\n";
/// let rust = emit(&compile_check(source).unwrap());
/// assert!(rust.contains("output.status.success()"));
/// assert!(!rust.contains("fn type("));
/// assert!(
///     compile_check("function type(String self) -> String\n  returns http_get(self)\n").is_err()
/// );
/// ```
///
/// [`TypedProgram`]: crate::typed_ast::TypedProgram
pub fn emit(program: &TypedProgram) -> String {
    Emitter::new(program).emit_program(program, Target::Standalone)
}

/// Emit a Rust crate root for a caller that supplies its own entry point.
/// The shared prelude and module declarations remain available. Call source
/// functions using their emitted [names].
///
/// ```
/// # use cortex::{compile_check, emitter::emit_without_main};
/// let program = compile_check("function main() -> List<Int>\n  returns Nil")?;
/// let rust = emit_without_main(&program);
/// assert!(rust.contains("enum List"));
/// assert!(rust.contains("fn synapse_main()"));
/// assert!(!rust.contains("fn main()"));
/// # Ok::<(), cortex::CompileCheckError>(())
/// ```
///
/// [names]: function_name
pub fn emit_without_main(program: &TypedProgram) -> String {
    Emitter::new(program).emit_program(program, Target::Embedded)
}

/// Emits a sibling module that shares the root program's list type.
///
/// Declare all sibling modules at the crate root before compiling.
/// A sibling can use other modules but never emits a CLI wrapper.
///
/// ```
/// # use cortex::{compile_check, emitter::emit_module};
/// let typed = compile_check("pub function empty() -> List<Int>\n  returns Nil\n").unwrap();
/// let rust = emit_module(&typed);
/// assert!(rust.contains("use crate::List;"));
/// assert!(!rust.contains("enum List"));
/// assert!(!rust.contains("fn main()"));
/// ```
pub fn emit_module(program: &TypedProgram) -> String {
    Emitter::new(program).emit_program(program, Target::Module)
}

/// Emits a [`TypedProgram`] with application-level `main()` that parses CLI args and env vars.
///
/// The generated `main()` handles argument parsing, environment variable reading,
/// type conversion, and calls `synapse_main` with the parsed values.
///
/// ```
/// # use cortex::{lexer::lex, parser::parse, checker::check, emitter::*};
/// let tokens = lex("function main(Bool verbose, String file) -> Int\n  returns 42\n").unwrap();
/// let ast = parse(&tokens).unwrap();
/// let typed = check(&ast).unwrap();
/// let app = AppMeta {
///     flags: vec![AppFlag {
///         long_name: "verbose".to_owned(),
///         default: None,
///         ty: None,
///     }],
///     positionals: vec![AppPositional {
///         binding: "file".to_owned(),
///         ty: "String".to_owned(),
///     }],
///     ..AppMeta::default()
/// };
/// let rust = emit_with_application(&typed, &app);
/// assert!(rust.contains("fn main()"));
/// assert!(rust.contains("--verbose"));
/// ```
///
/// Parser state is kept separate from user names. Defaults retain
/// embedded backslashes.
///
/// ```
/// # use cortex::{compile_check, emitter::{AppFlag, AppMeta, emit_with_application}};
/// let app = AppMeta {
///     flags: vec![AppFlag {
///         long_name: "args".to_owned(),
///         ty: Some("String".to_owned()),
///         default: Some(r"a\b".to_owned()),
///     }],
///     ..AppMeta::default()
/// };
/// let main = compile_check("function main(String args) -> String\n  returns args\n").unwrap();
/// let rust = emit_with_application(&main, &app);
/// assert!(rust.contains(r#""a\\b".to_owned()"#));
/// assert!(rust.contains("--args"));
/// assert!(!rust.contains("let mut args: String"));
/// ```
///
/// [`TypedProgram`]: crate::typed_ast::TypedProgram
pub fn emit_with_application(program: &TypedProgram, app: &AppMeta) -> String {
    Emitter::new(program).emit_program(program, Target::Application(app))
}

// ---------------------------------------------------------------------------
// Application Metadata
// ---------------------------------------------------------------------------

/// Application-level metadata for generating an arg-parsing `main()`.
///
/// ```
/// # use cortex::emitter::AppMeta;
/// let meta = AppMeta::default();
/// assert!(meta.verb.is_none());
/// ```
#[derive(Debug, Clone, Default)]
pub struct AppMeta {
    /// Optional verb (subcommand-style first positional).
    pub verb: Option<String>,
    /// CLI flag definitions.
    pub flags: Vec<AppFlag>,
    /// Positional argument definitions.
    pub positionals: Vec<AppPositional>,
    /// Environment variable definitions.
    pub env_vars: Vec<AppEnvVar>,
}

/// A CLI flag: boolean (ty=None) or typed with optional default.
///
/// ```
/// # use cortex::emitter::AppFlag;
/// let f = AppFlag {
///     long_name: "verbose".to_owned(),
///     default: None,
///     ty: None,
/// };
/// assert!(f.ty.is_none());
/// ```
#[derive(Debug, Clone)]
pub struct AppFlag {
    /// The flag name (without `--` prefix).
    pub long_name: String,
    /// Default value (`None` means required).
    pub default: Option<String>,
    /// The type (`None` for boolean flags).
    pub ty: Option<String>,
}

/// A positional argument with binding name and type.
///
/// ```
/// # use cortex::emitter::AppPositional;
/// let p = AppPositional {
///     binding: "file".to_owned(),
///     ty: "String".to_owned(),
/// };
/// assert_eq!(p.ty, "String");
/// ```
#[derive(Debug, Clone)]
pub struct AppPositional {
    /// The variable name in generated code.
    pub binding: String,
    /// The Synapse type name.
    pub ty: String,
}

/// An environment variable binding.
///
/// ```
/// # use cortex::emitter::AppEnvVar;
/// let e = AppEnvVar {
///     binding: "key".to_owned(),
///     default: None,
///     ty: "String".to_owned(),
///     var_name: "API_KEY".to_owned(),
/// };
/// assert_eq!(e.var_name, "API_KEY");
/// ```
#[derive(Debug, Clone)]
pub struct AppEnvVar {
    /// The variable name in generated code.
    pub binding: String,
    /// Default value (`None` means required).
    pub default: Option<String>,
    /// The Synapse type name.
    pub ty: String,
    /// The OS environment variable name.
    pub var_name: String,
}

// ---------------------------------------------------------------------------
// Emitter
// ---------------------------------------------------------------------------

/// Determines where module declarations, shared types and wrappers belong.
#[derive(Clone, Copy)]
enum Target<'a> {
    /// A standalone program with inferred argument parsing.
    Standalone,
    /// A program with explicit command-line and environment metadata.
    Application(&'a AppMeta),
    /// A crate root whose caller supplies the entry point.
    Embedded,
    /// A sibling of the root module.
    Module,
}

/// Features and ownership decisions collected before emitting a program.
#[derive(Default)]
struct Analysis {
    /// Whether any signature or intermediate expression uses lists.
    lists: bool,
    /// Whether the program calls the HTTP helper.
    http_get: bool,
    /// Stack of owned reads in reverse evaluation order. A read needs a
    /// clone only when the same binding is used later on its execution path.
    clones: Vec<bool>,
}

impl Analysis {
    /// Scan declarations backwards so emission can pop decisions in source order.
    fn analyze(program: &TypedProgram) -> Self {
        let mut analysis = Self::default();
        let mut live = HashSet::new();
        for declaration in program.declarations.iter().rev() {
            live.clear();
            match declaration {
                TypedDeclaration::Value(v) => analysis.visit(&v.value, &mut live),
                TypedDeclaration::Function(f) => {
                    analysis.lists |= f.params.iter().any(|p| matches!(p.ty, Type::List(_)))
                        || matches!(f.return_type, Type::List(_));
                    for statement in f.body.iter().rev() {
                        match statement {
                            TypedStatement::Value(v) => {
                                live.remove(v.name.as_str());
                                analysis.visit(&v.value, &mut live);
                            },
                            TypedStatement::Returns(expr) => analysis.visit(expr, &mut live),
                        }
                    }
                },
            }
        }
        analysis
    }

    /// Merge alternatives only after analyzing each with its own live bindings.
    fn visit<'a>(&mut self, expr: &'a TypedExpr, live: &mut HashSet<&'a str>) {
        self.lists |= matches!(expr.ty, Type::List(_));
        match &expr.kind {
            TypedExprKind::Identifier(name) if matches!(expr.ty, Type::Str | Type::List(_)) => {
                self.clones.push(!live.insert(name));
            },
            TypedExprKind::BinaryOp(left, _, right) | TypedExprKind::Cons(left, right) => {
                self.visit(right, live);
                self.visit(left, live);
            },
            TypedExprKind::Call(name, args) | TypedExprKind::QualifiedCall(_, name, args) => {
                self.http_get |= name == "http_get"
                    && !matches!(
                        &expr.kind, TypedExprKind::QualifiedCall(module, _, _) if module != "builtins"
                    );
                for arg in args.iter().rev() {
                    self.visit(arg, live);
                }
            },
            TypedExprKind::Match(scrutinee, arms) => {
                let mut before = HashSet::new();
                for arm in arms.iter().rev() {
                    let mut branch = live.clone();
                    for_binding(&arm.pattern, &mut |name| {
                        branch.remove(name);
                    });
                    self.visit(&arm.body, &mut branch);
                    for_binding(&arm.pattern, &mut |name| {
                        branch.remove(name);
                    });
                    before.extend(branch);
                }
                live.extend(before);
                self.visit(scrutinee, live);
            },
            TypedExprKind::IntLit(_)
            | TypedExprKind::BoolLit(_)
            | TypedExprKind::StringLit(_)
            | TypedExprKind::Identifier(_)
            | TypedExprKind::QualifiedIdentifier(..)
            | TypedExprKind::Nil => {},
        }
    }
}

/// Visits every identifier introduced by a pattern, including nested heads.
fn for_binding<'a>(pattern: &'a Pattern, visit: &mut impl FnMut(&'a str)) {
    match pattern {
        Pattern::Identifier(name, _) => visit(name),
        Pattern::Cons(head, tail, _) => {
            for_binding(head, visit);
            for_binding(tail, visit);
        },
        _ => {},
    }
}

/// Walks the typed AST and produces formatted Rust source.
struct Emitter<'a> {
    /// Accumulated Rust source output.
    output: String,
    /// Current indentation level.
    indent: usize,
    /// Features and last-use information for this source file.
    analysis: Analysis,
    /// Whether the source imports builtins.
    builtins: bool,
    /// Discarded initializers to run in source order in the entry wrapper.
    initializers: usize,
    /// Parameters, pattern bindings and local values shadowing top-level values.
    locals: HashSet<&'a str>,
}

impl<'a> Emitter<'a> {
    /// Computes the file-specific information needed during emission.
    fn new(program: &'a TypedProgram) -> Self {
        Self {
            output: String::new(),
            indent: 0,
            analysis: Analysis::analyze(program),
            builtins: program.imports.contains(&Import::Builtins),
            locals: HashSet::new(),
            initializers: 0,
        }
    }

    /// Emits the shared prelude once at the root, followed by this file's declarations.
    fn emit_program(mut self, program: &'a TypedProgram, target: Target<'_>) -> String {
        if matches!(target, Target::Module) {
            if self.analysis.lists {
                self.line("use crate::List;");
            }
        } else {
            self.emit_mod_declarations(program);
            self.emit_prelude(program);
        }
        if self.builtins && self.analysis.http_get {
            self.emit_http_get();
        }

        let mut main_params = None;
        for decl in &program.declarations {
            self.locals.clear();
            match decl {
                TypedDeclaration::Function(f) => {
                    if f.name == "main" {
                        main_params = Some(f.params.as_slice());
                    }
                    self.emit_function(f);
                },
                TypedDeclaration::Value(v) if v.name == "_" => {
                    self.line(&format!("fn __synapse_init_{}() {{", self.initializers));
                    self.initializers += 1;
                    self.output.push_str("    let _ = ");
                    self.emit_expr(&v.value);
                    self.line(";");
                    self.line("}");
                },
                TypedDeclaration::Value(v) => self.emit_top_value(v),
            }
            self.line("");
        }

        match target {
            Target::Standalone => {
                if let Some(params) = main_params {
                    self.emit_main_wrapper(params);
                }
            },
            Target::Application(app) => self.emit_app_main(app),
            Target::Embedded | Target::Module => {},
        }
        debug_assert!(self.analysis.clones.is_empty());
        self.output
    }

    /// Declare siblings by their original filename even for escaped identifiers.
    fn emit_mod_declarations(&mut self, program: &TypedProgram) {
        let mut declared = HashSet::new();
        for import in &program.imports {
            match import {
                Import::SynapseModule(name) if declared.insert(name) => {
                    let ident = rust_name(name);
                    if ident != name.as_str() {
                        self.line(&format!("#[path = {:?}]", format!("{name}.rs")));
                    }
                    self.line(&format!("mod {ident};"));
                },
                Import::RustCrate(name) if declared.insert(name) => {
                    self.line(&format!("use {name};"));
                },
                _ => {},
            }
        }
        if !declared.is_empty() {
            self.line("");
        }
    }

    /// Emits the list type and its display implementation at the crate root.
    fn emit_prelude(&mut self, program: &TypedProgram) {
        if self.analysis.lists || program.imports.iter().any(|i| matches!(i, Import::SynapseModule(_))) {
            self.line("#[derive(Debug, Clone, PartialEq)]");
            self.line("enum List<T> {");
            self.indent();
            self.line("Cons(T, Box<List<T>>),");
            self.line("Nil,");
            self.dedent();
            self.line("}");
            self.line("");
            self.line("impl<T: std::fmt::Display> std::fmt::Display for List<T> {");
            self.indent();
            self.line("fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {");
            self.indent();
            self.line("write!(f, \"[\")?;");
            self.line("let mut current = self;");
            self.line("let mut first = true;");
            self.line("loop {");
            self.indent();
            self.line("match current {");
            self.indent();
            self.line("List::Cons(head, tail) => {");
            self.indent();
            self.line("if !first { write!(f, \", \")?; }");
            self.line("write!(f, \"{head}\")?;");
            self.line("first = false;");
            self.line("current = tail;");
            self.dedent();
            self.line("}");
            self.line("List::Nil => break,");
            self.dedent();
            self.line("}");
            self.dedent();
            self.line("}");
            self.line("write!(f, \"]\")");
            self.dedent();
            self.line("}");
            self.dedent();
            self.line("}");
            self.line("");
        }
    }

    /// Emits a function definition.
    fn emit_function(&mut self, func: &'a TypedFunction) {
        let name = function_name(&func.name);
        let vis = if func.is_public { "pub " } else { "" };
        self.locals.extend(func.params.iter().map(|p| p.name.as_str()));
        let params: Vec<String> = func
            .params
            .iter()
            .map(|p| format!("{}: {}", binding_name(&p.name), type_to_rust(&p.ty)))
            .collect();
        let ret = type_to_rust(&func.return_type);
        self.line(&format!("{vis}fn {name}({}) -> {ret} {{", params.join(", ")));
        self.indent();

        for (i, stmt) in func.body.iter().enumerate() {
            let is_last = i == func.body.len() - 1;
            self.emit_statement(stmt, is_last);
        }

        self.dedent();
        self.line("}");
    }

    /// A getter gives runtime initializers a single evaluation and keeps
    /// top-level names distinct from local bindings and functions.
    fn emit_top_value(&mut self, decl: &'a TypedValueDecl) {
        let ty = type_to_rust(&decl.ty);
        let vis = if decl.is_public { "pub " } else { "" };
        self.line(&format!("{vis}fn __synapse_value_{}() -> {ty} {{", decl.name));
        self.indent();
        self.push_indent();
        self.output.push_str(&format!(
            "static VALUE: std::sync::LazyLock<{ty}> = std::sync::LazyLock::new(|| "
        ));
        self.emit_expr(&decl.value);
        self.output.push_str(");\n");
        // Re-entering the same LazyLock from its initializer would block indefinitely.
        self.line(
            "std::thread_local! { static __ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }",
        );
        self.line("assert!(!__ACTIVE.replace(true), \"cyclic value initializer\");");
        self.line("let __value = std::sync::LazyLock::force(&VALUE);");
        self.line("__ACTIVE.set(false);");
        self.line(match decl.ty {
            Type::Int | Type::Bool => "*__value",
            Type::Str | Type::List(_) => "__value.clone()",
        });
        self.dedent();
        self.line("}");
    }

    /// Emits a statement. The last statement omits the semicolon (tail expression).
    fn emit_statement(&mut self, stmt: &'a TypedStatement, is_last: bool) {
        self.push_indent();
        match stmt {
            TypedStatement::Value(v) => {
                self.output.push_str(&format!("let {} = ", binding_name(&v.name)));
                self.emit_expr(&v.value);
                self.locals.insert(&v.name);
                self.output.push_str(";\n");
            },
            TypedStatement::Returns(expr) => {
                self.emit_expr(expr);
                self.output.push_str(if is_last { "\n" } else { ";\n" });
            },
        }
    }

    /// Emits an expression.
    fn emit_expr(&mut self, expr: &'a TypedExpr) {
        match &expr.kind {
            TypedExprKind::IntLit(v) => self.output.push_str(&format!("{v}_i64")),
            TypedExprKind::BoolLit(v) => self.output.push_str(&format!("{v}")),
            TypedExprKind::StringLit(s) => self.output.push_str(&format!("{s:?}.to_owned()")),
            TypedExprKind::Identifier(name) => {
                let clone = matches!(expr.ty, Type::Str | Type::List(_))
                    && self.analysis.clones.pop().expect("analyzed owned read");
                if self.locals.contains(name.as_str()) {
                    self.output.push_str(&rust_name(name));
                    if clone {
                        self.output.push_str(".clone()");
                    }
                } else {
                    self.output.push_str(&format!("__synapse_value_{name}()"));
                }
            },
            TypedExprKind::BinaryOp(left, op, right) => {
                self.output.push('(');
                self.emit_expr(left);
                self.output.push_str(&format!(" {} ", binop_to_rust(*op)));
                self.emit_expr(right);
                self.output.push(')');
            },
            TypedExprKind::Call(name, args) => self.emit_call(name, args),
            TypedExprKind::QualifiedCall(module, name, args) => {
                if module == "builtins" {
                    self.emit_call(name, args);
                } else {
                    self.output
                        .push_str(&format!("crate::{}::{}", rust_name(module), function_name(name)));
                    self.emit_args(args);
                }
            },
            TypedExprKind::QualifiedIdentifier(module, name) => {
                self.output
                    .push_str(&format!("crate::{}::__synapse_value_{name}()", rust_name(module)));
            },
            TypedExprKind::Match(scrutinee, arms) => {
                self.output.push_str("match ");
                self.emit_expr(scrutinee);
                self.output.push_str(" {\n");
                self.indent();
                let mut guarded = false;
                for arm in arms {
                    guarded |= self.emit_match_arm(arm);
                }
                // Rust cannot prove the exhaustiveness of structural tests
                // performed inside guards (for example, a boxed Nil tail).
                if guarded
                    && !arms
                        .iter()
                        .any(|a| matches!(a.pattern, Pattern::Wildcard(_) | Pattern::Identifier(..)))
                {
                    self.line("_ => unreachable!(),");
                }
                self.dedent();
                self.push_indent();
                self.output.push('}');
            },
            TypedExprKind::Cons(head, tail) => {
                self.output.push_str("List::Cons(");
                self.emit_expr(head);
                self.output.push_str(", Box::new(");
                self.emit_expr(tail);
                self.output.push_str("))");
            },
            TypedExprKind::Nil => {
                self.output.push_str(&format!("<{}>::Nil", type_to_rust(&expr.ty)));
            },
        }
    }

    /// Emits an arm and returns whether it requires a Rust pattern guard.
    fn emit_match_arm(&mut self, arm: &'a TypedMatchArm) -> bool {
        let mut pattern = LoweredPattern::default();
        let syntax = pattern.lower(&arm.pattern, &mut 0);
        let mut locals = Vec::new();
        for_binding(&arm.pattern, &mut |name| {
            if self.locals.insert(name) {
                locals.push(name);
            }
        });
        self.push_indent();
        self.output.push_str(&syntax);
        self.output.push_str(&pattern.guard());
        self.output.push_str(" => ");
        if pattern.bindings.is_empty() {
            self.emit_expr(&arm.body);
            self.output.push_str(",\n");
        } else {
            self.output.push_str("{\n");
            self.indent();
            for binding in &pattern.bindings {
                self.line(binding);
            }
            self.push_indent();
            self.emit_expr(&arm.body);
            self.output.push('\n');
            self.dedent();
            self.line("},");
        }
        for local in locals {
            self.locals.remove(local);
        }
        !pattern.guards.is_empty()
    }

    /// Evaluate entry-level discards once before calling the user's main.
    fn begin_main(&mut self) {
        self.line("fn main() {");
        self.indent();
        for index in 0..self.initializers {
            self.line(&format!("__synapse_init_{index}();"));
        }
    }

    /// Emits the Rust `main()` wrapper that calls `synapse_main`.
    ///
    /// When `params` is non-empty, generates CLI arg parsing that
    /// converts positional arguments to the declared parameter types.
    fn emit_main_wrapper(&mut self, params: &[TypedParam]) {
        self.begin_main();

        if params.is_empty() {
            self.line("let result = synapse_main();");
        } else {
            self.emit_auto_arg_parsing(params);
        }

        self.line("println!(\"{result}\");");
        self.dedent();
        self.line("}");
    }

    /// Emits positional CLI arg parsing inferred from `synapse_main` parameters.
    fn emit_auto_arg_parsing(&mut self, params: &[TypedParam]) {
        self.line("let args: Vec<String> = std::env::args().skip(1).collect();");

        let count = params.len();
        let names: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
        let usage_args = names.join("> <");
        self.line(&format!("if args.len() < {count} {{"));
        self.indent();
        self.line(&format!("eprintln!(\"usage: <program> <{usage_args}>\");"));
        self.line("std::process::exit(1);");
        self.dedent();
        self.line("}");

        let mut call_args = Vec::with_capacity(params.len());
        for (i, param) in params.iter().enumerate() {
            let name = if param.name == "_" {
                Cow::Owned(format!("__synapse_discard_{i}"))
            } else {
                argument_name(&param.name)
            };
            let conversion = match &param.ty {
                Type::Int => format!("args[{i}].parse::<i64>().expect(\"invalid integer\")"),
                Type::Bool => format!("args[{i}].parse::<bool>().expect(\"invalid boolean\")"),
                Type::Str | Type::List(_) => format!("args[{i}].clone()"),
            };
            self.line(&format!("let {name} = {conversion};"));
            call_args.push(name);
        }

        self.line(&format!("let result = synapse_main({});", call_args.join(", ")));
    }

    // ---------------------------------------------------------------------------
    // Application Main Generation
    // ---------------------------------------------------------------------------

    /// Emits a `main()` function that parses CLI args, reads env vars,
    /// and calls `synapse_main` with the parsed values.
    fn emit_app_main(&mut self, app: &AppMeta) {
        self.begin_main();

        self.line("let args: Vec<String> = std::env::args().skip(1).collect();");
        self.line("");

        self.emit_flag_defaults(app);
        if app.verb.is_some() || !app.positionals.is_empty() {
            self.line("let mut positionals: Vec<String> = Vec::new();");
        }
        self.line("");

        self.emit_arg_loop(app);
        self.line("");

        if let Some(ref verb) = app.verb {
            self.emit_verb_extraction(verb);
        }
        self.emit_positional_extraction(app);
        self.emit_env_vars(app);

        self.emit_synapse_call(app);

        self.dedent();
        self.line("}");
    }

    /// Emits `let mut` declarations for flag variables with defaults.
    fn emit_flag_defaults(&mut self, app: &AppMeta) {
        for flag in &app.flags {
            match &flag.ty {
                None => {
                    self.line(&format!("let mut {} = false;", argument_name(&flag.long_name)));
                },
                Some(ty) => {
                    let rust_ty = synapse_type_to_rust(ty);
                    match &flag.default {
                        Some(def) => {
                            let val = default_to_rust(ty, def);
                            self.line(&format!(
                                "let mut {}: {rust_ty} = {val};",
                                argument_name(&flag.long_name)
                            ));
                        },
                        None => {
                            self.line(&format!(
                                "let mut {}: Option<{rust_ty}> = None;",
                                argument_name(&flag.long_name)
                            ));
                        },
                    }
                },
            }
        }
    }

    /// Emits the arg-parsing `while` loop.
    fn emit_arg_loop(&mut self, app: &AppMeta) {
        self.line("let mut i = 0;");
        self.line("while i < args.len() {");
        self.indent();
        self.line("match args[i].as_str() {");
        self.indent();

        for flag in &app.flags {
            match &flag.ty {
                None => {
                    self.line(&format!(
                        "\"--{}\" => {} = true,",
                        flag.long_name,
                        argument_name(&flag.long_name)
                    ));
                },
                Some(ty) => {
                    self.line(&format!("\"--{}\" => {{", flag.long_name));
                    self.indent();
                    self.line("i += 1;");
                    self.line("if i >= args.len() {");
                    self.indent();
                    self.line(&format!("eprintln!(\"missing value for --{}\");", flag.long_name));
                    self.line("std::process::exit(1);");
                    self.dedent();
                    self.line("}");
                    let parse = parse_expr_for_type(ty, "args[i].as_str()");
                    match &flag.default {
                        Some(_) => {
                            self.line(&format!("{} = {parse};", argument_name(&flag.long_name)));
                        },
                        None => {
                            self.line(&format!("{} = Some({parse});", argument_name(&flag.long_name)));
                        },
                    }
                    self.dedent();
                    self.line("},");
                },
            }
        }

        self.line("other if other.starts_with(\"--\") => {");
        self.indent();
        self.line("eprintln!(\"unknown flag: {other}\");");
        self.line("std::process::exit(1);");
        self.dedent();
        self.line("},");

        if app.verb.is_some() || !app.positionals.is_empty() {
            self.line("_ => positionals.push(args[i].clone()),");
        } else {
            self.line("_ => {");
            self.indent();
            self.line("eprintln!(\"unexpected argument: {}\", args[i]);");
            self.line("std::process::exit(1);");
            self.dedent();
            self.line("},");
        }

        self.dedent();
        self.line("}");
        self.line("i += 1;");
        self.dedent();
        self.line("}");
    }

    /// Emits verb extraction from positionals.
    fn emit_verb_extraction(&mut self, verb: &str) {
        self.line("if positionals.is_empty() {");
        self.indent();
        self.line(&format!("eprintln!(\"missing required argument: {verb}\");"));
        self.line("std::process::exit(1);");
        self.dedent();
        self.line("}");
        self.line(&format!("let {} = positionals.remove(0);", argument_name(verb)));
        self.line("");
    }

    /// Emits positional argument extraction.
    fn emit_positional_extraction(&mut self, app: &AppMeta) {
        for (idx, pos) in app.positionals.iter().enumerate() {
            self.line(&format!("if positionals.len() <= {idx} {{"));
            self.indent();
            self.line(&format!("eprintln!(\"missing required argument: {}\");", pos.binding));
            self.line("std::process::exit(1);");
            self.dedent();
            self.line("}");
            let parse = parse_expr_for_type(&pos.ty, &format!("positionals[{idx}].as_str()"));
            self.line(&format!("let {} = {parse};", argument_name(&pos.binding)));
            self.line("");
        }
    }

    /// Emits required-flag validation after parsing.
    fn emit_required_flag_validation(&mut self, app: &AppMeta) {
        for flag in &app.flags {
            if flag.ty.is_some() && flag.default.is_none() {
                self.line(&format!(
                    "let {} = match {} {{",
                    argument_name(&flag.long_name),
                    argument_name(&flag.long_name)
                ));
                self.indent();
                self.line("Some(v) => v,");
                self.line("None => {");
                self.indent();
                self.line(&format!("eprintln!(\"missing required flag: --{}\");", flag.long_name));
                self.line("std::process::exit(1);");
                self.dedent();
                self.line("},");
                self.dedent();
                self.line("};");
            }
        }
    }

    /// Emits environment variable reading.
    fn emit_env_vars(&mut self, app: &AppMeta) {
        for env in &app.env_vars {
            let var = &env.var_name;
            self.line(&format!(
                "let __synapse_raw = std::env::var({var:?}).unwrap_or_else(|_| {{"
            ));
            self.indent();
            if let Some(def) = &env.default {
                let val = default_to_rust(&env.ty, def);
                if env.ty == "String" {
                    self.line(&val);
                } else {
                    self.line(&format!("({val}).to_string()"));
                }
            } else {
                let message = format!("missing required environment variable: {var}");
                self.line(&format!("eprintln!({message:?});"));
                self.line("std::process::exit(1);");
            }
            self.dedent();
            self.line("});");
            let parse = if env.ty == "String" {
                "__synapse_raw".to_owned()
            } else {
                parse_expr_for_type(&env.ty, "__synapse_raw.as_str()")
            };
            self.line(&format!("let {} = {parse};", argument_name(&env.binding)));
            self.line("");
        }
    }

    /// Emits the call to `synapse_main` and prints the result.
    fn emit_synapse_call(&mut self, app: &AppMeta) {
        self.emit_required_flag_validation(app);

        let mut call_args = Vec::new();

        if let Some(ref verb) = app.verb {
            call_args.push(argument_name(verb));
        }
        for flag in &app.flags {
            call_args.push(argument_name(&flag.long_name));
        }
        for pos in &app.positionals {
            call_args.push(argument_name(&pos.binding));
        }
        for env in &app.env_vars {
            call_args.push(argument_name(&env.binding));
        }

        let args_str = call_args.join(", ");
        self.line(&format!("let result = synapse_main({args_str});"));
        self.line("println!(\"{result}\");");
    }

    // ---------------------------------------------------------------------------
    // Built-in Functions
    // ---------------------------------------------------------------------------

    /// Discard partial responses on failed requests and handle missing curl.
    fn emit_http_get(&mut self) {
        self.line("fn __builtin_http_get(url: String) -> String {");
        self.indent();
        self.line("match std::process::Command::new(\"curl\").args([\"-s\", \"--\", &url]).output() {");
        self.indent();
        self.line("Ok(output) if output.status.success() => String::from_utf8(output.stdout).unwrap_or_default(),");
        self.line("_ => String::new(),");
        self.dedent();
        self.line("}");
        self.dedent();
        self.line("}");
        self.line("");
    }

    /// Builtin names are available only when imported and cannot be shadowed
    /// by functions in the same file.
    fn emit_call(&mut self, name: &str, args: &'a [TypedExpr]) {
        match (self.builtins, name, args) {
            (true, "print", [arg]) => {
                self.output.push_str("{ println!(\"{}\", ");
                self.emit_expr(arg);
                self.output.push_str("); 0_i64 }");
            },
            (true, "concat", [first, second]) => {
                self.output.push_str("format!(\"{}{}\", ");
                self.emit_expr(first);
                self.output.push_str(", ");
                self.emit_expr(second);
                self.output.push(')');
            },
            (true, "http_get", [_]) => {
                self.output.push_str("__builtin_http_get");
                self.emit_args(args);
            },
            _ => {
                if self.locals.contains(name) {
                    self.output.push_str("self::");
                }
                self.output.push_str(&function_name(name));
                self.emit_args(args);
            },
        }
    }

    /// Emits a call's arguments in evaluation order.
    fn emit_args(&mut self, args: &'a [TypedExpr]) {
        self.output.push('(');
        for (i, arg) in args.iter().enumerate() {
            if i > 0 {
                self.output.push_str(", ");
            }
            self.emit_expr(arg);
        }
        self.output.push(')');
    }

    // ---------------------------------------------------------------------------
    // Output Helpers
    // ---------------------------------------------------------------------------

    /// Writes an indented line to the output.
    fn line(&mut self, text: &str) {
        self.push_indent();
        self.output.push_str(text);
        self.output.push('\n');
    }

    /// Writes the current indentation prefix.
    fn push_indent(&mut self) {
        for _ in 0..self.indent {
            self.output.push_str("    ");
        }
    }

    /// Increases the indentation level.
    fn indent(&mut self) {
        self.indent += 1;
    }

    /// Decreases the indentation level.
    fn dedent(&mut self) {
        self.indent -= 1;
    }
}

// ---------------------------------------------------------------------------
// Conversion Helpers
// ---------------------------------------------------------------------------

/// Converts a Synapse [`Type`] to its Rust representation.
fn type_to_rust(ty: &Type) -> String {
    match ty {
        Type::Int => "i64".to_owned(),
        Type::Bool => "bool".to_owned(),
        Type::Str => "String".to_owned(),
        Type::List(inner) => format!("List<{}>", type_to_rust(inner)),
    }
}

/// Converts a Synapse type name string to a Rust type string.
fn synapse_type_to_rust(ty: &str) -> &str {
    match ty {
        "Int" => "i64",
        "Bool" => "bool",
        _ => "String",
    }
}

/// Converts a default value to a Rust literal for the given type.
fn default_to_rust(ty: &str, val: &str) -> String {
    match ty {
        "Int" => val.parse::<i64>().map_or_else(
            |_| "compile_error!(\"invalid Int default\")".to_owned(),
            |n| format!("{n}_i64"),
        ),
        "Bool" if matches!(val, "true" | "false") => val.to_owned(),
        "Bool" => "compile_error!(\"invalid Bool default\")".to_owned(),
        _ => format!("{val:?}.to_owned()"),
    }
}

/// Builds a parse expression that converts a string to the given type.
fn parse_expr_for_type(ty: &str, expr: &str) -> String {
    match ty {
        "Int" => format!(
            "{expr}.parse::<i64>().unwrap_or_else(|_| {{ eprintln!(\"invalid integer\"); std::process::exit(1); }})"
        ),
        "Bool" => format!(
            "{expr}.parse::<bool>().unwrap_or_else(|_| {{ eprintln!(\"invalid boolean\"); std::process::exit(1); }})"
        ),
        _ => format!("{expr}.to_owned()"),
    }
}

/// Converts a [`BinOp`] to its Rust operator string.
fn binop_to_rust(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Mod => "%",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        BinOp::Lt => "<",
        BinOp::Gt => ">",
        BinOp::Le => "<=",
        BinOp::Ge => ">=",
        BinOp::And => "&&",
        BinOp::Or => "||",
    }
}

/// Rust cannot express owned string literals or boxed tail destructuring
/// directly in stable patterns. Test them by reference in a guard, then
/// move out of the selected arm's boxes once its guards have passed.
#[derive(Default)]
struct LoweredPattern {
    /// Tests that must all succeed before committing to the arm.
    guards: Vec<String>,
    /// Variable bindings needed after entering the arm.
    bindings: Vec<String>,
}

impl LoweredPattern {
    /// Formats the optional guard for an arm or a nested test.
    fn guard(&self) -> String {
        if self.guards.is_empty() {
            String::new()
        } else {
            format!(" if {}", self.guards.join(" && "))
        }
    }

    /// Generates a Rust pattern in the current ownership context.
    fn lower(&mut self, pattern: &Pattern, next: &mut usize) -> String {
        match pattern {
            Pattern::IntLit(v, _) => format!("{v}_i64"),
            Pattern::BoolLit(v, _) => v.to_string(),
            Pattern::StringLit(s, _) => {
                let name = format!("__synapse_string_{next}");
                *next += 1;
                self.guards.push(format!("{name}.as_str() == {s:?}"));
                name
            },
            Pattern::Identifier(name, _) => rust_name(name).into_owned(),
            Pattern::Wildcard(_) => "_".to_owned(),
            Pattern::Nil(_) => "List::Nil".to_owned(),
            Pattern::Cons(head, tail, _) => {
                let head = self.lower(head, next);
                let tail = match tail.as_ref() {
                    Pattern::Identifier(name, _) => {
                        let name = rust_name(name);
                        self.bindings.push(format!("let {name} = *{name};"));
                        name.into_owned()
                    },
                    Pattern::Wildcard(_) => "_".to_owned(),
                    other => {
                        let name = format!("__synapse_tail_{next}");
                        *next += 1;
                        let mut nested = Self::default();
                        let pattern = nested.lower(other, next);
                        self.guards
                            .push(format!("matches!({name}.as_ref(), {pattern}{})", nested.guard()));
                        self.bindings
                            .push(format!("let {pattern} = *{name} else {{ unreachable!() }};"));
                        self.bindings.extend(nested.bindings);
                        name
                    },
                };
                format!("List::Cons({head}, {tail})")
            },
        }
    }
}

/// Reserves a disjoint namespace for native keywords, special prelude names
/// and compiler-generated temporaries. Escaping the prefix keeps the mapping
/// injective even for source names that already look like generated names.
fn rust_name(name: &str) -> Cow<'_, str> {
    /// Rust 2024 keywords and names used by the emitted prelude.
    const RESERVED: &[&str] = &[
        "Box",
        "Err",
        "List",
        "None",
        "Ok",
        "Option",
        "Self",
        "Some",
        "String",
        "VALUE",
        "Vec",
        "_",
        "abstract",
        "as",
        "async",
        "await",
        "become",
        "box",
        "break",
        "const",
        "continue",
        "crate",
        "do",
        "dyn",
        "else",
        "enum",
        "extern",
        "false",
        "final",
        "fn",
        "for",
        "gen",
        "if",
        "impl",
        "in",
        "let",
        "loop",
        "macro",
        "match",
        "mod",
        "move",
        "mut",
        "override",
        "priv",
        "pub",
        "ref",
        "return",
        "self",
        "static",
        "std",
        "struct",
        "super",
        "synapse_main",
        "trait",
        "true",
        "try",
        "type",
        "typeof",
        "unsafe",
        "unsized",
        "use",
        "virtual",
        "where",
        "while",
        "yield",
    ];
    if name.starts_with("__") || RESERVED.binary_search(&name).is_ok() {
        Cow::Owned(format!("__synapse_user_{name}"))
    } else {
        Cow::Borrowed(name)
    }
}

/// Discards may repeat within a single parameter list.
fn binding_name(name: &str) -> Cow<'_, str> {
    if name == "_" {
        Cow::Borrowed("_")
    } else {
        rust_name(name)
    }
}

/// Return the Rust identifier for a checked Synapse function name.
///
/// ```
/// # use cortex::emitter::function_name;
/// assert_eq!(function_name("main"), "synapse_main");
/// assert_ne!(function_name("main"), function_name("synapse_main"));
/// assert_ne!(function_name("type"), "type");
/// ```
pub fn function_name(name: &str) -> Cow<'_, str> {
    if name == "main" {
        Cow::Borrowed("synapse_main")
    } else {
        rust_name(name)
    }
}

/// Protect the wrapper's parser state from argument and environment bindings.
fn argument_name(name: &str) -> Cow<'_, str> {
    if matches!(name, "args" | "positionals" | "i") {
        Cow::Owned(format!("__synapse_arg_{name}"))
    } else {
        rust_name(name)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_owned_reads_clone_only_before_the_last_use() {
        let source = "function id(String s) -> String\n  returns s\n\
                      function twice(String s) -> String\n  value first = id(s)\n  returns id(s)\n\
                      function choose(Bool flag, String s) -> String\n  returns match flag\n    when true -> id(s)\n    otherwise -> id(s)\n";
        let rust = compile(source);
        assert_eq!(rust.matches("s.clone()").count(), 1, "{rust}");
        let recursive = compile(
            "function length(List<Int> xs) -> Int\n  returns match xs\n    when Nil -> 0\n    when Cons(_, rest) -> 1 + length(rest)\n",
        );
        assert!(!recursive.contains(".clone()"), "{recursive}");
    }

    #[test]
    fn literals_guards_and_tail_bindings_are_escaped_and_ordered() {
        let rust = compile(
            r#"function f() -> String
  returns match Cons("a\b", Nil)
    when Cons("a\b", Cons(next, rest)) -> next
    otherwise -> "c\d"
"#,
        );
        assert!(rust.contains("enum List<T>"), "{rust}");
        assert!(rust.contains(r#".as_str() == "a\\b""#), "{rust}");
        assert!(rust.contains(r#""c\\d".to_owned()"#), "{rust}");
        assert!(rust.contains("matches!(__synapse_tail_"), "{rust}");
        assert!(rust.contains("let rest = *rest;"), "{rust}");
    }

    #[test]
    fn entry_runs_discarded_initializers_in_order() {
        let rust = compile("value _ = 1\nvalue _ = 2\nfunction main() -> Int\n  returns 7");
        assert!(rust.contains("__synapse_init_0();\n    __synapse_init_1();"));
    }

    #[test]
    fn module_uses_the_root_list_type_and_public_getter() {
        let source = "pub value words = Cons(\"a\", Nil)\nfunction main() -> List<String>\n  returns words\n";
        let typed = crate::compile_check(source).unwrap();
        let rust = emit_module(&typed);
        assert!(rust.contains("use crate::List;"));
        assert!(rust.contains("pub fn __synapse_value_words() -> List<String>"));
        assert!(!rust.contains("enum List"));
        assert!(!rust.contains("fn main()"));
        assert!(emit(&typed).contains("fn main()"));
    }

    #[test]
    fn local_builtin_names_skip_helper_lowering() {
        let rust = compile("function http_get() -> Int\n  returns 1\nfunction print() -> Int\n  returns http_get()\n");
        assert!(rust.contains("http_get()"));
        assert!(!rust.contains("__builtin_http_get"));
        let builtin = compile("import builtins\nvalue data = http_get(\"unused\")\n");
        assert!(builtin.contains("Ok(output) if output.status.success()"));
        assert!(builtin.contains("_ => String::new()"));
    }

    #[test]
    fn embedded_entry_retains_the_prelude_and_escaped_functions() -> Result<(), crate::CompileCheckError> {
        let source =
            "function type(List<Int> xs) -> List<Int>\n  returns xs\nfunction main() -> List<Int>\n  returns type(Nil)";
        let program = crate::compile_check(source)?;
        let rust = emit_without_main(&program);
        assert!(rust.contains("enum List"));
        for name in ["main", "type"] {
            assert!(rust.contains(&format!("fn {}(", function_name(name))));
        }
        assert!(!rust.contains("fn main()"));
        Ok(())
    }

    #[test]
    fn compiler_names_remain_distinct_from_source_names() {
        let rust = compile(
            "function type(Int self) -> Int\n  returns self\nfunction main(Int args, Int next) -> Int\n  returns type(args + next)\n",
        );
        assert!(rust.contains("fn __synapse_user_type(__synapse_user_self: i64)"));
        assert!(!rust.contains("let args = args[0]"));
        assert_ne!(rust_name("type"), rust_name("__synapse_user_type"));
        assert_ne!(function_name("main"), function_name("synapse_main"));
        assert_ne!(argument_name("positionals"), argument_name("__synapse_arg_positionals"));
        assert_eq!(default_to_rust("Int", "+42"), "42_i64");
        assert!(default_to_rust("Bool", "yes").contains("compile_error!"));
        assert!(default_to_rust("Int", "unavailable").contains("compile_error!"));
        assert_eq!(default_to_rust("String", "a\\b\""), "\"a\\\\b\\\"\".to_owned()");
    }

    #[test]
    fn emit_simple_function() {
        let rust = compile("function f() -> Int\n  returns 42\n");
        assert!(rust.contains("fn f() -> i64"), "function signature:\n{rust}");
        assert!(rust.contains("42_i64"), "literal:\n{rust}");
    }

    #[test]
    fn emit_factorial() {
        let rust = compile(
            "function factorial(Int n) -> Int\n  returns match n\n    when 0 -> 1\n    otherwise -> n * factorial(n - 1)\n",
        );
        assert!(rust.contains("fn factorial(n: i64) -> i64"), "signature:\n{rust}");
        assert!(rust.contains("match n"), "match:\n{rust}");
    }

    #[test]
    fn emit_cons_nil() {
        let rust = compile("function f() -> List<Int>\n  returns Cons(1, Nil)\n");
        assert!(rust.contains("enum List<T>"), "list type:\n{rust}");
        assert!(rust.contains("List::Cons("), "cons:\n{rust}");
        assert!(rust.contains("List::Nil"), "nil:\n{rust}");
    }

    #[test]
    fn emit_main_wrapper() {
        let rust = compile("function main() -> Int\n  returns 42\n");
        assert!(rust.contains("fn synapse_main() -> i64"), "renamed main:\n{rust}");
        assert!(rust.contains("fn main()"), "wrapper:\n{rust}");
        assert!(rust.contains("synapse_main()"), "wrapper calls synapse_main:\n{rust}");
    }

    #[test]
    fn emit_value_binding() {
        let rust = compile("function f() -> Int\n  value x = 10\n  returns x\n");
        assert!(rust.contains("let x = 10_i64"), "let binding:\n{rust}");
    }

    #[test]
    fn emit_list_pattern() {
        let source = "function len(List<Int> xs) -> Int\n  returns match xs\n    when Nil -> 0\n    when Cons(_, rest) -> 1 + len(rest)\n";
        let rust = compile(source);
        assert!(rust.contains("List::Cons(_, rest)"), "cons pattern:\n{rust}");
        assert!(rust.contains("let rest = *rest;"), "box deref:\n{rust}");
    }

    #[test]
    fn emit_app_main_bool_flag() {
        let app = AppMeta {
            flags: vec![AppFlag {
                long_name: "verbose".to_owned(),
                default: None,
                ty: None,
            }],
            positionals: vec![AppPositional {
                binding: "file".to_owned(),
                ty: "String".to_owned(),
            }],
            ..AppMeta::default()
        };
        let rust = compile_with_app("function main(Bool verbose, String file) -> Int\n  returns 42\n", &app);
        assert!(rust.contains("let mut verbose = false;"), "bool default:\n{rust}");
        assert!(
            rust.contains("\"--verbose\" => verbose = true"),
            "bool flag match:\n{rust}"
        );
        assert!(
            rust.contains("missing required argument: file"),
            "positional validation:\n{rust}"
        );
        assert!(rust.contains("synapse_main(verbose, file)"), "synapse call:\n{rust}");
    }

    #[test]
    fn emit_app_main_typed_flag_with_default() {
        let app = AppMeta {
            flags: vec![AppFlag {
                long_name: "port".to_owned(),
                default: Some("8080".to_owned()),
                ty: Some("Int".to_owned()),
            }],
            ..AppMeta::default()
        };
        let rust = compile_with_app("function main(Int port) -> Int\n  returns port\n", &app);
        assert!(rust.contains("let mut port: i64 = 8080_i64;"), "typed default:\n{rust}");
        assert!(rust.contains("\"--port\" =>"), "typed flag match:\n{rust}");
    }

    #[test]
    fn emit_app_main_required_flag() {
        let app = AppMeta {
            flags: vec![AppFlag {
                long_name: "name".to_owned(),
                default: None,
                ty: Some("String".to_owned()),
            }],
            ..AppMeta::default()
        };
        let rust = compile_with_app("function main(String name) -> Int\n  returns 0\n", &app);
        assert!(
            rust.contains("let mut name: Option<String> = None;"),
            "required flag as Option:\n{rust}"
        );
        assert!(
            rust.contains("missing required flag: --name"),
            "required validation:\n{rust}"
        );
    }

    #[test]
    fn emit_app_main_env_var() {
        let app = AppMeta {
            env_vars: vec![AppEnvVar {
                binding: "api_key".to_owned(),
                default: None,
                ty: "String".to_owned(),
                var_name: "API_KEY".to_owned(),
            }],
            ..AppMeta::default()
        };
        let rust = compile_with_app("function main(String api_key) -> Int\n  returns 0\n", &app);
        assert!(rust.contains("std::env::var(\"API_KEY\")"), "env var read:\n{rust}");
        assert!(
            rust.contains("missing required environment variable: API_KEY"),
            "env required:\n{rust}"
        );
    }

    #[test]
    fn emit_app_main_env_var_with_default() {
        let app = AppMeta {
            env_vars: vec![AppEnvVar {
                binding: "timeout".to_owned(),
                default: Some("30".to_owned()),
                ty: "Int".to_owned(),
                var_name: "TIMEOUT".to_owned(),
            }],
            ..AppMeta::default()
        };
        let rust = compile_with_app("function main(Int timeout) -> Int\n  returns timeout\n", &app);
        assert!(rust.contains("std::env::var(\"TIMEOUT\")"), "env var read:\n{rust}");
        assert!(rust.contains("30_i64"), "env default:\n{rust}");
    }

    #[test]
    fn emit_app_main_verb() {
        let app = AppMeta {
            verb: Some("action".to_owned()),
            ..AppMeta::default()
        };
        let rust = compile_with_app("function main(String action) -> Int\n  returns 0\n", &app);
        assert!(
            rust.contains("missing required argument: action"),
            "verb validation:\n{rust}"
        );
        assert!(
            rust.contains("let action = positionals.remove(0)"),
            "verb extraction:\n{rust}"
        );
    }

    #[test]
    fn emit_main_with_string_arg() {
        let rust = compile("function main(String city) -> Int\n  returns 42\n");
        assert!(rust.contains("std::env::args()"), "collects CLI args:\n{rust}");
        assert!(rust.contains("args.len() < 1"), "checks arg count:\n{rust}");
        assert!(
            rust.contains("usage: <program> <city>"),
            "usage message includes param name:\n{rust}"
        );
        assert!(
            rust.contains("let city = args[0].clone()"),
            "string conversion:\n{rust}"
        );
        assert!(
            rust.contains("synapse_main(city)"),
            "passes arg to synapse_main:\n{rust}"
        );
    }

    #[test]
    fn emit_main_with_int_arg() {
        let rust = compile("function main(Int n) -> Int\n  returns n\n");
        assert!(
            rust.contains("args[0].parse::<i64>().expect(\"invalid integer\")"),
            "int parse:\n{rust}"
        );
        assert!(rust.contains("synapse_main(n)"), "passes arg:\n{rust}");
    }

    #[test]
    fn emit_main_with_multiple_args() {
        let rust = compile("function main(String name, Int count) -> Int\n  returns count\n");
        assert!(rust.contains("args.len() < 2"), "checks for 2 args:\n{rust}");
        assert!(
            rust.contains("usage: <program> <name> <count>"),
            "usage with both params:\n{rust}"
        );
        assert!(rust.contains("let name = args[0].clone()"), "first arg string:\n{rust}");
        assert!(
            rust.contains("let count = args[1].parse::<i64>()"),
            "second arg int:\n{rust}"
        );
        assert!(rust.contains("synapse_main(name, count)"), "call with both:\n{rust}");
    }

    #[test]
    fn emit_main_no_args_unchanged() {
        let rust = compile("function main() -> Int\n  returns 42\n");
        assert!(
            !rust.contains("std::env::args()"),
            "no arg parsing when no params:\n{rust}"
        );
        assert!(
            rust.contains("let result = synapse_main();"),
            "direct call with no args:\n{rust}"
        );
    }

    #[test]
    fn emit_pub_function() {
        let rust = compile("pub function helper() -> Int\n  returns 42\nfunction main() -> Int\n  returns helper()\n");
        assert!(rust.contains("pub fn helper() -> i64"), "pub fn:\n{rust}");
        assert!(rust.contains("fn synapse_main() -> i64"), "main is not pub:\n{rust}");
    }

    #[test]
    fn emit_private_function() {
        let rust = compile("function helper() -> Int\n  returns 42\nfunction main() -> Int\n  returns helper()\n");
        assert!(rust.contains("fn helper() -> i64"), "private fn has no pub:\n{rust}");
        assert!(
            !rust.contains("pub fn helper"),
            "should not contain pub fn helper:\n{rust}"
        );
    }

    #[test]
    fn emit_builtins_with_import() {
        let rust = compile("import builtins\nfunction main() -> Int\n  value _ = print(\"hello\")\n  returns 0\n");
        assert!(rust.contains("println!"), "builtins emitted with import:\n{rust}");
    }

    #[test]
    fn emit_no_builtins_without_import() {
        let rust = compile("function f() -> Int\n  returns 42\n");
        assert!(
            !rust.contains("__builtin_http_get"),
            "no builtins without import:\n{rust}"
        );
    }

    #[test]
    fn emit_qualified_builtin_call() {
        let rust =
            compile("import builtins\nfunction main() -> Int\n  value _ = builtins.print(\"hi\")\n  returns 0\n");
        assert!(
            rust.contains("println!"),
            "qualified builtin call emits as inline:\n{rust}"
        );
    }

    #[test]
    fn emit_rust_crate_import() {
        let rust = compile("import rust serde_json\nfunction f() -> Int\n  returns 42\n");
        assert!(
            rust.contains("use serde_json;"),
            "rust crate import emits use statement:\n{rust}"
        );
        assert!(
            !rust.contains("mod serde_json;"),
            "rust crate import must not emit mod:\n{rust}"
        );
    }

    #[test]
    fn cargo_toml_uses_a_registry_wildcard_only_without_another_source() {
        let dep = CrateSpec {
            name: "helper".into(),
            version: None,
            path: None,
            git: None,
        };
        assert_eq!(format_dep_entry(&dep), "helper = \"*\"\n");
        let local = CrateSpec {
            path: Some("a\\b".into()),
            ..dep
        };
        assert_eq!(format_dep_entry(&local), "helper = { path = \"a\\\\b\" }\n");
    }

    #[test]
    fn cargo_toml_version_only() {
        let toml = generate_cargo_toml(
            "demo",
            &[CrateSpec {
                name: "serde_json".to_owned(),
                version: Some("1.0.140".to_owned()),
                path: None,
                git: None,
            }],
        );
        assert!(toml.contains("name = \"demo\""), "package name:\n{toml}");
        assert!(toml.contains("serde_json = \"1.0.140\""), "version-only dep:\n{toml}");
    }

    #[test]
    fn cargo_toml_path_only() {
        let toml = generate_cargo_toml(
            "demo",
            &[CrateSpec {
                name: "mylib".to_owned(),
                version: None,
                path: Some("../mylib".to_owned()),
                git: None,
            }],
        );
        assert!(
            toml.contains("mylib = { path = \"../mylib\" }"),
            "path-only dep:\n{toml}"
        );
    }

    #[test]
    fn cargo_toml_git_only() {
        let toml = generate_cargo_toml(
            "demo",
            &[CrateSpec {
                name: "foo".to_owned(),
                version: None,
                path: None,
                git: Some("https://github.com/x/foo".to_owned()),
            }],
        );
        assert!(
            toml.contains("foo = { git = \"https://github.com/x/foo\" }"),
            "git-only dep:\n{toml}"
        );
    }

    #[test]
    fn cargo_toml_version_and_git() {
        let toml = generate_cargo_toml(
            "demo",
            &[CrateSpec {
                name: "bar".to_owned(),
                version: Some("0.1.0".to_owned()),
                path: None,
                git: Some("https://github.com/x/bar".to_owned()),
            }],
        );
        assert!(
            toml.contains("bar = { version = \"0.1.0\", git = \"https://github.com/x/bar\" }"),
            "combined dep:\n{toml}"
        );
    }

    #[test]
    fn release_profiles_keep_overflow_checks() {
        assert!(crate::NATIVE_RUSTC_ARGS.contains(&"-O"));
        assert!(crate::NATIVE_RUSTC_ARGS.contains(&"strip=debuginfo"));
        assert!(crate::NATIVE_RUSTC_ARGS.contains(&"overflow-checks=on"));
        let manifest = generate_cargo_toml("demo", &[]);
        assert!(manifest.contains("[profile.release]\noverflow-checks = true"));
    }

    #[test]
    fn cargo_toml_no_deps() {
        let toml = generate_cargo_toml("demo", &[]);
        assert!(toml.contains("name = \"demo\""), "has package name:\n{toml}");
        assert!(!toml.contains("[dependencies]"), "no deps section when empty:\n{toml}");
    }

    #[test]
    fn cargo_toml_multiple_deps() {
        let toml = generate_cargo_toml(
            "demo",
            &[
                CrateSpec {
                    name: "serde".to_owned(),
                    version: Some("1.0.219".to_owned()),
                    path: None,
                    git: None,
                },
                CrateSpec {
                    name: "mylib".to_owned(),
                    version: None,
                    path: Some("../mylib".to_owned()),
                    git: None,
                },
            ],
        );
        assert!(toml.contains("serde = \"1.0.219\""), "first dep:\n{toml}");
        assert!(toml.contains("mylib = { path = \"../mylib\" }"), "second dep:\n{toml}");
    }

    // ---------------------------------------------------------------------------
    // Test Utilities
    // ---------------------------------------------------------------------------

    /// Full pipeline: lex -> parse -> check -> emit.
    fn compile(source: &str) -> String {
        let tokens = crate::lexer::lex(source).unwrap();
        let ast = crate::parser::parse(&tokens).unwrap();
        let typed = crate::checker::check(&ast).unwrap();
        emit(&typed)
    }

    /// Full pipeline with application metadata: lex -> parse -> check -> `emit_with_application`.
    fn compile_with_app(source: &str, app: &AppMeta) -> String {
        let tokens = crate::lexer::lex(source).unwrap();
        let ast = crate::parser::parse(&tokens).unwrap();
        let typed = crate::checker::check(&ast).unwrap();
        emit_with_application(&typed, app)
    }
}
