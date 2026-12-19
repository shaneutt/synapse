# Synapse Weather App: Step-by-Step Guide

This guide shows how Axon and Cortex turn an Intent application
into a native executable. Expansion uses the `claude` CLI. Running
the result requires `curl` and contacts wttr.in.

## Step 1: The Application Intent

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

## Step 2: Expand to Synapse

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

## Step 3: Emit Rust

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

## Step 4: Compile

```console
cortex compile weather.synapse -o weather
```

Cortex streams the emitted Rust to `rustc` through standard input.
Concurrent compilations use independent streams.

## Step 5: Run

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

## Using `axon build` (Project Mode)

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

## Where Files End Up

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

## The Full Pipeline

```
app.intent
  -> [claude: expand] -> target/synapse/main.synapse
  -> [cortex: emit] -> target/rust/src/main.rs
  -> [rustc: compile] -> target/bin/weather
```

Three transformations. Every step deterministic except
the LLM call, which is cached (same input produces
same output on cache hit, skipping the LLM entirely).

## Replay a tested program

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
