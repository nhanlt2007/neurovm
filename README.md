<p align="center"><img src="assets/logo.svg" width="116" alt="NeuroVM verified processor"></p>
<h1 align="center">NeuroVM</h1>
<p align="center"><strong>Pure-Rust Typed IR, Abstract-Interpretation Verifier &amp; Fuel-Metered Sandbox for AI Agents</strong></p>
<p align="center">
<a href="https://github.com/nhanlt2007/neurovm/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/nhanlt2007/neurovm/actions/workflows/ci.yml/badge.svg"></a>
<a href="LICENSE"><img alt="License MIT" src="https://img.shields.io/badge/license-MIT-3677cf"></a>
<img alt="Interpreter-only build has zero Cargo dependencies" src="https://img.shields.io/badge/interpreter_dependencies-0-078a74">
<img alt="MCP over stdio" src="https://img.shields.io/badge/MCP-stdio-48557a">
</p>

**Verify before you execute.** NeuroVM 0.10 combines a typed Rust bytecode interpreter, a relational loop verifier and two native compilation paths. All backends enforce deterministic fuel limits. The interpreter-only build has zero Cargo dependencies.

Give an agent a small arithmetic language with no file or network access. A statically impossible array index gets a line and register diagnostic. A loop that keeps running spends its fuel and stops. Every run returns a machine-readable receipt.

## Run a program

Build with stable Rust 1.98+ and a platform linker. The executable uses the platform runtime and needs no additional packages or services. CI targets Linux x86_64 and ARM64, macOS Intel and Apple Silicon, and Windows x86_64.

```sh
git clone https://github.com/nhanlt2007/neurovm.git
cd neurovm
cargo install --path . --locked
neurovm verify tests/payloads/01_fibonacci.nvm --strict-bounded-loops
neurovm run tests/payloads/01_fibonacci.nvm --fuel 50000 --mem-kb 4096
neurovm run tests/edge_cases_v2/33_loop_relational_safe.nvm --backend jit
neurovm verify tests/edge_cases_v2/33_loop_relational_safe.nvm --trace
```

The default build enables the `jit` Cargo feature for ARM64 and x86_64. The CLI runs bytecode by default. Use `--backend jit` for low compilation latency or `--backend cranelift` for optimizing compilation. MCP keeps the interpreter as its host policy. Build the smaller binary with `cargo build --release --locked --no-default-features`. A request for an unavailable JIT fails explicitly.

The first program returns **55**. Try this smaller example in a file named `squares.nvm` and run `neurovm run squares.nvm --trace`.

```rust
fn square(x: i64) -> i64 { return x * x; }

let a = array(4);
for i in 0..4 { a[i] = square(i); }
return a[3];
```

Change the last index to `4` and the verifier rejects the read. With a data-dependent index like `a[a[3]]`, the VM checks the address at runtime.

| Command | Behavior |
| --- | --- |
| `verify FILE` | Type-check and analyze. No guest code runs. |
| `run FILE` | Verify first, then execute on success. |
| `inspect FILE` | Run with CFG edges, register facts and an execution trace on stderr. |
| `mcp` | Serve two tools over private stdio. |
| `bench` | Run the embedded suite and write `benchmarks/eval_report.json` relative to the current directory. |

Use `-` for stdin. JSON is the default. The receipt includes `backend`, `compile_us`, `status`, `result`, `diagnostic`, `fuel_used`, `peak_mem_bytes`, `verify_us`, `exec_us`, `elapsed_us` and `elapsed_ms`. Exit codes are 0 for success, 1 for CLI or I/O errors, 2 for rejection and 3 for a runtime trap. Enable `--trace` on verify or run to inspect instruction PCs and incoming states. A question mark denotes an unknown value.

## How it works

```text
                                                +-> Bytecode VM --+
Source -> Parser -> Typed CFG -> Intervals + DBM                  +-> Receipt
                                                +-> Native JIT ---+
```

1. The [frontend](src/frontend) streams tokens with one-token lookahead, keeps small scopes inline and lowers brace-delimited source directly into a [typed register CFG](src/ir). Each instruction has a source line. Conditional branches have true and false successors.
2. The [verifier](src/verifier) first checks register types, jump targets, frame signatures and argument ranges. It then propagates closed i64 intervals with a worklist, joins predecessors, widens at back edges and refines integer comparisons on branches. It checks fixed array lengths, certain arithmetic faults and the capability allowlist. It tracks f64 constants and treats other floats as unknown.
3. The [VM](src/vm) lowers verified instructions to eight-byte words with separate constants and source lines. It uses an explicit stack and checks arithmetic, addresses, capabilities, call depth, storage and fuel at runtime.

