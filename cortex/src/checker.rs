use std::collections::{HashMap, VecDeque};

use crate::{
    ast::{self, BinOp, Import, Pattern, Type},
    error::TypeError,
    module::ModuleMap,
    token::Span,
    typed_ast::{
        TypedDeclaration, TypedExpr, TypedExprKind, TypedFunction, TypedMatchArm, TypedParam, TypedProgram,
        TypedStatement, TypedValueDecl,
    },
};

/// Type-checks a parsed [`Program`] and returns a [`TypedProgram`].
///
/// # Errors
///
/// Returns [`TypeError`] if any expression has an incompatible type.
///
/// ```
/// # use cortex::{lexer::lex, parser::parse, checker::check};
/// let tokens = lex("function f() -> Int\n  returns 42\n").unwrap();
/// let ast = parse(&tokens).unwrap();
/// let typed = check(&ast).unwrap();
/// assert_eq!(typed.declarations.len(), 1);
/// ```
///
/// List elements must agree at every nesting level. Empty lists can take
/// their element type from a later use or another match arm.
///
/// ```
/// # use cortex::compile_check;
/// let src = "function f() -> List<List<Bool>>\n  value xs = Nil\n  returns Cons(xs, Nil)";
/// assert!(compile_check(src).is_ok());
/// assert!(compile_check("value xs = Cons(1, Cons(true, Nil))").is_err());
/// assert!(compile_check("function main(List<Int> xs) -> List<Int>\n  returns xs").is_err());
/// ```
///
/// Match arms must cover all inputs and bind distinct names.
///
/// ```
/// # use cortex::compile_check;
/// let src = "value n = match true\n  when false -> 0\n  when true -> 1";
/// assert!(compile_check(src).is_ok());
/// assert!(compile_check(&src.replace("when true", "when 1")).is_err());
/// assert!(compile_check("value n = match true\n  when false -> 0").is_err());
/// assert!(compile_check("function f(Int x, Int x) -> Int\n  returns x").is_err());
/// ```
///
/// Only the built-in functions are visible through `builtins`.
///
/// ```
/// # use cortex::compile_check;
/// let src = "function local() -> Int\n  returns 1\nvalue x = builtins.local()";
/// assert!(compile_check(src).is_err());
/// assert!(compile_check(&format!("import builtins\n{src}")).is_err());
/// assert!(compile_check("import builtins\nvalue x = builtins.print(\"ok\")").is_ok());
/// ```
///
/// [`Program`]: crate::ast::Program
/// [`TypedProgram`]: crate::typed_ast::TypedProgram
/// [`TypeError`]: crate::error::TypeError
pub fn check(program: &ast::Program) -> Result<TypedProgram, TypeError> {
    check_with_modules(program, &HashMap::new())
}

/// Type-checks a program with knowledge of external module APIs.
///
/// Qualified calls (`module.function(args)`) are resolved against the
/// provided [`ModuleMap`]. Modules referenced by `import` statements
/// must appear in the map or an error is returned.
///
/// # Errors
///
/// Returns [`TypeError`] if type-checking fails, including
/// [`UnknownModule`], [`UnknownModuleFunction`], or
/// [`ModuleVisibility`] for invalid cross-module references.
///
/// ```
/// # use std::collections::HashMap;
/// # use cortex::{lexer::lex, parser::parse, checker::check_with_modules};
/// # use cortex::module::{ModuleApi, FunctionSig};
/// # use cortex::ast::Type;
/// let mut modules = HashMap::new();
/// modules.insert(
///     "math".to_owned(),
///     ModuleApi {
///         name: "math".to_owned(),
///         values: vec![],
///         functions: vec![FunctionSig {
///             name: "add".to_owned(),
///             params: vec![("a".to_owned(), Type::Int), ("b".to_owned(), Type::Int)],
///             return_type: Type::Int,
///         }],
///     },
/// );
/// let src = "import math\nfunction f() -> Int\n  returns math.add(1, 2)\n";
/// let tokens = lex(src).unwrap();
/// let ast = parse(&tokens).unwrap();
/// let typed = check_with_modules(&ast, &modules).unwrap();
/// assert_eq!(typed.declarations.len(), 1);
/// let unimported = parse(&lex("value n = math.add(1, 2)").unwrap()).unwrap();
/// assert!(check_with_modules(&unimported, &modules).is_err());
/// ```
///
/// [`ModuleMap`]: crate::module::ModuleMap
/// [`UnknownModule`]: crate::error::TypeError::UnknownModule
/// [`UnknownModuleFunction`]: crate::error::TypeError::UnknownModuleFunction
/// [`ModuleVisibility`]: crate::error::TypeError::ModuleVisibility
pub fn check_with_modules(program: &ast::Program, modules: &ModuleMap) -> Result<TypedProgram, TypeError> {
    Checker::new(program, modules)?.check_program(program)
}

/// Synapse types have a scalar base and zero or more list layers.
/// The base of an empty list stays open until a use constrains it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Inferred {
    /// Number of enclosing list constructors.
    depth: usize,
    /// Element type, possibly awaiting a constraint.
    base: Base,
}

