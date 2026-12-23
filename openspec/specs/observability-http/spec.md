# observability-http Specification

## Purpose

Defines an optional HTTP/1.1 observability listener for Luna, exposing liveness probes, readiness probes reflecting startup and shutdown state, and Prometheus-compatible runtime metrics for container orchestration and monitoring.

## Requirements

### Requirement: Optional HTTP observability listener

The server SHALL expose an optional `--health-host-port` command line flag accepting a `host:port` bind address (defaulting to `?`, meaning disabled). When enabled, Luna SHALL bind the HTTP listener during startup and exit with a non-zero status if binding fails.

#### Scenario: Disabled by default

- **WHEN** the server starts without `--health-host-port`
- **THEN** no HTTP observability port is bound

#### Scenario: Bind failure exits non-zero

- **WHEN** the server starts with `--health-host-port` pointing to an address already in use
- **THEN** the server logs the error and exits with a non-zero status

### Requirement: Liveness and readiness probes

When the HTTP listener is enabled, `GET /healthz` SHALL return `200 OK` while the process is running, and `GET /readyz` SHALL return `200 OK` only while the TCP API listener is bound and not shutting down, returning `503 Service Unavailable` before readiness and once graceful shutdown begins.

#### Scenario: Healthy and ready while serving

- **WHEN** Luna finishes initializing DuckDB and binds the TCP listener
- **THEN** `GET /healthz` returns `200 OK`
- **AND** `GET /readyz` returns `200 OK`

#### Scenario: Readiness drops on shutdown signal

- **WHEN** a shutdown signal (`SIGINT` or `SIGTERM`) is received
- **THEN** `GET /readyz` immediately transitions to `503 Service Unavailable` while in-flight requests drain

### Requirement: Prometheus metrics endpoint

When the HTTP listener is enabled, `GET /metrics` SHALL return HTTP `200 OK` with `Content-Type: text/plain; version=0.0.4` containing current connection, concurrency, query outcome, and DuckDB memory metrics.

#### Scenario: Metrics reflect server state

- **WHEN** a client scrapes `GET /metrics`
- **THEN** the response includes `luna_active_connections`, `luna_active_queries`, `luna_queued_queries`, `luna_max_concurrent_queries`, `luna_queries_total` labeled by `status` (`ok`, `error`, `timeout`, and `cancelled`), and `luna_duckdb_memory_bytes`

### Requirement: Unknown path and method handling

When the HTTP listener is enabled, requests for unknown paths SHALL return `404 Not Found` and non-GET requests for known paths SHALL return `405 Method Not Allowed`.

#### Scenario: Unknown route

- **WHEN** a client requests `GET /does-not-exist`
- **THEN** the server returns `404 Not Found`

#### Scenario: Unsupported HTTP method

- **WHEN** a client requests `POST /healthz`
- **THEN** the server returns `405 Method Not Allowed`
