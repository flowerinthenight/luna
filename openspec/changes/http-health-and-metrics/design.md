# Design

## Context

Recommended implementation order: 4 of 6 (after `query-timeout-and-cancellation`); see `openspec/ROADMAP.md`.

See `proposal.md` for motivation. Today Luna binds only one TCP listener (`--api-host-port`, default `0.0.0.0:7688`). Container orchestrators (EKS, GKE) and load balancers (NLB, ALB) need unauthenticated HTTP health/readiness probes and a Prometheus scrape endpoint without polluting TCP connection logs or opening authenticated SQL sessions.

## Goals / Non-Goals

**Goals:**
- Provide `/healthz`, `/readyz`, and `/metrics` over HTTP/1.1 when `--health-host-port` is configured.
- Add zero new crate dependencies (reuse `tokio::net::TcpListener`).
- Keep probe latency low and prevent metrics scrapes from competing with client queries for `--max-concurrent-queries` permits.
- Flip `/readyz` to `503` immediately when shutdown starts.

**Non-Goals:**
- Full HTTP/2, TLS, or authentication on the observability port (bind to an internal interface or restrict via NetworkPolicy/SecurityGroup).
- Adding a heavy web framework (`axum`, `actix-web`, or `hyper`).
- Per-client or per-query high-cardinality Prometheus labels (only bounded `status` labels).

## Decisions

### Minimal Tokio HTTP/1.1 responder in `luna/src/health_server.rs`

Each accepted connection on `--health-host-port` reads the HTTP request line and headers (capped at 8 KiB with a short read timeout), parses `METHOD` and `PATH`, ignores query strings, writes a single `HTTP/1.1 <status>\r\nContent-Type: ...\r\nContent-Length: ...\r\nConnection: close\r\n\r\n<body>` response, and closes cleanly.

*Alternative considered.* Pulling in `axum` or `hyper`. Rejected because Luna only needs three static read-only endpoints; a ~120-line Tokio handler compiles instantly, adds zero dependencies, and keeps the attack surface tiny.

### Lock-free atomic metrics in `luna/src/metrics.rs`

Define `ServerMetrics` holding `AtomicU64` / `AtomicBool` fields:
- `ready: AtomicBool` (false until DuckDB init and TCP `7688` bind succeed; flipped to false immediately when `shutdown` signal arrives)
- `max_concurrent_queries: usize`
- `active_connections: AtomicU64`
- `active_queries: AtomicU64`
- `queued_queries: AtomicU64`
- `queries_ok: AtomicU64`
- `queries_error: AtomicU64`
- `queries_timeout: AtomicU64`
- `queries_cancelled: AtomicU64`

Update connection, queued, and active gauges via small RAII drop guards in `tcp_server.rs` so panics, errors, and early disconnects can never leak a gauge count.

Note on `timeout` and `cancelled` status counters: if `query-timeout-and-cancellation` has not yet landed when implementing this change, wire `ok` and `error` now and increment `timeout`/`cancelled` at 0 until cancellation hooks are added (or land `query-timeout-and-cancellation` first so all four outcomes are wired immediately).

### Lightweight DuckDB memory snapshot for `luna_duckdb_memory_bytes`

Querying `SELECT COALESCE(SUM(memory_usage_bytes), 0) FROM duckdb_memory();` on a cloned connection works without acquiring a client query permit, because `duckdb_memory()` reads internal buffer manager counters. To avoid running even that lightweight query excessively under aggressive scraping, cache the last snapshot behind a `Mutex<(Instant, u64)>` with a short TTL (e.g., 2 seconds), running the query on `tokio::task::spawn_blocking`.

## Risks / Trade-offs

- **No keep-alive on health port:** Returning `Connection: close` per request simplifies parsing and avoids lingering idle HTTP sockets, which is standard and completely fine for 5s to 30s Kubernetes probe and Prometheus scrape intervals.
- **Port conflict:** Binding `--health-host-port` happens during startup before marking ready; a bind error aborts startup with a non-zero exit so misconfigurations fail fast.