/// The innermost type of an inferred expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Base {
    /// Integer.
    Int,
    /// Boolean.
    Bool,
    /// String.
    Str,
    /// Index into the current program's type substitutions.
    Variable(usize),
}

impl Inferred {
    /// Creates the type of a list with this element type.
    fn list(mut self) -> Self {
        self.depth += 1;
        self
    }
}

impl From<&Type> for Inferred {
    fn from(ty: &Type) -> Self {
        let base = match ty {
            Type::Int => Base::Int,
            Type::Bool => Base::Bool,
            Type::Str => Base::Str,
            Type::List(elem) => return Self::from(elem.as_ref()).list(),
        };
        Self { depth: 0, base }
    }
}

/// Constraints from uses of `Nil`, including through values and nested patterns.
#[derive(Default)]
struct Inference {
    /// A variable can resolve to a whole type, including additional list layers.
    bindings: Vec<Option<Inferred>>,
}

impl Inference {
    /// Creates an independent unknown type for a new element.
    fn fresh(&mut self) -> Inferred {
        let base = Base::Variable(self.bindings.len());
        self.bindings.push(None);
        Inferred { depth: 0, base }
    }

    /// Follows variable bindings and shortens chains for subsequent lookups.
    fn resolve(&mut self, mut ty: Inferred) -> Inferred {
        let mut current = ty;
        while let Base::Variable(index) = ty.base {
            let Some(bound) = self.bindings[index] else { break };
            ty.depth += bound.depth;
            ty.base = bound.base;
        }
        while let Base::Variable(index) = current.base {
            let Some(bound) = self.bindings[index] else { break };
            if bound.base == ty.base {
                break;
            }
            self.bindings[index] = Some(Inferred {
                depth: ty.depth - current.depth,
                base: ty.base,
            });
            current.depth += bound.depth;
            current.base = bound.base;
        }
        ty
    }

    /// Defaults only genuinely unconstrained elements to `Int`.
    fn concrete(&mut self, ty: Inferred) -> Type {
        let resolved = self.resolve(ty);
        let mut ty = match resolved.base {
            Base::Int | Base::Variable(_) => Type::Int,
            Base::Bool => Type::Bool,
            Base::Str => Type::Str,
        };
        for _ in 0..resolved.depth {
            ty = Type::List(Box::new(ty));
        }
        ty
    }

    /// Unifies two types. Cancel common list layers before binding an
    /// unknown element, and reject a variable containing itself.
    fn unify(&mut self, actual: Inferred, expected: Inferred, span: Span) -> Result<(), TypeError> {
        let actual = self.resolve(actual);
        let expected = self.resolve(expected);
        if actual == expected {
            return Ok(());
        }
        for (var, other) in [(actual, expected), (expected, actual)] {
            if let Base::Variable(id) = var.base {
                if var.base != other.base && var.depth <= other.depth {
                    self.bindings[id] = Some(Inferred {
                        base: other.base,
                        depth: other.depth - var.depth,
                    });
                    return Ok(());
                }
            }
        }
        Err(TypeError::Mismatch {
            span,
            expected: self.concrete(expected),
            found: self.concrete(actual),
        })
    }
}

/// Builtin signatures are independent of the user's function declarations.
fn builtin(name: &str) -> Option<(&'static [Type], Type)> {
    match name {
        "print" => Some((&[Type::Str], Type::Int)),
        "http_get" => Some((&[Type::Str], Type::Str)),
        "concat" => Some((&[Type::Str, Type::Str], Type::Str)),
        _ => None,
    }
}

/// Type checker for a single source module.
struct Checker<'a> {
    /// Local declarations registered before checking function bodies.
    functions: HashMap<&'a str, &'a ast::Function>,
    /// Nested variable scopes, starting with the top-level values.
    scopes: Vec<HashMap<&'a str, Inferred>>,
    /// Public APIs supplied by the caller.
    modules: &'a ModuleMap,
    /// Imports constrain which available APIs can be used.
    imports: &'a [Import],
    /// Element types inferred across the entire program.
    inference: Inference,
    /// Expression types in postorder, consumed once during annotation.
    annotations: VecDeque<Inferred>,
}

impl<'a> Checker<'a> {
    /// Validates imports and registers local signatures before checking bodies.
    fn new(program: &'a ast::Program, modules: &'a ModuleMap) -> Result<Self, TypeError> {
        for (index, import) in program.imports.iter().enumerate() {
            if let Import::SynapseModule(name) = import {
                if !modules.contains_key(name) {
                    return Err(TypeError::UnknownModule {
                        span: program.import_spans.get(index).copied().unwrap_or(Span {
                            line: 1,
                            column: 1,
                            length: 0,
                        }),
                        name: name.clone(),
                    });
                }
            }
        }
        let has_builtins = program.imports.contains(&Import::Builtins);
        let mut functions = HashMap::new();
        for decl in &program.declarations {
            if let ast::Declaration::Function(f) = decl {
                if (has_builtins && builtin(&f.name).is_some()) || functions.insert(f.name.as_str(), f).is_some() {
                    return Err(TypeError::DuplicateFn {
                        span: f.span,
                        name: f.name.clone(),
                    });
                }
            }
        }
        Ok(Self {
            functions,
            scopes: vec![HashMap::new()],
            modules,
            imports: &program.imports,
            inference: Inference::default(),
            annotations: VecDeque::new(),
        })
    }

