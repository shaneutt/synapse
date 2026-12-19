# Intent Examples

`.intent` files describe program logic at a higher level
than `.synapse`. The intent layer expands structured
capability descriptions into valid Synapse code, either
via built-in templates or via the `claude` CLI.

## Examples

| File | Capabilities | Pipelines | Description |
|------|-------------|-----------|-------------|
| `math.intent` | factorial, fibonacci | none | Basic recursive arithmetic |
| `lists.intent` | sum, length, reverse | none | Core list operations |
| `algorithms.intent` | gcd, power | none | Classic algorithms |
| `statistics.intent` | sum, length, max, min | none | Aggregate list statistics |
| `number_theory.intent` | gcd, power, factorial, fibonacci | none | Combined numeric algorithms |
| `list_processing.intent` | double, filter, reverse, length | double_then_count | List transforms with pipeline |
| `data_pipeline.intent` | sum, length, double, filter, reverse, max, min | filter_double_sum, filter_then_reverse | Multi-stage data processing |

## Expanding an Intent File

Build axon first:

```console
cargo build --release
```

Expand to `.synapse` source:

```console
./target/release/axon expand examples/intent/modules/data_pipeline.intent --no-llm
```

This prints the generated Synapse code to stdout. To
check the generated math module, save it to a file.

```console
./target/release/axon expand examples/intent/modules/math.intent --no-llm > math.synapse
./target/release/cortex check math.synapse
```

## Template Expansion (Deterministic)

The expander recognizes 11 common patterns by matching
[complete phrases](../../docs/intent.md#built-in-templates)
and checking the declared input and output types.

| Example phrases | Template |
|-------------------|----------|
| `factorial` | Recursive `match 0 -> 1, n -> n * f(n-1)` |
| `fibonacci`, `fib` | Linear recursion for indices 0 through 92, returning -1 outside this range |
| `sum` | Recursive list fold adding elements |
| `length`, `count` | Recursive list fold counting elements |
| `reverse` | Accumulator-based list reversal |
| `map double over list` | Double each integer |
| `filter positive values from list` | Keep integers greater than zero |
| `gcd`, `greatest common divisor` | Euclidean algorithm with modulo |
| `power`, `exponent` | Recursive exponentiation |
| `max`, `maximum` | Helper-based list scan for largest |
| `min`, `minimum` | Helper-based list scan for smallest |

Template expansion is fully deterministic: same input
always produces the same output.

## LLM Expansion (For Novel Patterns)

LLM expansion is implemented via the `claude` CLI. When
no template matches and `--no-llm` is not set, the
expander calls Claude to generate the function body.
The LLM output is validated through cortex before being
accepted. A program gets one correction with compiler feedback.
An unused correction can go to a failing inline example with
`axon test --repair`.

## Syntax Reference

```
module <name>:
  capability <name>:
    input: <Type> <param> [, <Type> <param>]*
    output: <Type>
    intent: <verb phrase describing what to compute>

  pipeline <name>:
    <step>(<args>) -> <step>(<args>) [-> ...]
```

Types: `Int`, `Bool`, `String`, `List<Int>`,
`List<Bool>`, `List<String>`

See [`docs/intent.md`](../../docs/intent.md) for the
full intent specification and
[`docs/language.md`](../../docs/language.md) for the
Synapse language reference.
