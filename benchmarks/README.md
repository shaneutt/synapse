# Paired generation benchmark

The experiment asks which step improves behavioral correctness for a single
pinned model and toolchain. The [comparison report](report.md) covers
offline controls and outstanding measurements.

Python 3.11+ and the workspace toolchain suffice
for the offline controls. Run from the repository root.

```console
python3 -B -m benchmarks.protocol
python3 -B -m unittest benchmarks.test_suite
python3 -B -m benchmarks.verify --pilot
python3 -B -m benchmarks.verify
```

The full check includes the pilot. It builds the Axon benchmark example with
locked offline Cargo dependencies and compiles **trusted code** from this
repository. It never contacts a provider. Use only reviewed inputs with the
example binary. This is a protocol check and supplies no model measurements.

## Splits and tasks

Develop prompts and calibrate budgets only on the five pilot tasks. They
include the positive and negative filters on `[-2, 0, 3]`, a two-stage
pipeline, a CLI and an API composition. Keep this filter family out of
evaluation. Only pilot descriptions and reference responses are eligible
development pairs in `training_examples()`. Never use held-out tasks, their
variants or any hidden examples for training. The cases are published for
reproducibility. Keep the repository, test oracle, controls and other runs
inaccessible to the model and to generated code. A future model trained
on this repository needs a fresh acceptance set.

The 36 held-out tasks have three families of 12.

- [Lists](lists.py) include six fully templated requests and six without
  template matches. They exercise order, repeated values, empty inputs,
  boundary changes and composition.
- [CLIs](applications.py) exercise the real application wrapper. A return
  value is printed with a newline. Argument and environment errors exit 1
  with exact stderr. Ordinary execution exits 0.
- [API tasks](applications.py) supply local modules. Six original requests
  have one requirement change each, linked by `edit_of`. Evaluate each
  independently, then compare the matched results. Keep every `cluster`
  together in splits and when estimating uncertainty.

[The suite](suite.py) derives prose and structured Intent from each contract.
Both paths receive identical public examples and available APIs. Local
module implementations are trusted fixtures. For direct Rust, the example's
`module` mode emits those same definitions and `wrapper` emits Cortex's
application driver. Aliasing `candidate::run` to `synapse_main` supplies
the entry. All paths use owned scalars or lists of signed 64-bit integers.
Inputs are small and operations stay within integer bounds.

Every task has a reviewed Synapse implementation, a deliberately incorrect
variant and literal expectations independent of both programs. Both must
pass all public examples. Only then does [verification](verify.py) replace
the public test cases in a private replay project and rerun without a
provider. Every reference must pass, and every mutant must fail with an
actual mismatch. Compilation failures, timeouts and crashes cannot validate
a negative control. The pilot inspects real generation and repair prompts
for leakage, including after compiler and public-example failures.

## Prespecified comparison

| Path | Input | Output |
| --- | --- | --- |
| A | Prose | Direct Rust |
| B | Structured Intent | Direct Rust |
| C | Structured Intent | Model-only Synapse, then Rust |
| D | Structured Intent | Normal template-first Synapse, then Rust |

[The schedule and scoring rules](protocol.py) rotate path order over three
fresh repetitions. Disable generation reuse across runs. Schedule A, B and
C for all 36 tasks and D only for the six templated tasks, giving 342 runs.
For a full D comparison reuse C on a task only when the actual trace and
routing checks establish identical model calls. Report replay separately.

Stop at the first complete program that passes compiler, API and public
checks. Allow one shared repair for an eligible compiler or public failure.
No hidden results enter selection or feedback. Record every failure,
including missing programs and timeouts. Score the first attempt and the
selected final attempt separately. Invalid attempts score zero. A valid
attempt earns one only when every hidden case passes. Missing evidence
for a selected program invalidates the record.

[The budget and decision criteria](policy.toml) are provisional
until pilot calibration. Each path has up to three calls, 65,536 input tokens,
8,192 output tokens and 180 seconds in total, including repairs. Allow five
seconds per case. Validate usage accounting and completion in a separate
pilot before spending a measured budget. Record unknown usage as unknown.