    /// Collects constraints before annotating so a later use can resolve an
    /// earlier empty list binding, even when the binding is at module scope.
    fn check_program(mut self, program: &'a ast::Program) -> Result<TypedProgram, TypeError> {
        for decl in &program.declarations {
            match decl {
                ast::Declaration::Function(f) => self.check_function(f)?,
                ast::Declaration::Value(v) => {
                    let ty = self.check_expr(&v.value)?;
                    self.bind(&v.name, ty, v.span)?;
                },
            }
        }
        let declarations = program
            .declarations
            .iter()
            .map(|decl| self.annotate_declaration(decl))
            .collect();
        debug_assert!(self.annotations.is_empty());
        Ok(TypedProgram {
            declarations,
            imports: program.imports.clone(),
        })
    }

    /// Binds a unique name in a parameter list, pattern or module.
    fn bind(&mut self, name: &'a str, ty: Inferred, span: Span) -> Result<(), TypeError> {
        if name != "_" && self.scopes.last_mut().unwrap().insert(name, ty).is_some() {
            return Err(TypeError::DuplicateBinding {
                name: name.to_owned(),
                span,
            });
        }
        Ok(())
    }

    /// Checks parameters, body bindings and return expressions.
    fn check_function(&mut self, func: &'a ast::Function) -> Result<(), TypeError> {
        self.scopes.push(HashMap::new());
        for param in &func.params {
            if func.name == "main" && matches!(param.ty, Type::List(_)) {
                return Err(TypeError::UnsupportedMainParam {
                    span: param.span,
                    found: param.ty.clone(),
                });
            }
            self.bind(&param.name, Inferred::from(&param.ty), param.span)?;
        }
        for stmt in &func.body {
            match stmt {
                ast::Statement::Value(v) => {
                    let ty = self.check_expr(&v.value)?;
                    if v.name != "_" {
                        self.scopes.last_mut().unwrap().insert(&v.name, ty);
                    }
                },
                ast::Statement::Returns(expr) => {
                    let ty = self.check_expr(expr)?;
                    self.inference
                        .unify(ty, Inferred::from(&func.return_type), expr.span())?;
                },
            }
        }
        self.scopes.pop();
        if !matches!(func.body.last(), Some(ast::Statement::Returns(_))) {
            return Err(TypeError::MissingReturn { span: func.span });
        }
        Ok(())
    }

    /// Checks the children in source order before recording this node's type.
    fn check_expr(&mut self, expr: &'a ast::Expression) -> Result<Inferred, TypeError> {
        use ast::Expression;
        let ty = match expr {
            Expression::IntLit(..) => Inferred::from(&Type::Int),
            Expression::BoolLit(..) => Inferred::from(&Type::Bool),
            Expression::StringLit(..) => Inferred::from(&Type::Str),
            Expression::Identifier(name, span) => self
                .scopes
                .iter()
                .rev()
                .find_map(|scope| scope.get(name.as_str()).copied())
                .ok_or_else(|| TypeError::UndefinedVar {
                    span: *span,
                    name: name.clone(),
                })?,
            Expression::BinaryOp(left, op, right, span) => {
                let lhs = self.check_expr(left)?;
                let rhs = self.check_expr(right)?;
                let int = Inferred::from(&Type::Int);
                let bool_ty = Inferred::from(&Type::Bool);
                match op {
                    BinOp::Eq | BinOp::Ne => {
                        self.inference.unify(rhs, lhs, *span)?;
                        bool_ty
                    },
                    BinOp::And | BinOp::Or => {
                        self.inference.unify(lhs, bool_ty, left.span())?;
                        self.inference.unify(rhs, bool_ty, right.span())?;
                        bool_ty
                    },
                    BinOp::Add
                    | BinOp::Sub
                    | BinOp::Mul
                    | BinOp::Div
                    | BinOp::Mod
                    | BinOp::Lt
                    | BinOp::Gt
                    | BinOp::Le
                    | BinOp::Ge => {
                        self.inference.unify(lhs, int, left.span())?;
                        self.inference.unify(rhs, int, right.span())?;
                        if matches!(op, BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge) {
                            bool_ty
                        } else {
                            int
                        }
                    },
                }
            },
            Expression::Call(name, args, span) => self.check_call(None, name, args, *span)?,
            Expression::QualifiedCall(module, name, args, span) => self.check_call(Some(module), name, args, *span)?,
            Expression::QualifiedIdentifier(module, name, span) => {
                let api = self.imported_module(module, *span)?;
                let (_, ty) = api
                    .values
                    .iter()
                    .find(|(id, _)| id == name)
                    .ok_or_else(|| TypeError::UndefinedVar {
                        span: *span,
                        name: format!("{module}.{name}"),
                    })?;
                Inferred::from(ty)
            },
            Expression::Match(scrutinee, arms, span) => {
                let input = self.check_expr(scrutinee)?;
                let mut result = None;
                for arm in arms {
                    self.scopes.push(HashMap::new());
                    self.bind_pattern(&arm.pattern, input)?;
                    let ty = self.check_expr(&arm.body)?;
                    self.scopes.pop();
                    if let Some(expected) = result {
                        self.inference.unify(ty, expected, arm.body.span())?;
                    } else {
                        result = Some(ty);
                    }
                }
                if !exhaustive(arms) {
                    return Err(TypeError::NonExhaustiveMatch { span: *span });
                }
                result.ok_or(TypeError::NonExhaustiveMatch { span: *span })?
            },
            Expression::Cons(head, tail, _) => {
                let list = self.check_expr(head)?.list();
                let actual = self.check_expr(tail)?;
                self.inference.unify(actual, list, tail.span())?;
                list
            },
            Expression::Nil(_) => self.inference.fresh().list(),
        };
        self.annotations.push_back(ty);
        Ok(ty)
    }

