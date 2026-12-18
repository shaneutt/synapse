use std::collections::HashSet;

use crate::ast::Capability;

/// Revision of template selection and emitted source used for cache invalidation.
pub const VERSION: u32 = 1;

/// Attempts to match a capability's intent phrase to a known template
/// and generate the corresponding `.synapse` function body.
///
/// Returns `None` unless the complete phrase and signature describe a
/// supported operation. Extra conditions can change the requested result.
///
/// ```
/// # use intent::ast::*;
/// # use intent::templates::expand_capability;
/// let cap = Capability {
///     examples: vec![],
///     name: "factorial".to_owned(),
///     inputs: vec![Param {
///         name: "n".to_owned(),
///         ty: "Int".to_owned(),
///     }],
///     intent: "compute factorial using recursion".to_owned(),
///     output: Some("Int".to_owned()),
/// };
/// let code = expand_capability(&cap).unwrap();
/// assert!(code.contains("function factorial"));
/// let mut novel = cap.clone();
/// novel.intent = "determine the result".to_owned();
/// assert!(expand_capability(&novel).is_none());
/// novel.intent = "compute Fibonacci".to_owned();
/// let fib = expand_capability(&novel).unwrap();
/// assert!(fib.contains("previous + current"));
/// assert!(cortex::compile_check(&fib).is_ok());
/// novel.intent = "compute Fibonacci modulo 10".to_owned();
/// assert!(expand_capability(&novel).is_none());
/// novel.intent = "compute Fibonacci".to_owned();
/// novel.inputs.clear();
/// assert!(expand_capability(&novel).is_none());
/// ```
pub fn expand_capability(cap: &Capability) -> Option<String> {
    expand_with_names(cap, &HashSet::new()).map(|(_, code)| code)
}

/// Matches the whole request so a qualifier cannot silently change the operation.
/// The caller reserves all user declarations before assigning helper names.
pub(crate) fn expand_with_names(cap: &Capability, reserved: &HashSet<&str>) -> Option<(&'static str, String)> {
    let mut phrase = String::with_capacity(cap.intent.len());
    for word in cap.intent.split_whitespace() {
        if !phrase.is_empty() {
            phrase.push(' ');
        }
        phrase.push_str(word);
    }
    phrase.make_ascii_lowercase();
    let phrase = phrase.strip_suffix('.').unwrap_or(&phrase);
    let phrase = phrase.strip_prefix("compute ").unwrap_or(phrase);
    let output = |ty: &str| cap.output.as_deref().is_none_or(|declared| declared == ty);
    let helper = || helper_name(cap, reserved);

    match cap.inputs.as_slice() {
        [input] if input.ty == "Int" && output("Int") => match phrase {
            "factorial" | "factorial of n" | "factorial using recursion" => Some(("factorial", emit_factorial(cap))),
            "fib" | "fibonacci" | "fibonacci of n" | "fibonacci number" | "nth fibonacci number" => {
                Some(("fibonacci", emit_fibonacci(cap, &helper())))
            },
            _ => None,
        },
        [left, right] if left.ty == "Int" && right.ty == "Int" && output("Int") => match phrase {
            "gcd" | "greatest common divisor" | "gcd using euclidean algorithm" => Some(("gcd", emit_gcd(cap))),
            "power" | "exponent" | "power/exponent" => Some(("power", emit_power(cap))),
            _ => None,
        },
        [input] if input.ty.starts_with("List<") && input.ty.ends_with('>') => {
            let integers = input.ty == "List<Int>";
            match phrase {
                "sum" | "sum elements" | "sum all elements" | "sum all elements using recursion"
                    if integers && output("Int") =>
                {
                    Some(("sum", emit_sum(cap)))
                },
                "max" | "maximum" | "find maximum" | "find maximum in list" if integers && output("Int") => {
                    Some(("max", emit_max(cap, &helper())))
                },
                "min" | "minimum" | "find minimum" | "find minimum in list" if integers && output("Int") => {
                    Some(("min", emit_min(cap, &helper())))
                },
                "length" | "length of list" | "count" | "count elements" if output("Int") => {
                    Some(("length", emit_length(cap)))
                },
                "reverse" | "reverse list" if output(&input.ty) => Some(("reverse", emit_reverse(cap, &helper()))),
                "map double" | "map double over list" if integers && output(&input.ty) => {
                    Some(("map_double", emit_map(cap)))
                },
                "filter positives"
                | "filter positive integers"
                | "filter positive values"
                | "filter positives from list"
                | "filter positive values from list"
                | "filter the list to keep only positive integers"
                    if integers && output(&input.ty) =>
                {
                    Some(("filter_positive", emit_filter(cap)))
                },
                _ => None,
            }
        },
        _ => None,
    }
}

