# Design

## Context

Recommended implementation order: 5 of 6 (after `http-health-and-metrics`); see `openspec/ROADMAP.md`.

See `proposal.md` for motivation. `Cargo.toml` already pins `rustls = { version = "0.23.35", default-features = false, features = ["ring", "logging", "std", "tls12"] }`. Today `TcpServer::run` passes raw `TcpStream` directly into `handle_stream`, which calls `stream.into_split()`.

## Goals / Non-Goals

**Goals:**
- Support optional TLS and optional mTLS on `--api-host-port` without changing the inner wire protocol.
- Reuse the workspace's existing `rustls` 0.23 (`ring`) configuration with minimal new dependencies (`tokio-rustls` and `rustls-pemfile`).
- Fail fast on invalid TLS flag combinations or malformed PEM files before opening the listener.
- Keep plaintext behavior and performance unchanged when TLS flags are omitted.

**Non-Goals:**
- Automatic certificate rotation / hot-reloading without restart.
- Encrypting the optional `--health-host-port` HTTP server (meant for in-cluster probes).
- Disabling or deprecating plaintext mode.

## Decisions

### Minimal `luna/src/tls.rs` loader

Add `build_tls_acceptor(cert_path, key_path, client_ca_path) -> Result<Option<TlsAcceptor>>`:
1. If all three options are `None`, return `Ok(None)`.
2. Reject partial configs (`cert` without `key`, `key` without `cert`, or `client_ca` without `cert` + `key`).
3. Parse server certificate chain via `rustls_pemfile::certs` and server private key via `rustls_pemfile::private_key` (supporting PKCS#8, RSA, and EC private keys).
4. Ensure `rustls::crypto::ring::default_provider()` is explicitly installed or passed via `ServerConfig::builder_with_provider(...)` so there is no reliance on implicit global provider selection.
5. If `client_ca_path` is provided, load certificates into a `RootCertStore` and build `WebPkiClientVerifier::builder_with_provider(...)`; otherwise use `with_no_client_auth()`.
6. Return `Ok(Some(TlsAcceptor::from(Arc::new(config))))`.

### Generic `handle_stream` using `tokio::io::split`

Change `handle_stream` signature in `luna/src/tcp_server.rs` from:
`async fn handle_stream(stream: TcpStream, ...)`
to:
`async fn handle_stream<S>(stream: S, ...) where S: AsyncRead + AsyncWrite + Unpin + Send + 'static`

Replace `stream.into_split()` with `tokio::io::split(stream)`. For plaintext `TcpStream` it works identically (with minimal overhead); for `tokio_rustls::server::TlsStream<TcpStream>` it avoids any duplicated protocol logic.

### Per-connection handshake with bounded timeout

In `TcpServer::run`, keep the accept loop non-blocking:
- Clone `Arc<TlsAcceptor>` into the spawned connection task.
- Inside the spawned task, run `tokio::time::timeout(Duration::from_secs(10), acceptor.accept(stream)).await`.
- Log handshake error or timeout and return cleanly, leaving the accept loop and all sibling connections completely unaffected.

## Risks / Trade-offs

- **`tokio::io::split` mutex overhead:** `tokio::io::split` uses an internal `BiLock`, which is negligible compared to DuckDB execution and Arrow IPC serialization.
- **Client compatibility:** `luna-go` and `lunactl` will need TLS dial options when connecting to a TLS-enabled Luna server (tracked separately in those repos); plaintext mode remains the default for full backwards compatibility.
- **New crate versions:** Pin `tokio-rustls` compatible with `rustls 0.23.x` and `rustls-pemfile 2.x` in `[workspace.dependencies]` (with `default-features = false` and `ring` enabled where needed) to avoid pulling in `aws-lc-rs`.
