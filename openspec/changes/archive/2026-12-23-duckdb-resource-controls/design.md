# Design

## Context

See `proposal.md` for motivation. Today `luna/src/main.rs` opens DuckDB with `Connection::open_in_memory()?` and applies `--db-home-dir` via `write!(&mut set_home_dir, "SET home_directory = '{}';", args.db_home_dir)`. Every TCP connection clones `base_conn` via `try_clone()`, so database-global DuckDB settings applied when opening `base_conn` automatically govern every client session.

`duckdb 1.4.3` exposes `duckdb::Config` with `.with(key, value)`, `.max_memory(...)`, `.threads(...)`, and `Connection::open_in_memory_with_flags(config)`. DuckDB validates all `Config` options when opening the database and returns an `Error::DuckDBFailure` on unrecognized or invalid values.

## Goals / Non-Goals

**Goals:**
- Configure DuckDB memory, disk spill path, spill size limit, home directory, and worker thread count through `duckdb::Config` before extensions load or the TCP listener binds.
- Fail fast with a clear error and non-zero exit code on invalid settings or unusable temp directories.
- Report the resolved effective settings in startup logs so operators can verify what DuckDB actually enforced on a VM or container.
- Make `luna/scripts/startup-gcp-mig.sh` configurable via GCE instance metadata so high-memory MIG templates can set flags without forking the script.

**Non-Goals:**
- Changing runtime per-session overrides (clients with SQL access can still run session-level `SET` unless restricted by a future ACL spec).
- Automatic Local SSD formatting or mounting inside Luna itself (VM disk mounting stays the responsibility of cloud-init or the container runtime).
- Query timeouts, cancellation on disconnect, or metrics endpoints (tracked as separate follow-up changes).

## Decisions

### Apply global resource settings through `duckdb::Config` and escape `home_directory`

`build_duckdb_config(&args) -> Result<duckdb::Config>` populates any provided `memory_limit`, `temp_directory`, `max_temp_directory_size`, and `threads` via `Config::with`, and `main` opens the database with `Connection::open_in_memory_with_flags(config)`.

Because DuckDB 1.4.3 registers `home_directory` as `DUCKDB_LOCAL` (a client-context setting rejected by `duckdb_set_config`), `--db-home-dir` is applied immediately after opening via a helper that escapes single quotes (`'` -> `''`) in `SET home_directory = '...';`. The four global resource settings remain enforced at the database instance level before `INSTALL httpfs` / `LOAD httpfs` run and apply to all cloned connections.

*Alternative considered.* Running `SET memory_limit = ...` statements after `Connection::open_in_memory()`. Works for most settings, but requires manual SQL escaping for paths and defers validation until after the database is already open.

### Validate and create `--temp-directory` before opening DuckDB

When `--temp-directory` is provided, Luna ensures the path exists and is a writable directory before passing it to DuckDB:
1. If the path exists and is not a directory (for example, a regular file), return a startup error immediately.
2. Call `std::fs::create_dir_all(path)` so nested mount subdirectories (such as `/mnt/disks/ssd/luna-tmp`) work without manual pre-creation.
3. Probe writability by creating and removing a small sentinel file inside the directory, so read-only mounts or permission errors fail at startup rather than hours later when a large query first spills.

*Alternative considered.* Letting DuckDB create or fail on the temp directory lazily during the first spill. Rejected because on a high-memory VM a broken mount or wrong ownership would go unnoticed until an oversized query actually triggers spilling.

### Keep `--duckdb-threads` independent of `--max-concurrent-queries`

`--max-concurrent-queries` caps how many statements enter DuckDB at once via the Tokio semaphore; `--duckdb-threads` caps DuckDB's internal parallelism per process. On an 8-vCPU high-memory VM running `--max-concurrent-queries 1` (for a single huge CUR), letting DuckDB use all 8 threads maximizes single-query throughput, whereas running `--max-concurrent-queries 4` may benefit from capping `--duckdb-threads` or leaving it at DuckDB's default. Exposing both as optional independent flags avoids coupling two different tuning axes.

### Query effective values back from DuckDB for startup logging

After opening `base_conn`, Luna queries `current_setting('memory_limit')`, `current_setting('temp_directory')`, `current_setting('max_temp_directory_size')`, and `current_setting('threads')` and logs them at `INFO` level. Logging DuckDB's resolved values (rather than raw CLI flags) makes defaults like `80%` of host RAM visible in concrete units (e.g., `51.2 GiB`).

### Read optional GCE instance metadata in `startup-gcp-mig.sh`

`luna/scripts/startup-gcp-mig.sh` queries optional GCE metadata keys (`luna-memory-limit`, `luna-temp-directory`, `luna-max-temp-directory-size`, `luna-max-concurrent-queries`, `luna-duckdb-threads`, and `luna-passwd`) from `http://metadata.google.internal/computeMetadata/v1/instance/attributes/<key>` and appends only the non-empty flags to `ExecStart` in `luna.service`. Existing MIG templates that set none of these attributes keep the exact current behavior.

## Risks / Trade-offs

- **DuckDB `memory_limit` covers DuckDB's buffer pool, not Rust/Tokio allocations.** Arrow IPC response buffers (bounded by the capacity-4 channel) and Tokio tasks sit outside DuckDB's allocator. Mitigation: document leaving headroom (for example, setting `--memory-limit 75%` to `80%` on a dedicated VM rather than `95%`).
- **Stale spill files if Luna is `SIGKILL`ed mid-query.** DuckDB cleans up temporary files on normal shutdown, but an abrupt kill can leave files under `--temp-directory`. Mitigation: document pointing `--temp-directory` at a dedicated ephemeral directory and note cleanup on service restart if needed.
- **Passing `--passwd` via GCE instance metadata exposes it in VM metadata.** Mitigation: document that instance metadata is convenient for VPC-internal testing, while Secret Manager is preferred for production credentials.

## Migration Plan

All new CLI flags are optional and default to DuckDB's current behavior when omitted, so upgrading is a drop-in binary replacement with zero breaking changes for existing deployments or clients. Rollback is reverting to the previous binary and removing any newly added CLI flags from systemd or container entrypoints.