    /// Resolves only modules explicitly imported by this program.
    fn imported_module(&self, name: &str, span: Span) -> Result<&'a crate::module::ModuleApi, TypeError> {
        let declared = self
            .imports
            .iter()
            .any(|i| matches!(i, Import::SynapseModule(n) if n == name));
        self.modules
            .get(name)
            .filter(|_| declared)
            .ok_or_else(|| TypeError::UnknownModule {
                span,
                name: name.to_owned(),
            })
    }

    /// Resolves a call without cloning a module API or its parameters.
    fn check_call(
        &mut self,
        module: Option<&str>,
        name: &str,
        args: &'a [ast::Expression],
        span: Span,
    ) -> Result<Inferred, TypeError> {
        let missing = |module: &str| TypeError::UnknownModuleFunction {
            span,
            module: module.to_owned(),
            function: name.to_owned(),
        };
        if let Some(module) = module {
            if module != "builtins" {
                let api = self.imported_module(module, span)?;
                let sig = api
                    .functions
                    .iter()
                    .find(|f| f.name == name)
                    .ok_or_else(|| missing(module))?;
                self.check_args(Some(module), name, args, sig.params.iter().map(|(_, ty)| ty), span)?;
                return Ok(Inferred::from(&sig.return_type));
            }
            if !self.imports.contains(&Import::Builtins) {
                return Err(TypeError::UnknownModule {
                    name: module.to_owned(),
                    span,
                });
            }
        } else if let Some(&func) = self.functions.get(name) {
            self.check_args(None, name, args, func.params.iter().map(|p| &p.ty), span)?;
            return Ok(Inferred::from(&func.return_type));
        }
        if self.imports.contains(&Import::Builtins) {
            if let Some((params, result)) = builtin(name) {
                self.check_args(module, name, args, params.iter(), span)?;
                return Ok(Inferred::from(&result));
            }
        }
        Err(module.map_or_else(
            || TypeError::UndefinedFn {
                span,
                name: name.to_owned(),
            },
            missing,
        ))
    }

    /// Checks arguments in declaration order, including each list element type.
    fn check_args<'b>(
        &mut self,
        module: Option<&str>,
        name: &str,
        args: &'a [ast::Expression],
        params: impl ExactSizeIterator<Item = &'b Type>,
        span: Span,
    ) -> Result<(), TypeError> {
        if args.len() != params.len() {
            return Err(TypeError::ArgCount {
                span,
                name: module.map_or_else(|| name.to_owned(), |module| format!("{module}.{name}")),
                expected: params.len(),
                found: args.len(),
            });
        }
        for (arg, param) in args.iter().zip(params) {
            let actual = self.check_expr(arg)?;
            self.inference.unify(actual, Inferred::from(param), arg.span())?;
        }
        Ok(())
    }

    /// Checks nested destructuring and introduces only the current arm's bindings.
    fn bind_pattern(&mut self, pattern: &'a Pattern, ty: Inferred) -> Result<(), TypeError> {
        match pattern {
            Pattern::Identifier(name, span) => self.bind(name, ty, *span),
            Pattern::Wildcard(_) => Ok(()),
            Pattern::IntLit(_, span) => self.inference.unify(Inferred::from(&Type::Int), ty, *span),
            Pattern::BoolLit(_, span) => self.inference.unify(Inferred::from(&Type::Bool), ty, *span),
            Pattern::StringLit(_, span) => self.inference.unify(Inferred::from(&Type::Str), ty, *span),
            Pattern::Cons(_, _, span) | Pattern::Nil(span) => {
                let elem = self.inference.fresh();
                self.inference.unify(elem.list(), ty, *span)?;
                if let Pattern::Cons(head, tail, _) = pattern {
                    self.bind_pattern(head, elem)?;
                    self.bind_pattern(tail, ty)?;
                }
                Ok(())
            },
        }
    }

    /// Attaches resolved types to a declaration after all constraints are known.
    fn annotate_declaration(&mut self, decl: &ast::Declaration) -> TypedDeclaration {
        match decl {
            ast::Declaration::Value(v) => TypedDeclaration::Value(self.annotate_value(v)),
            ast::Declaration::Function(f) => TypedDeclaration::Function(TypedFunction {
                name: f.name.clone(),
                is_public: f.is_public,
                params: f
                    .params
                    .iter()
                    .map(|p| TypedParam {
                        name: p.name.clone(),
                        span: p.span,
                        ty: p.ty.clone(),
                    })
                    .collect(),
                return_type: f.return_type.clone(),
                body: f
                    .body
                    .iter()
                    .map(|stmt| match stmt {
                        ast::Statement::Value(v) => TypedStatement::Value(self.annotate_value(v)),
                        ast::Statement::Returns(expr) => TypedStatement::Returns(self.annotate_expr(expr)),
                    })
                    .collect(),
                span: f.span,
            }),
        }
    }

    /// Gives the value and its initializer the same resolved type.
    fn annotate_value(&mut self, v: &ast::ValueDecl) -> TypedValueDecl {
        let value = self.annotate_expr(&v.value);
        TypedValueDecl {
            name: v.name.clone(),
            is_public: v.is_public,
            span: v.span,
            ty: value.ty.clone(),
            value,
        }
    }

    /// Traverses expressions in the same postorder as `check_expr`.
    fn annotate_expr(&mut self, expr: &ast::Expression) -> TypedExpr {
        use ast::Expression;
        let kind = match expr {
            Expression::IntLit(v, _) => TypedExprKind::IntLit(*v),
            Expression::BoolLit(v, _) => TypedExprKind::BoolLit(*v),
            Expression::StringLit(v, _) => TypedExprKind::StringLit(v.clone()),
            Expression::Identifier(name, _) => TypedExprKind::Identifier(name.clone()),
            Expression::BinaryOp(l, op, r, _) => {
                TypedExprKind::BinaryOp(Box::new(self.annotate_expr(l)), *op, Box::new(self.annotate_expr(r)))
            },
            Expression::Call(name, args, _) => {
                TypedExprKind::Call(name.clone(), args.iter().map(|a| self.annotate_expr(a)).collect())
            },
            Expression::QualifiedCall(module, name, args, _) => TypedExprKind::QualifiedCall(
                module.clone(),
                name.clone(),
                args.iter().map(|a| self.annotate_expr(a)).collect(),
            ),
            Expression::QualifiedIdentifier(module, name, _) => {
                TypedExprKind::QualifiedIdentifier(module.clone(), name.clone())
            },
            Expression::Match(scrutinee, arms, _) => TypedExprKind::Match(
                Box::new(self.annotate_expr(scrutinee)),
                arms.iter()
                    .map(|arm| TypedMatchArm {
                        body: self.annotate_expr(&arm.body),
                        pattern: arm.pattern.clone(),
                        span: arm.span,
                    })
                    .collect(),
            ),
            Expression::Cons(head, tail, _) => {
                TypedExprKind::Cons(Box::new(self.annotate_expr(head)), Box::new(self.annotate_expr(tail)))
            },
            Expression::Nil(_) => TypedExprKind::Nil,
        };
        let ty = self
            .inference
            .concrete(self.annotations.pop_front().expect("one annotation per expression"));
        TypedExpr {
            kind,
            ty,
            span: expr.span(),
        }
    }
}

