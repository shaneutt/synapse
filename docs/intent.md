# Synapse Intent Language Reference

## Overview

The intent layer sits above the Synapse language. It
provides a structured way to describe program logic
that expands into valid `.synapse` code via built-in
templates or LLM generation.

```console
.intent -> [expand] -> .synapse -> [cortex] -> .rs -> [rustc] -> binary
```

## Applications

The highest level. Describes a runnable program with
CLI arguments, capabilities, environment variables,
and a structured intent.

```yaml
application wordcount:
  args:
    flag: --verbose
    positional: file String
  capabilities:
    builtins: import
  environment:
    - String locale from LANG default en_US
  intent:
    description: read the file, count words, print the count
    properties:
      - uses builtins to print the word count
```

### Args

| Kind | Syntax | Runtime |
| ------ | -------- | --------- |
| Verb | `verb: action` | First positional, string |
| Boolean flag | `flag: --verbose` | Absent = false |
| Typed flag | `flag: --port Int default 8080` | Required if no default |
| Positional | `positional: file String` | Required, ordered |

Arguments and environment variables become parameters of
`main`. Each name must be a unique Synapse identifier.
For example, `--limit` and a positional named `limit` conflict,
and `--value` would use the reserved keyword `value`.

Supported parameter types are `String`, `Int` and `Bool`.
Integer defaults accept signed 64-bit values such as
`default -1`. Boolean defaults accept `true` or `false`.
Quoted values must close on the same line.

### Capabilities

Every dependency an application uses must be declared.

| Declaration | Meaning |
| ----------- | ------- |
| `import` | Resolved by name: builtins, `.synapse` or `.rs` in `src/` |
| `import <path>` | Explicit path to `.synapse` or `.rs` file |
| `import rust crate [version] [path <p>] [git <url>]` | Cargo dependency. Relative paths start at the project root. With no version, path or Git source, Cargo accepts any registry version. |
| `new module` | LLM generates a new `.synapse` module |

Quote Git URLs, for example `git "https://example.org/math.git"`.
The `new crate` syntax is reserved. Validation rejects it before
generation. Use `new module` or import an existing crate instead.

### Structured Intent

The `intent:` block contains a `description` and
`properties` that reference declared capabilities.

```yaml
intent:
  description: fetch weather for a city and print it
  properties:
    - uses builtins to print output to stdout
    - uses http to fetch data from wttr.in
```

The action following `uses <name> to` is free text, preserving
quotes, punctuation, Unicode and interior spaces. A dedent must
return to a previous indentation level.

Validation runs before dependency resolution or generation.
1. Description must be non-empty.
2. At least one property required.
3. Every `uses <name>` must reference a declared
   capability.
4. Every declared capability should be referenced by
   at least one property (warning if unused).
5. No duplicate capability names.

For backward compatibility, `intent: <free text>` on
a single line is still accepted for applications
without capabilities.

### Importing Synapse Modules

Use `import <path>` to declare a pre-written `.synapse`
file as a dependency, or bare `import` to resolve by
name (looks in `src/`). The build tool compiles it
through cortex, extracts its public API, and makes it
available to the LLM and type checker.

```yaml
application math_demo:
  capabilities:
    builtins: import
    math: import lib/math.synapse
  intent:
    description: compute factorial of 10 and print it
    properties:
      - uses math to compute the factorial
      - uses builtins to print the result
```

The path is relative to the project directory. The
module name (here `math`) becomes the qualified prefix
in generated code: `math.factorial(10)`.

The module file must use `pub` on any functions the
application needs to call:

```synapse
pub function factorial(Int n) -> Int
  returns match n
    when 0 -> 1
    otherwise -> n * factorial(n - 1)
```

Private functions (without `pub`) are internal to the
module and invisible to importers.

### Environment

```console
- <Type> <binding> from <ENV_VAR> [default <value>]
```

Missing required env vars exit with an error.

### Output

All applications produce stdout, stderr, and an exit
code. No `output` field is needed.

## Modules

A module groups related capabilities and pipelines.

```yaml
module math:
  capability gcd:
    input: Int a, Int b
    output: Int
    intent: greatest common divisor

  capability factorial:
    input: Int n
    output: Int
    intent: compute factorial using recursion

  pipeline factorial_of_gcd:
    gcd(x, y) -> factorial(divisor)
```

## Capabilities

A capability declares a single unit of work with typed
inputs, an output, and an intent phrase.

```yaml
capability <name>:
  input: <Type> <param> [, <Type> <param>]*
  output: <Type>
  intent: <verb phrase>
```

The intent phrase is matched against built-in templates
or expanded by an LLM into `.synapse` code.

### Built-in Templates

Templates require a complete supported phrase and a compatible
signature. Matching ignores ASCII case, extra whitespace, an optional
leading `compute` and a final period.

- **Factorial** accepts `factorial`, `factorial of n` and
  `factorial using recursion`.
- **Fibonacci** accepts `fib`, `fibonacci`, `fibonacci of n`,
  `fibonacci number` and `nth fibonacci number`.
- **Sum** accepts `sum`, `sum elements`, `sum all elements` and
  `sum all elements using recursion`.
- **Length** accepts `length`, `length of list`, `count` and `count elements`.
- **Reverse** accepts `reverse` and `reverse list`.
- **Doubling each integer** accepts `map double` and `map double over list`.
- **Keeping integers greater than zero** accepts `filter positives`,
  `filter positive integers`, `filter positive values`,
  `filter positives from list`, `filter positive values from list` and
  `filter the list to keep only positive integers`.