Average final correctness over three runs per task. Compare B against A, C
against B and D against C, overall and by family. Bootstrap paired task
differences in whole clusters using 10,000 samples and seed 1701. Require a
gain of at least five percentage points with the lower endpoint of a
two-sided 95% interval above zero. Accept at most 1.20 times the baseline
cost per correct program and 1.25 times its mean end-to-end run latency.
Include all failures and repairs in totals. Missing usage or an undefined
ratio precludes a recommendation based on these thresholds. Report first
attempts, variability across repeats, edit regressions and replay separately.

## Freeze

The checked-in [manifest](freeze.json) binds source inputs, rendered tasks,
prompts, controls, budgets, selection, schedule and scoring.
The embedded language guide is part of the prompt. Benchmark guides
and result files remain outside the freeze. Pin model,
toolchain, runner and adapter source hashes and settings separately with
each measurement. Repeat controls when changing executable inputs. Record the
verified digest in every result and reject changed inputs. After a justified
pilot adjustment, review the protocol and regenerate the manifest explicitly
with `python3 -B -m benchmarks.protocol --write`. Recheck the diff and rerun
all controls before measurement. Never overwrite the freeze associated with
a measured run or combine results across revisions.

## Execute the schedule

See [Running the comparison](running.md) for the Linux sandbox, offline
controls, explicit live opt-in, required pilot, resumable logs and replay.
[Provider configuration](providers.md) covers adapter inputs and usage.

## Analyze one complete log

Run [the analyzer](analyze.py) from the repository root. Keep reports
beside the raw log and its artifacts in the private results directory.

```console
python3 -B -m unittest benchmarks.test_analyze
study=~/synapse-study
python3 -B -m benchmarks.analyze "$study/results.json" > "$study/decision.md"
python3 -B -m benchmarks.analyze "$study/results.json" --json > "$study/analysis.json"
```

The Markdown note covers each family and the full suite. The JSON adds
per-task results, first and final failure counts, provenance and the
decision policy. The analyzer checks the frozen schedule through
`runner.load_results` and never executes candidates or contacts a provider.
Keep the original logs from a trusted runner. The checks establish internal
consistency and cannot authenticate a log's origin.

Each task contributes its proportion correct over all three repetitions.
For each pair, subtract the second path from the first within a task.
Resample whole clusters with replacement, retaining every task in each
drawn cluster. Average the paired differences over the sampled tasks.
The interval endpoints are the nearest sample quantiles at the two tails.
A single cluster has no interval. Use family results to guide further
investigation. The intervals are pointwise and comparisons can overlap.

Cost per correct divides total cost by final passes. Latency averages all
runs through scoring. D includes C repeats only with verified matching
traces. Any unverified route omits D for the affected comparison scope.
Reused runs count toward D's estimates and incur no additional spend.
A mixed task has both passes and failures on fresh repeats. An edit
regresses when the original passed and the edit failed on the same
repeat number. Replay matches include reproducible failures.

Only held-out measurements with complete accounting, routes and defined
ratios can suggest an overall path. The three primary comparisons above
use the frozen criteria. The following interpretation also checks C and D
against direct Rust and D against B to avoid crediting a path solely for
recovering from a weaker intermediate step.

- Prefer D if D over C and D over A qualify and the template gain supplies
  more than half of the total D gain over A.
- Otherwise prefer C if C over B and C over A qualify.
- Prefer B if B over A qualifies and both C and D have upper interval
  endpoints below the worthwhile gain over B.
- Keep A if each alternative's upper endpoint against A is nonpositive,
  A costs less per correct than each and A stays within the latency cap.
- Defer when none applies. Add fresh tasks where uncertainty remains.

For eligible comparisons, the next failure category is the most frequent
final reason on the preferred path. When no path qualifies, count all
scheduled runs once. Use this as a starting point for investigation. A
mismatch alone cannot distinguish logic errors from ambiguous requirements.
Controls, pilots and incomplete comparisons make no recommendation about
models or failure priorities.

## Compare a local model

Use [the offline local provider](local.md) to measure a supplied GGUF
on the same schedule and compare the hosted model's preferred path.
