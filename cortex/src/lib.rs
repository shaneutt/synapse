#![deny(unsafe_code)]
//! Cortex: the Synapse compiler library.
//!
//! Provides lexing, parsing, type-checking, and Rust code emission
//! for the Synapse programming language.

/// Compiler release used to identify previously checked programs.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Abstract syntax tree for parsed Synapse programs.
pub mod ast;
/// Type checker: validates types and produces a typed AST.
pub mod checker;
/// Rust code emitter: translates a typed AST to Rust source.
pub mod emitter;
/// Error types for each compilation phase.
pub mod error;
/// Lexer: tokenizes Synapse source with indentation tracking.
pub mod lexer;
/// Module discovery and API extraction for multi-file programs.
pub mod module;
/// Recursive-descent parser: tokens to AST.
pub mod parser;
/// Token and span types used by the lexer and parser.
pub mod token;
/// Typed AST produced by the type checker.
pub mod typed_ast;

use std::fmt;

use typed_ast::TypedProgram;

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Use release optimization for native builds while retaining checked arithmetic.
/// Strip bundled debug data so cache verification does not hash unused
/// debugging sections. Cargo uses its release profile and checks overflow.
///
/// ```
/// let flags = cortex::NATIVE_RUSTC_ARGS;
/// assert!(flags.contains(&"-O") && flags.contains(&"overflow-checks=on"));
/// assert!(flags.contains(&"strip=debuginfo"));
/// ```
pub const NATIVE_RUSTC_ARGS: &[&str] = &[
    "--edition=2024",
    "-O",
    "-C",
    "overflow-checks=on",
    "-C",
    "strip=debuginfo",
];

/// Errors from [`compile_check`].
///
/// Wraps lex, parse, and type errors into a single type for callers
/// that only care whether the source compiles.
///
/// ```
/// # use cortex::compile_check;
/// let err = compile_check("function f() -> Int\n  returns true\n").unwrap_err();
/// assert!(err.to_string().contains("type mismatch"));
/// ```
///
/// [`compile_check`]: crate::compile_check
#[derive(Debug)]
pub enum CompileCheckError {
    /// A lexing error.
    Lex(error::LexError),
    /// A parsing error.
    Parse(error::ParseError),
    /// A type-checking error.
    Type(error::TypeError),
}

impl fmt::Display for CompileCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lex(e) => write!(f, "lex error: {e}"),
            Self::Parse(e) => write!(f, "parse error: {e}"),
            Self::Type(e) => write!(f, "type error: {e}"),
        }
    }
}

impl std::error::Error for CompileCheckError {}

/// Runs the full cortex front-end (lex, parse, type-check) on source code.
///
/// Returns the [`TypedProgram`] on success, or a [`CompileCheckError`]
/// describing the first failure.
///
/// # Errors
///
/// Returns [`CompileCheckError`] if lexing, parsing, or type-checking fails.
///
/// ```
/// # use cortex::compile_check;
/// let typed = compile_check("function f() -> Int\n  returns 42\n").unwrap();
/// assert_eq!(typed.declarations.len(), 1);
/// ```
///
/// [`TypedProgram`]: crate::typed_ast::TypedProgram
/// [`CompileCheckError`]: crate::CompileCheckError
pub fn compile_check(source: &str) -> Result<TypedProgram, CompileCheckError> {
    compile_check_with_modules(source, &module::ModuleMap::new())
}

/// Runs the Cortex front end with the public APIs of available modules.
///
/// Each referenced module must be imported by the source program.
///
/// # Errors
///
/// Returns [`CompileCheckError`] for invalid source, unresolved imports,
/// or references to values or functions outside the public API.
///
/// ```
/// # use cortex::{compile_check, compile_check_with_modules, module::{extract_api, ModuleMap}};
/// let math = compile_check("pub value answer = 42\nvalue secret = 0\n").unwrap();
/// let apis = ModuleMap::from([("math".to_owned(), extract_api("math", &math))]);
/// let src = "import math\nfunction f() -> Int\n  returns math.answer\n";
/// assert!(compile_check_with_modules(src, &apis).is_ok());
/// assert!(compile_check_with_modules(&src.replace("answer", "secret"), &apis).is_err());
/// assert!(compile_check_with_modules(&src.replace("import math", ""), &apis).is_err());
/// let err = compile_check("import builtins\n\nimport math\nvalue x = 1").unwrap_err();
/// assert!(err.to_string().contains("3:1: unknown module 'math'"));
/// ```
///
/// [`CompileCheckError`]: crate::CompileCheckError
pub fn compile_check_with_modules(
    source: &str,
    modules: &module::ModuleMap,
) -> Result<TypedProgram, CompileCheckError> {
    let tokens = lexer::lex(source).map_err(CompileCheckError::Lex)?;
    let ast = parser::parse(&tokens).map_err(CompileCheckError::Parse)?;
    checker::check_with_modules(&ast, modules).map_err(CompileCheckError::Type)
}
