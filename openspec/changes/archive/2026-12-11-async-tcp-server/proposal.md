## Why

Luna's TCP server does not use tokio's async model as intended. Each connection is accepted as a task, but every command is then handed to a hand-rolled pool of `num_cpus * 2` OS threads over an unbounded channel, and the connection task blocks on a oneshot reply before reading again. Arrow IPC responses are written through an `std::io::Write` shim that calls `Handle::block_on` per write, which is only legal today because the callers happen to be non-runtime threads; moving that code onto a runtime thread panics at runtime.

The same design causes a correctness bug. `gen_work.rs` clones the DuckDB connection **per request**, and requests from one socket are served by whichever pool thread dequeues them, so a client's `BEGIN TRANSACTION` / `INSERT` / `COMMIT` sequence runs on three different DuckDB connections. The transaction opens on a connection that is then dropped and rolled back, and the `COMMIT` fails with no active transaction. DuckDB sessions are per-connection and the wire protocol is per-connection, but the current mapping is per-request.

Adopting the standard tokio pattern (a task per connection, `spawn_blocking` for the blocking DuckDB calls) removes roughly two files of bespoke machinery, fixes the session bug as a side effect, and eliminates the `block_on` hazard.

## What Changes

Concurrency model:
- Replace the `WorkPool` OS-thread pool, the `WorkCmd` enum, the unbounded `async_channel`, and the per-request `tx_wait`/`rx_wait` handshake with direct `tokio::task::spawn_blocking` calls from the connection task.
- Remove `ipc_writer.rs`. Arrow IPC serialization moves inside the blocking task, where `StreamWriter` writes to an in-memory buffer with no `block_on` anywhere. Serialized batches are handed to the async side over a bounded `tokio::sync::mpsc` channel so responses stay incrementally streamed and slow clients apply backpressure to the query loop.
- Hold **one DuckDB connection per TCP connection** for the life of the socket instead of cloning per request. Ownership moves into and back out of each blocking task via its `JoinHandle` (`duckdb::Connection` is `Send` but not `Sync`).
- Add a `tokio::sync::Semaphore` bounding concurrent DuckDB work, and cap the runtime's blocking pool. This replaces the implicit cap that the fixed thread count provided today; without it, tokio's default 512 blocking threads could each run an internally parallel DuckDB query.

Interface:
- Add a `--max-concurrent-queries` flag, defaulting to the host's CPU count.

Robustness in the same code paths:
- Replace the hand-rolled framing loop with a `tokio_util::codec::Decoder`. The current loop rebuilds its accumulator each iteration and discards bytes past `len + offset`, so a second command arriving in the same TCP segment is silently lost.
- Enforce a maximum frame length. A client can currently declare `$999999999\r\n` and make the server accumulate until it is killed, before authenticating.
- Stop panicking on transient `accept()` errors, which today kill the listener loop for the life of the process, and surface `bind()` failure to `main` instead of panicking on a detached thread and leaving a running process with no listener.

Not included: per-connection request pipelining and request IDs. The published client is a Go `database/sql` driver that pools connections rather than pipelining on one, so concurrency comes from multiple sockets. Response ordering stays strictly first-in-first-out.

No wire-protocol change. `luna-go` and `lunactl` continue to work unmodified.

## Capabilities

### New Capabilities
- `tcp-api`: the TCP wire surface. Connection lifecycle, RESP-style request framing and its limits, `AUTH`, Arrow IPC response encoding and ordering, listener resilience, and the per-connection session semantics a client can rely on.
- `query-execution`: how a decoded command reaches DuckDB. Connection ownership and session scope, the concurrency bound and its configuration, incremental result streaming and backpressure, and error reporting.

### Modified Capabilities
None. This is the first change in this repo, so `openspec/specs/` is empty.

## Impact

Code:
- `luna/src/gen_work.rs`: `WorkPool`, `WorkCmd`, and the channel plumbing are deleted. `proto_duck_execute`, `proto_duck_query`, and `proto_write_error` survive as plain synchronous functions.
- `luna/src/ipc_writer.rs`: deleted.
- `luna/src/tcp_server.rs`: framing moves to a `Decoder`; `handle_stream` owns a DuckDB connection and calls `spawn_blocking`.
- `luna/src/main.rs`: `WorkPool` construction and shutdown are removed; `base_conn` is passed to `TcpServer` directly.
- `luna/src/args.rs`: one new flag.

Dependencies: adds `tokio-util` with the `codec` feature. Drops `async-channel` if no other caller remains.

Behavior: transactions, temp tables, prepared statements, and session-scoped settings become per-connection and reliable, where today they are effectively undefined. Oversized frames are now rejected rather than buffered. Clients that unknowingly relied on pipelined commands being dropped will now see them executed.

Docs: README's API specs section gains the frame size limit and the session-scope guarantee; the flags section gains `--max-concurrent-queries`.

Risk: no test suite covers the TCP server today, so this change should add integration coverage for framing, auth, ordering, and session scope rather than relying on manual `lunactl` checks.
