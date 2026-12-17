use crate::{
    ast::Type,
    token::{Span, TokenKind},
};

// ---------------------------------------------------------------------------
// Lex Errors
// ---------------------------------------------------------------------------

/// Errors produced during lexical analysis.
///
/// Each variant carries a [`Span`] pointing to the error location.
///
/// ```
/// # use cortex::{error::LexError, token::Span};
/// let err = LexError::UnexpectedChar {
///     span: Span {
///         line: 1,
///         column: 5,
///         length: 1,
///     },
///     ch: '@',
/// };
/// assert!(format!("{err}").contains("unexpected character"));
/// ```
///
/// [`Span`]: crate::token::Span
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LexError {
    /// An unrecognized character was encountered.
    #[error("{span}: unexpected character '{ch}'")]
    UnexpectedChar {
        /// Error location.
        span: Span,
        /// The offending character.
        ch: char,
    },

    /// A string literal was not closed before end of line or file.
    #[error("{span}: unterminated string literal")]
    UnterminatedString {
        /// Error location.
        span: Span,
    },

    /// A dedent did not match any previous indentation level.
    #[error("{span}: inconsistent indentation (found {found} spaces)")]
    InconsistentIndent {
        /// Error location.
        span: Span,
        /// The indentation level found.
        found: u32,
    },

    /// An integer literal could not be parsed (overflow or invalid).
    #[error("{span}: invalid integer literal")]
    InvalidInteger {
        /// Error location.
        span: Span,
    },

    /// Tab characters are not permitted; use spaces for indentation.
    #[error("{span}: tab characters are not allowed, use spaces")]
    TabNotAllowed {
        /// Error location.
        span: Span,
    },
}

// ---------------------------------------------------------------------------
// Parse Errors
// ---------------------------------------------------------------------------

/// Errors produced during parsing.
///
/// ```
/// # use cortex::{error::ParseError, token::{Span, TokenKind}};
/// let err = ParseError::Unexpected {
///     span: Span {
///         line: 1,
///         column: 1,
///         length: 1,
///     },
///     expected: "'('".to_owned(),
///     found: TokenKind::Eof,
/// };
/// assert!(format!("{err}").contains("expected"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    /// The caller supplied a token slice without the lexer's final marker.
    #[error("expected a token stream ending with an EOF marker")]
    MissingEof,

    /// Found a token that does not fit the current grammar rule.
    #[error("{span}: expected {expected}, found {found}")]
    Unexpected {
        /// Error location.
        span: Span,
        /// What the parser expected.
        expected: String,
        /// What was actually found.
        found: TokenKind,
    },
}

// ---------------------------------------------------------------------------
// Type Errors
// ---------------------------------------------------------------------------

/// Errors produced during type checking.
///
/// ```
/// # use cortex::{error::TypeError, token::Span, ast::Type};
/// let err = TypeError::Mismatch {
///     span: Span {
///         line: 1,
///         column: 1,
///         length: 1,
///     },
///     expected: Type::Int,
///     found: Type::Bool,
/// };
/// assert!(format!("{err}").contains("type mismatch"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TypeError {
    /// An expression's type does not match the expected type.
    #[error("{span}: type mismatch: expected {expected}, found {found}")]
    Mismatch {
        /// Error location.
        span: Span,
        /// The expected type.
        expected: Type,
        /// The actual type.
        found: Type,
    },

    /// A variable was used but never declared.
    #[error("{span}: undefined variable '{name}'")]
    UndefinedVar {
        /// Error location.
        span: Span,
        /// The undefined variable name.
        name: String,
    },

    /// A function was called but never declared.
    #[error("{span}: undefined function '{name}'")]
    UndefinedFn {
        /// Error location.
        span: Span,
        /// The undefined function name.
        name: String,
    },

    /// A function was called with the wrong number of arguments.
    #[error("{span}: '{name}' expects {expected} arguments, found {found}")]
    ArgCount {
        /// Error location.
        span: Span,
        /// The function name.
        name: String,
        /// The expected argument count.
        expected: usize,
        /// The actual argument count.
        found: usize,
    },

    /// A function body does not end with a `returns` statement.
    #[error("{span}: function body must end with 'returns'")]
    MissingReturn {
        /// Error location.
        span: Span,
    },

    /// The application wrapper accepts only scalar arguments.
    #[error("{span}: main parameters must be Int, Bool or String, found {found}")]
    UnsupportedMainParam {
        /// Parameter location.
        span: Span,
        /// The unsupported type.
        found: Type,
    },

    /// A pattern, parameter list or module defines the same name twice.
    #[error("{span}: duplicate binding '{name}'")]
    DuplicateBinding {
        /// Location of the repeated binding.
        span: Span,
        /// Duplicated name.
        name: String,
    },

    /// At least one possible input has no matching arm.
    #[error("{span}: non-exhaustive match, add a missing pattern or 'otherwise'")]
    NonExhaustiveMatch {
        /// Location of the match expression.
        span: Span,
    },

    /// Two functions share the same name.
    #[error("{span}: duplicate function '{name}'")]
    DuplicateFn {
        /// Error location.
        span: Span,
        /// The duplicate function name.
        name: String,
    },

    /// An import references a module that does not exist.
    #[error("{span}: unknown module '{name}'")]
    UnknownModule {
        /// Error location.
        span: Span,
        /// The unknown module name.
        name: String,
    },

    /// A qualified call references a function not exported by the module.
    #[error("{span}: module '{module}' has no function '{function}'")]
    UnknownModuleFunction {
        /// Error location.
        span: Span,
        /// The module name.
        module: String,
        /// The function name.
        function: String,
    },

    /// A qualified call targets a non-public function in another module.
    #[error("{span}: function '{function}' in module '{module}' is not public")]
    ModuleVisibility {
        /// Error location.
        span: Span,
        /// The module name.
        module: String,
        /// The private function name.
        function: String,
    },
}
