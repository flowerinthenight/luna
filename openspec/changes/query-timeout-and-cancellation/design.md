# Design

## Context

Recommended implementation order: 3 of 6 (after `offline-extensions-and-init-sql`); see `openspec/ROADMAP.md`.

See `proposal.md` for motivation. Today `handle_stream` in `luna/src/tcp_server.rs` moves `conn` into `tokio::task::spawn_blocking`, awaits chunks from `rx.recv().await`, and exits the loop if `write_half.write_all(&chunk).await` fails. Because `proto_duck_query` only notices a closed `tx` channel between yielded batches, a DuckDB statement blocked inside execution (computing a large join, reading a slow S3 object, or running a heavy aggregation) keeps holding CPU, RAM, and its `Semaphore` permit until it finishes naturally. There is also no per-statement timeout.

`duckdb 1.4.3` exposes `Connection::interrupt_handle(&self) -> Arc<InterruptHandle>` with a thread-safe `interrupt(&self)` method that signals DuckDB to abort the currently running query and return an `Interrupt Error`.

## Goals / Non-Goals

**Goals:**
- Cancel running DuckDB execution immediately when `--query-timeout` expires.
- Cancel running DuckDB execution immediately when the client disconnects (read EOF/error or write error).
- Preserve pipelined requests arriving while a statement is running (no dropped frames, strict FIFO response ordering).
- Ensure the blocking task always drops cleanly before reusing `conn` or returning its permit.

**Non-Goals:**
- Client-initiated cancel protocol frame (would require a wire-protocol change impacting `luna-go` and `lunactl`).
- Per-session `SET` query timeout overrides.
- Interrupting `acquire_owned()` queue waits (waiting clients are already preserved per `query-execution`; disconnect while waiting simply cancels the future cleanly before acquiring `conn`).

## Decisions

### Single-slot lookahead buffer for pipelined reads during execution

Because the TCP stream is split into `(read_half, write_half)`, `handle_stream` can poll `framed.next()` concurrently with `rx.recv()` inside `tokio::select!` while a statement is executing:
- Maintain `pending_req: Option<Result<Request, FrameError>>` per connection.
- At the top of the main request loop, drain `pending_req.take()` before calling `framed.next().await`.
- While executing a statement (and only when `pending_req.is_none()`), include `framed.next()` in the `select!` loop:
  - `None` or `Some(Err(FrameError::Io(_)))` -> client disconnected; trigger `interrupt_handle.interrupt()` and mark disconnected.
  - `Some(Ok(req))` or `Some(Err(FrameError::FrameTooLarge))` -> store in `pending_req` and stop polling `framed.next()` until the current statement completes (this prevents unbounded buffering and preserves exact FIFO order).

*Alternative considered.* Checking only `write_half.write_all` failure. Does not detect a client closing its socket before the first batch arrives, which is the exact case when a slow query hangs before yielding any rows.

### Timeout handling always reclaims `conn` and emits an ordered error batch

When `--query-timeout` is configured:
1. Create a `sleep(timeout)` future (pinned) once per statement, starting when DuckDB execution begins (after acquiring the concurrency permit, so queue wait time does not unfairly consume execution timeout).
2. If the timer fires before `rx` closes:
   - Call `interrupt_handle.interrupt()`.
   - Drain remaining chunks from `rx` (dropping any partial un-written bytes only if none were written; if Arrow IPC header/batches were already written, stop emitting batches and follow existing mid-stream error handling or emit an error batch cleanly).
   - Await `join.await?` to guarantee DuckDB finished unwinding and `conn` is returned intact.
   - Wait: if zero bytes of the query result were written to `write_half`, write `encode_status_ipc(&sql, "query timed out after <N>s")` so the client gets a clean Arrow IPC error batch and the connection stays reusable. If bytes were already streamed, emit a finish/close cleanly and log the timeout (mirroring DuckDB's mid-stream failure handling so Arrow IPC framing is never corrupted by concatenating a second schema mid-stream).
   - Restore `conn_slot = Some(conn)` and continue the loop.

### Disconnect handling lets the blocking task finish releasing resources

On read disconnect or write failure:
1. Call `interrupt_handle.interrupt()`.
2. Drop `rx` so any batch already produced is discarded immediately.
3. Do not wait forever on `join` inside `handle_stream` only if unnecessary; actually, dropping the `JoinHandle` lets the blocking task finish unwinding DuckDB on its thread and drop `_permit` as soon as DuckDB reacts to the interrupt, while immediately freeing the connection task and socket.

### Race condition between completion and timeout

Because `interrupt_handle.interrupt()` may be called just as DuckDB finishes returning the last batch, track whether the timeout branch actually fired (`timed_out: bool`). If the query succeeded just before the interrupt took effect, DuckDB returns `Ok`, and Luna handles the timeout status consistently without double-writing an IPC response on the wire.

## Risks / Trade-offs

- **Interrupt granularity inside DuckDB extensions:** DuckDB checks the interrupt flag frequently in vectorized operators, though certain blocking HTTP/S3 socket reads inside `httpfs` may finish their current read chunk before observing the interrupt. Still strictly better than waiting for the entire query.
- **Partial stream on timeout:** Once an Arrow IPC stream header has been written to the socket, injecting an `(input, error)` RecordBatch with a different schema would violate Arrow IPC stream framing. Handling pre-first-byte timeouts with `(input, error)` and post-first-byte timeouts by aborting the stream cleanly preserves protocol validity (and matches the `Statement outcome reporting` requirement).