/// The suffix keeps helpers for distinct capabilities disjoint. Append a
/// digit on collision with a capability, a pipeline or its input binding.
fn helper_name(cap: &Capability, reserved: &HashSet<&str>) -> String {
    let mut helper = format!("{}_helper", cap.name);
    while reserved.contains(helper.as_str()) || cap.inputs.iter().any(|param| param.name == helper) {
        helper.push('0');
    }
    helper
}

// ---------------------------------------------------------------------------
// Template Emitters
// ---------------------------------------------------------------------------

/// Emits a recursive factorial function.
fn emit_factorial(cap: &Capability) -> String {
    let name = &cap.name;
    let param = first_param_name(cap);
    let ret = output_type(cap);
    format!(
        "function {name}({ret} {param}) -> {ret}\n  \
         returns match {param}\n    \
         when 0 -> 1\n    \
         otherwise -> {param} * {name}({param} - 1)\n"
    )
}

/// Emits one recursive step per index. Stopping when one step remains
/// avoids computing F(93) for the largest representable input, 92.
fn emit_fibonacci(cap: &Capability, helper: &str) -> String {
    let name = &cap.name;
    let param = first_param_name(cap);
    format!(
        "function {helper}(Int remaining, Int previous, Int current) -> Int\n  \
         returns match remaining\n    \
         when 0 -> previous\n    \
         when 1 -> current\n    \
         otherwise -> {helper}(remaining - 1, current, previous + current)\n\
         \n\
         function {name}(Int {param}) -> Int\n  \
         returns match {param} < 0 || {param} > 92\n    \
         when true -> 0 - 1\n    \
         otherwise -> {helper}({param}, 0, 1)\n"
    )
}

/// Emits a recursive list sum function.
fn emit_sum(cap: &Capability) -> String {
    let name = &cap.name;
    let param = first_param_name(cap);
    let input_ty = first_param_type(cap);
    let ret = output_type(cap);
    format!(
        "function {name}({input_ty} {param}) -> {ret}\n  \
         returns match {param}\n    \
         when Nil -> 0\n    \
         when Cons(x, rest) -> x + {name}(rest)\n"
    )
}

/// Emits a recursive list length function.
fn emit_length(cap: &Capability) -> String {
    let name = &cap.name;
    let param = first_param_name(cap);
    let input_ty = first_param_type(cap);
    let ret = output_type(cap);
    format!(
        "function {name}({input_ty} {param}) -> {ret}\n  \
         returns match {param}\n    \
         when Nil -> 0\n    \
         when Cons(_, rest) -> 1 + {name}(rest)\n"
    )
}

/// Emits a reverse function with an accumulator helper.
fn emit_reverse(cap: &Capability, helper: &str) -> String {
    let name = &cap.name;
    let param = first_param_name(cap);
    let input_ty = first_param_type(cap);
    format!(
        "function {helper}({input_ty} items, \
         {input_ty} acc) -> {input_ty}\n  \
         returns match items\n    \
         when Nil -> acc\n    \
         when Cons(x, rest) -> {helper}(rest, Cons(x, acc))\n\
         \n\
         function {name}({input_ty} {param}) -> {input_ty}\n  \
         returns {helper}({param}, Nil)\n"
    )
}

