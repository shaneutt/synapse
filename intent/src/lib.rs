#![deny(unsafe_code)]
//! Intent: the Synapse intent-layer compiler.
//!
//! Parses `.intent` files and expands them to `.synapse` source
//! via template matching or LLM-assisted code generation.

/// Compiler release used to identify previously checked programs.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Abstract syntax tree for intent programs.
pub mod ast;
/// Error types for intent processing.
pub mod error;
/// Intent-to-Synapse expansion pipeline.
pub mod expander;
/// Guardrails for validating LLM output against declared capabilities.
pub mod guardrails;
/// Lexer for intent source files.
pub mod lexer;
/// Shared model response validation and generation.
pub mod llm;
/// Recursive-descent parser for intent files.
pub mod parser;
/// Prompt construction for LLM expansion.
pub mod prompt;
/// Generation providers, routing and evaluation records.
pub mod provider;
/// Template-based code generation for common patterns.
pub mod templates;
/// Token and span types for the intent lexer.
pub mod token;
/// Structural validation for intent programs.
pub mod validator;
