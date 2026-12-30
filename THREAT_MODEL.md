# NeuroVM threat model

## Assets

Protect host files, network access, credentials, process integrity, guest memory isolation between evaluations, and the integrity of policy decisions, receipts and resource counters. Preserve availability within the configured guest limits.

## Attacker capabilities

An untrusted agent can choose arbitrary source text, array sizes, arithmetic, control flow and capability names. A client with access to private stdio or a socket endpoint can submit malformed or fragmented input, repeat requests, request cancellation or stop reading. Treat client-supplied IDs, budgets and source as untrusted.

## Trust boundaries and controls

- A trusted host selects the executable, backend, transport and limits. Use a separate low-privilege process per trust domain. Keep inherited handles private. No service listens on a network port.
- The decoder limits message and source sizes. The compiler and verifier check types, structure, intervals and policy on each request. Resident reuse requires identical source. No decision or result is cached.
- The VM meters fuel, memory and depth, resets addressable guest data and checks array accesses, arithmetic and capability authorization. Native code generation, dependencies and executable-page handling are trusted. Use interpreter-only builds when executable memory is unsuitable.
- The MCP reader bounds queued frames and signals cancellation by request ID. A single worker runs the interpreter. The host enforces read and lifetime deadlines and can terminate a stalled worker.

## Out of scope

The VM does not isolate mutually hostile clients sharing a worker. Endpoint authentication, hostile hosts, kernel or compiler compromise, timing side channels, secure erasure, host allocator exhaustion and service-wide denial of service require external controls. Fuel is deterministic work accounting, not a real-time deadline. SHA-256 verifies file consistency against a trusted manifest and does not establish publisher identity. See [security policy](SECURITY.md).