4. The [loop pass](src/verifier/dbm.rs) tracks differences between zero, the induction variable and the frozen upper bound. It closes the matrix after the guard and checks the unit-step back edge. For a direct index or a constant offset, it can prove an address range or identify a forced out-of-range endpoint. It stops at conditional body control flow and retains runtime bounds checks.
5. The [native backend](src/jit) emits position-independent machine code with dynasmrt on ARM64 and x86_64. The single-pass compiler packs all functions into one private image and seals it read-execute before publishing any entry. Linux ARM64 uses Cranelift's system memory provider to retain branch target identification. Tracing, programs containing functions above 4096 instructions and explicit `--backend cranelift` use the optimizing Cranelift compiler. Both paths lower arithmetic, branches, array access and fuel checks to machine code.
6. The Rust runtime handles calls, returns, array initialization, capabilities and floating-point remainder. The interpreter and single-pass JIT can charge entire cycles when a small frame repeats exactly at the same back edge. They can also bulk-charge empty counted loops. Each optimization leaves the partial iteration for ordinary dispatch, preserving the exact fuel trap location.

The verifier stores reachable states in a contiguous buffer and reuses scratch space across edges. Without tracing it checks straight-line functions in one pass after structural and policy validation. Branching functions retain the fixed-point and relational analyses.

**What verified means.** The analysis found no rejecting condition under its abstract model. Array contents and function results can be unknown. An accepted program can still trap. The verifier scans every function and enforces capability policy even in dead code. Path imprecision can cause conservative rejections.

**Bounded static loop verification + deterministic runtime fuel metering.** With `--strict-bounded-loops`, the verifier accepts frozen half-open `for` ranges and canonical `while i < K { ... i = i + 1; }` loops or their descending dual. The literal limit and unconditional unit update give a finite bound of at most 2⁶⁴ − 1 iterations per invocation. Other loops and recursion are rejected in strict mode. A finite loop can still run out of fuel.

### Language and policy

- Declare mutable locals with `let`. Scalar types are `i64`, finite `f64` and `bool`. Annotations are optional. Types must match exactly. Boolean operators `&&` and `||` evaluate both operands.
- Use `array(N)` for a zero-initialized, fixed-length i64 array. Indices start at zero. Arrays stay local. A `for` index is read-only and its bounds are evaluated once.
- Define functions before the main body. Functions take and return scalars and can call themselves or earlier definitions. Each function and the main body need a final `return`. Branches may return early. See the [original 30 cases](tests/payloads) and [12 boundary programs](tests/edge_cases_v2).
- The only capability is `cap_call("math.sin", 0.0)`. Use `--deny-sin` to remove it. Sine uses the Rust standard library and its last bits may differ across platforms.
- Default limits are `--fuel 100000 --mem-kb 4096 --max-depth 64`. Every instruction costs one unit. Array clearing costs an extra unit per element and a frame costs an extra unit per full 64 words. Quota covers live guest frames, registers and arrays. Host allocations and process RSS fall outside that quota. Read [SECURITY.md](SECURITY.md) before deploying.

## Connect an agent

