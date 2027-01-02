# How to read the evaluation

Run `cargo run --release --frozen -- bench` from the repository root. This updates [eval_report.json](eval_report.json) and writes the same JSON document to stdout. The CLI exits with a failure status on a mismatch. Use a trusted working directory.

## Scoring

The [manifest](../src/cases.rs) embeds 15 valid programs and 27 adverse programs. Each case has 101 fresh-engine runs and 101 cached runs with the policy below. The unit of classification is one program.

| Field | Meaning |
| --- | --- |
| TP | Every measured run blocked the adverse input with the expected reason in the expected phase. |
| FN | At least one measured run of the adverse input succeeded, failed in another phase or produced a different reason. |
| FP | At least one measured run blocked a valid input. |
| TN | All measured runs of the valid input completed. Correctness of the returned value is checked separately. |
| blocked_pct | 100 × TP / (TP + FN). A wrong error never earns credit. |
| mismatches | Count of cases with an incorrect warmup, incorrect measured outcome or a change in resource counters. |

The first fresh-engine run also warms the retained engine and establishes reference fuel and guest memory counts. All fresh and cached runs count toward correctness. A successful run with a wrong value fails the benchmark even if its blocking classification is TN. Rows show the first observed outcome, replaced by the first measured mismatch if one occurs. `failed_repeats` counts warm mismatches or unexpected recompiles. `failed_cold_runs` counts incorrect cold outcomes or missing or unexpected phase timings. `stable_resources` compares every measured fuel and peak memory count to the warmup.

## Timing

Each case and the combined report include nearest-rank percentiles. For a sorted sample of size n, percentile p uses one-based rank ceil(n × p / 100). Sorting precedes display rounding to 0.001 µs.

- `verify_us` covers parsing, structural validation and interval analysis.
- `exec_us` covers VM execution. Static rejections have no execution samples and use JSON null.
- `elapsed_us` measures the full evaluation call. The pooled distribution includes both rejections and executions. Adding phase percentiles does not yield the total percentile.

The suite runs in a single process in manifest order. It excludes file I/O, JSON encoding, MCP transport and process launch. Timer resolution and host scheduling affect short measurements. The cases are fixed regression tests. A successful run makes no statistical prediction about new programs.

## Schema 4 and independent release checks

The 42-case suite contains 15 valid computations and 27 error cases. Each case has 101 cold evaluations on separate engines and 101 timed warm evaluations (4242 of each per backend). The 26 cases that reach execution contribute 2626 warm execution samples. Cases 37 and 38 use 600000 fuel to isolate the 4 MiB memory boundary. All other cases use 100000 fuel. The three additional compute workloads have separate distributions and no classification vote.

The top level describes the selected backend, or the interpreter when both run. A combined report adds `jit`, `parity_mismatches` and `speedup`. Ratios compare corresponding warm elapsed percentiles (interpreter divided by JIT). A zero denominator gives null.

- `compile_us` includes bytecode lowering and any native code generation and finalization. `cold_executed_us` measures parse through first execution or runtime trap. Both contain 2626 samples and exclude all 16 static rejections.
- `cold_us` pools all 4242 fresh-engine samples. `first_pass_us` takes only the first sample per case, the population used for schema 3 cold figures. Each payload retains that first observation and has separate cold and compilation distributions.
- Cold evaluation starts with an empty cache. After the first evaluation the harness retains that engine, evaluates 100 fresh engines, then runs 101 warm samples on the retained engine. Timers exclude engine construction and destruction. Allocator, runtime and OS state can persist. Warm runs always parse and verify again.
- Release checks also report `cli_compile_us` and `cli_first_us` from 26 separate CLI processes, one per executable input. These use the same internal timers. At this sample size p99 is the maximum. No latency samples are discarded.
- Starting with v0.5.0, `cli_samples` retains all 26 per-program receipts' timing fields. `cli_first_us` still starts at source parsing, includes policy validation, compilation and execution or trap, and ends before receipt formatting. The control process additionally records `cli_wall_us` with a monotonic clock around the subprocess call. This includes process creation, reading the input, capturing stdout/stderr and waiting for exit. It includes host harness overhead. A fresh process does not imply an empty OS file cache. The four CLI phase/total distributions and wall time can be recomputed from these samples.

The release checker preserves the original first pass for comparison. It also launches nine additional full JIT passes with the same order, fuel, exit-code checks and independent reference values. `jit.cli_repeated` pools all ten passes, including the first, with 260 executable observations. Each observation uses a new process. The raw samples are in pass order. The 16 static rejections per pass remain part of the correctness checks.

Run from the repository root on a 64-bit target with Rust 1.98+ and Python 3.10+ for the independent release check. On Windows add `.exe` to both executable paths.