- **Greatest common divisor** accepts `gcd`, `greatest common divisor` and
  `gcd using euclidean algorithm`.
- **Exponentiation** accepts `power`, `exponent` and `power/exponent`.
- **Maximum** accepts `max`, `maximum`, `find maximum` and `find maximum in list`.
- **Minimum** accepts `min`, `minimum`, `find minimum` and `find minimum in list`.

If you previously used bare `map` or `filter`, specify the operation
explicitly. Unrecognized phrases such as `map triple over list`,
`filter negative integers` or `count distinct elements` use the model
when enabled. With `--no-llm`, expansion stops with `NoTemplateMatch`.

The Fibonacci template accepts indices 0 through 92, the largest
index whose result fits in an `Int`. It returns -1 for negative
indices and indices above 92. Each recursive step advances one
index and the generated helper uses at most 92 stack frames.

## Pipelines

A pipeline chains capability calls sequentially.

```console
pipeline process:
  step_one(x) -> step_two(result) -> step_three(final)
```

The first step names the pipeline inputs in argument order.
For example, `gcd(x, y)` above creates two `Int` parameters
named `x` and `y`. Each arrow must be followed by a call
whose first argument names the previous result. Every call
must match the capability's declared argument count and types.

## Typed examples

A capability or pipeline can include one `examples:` block.
Put pipeline examples after the final step.

```yaml
module selection:
  capability keep:
    input: List<Int> xs
    output: List<Int>
    intent: filter positive integers
    examples:
      - keep([-2, 0, 3, 3]) -> [3, 3]
      - keep([]) -> []

  capability count:
    input: List<Int> xs
    output: Int
    intent: count elements

  pipeline count_positive:
    keep(xs) -> count(filtered)
    examples:
      - count_positive([-2, 0, 3, 3]) -> 2
```

Each line names the enclosing declaration, supplies literal arguments
in parameter order and gives the expected result after `->`.
Use signed 64-bit integers, `true` or `false`, double-quoted strings
or lists nested up to 64 levels. Example strings support `\"`, `\\`,
`\n`, `\r`, `\t` and `\0`. Quotes matter. For instance, `"true"`
is a string. Empty lists get their element type from the signature.

Declare `output:` on a capability with examples. A pipeline takes
the distinct argument names of the first call in order of appearance.
For instance, `gcd(x, x)` takes one argument. The last capability
determines the return type, which defaults to `Int` when omitted.

Before generation, Intent checks each call's name, argument count,
argument types and result type. The same inputs cannot have two
different expected results. Diagnostics identify the line and column
of the invalid example. Use [`axon test`](cli.md#axon-test-options)
to run examples against the compiled code. Static checks do not execute
examples. Application `properties:` remain prose.

Rust callers constructing `intent::ast::Capability` or
`intent::ast::Pipeline` directly should add `examples: vec![]`
to existing struct literals. Each `Example` records `name`, `args`,
`expected` and a one-based source `span`.

## Expansion

```console
axon expand file.intent          # expand to .synapse
axon expand file.intent --no-llm # templates only
axon expand file.intent --no-templates # model only
```

The expander tries templates first. If no template
matches and `--no-llm` is not set, the `claude` CLI is
called to generate the function. All modules in one Intent
file expand into a single program, so capability and pipeline
names must be unique across modules.

## LLM Expansion

The default provider calls the local `claude` CLI. Rust callers can pass
an `intent::provider::Generation` to `intent::expander::expand_with` or
`axon::build::expand_intent_file_with` to select templates independently
of the provider. Use `intent::provider::Fixture` for a fixed sequence
of offline responses. All providers receive the same versioned prompts
and their responses go through the same checks.

Each capability prompt includes

- The full Synapse language specification
- The capability's name, inputs, output, and intent
- Its inline examples and examples for pipelines that call it
- The public signatures and values of resolved APIs
- Rules for valid Synapse syntax

Inline examples are visible to the provider. Keep hidden cases outside
the Intent source. Neither `examples.toml` nor process output is
included in any generation or repair prompt.

Cortex checks each generated function against its declared
name, ordered parameters and return type. The program has one
repair allowance across all providers, modules and capabilities.
When a response fails validation, the provider receives the failing
declaration and compiler diagnostic with the original request.
Provider errors are final. The expander collects imports at the top
of the program and type-checks the complete source, including
templates, generated helpers and pipelines.

With [`axon test --repair`](cli.md#repair-a-generated-capability) or
`Generation::with_example_repair()`, a failing inline example can use
the same allowance. Only the affected capability gets another request.
Axon compiles and tests the whole replacement before saving a pass.
Rust callers can read the candidate's total model calls from
`generation.candidate.calls()`. A fresh expansion resets the count.

### Application Expansion

Applications require a provider. The expander generates
each `new module` first, in declaration order. Each module
must export at least one `pub` function and omit `main`.
Cortex checks calls against the APIs of resolved dependencies
and previously generated modules.

The final prompt includes the application intent, arguments,
environment bindings and available APIs. The expander checks
that the generated program imports only declared capabilities
and defines a `main` returning `Int`. Its parameters must match
the declared names and types in this order — verb, flags,
positionals and environment bindings.
