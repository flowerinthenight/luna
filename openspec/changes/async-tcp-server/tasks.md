## 1. Test scaffolding

The `luna` crate is a binary with no lib target and no dev-dependencies, so integration tests drive the real server over TCP by spawning `env!("CARGO_BIN_EXE_luna")`. This group lands first so the rewrite is checked against observed behavior, not assumptions.

- [ ] 1.1 Add `dev-dependencies` to `luna/Cargo.toml` (tokio, arrow-ipc, arrow-array, arrow-schema, anyhow) and verify `cargo test --no-run` builds
- [ ] 1.2 Add `luna/tests/common/mod.rs` with a harness that picks a free port by probe-binding and releasing it, spawns the server binary with chosen flags, waits for the port to accept, and kills the child on drop; verify a smoke test that starts and stops the server passes
- [ ] 1.3 Add an Arrow IPC response reader helper that decodes a stream into record batches and exposes the `(input, error)` error shape; verify it round-trips a known-good response captured from the current server
- [ ] 1.4 Write characterization tests that pass against the CURRENT binary: single `q:` query returns rows, single `x:` execute returns `OK`, empty result returns `EMPTY`, invalid SQL returns the database error text, unknown prefix and malformed frame return errors without closing the connection; verify all pass on an unmodified build

## 2. Specification tests for new behavior

These fail against the current binary and define done for groups 3 through 6.

- [ ] 2.1 Add a test for `tcp-api` complete consumption: write two full frames in one `write_all` and assert two responses come back, both correct; verify it fails today (second command dropped)
- [ ] 2.2 Add a test for `tcp-api` bounded frame length: send a header declaring more than 16 MiB and assert the connection is closed without the server's memory growing; verify it fails today
- [ ] 2.3 Add tests for `query-execution` per-connection sessions: `BEGIN`/`INSERT`/`COMMIT` on one connection commits and is visible elsewhere; `BEGIN`/`INSERT`/`ROLLBACK` discards; a temp table created on a connection is visible to a later statement on that same connection but not to a second connection; verify these fail today
- [ ] 2.4 Add a test for `tcp-api` response ordering: a slow query followed by a fast one on the same connection returns responses in request order; verify the assertion holds
- [ ] 2.5 Add tests for `tcp-api` auth with `--passwd` set: correct `AUTH` returns `OK` and unlocks the connection, wrong password returns `DENIED` and closes, a second connection must authenticate independently; verify all pass today

## 3. Frame decoding

- [ ] 3.1 Add `tokio-util` with the `codec` feature to the workspace and crate manifests and verify `cargo build` succeeds with no new transitive crates in `Cargo.lock` (it is already present at 0.7.16)
- [ ] 3.2 Implement a `Decoder` in `tcp_server.rs` parsing `$<len>\r\n<prefix><payload>\r\n` into a typed request (`Execute`, `Query`, `Auth`), returning a typed error for unknown prefix and malformed input; verify `#[cfg(test)]` unit tests cover split frames, two frames in one buffer, trailing partial bytes, unknown prefix, and a payload containing embedded CRLF
- [ ] 3.3 Enforce the 16 MiB ceiling at header parse time, before payload accumulation, and verify a unit test asserts the decoder errors on an oversized declared length without reserving the buffer
- [ ] 3.4 Drive the decoder from `FramedRead` in `handle_stream`, replacing the manual read loop, and verify tests 2.1 and 2.2 now pass

## 4. Execution path

- [ ] 4.1 Convert `proto_duck_execute`, `proto_duck_query`, and `proto_write_error` in `gen_work.rs` into plain synchronous functions that write Arrow IPC into an in-memory buffer and emit chunks through a `tokio::sync::mpsc::Sender<Vec<u8>>` via `blocking_send`, returning early when the receiver is gone; verify unit tests assert chunking after the schema and after each batch
- [ ] 4.2 Give `TcpServer` the base `Connection` and have each accepted connection `try_clone()` one connection for its lifetime; verify test 2.3's transaction and temp-table cases pass
- [ ] 4.3 Dispatch each decoded request through `spawn_blocking`, moving the connection into the closure and recovering it from the `JoinHandle` return value; verify no `block_on` remains in the request path (`grep -rn 'block_on' luna/src` returns only runtime setup in `main.rs`)
- [ ] 4.4 Drain the mpsc receiver in the connection task and `write_all` each chunk to the socket, with channel capacity 4; verify a large-result test streams progressively rather than buffering, by asserting first bytes arrive before the query completes
- [ ] 4.5 Delete `luna/src/ipc_writer.rs` and its `mod` declaration; verify `cargo build` succeeds and the full test suite still passes

## 5. Concurrency bound

- [ ] 5.1 Add `--max-concurrent-queries` to `args.rs`, defaulting to `num_cpus::get()`, and verify `luna --help` shows it and the startup log reports the resolved value
- [ ] 5.2 Acquire a `tokio::sync::Semaphore` permit around each database dispatch, not around `bcrypt` verification; verify an integration test with `--max-concurrent-queries 2` and four concurrent slow queries observes at most two executing at once and all four completing
- [ ] 5.3 Set `max_blocking_threads` on the runtime builder to a small constant above the semaphore size (resolves design.md open question) and verify the server starts and serves under the 5.2 test
- [ ] 5.4 Move `bcrypt::verify` onto the blocking pool without taking a permit; verify auth tests in 2.5 still pass and a login succeeds while the query semaphore is saturated

## 6. Listener robustness

- [ ] 6.1 Move `TcpListener::bind` out of the spawned thread so the error returns to `main`; verify starting a second server on an in-use port exits non-zero with a clear message instead of running with no listener
- [ ] 6.2 Replace `accept().await.unwrap()` with log-and-continue plus a short backoff on consecutive failures; verify a unit or integration test confirms the loop survives an induced accept error and later connections succeed
- [ ] 6.3 Verify a client disconnecting mid-request and mid-result leaves the server serving other connections, with a test that abandons a large result and then queries successfully on a new connection

## 7. Removal and cleanup

- [ ] 7.1 Delete `WorkPool`, `WorkCmd`, and the `tx_wait`/`rx_wait` plumbing from `gen_work.rs`, and the `WorkPool` construction and `wp.close()` from `main.rs`; verify `cargo build` succeeds and the full suite passes
- [ ] 7.2 Drop `async-channel` from the workspace and crate manifests if no caller remains, and verify `cargo build` succeeds
- [ ] 7.3 Confirm graceful shutdown still works: verify Ctrl-C exits cleanly with connections open and with a query in flight
- [ ] 7.4 Run `cargo fmt`, `cargo clippy --all-targets`, and `cargo test`; verify clippy is clean and all tests pass

## 8. Documentation

- [ ] 8.1 Document `--max-concurrent-queries` in the README flags section and verify the documented default matches `args.rs`
- [ ] 8.2 Document the 16 MiB frame limit and the per-connection session guarantee (transactions, temp tables, session settings) in the README API specs section; verify the described behavior matches the tests in groups 2 and 3
- [ ] 8.3 Note in the change's release summary that downgrading reintroduces the per-request session bug, so client code relying on multi-statement transactions breaks on rollback
