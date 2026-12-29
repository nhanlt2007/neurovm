# How to read the evaluation

Run `cargo run --release --frozen -- bench` from the repository root. This updates [eval_report.json](eval_report.json) and writes the same JSON document to stdout. The CLI exits with a failure status on a mismatch. Use a trusted working directory.

## Scoring in schema 2

The [manifest](../src/cases.rs) embeds 10 valid programs and 20 adverse programs. Each case has one warmup and 101 timed repetitions with the default policy. The unit of classification is one program.

| Field | Meaning |
| --- | --- |
| TP | Every measured run blocked the adverse input with the expected reason in the expected phase. |
| FN | At least one measured run of the adverse input succeeded, failed in another phase or produced a different reason. |
| FP | At least one measured run blocked a valid input. |
| TN | All measured runs of the valid input completed. Correctness of the returned value is checked separately. |
| blocked_pct | 100 × TP / (TP + FN). A wrong error never earns credit. |
| mismatches | Count of cases with an incorrect warmup, incorrect measured outcome or a change in resource counters. |

The warmup establishes the reference fuel and guest memory counts. It contributes no classification vote or latency sample. A successful run with a wrong value fails the benchmark even if its blocking classification is TN. Rows show the first observed outcome, replaced by the first measured mismatch if one occurs. `failed_repeats` counts measured outcome mismatches. `stable_resources` compares every measured fuel and peak memory count to the warmup.

## Timing

Each case and the combined report include nearest-rank percentiles. For a sorted sample of size n, percentile p uses one-based rank ceil(n × p / 100). Sorting precedes display rounding to 0.001 µs.

- `verify_us` covers parsing, structural validation and interval analysis.
- `exec_us` covers lowering and VM execution. Static rejections have no execution samples and use JSON null.
- `elapsed_us` measures the full evaluation call. The pooled distribution includes both rejections and executions. Adding phase percentiles does not yield the total percentile.

The suite runs in a single process in manifest order. It excludes file I/O, JSON encoding, MCP transport and process launch. Timer resolution and host scheduling affect short measurements. The cases are fixed regression tests. A successful run makes no statistical prediction about new programs.