```sh
cargo fetch --locked
python3 tools/build_control.py
cargo build --release --locked
cargo build --release --locked --no-default-features --target-dir target/lite
python3 tools/check_release.py target/release/neurovm target/lite/release/neurovm target/distribution
```

The [host checker](../tools/check_release.py) hashes both standalone binaries before and after running their embedded benchmarks. It separately launches all 42 files via the CLI in three configurations and checks exit codes, result types, expected values, trap phases, resource counters and cross-backend agreement. The release report includes `standalone_interpreter` and binary SHA-256 hashes. Archive checksums cover the ZIP files, and each ZIP contains its own file checksums. The checker uses separate expected outcomes. Both engines still share the frontend, verifier and parts of the runtime.

## Resident IPC from v0.6.0

The release checker compiles [a separate Rust parent](../examples/bench_ipc.rs) with optimization and runs the packaged JIT binary through private IPC. It loads the 42 inputs before launching the child. One request is outstanding at a time. The parent starts its monotonic timer before building the frame, writes and flushes it, reads a full response line, decodes the JSON and checks the backend and fuel before stopping the timer. Source acquisition, spawning the parent and offline oracle comparison are outside the request timer. The first request may overlap child startup. `launch_to_first_us` also counts launching the child from the parent. There is no batching, latency trimming or division of batch time.

The checker compares every receipt against host arithmetic, expected faults, phase, fuel and guest memory from the standalone runs. It checks each expected cache hit and miss. The ZIP includes `ipc_samples.json` with raw microseconds in corpus order. The summary under `jit.resident_ipc` contains nearest-rank percentiles for each phase.

| Phase | Passes | All requests | Reached execution | Meaning |
| --- | ---: | ---: | ---: | --- |
| initial | 1 | 42 | 26 | Empty cache, including the first request |
| warm | 101 | 4242 | 2626 | Repeat the entire mixed corpus with one worker |
| unique | 10 | 420 | 260 | Append a different amount of trailing whitespace per pass to require compilation on every executable input |

Use `executed_us` for the JIT round-trip goal. It includes 15 successes and 11 runtime traps per pass. `all_us` also includes 16 static rejections. `engine_us` is the server's internal timer on executable inputs. Each phase has its own distribution. A cache hit skips lowering and native compilation only. These inputs fit the worker cache. Performance of different source mixes and scheduling loads can vary.

Reproduce the release checks from the repository root with Rust and Python 3 installed. On Windows add `.exe` to both binary paths.

```sh
cargo fetch --locked
python3 tools/build_control.py
cargo build --release --locked
cargo build --release --locked --no-default-features --target-dir target/lite
python3 tools/check_release.py target/release/neurovm target/lite/release/neurovm target/distribution
```

The `bench` command still reports in-process measurements. The independent checker adds the IPC and fresh CLI measurements to its output directory.

## v0.7.0 transport selection

The host checker fixes the primary transport before measurement. macOS uses the Unix socket-pair helper. Linux and Windows use standard pipes. Both Mac runners also measure the pipe client in a separate child on the same binary after the socket-pair run. See `jit.resident_ipc.transport`, `jit.pipe_control` and the separate `pipe_control.json` samples inside each Mac ZIP. The measurements run in sequence, so host load can differ. Each transport uses identical requests, UTF-8 validation, verification, resource accounting, compilation policy, full JSON receipts and client decoding. The launch timer includes setting up the transport. No source, batch or timer adjustment is made for a slow platform.

The Rust parent takes the executable, the transport (`pipes` or `socket_pair`) and 42 paths in case-number order. The host checker supplies these arguments. A worker and client can spend extra CPU polling during bursts on socket pairs. Both switch to blocking reads when idle. A warm result applies to repeated inputs fitting the code cache. The separate unique phase measures forced compilations in the same process.

## v0.8.0 scoring and artifact provenance

Use a decimal point and no thousands separator. The release tables show microseconds (µs) to three decimal places. One millisecond equals 1000 µs. An IPC phase passes only when **p95 < 100.000 µs and p99 < 100.000 µs**. Equality fails. The checker uses nearest ranks on integer nanoseconds before formatting. A passing percentile does not mean every request met the budget. The `at_or_above_threshold` count includes equality.

| JSON key | Measured population per platform | Timer |
| --- | --- | --- |
| `warm_ipc` | 2626 executions or traps from 101 repeated passes | Client encoding through JSON decoding |
| `cold_jit` | 260 executions or traps from 10 passes with unique source keys | Same round trip including fresh compilation |
| `initial` | First pass including startup overlap | Reported separately |
| `cli_repeated.wall_us` | 260 new processes | Parent launch through exit |

In v0.8.0 the two scored keys are under `jit.resident_ipc` and in the combined report's `summary`. The old `warm` and `unique` phase arrays remain in the raw sample files. They include static rejections for independent review. The 16 static rejections per pass contribute to `all_us` only. The inner `compile_us` timer excludes transport and execution. Every forced compilation requires a non-null compiler timer. CLI and IPC launch times are outside the resident score.