/// Determines whether every value has a matching arm. Only Bool and List
/// have finite sets of constructors. Other types need an unrestricted arm.
fn exhaustive(arms: &[ast::MatchArm]) -> bool {
    if arms.iter().any(|arm| unrestricted(&arm.pattern)) {
        return true;
    }
    covers(&arms.iter().map(|arm| vec![&arm.pattern]).collect::<Vec<_>>())
}

/// Matches any value of the scrutinee type.
fn unrestricted(pattern: &Pattern) -> bool {
    matches!(pattern, Pattern::Wildcard(_) | Pattern::Identifier(..))
}

/// Checks one column of a pattern matrix, maintaining correlations between
/// list heads and tails. A Cons expands into two columns, while Nil and
/// boolean literals consume the column. An unrestricted row covers both.
fn covers(rows: &[Vec<&Pattern>]) -> bool {
    if rows.is_empty() {
        return false;
    }
    if rows.iter().any(|row| row.iter().all(|p| unrestricted(p))) {
        return true;
    }

    let mut defaults = Vec::new();
    let mut first = Vec::new();
    let mut second = Vec::new();
    let mut lists = false;
    for row in rows {
        let (pattern, rest) = row.split_last().unwrap();
        match pattern {
            Pattern::Identifier(..) | Pattern::Wildcard(_) => defaults.push(rest.to_vec()),
            Pattern::Nil(_) | Pattern::BoolLit(false, _) => first.push(rest.to_vec()),
            Pattern::BoolLit(true, _) => second.push(rest.to_vec()),
            Pattern::Cons(head, tail, _) => {
                lists = true;
                let mut parts = rest.to_vec();
                parts.push(tail);
                parts.push(head);
                second.push(parts);
            },
            Pattern::StringLit(..) | Pattern::IntLit(..) => {},
        }
    }

    // When any constructor is absent, defaults alone must cover its inputs.
    if first.is_empty() || second.is_empty() {
        return covers(&defaults);
    }
    // If the unrestricted rows cover the remaining columns, specializing
    // them again for both constructors would repeat the same proof.
    if !defaults.is_empty() && covers(&defaults) {
        return true;
    }
    first.extend_from_slice(&defaults);
    if !covers(&first) {
        return false;
    }
    if lists {
        let wildcard = &Pattern::Wildcard(Span {
            line: 0,
            column: 0,
            length: 0,
        });
        for row in &mut defaults {
            row.extend([wildcard, wildcard]);
        }
    }
    second.extend(defaults);
    covers(&second)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::ModuleApi;

    #[test]
    fn well_typed_factorial() {
        let source = "function factorial(Int n) -> Int\n  returns match n\n    when 0 -> 1\n    otherwise -> n * factorial(n - 1)\n";
        check_ok(source);
    }

    #[test]
    fn well_typed_fibonacci() {
        let source = "function fib(Int n) -> Int\n  returns match n\n    when 0 -> 0\n    when 1 -> 1\n    otherwise -> fib(n - 1) + fib(n - 2)\n";
        check_ok(source);
    }

    #[test]
    fn value_binding_type() {
        check_ok("function f() -> Int\n  value x = 42\n  returns x\n");
    }

    #[test]
    fn list_cons_type() {
        check_ok("function f() -> List<Int>\n  returns Cons(1, Cons(2, Nil))\n");
    }

    #[test]
    fn rejects_inconsistent_list_elements_and_recursive_types() {
        for src in [
            "value x = Cons(1, Cons(true, Nil))",
            "function f() -> List<Int>\n  returns Cons(false, Nil)",
            "function f(List<Bool> bs) -> Bool\n  returns bs == Cons(1, Nil)",
            "function f(List<Int> xs) -> Int\n  returns 0\nvalue x = f(Cons(true, Nil))",
            "value x = match true\n  when true -> Cons(1, Nil)\n  otherwise -> Cons(false, Nil)",
            "value xs = Nil\nvalue ys = Cons(xs, xs)",
            "value xs = Nil\nvalue a = Cons(true, xs)\nvalue b = Cons(1, xs)",
        ] {
            assert!(matches!(check_err(src), TypeError::Mismatch { .. }), "{src}");
        }
    }

    #[test]
    fn infers_nested_empty_lists_from_uses_and_siblings() {
        let typed = check_ok("value xs = Nil\nvalue ys = Cons(xs, Cons(Cons(true, Nil), Nil))");
        let [TypedDeclaration::Value(xs), TypedDeclaration::Value(ys)] = typed.declarations.as_slice() else {
            panic!("expected two values");
        };
        assert_eq!(xs.ty, Type::List(Box::new(Type::Bool)));
        assert_eq!(ys.ty, Type::List(Box::new(xs.ty.clone())));
        let TypedExprKind::Cons(head, tail) = &ys.value.kind else {
            panic!("expected Cons")
        };
        assert_eq!(head.ty, xs.ty);
        assert_eq!(tail.ty, ys.ty);
        check_ok("function f() -> List<List<Bool>>\n  returns Cons(Nil, Cons(Cons(true, Nil), Nil))");
        check_ok("value xs = match true\n  when false -> Nil\n  otherwise -> Cons(\"x\", Nil)\nvalue eq = Nil == xs");
    }

    #[test]
    fn resolves_aliased_empty_lists_and_retains_their_depth() {
        let typed = check_ok(
            "value a = Nil\nvalue b = Nil\nvalue c = Nil\nvalue d = a == b\nvalue e = b == c\nfunction f() -> List<List<String>>\n  returns a",
        );
        let list = Type::List(Box::new(Type::List(Box::new(Type::Str))));
        for decl in &typed.declarations[..3] {
            let TypedDeclaration::Value(v) = decl else {
                panic!("expected a value")
            };
            assert_eq!(v.ty, list);
        }
    }

    #[test]
    fn rejects_incompatible_patterns_at_their_source_location() {
        for (ty, pattern) in [
            ("Bool", "1"),
            ("Int", "true"),
            ("Int", "\"x\""),
            ("Int", "Nil"),
            ("String", "Cons(_, _)"),
            ("List<Int>", "Cons(false, _)"),
            ("List<Int>", "Cons(1, 2)"),
            ("List<List<Bool>>", "Cons(Cons(0, _), _)"),
        ] {
            let src =
                format!("function f({ty} x) -> Int\n  returns match x\n    when {pattern} -> 1\n    otherwise -> 0");
            assert!(
                matches!(
                    check_err(&src),
                    TypeError::Mismatch {
                        span: Span { line: 3, .. },
                        ..
                    }
                ),
                "{src}"
            );
        }
    }

    #[test]
    fn exhaustiveness_checks_boolean_and_nested_list_combinations() {
        let complete = "value x = match true\n  when true -> 1\n  when false -> 0";
        check_ok(complete);
        let src = "function f(List<Bool> xs) -> Int\n  returns match xs\n    when Nil -> 0\n    when Cons(true, Nil) -> 1\n    when Cons(false, Nil) -> 2\n    when Cons(_, Cons(_, _)) -> 3";
        check_ok(src);
        let partial = src.replace("    when Cons(false, Nil) -> 2\n", "");
        for case in [
            "value x = match true\n  when true -> 1",
            "value x = match 1\n  when 1 -> 0",
            "value x = match Nil\n  when Nil -> 1",
            &partial,
        ] {
            assert!(
                matches!(check_err(case), TypeError::NonExhaustiveMatch { .. }),
                "{case}"
            );
        }
    }

    #[test]
    fn overlapping_patterns_can_be_covered_by_their_unrestricted_rows() {
        let mut source = "function f(List<Bool> xs) -> Int\n  returns match xs\n".to_owned();
        for index in 0..=14 {
            let prefix = "Cons(_, ".repeat(index);
            let end = ")".repeat(index);
            source.push_str(&format!("    when {prefix}Nil{end} -> 0\n"));
            if index == 14 {
                break;
            }
            for value in ["false", "true"] {
                let tail = "Cons(_, ".repeat(13 - index);
                source.push_str(&format!(
                    "    when {prefix}Cons({value}, {tail}Cons(false, _){} -> 0\n",
                    ")".repeat(14)
                ));
            }
        }
        for value in ["false", "true"] {
            source.push_str(&format!(
                "    when {}Cons({value}, _){} -> 0\n",
                "Cons(_, ".repeat(14),
                ")".repeat(14)
            ));
        }
        check_ok(&source);
    }

    #[test]
    fn duplicate_bindings_and_list_entry_parameters_are_diagnosed() {
        for src in [
            "function f(Int x, Int x) -> Int\n  returns x",
            "function f(List<Int> xs) -> Int\n  returns match xs\n    when Cons(x, x) -> 1\n    otherwise -> 0",
            "value x = 1\nvalue x = 2",
        ] {
            assert!(matches!(check_err(src), TypeError::DuplicateBinding { .. }), "{src}");
        }
        check_ok("function f(Int x) -> Int\n  value x = x + 1\n  returns x");
        let err = check_err("function main(List<Int> xs) -> List<Int>\n  returns xs");
        assert!(matches!(err, TypeError::UnsupportedMainParam { .. }));
    }

    #[test]
    fn builtin_qualifier_cannot_reach_a_local_function() {
        let src = "function fallback() -> Int\n  returns 1\nvalue x = builtins.fallback()";
        assert!(matches!(check_err(src), TypeError::UnknownModule { .. }));
        let imported = format!("import builtins\n{src}");
        assert!(matches!(check_err(&imported), TypeError::UnknownModuleFunction { .. }));
    }

    #[test]
    fn module_qualification_requires_import_and_public_access() {
        let math = check_ok("pub value answer = 42\nvalue secret = 9\npub function f() -> Int\n  returns answer");
        let modules = ModuleMap::from([("math".to_owned(), crate::module::extract_api("math", &math))]);
        let run = |src: &str| crate::compile_check_with_modules(src, &modules);
        run("import math\nvalue x = math.answer + math.f()").unwrap();
        for src in [
            "value x = math.f()",
            "value x = math.answer",
            "import math\nvalue x = math.secret",
        ] {
            assert!(run(src).is_err(), "{src}");
        }
        let err = check_err("import builtins\n\nimport missing\nvalue x = 1");
        assert!(matches!(
            err,
            TypeError::UnknownModule {
                span: Span { line: 3, column: 1, .. },
                ..
            }
        ));
    }

    #[test]
    fn type_mismatch_arithmetic() {
        let err = check_err("function f() -> Int\n  returns 1 + true\n");
        assert!(matches!(err, TypeError::Mismatch { .. }), "{err:?}");
    }

    #[test]
    fn undefined_variable() {
        let err = check_err("function f() -> Int\n  returns x\n");
        assert!(matches!(err, TypeError::UndefinedVar { .. }), "{err:?}");
    }

    #[test]
    fn wrong_arg_count() {
        let source = "function g(Int a) -> Int\n  returns a\nfunction f() -> Int\n  returns g(1, 2)\n";
        let err = check_err(source);
        assert!(matches!(err, TypeError::ArgCount { .. }), "{err:?}");
    }

    #[test]
    fn return_type_mismatch() {
        let err = check_err("function f() -> Bool\n  returns 42\n");
        assert!(matches!(err, TypeError::Mismatch { .. }), "{err:?}");
    }

    #[test]
    fn missing_return() {
        let err = check_err("function f() -> Int\n  value x = 42\n");
        assert!(matches!(err, TypeError::MissingReturn { .. }), "{err:?}");
    }

    #[test]
    fn duplicate_function() {
        let err = check_err("function f() -> Int\n  returns 1\nfunction f() -> Int\n  returns 2\n");
        assert!(matches!(err, TypeError::DuplicateFn { .. }), "{err:?}");
    }

    #[test]
    fn builtins_available_with_import() {
        check_ok("import builtins\nfunction f() -> Int\n  returns print(\"hello\")\n");
    }

    #[test]
    fn builtins_unavailable_without_import() {
        let err = check_err("function f() -> Int\n  returns print(\"hello\")\n");
        assert!(matches!(err, TypeError::UndefinedFn { .. }), "{err:?}");
    }

    #[test]
    fn qualified_builtin_call() {
        check_ok("import builtins\nfunction f() -> Int\n  returns builtins.print(\"hello\")\n");
    }

    #[test]
    fn qualified_call_unknown_module() {
        let err = check_err("import builtins\nfunction f() -> Int\n  returns unknown.foo()\n");
        assert!(
            matches!(err, TypeError::UnknownModule { ref name, .. } if name == "unknown"),
            "expected UnknownModule, got {err:?}"
        );
    }

    #[test]
    fn is_public_propagated() {
        let typed = check_ok("pub function f() -> Int\n  returns 42\n");
        let TypedDeclaration::Function(f) = &typed.declarations[0] else {
            panic!("expected function");
        };
        assert!(f.is_public, "should be public");
    }

    #[test]
    fn imports_propagated() {
        let typed = check_ok("import builtins\nfunction f() -> Int\n  returns 42\n");
        assert_eq!(typed.imports.len(), 1, "one import");
        assert!(matches!(typed.imports[0], Import::Builtins));
    }

    #[test]
    fn check_with_modules_resolves_qualified_call() {
        let mut modules = HashMap::new();
        modules.insert(
            "math".to_owned(),
            ModuleApi {
                name: "math".to_owned(),
                values: vec![],
                functions: vec![crate::module::FunctionSig {
                    name: "factorial".to_owned(),
                    params: vec![("n".to_owned(), Type::Int)],
                    return_type: Type::Int,
                }],
            },
        );

        let source = "import math\nfunction f() -> Int\n  returns math.factorial(5)\n";
        let tokens = crate::lexer::lex(source).unwrap();
        let ast = crate::parser::parse(&tokens).unwrap();
        let typed = check_with_modules(&ast, &modules).unwrap();
        assert_eq!(typed.declarations.len(), 1);
    }

    #[test]
    fn check_with_modules_rejects_unknown_module() {
        let source = "import unknown\nfunction f() -> Int\n  returns unknown.foo()\n";
        let tokens = crate::lexer::lex(source).unwrap();
        let ast = crate::parser::parse(&tokens).unwrap();
        let err = check_with_modules(&ast, &HashMap::new()).unwrap_err();
        assert!(
            matches!(err, TypeError::UnknownModule { ref name, .. } if name == "unknown"),
            "expected UnknownModule, got {err:?}"
        );
    }

    #[test]
    fn check_with_modules_rejects_unknown_function() {
        let mut modules = HashMap::new();
        modules.insert(
            "math".to_owned(),
            ModuleApi {
                name: "math".to_owned(),
                values: vec![],
                functions: vec![],
            },
        );

        let source = "import math\nfunction f() -> Int\n  returns math.nonexistent()\n";
        let tokens = crate::lexer::lex(source).unwrap();
        let ast = crate::parser::parse(&tokens).unwrap();
        let err = check_with_modules(&ast, &modules).unwrap_err();
        assert!(
            matches!(err, TypeError::UnknownModuleFunction { ref module, ref function, .. }
                if module == "math" && function == "nonexistent"),
            "expected UnknownModuleFunction, got {err:?}"
        );
    }

    #[test]
    fn check_with_modules_type_mismatch_on_args() {
        let mut modules = HashMap::new();
        modules.insert(
            "math".to_owned(),
            ModuleApi {
                name: "math".to_owned(),
                values: vec![],
                functions: vec![crate::module::FunctionSig {
                    name: "add".to_owned(),
                    params: vec![("a".to_owned(), Type::Int), ("b".to_owned(), Type::Int)],
                    return_type: Type::Int,
                }],
            },
        );

        let source = "import math\nfunction f() -> Int\n  returns math.add(1, true)\n";
        let tokens = crate::lexer::lex(source).unwrap();
        let ast = crate::parser::parse(&tokens).unwrap();
        let err = check_with_modules(&ast, &modules).unwrap_err();
        assert!(
            matches!(err, TypeError::Mismatch { .. }),
            "expected Mismatch, got {err:?}"
        );
    }

    #[test]
    fn check_with_modules_wrong_arg_count() {
        let mut modules = HashMap::new();
        modules.insert(
            "math".to_owned(),
            ModuleApi {
                name: "math".to_owned(),
                values: vec![],
                functions: vec![crate::module::FunctionSig {
                    name: "add".to_owned(),
                    params: vec![("a".to_owned(), Type::Int), ("b".to_owned(), Type::Int)],
                    return_type: Type::Int,
                }],
            },
        );

        let source = "import math\nfunction f() -> Int\n  returns math.add(1)\n";
        let tokens = crate::lexer::lex(source).unwrap();
        let ast = crate::parser::parse(&tokens).unwrap();
        let err = check_with_modules(&ast, &modules).unwrap_err();
        assert!(
            matches!(err, TypeError::ArgCount { .. }),
            "expected ArgCount, got {err:?}"
        );
    }

    // ---------------------------------------------------------------------------
    // Test Utilities
    // ---------------------------------------------------------------------------

    /// Lexes, parses, and type-checks source, panicking on error.
    fn check_ok(source: &str) -> TypedProgram {
        let tokens = crate::lexer::lex(source).unwrap();
        let ast = crate::parser::parse(&tokens).unwrap();
        check(&ast).unwrap()
    }

    /// Lexes, parses, and type-checks source, returning the type error.
    fn check_err(source: &str) -> TypeError {
        let tokens = crate::lexer::lex(source).unwrap();
        let ast = crate::parser::parse(&tokens).unwrap();
        check(&ast).unwrap_err()
    }
}