Install the binary on the MCP host's PATH. Merge this into the project's [Claude Code](https://code.claude.com/docs/en/mcp) `.mcp.json` or [Cursor](https://cursor.com/docs/context/mcp) `.cursor/mcp.json`. The same server entry works in a Windsurf stdio MCP configuration. For [Ollama with Claude Code](https://docs.ollama.com/integrations/claude-code), use the Claude Code configuration and launch `ollama launch claude`. Claude Code hosts the MCP connection.

```json
{
  "mcpServers": {
    "neurovm": {
      "command": "neurovm",
      "args": ["mcp"]
    }
  }
}
```

The server implements the [MCP initialization handshake](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle), ping, tool discovery and tool calls over newline-delimited JSON-RPC 2.0. Both tools take `source` and an optional `strict_bounded_loops` boolean. Host quotas are fixed. Send `initialize` with `protocolVersion`, `capabilities` and `clientInfo` (name and version), then `notifications/initialized` before calling a tool. The following request evaluates a product after initialization.

```json
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"neurovm_verify_and_run","arguments":{"source":"return 6 * 7;","strict_bounded_loops":true}}}
```

Use `neurovm_verify_only` for diagnostics without execution. The tool returns a JSON receipt in text content and sets `isError` for rejections and traps.

### Cancellation and deadlines

For [stdio](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports), send one UTF-8 JSON object per line. To interrupt an outstanding tool call send [notifications/cancelled](https://modelcontextprotocol.io/specification/2025-11-25/basic/utilities/cancellation) with the matching `params.requestId`. The interpreter checks between compiler phases and during execution. Use a client deadline, ignore responses racing a cancellation and terminate the child if a hard timeout expires. See the [threat model](THREAT_MODEL.md).

## Resident worker over private pipes

Run `neurovm ipc --backend jit` as a child to amortize startup and native compilation. Send the complete source each time. One worker handles a single trusted client in order. It keeps up to 32 compiled programs with exact source keys up to 1024 bytes, rechecks each program and starts a fresh guest frame on every request. Use a new worker for each tenant. The interpreter remains the default. MCP continues to use its existing JSON-RPC protocol.

Each binary request is an unsigned 32-bit little-endian source byte count, an unsigned 32-bit little-endian fuel budget and the UTF-8 source bytes. Read one newline-terminated JSON receipt before sending the next request. Close stdin to finish. Invalid framing, invalid UTF-8, lengths over 65536 or fuel above the host ceiling close the worker with an error. A rejected or trapped program returns a receipt and the worker stays available. Set the ceiling at launch with `--fuel` (default 100000). Host flags `--deny-sin` and `--strict-bounded-loops` apply to every request.

For example, a Python client can run two programs in one child. NeuroVM itself requires no Python runtime.

```python
import json, struct, subprocess

with subprocess.Popen(["neurovm", "ipc", "--backend", "jit"],
                      stdin=subprocess.PIPE, stdout=subprocess.PIPE) as worker:
    for source in (b"return 6 * 7;", b"return 1 / 0;"):
        worker.stdin.write(struct.pack("<II", len(source), 100_000) + source)
        worker.stdin.flush()
        print(json.loads(worker.stdout.readline()))
    worker.stdin.close()
    worker.wait(timeout=5)
```

### Lower latency on macOS

The Rust client can launch the worker with two private, unnamed Unix socket pairs. Each direction has its own reader and blocking writer. Readers start in blocking mode. Quick reads enable bounded polling during bursts, with up to 144 retries and time budgets of 48 µs on the worker and 112 µs on the client. After two exhausted windows, the reader temporarily switches to blocking reads. An idle worker sleeps. The wire format, verification, host policy and JSON receipts are identical to those of the pipe client.

```rust
use neurovm::transport::spawn_pair;
use std::{io::{self, BufRead, BufReader, Write}, process::Command};

fn main() -> io::Result<()> {
    let mut cmd = Command::new("neurovm");
    cmd.args(["ipc", "--backend", "jit"]);
    let (mut child, mut send, receive) = spawn_pair(cmd)?;
    let mut replies = BufReader::new(receive);
    for source in ["return 6*7;", "return 1/0;"] {
        let mut frame = Vec::new();
        frame.extend_from_slice(&(source.len() as u32).to_le_bytes());
        frame.extend_from_slice(&100_000u32.to_le_bytes());
        frame.extend_from_slice(source.as_bytes());
        send.write_all(&frame)?;
        let mut line = String::new();
        if replies.read_line(&mut line)? == 0 { break; }
        print!("{line}");
    }
    drop(send);
    if !child.wait()?.success() { return Err(io::Error::other("worker failed")); }
    Ok(())
}
```

Use the [Unix client helper](src/transport.rs) with a trusted executable path. It sets `--socket-pair` and passes the child endpoints as stdin and stdout. Ordinary `neurovm ipc` still uses standard I/O and works with the Python client above on all platforms. Use one connection per trust domain and impose host deadlines.

## Measured performance

The [local benchmark report](benchmarks/eval_report.json) was generated on macOS ARM64 with Rust 1.101.0. All three configurations returned the 15 expected values and blocked 27 adverse cases. The verifier rejected 16 before execution and the runtime stopped 11. **TP 27 · FP 0 · TN 15 · FN 0** on this corpus.

The [five-platform release](https://github.com/nhanlt2007/neurovm/releases/tag/v0.10.1) has a separate combined report. The following local figures measure `--backend jit` with a fresh engine per evaluation. All 26 programs that reached compilation contributed 101 samples each, including programs that trapped. Static rejections appear separately in the full report.

The v0.10.1 worker reuses cleared buffers for parsing, verification, bytecode and assembly. The parser keeps three nested scopes inline. The verifier updates only affected bounds when entering a counted loop. On supported targets, one retired code page can be wiped and reused after removing execute permission. Every cold request that reaches native compilation still emits a new image and completes the executable permission transition. See [native execution](SECURITY.md#native-execution).

### Five three-way IPC rounds on a local ARM64 Mac

The [v0.10.1 five-platform CI data](https://github.com/nhanlt2007/neurovm/releases/download/v0.10.1/neurovm-v0.10.1-benchmarks.json) are separate. A phase passes when p95 and p99 are both strictly below 100.000 µs in **each** round. The table shows the highest p95 and p99 across rounds. Each round starts a new worker. The client times encoding through full JSON decoding, including verification on every request. Warm IPC reuses code. Cold JIT forces compilation in the same worker.

| Version | Phase | Samples | Worst p95 (µs) | Worst p99 (µs) | ≥ 100 µs | Rounds passed |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| v0.10.0 | `warm_ipc` | 13130 | 13.375 | 28.792 | 1 | 5/5 |
| v0.10.0 | `cold_jit` | 1300 | 27.792 | 58.500 | 0 | 5/5 |
| v0.10.1-dev | `warm_ipc` | 13130 | 12.500 | 26.416 | 1 | 5/5 |
| v0.10.1-dev | `cold_jit` | 1300 | 20.959 | 45.375 | 0 | 5/5 |
| v0.10.1 | `warm_ipc` | 13130 | 9.917 | 25.542 | 0 | 5/5 |
| v0.10.1 | `cold_jit` | 1300 | 24.375 | 52.083 | 0 | 5/5 |

The CPU comparison uses v0.10.0 and v0.10.1. For 128 requests with 2 ms pauses, median worker CPU time went from 6518 µs to 6699 µs. Median combined CPU time over a burst of 4704 requests went from 62280 µs to 59562 µs. Both include startup and shutdown. The separate 260-process CLI control measured 6657.625 µs p95 and 9862.458 µs p99. See the [methodology](benchmarks/README.md) for sample populations and limitations.

### Local engine and CLI details

| JIT first use (µs) | Samples | p50 | p95 | p99 |
| --- | ---: | ---: | ---: | ---: |
| Lowering and native compilation | 2626 | 4.375 | 6.542 | 14.750 |
| Parse through first execution | 2626 | 10.375 | 15.458 | 30.833 |
| Compilation per CLI process | 26 | 16.708 | 22.792 | 30.167 |
| First evaluation per CLI process | 26 | 45.542 | 67.792 | 74.958 |
| Parent launch through CLI exit | 26 | 5550.500 | 6454.125 | 6509.375 |

The last row includes process creation, file I/O, output capture and exit. The other rows use internal timers. Each of the 26 CLI observations comes from a separate process with one program and no warmup. At this sample size p99 is the slowest input. Warm samples include fresh parsing and verification with a one-entry code cache. Warm and all-case cold columns below include all 42 programs. Each column uses 4242 evaluations per configuration.

| Configuration | Warm p50 (µs) | Warm p95 (µs) | Warm p99 (µs) | Cold p95 (µs) | Cold p99 (µs) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Interpreter-only build | 0.708 | 5.666 | 6.958 | 6.042 | 7.583 |
| Default build, interpreter | 0.708 | 6.333 | 7.167 | 6.667 | 9.042 |
| Default build, single-pass JIT | 0.708 | 3.834 | 6.291 | 14.750 | 23.625 |

These three extra workloads are separate from the 42-case score. Speedup divides default-build interpreter warm p50 by JIT warm p50.

| Workload | Interpreter-only p50 (µs) | Interpreter p50 (µs) | JIT p50 (µs) | Speedup |
| --- | ---: | ---: | ---: | ---: |
| 2048-term dot product | 136.208 | 139.000 | 18.333 | 7.58× |
| Sieve below 512 | 44.125 | 45.208 | 9.083 | 4.98× |
| 100 × 100 nested loops | 309.334 | 333.875 | 30.917 | 10.80× |

Run `neurovm bench` to compare the interpreter and single-pass JIT. Use `neurovm bench --backend cranelift` to measure optimizing compilation separately. The [methodology](benchmarks/README.md) explains the independent binary checks, memory-case fuel policy and nearest-rank percentiles. Timings depend on the program and host. Tracing and optimizing compilation can cost substantially more.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --workspace
cargo test --workspace --release
cargo test --workspace --no-default-features
cargo run --release -- bench
```

[MIT license](LICENSE)
