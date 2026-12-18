use std::mem::discriminant;

use crate::{
    ast::{
        Application, ArgsDef, Capability, CapabilityDef, CapabilityKind, EnvVar, Example, Field, FlagDef,
        IntentProgram, Literal, Module, Param, Pipeline, PipelineStep, PositionalDef, Property, RustCrateSpec,
        StructuredIntent, TypeDef,
    },
    error::IntentError,
    token::{Token, TokenKind},
};

/// Parses an intent token stream into an [`IntentProgram`].
///
/// # Errors
///
/// Returns [`IntentError`] if the token stream does not match the grammar.
///
/// ```
/// # use intent::{lexer::lex, parser::parse};
/// let tokens = lex("module m:\n  capability f:\n    input: Int n\n    output: Int\n    intent: compute factorial\n").unwrap();
/// let program = parse(&tokens).unwrap();
/// assert_eq!(program.modules.len(), 1);
/// let app = parse(&lex("application demo:\n  args:\n    flag: --offset Int default -2\n  intent: count").unwrap()).unwrap();
/// assert_eq!(app.applications[0].args.flags[0].default.as_deref(), Some("-2"));
/// let broken = lex("module m:\n  pipeline p:\n    f(x) ->").unwrap();
/// assert!(parse(&broken).is_err());
/// ```
///
/// [`IntentProgram`]: crate::ast::IntentProgram
/// [`IntentError`]: crate::error::IntentError
pub fn parse(tokens: &[Token]) -> Result<IntentProgram, IntentError> {
    tracing::debug!(count = tokens.len(), "parsing intent tokens");
    Parser::new(tokens).parse_program()
}

// ---------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------

/// Recursive-descent parser state for intent files.
struct Parser<'t> {
    /// The full token slice.
    tokens: &'t [Token],
    /// Current position in the token slice.
    pos: usize,
}

impl<'t> Parser<'t> {
    /// Creates a parser over the given token slice.
    fn new(tokens: &'t [Token]) -> Self {
        Self { tokens, pos: 0 }
    }

    // ---------------------------------------------------------------------------
    // Top-Level
    // ---------------------------------------------------------------------------

    /// Parses a complete intent program.
    fn parse_program(&mut self) -> Result<IntentProgram, IntentError> {
        let mut applications = Vec::new();
        let mut types = Vec::new();
        let mut modules = Vec::new();

        while !self.at_eof() {
            self.skip_newlines();
            if self.at_eof() {
                break;
            }

            match &self.peek().kind {
                TokenKind::Application => {
                    applications.push(self.parse_application()?);
                },
                TokenKind::Types => {
                    types.extend(self.parse_types_section()?);
                },
                TokenKind::Module => {
                    modules.push(self.parse_module()?);
                },
                _ => {
                    return Err(self.unexpected("'application', 'types', or 'module'"));
                },
            }
        }

        Ok(IntentProgram {
            applications,
            types,
            modules,
        })
    }

    // ---------------------------------------------------------------------------
    // Application Section
    // ---------------------------------------------------------------------------

    /// Parses an `application name:` block with args, capabilities,
    /// environment, and structured intent.
    fn parse_application(&mut self) -> Result<Application, IntentError> {
        self.expect(&TokenKind::Application)?;
        let (name, _) = self.expect_identifier()?;
        self.expect(&TokenKind::Colon)?;
        self.expect(&TokenKind::Newline)?;
        self.expect(&TokenKind::Indent)?;

        let mut args = ArgsDef::default();
        let mut capabilities = Vec::new();
        let mut environment = Vec::new();
        let mut intent = StructuredIntent {
            description: String::new(),
            properties: Vec::new(),
        };

        while !self.at(&TokenKind::Dedent) && !self.at_eof() {
            self.skip_newlines();
            if self.at(&TokenKind::Dedent) || self.at_eof() {
                break;
            }

            match &self.peek().kind {
                TokenKind::Args => {
                    args = self.parse_args_section()?;
                },
                TokenKind::Capabilities => {
                    capabilities = self.parse_capabilities_section()?;
                },
                TokenKind::Environment => {
                    environment = self.parse_environment_section()?;
                },
                TokenKind::Intent => {
                    intent = self.parse_application_intent()?;
                },
                _ => {
                    return Err(self.unexpected("'args', 'capabilities', 'environment', or 'intent'"));
                },
            }
        }

        self.expect(&TokenKind::Dedent)?;
        Ok(Application {
            name,
            args,
            capabilities,
            environment,
            intent,
        })
    }

    /// Parses the application `intent:` section. If the next token after
    /// the colon is [`FreeText`], treats it as a legacy free-text intent
    /// with no properties. Otherwise parses a structured block with
    /// `description:` and `properties:`.
    ///
    /// [`FreeText`]: TokenKind::FreeText
    fn parse_application_intent(&mut self) -> Result<StructuredIntent, IntentError> {
        self.expect(&TokenKind::Intent)?;
        self.expect(&TokenKind::Colon)?;

        if self.at(&TokenKind::FreeText(String::new())) {
            let text = self.expect_free_text()?;
            self.expect(&TokenKind::Newline)?;
            return Ok(StructuredIntent {
                description: text,
                properties: Vec::new(),
            });
        }

        self.expect(&TokenKind::Newline)?;
        self.expect(&TokenKind::Indent)?;

        let mut description = String::new();
        let mut properties = Vec::new();

        while !self.at(&TokenKind::Dedent) && !self.at_eof() {
            self.skip_newlines();
            if self.at(&TokenKind::Dedent) || self.at_eof() {
                break;
            }

            match &self.peek().kind {
                TokenKind::Description => {
                    self.advance();
                    self.expect(&TokenKind::Colon)?;
                    description = self.expect_free_text()?;
                    self.expect(&TokenKind::Newline)?;
                },
                TokenKind::Properties => {
                    properties = self.parse_properties_list()?;
                },
                _ => {
                    return Err(self.unexpected("'description' or 'properties'"));
                },
            }
        }

        self.expect(&TokenKind::Dedent)?;
        // Only the single-line form supports an implicit empty properties list.
        if properties.is_empty() {
            return Err(IntentError::NoProperties);
        }
        Ok(StructuredIntent {
            description,
            properties,
        })
    }