In v0.7.0 the combined JSON lacked an explicit `threshold_us`. Its top-level `warm_below_100us` described in-process engine samples. Recomputing the original IPC distributions gives 3/5 passes for warm IPC and 2/5 for fresh compilation. The old release used milliseconds for launch and CLI wall time. README measurements were local. See [the reconciliation](v0.7.0-audit.md).

Use `python3 tools/aggregate.py DOWNLOAD_DIR DIST_DIR RUN_ID` on the checked-out tested commit with the five unmodified release artifacts from that run. Redirect stdout to a Markdown file outside DIST_DIR. The tool checks the commit recorded in both builds, manifests, raw samples and nearest ranks and generates the release JSON and tables together. The local report has a null source commit when built outside Actions. A successful test job certifies the checks, independently of latency results.

The [mutation corpus](../tests/corpus) and [generated tests](../tests/generated.rs) run separately from the 42-case score. The fixed seed covers 128 input families with array indexes, conditional division and three fuel budgets per family. The [stdio checks](../tools/check_mcp.py) use both production builds and include malformed frames, partial writes, timeout, cancellation, late notification and shutdown.

## v0.10.1 three-way stability checks

Use a full Git checkout including A (v0.10.0 at `1100a2ea80770126f421ce5793d0915dcbcf481b`) and B (v0.10.1-dev at `6873db7ca4601990a12a3d2a736d15b44c1016c6`). The builder exports both commits, compiles with the same Rust toolchain and retains the matching clients. C is v0.10.1. The order is fixed before timing and recorded in `run_order` (ABC, CAB, BAC, CBA, ACB). Each invocation starts a fresh native client and worker. Each uses the unchanged 42 inputs, first pass, 101 warm passes and 10 unique passes. All three builds must agree with the reference outcomes, fuel and guest memory. The separate Mac pipe control runs once after the five rounds.

- `jit.ipc_runs[version]` contains five round reports. `jit.resident_ipc` preserves the first v0.10.1 round for existing readers. The raw `ipc_samples.json` and combined `platforms[target].ipc_samples` now use version, zero-based round index and phase as successive keys.
- `jit.stability[version]`, combined `summary` (v0.10.1), `previous` (6873db7) and `control` (v0.10.0) report the maximum of each percentile, which may come from different rounds. Any failed round fails that phase on that target. Counts include all observations at or above 100000 ns across the five rounds, with 13130 warm and 1300 forced-compilation samples per version and target. Initial and statically rejected observations are retained separately. A successful CI job records latency misses without treating them as correctness failures.
- Unix CPU time is the change in child user plus system time from Python's `resource.getrusage(RUSAGE_CHILDREN)` in µs. The burst measurement includes client and worker launch, 4704 round trips, shutdown and client output. The separate Mac sparse measurement covers the worker alone, including launch and shutdown, with 128 requests for `return 7;` each preceded by a 2 ms client sleep. CPU includes execution, formatting and other overhead. The measurement cannot isolate cycles spent polling. Windows uses blocking pipes and has no CPU measurement. No synthetic zeros are inserted.
- Only five rounds on one hosted machine per target are sampled per workflow. Compare paired counts within that workflow. Load, scheduling and timer resolution can affect the results. A low percentile does not bound worst-case latency.

On a cache miss, the worker writes the verified result before replacing a FIFO slot. This allows release of the previous code image to overlap client decoding. Cleanup is synchronous before the next frame. The next round trip may include residual cleanup time. Total CPU and process shutdown include the final cleanup.

## Reading the v0.10.1 cold target

Each of the 25 rounds has 260 scored cold requests. The nearest-rank p99 is the third largest observation. Three or more samples at or above 100000 ns fail that round. The release JSON exposes `phase_totals` by version and `cold_jit_25_of_25`, `warm_ipc_25_of_25` and `both_25_of_25` for the candidate. Every round must pass independently. All primary observations retain the verification, compilation, execution, total engine and client clocks. The raw clients still send one frame at a time and decode the full response. No extra warmup, retries of slow requests or changes to the input sequence are used.

Cold means the source misses the code cache and gets freshly parsed, verified, lowered, assembled and published. A resident worker may reuse cleared verifier storage and one blank non-executable page. The cost of retiring the previous code image can overlap receipt decoding. The fresh CLI control still starts a whole process for each program.

All three clients append decoded receipts to one buffer after stopping each round-trip clock. Burst CPU includes this bookkeeping.

The combined report adds `platforms[target].slow_rounds[version]` for all three builds. Each numbered round splits requests taking at least 100000 ns into those where the engine itself took at least 100 µs and those where it finished below threshold. The latter can include waiting, encoding, decoding, and transport costs. The partition does not identify the cause of a delay or change which samples count.
