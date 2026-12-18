# CLI Reference

Synapse has two CLI tools: **cortex** (the compiler)
and **axon** (the build tool). Axon is the primary
interface for project workflows; cortex handles
single-file compilation.

Both tools optimize native binaries for execution speed.
Direct `rustc` invocations use `-O` and strip debug data.
Cargo builds use the release profile. Both keep integer
overflow checks enabled.
Optimization can increase the time needed for a cold build.

## Cortex

The Synapse compiler. Operates on individual
`.synapse` files.

### `cortex check <file>`

Parse and type-check a `.synapse` file without
emitting code. Prints `ok` on success or a diagnostic
on failure.

```console
cortex check examples/synapse/factorial.synapse
```

### `cortex emit <file>`

Run the full compiler pipeline and print the emitted
Rust source to stdout. Useful for inspecting
generated code.

```console
cortex emit examples/synapse/factorial.synapse
```

### `cortex compile <file> [-o <output>]`

Compile a `.synapse` file to a native binary. Emits
Rust source, then invokes `rustc`.

| Flag | Default | Description |
|------|---------|-------------|
| `-o`, `--output` | `output` | Path for the compiled binary |

```console
cortex compile examples/synapse/factorial.synapse -o factorial
./factorial
```

## Axon

The Synapse build tool. Manages projects defined by a
`synapse.toml` file. Run axon from the project root
(the directory containing `synapse.toml`).

### `axon new <name>`

Scaffold a new Synapse project. Creates a directory
with `synapse.toml` and `src/main.synapse`. An existing destination
is left untouched and reported as an error.

```console
axon new my-project
cd my-project
```

Generated structure:

```
my-project/
  synapse.toml
  src/
    main.synapse
```

### `axon build [--no-llm] [--force]`

Compile the project to a binary. The output binary is
written to `target/bin/<project-name>`.

| Flag | Description |
|------|-------------|
| `--no-llm` | Disable LLM fallback for intent expansion (templates only) |
| `--force` | Force a full rebuild, ignoring the cache |

```console
axon build
axon build --no-llm
axon build --force
```

### `axon check [--no-llm]`

Check the entry and its transitive imports without emitting
Rust or invoking a compiler. Both `check` and `build` ignore
unimported sibling files. Every declared application import
is resolved so its API is available during expansion.
The project has one module namespace. Axon rejects two implicit
imports with the same name from different directories. An explicit
capability path binds that name throughout the project.

For Rust source imports, put each public free function signature
on one line. Use `i64`, `bool` or `String` for scalar arguments and
results. Parameters can also borrow `&str`. Unit results map to
zero. Methods and unsupported types are excluded from the API.

Applications require a model, so `--no-llm` rejects them even
when an earlier model expansion is cached.

| Flag | Description |
|------|-------------|
| `--no-llm` | Disable LLM fallback for intent expansion |

```console
axon check
```

### `axon test [--no-llm]`

Run the [typed examples](intent.md#typed-examples) in a project's
`.intent` module entry. Axon checks the expansion as it does for
`axon check`, then compiles a temporary executable. It calls each
capability or pipeline directly, so the module can omit `main`.
The normal project executable and build manifest stay untouched.

Each case runs in its own process with a five-second timeout.
Axon compares typed return values, including order and duplicates
in lists. Printed output does not affect the comparison. A mismatch
reports the source location, call, expected result and actual result.
Crashes, timeouts, mismatches and missing examples all return a
nonzero status. Only run projects you trust.

For an offline example, use
[`list_processing.intent`](../examples/intent/modules/list_processing.intent)
as the build entry in `synapse.toml` and run

```console
axon test --no-llm
```

The example checks two calls to `keep_positive` and two calls to
`double_then_count`. Omit `--no-llm` to allow model fallback.
Both modes can reuse a matching cached expansion.

### `axon run [--no-llm] [--force] [--] [args...]`

Build and run the project in one step. Equivalent to
`axon build` followed by executing the binary. Use `--` to separate application flags from
Axon options, as in `axon run -- --verbose input.txt`.

| Flag | Description |
|------|-------------|
| `--no-llm` | Disable LLM fallback for intent expansion |
| `--force` | Force a full rebuild, ignoring the cache |

```console
axon run
```

### `axon expand <file> [--no-llm]`

Expand a `.intent` file to `.synapse` source and print
it to stdout. Does not compile the result.

| Flag | Description |
|------|-------------|
| `--no-llm` | Disable LLM fallback (templates only) |

```console
axon expand examples/intent/modules/math.intent
axon expand examples/intent/modules/math.intent --no-llm
```

To compile the expanded output:

```console
axon expand src/main.intent > main.synapse
cortex compile main.synapse -o main
```

## Build Cache

Axon maintains a build cache in `.synapse-cache/`
inside the project directory. The cache stores:

- SHA-256 hashes of source files and output artifacts
  in `manifest.toml`
- Cached intent expansions in `expanded/`

Axon skips a native build when the selected entry, project
identity, expansion mode, source files, import resolution and
executable still match the last successful build. Projects
using Rust crates defer dependency checks to Cargo.

Expansion records include the full entry path, inputs and all
generated modules. A change to the Intent expansion rules invalidates
older Intent expansions and binaries. The first rebuild may call the
model again. A check can populate the expansion cache.
Only a successful build updates the binary manifest. Use
`--force` to clear both caches before building.
