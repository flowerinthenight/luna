# Tasks

## 1. CLI flag

- [ ] 1.1 Add `--query-timeout` (optional positive integer seconds, parsed with existing `parse_positive_usize` helper) to `luna/src/args.rs`; verify `cargo build` succeeds, `--help` documents `--query-timeout`, and `--query-timeout 0` exits non-zero

## 2. Timeout and disconnect interruption

- [ ] 2.1 Thread `query_timeout: Option<Duration>` from `luna/src/main.rs` into `TcpServer::bind` and `handle_stream` in `luna/src/tcp_server.rs`; capture `conn.interrupt_handle()` before moving `conn` into `tokio::task::spawn_blocking`
- [ ] 2.2 Add a single-slot `pending_req` lookahead buffer in `handle_stream` so pipelined requests arriving during active execution are preserved in FIFO order and never misclassified as disconnects
- [ ] 2.3 Update the per-statement receive loop in `handle_stream` to `tokio::select!` over `rx.recv()`, the optional `query_timeout` timer (started after acquiring the semaphore permit), and `framed.next()` (only when `pending_req.is_none()`); call `interrupt_handle.interrupt()` on timeout, read EOF/IO error, or write failure
- [ ] 2.4 Handle timeout completion cleanly: await the blocking task to reclaim `conn`, write an Arrow IPC `(input, error)` batch reporting the timeout if zero result bytes were sent (otherwise stop streaming without corrupting framing), and keep the connection open and usable for subsequent requests

## 3. Integration tests

- [ ] 3.1 Add an integration test starting Luna with `--query-timeout 1`, running a slow CPU-bound query (e.g., heavy recursive CTE or large cross-join/range aggregation), asserting an Arrow IPC error batch reporting timeout is returned, and asserting a follow-up `SELECT 1;` succeeds on the same connection; verify `cargo test` passes
- [ ] 3.2 Add an integration test verifying a client started with `--query-timeout 5` succeeds normally on a fast query; verify `cargo test` passes
- [ ] 3.3 Add an integration test starting Luna with `--max-concurrent-queries 1`, submitting a slow query on connection A, disconnecting A immediately before any batch arrives, and asserting connection B completes `SELECT 1;` promptly; verify `cargo test` passes
- [ ] 3.4 Add an integration test sending two pipelined requests (a moderately slow query A followed immediately by fast query B) on one connection and asserting both responses return in order without dropping B; verify `cargo test` passes

## 4. Docs and final verification

- [ ] 4.1 Document `--query-timeout` in `README.md`; verify flag name matches `./target/debug/luna --help`
- [ ] 4.2 Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`; verify zero warnings and all tests pass
