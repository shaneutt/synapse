# Running the comparison

Use a disposable Linux machine with the tools and isolation described in
[Benchmark providers](providers.md). Run from the repository root with
Python 3.11 or newer. The two example binaries must match the checkout.

## Check the harness offline

```console
cargo build --offline --locked -p axon --example benchmark --example compare
python3 -B -m benchmarks.protocol
python3 -B -m unittest benchmarks.test_runner benchmarks.test_transport
python3 -B -m benchmarks.runner --control --split pilot ~/synapse-pilot-check
python3 -B -m benchmarks.runner --control --split heldout ~/synapse-suite-check
```

These commands use fixtures only. The [Rust controls](controls.py) and
reviewed Synapse sources exercise the same compilation, selection, hidden
scoring and replay machinery as a measurement. A control requires every
first attempt and replay to pass, with matching routes for D reuse. Logs
have `kind: control` and cannot serve as evidence of model performance.
The controls use synthetic zero token counts.

## Measure one pinned model

Live calls can incur charges. Configure a trusted adapter, check the account
limits, pin a specific model revision and obtain spending approval first.
Keep all credentials out of the arguments. The adapter command goes last.
For example, with a pinned provider command in `$ADAPTER` and a specific
model ID in `$MODEL`, run the development split first.

```console
python3 -B -m benchmarks.runner --live --split pilot --model "$MODEL" \
  ~/synapse-pilot --provider "$ADAPTER"
```

Check the pilot for accurate usage, provider errors and exhausted budgets.
The runner requires matching settings, a complete schedule, no interrupted
runs, provider failures, budget overruns or final timeouts, and at least one
complete C pipeline that passes public checks. Revisit the [freeze](README.md)
after any calibration change. Reserve the held-out suite for measurement.

```console
python3 -B -m benchmarks.runner --live --split heldout --model "$MODEL" \
  --pilot ~/synapse-pilot/results.json ~/synapse-study --provider "$ADAPTER"
```

The output directory must be new or private to the current user, outside
the checkout. Repeating the command resumes the same schedule. Only one
writer may hold the directory lock. A provider failure saves a failed row
and stops the run. A request interrupted after reservation counts as a
failed run with unknown usage. Resuming proceeds to the next scheduled run
without requesting another answer for the interrupted one. Preserve the
entire directory privately. Use a fresh directory for a new experiment.

## What each run measures

A and B use the [frozen Rust prompts](suite.py). The runner compiles a
candidate module against all required public signatures, including every
pipeline step. C and D use [Axon's offline bridge](../axon/examples/compare.rs)
with templates disabled and enabled respectively. The bridge expands
from scratch with responses received so far and exports only the next
unanswered prompt. This reconstructs in-progress compiler state without
extra model calls or expansion reuse. It has no live provider.

Every path uses the same native compiler options, forbids unsafe Rust,
and uses the actual Cortex CLI wrapper and local API implementations.
No Cargo dependencies can be supplied. List drivers take only the current
input as arguments. The parent compares the exact status and streams for
each case, including application argument errors. Expected hidden outputs
stay outside the candidate filesystem.

Compiler and public failures share one correction. Axon provides its own
compiler feedback for invalid Synapse. For other public failures the
runner supplies a bounded compiler diagnostic or the failed public example
and failure type. Rust replacements cover the whole module. Synapse
replacements target the first generated declaration, preserving any other
pipeline step. Templates receive no model repair. Once a program passes
public checks, selection ends. Hidden failures can never trigger another
call. CLI cases, list cases and replays all use new processes.

## Reading results

`results.json` contains the verified freeze, model, adapter, toolchain and
runner fingerprints and the ordered `runs`. Use
`benchmarks.runner.load_results(path)` to check the complete file. Every
run includes its scheduled identity, attempt and final scores, public
selection, hidden verdicts and reasons for failure. `calls` records each
transport request, including repairs, prompt and response digests, usage
and latency. Costs are in millionths of a US dollar. Missing measurements
are null. Optional per-call metrics include startup in milliseconds and
peak resident memory in KiB. Raw responses and selected Rust files live
beside the log under their SHA-256 digests.

`latency_ms` covers generation through scoring, including corrections.
For each selected program the harness separately recompiles the saved
Rust sources and reruns both suites. `replay_ms` measures this extra work.
`replay_passed` reports correctness. `replay_matched` records whether the
verdicts reproduced, including reproducible failures. Unselected programs
have no replay. Neither replay nor the route audit affects selection.

For each non-template C run the harness repeats the same expansion
offline with templates enabled. Only identical routing, request, response
and outcome traces allow `reuse_d`. The two traces are saved as `trace`
and `auto_trace` on a match. These are compiler events. Count paid
requests and tokens from `calls` alone. For a template-only run this list
is empty, with zero measured cost.
