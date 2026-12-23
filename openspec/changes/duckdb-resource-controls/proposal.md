# Proposal

## Why

Luna opens an in-memory DuckDB database with no explicit memory ceiling, spill directory, spill size bound, or DuckDB worker thread setting. On high-memory VMs or containers running large OLAP workloads (such as multi-GB AWS CUR imports), unbounded memory use risks OOM-killing the process, and spilling to a tmpfs-backed default directory exhausts RAM instead of using attached disk storage.

## What Changes

CLI configuration and database startup:
- Add `--memory-limit` (optional string, e.g., `64GB` or `80%`) passed through `duckdb::Config` to bound DuckDB's buffer pool memory.
- Add `--temp-directory` (optional path, e.g., `/mnt/disks/ssd/luna-tmp`) to direct DuckDB's out-of-core spilling to disk-backed storage.
- Add `--max-temp-directory-size` (optional string, e.g., `200GB`) to cap disk spill usage when `--temp-directory` is set.
- Add `--duckdb-threads` (optional positive integer) to tune DuckDB's internal per-process worker thread count independently of `--max-concurrent-queries`.
- Switch `Connection::open_in_memory()` in `main.rs` to `Connection::open_in_memory_with_flags(config)` so the four global resource settings (`memory_limit`, `temp_directory`, `max_temp_directory_size`, and `threads`) are applied cleanly at open time, apply `--db-home-dir` via SQL-escaped `SET home_directory` immediately after opening (because DuckDB 1.4.3 registers `home_directory` as `DUCKDB_LOCAL`), and fail startup with a non-zero exit if any value is invalid or the temp directory cannot be created.
- Log the resolved effective DuckDB resource settings (`memory_limit`, `temp_directory`, `max_temp_directory_size`, and `threads`) at startup by reading `current_setting(...)`.

Deployment and docs:
- Update `luna/scripts/startup-gcp-mig.sh` to support configuring `--memory-limit`, `--temp-directory`, `--max-temp-directory-size`, `--max-concurrent-queries`, and `--passwd` via environment or metadata defaults.
- Update `README.md` with the new flags and guidance for disk spilling on high-memory VMs.

No wire-protocol change. `luna-go` and `lunactl` continue to work unmodified.

## Capabilities

### New Capabilities
- `resource-controls`: Database resource governance at startup, covering memory limits, disk spill directory and size caps, DuckDB thread configuration, startup validation, and effective-setting reporting.

### Modified Capabilities
None. Existing `tcp-api` and `query-execution` requirements are unchanged.

## Impact

Code:
- `luna/src/args.rs`: adds `--memory-limit`, `--temp-directory`, `--max-temp-directory-size`, and `--duckdb-threads`.
- `luna/src/main.rs`: constructs `duckdb::Config`, validates/creates `--temp-directory` if configured, opens DuckDB via `Connection::open_in_memory_with_flags`, and logs resolved settings.
- `luna/scripts/startup-gcp-mig.sh`: exposes configurable flags for GCE MIG deployments.
- `luna/tests/tcp_server_tests.rs`: adds integration tests verifying effective `current_setting(...)` values, invalid-option startup failure, and spill directory creation.

Dependencies: none. Uses `duckdb::Config` already provided by `duckdb 1.4.3`.

Docs: `README.md` flags table gains the four new options and a short spilling note.
