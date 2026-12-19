# Synapse project guide

## Test an Intent module offline

Use a Unix shell with a native linker, Cargo and `rustc` on `PATH`. The
[workspace](../Cargo.toml) declares Rust 1.85.0 as its minimum. Start at
the repository root. If the locked dependencies are missing, run
`cargo fetch --locked` once while connected. The rest of this example
needs no network, model or credentials.

```sh
cargo build --workspace --locked --offline
repo="$PWD"
export PATH="$repo/target/debug:$PATH"
demo="$(mktemp -d)"
cp -R examples/positive_totals "$demo/project"
cd "$demo/project"
```

[This project](../examples/positive_totals/synapse.toml) points Axon at
[`src/main.intent`](../examples/positive_totals/src/main.intent). The
`keep_positive` capability discards zero and negative values. The `total`
capability adds the remaining integers. Both use
[built-in templates](intent.md#built-in-templates). The pipeline passes
the first result to the second capability.

```text
  pipeline positive_total:
    keep_positive(xs) -> total(matches)
    examples:
      - positive_total([-2, 0, 3, 1, 3]) -> 7
      - positive_total([-5, 0]) -> 0
```

The first input leaves `[3, 1, 3]`, so both copies of 3 contribute.
A sum alone cannot detect reordered values or an extra zero. The
[filter property](../examples/positive_totals/examples.toml) checks
the entire filtered list on two fixed inputs and eight samples from
seed 42.

```sh
axon check --no-llm
axon test --no-llm --fresh --trace "$demo/fresh.toml"
axon test --no-llm --trace "$demo/cached.toml"
axon test --replay --trace "$demo/replay.toml"
```

Each test should print `14 examples passed` for the four inline examples
and ten filter inputs. The module needs no `main`. Axon compiles a temporary
test executable on every run. Inspect the three [traces](cli.md#axon-expand-file-options)
in `$demo`. Each has `candidate_calls = 0`. Use new trace filenames if you
repeat the commands.

| Message | Code under test |
| --- | --- |
| `fresh expansion` | Axon expanded both capabilities again. The trace names the `filter_positive` and `sum` templates. |
| `expansion cache hit` | The checked expansion matches the current inputs and settings. |
| `replaying saved expansion` | Axon rechecked the last passing expansion for this entry against the current project. |

### Change an expectation

In the temporary copy of `src/main.intent`, change the pipeline's expected
`7` to `6`. Run the following commands separately.

```sh
axon check --no-llm
axon test --replay
```

The static check still succeeds because `6` is an `Int`. Replay exits
with an error showing the changed case and `actual 7`. The failed replay
leaves the saved expansion intact. Restore `7` and repeat
`axon test --replay` to see all 14 pass again.

### What a pass means

- **Compiler checks.** Intent validates example names, argument counts,
  literal types and conflicting expectations. The compiler checks pipeline
  connections, expanded code and function signatures.
- **Executed behavior.** [`axon test`](cli.md#axon-test-options) compares
  the actual results on the supplied inputs. The filter checks exercise
  membership, order and duplicates. Passing says nothing about an untested
  input, such as a list whose total overflows.
- **Prose.** The compiler checks capability names in application
  `properties:` but does not prove the described actions. Write
  [application cases](cli.md#application-cases) to check specific
  arguments, environment values, output and exit status.

Return to the repository root. Run the
[offline project regressions](../axon/tests/projects.rs) to exercise
wrong results, stale expansions, repairs and CLI errors with local fixtures.

```sh
cd "$repo"
cargo test --offline --locked -p axon --test projects
```

See the [benchmark report](../benchmarks/report.md) for the separate
checks of the comparison harness and the limits of the evidence.

## Optional weather application

The next example uses the `claude` CLI to expand an Intent application.
It can send the prompt to a provider and incur charges. Inspect the
generated code before running it. The program uses `curl` to contact
wttr.in.

### Describe the application

The example in `examples/intent/applications/app_weather.intent`
declares the city argument and the builtins it needs.

```
application weather:
  args:
    positional: city String
  capabilities:
    builtins: import
  intent:
    description: fetch today's weather report for the given city from wttr.in and print it to stdout
    properties:
      - uses builtins to fetch weather data via http_get
      - uses builtins to build the URL via concat
      - uses builtins to print the result
```

### Expand to Synapse

```console
axon expand examples/intent/applications/app_weather.intent > weather.synapse
```

Axon asks the `claude` CLI to generate the application.
The prompt includes the language spec, built-in signatures,
arguments and intent. Cortex checks the output and the
expander verifies the signature of `main`. An invalid response
gets one correction with the compiler diagnostic. The application
shares that allowance with all its generated modules.

One possible expansion follows.

```synapse
import builtins

function build_url(String city) -> String
  value base = concat("https://wttr.in/", city)
  returns concat(base, "?format=3")

function fetch_weather(String city) -> String
  value url = build_url(city)
  value body = http_get(url)
  returns body

function main(String city) -> Int
  value result = fetch_weather(city)
  value _ = print(result)
  returns 0
```

Three functions with correct types:
- `build_url`: pure string work using `concat`
- `fetch_weather`: calls `http_get` (returns String)
- `main`: wires it together, calls `print` (returns
  the integer 0)

### Emit Rust

```console
cortex emit weather.synapse
```

Cortex transpiles the `.synapse` to valid Rust:

```rust
fn __builtin_http_get(url: String) -> String {
    match std::process::Command::new("curl").args(["-s", "--", &url]).output() {
        Ok(output) if output.status.success() => String::from_utf8(output.stdout).unwrap_or_default(),
        _ => String::new(),
    }
}

fn build_url(city: String) -> String {
    let base = format!("{}{}", "https://wttr.in/".to_owned(), city);
    format!("{}{}", base, "?format=3".to_owned())
}

fn fetch_weather(city: String) -> String {
    let url = build_url(city);
    let body = __builtin_http_get(url);
    body
}

fn synapse_main(city: String) -> i64 {
    let result = fetch_weather(city);
    let _ = { println!("{}", result); 0_i64 };
    0_i64
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 1 {
        eprintln!("usage: <program> <city>");
        std::process::exit(1);
    }
    let city = args[0].clone();
    let result = synapse_main(city);
    println!("{result}");
}
```

Key details:
- `http_get` emits a `curl -s` subprocess call
- `concat` emits `format!("{}{}", ...)`
- `print` emits `println!`
- Cortex infers from `main(String city)` that `city`
  is a positional CLI arg and generates arg parsing
- The Synapse `main` is renamed to `synapse_main`;
  the Rust `main` handles args and calls it

### Compile

```console
cortex compile weather.synapse -o weather
```

Cortex streams the emitted Rust to `rustc` through standard input.
Concurrent compilations use independent streams.

### Run the weather program

```console
./weather Seattle
```

Output:

```
seattle: ⛅  +53°F
0
```

The binary parses "Seattle" from the command line,
builds the wttr.in URL, fetches the weather via curl,
and prints the result followed by the integer returned by `main`.

### Using `axon build` (Project Mode)

For a project-based workflow, create a directory with
`synapse.toml`:

```toml
[project]
name = "weather"
version = "0.1.0"

[build]
entry = "src/main.intent"
```

Place the `.intent` file at `src/main.intent`, then:

```console
axon build
axon run Seattle
```

### Where Files End Up

With `axon build`, every intermediate artifact is
written to `target/`:

```
weather-project/
  synapse.toml
  src/
    main.intent               # your source
  target/
    synapse/
      main.synapse            # expanded .synapse
    rust/
      src/
        main.rs               # emitted Rust
    bin/
      weather                 # compiled binary
  .synapse-cache/
    manifest.toml             # hashes for incremental builds
    expanded/                 # checked expansions
    passed/                   # last passing expansion per tested entry
```

Each intermediate is inspectable:
- `target/synapse/main.synapse`: the generated
  Synapse functions
- `target/rust/src/main.rs`: the emitted Rust with arg
  parsing, `http_get` implementation, etc.
- `target/bin/weather`: the final executable

### The Full Pipeline

```
app.intent
  -> [claude: expand] -> target/synapse/main.synapse
  -> [cortex: emit] -> target/rust/src/main.rs
  -> [rustc: compile] -> target/bin/weather
```

A matching [expansion cache entry](cli.md#build-cache) lets a project
build reuse the checked source without calling the model. The standalone
`axon expand` command always bypasses this cache.

### Replay a tested program

After adding [application cases](cli.md#application-cases) or
[typed examples](intent.md#typed-examples), run `axon test`.
A successful run saves the checked expansion and generated modules.
Use `axon test --fresh` to try another expansion. If it fails,
`axon test --replay` can still run the last passing expansion
against today's examples and dependencies without a model.

For generated capabilities,
[`axon test --repair`](cli.md#repair-a-generated-capability)
lets a failed inline example use the same correction allowance.
Axon reruns the entire suite against the new code.