/// Doubles every integer in the input list.
fn emit_map(cap: &Capability) -> String {
    let name = &cap.name;
    let param = first_param_name(cap);
    let input_ty = first_param_type(cap);
    format!(
        "function {name}({input_ty} {param}) -> {input_ty}\n  \
         returns match {param}\n    \
         when Nil -> Nil\n    \
         when Cons(x, rest) -> Cons(x * 2, {name}(rest))\n"
    )
}

/// Keeps strictly positive integers in their original order.
fn emit_filter(cap: &Capability) -> String {
    let name = &cap.name;
    let param = first_param_name(cap);
    let input_ty = first_param_type(cap);
    format!(
        "function {name}({input_ty} {param}) -> {input_ty}\n  \
         returns match {param}\n    \
         when Nil -> Nil\n    \
         when Cons(x, rest) -> match x > 0\n      \
         when true -> Cons(x, {name}(rest))\n      \
         otherwise -> {name}(rest)\n"
    )
}

/// Emits a GCD function using the Euclidean algorithm.
fn emit_gcd(cap: &Capability) -> String {
    let name = &cap.name;
    let (p1, p2) = two_param_names(cap);
    let ret = output_type(cap);
    format!(
        "function {name}({ret} {p1}, {ret} {p2}) -> {ret}\n  \
         returns match {p2} == 0\n    \
         when true -> {p1}\n    \
         otherwise -> {name}({p2}, {p1} % {p2})\n"
    )
}

/// Emits a recursive exponentiation function.
fn emit_power(cap: &Capability) -> String {
    let name = &cap.name;
    let (base, exp) = two_param_names(cap);
    let ret = output_type(cap);
    format!(
        "function {name}({ret} {base}, {ret} {exp}) -> {ret}\n  \
         returns match {exp} == 0\n    \
         when true -> 1\n    \
         otherwise -> {base} * {name}({base}, {exp} - 1)\n"
    )
}

/// Emits a recursive list maximum function.
fn emit_max(cap: &Capability, helper: &str) -> String {
    let name = &cap.name;
    let param = first_param_name(cap);
    let input_ty = first_param_type(cap);
    format!(
        "function {helper}({input_ty} items, \
         Int best) -> Int\n  \
         returns match items\n    \
         when Nil -> best\n    \
         when Cons(x, rest) -> match x > best\n      \
         when true -> {helper}(rest, x)\n      \
         otherwise -> {helper}(rest, best)\n\
         \n\
         function {name}({input_ty} {param}) -> Int\n  \
         returns match {param}\n    \
         when Nil -> 0\n    \
         when Cons(x, rest) -> {helper}(rest, x)\n"
    )
}

/// Emits a recursive list minimum function.
fn emit_min(cap: &Capability, helper: &str) -> String {
    let name = &cap.name;
    let param = first_param_name(cap);
    let input_ty = first_param_type(cap);
    format!(
        "function {helper}({input_ty} items, \
         Int best) -> Int\n  \
         returns match items\n    \
         when Nil -> best\n    \
         when Cons(x, rest) -> match x > best\n      \
         when true -> {helper}(rest, best)\n      \
         otherwise -> {helper}(rest, x)\n\
         \n\
         function {name}({input_ty} {param}) -> Int\n  \
         returns match {param}\n    \
         when Nil -> 0\n    \
         when Cons(x, rest) -> {helper}(rest, x)\n"
    )
}

// ---------------------------------------------------------------------------
// Parameter Extraction Utilities
// ---------------------------------------------------------------------------

/// Returns the name of the first input parameter, or `"n"` as default.
fn first_param_name(cap: &Capability) -> &str {
    cap.inputs.first().map_or("n", |p| p.name.as_str())
}

