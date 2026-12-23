# Proposal

## Why

In `luna/src/gen_work.rs`, dropping the response receiver only stops result streaming after the current DuckDB call yields a batch. If a query is still executing inside `stmt.query_arrow([])` or `conn.execute(...)` when a client times out, disconnects, or restarts, DuckDB keeps consuming CPU, RAM, and a `--max-concurrent-queries` slot until the query finishes on its own. Under bursty production traffic, a handful of runaway queries or client retry storms can exhaust all concurrency slots and wedge the server.

## What Changes

CLI configuration:
- Add `--query-timeout` (optional positive integer in seconds; omitted/disabled by default) in `luna/src/args.rs` to bound per-statement execution time on the server.

Execution cancellation and timeout handling:
- Capture `conn.interrupt_handle()` before moving each session's DuckDB connection into `tokio::task::spawn_blocking` in `luna/src/tcp_server.rs`.
- Race active statement execution against the optional `--query-timeout` deadline; when it expires, invoke `interrupt_handle.interrupt()`, await the blocking task to reclaim the connection, emit an Arrow IPC `(input, error)` batch describing the timeout, and keep the connection open and ordered for subsequent requests.
- Monitor both the read half and write half of the client stream while a statement executes; on client disconnect (EOF or read I/O error) or write failure, invoke `interrupt_handle.interrupt()` immediately so DuckDB aborts execution and frees its concurrency slot and memory.
- Buffer at most one pipelined valid request read during disconnect monitoring so pipelined requests are never dropped and response ordering remains intact.

Docs and tests:
- Add unit and integration tests covering query timeout interruption, connection usability after timeout, pipelined request preservation, and disconnect-triggered cancellation releasing concurrency slots.
- Update `README.md` with `--query-timeout`.

No wire-protocol change; `luna-go` and `lunactl` continue to work unmodified.

## Capabilities

### New Capabilities
None.

### Modified Capabilities
- `query-execution`: Adds server-side per-statement timeout enforcement and immediate DuckDB interruption on client disconnect or write failure while preserving session integrity and pipelined request handling.

## Impact

Code:
- `luna/src/args.rs`: adds `--query-timeout` (validated `>= 1`).
- `luna/src/tcp_server.rs`: captures `InterruptHandle`, adds a 1-slot lookahead request buffer on the read half, races execution against timeout and disconnect signals, calls `interrupt()`, and ensures the blocking task exits cleanly before reusing `conn`.
- `luna/src/gen_work.rs`: leaves streaming intact and ensures interrupted DuckDB errors are returned cleanly as Arrow IPC error batches.
- `luna/tests/tcp_server_tests.rs`: adds timeout, disconnect-cancellation, slot-release, and pipelined-request tests.

Dependencies: none. Uses `duckdb::Connection::interrupt_handle()` already available in `duckdb 1.4.3`.

Docs: `README.md` flags table documents `--query-timeout`.
