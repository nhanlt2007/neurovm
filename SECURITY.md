# Security policy

Review the current main branch before reporting a problem. If private vulnerability reporting is available, use the repository Security tab. Otherwise open an issue requesting a private contact channel and omit sensitive details. Include the commit, OS, Rust version, limits, expected behavior and smallest reproducer privately. Remove credentials and personal data.

## Trust boundary

Only NeuroVM source enters the guest. The CLI reads the host-selected file or stdin. The MCP tools accept inline source and use a fixed host policy. No guest instruction opens files, starts a process, connects to a network, imports native code or changes policy. The only supported capability is math.sin. The VM checks authorization again at dispatch.

The parser builds structured control flow and unique, typed temporary registers. Bytecode is internal. Do not deserialize arbitrary words into the interpreter. Before interval analysis, a structural pass checks control-flow targets, type signatures, register accesses, constant encodings and call argument spans. Lexical scoping and induction-variable ownership still rely on the compiler. The interpreter-only build denies unsafe Rust. In a default build, the JIT module is the sole exception in NeuroVM. The native backend, its dependencies and executable memory handling extend the trusted code base. No independent security audit has been performed.

## Native execution

Only the host selects a backend. The JIT has no guest-controlled symbol names or foreign imports. It receives a frame, remaining fuel, a continuation PC and an optional trace buffer. Native branches check addresses with an unsigned comparison and guard signed division and remainder before issuing machine instructions. Fuel is committed at every exit. The Rust dispatcher owns frame allocation, call depth and capability checks. Native entry points stay private to the module that owns their code pages.

The single-pass JIT uses architecture-specific instruction templates and assembler-resolved labels. These templates are trusted code. Cranelift's IR verifier applies only to the optimizing path. Both paths require NeuroVM's structural and policy checks before lowering. The single-pass path packs aligned, position-independent leaves into a private image. Linux ARM64 retains Cranelift's memory provider with branch target identification. Other release targets use a private region allocated read-write, instruction-cache maintenance and read-execute protection before any entry can be called. Protection or synchronization failure aborts compilation. The optimizing path retains Cranelift JITModule. Tests query actual entry-page permissions for both paths. Entry dispatch accepts only PC zero and compiler-selected continuations after host operations, including verified targets of host-handled loop back edges. Unsupported operations fail compilation.

The engine rechecks source on each request under the current policy. Cached code requires identical source and trace mode. All addressable guest words are reset on entry. When a function has no array loads or stores, the VM reserves and charges all array slots but leaves them outside the initialized slice. Arrays cannot be passed or returned. Any array access in a function requires the full initialized layout. The one-entry cache may retain host storage after evaluation. Compilation time, retained capacity and executable pages are outside guest accounting. Use the interpreter-only build when executable memory or compiler dependencies are unsuitable.

## Resource accounting

- Default limits are 100000 fuel units, 64 active frames including main and 4 MiB of live guest storage. Guest storage counts frame headers, registers and every local array slot for each active frame. Arrays in conditional blocks reserve space on entry too. Admission checks the aggregate quota before allocation. The implementation ceiling is 64 MiB.
- One instruction costs one unit. Clearing an array also costs its length. Entering a frame costs one additional unit per full 64 words. Failed precharges leave the remaining fuel unused. The clock never determines execution.
- Bulk fuel accounting requires a canonical empty counted loop or identical frame words at the same back edge. Calls and returns invalidate snapshots. Only complete repetitions within the remaining budget are skipped. Traced execution steps every instruction.
- Source is limited to 65536 ASCII bytes, 40 nested expression/block levels, 128 functions including main and 1024 registers per function. Analysis permits one million instruction-register pairs per function and 12 million register visits per evaluation. The verifier truncates trace text at a line boundary within 1000000 bytes. The VM records up to 1024 executed steps separately. Truncation leaves the verification result unchanged.
- The MCP server processes one request at a time. Lines are limited to 256 KiB including the delimiter. The JSON decoder allows a maximum value depth of 32 below the root and 16384 values per message. Duplicate keys are rejected. The server checks the initialization exchange before serving tools. Host clients should enforce rate limits and wall-clock deadlines.

Run the benchmark only from a trusted working directory. The host writes to a new temporary file and renames it over the report. It checks for redirected directories and symbolic links at the destination. The checks assume that another process cannot concurrently replace the directory.

Guest accounting excludes the compiler, bytecode, diagnostics, transport, native stack and allocator overhead. Host memory exhaustion can still terminate the process. For untrusted tenants use separate, low-privilege processes with OS-level resource limits. Keep the MCP server on private stdio. Never interpolate guest input into a shell.

## Limits of verification

The interval pass loses information at joins, calls and array loads. A verified program may still trap. It can also reject a safe program on an infeasible path. Strict mode recognizes a subset of bounded loops and disallows recursion. A finite bound may exceed the fuel budget. Timing and floating-point behavior can vary by platform, particularly for the standard library sine function. Consult the benchmark only for the included corpus.

## Resident IPC

Launch one `neurovm ipc` child per trust domain with private stdin and stdout pipes. There is no listener, shared socket path, authentication layer or cross-tenant isolation within one child. Anyone with the write end can submit programs, occupy the child or close the session. Apply host deadlines and request limits, and close stdin or terminate the worker when the session ends. Use a trusted absolute executable path.

The host fixes the backend, capability policy, loop policy, depth, memory and maximum instruction budget. A frame may lower its fuel limit. An over-limit or malformed frame terminates the session. Guest faults produce ordinary receipts. The server handles one frame at a time and reparses and verifies the entire source before every execution. Each worker retains up to 32 exact source keys of at most 1024 bytes and their compiled code, with FIFO eviction. Longer sources bypass retention. There is at most one retained guest scratch buffer of up to 4 MiB across these entries. Frame admission, fuel and initialization checks run again even on hits. Cached source, native images and allocator memory are host resources. Source and scratch memory are not securely erased. Dispose of the process before changing tenants.

### Unix socket pairs

The optional Unix client uses two unnamed local socket pairs inherited by a child process. No network listener, filesystem socket or shared mapping is created. Only trusted hosts should set `--socket-pair`. The child requires unnamed socket endpoints on input and output. This check does not authenticate peers. Keep handles private, use a dedicated read endpoint in each direction and avoid sharing it with other readers. Nonblocking mode is changed on the underlying file description. The reader starts in blocking mode. A successful blocking read taking less than 500 µs arms polling for subsequent reads when enabled. Ready data returns immediately. After a miss there are at most 144 retries. The worker checks a 48 µs budget and the client checks a 112 µs budget. A zero budget disables polling. Both switch to a blocking read on reaching either limit. Scheduling can extend actual elapsed time. Polling affects host CPU, never guest fuel or policy. Keep the same rate limits and deadlines as for pipes.

### v0.8.0 MCP cancellation

One reader queues at most eight frames while one worker evaluates requests. Only a valid cancellation notification matching a pending tool ID can signal it. Integer and string IDs are distinct. The interpreter checks cancellation between compiler phases and at VM dispatch. A compiler phase already running may finish. A response sent before cancellation may still arrive. Enforce client deadlines and discard late responses. Terminate and reap the process for a hard deadline or stalled transport. The [threat model](THREAT_MODEL.md) describes residual risks.
