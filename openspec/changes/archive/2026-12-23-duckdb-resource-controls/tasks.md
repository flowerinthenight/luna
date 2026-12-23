# Tasks

## 1. CLI flags and DuckDB configuration

- [x] 1.1 Add `--memory-limit`, `--temp-directory`, `--max-temp-directory-size`, and `--duckdb-threads` (validated `>= 1`) to `luna/src/args.rs`; verify `cargo build` succeeds and `./target/debug/luna --help` lists all four flags and rejects `--duckdb-threads 0`
- [x] 1.2 Add a helper in `luna/src/main.rs` to validate and prepare `--temp-directory` (reject non-directory paths, create missing directories with `create_dir_all`, and probe writability with a temporary sentinel file); verify unit tests cover missing-dir creation, existing regular file rejection, and read-only path rejection
- [x] 1.3 Build `duckdb::Config` in `luna/src/main.rs` with any provided global resource flags (`memory_limit`, `temp_directory`, `max_temp_directory_size`, and `threads`), open DuckDB with `Connection::open_in_memory_with_flags(config)`, apply `--db-home-dir` via a quote-escaping `set_home_directory` helper (because DuckDB 1.4.3 registers `home_directory` as `DUCKDB_LOCAL`), and log effective `memory_limit`, `temp_directory`, `max_temp_directory_size`, and `threads` from `current_setting(...)`; verify unit tests cover valid config construction, quote escaping for `home_directory`, and DuckDB rejection of invalid `memory_limit` and `max_temp_directory_size`

## 2. End-to-end integration tests

- [x] 2.1 Add integration tests in `luna/tests/tcp_server_tests.rs` starting Luna with `--memory-limit`, `--temp-directory` (a fresh nested path), `--max-temp-directory-size`, and `--duckdb-threads 2`, asserting that `SELECT current_setting(...)` returns the expected values over TCP and that the nested temp directory was created; verify `cargo test` passes
- [x] 2.2 Add negative startup integration tests in `luna/tests/tcp_server_tests.rs` verifying that invalid `--memory-limit`, invalid `--max-temp-directory-size`, `--duckdb-threads 0`, and a regular file passed to `--temp-directory` each exit non-zero with a clear error message before binding the TCP listener; verify `cargo test` passes
- [x] 2.3 Add an integration test checking that starting with `RUST_LOG=info` and default flags logs the resolved `memory_limit`, `temp_directory`, `max_temp_directory_size`, and `threads` values; verify `cargo test` passes

## 3. GCE MIG startup script and documentation

- [x] 3.1 Update `luna/scripts/startup-gcp-mig.sh` to read optional GCE instance metadata attributes (`luna-memory-limit`, `luna-temp-directory`, `luna-max-temp-directory-size`, `luna-max-concurrent-queries`, `luna-duckdb-threads`, and `luna-passwd`) and append any non-empty flags to `ExecStart`; verify shell syntax with `sh -n luna/scripts/startup-gcp-mig.sh`
- [x] 3.2 Document `--memory-limit`, `--temp-directory`, `--max-temp-directory-size`, and `--duckdb-threads` (plus VM spill-directory and headroom guidance) in `README.md`; verify flag names match `./target/debug/luna --help`

## 4. Final verification

- [x] 4.1 Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`; verify zero warnings and all tests pass