    /// Parses the `properties:` list within a structured intent.
    fn parse_properties_list(&mut self) -> Result<Vec<Property>, IntentError> {
        self.expect(&TokenKind::Properties)?;
        self.expect(&TokenKind::Colon)?;
        self.expect(&TokenKind::Newline)?;
        self.expect(&TokenKind::Indent)?;

        let mut properties = Vec::new();

        while !self.at(&TokenKind::Dedent) && !self.at_eof() {
            self.skip_newlines();
            if self.at(&TokenKind::Dedent) || self.at_eof() {
                break;
            }
            properties.push(self.parse_property()?);
        }

        self.expect(&TokenKind::Dedent)?;
        Ok(properties)
    }

    /// Parses a single property line: `- uses <capability> to <action>`.
    fn parse_property(&mut self) -> Result<Property, IntentError> {
        self.expect(&TokenKind::Dash)?;
        self.expect(&TokenKind::Uses)?;
        let capability = self.expect_any_word()?;

        let mut action = self.expect_free_text()?;
        if action
            .strip_prefix("to")
            .is_some_and(|rest| rest.starts_with(char::is_whitespace))
        {
            let start = action.len() - action[2..].trim_start().len();
            action.drain(..start);
        }
        self.expect(&TokenKind::Newline)?;
        Ok(Property { capability, action })
    }

    /// Parses the `capabilities:` section.
    fn parse_capabilities_section(&mut self) -> Result<Vec<CapabilityDef>, IntentError> {
        self.expect(&TokenKind::Capabilities)?;
        self.expect(&TokenKind::Colon)?;
        self.expect(&TokenKind::Newline)?;
        self.expect(&TokenKind::Indent)?;

        let mut caps = Vec::new();

        while !self.at(&TokenKind::Dedent) && !self.at_eof() {
            self.skip_newlines();
            if self.at(&TokenKind::Dedent) || self.at_eof() {
                break;
            }
            caps.push(self.parse_capability_def()?);
        }

        self.expect(&TokenKind::Dedent)?;
        Ok(caps)
    }

    /// Parses a single capability definition line:
    /// `<name>: <kind_keywords> [args...]`.
    fn parse_capability_def(&mut self) -> Result<CapabilityDef, IntentError> {
        let name = self.expect_any_word()?;
        self.expect(&TokenKind::Colon)?;

        let kind = self.parse_capability_kind(&name)?;
        self.expect(&TokenKind::Newline)?;

        Ok(CapabilityDef { name, kind })
    }

    /// Parses the capability kind from keyword tokens.
    ///
    /// Supported forms:
    /// - `import` -> bare import (resolved by name)
    /// - `import <path>` -> import with explicit path
    /// - `import rust crate <spec>` -> Rust crate import
    /// - `new module` -> LLM-generated module
    /// - `new crate` -> LLM-generated crate
    fn parse_capability_kind(&mut self, cap_name: &str) -> Result<CapabilityKind, IntentError> {
        match &self.peek().kind {
            TokenKind::Import => {
                self.advance();
                if self.at(&TokenKind::Rust) {
                    self.advance();
                    self.expect(&TokenKind::Crate)?;
                    let spec = self.parse_rust_crate_spec_inline(cap_name)?;
                    Ok(CapabilityKind::ImportRustCrate { spec })
                } else if self.at(&TokenKind::Newline) || self.at_eof() {
                    Ok(CapabilityKind::Import { path: None })
                } else {
                    let path = self.expect_any_word()?;
                    Ok(CapabilityKind::Import { path: Some(path) })
                }
            },
            TokenKind::New => {
                self.advance();
                match &self.peek().kind {
                    TokenKind::Module => {
                        self.advance();
                        Ok(CapabilityKind::NewModule)
                    },
                    TokenKind::Crate => {
                        self.advance();
                        Ok(CapabilityKind::NewCrate)
                    },
                    _ => Err(self.unexpected("'module' or 'crate'")),
                }
            },
            _ => Err(self.unexpected("'import' or 'new'")),
        }
    }

    /// Parses an inline Rust crate spec: `[<version>] [path <path>] [git <url>]`.
    ///
    /// The crate name is taken from the capability name.
    fn parse_rust_crate_spec_inline(&mut self, cap_name: &str) -> Result<RustCrateSpec, IntentError> {
        let mut version = None;
        let mut path = None;
        let mut git = None;

        while !self.at(&TokenKind::Newline) && !self.at_eof() {
            match &self.peek().kind {
                TokenKind::Identifier(s) if s == "path" => {
                    self.advance();
                    path = Some(self.expect_any_word()?);
                },
                TokenKind::Identifier(s) if s == "git" => {
                    self.advance();
                    git = Some(self.expect_any_word()?);
                },
                TokenKind::Identifier(_) => {
                    let (v, _) = self.expect_identifier()?;
                    version = Some(v);
                },
                _ => break,
            }
        }

        Ok(RustCrateSpec {
            name: cap_name.to_owned(),
            version,
            path,
            git,
        })
    }

    /// Parses the `args:` section with verb, flag, and positional declarations.
    fn parse_args_section(&mut self) -> Result<ArgsDef, IntentError> {
        self.expect(&TokenKind::Args)?;
        self.expect(&TokenKind::Colon)?;
        self.expect(&TokenKind::Newline)?;
        self.expect(&TokenKind::Indent)?;

        let mut def = ArgsDef::default();

        while !self.at(&TokenKind::Dedent) && !self.at_eof() {
            self.skip_newlines();
            if self.at(&TokenKind::Dedent) || self.at_eof() {
                break;
            }

            match &self.peek().kind {
                TokenKind::Verb => {
                    self.advance();
                    self.expect(&TokenKind::Colon)?;
                    let (binding, _) = self.expect_identifier()?;
                    def.verb = Some(binding);
                    self.expect(&TokenKind::Newline)?;
                },
                TokenKind::Flag => {
                    def.flags.push(self.parse_flag_def()?);
                },
                TokenKind::Positional => {
                    def.positionals.push(self.parse_positional_def()?);
                },
                _ => {
                    return Err(self.unexpected("'verb', 'flag', or 'positional'"));
                },
            }
        }

        self.expect(&TokenKind::Dedent)?;
        Ok(def)
    }

