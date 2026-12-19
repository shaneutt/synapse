# Benchmark providers

The benchmark separates the trusted model command from compilation and execution.
Only run adapters and compiler tooling you trust. Generated programs run in a
disposable directory with a read-only view of their files. The Linux runner
requires bubblewrap with user and network namespaces, `--disable-userns` and
`--json-status-fd`, util-linux `prlimit`, a merged `/usr`, Python 3.11 or newer,
and a Rust toolchain. It fails if it cannot start this isolation.

The runner exposes system tools and libraries under `/usr`, a private temporary
filesystem and the current case directory. Only the compiler and the trusted
bridges can write to that directory. The child has no host home directory or
network interface to external services. The harness limits output, file size,
address space, process count, CPU time and wall time. Use a dedicated, disposable
machine for live evaluations. These controls still share a kernel and do not
prevent all resource contention or dishonest submissions.

## One call

The [transport](transport.py) starts a fresh trusted command for each request
in an empty temporary directory. Supply an executable and its arguments.
Paths to the executable, script and model files are resolved before changing
directory. The adapter receives credentials only through the provider's normal
environment and user configuration. Never put secrets in command arguments,
test cases or output. The runner fingerprints the adapter and its file arguments.

The request is one JSON object on standard input containing `model`, `prompt`,
`max_input_tokens` and `max_output_tokens`. Respond with one UTF-8 JSON object
on standard output. For example,

```json
{"model":"example-pinned-model","text":"...","input_tokens":120,"output_tokens":31,"cost_microusd":null}
```

Use the exact requested model and report actual usage. Return a nonzero status
for a provider error. Missing or malformed counts, model changes and provider
failures stop the experiment. The harness rejects over-budget responses
after receipt. Token limits on scored output cannot cap the provider's bill.
Use a separate provider spending limit before starting a paid run.

## Claude Code

Pass `python3 -I benchmarks/claude.py /absolute/path/to/claude` as the adapter
command with a specific model ID. The [adapter](claude.py) requests one
noninteractive answer with tools, session persistence and customizations
disabled. Use an account with the intended billing settings. The
[CLI configuration](https://code.claude.com/docs/en/env-vars) limits the
requested output and the adapter counts cache reads and writes as input.
The [reported dollar cost](https://code.claude.com/docs/en/headless)
is an estimate. Unavailable cost stays unknown. Check the pinned client in a
pilot before using any measurement, including that it reports exactly one
matching model. The test suite uses a local stand-in and makes no live calls.
