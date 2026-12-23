# Tasks

## 1. CLI flags and validation

- [x] 1.1 Add `--extensions` (default `httpfs`), `--extension-directory`, `--offline-extensions`, `--init-sql`, `--s3-credential-chain`, and `--s3-region` to `luna/src/args.rs`; verify `cargo build` succeeds and `./target/debug/luna --help` lists all six flags
- [x] 1.2 Add unit-tested validation helpers in `luna/src/main.rs` (or a dedicated bootstrap helper module) to parse and deduplicate `--extensions`, reject invalid extension names, reject `--s3-region` without `--s3-credential-chain`, reject invalid AWS region strings, and auto-include `httpfs` and `aws` when `--s3-credential-chain` is enabled; verify unit tests cover all valid and invalid cases

## 2. DuckDB config, extension loading, S3 secret, and init SQL

- [x] 2.1 Configure `extension_directory` (when set) and `autoinstall_known_extensions = "false"` (when `--offline-extensions` is set) via `duckdb::Config`, composing cleanly with `duckdb-resource-controls` if present; verify `cargo test` passes
- [x] 2.2 Update startup bootstrap in `luna/src/main.rs` to run `LOAD` only when `--offline-extensions` is enabled (failing startup non-zero on missing extension), run `INSTALL` then `LOAD` otherwise, create `luna_s3_default` (`TYPE s3, PROVIDER credential_chain[, REGION '...']`) when `--s3-credential-chain` is enabled, and execute `--init-sql` via `execute_batch` before binding the TCP listener; verify unit tests cover missing/failing `--init-sql` and S3 secret SQL generation

## 3. Integration tests

- [x] 3.1 Add integration tests in `luna/tests/tcp_server_tests.rs` verifying that `--offline-extensions` with an empty `--extension-directory` and a missing extension fails startup with a non-zero exit without binding TCP; verify `cargo test` passes
- [x] 3.2 Add integration tests verifying `--init-sql` creates a table visible to the first client connection, and that a missing or invalid `--init-sql` file aborts startup non-zero; verify `cargo test` passes
- [x] 3.3 Add an integration test verifying `--extensions httpfs,aws --s3-credential-chain --s3-region ap-southeast-5` (when extensions are available) results in `luna_s3_default` being visible in `duckdb_secrets()` with `credential_chain` and `ap-southeast-5`; verify `cargo test` passes

## 4. Docker packaging, AWS startup script, and docs

- [x] 4.1 Update `Dockerfile` to pre-install `httpfs` and `aws` into `/opt/luna/extensions` during image build and grant read access to the non-root `luna` user; verify `docker build` succeeds and a container started with `--offline-extensions --extension-directory /opt/luna/extensions --s3-credential-chain --network none` boots cleanly
- [x] 4.2 Update `luna/scripts/startup-aws-asg.sh` to support configuring `--extensions`, `--extension-directory`, `--offline-extensions`, `--s3-credential-chain`, `--s3-region`, and `--init-sql`; verify syntax with `sh -n luna/scripts/startup-aws-asg.sh`
- [x] 4.3 Document all six flags, air-gapped Docker usage, and AWS IRSA / instance-profile examples in `README.md`; verify flag names match `./target/debug/luna --help`

## 5. Final verification

- [x] 5.1 Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`; verify zero warnings and all tests pass