    /// Parses a flag definition: `flag: --name [Type [default value]]`.
    fn parse_flag_def(&mut self) -> Result<FlagDef, IntentError> {
        self.expect(&TokenKind::Flag)?;
        self.expect(&TokenKind::Colon)?;
        self.expect(&TokenKind::DashDash)?;
        let (long_name, _) = self.expect_identifier()?;

        let ty = if self.at_identifier() {
            Some(self.expect_identifier()?.0)
        } else {
            None
        };
        let default = match &ty {
            Some(ty) => self.parse_default(ty)?,
            None => None,
        };
        self.expect(&TokenKind::Newline)?;
        Ok(FlagDef { long_name, default, ty })
    }

    /// Parses a positional definition: `positional: binding Type`.
    fn parse_positional_def(&mut self) -> Result<PositionalDef, IntentError> {
        self.expect(&TokenKind::Positional)?;
        self.expect(&TokenKind::Colon)?;
        let (binding, _) = self.expect_identifier()?;
        let ty = self.parse_type_ref()?;
        self.expect(&TokenKind::Newline)?;
        Ok(PositionalDef { binding, ty })
    }

    /// Parses the `environment:` section with env var declarations.
    fn parse_environment_section(&mut self) -> Result<Vec<EnvVar>, IntentError> {
        self.expect(&TokenKind::Environment)?;
        self.expect(&TokenKind::Colon)?;
        self.expect(&TokenKind::Newline)?;
        self.expect(&TokenKind::Indent)?;

        let mut vars = Vec::new();

        while !self.at(&TokenKind::Dedent) && !self.at_eof() {
            self.skip_newlines();
            if self.at(&TokenKind::Dedent) || self.at_eof() {
                break;
            }
            vars.push(self.parse_env_var()?);
        }

        self.expect(&TokenKind::Dedent)?;
        Ok(vars)
    }

    /// Parses `- Type binding from VAR_NAME [default value]`.
    fn parse_env_var(&mut self) -> Result<EnvVar, IntentError> {
        self.expect(&TokenKind::Dash)?;
        let ty = self.parse_type_ref()?;
        let (binding, _) = self.expect_identifier()?;
        self.expect(&TokenKind::From)?;
        let (var_name, _) = self.expect_identifier()?;

        let default = self.parse_default(&ty)?;

        self.expect(&TokenKind::Newline)?;
        Ok(EnvVar {
            binding,
            default,
            ty,
            var_name,
        })
    }

    /// Parses an optional default and checks scalar literals before Rust emission.
    fn parse_default(&mut self, ty: &str) -> Result<Option<String>, IntentError> {
        if !self.at(&TokenKind::Default) {
            return Ok(None);
        }
        self.advance();
        let negative = ty == "Int" && self.at(&TokenKind::Dash);
        if negative {
            self.advance();
        }
        let tok = self.advance();
        let TokenKind::Identifier(mut value) = tok.kind else {
            return Err(IntentError::Unexpected {
                line: tok.span.line,
                column: tok.span.column,
                expected: "default value".to_owned(),
                found: tok.kind.to_string(),
            });
        };
        if negative {
            value.insert(0, '-');
        }
        if (ty == "Int" && value.parse::<i64>().is_err()) || (ty == "Bool" && value.parse::<bool>().is_err()) {
            return Err(IntentError::Unexpected {
                line: tok.span.line,
                column: tok.span.column,
                expected: format!("{ty} default"),
                found: "invalid literal".to_owned(),
            });
        }
        Ok(Some(value))
    }

    // ---------------------------------------------------------------------------
    // Types Section
    // ---------------------------------------------------------------------------

    /// Parses the `types:` section with indented type definitions.
    fn parse_types_section(&mut self) -> Result<Vec<TypeDef>, IntentError> {
        self.expect(&TokenKind::Types)?;
        self.expect(&TokenKind::Colon)?;
        self.expect(&TokenKind::Newline)?;
        self.expect(&TokenKind::Indent)?;

        let mut types = Vec::new();
        while !self.at(&TokenKind::Dedent) && !self.at_eof() {
            self.skip_newlines();
            if self.at(&TokenKind::Dedent) || self.at_eof() {
                break;
            }
            types.push(self.parse_type_def()?);
        }

        self.expect(&TokenKind::Dedent)?;
        Ok(types)
    }

    /// Parses a single type definition (name + indented fields).
    fn parse_type_def(&mut self) -> Result<TypeDef, IntentError> {
        let (name, _) = self.expect_identifier()?;
        self.expect(&TokenKind::Colon)?;
        self.expect(&TokenKind::Newline)?;
        self.expect(&TokenKind::Indent)?;

        let mut fields = Vec::new();
        while !self.at(&TokenKind::Dedent) && !self.at_eof() {
            self.skip_newlines();
            if self.at(&TokenKind::Dedent) || self.at_eof() {
                break;
            }
            fields.push(self.parse_field()?);
        }

        self.expect(&TokenKind::Dedent)?;
        Ok(TypeDef { name, fields })
    }

    /// Parses a field line: `- Type name`.
    fn parse_field(&mut self) -> Result<Field, IntentError> {
        self.expect(&TokenKind::Dash)?;
        let ty = self.parse_type_ref()?;
        let (name, _) = self.expect_identifier()?;
        self.expect(&TokenKind::Newline)?;
        Ok(Field { name, ty })
    }

    // ---------------------------------------------------------------------------
    // Module Section
    // ---------------------------------------------------------------------------

    /// Parses a `module name:` section with indented capabilities and pipelines.
    fn parse_module(&mut self) -> Result<Module, IntentError> {
        self.expect(&TokenKind::Module)?;
        let (name, _) = self.expect_identifier()?;
        self.expect(&TokenKind::Colon)?;
        self.expect(&TokenKind::Newline)?;
        self.expect(&TokenKind::Indent)?;

        let mut capabilities = Vec::new();
        let mut pipelines = Vec::new();

        while !self.at(&TokenKind::Dedent) && !self.at_eof() {
            self.skip_newlines();
            if self.at(&TokenKind::Dedent) || self.at_eof() {
                break;
            }

            match &self.peek().kind {
                TokenKind::Capability => {
                    capabilities.push(self.parse_capability()?);
                },
                TokenKind::Pipeline => {
                    pipelines.push(self.parse_pipeline()?);
                },
                _ => {
                    return Err(self.unexpected("'capability' or 'pipeline'"));
                },
            }
        }

        self.expect(&TokenKind::Dedent)?;
        Ok(Module {
            name,
            capabilities,
            pipelines,
        })
    }

