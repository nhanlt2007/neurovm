<p align="center"><img src="assets/logo.svg" width="116" alt="NeuroVM verified processor"></p>
<h1 align="center">NeuroVM</h1>
<p align="center"><strong>Pure-Rust Typed IR, Abstract-Interpretation Verifier &amp; Fuel-Metered Sandbox for AI Agents</strong></p>
<p align="center">
<a href="https://github.com/nhanlt2007/neurovm/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/nhanlt2007/neurovm/actions/workflows/ci.yml/badge.svg"></a>
<a href="LICENSE"><img alt="License MIT" src="https://img.shields.io/badge/license-MIT-3677cf"></a>
<img alt="Zero Cargo dependencies" src="https://img.shields.io/badge/dependencies-0-078a74">
<img alt="MCP over stdio" src="https://img.shields.io/badge/MCP-stdio-48557a">
</p>

**Verify before you execute.** A zero-dependency, pure-Rust bytecode VM with static interval verification, deterministic fuel metering, and native MCP support for AI-generated code.

Give an agent a small arithmetic language with no file or network access. A statically impossible array index gets a line and register diagnostic. A loop that keeps running spends its fuel and stops. Every run returns a machine-readable receipt.

## Run a program

Build with stable Rust 1.88+ and a platform linker. The executable uses the platform runtime and needs no additional packages or services. CI targets Linux x86_64 and ARM64, macOS Intel and Apple Silicon, and Windows x86_64.

```sh
git clone https://github.com/nhanlt2007/neurovm.git
cd neurovm
cargo install --path . --locked --offline
neurovm verify tests/payloads/01_fibonacci.nvm --strict-bounded-loops
neurovm run tests/payloads/01_fibonacci.nvm --fuel 50000 --mem-kb 4096
neurovm inspect tests/payloads/02_matrix_dot.nvm
```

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

Use `-` for stdin. JSON is the default. The receipt includes `status`, `result`, `diagnostic`, `fuel_used`, `peak_mem_bytes`, `verify_us`, `exec_us`, `elapsed_us` and `elapsed_ms`. Exit codes are 0 for success, 1 for CLI or I/O errors, 2 for rejection and 3 for a runtime trap. Enable `--trace` on verify or run to inspect instruction PCs and incoming states. A question mark denotes an unknown value.

## How it works

```text
AI code -> Parser -> Typed CFG IR -> Interval verifier -> Fuel-metered VM -> Receipt
                         |                   |                  |
                  registers + edges    line + interval     dynamic guards
```

1. The [frontend](src/frontend) lowers brace-delimited source directly into a [typed register CFG](src/ir). Each instruction has a source line. Conditional branches have true and false successors.
2. The [verifier](src/verifier) first checks register types, jump targets, frame signatures and argument ranges. It then propagates closed i64 intervals with a worklist, joins predecessors, widens at back edges and refines integer comparisons on branches. It checks fixed array lengths, certain arithmetic faults and the capability allowlist. It tracks f64 constants and treats other floats as unknown.
3. The [VM](src/vm) lowers verified instructions to eight-byte words with separate constants and source lines. It uses an explicit stack and checks arithmetic, addresses, capabilities, call depth, storage and fuel at runtime.

**What verified means.** The analysis found no rejecting condition under its abstract model. Array contents and function results can be unknown. An accepted program can still trap. The verifier scans every function and enforces capability policy even in dead code. Path imprecision can cause conservative rejections.

**Bounded static loop verification + deterministic runtime fuel metering.** With `--strict-bounded-loops`, the verifier accepts frozen half-open `for` ranges and canonical `while i < K { ... i = i + 1; }` loops or their descending dual. The literal limit and unconditional unit update give a finite bound of at most 2⁶⁴ − 1 iterations per invocation. Other loops and recursion are rejected in strict mode. A finite loop can still run out of fuel.

### Language and policy

- Declare mutable locals with `let`. Scalar types are `i64`, finite `f64` and `bool`. Annotations are optional. Types must match exactly. Boolean operators `&&` and `||` evaluate both operands.
- Use `array(N)` for a zero-initialized, fixed-length i64 array. Indices start at zero. Arrays stay local. A `for` index is read-only and its bounds are evaluated once.
- Define functions before the main body. Functions take and return scalars and can call themselves or earlier definitions. Each function and the main body need a final `return`. Branches may return early. See the [30 examples](tests/payloads).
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

## Measured performance

The [checked-in report](benchmarks/eval_report.json) records a macOS ARM64 release run with Rust 1.101.0 and default policy. All 10 compute results matched. Of 20 adverse inputs, 12 were rejected statically and 8 trapped in the VM. **TP 20 · FP 0 · TN 10 · FN 0**. The observed block rate was **100% on these 20 cases**.

| Phase | Samples | p50 (µs) | p95 (µs) | p99 (µs) |
| --- | ---: | ---: | ---: | ---: |
| Parse and verify | 3,030 | 0.792 | 7.250 | 12.917 |
| Lower and execute | 1,818 | 0.708 | 227.834 | 250.167 |
| Total evaluation | 3,030 | 0.958 | 217.666 | 248.708 |

Each case gets one warmup and 101 measured runs. The [scoring rules](benchmarks/README.md) require all measured attempts to match the expected phase and reason for an adverse case to count as a true positive. Percentiles use nearest rank across pooled samples. Execution includes runtime traps and excludes static rejections. Total evaluation excludes process startup, JSON transport and client latency. Latency depends on the machine and workload. The suite makes no end-to-end latency guarantee.

Run `cargo run --release -- bench` to regenerate the report. [Expected outcomes](src/cases.rs) specify a result or an exact failure phase and reason. Any mismatch or inconsistent fuel or memory count fails the benchmark. Each [CI run](https://github.com/nhanlt2007/neurovm/actions/workflows/ci.yml) uploads separate reports and binaries by runner.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --workspace
cargo test --workspace --release
cargo run --release -- bench
```

[MIT license](LICENSE)
