# Tasks

## 1. Dependencies and CLI flags

- [x] 1.1 Add `tokio-rustls` (compatible with `rustls 0.23`, `default-features = false`, `features = ["ring", "tls12", "logging"]`) and `rustls-pemfile` to `Cargo.toml` and `luna/Cargo.toml`; verify `cargo check` succeeds without pulling in `aws-lc-rs`
- [x] 1.2 Add optional `--tls-cert`, `--tls-key`, and `--tls-client-ca` flags to `luna/src/args.rs`; verify `./target/debug/luna --help` lists all three flags

## 2. TLS loader and generic stream handling

- [x] 2.1 Create `luna/src/tls.rs` implementing `build_tls_acceptor(cert, key, client_ca) -> Result<Option<TlsAcceptor>>`, validating complete flag combinations, loading server cert chain, private key, and optional client CA bundle using `rustls::crypto::ring::default_provider()`, and returning `Ok(None)` when all flags are omitted; verify unit tests cover partial flags, missing files, and invalid PEM inputs
- [x] 2.2 Refactor `handle_stream` in `luna/src/tcp_server.rs` to be generic over `AsyncRead + AsyncWrite + Unpin + Send + 'static` using `tokio::io::split(stream)`, pass optional `Arc<TlsAcceptor>` into `TcpServer::bind`, and perform the TLS handshake inside the per-connection task with a 10-second timeout
- [x] 2.3 Build the optional `TlsAcceptor` in `luna/src/main.rs` before binding the TCP listener and pass it to `TcpServer::bind`; verify startup logs indicate whether TLS or mTLS is enabled

## 3. Integration tests

- [x] 3.1 Add integration tests in `luna/tests/tcp_server_tests.rs` (generating ephemeral test certificates at test runtime with a dev-dependency or OpenSSL helper) verifying: valid TLS connection with `AUTH` and query, valid mTLS client succeeds, missing/untrusted mTLS client is rejected without affecting sibling clients, and plaintext connection to TLS listener fails cleanly without stalling the accept loop
- [x] 3.2 Add negative startup tests verifying partial flags (`--tls-cert` without `--tls-key`, `--tls-client-ca` without server cert/key) and invalid PEM files exit non-zero before binding the TCP listener; verify `cargo test` passes
- [x] 3.3 Confirm existing plaintext tests continue to pass unchanged when TLS flags are omitted

## 4. Docs and final verification

- [x] 4.1 Document `--tls-cert`, `--tls-key`, and `--tls-client-ca` in `README.md` flags table and Security section
- [x] 4.2 Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`; verify zero warnings and all tests pass
