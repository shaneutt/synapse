# Architecture

## Overview

Synapse has three crates in a Cargo workspace:

```console
cortex/    compiler library + CLI binary
intent/    intent language library
axon/      build tool binary
```

Cortex is the compiler (like `rustc`). Axon is the
build tool (like `cargo`). Intent is the expansion
layer that converts `.intent` files into `.synapse`
code.

## Compilation Pipeline

A `.synapse` file passes through four stages:

```console
source -> [lex] -> tokens -> [parse] -> AST
  -> [check] -> typed AST -> [emit] -> Rust source
```

When the entry file is `.intent`, a pre-stage expands
it first:

```console
.intent -> [lex] -> [parse] -> [expand] -> .synapse
  -> cortex pipeline -> .rs -> [rustc] -> binary
```

## Intent (Expansion Layer)

The intent crate has its own lex/parse pipeline for
`.intent` files, plus expansion logic:

| Module | Purpose |
| -------- | --------- |
| `lexer` | Tokenizes `.intent` source |
| `parser` | Parses tokens into `IntentProgram` |
| `ast` | Intent AST types (Application, Module, Capability, Pipeline) |
| `validator` | Structural validation (duplicates, missing intents, type refs) |
| `templates` | 11 built-in code generation templates |
| `expander` | Orchestrates template + LLM expansion |
| `llm` | Checks responses and supplies repair diagnostics |
| `provider` | Claude CLI, offline fixtures and generation traces |
| `prompt` | Builds structured prompts for the LLM |
| `error` | `IntentError` variants |

Intent validates the program before expansion.

- Applications generate each `new module` in declaration
  order, then generate the entry point. The prompt and
  type checker use the same resolved and generated APIs.
  The entry point must match the declared arguments and
  environment bindings in order.
- For Intent modules, the expander matches complete
  [phrases](intent.md#built-in-templates) and compatible
  signatures against templates. Unmatched capabilities
  can use the LLM unless `--no-llm` is set.
  Pipelines become chained calls with local bindings.

Cortex checks each LLM response and the complete expanded
program. One correction is available per candidate, including
its generated dependencies. The first invalid response gets compiler
feedback. With `axon test --repair`, an inline example can spend the
same allowance. Axon rechecks the entire repaired program.

## Cortex (Compiler)

The compiler library exports four public modules,
each responsible for one pipeline stage:

| Module | Entry point | Input | Output |
| -------- | ------------- | ------- | -------- |
| `lexer` | `lex(&str)` | source text | `Vec<Token>` |
| `parser` | `parse(&[Token])` | token stream | `Program` (untyped AST) |
| `checker` | `check(&Program)` | untyped AST | `TypedProgram` |
| `emitter` | `emit(&TypedProgram)` | typed AST | Rust source (`String`) |

Supporting modules:

| Module | Purpose |
| -------- | --------- |
| `token` | `Token`, `TokenKind`, `Span` types |
| `ast` | Untyped AST node types |
| `typed_ast` | Typed AST node types |
| `error` | `LexError`, `ParseError`, `TypeError` |

The cortex binary (`main.rs`) is a thin CLI wrapper
that reads a file, calls the library functions, and
optionally invokes `rustc`.

## Axon (Build Tool)

Axon drives the full build process:

| Module | Purpose |
| -------- | --------- |
| `project` | Parses `synapse.toml` configuration |
| `build` | Build orchestration (intent expansion, cortex pipeline, rustc invocation) |
| `cache` | SHA-256 based build cache with manifest tracking |

Build flow:

1. Load `synapse.toml`
2. Check cache (skip if up-to-date)
3. Parse the entry and resolve imports in dependency order
4. Expand Intent if needed, reusing the checked tree on a
   cache miss and checking restored code on a hit
5. Emit Rust for the checked entry and dependencies under
   `target/rust/`, declaring each module once at the root
6. Use Cargo for Rust crate dependencies or `rustc` otherwise
7. Record the exact input digests after successful compilation

`axon check` shares steps 3 and 4. It always checks current
inputs, even when a binary is up to date. Sibling files are
loaded only through imports. Cycles produce a diagnostic.

## Crate Dependencies

```console
axon  -->  cortex  (compiler library)
axon  -->  intent  (intent expansion)
intent -->  cortex  (validates expanded code)
```

Axon depends on both cortex and intent. Intent depends
on cortex to validate expanded `.synapse` code through
the full compiler pipeline.
