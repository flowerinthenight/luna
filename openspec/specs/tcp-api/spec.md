# tcp-api Specification

## Purpose

Defines the TCP wire surface a Luna client talks to: how requests are framed and bounded, how a connection authenticates, how responses are encoded and ordered, and how the listener behaves under error. This is the contract `luna-go`, `lunactl`, and any other client depend on.

## Requirements

### Requirement: Request framing

The server SHALL accept requests as a RESP-style bulk string of the form `$<len>\r\n<prefix><statement>\r\n`, where `<len>` is the decimal byte count of `<prefix><statement>` and `<prefix>` is either `x:` for execute or `q:` for query.

#### Scenario: Well-formed execute request

- **WHEN** a client sends `$18\r\nq:DESCRIBE tmpcur;\r\n`
- **THEN** the server interprets `DESCRIBE tmpcur;` as a query statement and returns its result

#### Scenario: Statement containing CRLF

- **WHEN** a client sends a frame whose declared length covers a statement containing embedded `\r\n` bytes
- **THEN** the server uses the declared length to determine the frame boundary and passes the full statement through unmodified

#### Scenario: Unrecognized prefix

- **WHEN** a client sends a well-formed frame whose first two payload bytes are neither `x:` nor `q:`
- **THEN** the server responds with an error naming the unrecognized prefix
- **AND** the connection remains open for subsequent requests

#### Scenario: Malformed frame

- **WHEN** a client sends bytes that do not begin with `$` or that carry no parseable length
- **THEN** the server responds with an error identifying the input as invalid
- **AND** the connection remains open for subsequent requests

### Requirement: Bounded frame length

The server SHALL reject any frame whose declared length exceeds a documented maximum of 16 MiB, without buffering the declared number of bytes. This limit SHALL be enforced before authentication.

#### Scenario: Oversized declared length

- **WHEN** an unauthenticated client sends a frame header declaring a length above the maximum
- **THEN** the server rejects the request without accumulating the declared payload
- **AND** the server closes the connection
- **AND** server memory use does not grow in proportion to the declared length

#### Scenario: Frame at the limit

- **WHEN** a client sends a frame whose declared length is at or below the maximum
- **THEN** the server processes it normally

### Requirement: Complete consumption of buffered input

The server SHALL process every complete request present in its read buffer, including multiple requests delivered in a single TCP segment. No received request may be discarded.

#### Scenario: Two requests in one segment

- **WHEN** a client writes two complete, well-formed frames that arrive in a single TCP segment
- **THEN** the server executes both statements
- **AND** returns two responses

#### Scenario: Request split across segments

- **WHEN** a single frame arrives split across multiple TCP segments
- **THEN** the server waits for the remaining bytes and executes the statement exactly once

### Requirement: Response encoding

The server SHALL encode every response, whether success or failure, as an Apache Arrow IPC stream. A failure SHALL be encoded as a stream containing a two-column record batch with columns `input` and `error`, where `input` is the offending statement and `error` is the failure text.

#### Scenario: Successful query

- **WHEN** a `q:` statement returns rows
- **THEN** the server writes an Arrow IPC stream carrying the result schema and its record batches

#### Scenario: Successful execute

- **WHEN** an `x:` statement succeeds
- **THEN** the server writes an Arrow IPC stream whose `error` column contains `OK`

#### Scenario: Query returning no batches

- **WHEN** a `q:` statement produces no record batches
- **THEN** the server writes an Arrow IPC stream whose `error` column contains `EMPTY`

#### Scenario: Failing statement

- **WHEN** a statement fails
- **THEN** the server writes an Arrow IPC stream whose `input` column contains the statement and whose `error` column contains the failure text
- **AND** the connection remains open for subsequent requests

### Requirement: Response ordering

The server SHALL write responses on a connection in the order the corresponding requests were received. Responses SHALL NOT interleave on the wire, because the protocol carries no request identifier.

#### Scenario: Sequential requests

- **WHEN** a client sends request A followed by request B on one connection
- **THEN** the complete response to A precedes the first byte of the response to B

#### Scenario: Fast request behind a slow one

- **WHEN** request A is a long-running query and request B is fast, both on one connection
- **THEN** the response to A is still written before the response to B

### Requirement: Per-connection authentication

When a password is configured, the server SHALL require each connection to authenticate with `AUTH <password>\r\n` before it accepts any statement. Authentication SHALL apply for the remaining lifetime of that connection, and SHALL NOT carry across connections.

#### Scenario: Successful authentication

- **WHEN** a client sends a correct `AUTH` command on a new connection
- **THEN** the server responds with `OK` and accepts subsequent statements on that connection

#### Scenario: Failed authentication

- **WHEN** a client sends an incorrect password or a first request that is not `AUTH`
- **THEN** the server responds with `DENIED`
- **AND** closes the connection

#### Scenario: Second connection must re-authenticate

- **WHEN** a client authenticates on one connection and then opens a second connection
- **THEN** the second connection must authenticate independently before its statements are accepted

#### Scenario: No password configured

- **WHEN** no password is configured
- **THEN** the server accepts statements without an `AUTH` exchange

### Requirement: Listener durability

The server SHALL keep accepting new connections for the life of the process. A failure to accept one connection SHALL NOT stop the server from accepting later connections, and a failure on one connection SHALL NOT affect any other connection.

#### Scenario: Transient accept failure

- **WHEN** accepting a connection fails, for example because the process has reached its file descriptor limit
- **THEN** the server logs the failure and continues accepting connections
- **AND** later connection attempts succeed once the condition clears

#### Scenario: Client disconnects mid-request

- **WHEN** a client closes its connection partway through sending a request
- **THEN** the server releases that connection's resources and continues serving other connections

### Requirement: Listener startup failure

The server SHALL report failure to bind its configured address as a startup failure and SHALL NOT leave the process running without a listener.

#### Scenario: Address already in use

- **WHEN** the configured host and port cannot be bound
- **THEN** the process reports the error and exits with a non-zero status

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
