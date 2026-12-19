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

### `axon test [options]`

Select an `.intent` entry in [`synapse.toml`](project-config.md).
Axon checks the expansion as it does for `axon check`, then compiles
a temporary executable. Each case runs in its own process with
a five-second timeout. Only run projects you trust.
The normal project executable and build manifest stay untouched.

For a module, Axon runs [typed examples](intent.md#typed-examples)
and [filter properties](#filter-properties) by calling each tested
capability or pipeline directly. The module can omit `main`. Axon
compares typed results, including order and duplicates in lists.
Printed output does not affect this comparison. A mismatched inline
example reports the source location, call, expected and actual results.

For an application, Axon runs the CLI wrapper and compares stdout,
stderr and exit status with the [application cases](#application-cases).
Crashes, timeouts, mismatches and missing examples all return a
nonzero Axon status for either kind of entry.

For an [offline walkthrough](guide.md#test-an-intent-module-offline),
build Axon and put it on `PATH`. From the repository root, run

```console
cd examples/positive_totals
axon test --no-llm
```

Expect `14 examples passed` for two calls each to `keep_positive` and
`positive_total` plus ten filter inputs. Omit `--no-llm` to allow model fallback.
Both modes can reuse a matching checked expansion. A cache hit
still compiles a temporary binary and runs every example.

| Flag | Description |
|------|-------------|
| `--no-llm` | Allow templates only. Applications are rejected |
| `--no-templates` | Bypass template matching |
| `--model <id>` | Request a specific Claude model. Conflicts with `--no-llm` |
| `--fresh` | Discard the checked expansion for this entry and generate again |
| `--repair` | Allow one correction for a failed inline example |
| `--trace <path>` | Create a new TOML generation trace, even on failure |
| `--replay` | Run the last passing expansion without generation options |

#### Repair a generated capability

```console
axon test --fresh --repair --trace attempts.toml
```

Each candidate gets one correction across all model calls. An invalid
response automatically uses it for compiler feedback. With `--repair`,
an unused correction can instead go to a capability that fails an
inline example. For a failing pipeline, Axon selects its first
model-generated step. The prompt identifies the failed example and
whether it produced a mismatch, crashed or timed out. Process output,
environment values and `examples.toml` stay out of feedback.

Axon keeps the other implementations, checks the complete replacement
and reruns every example and property, including earlier passes.
Template implementations never change. Transport failures, application
cases and filter properties cannot trigger a repair. `--repair` conflicts
with `--no-llm` and `--replay`.

The checked expansion retains the call count and spent allowance.
Running `axon test --repair` again on a cache hit uses no extra calls,
even if the correction was invalid. For separate first and final
measurements, run `axon test --fresh` first, save the checked record,
then use `axon test --repair` with the same inputs and model. Give
each run its own `--trace` file to identify compiler corrections and
count new calls. An initial compiler failure is visible in the trace
even when the correction passes.

#### Replay a passing expansion

Stay in the example project for these commands.

```console
axon test --no-llm --fresh
axon test --no-llm
axon test --replay
```

Axon reports a fresh expansion, a cache hit and a replay respectively.
After a successful test, try editing an expected value and repeating
the replay. Axon checks the saved code and generated modules against
the current declarations and dependencies and runs the current cases.
If the code is incompatible or the expectations have changed, replay
can fail. Missing or damaged replay data produces an error. Replay
never calls a model or updates the saved result.
Use `--trace` with replay to record the outcome. Replay excludes
`--no-llm`, `--no-templates`, `--model`, `--fresh` and `--repair`.

A new passing test replaces the replay record for that entry.
A failed attempt leaves it available. A candidate that type-checks
but fails tests can still be reused for checking or testing.
Use `--fresh` to request another candidate.

#### Filter properties

Put an optional `examples.toml` next to `synapse.toml`. The
[example project](../examples/positive_totals/examples.toml) already
includes this table to check `keep_positive` alongside the inline examples.

```toml
[[filter]]
function = "keep_positive"
predicate = "positive"
seed = 42
```

Each table names a capability or pipeline with one `List<Int>` input
and a declared `List<Int>` result. Choose `positive` or `negative`
to select values strictly above or below zero. Each check runs ten
inputs, including an empty list, a mixed list with duplicates and
eight samples generated from the nonnegative seed. Every result must
satisfy the predicate and include all matching elements in order,
with duplicates intact. Failures print the seed and the exact input.
Run the same command with the same seed to reproduce a failure.

#### Application cases

For an `.intent` application, use `[[application]]` tables instead.
For example, a program with a `--port Int` flag might have these cases.

```toml
[[application]]
args = ["--port", "9000"]
env = { HOST = "localhost" }
stdout = "9000\n"
stderr = ""
status = 0

[[application]]
args = ["--port"]
stdout = ""
stderr = "missing value for --port\n"
status = 1
```

`axon test` runs the compiled CLI wrapper and resolved modules in
the project directory. Applications still require model expansion or a
matching cache entry. `--no-llm` rejects applications. Cargo dependencies
must already be available offline.

Each case starts without inherited variables, with an isolated `PATH`
and no standard input. Set `env` explicitly for fixture values. For
example, use `env = { PATH = "fixtures/bin" }` with a local `curl` fixture
for `http_get`. Use only trusted projects and fixtures. These processes
are not sandboxed.

`args` and `env` default to empty. Supply all three expectations.
Axon compares UTF-8 bytes exactly, including trailing newlines, and
checks the numeric exit code. Cases in `examples.toml` stay out of
generation prompts. Use synthetic data because output mismatches
appear in diagnostics.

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

### `axon expand <file> [options]`

Expand a `.intent` file to `.synapse` source and print
the main program to stdout. Expansion type-checks the result, including
generated modules, without compiling a native binary. It never reads or
writes the expansion cache.

| Flag | Description |
|------|-------------|
| `--no-llm` | Disable model generation |
| `--no-templates` | Bypass templates even for supported operations |
| `--model <id>` | Pass this model ID to Claude. Conflicts with `--no-llm` |
| `--trace <path>` | Create a new TOML file with generation attempts |

```console
axon expand examples/intent/modules/math.intent
axon expand examples/intent/modules/math.intent --no-llm --trace templates.toml
axon expand examples/intent/modules/math.intent --no-templates --model "$MODEL_ID" --trace model.toml
```

Set `MODEL_ID` to the model identifier you want to evaluate. Without
`--model` the local Claude CLI selects its default. With both routes
disabled, a capability fails without calling Claude. Pipeline wiring
always uses the compiler.

The trace records the enabled routes and whether the command succeeded.
`candidate_calls` counts all provider invocations for the candidate,
including any saved history. `axon test --trace` uses the same format.
Each `[[attempts]]` table describes one selected template or provider
call during this invocation, including invalid responses and transport
failures. A correction includes `repair = "compiler"` or
`repair = "example"`.
It identifies the declaration, target kind, attempt number, route,
version, elapsed microseconds and outcome. An `accepted` fragment can
still fail when combined with other fragments.

Provider digests cover the exact prompt and raw response bytes, before
decoding or removing fences. Template digests cover the signature and
intent, then the emitted code. Digests use SHA-256. Unavailable fields
are omitted, including response hashes on transport failure and token
or cost data when unknown. Claude text mode reports no usage data.
A model ID records the requested identifier, which may be an alias.
The trace excludes prompts, responses and diagnostics. Keep it private
if declaration or model names are sensitive.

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
- Checked Intent expansions in `expanded/`
- Last passing expansions and test evidence in `passed/`, used only
  by `axon test --replay`

Axon skips a native build when the selected entry, project
identity, expansion mode, source files, import resolution and
executable still match the last successful build. Projects
using Rust crates defer dependency checks to Cargo.

Expansion records contain the full entry path, exact generated code,
source and import digests, project settings, compiler releases,
template and prompt versions, enabled routes and any requested model ID.
The new format invalidates older records and the first rebuild may call
the model again. Use `--fresh` if an unpinned
provider default changes. A check can populate the expansion cache.

Passing records also bind the test count to the entry with its inline
examples, the digest of any `examples.toml`, the emitted Rust and
executable hashes and the Cargo lockfile digest when applicable.
Cargo rebuilds the test executable offline against current dependencies,
including local path crates. Axon never skips tests based on a past pass.
Checksums detect corruption. Keep the cache private and use only trusted
projects because the records contain runnable source.

Only a successful build updates the binary manifest. Use
`--force` to clear the build manifest and automatic expansions before
building. This preserves replay records. Remove `.synapse-cache/`
to discard saved expansions and results altogether.

Rust callers constructing `CacheManifest` or `OutputHashes` directly
can use `..Default::default()` for new fields. A record missing
compiler or expansion identity will require a rebuild.
