# Synapse Language Reference

## Overview

Synapse is a purely functional language that transpiles to
Rust. Programs contain functions and top-level values.
The entry point is a function named `main`. Its command-line
parameters can be `Int`, `Bool` or `String`.

## Imports

Programs can import modules and built-in functions at
the top of the file, before any declarations.

```synapse
import builtins
import math
import rust serde_json
```

Three forms are supported:

| Form | Meaning |
|------|---------|
| `import builtins` | Make built-in functions available |
| `import <name>` | Import a Synapse module |
| `import rust <crate>` | Import a Rust crate |

Built-in functions (`print`, `http_get`, `concat`) are
only available when `import builtins` is present.

Import each module before accessing its public functions or
values. For example, `import math` makes a public function
`math.add(1, 2)` and a public value `math.answer` available
if the module exports them.

```synapse
import builtins

pub function main() -> Int
  value _ = builtins.print("hello")
  returns 0
```

## Visibility

Declarations can be prefixed with `pub` to make them
visible to other modules.

```synapse
pub function factorial(Int n) -> Int
  returns match n
    when 0 -> 1
    otherwise -> n * factorial(n - 1)

function helper(Int x) -> Int
  returns x + 1
```

Without `pub`, declarations are module-private. The entry
point runs regardless of its visibility. Top-level value
names must be unique within a module. A named top-level value
is initialized on first use. A cycle during initialization is a
runtime error. The entry file's top-level `value _` expressions
run in source order before `main`. Imported modules supply
declarations and have no startup phase.

## Types

| Type | Description |
|------|-------------|
| `Int` | 64-bit signed integer |
| `Bool` | Boolean (`true`, `false`) |
| `String` | UTF-8 string |
| `List<T>` | Cons-list of elements of type `T` |

## Functions

```synapse
function add(Int a, Int b) -> Int
  returns a + b
```

Parameters have distinct names and explicit types. The return
type follows `->`. The body is indented and consists of statements.

## Statements

**Value binding:**

```synapse
value x = 42
```

**Returns:**

```synapse
returns expression
```

Every function body must end with `returns`.

## Expressions

**Literals:** `42`, `true`, `false`, `"hello"`

**Identifiers:** `x`, `myVar`

**Arithmetic:** `+`, `-`, `*`, `/`, `%`

**Comparison:** `==`, `!=`, `<`, `>`, `<=`, `>=`

**Logical:** `&&`, `||`

**Function calls:** `factorial(n - 1)`

**Parenthesized:** `(a + b) * c`

## Match Expressions

```synapse
match n
  when 0 -> 1
  otherwise -> n * factorial(n - 1)
```

Start each arm on its own line. The patterns must match
the input type and cover every possible input. Use
`otherwise` as a catch-all. A name can be bound only once
within a pattern.

A match can initialize a value. Dedent the next statement
to the level of the binding.

```synapse
function sign(Bool positive) -> Int
  value n = match positive
    when true -> 1
    when false -> 0
  returns n
```

## Lists

Construct lists with `Cons` and `Nil`. Elements must have
the same type at every nesting level. Cortex infers the
element type of an empty list from its uses and defaults
to `Int` if no use constrains it.

```synapse
Cons(1, Cons(2, Cons(3, Nil)))
```

Destructure in match patterns:

```synapse
match xs
  when Nil -> 0
  when Cons(x, rest) -> x + sum(rest)
```

## Patterns

| Pattern | Matches |
|---------|---------|
| `42` | Integer literal |
| `true` | Boolean literal |
| `"hi"` | String literal |
| `x` | Any value (binds to `x`) |
| `_` | Any value (discarded) |
| `Nil` | Empty list |
| `Cons(h, t)` | Non-empty list |
| `otherwise` | Catch-all (in match arms) |

## Built-in Functions

Built-in functions require `import builtins` at the top
of the file.

| Function | Signature | Description |
|----------|-----------|-------------|
| `print` | `(String) -> Int` | Print to stdout, returns 0 |
| `http_get` | `(String) -> String` | Fetch a URL, return the body |
| `concat` | `(String, String) -> String` | Concatenate two strings |

```synapse
import builtins

function main(String path) -> Int
  value url = concat("https://example.com/", path)
  value body = http_get(url)
  value _ = print(body)
  returns 0
```

## Indentation

Synapse uses whitespace-significant indentation (spaces
only, no tabs). Function bodies and match arms must be
indented relative to their parent.

## Example

```synapse
function factorial(Int n) -> Int
  returns match n
    when 0 -> 1
    otherwise -> n * factorial(n - 1)

function main() -> Int
  returns factorial(10)
```