    // ---------------------------------------------------------------------------
    // Capability
    // ---------------------------------------------------------------------------

    /// Parses a `capability name:` block with input, output, and intent.
    fn parse_capability(&mut self) -> Result<Capability, IntentError> {
        self.expect(&TokenKind::Capability)?;
        let (name, _) = self.expect_identifier()?;
        self.expect(&TokenKind::Colon)?;
        self.expect(&TokenKind::Newline)?;
        self.expect(&TokenKind::Indent)?;

        let mut inputs = Vec::new();
        let mut output = None;
        let mut intent = String::new();
        let mut examples = Vec::new();

        while !self.at(&TokenKind::Dedent) && !self.at_eof() {
            self.skip_newlines();
            if self.at(&TokenKind::Dedent) || self.at_eof() {
                break;
            }

            match &self.peek().kind {
                TokenKind::Input => {
                    self.advance();
                    self.expect(&TokenKind::Colon)?;
                    inputs = self.parse_param_list()?;
                    self.expect(&TokenKind::Newline)?;
                },
                TokenKind::Output => {
                    self.advance();
                    self.expect(&TokenKind::Colon)?;
                    output = Some(self.parse_type_ref()?);
                    self.expect(&TokenKind::Newline)?;
                },
                TokenKind::Intent => {
                    self.advance();
                    self.expect(&TokenKind::Colon)?;
                    intent = self.expect_free_text()?;
                    self.expect(&TokenKind::Newline)?;
                },
                _ if self.at_examples() && examples.is_empty() => {
                    examples = self.parse_examples()?;
                },
                _ => {
                    return Err(self.unexpected("'input', 'output', 'intent', or a single 'examples' block"));
                },
            }
        }

        self.expect(&TokenKind::Dedent)?;
        Ok(Capability {
            examples,
            name,
            inputs,
            intent,
            output,
        })
    }

    /// Parses a comma-separated parameter list (e.g. `Int n, Bool flag`).
    fn parse_param_list(&mut self) -> Result<Vec<Param>, IntentError> {
        let mut params = Vec::new();
        let ty = self.parse_type_ref()?;
        let (name, _) = self.expect_identifier()?;
        params.push(Param { name, ty });

        while self.at(&TokenKind::Comma) {
            self.advance();
            let ty = self.parse_type_ref()?;
            let (name, _) = self.expect_identifier()?;
            params.push(Param { name, ty });
        }

        Ok(params)
    }

    // ---------------------------------------------------------------------------
    // Pipeline
    // ---------------------------------------------------------------------------

    /// Parses a `pipeline name:` block with chained steps.
    fn parse_pipeline(&mut self) -> Result<Pipeline, IntentError> {
        self.expect(&TokenKind::Pipeline)?;
        let (name, _) = self.expect_identifier()?;
        self.expect(&TokenKind::Colon)?;
        self.expect(&TokenKind::Newline)?;
        self.expect(&TokenKind::Indent)?;

        let steps = self.parse_pipeline_steps()?;
        let examples = if self.at_examples() {
            self.parse_examples()?
        } else {
            Vec::new()
        };

        self.expect(&TokenKind::Dedent)?;
        Ok(Pipeline { name, steps, examples })
    }

    /// Parses `step_a(x) -> step_b(y) -> ...` on one or more lines.
    fn parse_pipeline_steps(&mut self) -> Result<Vec<PipelineStep>, IntentError> {
        let mut steps = Vec::new();

        loop {
            self.skip_newlines();
            if self.at(&TokenKind::Dedent) || self.at_eof() {
                break;
            }

            if self.at_examples() {
                if steps.is_empty() {
                    return Err(self.unexpected("a pipeline step before examples"));
                }
                break;
            }
            let step = self.parse_pipeline_step()?;
            steps.push(step);

            if self.at(&TokenKind::Arrow) {
                self.advance();
                self.skip_newlines();
                if !self.at_identifier() || self.at_examples() {
                    return Err(self.unexpected("pipeline step after '->'"));
                }
            } else {
                self.expect(&TokenKind::Newline)?;
            }
        }

        Ok(steps)
    }

    /// Parses a single pipeline step: `name(arg1, arg2)`.
    fn parse_pipeline_step(&mut self) -> Result<PipelineStep, IntentError> {
        let (capability, _) = self.expect_identifier()?;
        self.expect(&TokenKind::OpenParen)?;

        let mut args = Vec::new();
        if !self.at(&TokenKind::CloseParen) {
            let (arg, _) = self.expect_identifier()?;
            args.push(arg);
            while self.at(&TokenKind::Comma) {
                self.advance();
                let (arg, _) = self.expect_identifier()?;
                args.push(arg);
            }
        }

        self.expect(&TokenKind::CloseParen)?;
        Ok(PipelineStep { args, capability })
    }

    // ---------------------------------------------------------------------------
    // Examples
    // ---------------------------------------------------------------------------

