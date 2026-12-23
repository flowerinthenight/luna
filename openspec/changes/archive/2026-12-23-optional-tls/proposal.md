# Proposal

## Why

Luna's TCP protocol currently runs strictly over plaintext, including the `AUTH <password>\r\n` command, SQL statements, and returned Arrow IPC billing data. While acceptable inside a fully trusted private network, enterprise security reviews in client-owned VPCs often require encryption in transit (and optionally mutual TLS) between clients and the analytics server.

## What Changes

CLI configuration and startup validation:
- Add `--tls-cert` (optional path to server certificate chain PEM file), `--tls-key` (optional path to server private key PEM file), and `--tls-client-ca` (optional path to client CA certificate bundle PEM file for mutual TLS) in `luna/src/args.rs`.
- Reuse the workspace's existing `rustls` 0.23 (`ring`, `tls12`) dependency, adding `tokio-rustls` and `rustls-pemfile`.
- Fail startup with a clear error and non-zero exit if only one of `--tls-cert` or `--tls-key` is provided, if `--tls-client-ca` is set without both `--tls-cert` and `--tls-key`, or if any PEM file is missing, unreadable, or invalid.

TLS listener support:
- Generalize `handle_stream` in `luna/src/tcp_server.rs` over `AsyncRead + AsyncWrite + Unpin + Send + 'static` so both plaintext `TcpStream` and encrypted `TlsStream<TcpStream>` share identical framing, authentication, execution, and ordering code.
- Perform the TLS handshake inside each connection's spawned task with a bounded handshake timeout so a slow or non-TLS peer cannot block the accept loop or tie up tasks indefinitely.
- Keep plaintext behavior completely unchanged when no TLS flags are provided.

Docs and tests:
- Add integration tests covering valid TLS connections, optional mTLS (accepted valid client cert, rejected missing/untrusted client cert), invalid flag combinations, invalid PEM startup errors, and plaintext regression check.
- Update `README.md` with `--tls-cert`, `--tls-key`, and `--tls-client-ca`, plus client guidance.

No wire-protocol change inside the transport stream; RESP framing, `AUTH`, and Arrow IPC remain identical.

## Capabilities

### New Capabilities
None.

### Modified Capabilities
- `tcp-api`: Adds optional transport-level TLS and mutual TLS wrapping the existing wire protocol while leaving plaintext mode unchanged when TLS flags are omitted.

## Impact

Code and dependencies:
- `Cargo.toml` and `luna/Cargo.toml`: add `tokio-rustls` and `rustls-pemfile` reusing the existing `rustls` 0.23 (`ring`) configuration.
- `luna/src/args.rs`: adds `--tls-cert`, `--tls-key`, and `--tls-client-ca`.
- `luna/src/tls.rs` (new): loads server cert/key and optional client CA into a `rustls::ServerConfig` and returns a `tokio_rustls::TlsAcceptor`.
- `luna/src/tcp_server.rs`: accepts optional `TlsAcceptor`, runs per-connection handshake with timeout, and makes `handle_stream` generic over `AsyncRead + AsyncWrite + Unpin + Send + 'static`.
- `luna/src/main.rs`: builds the optional `TlsAcceptor` at startup and passes it to `TcpServer::bind`.
- `luna/tests/tcp_server_tests.rs`: adds TLS, mTLS, handshake-failure, and invalid-config tests.

Docs: `README.md` flags table and Security section document TLS and mTLS configuration.
