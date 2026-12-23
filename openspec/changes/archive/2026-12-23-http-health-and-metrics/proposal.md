# Proposal

## Why

Kubernetes and cloud load balancers currently have no HTTP health, readiness, or metrics endpoint for Luna. Probing the TCP SQL port `7688` directly creates connection and authentication log noise when `--passwd` is enabled, cannot distinguish a starting or shutting-down server from a ready one, and gives operators no visibility into queued queries, active connections, or DuckDB memory consumption.

## What Changes

CLI configuration:
- Add `--health-host-port` (optional `host:port`, default `?` meaning disabled for backwards compatibility; e.g., `0.0.0.0:7689`) in `luna/src/args.rs`.

Minimal HTTP observability server:
- When `--health-host-port` is set to a value other than `?`, bind a lightweight Tokio HTTP/1.1 listener (without adding a heavy web framework) and fail startup with a non-zero exit if binding fails.
- Expose `GET /healthz`, returning `200 OK` while the process is running.
- Expose `GET /readyz`, returning `200 OK` only after DuckDB initialization and TCP `7688` bind succeed, and switching to `503 Service Unavailable` immediately when graceful shutdown is signaled so load balancers and Kubernetes drain traffic cleanly.
- Expose `GET /metrics` in Prometheus text exposition format with `luna_active_connections`, `luna_active_queries`, `luna_queued_queries`, `luna_queries_total{status="ok|error|timeout|cancelled"}`, `luna_max_concurrent_queries`, and `luna_duckdb_memory_bytes` (queried from DuckDB's `duckdb_memory()`).
- Return `404 Not Found` for unknown paths and `405 Method Not Allowed` for non-GET methods.

Docs and tests:
- Add unit and integration tests for HTTP parsing, `/healthz`, `/readyz` transition on shutdown, `/metrics` counters and memory reporting, error statuses, and bind-failure exit.
- Update `README.md` with `--health-host-port`, endpoints, and Kubernetes probe examples.

No wire-protocol change on port `7688`; `luna-go` and `lunactl` continue to work unmodified.

## Capabilities

### New Capabilities
- `observability-http`: Optional HTTP/1.1 health, readiness, and Prometheus metrics endpoint for container orchestration, load balancer probes, and runtime monitoring.

### Modified Capabilities
None. Existing `tcp-api` and `query-execution` requirements are unchanged.

## Impact

Code:
- `luna/src/args.rs`: adds `--health-host-port`.
- `luna/src/metrics.rs` (new): lightweight atomic counters (`ServerMetrics`) plus cached/bounded DuckDB memory snapshot helper.
- `luna/src/health_server.rs` (new): minimal Tokio HTTP/1.1 server serving `/healthz`, `/readyz`, and `/metrics`.
- `luna/src/tcp_server.rs`: increments connection, active query, queued query, and query outcome counters via RAII guards.
- `luna/src/main.rs`: initializes shared metrics and readiness state, binds the HTTP server when enabled, marks ready after TCP bind, marks not-ready on shutdown signal, and shuts down cleanly.
- `luna/tests/tcp_server_tests.rs`: adds integration tests for all HTTP endpoints and readiness lifecycle.

Dependencies: none. Implemented directly on `tokio::net::TcpListener`.

Docs: `README.md` documents `--health-host-port`, exposed metrics, and probe configuration.