    /// Leaves the word "examples" available as a function or binding name.
    fn at_examples(&self) -> bool {
        matches!(&self.peek().kind, TokenKind::Identifier(name) if name == "examples")
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| t.kind == TokenKind::Colon)
    }

    /// Parses one or more indented calls, keeping the marker location for diagnostics.
    fn parse_examples(&mut self) -> Result<Vec<Example>, IntentError> {
        self.advance();
        self.expect(&TokenKind::Colon)?;
        self.expect(&TokenKind::Newline)?;
        self.expect(&TokenKind::Indent)?;
        let mut cases = Vec::new();
        loop {
            let span = self.expect(&TokenKind::Dash)?.span;
            let (name, _) = self.expect_identifier()?;
            self.expect(&TokenKind::OpenParen)?;
            let args = self.parse_literals(&TokenKind::CloseParen, 0)?;
            self.expect(&TokenKind::Arrow)?;
            let expected = self.parse_literal(0)?;
            self.expect(&TokenKind::Newline)?;
            cases.push(Example {
                name,
                args,
                expected,
                span,
            });
            if self.at(&TokenKind::Dedent) {
                self.advance();
                return Ok(cases);
            }
        }
    }

    /// Parses arguments or list elements, including empty sequences.
    fn parse_literals(&mut self, end: &TokenKind, depth: usize) -> Result<Vec<Literal>, IntentError> {
        let mut values = Vec::new();
        if !self.at(end) {
            loop {
                values.push(self.parse_literal(depth)?);
                if !self.at(&TokenKind::Comma) {
                    break;
                }
                self.advance();
            }
        }
        self.expect(end)?;
        Ok(values)
    }

    /// Bounds list nesting before recursing and parses signed integers as a unit.
    fn parse_literal(&mut self, depth: usize) -> Result<Literal, IntentError> {
        if self.at(&TokenKind::OpenBracket) {
            if depth >= 64 {
                return Err(self.unexpected("at most 64 nested lists"));
            }
            self.advance();
            return self
                .parse_literals(&TokenKind::CloseBracket, depth + 1)
                .map(Literal::List);
        }
        let negative = self.at(&TokenKind::Dash);
        if negative {
            self.advance();
        }
        let tok = self.advance();
        match tok.kind {
            TokenKind::StringLiteral(text) if !negative => return Ok(Literal::String(text)),
            TokenKind::Identifier(mut text) => {
                if negative {
                    text.insert(0, '-');
                }
                if let Ok(n) = text.parse::<i64>() {
                    return Ok(Literal::Int(n));
                }
                if let Ok(b) = text.parse::<bool>() {
                    return Ok(Literal::Bool(b));
                }
            },
            _ => {},
        }
        Err(IntentError::Unexpected {
            line: tok.span.line,
            column: tok.span.column,
            expected: "an Int, Bool, quoted String or list literal".into(),
            found: "invalid example literal".into(),
        })
    }

    // ---------------------------------------------------------------------------
    // Type References
    // ---------------------------------------------------------------------------

    /// Parses a type reference like `Int`, `String`, or `List<Int>`.
    fn parse_type_ref(&mut self) -> Result<String, IntentError> {
        let (mut name, _) = self.expect_identifier()?;
        let mut nesting = 0;
        while self.at(&TokenKind::LessThan) {
            self.advance();
            name.push('<');
            name.push_str(&self.expect_identifier()?.0);
            nesting += 1;
        }
        for _ in 0..nesting {
            self.expect(&TokenKind::GreaterThan)?;
            name.push('>');
        }
        Ok(name)
    }

    // ---------------------------------------------------------------------------
    // Token Helpers
    // ---------------------------------------------------------------------------

    /// Returns the current token without consuming it.
    fn peek(&self) -> &Token {
        &self.tokens[self.pos]
    }

    /// Consumes and returns the current token.
    fn advance(&mut self) -> Token {
        let tok = self.tokens[self.pos].clone();
        self.pos += 1;
        tok
    }

    /// Returns `true` if the current token matches the given kind.
    fn at(&self, kind: &TokenKind) -> bool {
        discriminant(&self.peek().kind) == discriminant(kind)
    }

    /// Returns `true` if the current token is [`Eof`].
    ///
    /// [`Eof`]: TokenKind::Eof
    fn at_eof(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Eof)
    }

    /// Returns `true` if the current token is an [`Identifier`].
    ///
    /// [`Identifier`]: TokenKind::Identifier
    fn at_identifier(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Identifier(_))
    }

    /// Skips consecutive newline tokens.
    fn skip_newlines(&mut self) {
        while self.at(&TokenKind::Newline) {
            self.advance();
        }
    }

    /// Consumes the current token if it matches `kind`, or returns an error.
    fn expect(&mut self, kind: &TokenKind) -> Result<Token, IntentError> {
        let tok = self.advance();
        if discriminant(&tok.kind) == discriminant(kind) {
            Ok(tok)
        } else {
            Err(IntentError::Unexpected {
                line: tok.span.line,
                column: tok.span.column,
                expected: kind.describe().to_owned(),
                found: tok.kind.to_string(),
            })
        }
    }

    /// Consumes an identifier token and returns its name and span line.
    fn expect_identifier(&mut self) -> Result<(String, u32), IntentError> {
        let tok = self.advance();
        match tok.kind {
            TokenKind::Identifier(name) => Ok((name, tok.span.line)),
            _ => Err(IntentError::Unexpected {
                line: tok.span.line,
                column: tok.span.column,
                expected: "identifier".to_owned(),
                found: tok.kind.to_string(),
            }),
        }
    }

    /// Consumes any word-like token (identifier or keyword used as a name)
    /// and returns its string value.
    fn expect_any_word(&mut self) -> Result<String, IntentError> {
        let tok = self.advance();
        match tok.kind {
            TokenKind::Identifier(name) => Ok(name),
            TokenKind::Module => Ok("module".to_owned()),
            TokenKind::Crate => Ok("crate".to_owned()),
            TokenKind::Rust => Ok("rust".to_owned()),
            TokenKind::Import => Ok("import".to_owned()),
            TokenKind::Input => Ok("input".to_owned()),
            TokenKind::Output => Ok("output".to_owned()),
            TokenKind::Default => Ok("default".to_owned()),
            TokenKind::New => Ok("new".to_owned()),
            TokenKind::Uses => Ok("uses".to_owned()),
            TokenKind::From => Ok("from".to_owned()),
            _ => Err(IntentError::Unexpected {
                line: tok.span.line,
                column: tok.span.column,
                expected: "identifier".to_owned(),
                found: tok.kind.to_string(),
            }),
        }
    }

    /// Consumes a [`FreeText`] token and returns its contents.
    ///
    /// [`FreeText`]: TokenKind::FreeText
    fn expect_free_text(&mut self) -> Result<String, IntentError> {
        let tok = self.advance();
        match tok.kind {
            TokenKind::FreeText(text) => Ok(text),
            _ => Err(IntentError::Unexpected {
                line: tok.span.line,
                column: tok.span.column,
                expected: "intent phrase".to_owned(),
                found: tok.kind.to_string(),
            }),
        }
    }

    /// Builds an error for the current token.
    fn unexpected(&self, expected: &str) -> IntentError {
        let tok = self.peek();
        IntentError::Unexpected {
            line: tok.span.line,
            column: tok.span.column,
            expected: expected.to_owned(),
            found: tok.kind.to_string(),
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::lex;

    #[test]
    fn examples_round_trip_quoted_scalars_and_nested_lists() {
        let src = r#"module m:
  capability examples:
    input: List<List<String>> groups, Bool enabled, Int n
    output: String
    intent: describe
    examples:
      - examples([[], ["true", "1", "café\n\"\\\t\r\0"]], false, -9223372036854775808) -> "ok"
  pipeline run:
    examples(xs, enabled, n)
    examples:
      - run([], true, 9223372036854775807) -> "empty""#;
        let program = parse_ok(src);
        crate::validator::validate_for_expansion(&program).unwrap();
        let module = &program.modules[0];
        let case = &module.capabilities[0].examples[0];
        assert_eq!(case.span, crate::token::Span { line: 7, column: 7 });
        assert_eq!(case.args[2], Literal::Int(i64::MIN));
        let Literal::List(groups) = &case.args[0] else {
            panic!("expected a list")
        };
        assert_eq!(
            groups[1],
            Literal::List(vec![
                Literal::String("true".into()),
                Literal::String("1".into()),
                Literal::String("café\n\"\\\t\r\0".into())
            ])
        );
        assert_eq!(
            case.to_string(),
            src.lines().nth(6).unwrap().trim_start_matches([' ', '-'])
        );
        assert_eq!(module.pipelines[0].examples[0].args[2], Literal::Int(i64::MAX));
    }

    #[test]
    fn malformed_examples_stop_at_the_invalid_line() {
        for case in [
            "f()",
            "f(1,) -> 2",
            "f([1,]) -> 2",
            "f([1) -> 2",
            "f(9223372036854775808) -> 1",
            "f(-9223372036854775809) -> 1",
            "f(1.2) -> false",
            "f(name) -> 1",
            "f(other()) -> 1",
            r#"f("\q") -> 2"#,
            r#"f("unfinished) -> 1"#,
            "f(1) -> 1 + 1",
            "f(0) ->",
            &format!("f({}) -> 1", "[".repeat(10_000)),
        ] {
            let src = format!("module m:\n  capability f:\n    examples:\n      - {case}");
            let err = lex(&src).and_then(|tokens| parse(&tokens)).unwrap_err();
            assert!(err.to_string().starts_with("4:"), "{case}: {err}");
        }
        let nested = "List<".repeat(10_000);
        parse_err(&format!("module m:\n  capability f:\n    input: {nested}Int xs"));
        for invalid in [
            "pipeline p:\n    examples:\n      - p() -> 1",
            "pipeline p:\n    f(x) ->\n    examples:\n      - p(1) -> 1",
            "pipeline p:\n    f(x) examples:\n      - p(1) -> 1",
            "capability f:\n    examples:\n    intent: identity",
            "capability f:\n    examples:\n      - f() -> 0\n    examples:\n      - f() -> 1",
        ] {
            parse_err(&format!("module m:\n  {invalid}"));
        }
    }

    #[test]
    fn signed_flag_and_environment_defaults() {
        let source = "application demo:\n  args:\n    flag: --offset Int default -1\n  environment:\n    - Int low from LOW default -9223372036854775808\n  intent: demo";
        let program = parse_ok(source);
        let app = &program.applications[0];
        assert_eq!(app.args.flags[0].default.as_deref(), Some("-1"));
        assert_eq!(app.environment[0].default.as_deref(), Some("-9223372036854775808"));
        for invalid in ["Int default -", "Int default -9223372036854775809", "Bool default yes"] {
            let error = parse_err(&source.replace("Int default -1", invalid));
            assert!(matches!(error, IntentError::Unexpected { line: 3, .. }));
        }
    }

    #[test]
    fn preserve_action_prose() {
        let source = "application demo:\n  intent:\n    description: greet\n    properties:\n      - uses printer to print f(x),  \"café!\"\n      - uses printer today!";
        let program = parse_ok(source);
        let properties = &program.applications[0].intent.properties;
        assert_eq!(properties[0].action, "print f(x),  \"café!\"");
        assert_eq!(properties[1].action, "today!");
    }

    #[test]
    fn reject_missing_properties_and_dangling_arrows() {
        assert_eq!(
            parse_err("application demo:\n  intent:\n    description: empty"),
            IntentError::NoProperties
        );
        let prefix = "module demo:\n  pipeline p:\n    f(x) ->";
        for suffix in ["", "\n", "\n  pipeline q:\n    f(y)"] {
            let e = parse_err(&format!("{prefix}{suffix}"));
            assert!(e.to_string().contains("pipeline step"));
        }
        assert_eq!(
            parse_ok(&format!("{prefix}\n    g(y)")).modules[0].pipelines[0]
                .steps
                .len(),
            2
        );
    }

    #[test]
    fn parse_empty_module() {
        let prog = parse_ok(
            "module math:\n  capability f:\n    input: Int n\n    output: Int\n    intent: compute factorial\n",
        );
        assert_eq!(prog.modules.len(), 1, "one module");
        assert_eq!(prog.modules[0].name, "math");
        assert_eq!(prog.modules[0].capabilities.len(), 1, "one capability");
    }

    #[test]
    fn parse_types_section() {
        let prog = parse_ok("types:\n  Pair:\n    - Int first\n    - Int second\n");
        assert_eq!(prog.types.len(), 1, "one type");
        assert_eq!(prog.types[0].name, "Pair");
        assert_eq!(prog.types[0].fields.len(), 2, "two fields");
        assert_eq!(prog.types[0].fields[0].ty, "Int");
        assert_eq!(prog.types[0].fields[0].name, "first");
    }

    #[test]
    fn parse_capability_fields() {
        let prog = parse_ok(
            "module m:\n  capability fib:\n    input: Int n\n    output: Int\n    intent: compute nth fibonacci number\n",
        );
        let cap = &prog.modules[0].capabilities[0];
        assert_eq!(cap.name, "fib");
        assert_eq!(cap.inputs.len(), 1, "one input param");
        assert_eq!(cap.inputs[0].ty, "Int");
        assert_eq!(cap.inputs[0].name, "n");
        assert_eq!(cap.output.as_deref(), Some("Int"));
        assert_eq!(cap.intent, "compute nth fibonacci number");
    }

    #[test]
    fn parse_multiple_inputs() {
        let prog =
            parse_ok("module m:\n  capability g:\n    input: Int a, Int b\n    output: Int\n    intent: compute gcd\n");
        let cap = &prog.modules[0].capabilities[0];
        assert_eq!(cap.inputs.len(), 2, "two input params");
        assert_eq!(cap.inputs[0].name, "a");
        assert_eq!(cap.inputs[1].name, "b");
    }

    #[test]
    fn parse_generic_type() {
        let prog = parse_ok(
            "module m:\n  capability s:\n    input: List<Int> xs\n    output: Int\n    intent: sum all elements\n",
        );
        let cap = &prog.modules[0].capabilities[0];
        assert_eq!(cap.inputs[0].ty, "List<Int>");
    }

    #[test]
    fn parse_pipeline() {
        let prog = parse_ok(
            "module m:\n  capability a:\n    input: Int x\n    output: Int\n    intent: identity\n  pipeline p:\n    a(x) -> a(result)\n",
        );
        assert_eq!(prog.modules[0].pipelines.len(), 1, "one pipeline");
        let pipe = &prog.modules[0].pipelines[0];
        assert_eq!(pipe.name, "p");
        assert_eq!(pipe.steps.len(), 2, "two steps");
        assert_eq!(pipe.steps[0].capability, "a");
        assert_eq!(pipe.steps[0].args, vec!["x"]);
        assert_eq!(pipe.steps[1].capability, "a");
        assert_eq!(pipe.steps[1].args, vec!["result"]);
    }

    #[test]
    fn parse_full_program() {
        let source = "\
types:
  Pair:
    - Int first
    - Int second

module math:
  capability factorial:
    input: Int n
    output: Int
    intent: compute factorial using recursion

  capability fibonacci:
    input: Int n
    output: Int
    intent: compute nth fibonacci number
";
        let prog = parse_ok(source);
        assert_eq!(prog.types.len(), 1, "one type");
        assert_eq!(prog.modules.len(), 1, "one module");
        assert_eq!(prog.modules[0].capabilities.len(), 2, "two capabilities");
    }

    #[test]
    fn parse_module_only() {
        let prog =
            parse_ok("module m:\n  capability f:\n    input: Int n\n    output: Int\n    intent: compute something\n");
        assert!(prog.types.is_empty(), "no types section");
        assert_eq!(prog.modules.len(), 1, "one module");
    }

    #[test]
    fn error_missing_colon() {
        let result = parse_err("module m\n");
        assert!(
            matches!(result, IntentError::Unexpected { .. }),
            "expected Unexpected, got {result:?}"
        );
    }

    #[test]
    fn error_unexpected_top_level() {
        let result = parse_err("capability c:\n");
        assert!(
            matches!(result, IntentError::Unexpected { .. }),
            "expected Unexpected, got {result:?}"
        );
    }

    #[test]
    fn parse_minimal_application() {
        let prog = parse_ok("application hello:\n  intent: print hello world to stdout\n");
        assert_eq!(prog.applications.len(), 1, "one application");
        let app = &prog.applications[0];
        assert_eq!(app.name, "hello");
        assert_eq!(
            app.intent.description, "print hello world to stdout",
            "free-text intent becomes description"
        );
        assert!(app.intent.properties.is_empty(), "no properties in free-text intent");
        assert!(app.args.verb.is_none(), "no verb");
        assert!(app.args.flags.is_empty(), "no flags");
        assert!(app.args.positionals.is_empty(), "no positionals");
        assert!(app.environment.is_empty(), "no env vars");
        assert!(app.capabilities.is_empty(), "no capabilities");
    }

    #[test]
    fn parse_application_with_bool_flag() {
        let source = "\
application wordcount:
  args:
    flag: --verbose
  intent: count words
";
        let prog = parse_ok(source);
        let app = &prog.applications[0];
        assert_eq!(app.args.flags.len(), 1, "one flag");
        assert_eq!(app.args.flags[0].long_name, "verbose");
        assert!(app.args.flags[0].ty.is_none(), "boolean flag has no type");
        assert!(
            app.args.flags[0].default.is_none(),
            "boolean flag has no explicit default"
        );
    }

    #[test]
    fn parse_application_with_typed_flag() {
        let source = "\
application server:
  args:
    flag: --port Int default 8080
  intent: run server
";
        let prog = parse_ok(source);
        let app = &prog.applications[0];
        assert_eq!(app.args.flags.len(), 1, "one flag");
        assert_eq!(app.args.flags[0].long_name, "port");
        assert_eq!(app.args.flags[0].ty.as_deref(), Some("Int"));
        assert_eq!(app.args.flags[0].default.as_deref(), Some("8080"));
    }

    #[test]
    fn parse_application_with_required_flag() {
        let source = "\
application greeter:
  args:
    flag: --name String
  intent: greet by name
";
        let prog = parse_ok(source);
        let app = &prog.applications[0];
        assert_eq!(app.args.flags[0].long_name, "name");
        assert_eq!(app.args.flags[0].ty.as_deref(), Some("String"));
        assert!(app.args.flags[0].default.is_none(), "required flag has no default");
    }

    #[test]
    fn parse_application_with_verb() {
        let source = "\
application tool:
  args:
    verb: action
  intent: dispatch based on action
";
        let prog = parse_ok(source);
        let app = &prog.applications[0];
        assert_eq!(app.args.verb.as_deref(), Some("action"));
    }

    #[test]
    fn parse_application_with_positionals() {
        let source = "\
application convert:
  args:
    positional: file String
    positional: count Int
  intent: process file count times
";
        let prog = parse_ok(source);
        let app = &prog.applications[0];
        assert_eq!(app.args.positionals.len(), 2, "two positionals");
        assert_eq!(app.args.positionals[0].binding, "file");
        assert_eq!(app.args.positionals[0].ty, "String");
        assert_eq!(app.args.positionals[1].binding, "count");
        assert_eq!(app.args.positionals[1].ty, "Int");
    }

    #[test]
    fn parse_application_with_environment() {
        let source = "\
application client:
  environment:
    - String api_key from API_KEY
    - Int timeout from TIMEOUT default 30
  intent: call the API
";
        let prog = parse_ok(source);
        let app = &prog.applications[0];
        assert_eq!(app.environment.len(), 2, "two env vars");
        assert_eq!(app.environment[0].ty, "String");
        assert_eq!(app.environment[0].binding, "api_key");
        assert_eq!(app.environment[0].var_name, "API_KEY");
        assert!(app.environment[0].default.is_none(), "required env var");
        assert_eq!(app.environment[1].ty, "Int");
        assert_eq!(app.environment[1].binding, "timeout");
        assert_eq!(app.environment[1].var_name, "TIMEOUT");
        assert_eq!(app.environment[1].default.as_deref(), Some("30"));
    }

    #[test]
    fn parse_full_application_free_text() {
        let source = "\
application wordcount:
  args:
    flag: --verbose
    positional: file String
  environment:
    - String locale from LANG default en_US
  intent: read the file, count words, print the count
";
        let prog = parse_ok(source);
        let app = &prog.applications[0];
        assert_eq!(app.name, "wordcount");
        assert_eq!(app.args.flags.len(), 1, "one flag");
        assert_eq!(app.args.positionals.len(), 1, "one positional");
        assert_eq!(app.environment.len(), 1, "one env var");
        assert_eq!(app.intent.description, "read the file, count words, print the count");
    }

    #[test]
    fn parse_capabilities_import() {
        let source = "\
application weather:
  capabilities:
    builtins: import
  intent:
    description: fetch weather
    properties:
      - uses builtins to print output
";
        let prog = parse_ok(source);
        let app = &prog.applications[0];
        assert_eq!(app.capabilities.len(), 1, "one capability");
        assert_eq!(app.capabilities[0].name, "builtins");
        assert_eq!(
            app.capabilities[0].kind,
            CapabilityKind::Import { path: None },
            "bare import kind"
        );
    }

    #[test]
    fn parse_capabilities_new_module() {
        let source = "\
application demo:
  capabilities:
    parser: new module
  intent:
    description: parse things
    properties:
      - uses parser to parse input
";
        let prog = parse_ok(source);
        assert_eq!(app_cap_kind(&prog, 0), &CapabilityKind::NewModule);
    }

    #[test]
    fn parse_capabilities_new_crate() {
        let source = "\
application demo:
  capabilities:
    engine: new crate
  intent:
    description: run engine
    properties:
      - uses engine to process data
";
        let prog = parse_ok(source);
        assert_eq!(app_cap_kind(&prog, 0), &CapabilityKind::NewCrate);
    }

    #[test]
    fn parse_capabilities_import_with_path() {
        let source = "\
application demo:
  capabilities:
    utils: import lib/utils.synapse
  intent:
    description: use utils
    properties:
      - uses utils to help
";
        let prog = parse_ok(source);
        assert_eq!(
            app_cap_kind(&prog, 0),
            &CapabilityKind::Import {
                path: Some("lib/utils.synapse".to_owned())
            }
        );
    }

    #[test]
    fn parse_capabilities_import_rust_crate_version() {
        let source = "\
application demo:
  capabilities:
    serde_json: import rust crate 1.0.140
  intent:
    description: parse json
    properties:
      - uses serde_json to deserialize
";
        let prog = parse_ok(source);
        assert_eq!(
            app_cap_kind(&prog, 0),
            &CapabilityKind::ImportRustCrate {
                spec: RustCrateSpec {
                    name: "serde_json".to_owned(),
                    version: Some("1.0.140".to_owned()),
                    path: None,
                    git: None,
                }
            }
        );
    }

    #[test]
    fn parse_capabilities_import_rust_crate_path() {
        let source = "\
application demo:
  capabilities:
    mylib: import rust crate path ../mylib
  intent:
    description: use mylib
    properties:
      - uses mylib to do stuff
";
        let prog = parse_ok(source);
        assert_eq!(
            app_cap_kind(&prog, 0),
            &CapabilityKind::ImportRustCrate {
                spec: RustCrateSpec {
                    name: "mylib".to_owned(),
                    version: None,
                    path: Some("../mylib".to_owned()),
                    git: None,
                }
            }
        );
    }

    #[test]
    fn parse_structured_intent() {
        let source = "\
application weather:
  capabilities:
    builtins: import
    http: import
  intent:
    description: fetch weather for a city and print it
    properties:
      - uses builtins to print output to stdout
      - uses http to fetch data from wttr.in
";
        let prog = parse_ok(source);
        let app = &prog.applications[0];
        assert_eq!(app.intent.description, "fetch weather for a city and print it");
        assert_eq!(app.intent.properties.len(), 2, "two properties");
        assert_eq!(app.intent.properties[0].capability, "builtins");
        assert_eq!(app.intent.properties[0].action, "print output to stdout");
        assert_eq!(app.intent.properties[1].capability, "http");
        assert_eq!(app.intent.properties[1].action, "fetch data from wttr.in");
    }

    #[test]
    fn parse_full_application_with_capabilities() {
        let source = "\
application weather:
  args:
    positional: city String
  capabilities:
    builtins: import
  intent:
    description: fetch weather and print it
    properties:
      - uses builtins to fetch weather data via http_get
      - uses builtins to build the URL via concat
      - uses builtins to print the result
";
        let prog = parse_ok(source);
        let app = &prog.applications[0];
        assert_eq!(app.name, "weather");
        assert_eq!(app.args.positionals.len(), 1, "one positional");
        assert_eq!(app.capabilities.len(), 1, "one capability");
        assert_eq!(app.intent.description, "fetch weather and print it");
        assert_eq!(app.intent.properties.len(), 3, "three properties");
    }

    #[test]
    fn parse_multiple_capability_kinds() {
        let source = "\
application demo:
  capabilities:
    builtins: import
    parser: new module
    engine: new crate
    utils: import lib/utils.synapse
    serde_json: import rust crate 1.0.140
  intent:
    description: do everything
    properties:
      - uses builtins to print
      - uses parser to parse
      - uses engine to run
      - uses utils to help
      - uses serde_json to serialize
";
        let prog = parse_ok(source);
        let app = &prog.applications[0];
        assert_eq!(app.capabilities.len(), 5, "five capabilities");
        assert_eq!(app.intent.properties.len(), 5, "five properties");
    }

    // ---------------------------------------------------------------------------
    // Test Utilities
    // ---------------------------------------------------------------------------

    /// Lexes and parses source, panicking on error.
    fn parse_ok(source: &str) -> IntentProgram {
        let tokens = lex(source).unwrap();
        parse(&tokens).unwrap()
    }

    /// Lexes and parses source, returning the error.
    fn parse_err(source: &str) -> IntentError {
        let tokens = lex(source).unwrap();
        parse(&tokens).unwrap_err()
    }

    /// Returns the capability kind for the nth capability in the first application.
    fn app_cap_kind(prog: &IntentProgram, n: usize) -> &CapabilityKind {
        &prog.applications[0].capabilities[n].kind
    }
}
