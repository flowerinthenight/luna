## ADDED Requirements

### Requirement: Optional TLS and mutual TLS transport

The server SHALL expose optional `--tls-cert`, `--tls-key`, and `--tls-client-ca` command line flags. When `--tls-cert` and `--tls-key` are configured, Luna SHALL terminate TLS on its TCP API listener and run the existing wire protocol unchanged inside the encrypted stream. When `--tls-client-ca` is also configured, Luna SHALL require and verify client certificates against that CA bundle (mutual TLS).

#### Scenario: Plaintext unchanged when TLS flags omitted

- **WHEN** the server starts without `--tls-cert`, `--tls-key`, or `--tls-client-ca`
- **THEN** the listener accepts plaintext TCP connections exactly as before

#### Scenario: Valid TLS connection succeeds

- **WHEN** the server starts with valid `--tls-cert` and `--tls-key` PEM files and a client connects using TLS trusting that certificate
- **THEN** `AUTH` (if configured), execute, and query requests succeed identically to plaintext mode

#### Scenario: Mutual TLS enforces client certificates

- **WHEN** the server starts with `--tls-cert`, `--tls-key`, and `--tls-client-ca`
- **THEN** a client presenting a certificate signed by the configured CA succeeds
- **AND** a client presenting no certificate or an untrusted certificate is rejected during the TLS handshake without affecting other connections

### Requirement: TLS configuration validation at startup

The server SHALL validate TLS flags and PEM files before binding the TCP listener, exiting with a non-zero status on incomplete flags or unreadable/invalid PEM inputs.

#### Scenario: Only one of cert or key supplied

- **WHEN** the server starts with `--tls-cert` and without `--tls-key` (or vice versa)
- **THEN** the server logs a clear error and exits with a non-zero status

#### Scenario: Client CA supplied without server cert and key

- **WHEN** the server starts with `--tls-client-ca` and without `--tls-cert` and `--tls-key`
- **THEN** the server logs a clear error and exits with a non-zero status

#### Scenario: Invalid PEM file rejected

- **WHEN** `--tls-cert`, `--tls-key`, or `--tls-client-ca` points to a missing or malformed PEM file
- **THEN** the server logs a clear error and exits with a non-zero status

### Requirement: Isolated per-connection TLS handshake

When TLS is enabled, the server SHALL perform the TLS handshake inside each accepted connection's task with a bounded timeout so slow, stalled, or plaintext peers cannot block the accept loop.

#### Scenario: Non-TLS client fails cleanly without stalling accept loop

- **WHEN** a client sends plaintext bytes to a TLS-enabled Luna listener or stalls mid-handshake
- **THEN** that connection is closed after handshake error or timeout
- **AND** the listener continues accepting and serving other TLS clients
