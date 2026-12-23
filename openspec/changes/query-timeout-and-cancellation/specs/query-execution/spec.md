## ADDED Requirements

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
