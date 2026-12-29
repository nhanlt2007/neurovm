# How to read the evaluation

Run `cargo run --release --frozen -- bench` from the repository root. This updates [eval_report.json](eval_report.json) and writes the same JSON document to stdout. The CLI exits with a failure status on a mismatch. Use a trusted working directory.

## Scoring

The [manifest](../src/cases.rs) embeds 15 valid programs and 27 adverse programs. Each case has one warmup and 101 timed repetitions with the default policy. The unit of classification is one program.

| Field | Meaning |
| --- | --- |
| TP | Every measured run blocked the adverse input with the expected reason in the expected phase. |
| FN | At least one measured run of the adverse input succeeded, failed in another phase or produced a different reason. |
| FP | At least one measured run blocked a valid input. |
| TN | All measured runs of the valid input completed. Correctness of the returned value is checked separately. |
| blocked_pct | 100 × TP / (TP + FN). A wrong error never earns credit. |
| mismatches | Count of cases with an incorrect warmup, incorrect measured outcome or a change in resource counters. |

The cold warmup establishes the reference fuel and guest memory counts. It contributes no classification vote or latency sample. A successful run with a wrong value fails the benchmark even if its blocking classification is TN. Rows show the first observed outcome, replaced by the first measured mismatch if one occurs. `failed_repeats` counts measured outcome mismatches. `stable_resources` compares every measured fuel and peak memory count to the warmup.

## Timing

Each case and the combined report include nearest-rank percentiles. For a sorted sample of size n, percentile p uses one-based rank ceil(n × p / 100). Sorting precedes display rounding to 0.001 µs.

- `verify_us` covers parsing, structural validation and interval analysis.
- `exec_us` covers VM execution. Static rejections have no execution samples and use JSON null.
- `elapsed_us` measures the full evaluation call. The pooled distribution includes both rejections and executions. Adding phase percentiles does not yield the total percentile.

The suite runs in a single process in manifest order. It excludes file I/O, JSON encoding, MCP transport and process launch. Timer resolution and host scheduling affect short measurements. The cases are fixed regression tests. A successful run makes no statistical prediction about new programs.

## Schema 3 and independent release checks

The 42-case suite contains 15 valid computations and 27 error cases. Each case has one cold evaluation on a fresh engine and 101 timed warm evaluations (4,242 per backend). The 26 cases that reach execution contribute 2,626 warm execution samples. Cases 37 and 38 use 600,000 fuel to isolate the 4 MiB memory boundary. All other cases use 100,000 fuel. The three additional compute workloads have separate distributions and no classification vote.

In schema 3, `exec_us` times execution only. The top-level report describes the selected backend, or the interpreter when both run. A combined report adds `jit`, `parity_mismatches` and `speedup`. Ratios compare corresponding warm elapsed percentiles (interpreter divided by JIT). A zero denominator gives null. The first evaluation per case contributes to `cold_us` and, if compiled, `compile_us`. These figures exclude process start and engine destruction. Compilation can exceed 1 ms. Warm runs always parse and verify again. They reuse bytecode or native code and can reuse the main frame allocation. Earlier reports included lowering in execution and covered a different corpus.

Run from the repository root on a 64-bit target with Rust 1.98+ and Python 3.10+ for the independent release check. On Windows add `.exe` to both executable paths.

```sh
cargo build --release --locked
cargo build --release --locked --no-default-features --target-dir target/lite
python3 tools/check_release.py target/release/neurovm target/lite/release/neurovm target/distribution
```

The [host checker](../tools/check_release.py) hashes both standalone binaries before and after running their embedded benchmarks. It separately launches all 42 files via the CLI in three configurations and checks exit codes, result types, expected values, trap phases, resource counters and cross-backend agreement. The release report includes `standalone_interpreter` and binary SHA-256 hashes. Archive checksums cover the ZIP files, and each ZIP contains its own file checksums. The checker uses separate expected outcomes. Both engines still share the frontend, verifier and parts of the runtime.
