# query-execution Specification

## Purpose

Defines how an accepted statement reaches the in-memory database and comes back: what database session a client's statements share, how much work the server runs at once, and how results are streamed to a client that may read slowly.

## Requirements

### Requirement: Per-connection database session

All statements received on one TCP connection SHALL execute against a single database session for the lifetime of that connection. Session-scoped state SHALL persist across statements on that connection, including open transactions, temporary tables, and session-scoped settings.

#### Scenario: Multi-statement transaction commits

- **WHEN** a client sends `BEGIN TRANSACTION`, then one or more data-modifying statements, then `COMMIT` on one connection
- **THEN** every statement executes in the same transaction
- **AND** the `COMMIT` succeeds
- **AND** the modifications are visible to other connections afterwards

#### Scenario: Multi-statement transaction rolls back

- **WHEN** a client sends `BEGIN TRANSACTION`, a data-modifying statement, then `ROLLBACK` on one connection
- **THEN** the modification is not visible to any connection afterwards

#### Scenario: Abandoned transaction

- **WHEN** a client opens a transaction and disconnects without committing
- **THEN** the transaction is rolled back
- **AND** other connections are unaffected

#### Scenario: Temporary table visible across statements

- **WHEN** a client creates a temporary table and then queries it on the same connection
- **THEN** the query sees the temporary table

#### Scenario: Concurrent statements do not share a session

- **WHEN** two connections each run their own transaction at the same time
- **THEN** neither observes the other's uncommitted state

### Requirement: Shared database contents

All connections SHALL read and write one database instance. Non-session-scoped objects created through one connection SHALL be visible to every other connection.

#### Scenario: Table created on one connection

- **WHEN** a client creates a persistent table on one connection and commits
- **THEN** a query on a different connection returns that table's rows

### Requirement: Bounded query concurrency

The server SHALL limit the number of statements executing against the database at any one time. Requests beyond the limit SHALL wait rather than be rejected or dropped.

#### Scenario: More concurrent clients than the limit

- **WHEN** more clients submit statements simultaneously than the configured limit allows
- **THEN** every statement eventually executes and returns its result
- **AND** no client receives an error caused by the limit
- **AND** the number executing at any instant does not exceed the limit

#### Scenario: Waiting client is not disconnected

- **WHEN** a client's statement waits for a slot
- **THEN** its connection stays open and it receives its response once the statement completes

### Requirement: Configurable concurrency limit

The server SHALL expose the concurrency limit as a command line option, `--max-concurrent-queries`, defaulting to the number of CPUs available to the process.

#### Scenario: Default value

- **WHEN** the server starts without the option
- **THEN** the limit equals the host CPU count
- **AND** the effective value is reported in the startup log

#### Scenario: Explicit value

- **WHEN** the server starts with `--max-concurrent-queries 4`
- **THEN** at most four statements execute against the database at any instant

### Requirement: Incremental result streaming

The server SHALL stream a query result to the client as it is produced, rather than holding the entire result in memory before writing the first byte. A client that reads slowly SHALL cause the server to slow its production of that result rather than accumulate it without bound.

#### Scenario: Large result set

- **WHEN** a query produces a result far larger than the server's available memory headroom
- **THEN** the server writes record batches progressively as they are produced
- **AND** server memory use does not grow in proportion to the total result size

#### Scenario: Slow reader

- **WHEN** a client stops reading partway through a large result
- **THEN** the server stops producing further batches for that request once its buffers are full
- **AND** other connections continue to be served

#### Scenario: Reader disconnects mid-result

- **WHEN** a client disconnects while a result is being written
- **THEN** the server abandons the remaining result and releases that connection's resources

### Requirement: Statement outcome reporting

The server SHALL report the outcome of every statement to the submitting client. A statement that fails SHALL NOT terminate the connection or affect any other connection.

#### Scenario: Invalid SQL

- **WHEN** a client submits a statement the database rejects
- **THEN** the client receives the database's error text
- **AND** may submit further statements on the same connection

#### Scenario: Failure during result production

- **WHEN** a query fails after it has begun producing results
- **THEN** the server stops writing that result
- **AND** the connection remains usable for subsequent requests

### Requirement: Configurable query execution timeout

The server SHALL expose an optional `--query-timeout` command line flag accepting a positive integer number of seconds. When omitted, statements SHALL have no server-side timeout.

#### Scenario: Long-running statement interrupted on timeout

- **WHEN** the server starts with `--query-timeout 1` and a client submits a statement that runs longer than 1 second
- **THEN** the server interrupts the active DuckDB execution
- **AND** waits for the execution task to finish and release its concurrency slot
- **AND** returns an Arrow IPC `(input, error)` batch reporting that the query timed out
- **AND** the connection remains open and usable for subsequent statements

#### Scenario: Fast statement unaffected by timeout

- **WHEN** the server starts with `--query-timeout 5` and a client submits a statement completing in under 5 seconds
- **THEN** the statement succeeds and returns its normal Arrow IPC response

#### Scenario: Zero or invalid timeout rejected

- **WHEN** the server starts with `--query-timeout 0` or a non-numeric value
- **THEN** argument parsing fails and the process exits with a non-zero status

### Requirement: Immediate cancellation on client disconnect

When a client disconnects (EOF or read I/O error) or writing to the client socket fails while a statement is actively executing in DuckDB, the server SHALL interrupt the active DuckDB execution so CPU, memory, and the concurrency slot are released promptly rather than waiting for completion.

#### Scenario: Client closes socket mid-query

- **WHEN** a client submits a long-running query and closes its TCP connection before the query yields a result
- **THEN** the server detects the disconnect and interrupts the active DuckDB execution
- **AND** the concurrency permit is released promptly for waiting clients

#### Scenario: Pipelined request preserved while monitoring disconnect

- **WHEN** a client sends request A followed immediately by request B on the same connection while A is still running
- **THEN** monitoring the connection read half does not treat B as a disconnect and does not discard B
- **AND** after A completes, B executes and its response is written after A's response
