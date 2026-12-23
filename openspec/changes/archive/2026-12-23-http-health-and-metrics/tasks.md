# Tasks

## 1. CLI flag and metrics module

- [x] 1.1 Add `--health-host-port` (default `?`) to `luna/src/args.rs`; verify `cargo build` succeeds and `./target/debug/luna --help` lists `--health-host-port`
- [x] 1.2 Create `luna/src/metrics.rs` implementing `ServerMetrics` with atomic readiness state, connection/active/queued gauges, `queries_total` counters (`ok`, `error`, `timeout`, and `cancelled`), `max_concurrent_queries`, RAII drop guards, and a TTL-cached `duckdb_memory()` reader returning `luna_duckdb_memory_bytes`; verify unit tests cover Prometheus text formatting and guard decrement behavior

## 2. Minimal HTTP/1.1 observability server

- [x] 2.1 Create `luna/src/health_server.rs` binding a `tokio::net::TcpListener` with bounded request-header read size (8 KiB) and read timeout, routing `GET /healthz` (`200`), `GET /readyz` (`200` when ready, `503` otherwise), `GET /metrics` (`200`, `text/plain; version=0.0.4`), unknown paths (`404`), and non-GET methods (`405`)
- [x] 2.2 Instrument `luna/src/tcp_server.rs` with `ServerMetrics` guards for active connections, queued queries (while waiting for semaphore permit), active queries, and query outcomes
- [x] 2.3 Wire `--health-host-port` into `luna/src/main.rs`: bind the HTTP listener when not `?` (failing startup non-zero on bind error), set `ready = true` only after DuckDB initialization and TCP `7688` bind succeed, flip `ready = false` immediately upon shutdown signal, and await clean task shutdown

## 3. Integration tests

- [x] 3.1 Add integration tests in `luna/tests/tcp_server_tests.rs` verifying `/healthz` returns `200`, `/readyz` returns `200` while running and flips to `503` during shutdown, `/does-not-exist` returns `404`, and `POST /healthz` returns `405`; verify `cargo test` passes
- [x] 3.2 Add an integration test scraping `/metrics` after running a successful query and a failing query, asserting all required metric names and incremented `status="ok"` / `status="error"` counters plus non-negative `luna_duckdb_memory_bytes`; verify `cargo test` passes
- [x] 3.3 Add a negative startup test verifying an already-bound `--health-host-port` exits non-zero; verify `cargo test` passes

## 4. Docs and final verification

- [x] 4.1 Document `--health-host-port`, exposed endpoints, Prometheus metrics, and Kubernetes liveness/readiness probe snippets in `README.md`
- [x] 4.2 Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`; verify zero warnings and all tests pass
