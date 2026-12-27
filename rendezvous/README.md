# Freenet mailbox adapter

This standalone executable speaks the native WebSocket protocol to a local
Freenet Core node. Build instructions and enrollment: [Private routes](../docs/PRIVATE_ROUTES.md).
The helper and the contract each have their own lockfile. Neither is part of
the Core or Desktop Cargo dependency graph. The build creates `register.wasm`
locally and embeds it only in `orqella-freenet`. The contract bytes **must**
match across installations: the code participates in the mailbox address.
Changing the compiler, contract or dependencies requires checking the digest
and coordinating a protocol cutover.

## Adapter protocol

One operation per process, binary stdin/stdout, integers big-endian. Read
through EOF: ASCII `OQR2`, local API port (u16), ML-DSA-65 verification key
(1,952 bytes), selector (32 bytes), then optionally one sealed register value
(at most 16,384 bytes). No state means GET with subscription. Otherwise PUT
the supplied state. Each reply is a u16 size followed by that many bytes.
PUT succeeds on an empty frame and successful exit. A subscription can yield
several frames, including a notification before its GET result. Core independently
authenticates and decrypts each record. For GET only, length `0xffff` with
no payload, EOF and successful exit indicates an explicit `NotFound` for
the requested instance. No other error implies absence. Older readers
already reject lengths above 16,384 and will resubscribe. The separate
[restricted mailbox](mailbox/WIRE.md) translates a miss into HTTP 204.
An empty update delta carries no change and emits no frame. An empty GET
state is invalid. EOF or timeout means the operation ended;
the caller decides when to subscribe again. Never log raw frames or SDP.

The contract accepts signed full records both as state and as deltas. It
checks the selector, framing, signature and size, and orders records by
sequence with a bytewise tie break. It cannot enforce expiry or secrecy.
Core saves the high-water mark before acting on a new offer. An offer uses
the zero selector; an answer uses SHA-256 of the fresh encrypted offer nonce.
Stale, duplicate, misdirected or expired data cannot authorize a session.

## Distribution boundary

The adapter and contract source here are MIT. Both use `freenet-stdlib`
and its macros (LGPL-3.0-only). Keep these independent builds out of the
standard Core/desktop packages. Review licensing, notices, corresponding
source and rebuild/relink requirements before distributing either executable
or WASM, including deployment to a public overlay. The local build script
does not authorize redistribution or change the project's license policy.