/// Returns the type of the first input parameter, or `"Int"` as default.
fn first_param_type(cap: &Capability) -> &str {
    cap.inputs.first().map_or("Int", |p| p.ty.as_str())
}

/// Returns the output type, or `"Int"` as default.
fn output_type(cap: &Capability) -> &str {
    cap.output.as_deref().unwrap_or("Int")
}

/// Returns the names of the first two parameters.
fn two_param_names(cap: &Capability) -> (&str, &str) {
    let a = cap.inputs.first().map_or("a", |p| p.name.as_str());
    let b = cap.inputs.get(1).map_or("b", |p| p.name.as_str());
    (a, b)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{Capability, Param};

    #[test]
    fn factorial_template() {
        let cap = make_cap(
            "factorial",
            vec![("Int", "n")],
            "Int",
            "compute factorial using recursion",
        );
        let code = expand_capability(&cap).unwrap();
        assert!(code.contains("function factorial(Int n) -> Int"), "signature: {code}");
        assert!(code.contains("n * factorial(n - 1)"), "recursive call: {code}");
    }

    #[test]
    fn fibonacci_template() {
        let cap = make_cap("fibonacci", vec![("Int", "n")], "Int", "compute nth fibonacci number");
        let code = expand_capability(&cap).unwrap();
        assert!(code.contains("fibonacci_helper(remaining - 1, current, previous + current)"));
        assert_eq!(code.matches("fibonacci_helper(").count(), 3);
    }

    #[test]
    fn templates_require_supported_phrases_and_compatible_types_and_arity() {
        for cap in [
            make_cap("even", vec![("Int", "n")], "Bool", "determine if even"),
            make_cap("unknown", vec![("List<Int>", "xs")], "Int", "determine the result"),
            make_cap(
                "weighted",
                vec![("Int", "n"), ("Int", "weight")],
                "Int",
                "compute factorial",
            ),
            make_cap("f", vec![("Bool", "n")], "Int", "compute factorial"),
            make_cap("g", vec![("List<Int>", "xs")], "Bool", "find maximum"),
            make_cap("h", vec![("List<Bool>", "xs")], "List<Bool>", "map double"),
        ] {
            assert!(expand_capability(&cap).is_none(), "{cap:?}");
        }
        let cap = make_cap("flip", vec![("List<Bool>", "acc")], "List<Bool>", "reverse");
        assert!(cortex::compile_check(&expand_capability(&cap).unwrap()).is_ok());
    }

    #[test]
    fn incomplete_or_modified_operations_do_not_select_a_template() {
        for phrase in [
            "map",
            "map triple over list",
            "map double over list then add one",
            "filter",
            "filter the list to keep only negative integers",
            "filter non-positive values from list",
            "filter positive values from list except 1",
            "filter positives and reverse list",
            "do not reverse list",
        ] {
            let cap = make_cap("transform", vec![("List<Int>", "xs")], "List<Int>", phrase);
            assert!(expand_capability(&cap).is_none(), "{phrase}");
        }
        for phrase in [
            "sum positive values",
            "count distinct elements",
            "maximum minus minimum",
            "second min",
        ] {
            let cap = make_cap("reduce", vec![("List<Int>", "xs")], "Int", phrase);
            assert!(expand_capability(&cap).is_none(), "{phrase}");
        }
        for phrase in ["factorial of n plus one", "fibonacci or factorial"] {
            let cap = make_cap("calc", vec![("Int", "n")], "Int", phrase);
            assert!(expand_capability(&cap).is_none(), "{phrase}");
        }
        for phrase in ["greatest common multiple", "gcd plus one", "power modulo 10"] {
            let cap = make_cap("calc", vec![("Int", "a"), ("Int", "b")], "Int", phrase);
            assert!(expand_capability(&cap).is_none(), "{phrase}");
        }
    }

    #[test]
    fn helper_names_avoid_user_declarations_and_parameters() {
        let cap = make_cap("f", vec![("Int", "f_helper")], "Int", "compute fib");
        let (_, code) = expand_with_names(&cap, &HashSet::from(["f_helper0"])).unwrap();
        assert!(code.contains("function f_helper00("));
        assert!(cortex::compile_check(&code).is_ok());
    }

    #[test]
    fn sum_template() {
        let cap = make_cap(
            "list_sum",
            vec![("List<Int>", "xs")],
            "Int",
            "sum all elements using recursion",
        );
        let code = expand_capability(&cap).unwrap();
        assert!(code.contains("x + list_sum(rest)"), "recursive sum: {code}");
    }

    #[test]
    fn length_template() {
        let cap = make_cap(
            "list_length",
            vec![("List<Int>", "xs")],
            "Int",
            "compute length of list",
        );
        let code = expand_capability(&cap).unwrap();
        assert!(code.contains("1 + list_length(rest)"), "recursive length: {code}");
    }

    #[test]
    fn reverse_template() {
        let cap = make_cap("reverse", vec![("List<Int>", "xs")], "List<Int>", "reverse list");
        let code = expand_capability(&cap).unwrap();
        assert!(code.contains("reverse_helper"), "uses helper: {code}");
        assert!(code.contains("Cons(x, acc)"), "accumulator pattern: {code}");
    }

    #[test]
    fn map_template() {
        let cap = make_cap(
            "double_all",
            vec![("List<Int>", "xs")],
            "List<Int>",
            "  MAP  Double\tover list. ",
        );
        let code = expand_capability(&cap).unwrap();
        assert!(code.contains("Cons(x * 2, double_all(rest))"), "map transform: {code}");
    }

    #[test]
    fn filter_template() {
        let cap = make_cap(
            "positives",
            vec![("List<Int>", "xs")],
            "List<Int>",
            "filter positives from list",
        );
        let code = expand_capability(&cap).unwrap();
        assert!(code.contains("x > 0"), "filter predicate: {code}");
    }

    #[test]
    fn gcd_template() {
        let cap = make_cap("gcd", vec![("Int", "a"), ("Int", "b")], "Int", "compute gcd");
        let code = expand_capability(&cap).unwrap();
        assert!(code.contains("gcd(b, a % b)"), "euclidean: {code}");
    }

    #[test]
    fn power_template() {
        let cap = make_cap(
            "power",
            vec![("Int", "base"), ("Int", "exp")],
            "Int",
            "compute power/exponent",
        );
        let code = expand_capability(&cap).unwrap();
        assert!(code.contains("base * power(base, exp - 1)"), "recursive power: {code}");
    }

    #[test]
    fn max_template() {
        let cap = make_cap("find_max", vec![("List<Int>", "xs")], "Int", "find maximum in list");
        let code = expand_capability(&cap).unwrap();
        assert!(code.contains("find_max_helper"), "uses helper: {code}");
    }

    #[test]
    fn min_template() {
        let cap = make_cap("find_min", vec![("List<Int>", "xs")], "Int", "find minimum in list");
        let code = expand_capability(&cap).unwrap();
        assert!(code.contains("find_min_helper"), "uses helper: {code}");
    }

    #[test]
    fn no_match_returns_none() {
        let cap = make_cap("custom", vec![("Int", "x")], "Int", "do something completely novel");
        assert!(expand_capability(&cap).is_none(), "should not match any template");
    }

    // ---------------------------------------------------------------------------
    // Test Utilities
    // ---------------------------------------------------------------------------

    /// Builds a capability for testing.
    fn make_cap(name: &str, inputs: Vec<(&str, &str)>, output: &str, intent: &str) -> Capability {
        Capability {
            examples: vec![],
            name: name.to_owned(),
            inputs: inputs
                .into_iter()
                .map(|(ty, n)| Param {
                    name: n.to_owned(),
                    ty: ty.to_owned(),
                })
                .collect(),
            intent: intent.to_owned(),
            output: Some(output.to_owned()),
        }
    }
}
