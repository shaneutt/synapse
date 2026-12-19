# Compare an unchanged local model with the hosted baseline

Use the [runner prerequisites](running.md) on the intended Linux machine.
Check the [adapter](llama.py) with a stand-in first. This exercises a real
isolated server, compiler, hidden checks and replay using synthetic data.

```console
python3 -B -m unittest benchmarks.test_local
```

## Collect measurements

Supply a trusted, self-contained CPU build of [llama-server] and a single
approved GGUF with a compatible chat template. Use executables that work
with the standard libraries under a merged `/usr`. Verify both files
against independent checksums and keep them immutable throughout. Record
the exact model revision and quantization in `MODEL`. The provider hashes
the adapter command and file contents, including the server and weights.
It records the CPU model when available, logical CPUs in the affinity mask,
physical RAM, architecture and kernel. Keep a separate note of resource
limits and machine load. Run both providers on the same hardware.

Each call starts the client and server together inside a new bubblewrap
network namespace. Only private loopback connects them. The adapter
mounts the model and executable read-only, has no host home or credentials
and makes no downloads. Keep study files and private data outside `/usr`.
Use only trusted software on a disposable machine with sufficient RAM.
There is no GPU offload, warm session or host service fallback.

Optionally specify all four local requirements in a JSON file before the
pilot. For example, these illustrative values require 90% final correctness,
mean latency at most 60 seconds, startup at most 10 seconds per call and
at most 8 GiB peak server RSS.

```json
{"min_final_rate":0.90,"max_mean_latency_ms":60000,"max_startup_ms":10000,"max_peak_rss_kib":8388608}
```

Set `SERVER`, `GGUF`, `MODEL` and `LIMITS` explicitly. Omit `--limits` in both
commands for descriptive results only. After the pilot, set `HOSTED` to
a trusted hosted measurement's held-out `results.json`. Check its
[decision](README.md) before proceeding.

```console
pilot=~/local-pilot
study=~/local-study
python3 -B -m benchmarks.local run "$pilot" --live --split pilot \
  --server "$SERVER" --gguf "$GGUF" --model "$MODEL" --limits "$LIMITS"
python3 -B -m benchmarks.local run "$study" --live --split heldout \
  --server "$SERVER" --gguf "$GGUF" --model "$MODEL" --limits "$LIMITS" \
  --pilot "$pilot/results.json" --hosted "$HOSTED"
python3 -B -m benchmarks.local compare "$HOSTED" "$study/results.json" > "$study/comparison.json"
```

The pilot and held-out commands must use identical settings. The second
command runs the full frozen schedule of 342 runs to preserve its order,
scoring and D routing audit. Both logs must match the same frozen inputs,
runner and toolchain. Controls, pilots and deferred hosted decisions are
ineligible. Trust only logs of known origin. The checks cannot authenticate
a hosted provider or verify the machine used for the hosted baseline.

## Read the comparison

The JSON compares only the hosted decision's path. It includes first and
final correctness, failure counts, mean run latency through scoring and
a paired, cluster-bootstrap interval for the final correctness difference.
D uses C results only for verified matches. Template-only runs contribute
to correctness and latency with zero model calls.

Startup measures process launch through the first healthy response. OS
file caches may be warm. Peak resident memory covers the server process.
Call latency includes isolation and shutdown. These metrics summarize
calls with complete samples, including repairs. Check the coverage count.
Missing samples or unspecified limits leave `meets_local_limits` unknown.
Local monetary cost stays unknown. Meeting the four local limits alone
cannot establish a cost advantage or justify tuning.

Investigate failures on the separate pilot. Inspect saved responses and
compiler diagnostics for malformed syntax versus a wrong API or signature.
Trace mismatches against the public examples and review the requirement
for ambiguity before assigning a logic error. Counts alone cannot prove
a cause. If syntax dominates, try focused examples or grammar guidance on
development tasks first. Keep hidden results out of feedback and training.
Treat any changed prompt or guidance as a separate experiment.

[llama-server]: https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md
