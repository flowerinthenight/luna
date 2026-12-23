# resource-controls Specification

## Purpose

Defines startup resource governance for Luna's embedded DuckDB instance: bounding buffer-pool memory, configuring disk-backed out-of-core spilling and its size cap, tuning DuckDB worker threads, validating inputs at startup, and reporting the resolved effective settings.

## Requirements

### Requirement: Configurable memory limit

The server SHALL expose an optional `--memory-limit` command line flag accepting a DuckDB memory size string (such as `64GB`, `512MB`, or `80%`) and SHALL apply it to the DuckDB instance at startup.

#### Scenario: Explicit memory limit applied

- **WHEN** the server starts with `--memory-limit 512MB`
- **THEN** `SELECT current_setting('memory_limit')` returns the configured limit
- **AND** all client connections inherit that database-wide memory limit

#### Scenario: Default memory limit when omitted

- **WHEN** the server starts without `--memory-limit`
- **THEN** DuckDB uses its built-in default memory limit
- **AND** the resolved value is reported in the startup log

#### Scenario: Invalid memory limit rejected at startup

- **WHEN** the server starts with an unparseable value such as `--memory-limit not-a-size`
- **THEN** the server logs the error and exits with a non-zero status without opening the TCP listener

### Requirement: Configurable spill directory and size cap

The server SHALL expose optional `--temp-directory` and `--max-temp-directory-size` command line flags to direct DuckDB out-of-core spilling to a chosen filesystem path and bound its disk usage.

#### Scenario: Spill directory created and applied

- **WHEN** the server starts with `--temp-directory <path>` where `<path>` does not yet exist under a writable parent
- **THEN** the server creates the directory
- **AND** `SELECT current_setting('temp_directory')` returns `<path>`

#### Scenario: Unwritable or non-directory temp path rejected at startup

- **WHEN** the server starts with `--temp-directory <path>` pointing to a regular file or an unwritable location
- **THEN** the server logs the error and exits with a non-zero status without opening the TCP listener

#### Scenario: Max temp directory size applied

- **WHEN** the server starts with `--max-temp-directory-size 10GB`
- **THEN** `SELECT current_setting('max_temp_directory_size')` reflects the configured cap

#### Scenario: Invalid max temp directory size rejected at startup

- **WHEN** the server starts with `--max-temp-directory-size invalid`
- **THEN** the server logs the error and exits with a non-zero status without opening the TCP listener

### Requirement: Configurable DuckDB thread count

The server SHALL expose an optional `--duckdb-threads` command line flag accepting a positive integer to configure DuckDB's internal worker thread count independently of `--max-concurrent-queries`.

#### Scenario: Explicit thread count applied

- **WHEN** the server starts with `--duckdb-threads 2`
- **THEN** `SELECT current_setting('threads')` returns `2`

#### Scenario: Zero or non-numeric thread count rejected

- **WHEN** the server starts with `--duckdb-threads 0`
- **THEN** argument parsing fails and the process exits with a non-zero status

#### Scenario: Default thread count when omitted

- **WHEN** the server starts without `--duckdb-threads`
- **THEN** DuckDB uses its built-in default thread count
- **AND** the resolved value is reported in the startup log

### Requirement: Startup resource configuration reporting

The server SHALL log the effective resolved values of `memory_limit`, `temp_directory`, `max_temp_directory_size`, and `threads` after opening the DuckDB database, and SHALL safely escape single quotes when applying `--db-home-dir` via `SET home_directory` (since DuckDB 1.4.3 registers `home_directory` as a local setting rather than a global `DBConfig` option).

#### Scenario: Effective values logged on startup

- **WHEN** the server starts with `RUST_LOG=info`
- **THEN** the startup log includes the effective `memory_limit`, `temp_directory`, `max_temp_directory_size`, and `threads` values returned by DuckDB
